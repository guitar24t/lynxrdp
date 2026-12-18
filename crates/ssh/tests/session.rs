//! The SSH client against a real SSH server running in this process.
//!
//! The server is russh's own, set up per test with exactly the policy the test
//! needs: which keys, password or codes it accepts, and whether it echoes or
//! bridges a forward. That makes the cases OpenSSH cannot easily be made to
//! produce on demand -- a host key that changed, a server that wants a key
//! *and* a code, a client cancelled mid-prompt -- ordinary tests.
//!
//! Nothing here touches the real `~/.ssh` or agent: every test has its own
//! home directory and known_hosts file, and the agent is off.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lynxrdp_ssh::known_hosts::KnownHosts;
use lynxrdp_ssh::{
    Cancel, Cancelled, HostKeyQuestion, PrivateKey, Prompter, Remote, Session, Target, Zeroizing,
};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PublicKey};
use russh::server::{self, Auth, Msg, Response};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet};

const TIMEOUT: Duration = Duration::from_secs(10);

// ---- the server --------------------------------------------------------

#[derive(Clone, Default)]
struct Policy {
    user: String,
    password: Option<String>,
    keys: Vec<PublicKey>,
    /// A keyboard-interactive code, asked for with an echoed prompt.
    code: Option<String>,
    /// Accept a key only as the first of two factors; a code must follow.
    key_then_code: bool,
}

struct Server {
    addr: SocketAddr,
    host_key: PublicKey,
    events: Arc<Mutex<Vec<String>>>,
    _rt: tokio::runtime::Runtime,
}

