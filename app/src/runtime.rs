//! Process-wide tokio runtime for `bili-api` work.
//!
//! GTK objects stay on the main thread. Network futures run on `bili-net`
//! workers. Never `block_on` from a GTK callback.

use std::future::Future;
use std::sync::OnceLock;

pub fn handle() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("bili-net")
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(bili_api::Client::scope_identity(fut))
}

/// Capture the identity at the GTK action, before the main loop can defer
/// submitting the first request or split a batch across multiple awaits.
pub fn spawn_for_identity(future: impl Future<Output = ()> + 'static) {
    gtk4::glib::spawn_future_local(bili_api::Client::scope_identity(future));
}

pub fn spawn_blocking<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    handle().spawn_blocking(f)
}
