//! Authentication, in OpenSSH's order.
//!
//! 1. Public keys: keys the caller holds in memory (the iOS Keychain's),
//!    then the agent's, then key files. A key file is *offered* before it is
//!    used -- the server is asked whether it would accept the public half --
//!    and only a key it would accept has its passphrase asked for, so a user
//!    with three keys is not asked for three passphrases to log in with one.
//! 2. Keyboard-interactive, which is how one-time codes and most multi-factor
//!    setups arrive.
//! 3. Password.
//!
//! Each method is tried while the server still lists it. A server can accept
//! one and ask for another (`partial_success`, as with a key *and* a code),
//! which is why this is a loop over what the server says remains rather than
//! a fixed sequence.
//!
//! Cancelling a passphrase skips that key, as OpenSSH does. Cancelling a
//! password or a code ends the connection with [`crate::Cancelled`]: the user
//! said no, and the next method would only ask them again.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_encoding::Encode;
use russh::keys::ssh_key::private::KeypairData;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{MethodKind, MethodSet, Signer};
use zeroize::Zeroizing;

use crate::prompt::Prompter;
use crate::Cancelled;

/// OpenSSH's `NumberOfPasswordPrompts`, and the passphrase attempts per key.
const ATTEMPTS: usize = 3;

/// Keyboard-interactive rounds before giving up on a server that keeps
/// asking. Real ones ask once or twice.
const MAX_ROUNDS: usize = 16;

/// The key files tried when none is configured, in OpenSSH's order (less the
/// types this build does not do).
const DEFAULT_IDENTITIES: &[&str] = &["id_ed25519", "id_ecdsa", "id_rsa"];

/// Everything authentication needs to know.
pub(crate) struct AuthContext {
    pub user: String,
    /// For prompts: the host as the user knows it.
    pub host: String,
    /// Key files, already expanded. Empty means the defaults.
    pub identity_files: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub identities_only: bool,
    pub use_agent: bool,
    /// Keys handed over in memory (the mobile app's), tried first.
    pub keys: Vec<Arc<PrivateKey>>,
    pub prompter: Arc<dyn Prompter>,
}

impl AuthContext {
    fn identity_paths(&self) -> Vec<PathBuf> {
        if !self.identity_files.is_empty() {
            return self.identity_files.clone();
        }
        let Some(home) = &self.home else {
            return Vec::new();
        };
        DEFAULT_IDENTITIES
            .iter()
            .map(|n| home.join(".ssh").join(n))
            .filter(|p| p.exists())
            .collect()
    }
}

/// What a method left behind.
enum Outcome {
    Done,
    /// Not authenticated (yet): these are the methods the server will still
    /// take.
    Continue(MethodSet),
}

fn outcome(r: AuthResult) -> Outcome {
    match r {
        AuthResult::Success => Outcome::Done,
        AuthResult::Failure {
            remaining_methods, ..
        } => Outcome::Continue(remaining_methods),
    }
}