impl Server {
    fn start(policy: Policy) -> Self {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let host_key = key.public_key().clone();
        let config = Arc::new(server::Config {
            keys: vec![key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            inactivity_timeout: None,
            ..Default::default()
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let policy = Arc::new(policy);
        let ev = events.clone();
        rt.spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let handler = Conn {
                    policy: policy.clone(),
                    events: ev.clone(),
                    key_ok: false,
                    channels: Vec::new(),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, socket, handler).await {
                        let _ = running.await;
                    }
                });
            }
        });
        Self {
            addr,
            host_key,
            events,
            _rt: rt,
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

struct Conn {
    policy: Arc<Policy>,
    events: Arc<Mutex<Vec<String>>>,
    key_ok: bool,
    /// Session channels are kept open for as long as the connection is.
    channels: Vec<Channel<Msg>>,
}

impl Conn {
    fn log(&self, e: impl Into<String>) {
        self.events.lock().unwrap().push(e.into());
    }

    fn methods(&self) -> MethodSet {
        let mut m = Vec::new();
        if !self.policy.keys.is_empty() {
            m.push(MethodKind::PublicKey);
        }
        if self.policy.code.is_some() {
            m.push(MethodKind::KeyboardInteractive);
        }
        if self.policy.password.is_some() {
            m.push(MethodKind::Password);
        }
        MethodSet::from(&m[..])
    }

    fn reject(&self) -> Auth {
        Auth::Reject {
            proceed_with_methods: Some(self.methods()),
            partial_success: false,
        }
    }
}

impl server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        Ok(self.reject())
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.log(format!("password {password}"));
        if user == self.policy.user && self.policy.password.as_deref() == Some(password) {
            Ok(Auth::Accept)
        } else {
            Ok(self.reject())
        }
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        let known = self
            .policy
            .keys
            .iter()
            .any(|k| k.key_data() == offer.public_key.key_data());
        self.log(format!(
            "offered {}",
            offer.public_key.fingerprint(Default::default())
        ));
        if user == self.policy.user && known {
            Ok(Auth::Accept)
        } else {
            Ok(self.reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let known = self
            .policy
            .keys
            .iter()
            .any(|k| k.key_data() == key.public_key.key_data());
        self.log(format!(
            "signed {}",
            key.public_key.fingerprint(Default::default())
        ));
        if user != self.policy.user || !known {
            return Ok(self.reject());
        }
        if self.policy.key_then_code {
            self.key_ok = true;
            return Ok(Auth::Reject {
                proceed_with_methods: Some(MethodSet::from(&[MethodKind::KeyboardInteractive][..])),
                partial_success: true,
            });
        }
        Ok(Auth::Accept)
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let Some(code) = self.policy.code.clone() else {
            return Ok(self.reject());
        };
        if self.policy.key_then_code && !self.key_ok {
            return Ok(self.reject());
        }
        match response {
            None => Ok(Auth::Partial {
                name: "Two-factor".into(),
                instructions: "Enter the code from your phone.".into(),
                prompts: vec![("Code: ".into(), true)].into(),
            }),
            Some(mut answers) => {
                let answer = answers
                    .next()
                    .map(|b| String::from_utf8_lossy(&b).to_string());
                self.log(format!("code {}", answer.clone().unwrap_or_default()));
                if user == self.policy.user && answer.as_deref() == Some(code.as_str()) {
                    Ok(Auth::Accept)
                } else {
                    Ok(self.reject())
                }
            }
        }
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.log(format!("forward {host}:{port}"));
        if host == "refuse" {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        reply.accept().await;
        let (host, port) = (host.to_string(), port as u16);
        tokio::spawn(async move {
            if host == "echo" {
                let (mut r, w) = channel.split();
                while let Some(msg) = r.wait().await {
                    match msg {
                        ChannelMsg::Data { data } => {
                            if w.data_bytes(data).await.is_err() {
                                break;
                            }
                        }
                        ChannelMsg::Eof | ChannelMsg::Close => {
                            let _ = w.eof().await;
                            let _ = w.close().await;
                            break;
                        }
                        _ => {}
                    }
                }
            } else {
                // A jump host: connect onwards and carry the bytes, as sshd
                // does for `ssh -J`.
                let Ok(mut tcp) = tokio::net::TcpStream::connect((host.as_str(), port)).await
                else {
                    return;
                };
                let mut stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
            }
        });
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        self.channels.push(channel);
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).to_string();
        self.log(format!("exec {command}"));
        session.channel_success(channel)?;
        session.data(channel, format!("ran {command}\n").into_bytes())?;
        session.extended_data(channel, 1, b"to stderr\n".to_vec())?;
        session.exit_status_request(channel, 3)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

// ---- the user ----------------------------------------------------------

/// Answers from a script, and remembers what it was asked.
#[derive(Default)]
struct Script {
    answers: Mutex<VecDeque<Option<String>>>,
    trust: bool,
    asked: Mutex<Vec<String>>,
    host_questions: AtomicUsize,
    shown: Mutex<Vec<String>>,
}

impl Script {
    fn new(answers: &[Option<&str>], trust: bool) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().map(|a| a.map(String::from)).collect()),
            trust,
            ..Default::default()
        })
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    fn host_questions(&self) -> usize {
        self.host_questions.load(Ordering::SeqCst)
    }
}

impl Prompter for Script {
    fn secret(&self, prompt: &str, echo: bool) -> Option<Zeroizing<String>> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("{prompt}{}", if echo { " (echo)" } else { "" }));
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(Zeroizing::new)
    }

    fn confirm_host_key(&self, q: &HostKeyQuestion) -> bool {
        assert!(q.fingerprint.starts_with("SHA256:"), "{q:?}");
        self.host_questions.fetch_add(1, Ordering::SeqCst);
        self.trust
    }

    fn show(&self, text: &str) {
        self.shown.lock().unwrap().push(text.to_string());
    }
}

// ---- helpers -----------------------------------------------------------

struct Client {
    home: tempfile::TempDir,
    target: Target,
}

impl Client {
    /// A target for `server` as `user`, with a private home and an empty
    /// known_hosts.
    fn new(server: &Server, user: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut target = Target::new(server.addr.ip().to_string());
        target.port = Some(server.addr.port());
        target.user = Some(user.into());
        target.read_config = false;
        target.use_agent = false;
        target.home = Some(home.path().to_path_buf());
        target.known_hosts = Some(KnownHosts {
            user_files: vec![home.path().join("known_hosts")],
            global_files: vec![],
        });
        Self { home, target }
    }

    fn known_hosts(&self) -> PathBuf {
        self.home.path().join("known_hosts")
    }

    fn trust(&self, server: &Server) {
        self.target
            .known_hosts
            .as_ref()
            .unwrap()
            .record(
                &server.addr.ip().to_string(),
                server.addr.port(),
                &server.host_key,
            )
            .unwrap();
    }

