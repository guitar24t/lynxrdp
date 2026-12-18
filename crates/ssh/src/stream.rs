//! An SSH channel as a blocking, socket-like stream.
//!
//! The protocol client was written against a `TcpStream`: it clones the
//! handle for a reader thread, bounds the handshake with read and write
//! timeouts, and wakes its blocked reader by shutting the stream down. A
//! [`ChannelStream`] does each of those things the same way over a channel of
//! an SSH connection, with no socket at all -- which is the point, since a
//! local socket is something another user of the machine could reach.
//!
//! Incoming data is pumped off the channel by a task into a bounded queue.
//! When the queue is full the task stops reading the channel, russh's own
//! bounded buffers fill behind it, and the server stops being sent window: a
//! reader that falls behind slows the sender rather than growing memory.
//! Writes wait for channel window in the same way, so the protocol client's
//! write timeout is what bounds a stalled link, exactly as on a socket.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use russh::client::Msg;
use russh::{Channel, ChannelMsg, ChannelWriteHalf};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Channel messages buffered ahead of the reader. Each is at most one SSH
/// packet (32 KiB by default), so this bounds the queue at about 2 MiB.
const QUEUE: usize = 64;

/// The most one `write` call sends. A larger buffer is written in part, as a
/// socket may, and the caller's `write_all` loops.
const MAX_WRITE: usize = 256 * 1024;

/// One direction-independent handle on an open channel. Clones share it, as
/// clones of a socket share the socket.
#[derive(Clone)]
pub struct ChannelStream {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ChannelStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelStream").finish_non_exhaustive()
    }
}

struct Inner {
    rt: Handle,
    read: Mutex<ReadSide>,
    /// Serialises writers, so two threads' writes cannot interleave packets.
    write_lock: Mutex<()>,
    write: Arc<ChannelWriteHalf<Msg>>,
    read_timeout: Mutex<Option<Duration>>,
    write_timeout: Mutex<Option<Duration>>,
    /// Set by a read shutdown; a blocked read wakes and sees end of stream.
    read_shut: watch::Sender<bool>,
    write_shut: AtomicBool,
    pump: JoinHandle<()>,
    /// Whatever must outlive the channel: the SSH connection it belongs to,
    /// and any jump connections under that.
    _keep: Arc<dyn Send + Sync>,
}

struct ReadSide {
    rx: mpsc::Receiver<Bytes>,
    /// What is left of the last message after a short read.
    pending: Bytes,
    eof: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ChannelStream {
    pub(crate) fn new(channel: Channel<Msg>, rt: Handle, keep: Arc<dyn Send + Sync>) -> Self {
        let (mut read_half, write_half) = channel.split();
        let (tx, rx) = mpsc::channel::<Bytes>(QUEUE);
        let pump = rt.spawn(async move {
            while let Some(msg) = read_half.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        if tx.send(data).await.is_err() {
                            break;
                        }
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
            // Dropping `tx` here is what the reader sees as end of stream.
        });
        Self {
            inner: Arc::new(Inner {
                rt,
                read: Mutex::new(ReadSide {
                    rx,
                    pending: Bytes::new(),
                    eof: false,
                }),
                write_lock: Mutex::new(()),
                write: Arc::new(write_half),
                read_timeout: Mutex::new(None),
                write_timeout: Mutex::new(None),
                read_shut: watch::Sender::new(false),
                write_shut: AtomicBool::new(false),
                pump,
                _keep: keep,
            }),
        }
    }

    /// Another handle on the same channel, as `TcpStream::try_clone`.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(self.clone())
    }

    /// As on a socket: `None` waits for ever, and a zero duration is refused.
    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        *lock(&self.inner.read_timeout) = nonzero(d)?;
        Ok(())
    }

    /// As [`Self::set_read_timeout`], for writes.
    pub fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        *lock(&self.inner.write_timeout) = nonzero(d)?;
        Ok(())
    }

    /// Stop reading, writing or both. Shutting the read side wakes a reader
    /// blocked in [`Read::read`], which then returns end of stream; shutting
    /// the write side sends EOF, and both closes the channel.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if matches!(how, Shutdown::Read | Shutdown::Both) {
            self.inner.read_shut.send_replace(true);
        }
        if matches!(how, Shutdown::Write | Shutdown::Both)
            && !self.inner.write_shut.swap(true, Ordering::SeqCst)
        {
            let w = self.inner.write.clone();
            let close = how == Shutdown::Both;
            self.inner.rt.spawn(async move {
                let _ = w.eof().await;
                if close {
                    let _ = w.close().await;
                }
            });
        }
        Ok(())
    }
}

fn nonzero(d: Option<Duration>) -> io::Result<Option<Duration>> {
    if d == Some(Duration::ZERO) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot set a 0 duration timeout",
        ));
    }
    Ok(d)
}

impl Inner {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut side = lock(&self.read);
        loop {
            if !side.pending.is_empty() {
                let n = buf.len().min(side.pending.len());
                buf[..n].copy_from_slice(&side.pending.split_to(n));
                return Ok(n);
            }
            if side.eof || *self.read_shut.borrow() {
                return Ok(0);
            }
            let timeout = *lock(&self.read_timeout);
            let mut shut = self.read_shut.subscribe();
            let rx = &mut side.rx;
            let next = self.rt.block_on(async {
                let next = async {
                    tokio::select! {
                        m = rx.recv() => Some(m),
                        _ = shut.wait_for(|s| *s) => None,
                    }
                };
                match timeout {
                    Some(t) => tokio::time::timeout(t, next).await.ok(),
                    None => Some(next.await),
                }
            });
            match next {
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out reading from the SSH channel",
                    ))
                }
                // Shut down while waiting.
                Some(None) => return Ok(0),
                Some(Some(None)) => side.eof = true,
                Some(Some(Some(data))) => side.pending = data,
            }
        }
    }

    fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if self.write_shut.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the SSH channel was shut down for writing",
            ));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let _one_writer = lock(&self.write_lock);
        let n = buf.len().min(MAX_WRITE);
        let data = Bytes::copy_from_slice(&buf[..n]);
        let timeout = *lock(&self.write_timeout);
        let w = &self.write;
        self.rt.block_on(async {
            let send = w.data_bytes(data);
            let sent = match timeout {
                Some(t) => tokio::time::timeout(t, send).await.map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out writing to the SSH channel",
                    )
                })?,
                None => send.await,
            };
            sent.map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e.to_string()))
        })?;
        Ok(n)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.pump.abort();
        let w = self.write.clone();
        self.rt.spawn(async move {
            let _ = w.close().await;
        });
    }
}

impl Read for ChannelStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Read for &ChannelStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for ChannelStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for &ChannelStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
