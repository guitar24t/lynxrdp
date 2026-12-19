//! SSH's questions, answered in the owning application's window.
//!
//! On macOS one application hosts the connection manager and every session
//! window, so a question from any of its SSH connections is shown as a modal
//! in the manager window rather than in an application of its own. The
//! connections run on worker threads; each hands its question over through a
//! [`BrokerPrompter`], which queues it and wakes the event loop, and waits for
//! the answer. The UI thread picks questions up in [`Broker::poll`] and shows
//! them in [`Broker::show`]. Nothing crosses a process boundary, so there is
//! no socket for another user of the machine to find.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use lynxrdp_ssh::{HostKeyQuestion, Prompter, Zeroizing};

/// How long a question stays up before it counts as declined. Long enough to
/// fetch a phone for a code; short enough that a connection somebody walked
/// away from does not hang on for ever.
const PATIENCE: Duration = Duration::from_secs(300);

/// Questions waiting to be shown. A handful of connections at once at most.
const QUEUE: usize = 8;

struct Request {
    prompt: String,
    kind: Kind,
    reply: Sender<Option<String>>,
    deadline: Instant,
}

/// The broker this process is running, if it is running one.
///
/// A process-wide fact rather than a value threaded to each caller because
/// the callers are not one code path: a desktop connection and the Running
/// Desktops window each make their own SSH connection, and `crate::prompt`
/// reads this so both ask here. Tagged with the broker's id, so a broker
/// being dropped clears only its own entry.
static ACTIVE: Mutex<Option<(u64, BrokerPrompter)>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The running broker's prompter, if there is a broker.
pub fn active() -> Option<BrokerPrompter> {
    ACTIVE
        .lock()
        .ok()
        .and_then(|a| a.as_ref().map(|(_, p)| p.clone()))
}

/// Asks through the broker. Called on a connection's worker thread; blocks
/// until the user answers, cancels, or [`PATIENCE`] runs out.
#[derive(Clone)]
pub struct BrokerPrompter {
    tx: Sender<Request>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl BrokerPrompter {
    fn ask(&self, prompt: String, kind: Kind) -> Option<String> {
        let (reply, answer) = crossbeam_channel::bounded(1);
        let request = Request {
            prompt,
            kind,
            reply,
            deadline: Instant::now() + PATIENCE,
        };
        self.tx.send_timeout(request, Duration::from_secs(5)).ok()?;
        (self.wake)();
        answer
            .recv_timeout(PATIENCE + Duration::from_secs(5))
            .ok()
            .flatten()
    }
}

impl Prompter for BrokerPrompter {
    fn secret(&self, prompt: &str, _echo: bool) -> Option<Zeroizing<String>> {
        self.ask(prompt.to_string(), Kind::Secret)
            .map(Zeroizing::new)
    }

    fn confirm_host_key(&self, question: &HostKeyQuestion) -> bool {
        self.confirm(&question.text())
    }

    fn confirm(&self, text: &str) -> bool {
        self.ask(text.to_string(), Kind::Confirm).as_deref() == Some(YES)
    }

    fn choose(&self, question: &str, choices: &[String]) -> Option<usize> {
        let answer = self.ask(super::choice_prompt(question, choices), Kind::Choose)?;
        answer
            .trim()
            .parse()
            .ok()
            .filter(|&i: &usize| i < choices.len())
    }
}

pub struct Broker {
    id: u64,
    rx: Receiver<Request>,
    current: Option<(Ask, Sender<Option<String>>, Instant)>,
}

impl Broker {
    /// Start a broker; `wake` is how a question arriving on another thread
    /// gets the event loop to call [`Broker::poll`].
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(QUEUE);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let prompter = BrokerPrompter {
            tx,
            wake: Arc::new(wake),
        };
        if let Ok(mut active) = ACTIVE.lock() {
            *active = Some((id, prompter));
        }
        Self {
            id,
            rx,
            current: None,
        }
    }

    /// Decline the question on screen, if there is one.
    pub fn cancel(&mut self) -> bool {
        if let Some((_, reply, _)) = self.current.take() {
            let _ = reply.send(None);
            return true;
        }
        false
    }

