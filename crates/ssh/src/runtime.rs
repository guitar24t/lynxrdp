//! The async runtime the SSH connections run on.
//!
//! One per process, made on first use and never torn down: two worker
//! threads are plenty for a handful of SSH connections, whose work is
//! encryption and waiting. Callers stay synchronous and use
//! [`tokio::runtime::Handle::block_on`] from their own threads, which must
//! not themselves be runtime threads -- nothing in the client is.

use std::sync::OnceLock;

use tokio::runtime::{Builder, Handle, Runtime};

pub(crate) fn handle() -> Handle {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("lynxrdp-ssh")
                .enable_all()
                .build()
                // Without a runtime there is no SSH at all, and the only way
                // to get here is the OS refusing two threads.
                .expect("starting the SSH runtime")
        })
        .handle()
        .clone()
}