pub(crate) async fn authenticate<H: client::Handler>(
    h: &mut client::Handle<H>,
    ctx: &AuthContext,
) -> Result<()> {
    let mut remaining = match outcome(h.authenticate_none(&ctx.user).await?) {
        Outcome::Done => return Ok(()),
        Outcome::Continue(m) => m,
    };
    // Which hash an RSA key signs with: whatever the server's
    // server-sig-algs names first of SHA-512 and SHA-256, else SHA-1.
    let rsa_hash = h.best_supported_rsa_hash().await.ok().flatten().flatten();
    let (mut tried_keys, mut tried_kbd, mut tried_password) = (false, false, false);
    loop {
        let step = if remaining.contains(&MethodKind::PublicKey) && !tried_keys {
            tried_keys = true;
            public_keys(h, ctx, rsa_hash, remaining.clone()).await?
        } else if remaining.contains(&MethodKind::KeyboardInteractive) && !tried_kbd {
            tried_kbd = true;
            keyboard_interactive(h, ctx).await?
        } else if remaining.contains(&MethodKind::Password) && !tried_password {
            tried_password = true;
            password(h, ctx, remaining.clone()).await?
        } else {
            break;
        };
        match step {
            Outcome::Done => return Ok(()),
            Outcome::Continue(m) => remaining = m,
        }
    }
    let names: Vec<&str> = remaining.iter().map(<&'static str>::from).collect();
    bail!(
        "{}@{}: Permission denied ({}).",
        ctx.user,
        ctx.host,
        if names.is_empty() {
            "no methods left".to_string()
        } else {
            names.join(",")
        }
    )
}

fn hash_for(alg: &Algorithm, rsa_hash: Option<HashAlg>) -> Option<HashAlg> {
    matches!(alg, Algorithm::Rsa { .. })
        .then_some(rsa_hash)
        .flatten()
}

/// `last` starts as what the server listed before any key was tried, so a
/// client with no keys to offer hands back the server's full list and the
/// other methods still get their turn.
async fn public_keys<H: client::Handler>(
    h: &mut client::Handle<H>,
    ctx: &AuthContext,
    rsa_hash: Option<HashAlg>,
    mut last: MethodSet,
) -> Result<Outcome> {
    let mut offered: Vec<PublicKey> = Vec::new();
    let seen =
        |offered: &[PublicKey], k: &PublicKey| offered.iter().any(|o| o.key_data() == k.key_data());

    for key in &ctx.keys {
        let hash = hash_for(&key.algorithm(), rsa_hash);
        offered.push(key.public_key().clone());
        let r = h
            .authenticate_publickey(&ctx.user, PrivateKeyWithHashAlg::new(key.clone(), hash))
            .await?;
        match outcome(r) {
            Outcome::Done => return Ok(Outcome::Done),
            Outcome::Continue(m) => last = m,
        }
        if !last.contains(&MethodKind::PublicKey) {
            return Ok(Outcome::Continue(last));
        }
    }

    let paths = ctx.identity_paths();
    let files: Vec<(PathBuf, KeyFile)> = paths
        .iter()
        .filter_map(|p| KeyFile::read(p).map(|k| (p.clone(), k)))
        .collect();

    if ctx.use_agent {
        if let Some(mut agent) = connect_agent().await {
            let identities = agent.request_identities().await.unwrap_or_else(|e| {
                log::debug!("the SSH agent would not list its keys: {e}");
                Vec::new()
            });
            for identity in identities {
                // Certificates are not used; a plain key is.
                let AgentIdentity::PublicKey { key, comment } = &identity else {
                    continue;
                };
                if ctx.identities_only
                    && !files
                        .iter()
                        .any(|(_, f)| f.public().is_some_and(|p| p.key_data() == key.key_data()))
                {
                    continue;
                }
                if seen(&offered, key) {
                    continue;
                }
                offered.push(key.clone());
                log::debug!("offering agent key {comment}");
                let hash = hash_for(&key.algorithm(), rsa_hash);
                match h
                    .authenticate_publickey_with(&ctx.user, key.clone(), hash, &mut agent)
                    .await
                {
                    Ok(r) => match outcome(r) {
                        Outcome::Done => return Ok(Outcome::Done),
                        Outcome::Continue(m) => last = m,
                    },
                    Err(e) => log::debug!("the agent could not sign with {comment}: {e:?}"),
                }
                if !last.contains(&MethodKind::PublicKey) {
                    return Ok(Outcome::Continue(last));
                }
            }
        }
    }

    for (path, file) in files {
        let r = match file {
            KeyFile::Probe(public) => {
                if seen(&offered, &public) {
                    continue;
                }
                offered.push(public.clone());
                log::debug!("offering key file {}", path.display());
                let hash = hash_for(&public.algorithm(), rsa_hash);
                let mut signer = FileSigner {
                    path: path.clone(),
                    prompter: ctx.prompter.clone(),
                };
                match h
                    .authenticate_publickey_with(&ctx.user, public, hash, &mut signer)
                    .await
                {
                    Ok(r) => r,
                    Err(SignError::Send) => bail!("the connection closed during authentication"),
                    Err(SignError::Declined) => continue,
                    Err(SignError::Failed(e)) => {
                        log::warn!("not using {}: {e}", path.display());
                        continue;
                    }
                }
            }
            // No public half to offer without decrypting: ask first, as
            // OpenSSH does for such a key.
            KeyFile::Eager => {
                let prompter = ctx.prompter.clone();
                let p = path.clone();
                let key =
                    match tokio::task::spawn_blocking(move || load_private_key(&p, &*prompter))
                        .await
                        .map_err(|e| anyhow!("{e}"))?
                    {
                        Ok(k) => Arc::new(k),
                        Err(SignError::Failed(e)) => {
                            log::warn!("not using {}: {e}", path.display());
                            continue;
                        }
                        Err(_) => continue,
                    };
                if seen(&offered, key.public_key()) {
                    continue;
                }
                offered.push(key.public_key().clone());
                let hash = hash_for(&key.algorithm(), rsa_hash);
                h.authenticate_publickey(&ctx.user, PrivateKeyWithHashAlg::new(key, hash))
                    .await?
            }
        };
        match outcome(r) {
            Outcome::Done => return Ok(Outcome::Done),
            Outcome::Continue(m) => last = m,
        }
        if !last.contains(&MethodKind::PublicKey) {
            break;
        }
    }
    Ok(Outcome::Continue(last))
}

/// A key file, as far as it can be read without its passphrase.
enum KeyFile {
    /// The public half is known (from the file itself, which the OpenSSH
    /// format keeps in the clear, or from the `.pub` beside it).
    Probe(PublicKey),
    /// An encrypted key in an older format with no `.pub`: the public half
    /// only comes out of the decrypted key.
    Eager,
}

impl KeyFile {
    fn read(path: &Path) -> Option<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => Zeroizing::new(t),
            Err(e) => {
                log::debug!("not reading {}: {e}", path.display());
                return None;
            }
        };
        if let Ok(k) = PrivateKey::from_openssh(text.as_bytes()) {
            return Some(Self::Probe(k.public_key().clone()));
        }
        if let Ok(k) = russh::keys::decode_secret_key(&text, None) {
            return Some(Self::Probe(k.public_key().clone()));
        }
        let mut pub_path = path.as_os_str().to_owned();
        pub_path.push(".pub");
        if let Some(public) = std::fs::read_to_string(&pub_path)
            .ok()
            .and_then(|t| PublicKey::from_openssh(t.trim()).ok())
        {
            return Some(Self::Probe(public));
        }
        if text.contains("ENCRYPTED") {
            return Some(Self::Eager);
        }
        log::warn!("{} is not a key this client can read", path.display());
        None
    }

    fn public(&self) -> Option<&PublicKey> {
        match self {
            Self::Probe(p) => Some(p),
            Self::Eager => None,
        }
    }
}