    /// Take the next question if none is showing. True if one was taken,
    /// which is the caller's cue to bring the window forward.
    pub fn poll(&mut self) -> bool {
        if self
            .current
            .as_ref()
            .is_some_and(|(_, _, deadline)| Instant::now() >= *deadline)
        {
            self.cancel();
        }
        if self.current.is_none() {
            if let Ok(request) = self.rx.try_recv() {
                let ask = Ask {
                    kind: request.kind,
                    prompt: request.prompt,
                    secret: String::new(),
                    focused: false,
                    answer: Default::default(),
                    embedded: true,
                    completed: false,
                };
                self.current = Some((ask, request.reply, request.deadline));
                return true;
            }
        }
        false
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        let Some((ask, _, _)) = self.current.as_mut() else {
            return;
        };
        egui::Modal::new(egui::Id::new("ssh-authentication")).show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.set_max_height(height_for(&ask.prompt, ask.kind));
            ui.heading("SSH authentication");
            ask.prompt_ui(ui);
            ui.add_space(12.0);
            ask.actions_ui(ui);
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                ask.finish(ctx, None);
            }
        });
        if ask.completed {
            let (ask, reply, _) = self.current.take().unwrap();
            let answer = ask.answer.lock().ok().and_then(|mut a| a.take());
            let _ = reply.send(answer);
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        // Only our own entry: a later broker may have replaced it.
        if let Ok(mut active) = ACTIVE.lock() {
            if active.as_ref().is_some_and(|(id, _)| *id == self.id) {
                *active = None;
            }
        }
        // Anyone still waiting is told no rather than left to time out.
        self.cancel();
        while let Ok(request) = self.rx.try_recv() {
            let _ = request.reply.send(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// `ACTIVE` is process-wide, so tests that create a broker take turns.
    static TURN: Mutex<()> = Mutex::new(());

    /// Answer whatever is showing, as a click on the dialog would.
    fn answer_current(broker: &mut Broker, answer: Option<&str>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while broker.current.is_none() {
            broker.poll();
            assert!(Instant::now() < deadline, "the question never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        let ctx = egui::Context::default();
        broker
            .current
            .as_mut()
            .unwrap()
            .0
            .finish(&ctx, answer.map(str::to_string));
        let _ = ctx.run(Default::default(), |ctx| broker.show(ctx));
        assert!(broker.current.is_none(), "the answer was delivered");
    }

    #[test]
    fn questions_from_another_thread_are_shown_here_and_answered() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let woken = Arc::new(AtomicUsize::new(0));
        let w = woken.clone();
        let mut broker = Broker::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        let prompter = active().expect("a running broker is the active one");

        let p = prompter.clone();
        let asking = std::thread::spawn(move || p.secret("Password:", false));
        answer_current(&mut broker, Some("hunter2"));
        assert_eq!(
            asking.join().unwrap().as_deref().map(String::as_str),
            Some("hunter2")
        );

        let p = prompter.clone();
        let asking = std::thread::spawn(move || p.secret("Code:", true));
        answer_current(&mut broker, None);
        assert!(asking.join().unwrap().is_none(), "a cancel is no answer");

        let question = HostKeyQuestion {
            host: "desk".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
        };
        let p = prompter.clone();
        let q = question.clone();
        let asking = std::thread::spawn(move || p.confirm_host_key(&q));
        let deadline = Instant::now() + Duration::from_secs(5);
        while broker.current.is_none() {
            broker.poll();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            broker.current.as_ref().unwrap().0.kind,
            Kind::Confirm,
            "a host key question is a yes or no, whatever its wording"
        );
        answer_current(&mut broker, Some(YES));
        assert!(asking.join().unwrap());

        assert!(
            woken.load(Ordering::SeqCst) >= 3,
            "each question woke the loop"
        );
    }

    #[test]
    fn a_dropped_broker_answers_no_and_stops_being_active() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let broker = Broker::new(|| {});
        let prompter = active().unwrap();
        let asking = std::thread::spawn(move || prompter.secret("Password:", false));
        std::thread::sleep(Duration::from_millis(100));
        drop(broker);
        assert!(asking.join().unwrap().is_none());
        assert!(active().is_none());
    }
}