    fn connect(&self, prompter: Arc<dyn Prompter>) -> anyhow::Result<Session> {
        Session::connect(&self.target, prompter, &Cancel::new(), TIMEOUT)
    }

    /// Write a key file, encrypted with `passphrase` if one is given.
    fn key_file(&self, name: &str, passphrase: Option<&str>) -> (PathBuf, PublicKey) {
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let public = key.public_key().clone();
        let key = match passphrase {
            Some(p) => key.encrypt(&mut rand::rng(), p).unwrap(),
            None => key,
        };
        let path = self.home.path().join(name);
        std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        (path, public)
    }
}

fn echo() -> Remote {
    Remote::Tcp {
        host: "echo".into(),
        port: 1,
    }
}

fn password_server() -> Server {
    Server::start(Policy {
        user: "alice".into(),
        password: Some("hunter2".into()),
        ..Default::default()
    })
}

fn contents(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

// ---- host keys ---------------------------------------------------------

#[test]
fn an_unknown_host_is_asked_about_once_and_then_remembered() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    let user = Script::new(&[Some("hunter2"), Some("hunter2")], true);
    client.connect(user.clone()).unwrap();
    assert_eq!(user.host_questions(), 1);
    let recorded = contents(&client.known_hosts());
    assert!(
        recorded.starts_with(&format!("[127.0.0.1]:{} ssh-ed25519 ", server.addr.port())),
        "{recorded}"
    );
    client.connect(user.clone()).unwrap();
    assert_eq!(
        user.host_questions(),
        1,
        "the second connection is not asked about"
    );
}

#[test]
fn declining_an_unknown_host_is_a_cancel_and_records_nothing() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    let user = Script::new(&[], false);
    let err = client.connect(user.clone()).unwrap_err();
    assert!(err.is::<Cancelled>(), "{err:#}");
    assert_eq!(contents(&client.known_hosts()), "");
    assert!(user.asked().is_empty(), "no password was asked for");
}

#[test]
fn a_changed_host_key_is_refused_without_asking() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    let impostor = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    client
        .target
        .known_hosts
        .as_ref()
        .unwrap()
        .record("127.0.0.1", server.addr.port(), impostor.public_key())
        .unwrap();
    let user = Script::new(&[Some("hunter2")], true);
    let err = client.connect(user.clone()).unwrap_err().to_string();
    assert!(err.contains("does not match"), "{err}");
    assert!(err.contains("ssh-keygen -R"), "{err}");
    assert_eq!(
        user.host_questions(),
        0,
        "a changed key is never a question"
    );
    assert!(user.asked().is_empty(), "nothing was sent to that server");
    assert!(server.events().is_empty(), "{:?}", server.events());
}

#[test]
fn strict_checking_refuses_and_accept_new_records_without_asking() {
    let server = password_server();
    let mut client = Client::new(&server, "alice");
    client
        .target
        .options
        .add("StrictHostKeyChecking=yes")
        .unwrap();
    let user = Script::new(&[Some("hunter2")], true);
    let err = client.connect(user.clone()).unwrap_err().to_string();
    assert!(err.contains("StrictHostKeyChecking=yes"), "{err}");
    assert_eq!(user.host_questions(), 0);

    let mut client = Client::new(&server, "alice");
    client
        .target
        .options
        .add("StrictHostKeyChecking=accept-new")
        .unwrap();
    let user = Script::new(&[Some("hunter2")], false);
    client.connect(user.clone()).unwrap();
    assert_eq!(user.host_questions(), 0);
    assert!(!contents(&client.known_hosts()).is_empty());
}

#[test]
fn a_host_key_alias_is_what_is_looked_up_and_recorded() {
    let server = password_server();
    let mut client = Client::new(&server, "alice");
    client.target.options.add("HostKeyAlias=desk").unwrap();
    client
        .target
        .options
        .add("StrictHostKeyChecking=accept-new")
        .unwrap();
    client
        .connect(Script::new(&[Some("hunter2")], false))
        .unwrap();
    assert!(contents(&client.known_hosts()).starts_with("desk ssh-ed25519 "));
}

// ---- authentication ----------------------------------------------------

