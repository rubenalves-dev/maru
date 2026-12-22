use std::future::Future;

use tokio::sync::watch;

use crate::error::{FrameworkError, FrameworkResult};

/// A cloneable, cheap handle for cooperative cancellation.
///
/// One token is created per request. It is cancelled automatically when the
/// request deadline elapses or the server starts graceful shutdown. Clone it
/// via [`Context::token`] into spawned tasks and domain/repository calls, and
/// poll [`CancellationToken::is_cancelled`] (or await
/// [`CancellationToken::cancelled`]) to stop early.
#[derive(Clone)]
pub struct CancellationToken {
    tx: watch::Sender<bool>,
    rx: watch::Receiver<bool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self { tx, rx }
    }

    /// Triggers cancellation. Idempotent.
    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// A receiver that yields `true` once the token is cancelled.
    pub fn cancelled(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }

    /// Resolves once the token is cancelled.
    pub async fn wait(&self) {
        wait_cancelled(self.rx.clone()).await;
    }

    /// Returns `504 request_cancelled` if the token has been cancelled.
    pub fn check(&self) -> FrameworkResult<()> {
        if self.is_cancelled() {
            Err(FrameworkError::gateway_timeout(
                "request_cancelled",
                "Request was cancelled",
            ))
        } else {
            Ok(())
        }
    }

    /// Runs `future` unless the token is cancelled first, in which case `None`
    /// is returned and the future is dropped.
    pub async fn run_until_cancelled<F: Future>(&self, future: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            _ = self.wait() => None,
            output = future => Some(output),
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) async fn wait_cancelled(mut rx: watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    loop {
        match rx.changed().await {
            Ok(()) => {
                if *rx.borrow() {
                    return;
                }
            }
            Err(_) => std::future::pending::<()>().await,
        }
    }
}