/// Signs with a key file once the server has said it would take it, asking
/// for the passphrase then and not before.
struct FileSigner {
    path: PathBuf,
    prompter: Arc<dyn Prompter>,
}

#[derive(Debug)]
enum SignError {
    /// The connection went away.
    Send,
    /// The user cancelled the passphrase.
    Declined,
    Failed(String),
}

impl From<russh::SendError> for SignError {
    fn from(_: russh::SendError) -> Self {
        Self::Send
    }
}

impl Signer for FileSigner {
    type Error = SignError;

    fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        hash_alg: Option<HashAlg>,
        mut to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let path = self.path.clone();
        let prompter = self.prompter.clone();
        async move {
            let key = tokio::task::spawn_blocking(move || load_private_key(&path, &*prompter))
                .await
                .map_err(|e| SignError::Failed(e.to_string()))??;
            let signature =
                sign(&key, hash_alg, &to_sign).map_err(|e| SignError::Failed(e.to_string()))?;
            signature
                .encode(&mut to_sign)
                .map_err(|e| SignError::Failed(e.to_string()))?;
            Ok(to_sign)
        }
    }
}

/// Read and, if need be, decrypt a key file, asking for its passphrase up to
/// [`ATTEMPTS`] times. Runs on a blocking thread: it waits for the user.
fn load_private_key(path: &Path, prompter: &dyn Prompter) -> Result<PrivateKey, SignError> {
    let text = Zeroizing::new(
        std::fs::read_to_string(path).map_err(|e| SignError::Failed(e.to_string()))?,
    );
    match russh::keys::decode_secret_key(&text, None) {
        Ok(k) => return Ok(k),
        Err(russh::keys::Error::KeyIsEncrypted) => {}
        // Some formats say "encrypted" only by failing to decode without a
        // passphrase; ask anyway, and let a wrong answer say so.
        Err(e) if text.contains("ENCRYPTED") => log::debug!("{}: {e}", path.display()),
        Err(e) => return Err(SignError::Failed(e.to_string())),
    }
    let mut prompt = format!("Enter passphrase for key '{}':", path.display());
    for _ in 0..ATTEMPTS {
        let Some(passphrase) = prompter.secret(&prompt, false) else {
            return Err(SignError::Declined);
        };
        if passphrase.is_empty() {
            return Err(SignError::Declined);
        }
        match russh::keys::decode_secret_key(&text, Some(&passphrase)) {
            Ok(k) => return Ok(k),
            Err(e) => {
                log::debug!("{}: {e}", path.display());
                prompt = format!("Bad passphrase, try again for '{}':", path.display());
            }
        }
    }
    Err(SignError::Failed("too many wrong passphrases".into()))
}