#[test]
fn a_wrong_password_is_asked_again() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    client.trust(&server);
    let user = Script::new(&[Some("wrong"), Some("hunter2")], false);
    client.connect(user.clone()).unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].ends_with("'s password:"), "{asked:?}");
    assert!(
        asked[1].starts_with("Permission denied, please try again."),
        "{asked:?}"
    );
}

#[test]
fn three_wrong_passwords_are_permission_denied() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    client.trust(&server);
    let user = Script::new(&[Some("a"), Some("b"), Some("c"), Some("hunter2")], false);
    let err = client.connect(user.clone()).unwrap_err().to_string();
    assert!(err.contains("Permission denied (password)"), "{err}");
    assert_eq!(user.asked().len(), 3);
}

#[test]
fn cancelling_the_password_is_a_cancel() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    client.trust(&server);
    let err = client.connect(Script::new(&[None], false)).unwrap_err();
    assert!(err.is::<Cancelled>(), "{err:#}");
}

#[test]
fn only_the_key_the_server_accepts_has_its_passphrase_asked_for() {
    let probe = Client::new(&password_server(), "alice");
    let (unwanted, _) = probe.key_file("id_unwanted", Some("one"));
    let (wanted, wanted_pub) = probe.key_file("id_wanted", Some("two"));
    let server = Server::start(Policy {
        user: "alice".into(),
        keys: vec![wanted_pub],
        ..Default::default()
    });
    let mut client = Client::new(&server, "alice");
    client.trust(&server);
    client
        .target
        .options
        .add(&format!("IdentityFile={}", unwanted.display()))
        .unwrap();
    client
        .target
        .options
        .add(&format!("IdentityFile={}", wanted.display()))
        .unwrap();
    let user = Script::new(&[Some("two")], false);
    client.connect(user.clone()).unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("id_wanted"), "{asked:?}");
    let events = server.events();
    assert_eq!(
        events.iter().filter(|e| e.starts_with("offered")).count(),
        2,
        "both were offered: {events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| e.starts_with("signed")).count(),
        1,
        "only one was used: {events:?}"
    );
}

#[test]
fn an_unencrypted_default_key_is_used_without_any_prompt() {
    let probe = Client::new(&password_server(), "alice");
    let server_keys;
    let client;
    {
        // The default identity lives at ~/.ssh/id_ed25519 of the test home.
        let c = probe;
        std::fs::create_dir(c.home.path().join(".ssh")).unwrap();
        let (path, public) = c.key_file(".ssh/id_ed25519", None);
        assert!(path.exists());
        server_keys = vec![public];
        client = c;
    }
    let server = Server::start(Policy {
        user: "alice".into(),
        keys: server_keys,
        ..Default::default()
    });
    let mut client = client;
    client.target.port = Some(server.addr.port());
    client.trust(&server);
    let user = Script::new(&[], false);
    client.connect(user.clone()).unwrap();
    assert!(user.asked().is_empty(), "{:?}", user.asked());
}

#[test]
fn a_wrong_passphrase_is_asked_again() {
    let probe = Client::new(&password_server(), "alice");
    let (path, public) = probe.key_file("id_key", Some("right"));
    let server = Server::start(Policy {
        user: "alice".into(),
        keys: vec![public],
        ..Default::default()
    });
    let mut client = probe;
    client.target.port = Some(server.addr.port());
    client.trust(&server);
    client
        .target
        .options
        .add(&format!("IdentityFile={}", path.display()))
        .unwrap();
    let user = Script::new(&[Some("wrong"), Some("right")], false);
    client.connect(user.clone()).unwrap();
    let asked = user.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[1].starts_with("Bad passphrase"), "{asked:?}");
}

#[test]
fn a_one_time_code_comes_through_keyboard_interactive_with_its_instructions() {
    let server = Server::start(Policy {
        user: "alice".into(),
        code: Some("123456".into()),
        ..Default::default()
    });
    let client = Client::new(&server, "alice");
    client.trust(&server);
    let user = Script::new(&[Some("123456")], false);
    client.connect(user.clone()).unwrap();
    assert_eq!(user.asked(), ["Code:  (echo)"]);
    let shown = user.shown.lock().unwrap().clone();
    assert_eq!(shown, ["Two-factor\nEnter the code from your phone."]);
}

