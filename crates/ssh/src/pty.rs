//! A program on the server with a terminal of its own: a login shell, or a
//! command such as `rterm attach main`.
//!
//! The channel is pumped by the connection's runtime, as forwards are:
//! output arrives as [`PtyEvent`]s on a channel any thread can wait on, and
//! input, resizes and closing go to the pump in order, so a caller never
//! blocks on the network to type.

use std::sync::Arc;

use anyhow::{anyhow, Result};
use crossbeam_channel::Receiver;
use russh::ChannelMsg;
use tokio::sync::mpsc;

use crate::session::Session;

/// Something the program on the far end did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyEvent {
    /// What it wrote to its terminal.
    Output(Vec<u8>),
    /// It exited, with this status. [`PtyEvent::Closed`] follows.
    Exited(u32),
    /// The server would not start it, or give it a terminal.
    Refused,
    /// The host closed the channel: the program is over, or was never
    /// started. Nothing follows.
    Closed,
    /// The connection ended with the channel still open: the network, or
    /// the server, went away, and the program may still be running.
    /// Nothing follows.
    Lost,
}

enum Command {
    Write(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

/// A terminal on the server, and the program in it.
pub struct PtyChannel {
    events: Receiver<PtyEvent>,
    commands: mpsc::UnboundedSender<Command>,
}

impl std::fmt::Debug for PtyChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyChannel").finish_non_exhaustive()
    }
}

impl PtyChannel {
    /// What the program does, in order. Disconnected once it is closed and
    /// everything before has been taken.
    pub fn events(&self) -> &Receiver<PtyEvent> {
        &self.events
    }

    /// Type: these bytes go to the program as if from its keyboard.
    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.commands
            .send(Command::Write(data.to_vec()))
            .map_err(|_| anyhow!("the terminal is closed"))
    }

    /// The terminal is now `cols` by `rows` characters.
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.commands.send(Command::Resize { cols, rows });
    }

    /// Hang up. The program sees its terminal go, as when a window closes.
    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }
}

impl Drop for PtyChannel {
    fn drop(&mut self) {
        self.close();
    }
}

impl Session {
    /// Start `command` -- or, with `None`, the account's login shell -- in
    /// a terminal of type `term` (such as `xterm-256color`), `cols` by
    /// `rows` characters. Blocks until the channel is open; must not be
    /// called from inside an async runtime.
    pub fn open_pty(
        &self,
        command: Option<&str>,
        term: &str,
        cols: u16,
        rows: u16,
    ) -> Result<PtyChannel> {
        let parts = self.parts();
        let term = term.to_string();
        let command = command.map(str::to_string);
        let channel = self.runtime().block_on(async {
            let channel = parts.open_session().await?;
            channel
                .request_pty(true, &term, u32::from(cols), u32::from(rows), 0, 0, &[])
                .await?;
            match &command {
                Some(command) => channel.exec(true, command.as_str()).await?,
                None => channel.request_shell(true).await?,
            }
            Ok::<_, russh::Error>(channel)
        })?;
        let (events_tx, events) = crossbeam_channel::unbounded();
        let (commands, mut commands_rx) = mpsc::unbounded_channel();
        let (mut read, write) = channel.split();
        let keep: Arc<dyn Send + Sync> = parts;
        self.runtime().spawn(async move {
            // The connection stays up while its terminal is open.
            let _keep = keep;
            let mut listening = true;
            loop {
                tokio::select! {
                    msg = read.wait() => match msg {
                        Some(ChannelMsg::Data { data }) => {
                            let _ = events_tx.send(PtyEvent::Output(data.to_vec()));
                        }
                        // Nothing comes on stderr with a terminal, but if it
                        // does it is for the screen too.
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            let _ = events_tx.send(PtyEvent::Output(data.to_vec()));
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            let _ = events_tx.send(PtyEvent::Exited(exit_status));
                        }
                        Some(ChannelMsg::Failure) => {
                            let _ = events_tx.send(PtyEvent::Refused);
                        }
                        Some(ChannelMsg::Close) => {
                            let _ = events_tx.send(PtyEvent::Closed);
                            return;
                        }
                        None => break,
                        Some(_) => {}
                    },
                    command = commands_rx.recv(), if listening => match command {
                        // A write that fails is a connection that has gone;
                        // the read side says so next.
                        Some(Command::Write(data)) => {
                            let _ = write.data(&data[..]).await;
                        }
                        Some(Command::Resize { cols, rows }) => {
                            let _ = write
                                .window_change(u32::from(cols), u32::from(rows), 0, 0)
                                .await;
                        }
                        // Hung up, or its owner went: close, and take what
                        // the server sends until it agrees.
                        Some(Command::Close) | None => {
                            listening = false;
                            let _ = write.eof().await;
                            let _ = write.close().await;
                        }
                    },
                }
            }
            let _ = events_tx.send(PtyEvent::Lost);
        });
        Ok(PtyChannel { events, commands })
    }
}