/// The SSH signature blob for `data`, as russh itself produces it when it
/// holds a key: RSA with the negotiated hash, everything else as its type
/// dictates.
fn sign(
    key: &PrivateKey,
    hash_alg: Option<HashAlg>,
    data: &[u8],
) -> Result<Vec<u8>, russh::keys::ssh_key::Error> {
    use russh::keys::signature::Signer as _;
    let signature: russh::keys::ssh_key::Signature = match key.key_data() {
        KeypairData::Rsa(rsa) => (rsa, hash_alg).try_sign(data)?,
        keypair => keypair.try_sign(data)?,
    };
    let mut blob = Vec::new();
    signature.encode(&mut blob)?;
    Ok(blob)
}

/// The user's agent, if there is one to reach.
async fn connect_agent(
) -> Option<AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>>> {
    #[cfg(unix)]
    {
        std::env::var_os("SSH_AUTH_SOCK")?;
        match AgentClient::connect_env().await {
            Ok(a) => Some(a.dynamic()),
            Err(e) => {
                log::debug!("no SSH agent: {e}");
                None
            }
        }
    }
    #[cfg(windows)]
    {
        // Windows' own OpenSSH agent first, then Pageant.
        if let Ok(a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            return Some(a.dynamic());
        }
        match AgentClient::connect_pageant().await {
            Ok(a) => Some(a.dynamic()),
            Err(e) => {
                log::debug!("no SSH agent: {e}");
                None
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

async fn keyboard_interactive<H: client::Handler>(
    h: &mut client::Handle<H>,
    ctx: &AuthContext,
) -> Result<Outcome> {
    let mut response = h
        .authenticate_keyboard_interactive_start(&ctx.user, None::<String>)
        .await?;
    for _ in 0..MAX_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(Outcome::Done),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods, ..
            } => return Ok(Outcome::Continue(remaining_methods)),
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let prompter = ctx.prompter.clone();
                let answers = tokio::task::spawn_blocking(move || {
                    let text: Vec<&str> = [name.trim(), instructions.trim()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !text.is_empty() {
                        prompter.show(&text.join("\n"));
                    }
                    prompts
                        .iter()
                        .map(|p| prompter.secret(&p.prompt, p.echo))
                        .collect::<Option<Vec<_>>>()
                })
                .await
                .map_err(|e| anyhow!("{e}"))?;
                let Some(answers) = answers else {
                    return Err(Cancelled.into());
                };
                response = h
                    .authenticate_keyboard_interactive_respond(
                        answers.iter().map(|a| a.to_string()).collect(),
                    )
                    .await?;
            }
        }
    }
    bail!("the server kept asking keyboard-interactive questions; giving up")
}

async fn password<H: client::Handler>(
    h: &mut client::Handle<H>,
    ctx: &AuthContext,
    mut last: MethodSet,
) -> Result<Outcome> {
    let mut prompt = format!("{}@{}'s password:", ctx.user, ctx.host);
    for _ in 0..ATTEMPTS {
        let prompter = ctx.prompter.clone();
        let p = prompt.clone();
        let Some(secret) = tokio::task::spawn_blocking(move || prompter.secret(&p, false))
            .await
            .map_err(|e| anyhow!("{e}"))?
        else {
            return Err(Cancelled.into());
        };
        match h.authenticate_password(&ctx.user, secret.as_str()).await? {
            AuthResult::Success => return Ok(Outcome::Done),
            AuthResult::Failure {
                remaining_methods,
                partial_success,
            } => {
                if partial_success || !remaining_methods.contains(&MethodKind::Password) {
                    return Ok(Outcome::Continue(remaining_methods));
                }
                last = remaining_methods;
                prompt = format!(
                    "Permission denied, please try again.\n{}@{}'s password:",
                    ctx.user, ctx.host
                );
            }
        }
    }
    Ok(Outcome::Continue(last))
}