#[test]
fn a_key_and_then_a_code() {
    let probe = Client::new(&password_server(), "alice");
    let (path, public) = probe.key_file("id_key", None);
    let server = Server::start(Policy {
        user: "alice".into(),
        keys: vec![public],
        code: Some("424242".into()),
        key_then_code: true,
        ..Default::default()
    });
    let mut client = probe;
    client.target.port = Some(server.addr.port());
    client.trust(&server);
    client
        .target
        .options
        .add(&format!("IdentityFile={}", path.display()))
        .unwrap();
    let user = Script::new(&[Some("424242")], false);
    client.connect(user.clone()).unwrap();
    let events = server.events();
    assert!(events.iter().any(|e| e.starts_with("signed")), "{events:?}");
    assert!(events.contains(&"code 424242".to_string()), "{events:?}");
}

#[test]
fn keys_held_in_memory_are_tried_first() {
    let key = Arc::new(PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap());
    let server = Server::start(Policy {
        user: "alice".into(),
        keys: vec![key.public_key().clone()],
        password: Some("unused".into()),
        ..Default::default()
    });
    let mut client = Client::new(&server, "alice");
    client.trust(&server);
    client.target.keys = vec![key];
    let user = Script::new(&[], false);
    client.connect(user.clone()).unwrap();
    assert!(user.asked().is_empty());
}

// ---- channels ----------------------------------------------------------

fn session_on(server: &Server) -> (Client, Session) {
    let client = Client::new(server, "alice");
    client.trust(server);
    let session = client
        .connect(Script::new(&[Some("hunter2")], false))
        .unwrap();
    (client, session)
}

#[test]
fn a_forward_carries_bytes_both_ways_and_ends_cleanly() {
    let server = password_server();
    let (_client, session) = session_on(&server);
    assert!(session.is_alive());
    let mut stream = session.forward(&echo()).unwrap();
    // Larger than a channel packet and the stream's write chunk, so both the
    // chunking and the reassembly are exercised.
    let payload: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    let writer = {
        let mut w = stream.try_clone().unwrap();
        let payload = payload.clone();
        std::thread::spawn(move || w.write_all(&payload).unwrap())
    };
    let mut got = vec![0u8; payload.len()];
    stream.read_exact(&mut got).unwrap();
    writer.join().unwrap();
    assert!(got == payload, "the bytes came back changed");
    assert!(server.events().contains(&"forward echo:1".to_string()));
    stream.shutdown(Shutdown::Write).unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty());
}

#[test]
fn a_read_times_out_and_a_shutdown_wakes_a_blocked_reader() {
    let server = password_server();
    let (_client, session) = session_on(&server);
    let stream = session.forward(&echo()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let started = Instant::now();
    let err = (&stream).read(&mut [0u8; 8]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(stream.set_read_timeout(Some(Duration::ZERO)).is_err());

    stream.set_read_timeout(None).unwrap();
    let reader = {
        let mut r = stream.try_clone().unwrap();
        std::thread::spawn(move || r.read(&mut [0u8; 8]))
    };
    std::thread::sleep(Duration::from_millis(200));
    stream.shutdown(Shutdown::Both).unwrap();
    let n = reader.join().unwrap().unwrap();
    assert_eq!(n, 0, "a shut-down stream reads as ended");
    assert!((&stream).write(b"late").is_err());
}

#[test]
fn a_refused_forward_says_what_to_check() {
    let server = password_server();
    let (_client, session) = session_on(&server);
    let err = session
        .forward(&Remote::Tcp {
            host: "refuse".into(),
            port: 3390,
        })
        .unwrap_err()
        .to_string();
    assert!(err.contains("AllowTcpForwarding"), "{err}");
}

#[test]
fn exec_collects_output_and_status() {
    let server = password_server();
    let (_client, session) = session_on(&server);
    let out = session
        .exec("lynxrdp-session --list-sessions", TIMEOUT)
        .unwrap();
    assert_eq!(out.status, Some(3));
    assert_eq!(out.stdout, b"ran lynxrdp-session --list-sessions\n");
    assert_eq!(out.stderr, b"to stderr\n");
}

#[test]
fn a_session_outlives_its_handle_while_a_stream_needs_it() {
    let server = password_server();
    let (_client, session) = session_on(&server);
    let mut stream = session.forward(&echo()).unwrap();
    drop(session);
    stream.write_all(b"still here").unwrap();
    let mut got = [0u8; 10];
    stream.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"still here");
}

#[test]
fn a_jump_host_carries_the_connection_on() {
    let target = password_server();
    let jump = Server::start(Policy {
        user: "hop".into(),
        password: Some("jumppw".into()),
        ..Default::default()
    });
    let mut client = Client::new(&target, "alice");
    client
        .target
        .options
        .add("StrictHostKeyChecking=accept-new")
        .unwrap();
    client
        .target
        .options
        .add(&format!("ProxyJump=hop@127.0.0.1:{}", jump.addr.port()))
        .unwrap();
    let user = Script::new(&[Some("jumppw"), Some("hunter2")], false);
    let session = client.connect(user.clone()).unwrap();
    assert_eq!(user.asked().len(), 2, "{:?}", user.asked());
    assert!(
        user.asked()[0].starts_with("hop@"),
        "the jump host is asked first"
    );
    assert!(
        jump.events()
            .contains(&format!("forward 127.0.0.1:{}", target.addr.port())),
        "{:?}",
        jump.events()
    );
    let recorded = contents(&client.known_hosts());
    assert_eq!(
        recorded.lines().count(),
        2,
        "both hosts are recorded: {recorded}"
    );
    let mut stream = session.forward(&echo()).unwrap();
    stream.write_all(b"via").unwrap();
    let mut got = [0u8; 3];
    stream.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"via");
}

// ---- giving up -----------------------------------------------------------

#[test]
fn a_server_that_never_speaks_times_out() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _hold = std::thread::spawn(move || {
        let held: Vec<_> = listener.incoming().take(1).collect();
        std::thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    let mut target = Target::new("127.0.0.1");
    target.port = Some(addr.port());
    target.user = Some("x".into());
    target.read_config = false;
    target.use_agent = false;
    target.home = None;
    target.known_hosts = Some(KnownHosts::default());
    let started = Instant::now();
    let err = Session::connect(
        &target,
        Arc::new(lynxrdp_ssh::NoPrompts),
        &Cancel::new(),
        Duration::from_millis(500),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("did not complete the SSH handshake"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// A prompter that waits until released, as a user reading a dialog does.
struct Waiting(Mutex<bool>, std::sync::Condvar, AtomicUsize);

impl Prompter for Waiting {
    fn secret(&self, _: &str, _: bool) -> Option<Zeroizing<String>> {
        None
    }

    fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
        self.2.fetch_add(1, Ordering::SeqCst);
        let mut released = self.0.lock().unwrap();
        while !*released {
            released = self.1.wait(released).unwrap();
        }
        false
    }
}

#[test]
fn cancel_ends_a_connection_waiting_on_the_user() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    let user = Arc::new(Waiting(
        Mutex::new(false),
        Default::default(),
        AtomicUsize::new(0),
    ));
    let cancel = Cancel::new();
    let c = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c.cancel();
    });
    let started = Instant::now();
    let err = Session::connect(&client.target, user.clone(), &cancel, TIMEOUT).unwrap_err();
    assert!(err.is::<Cancelled>(), "{err:#}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        user.2.load(Ordering::SeqCst),
        1,
        "it was waiting on the question"
    );
    canceller.join().unwrap();
    *user.0.lock().unwrap() = true;
    user.1.notify_all();
}

#[test]
fn the_host_key_question_does_not_count_against_the_timeout() {
    let server = password_server();
    let client = Client::new(&server, "alice");
    struct Slow;
    impl Prompter for Slow {
        fn secret(&self, _: &str, _: bool) -> Option<Zeroizing<String>> {
            Some(Zeroizing::new("hunter2".into()))
        }
        fn confirm_host_key(&self, _: &HostKeyQuestion) -> bool {
            std::thread::sleep(Duration::from_millis(1500));
            true
        }
    }
    Session::connect(
        &client.target,
        Arc::new(Slow),
        &Cancel::new(),
        Duration::from_millis(700),
    )
    .unwrap();
}
