use tokio::sync::{Mutex, Notify};

/// Background work, one piece at a time, that the end of a session can stop.
#[derive(Default)]
pub(super) struct Interruptible {
    running: Mutex<()>,
    interrupted: Notify,
}

impl Interruptible {
    /// Runs `work` to its end, or to the next `interrupt`: then `None`. `work` must read the
    /// session itself, since ending one interrupts only after clearing it.
    pub(super) async fn run<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let _running = self.running.lock().await;
        let interrupted = self.interrupted.notified();
        tokio::pin!(interrupted);
        interrupted.as_mut().enable();
        tokio::select! {
            biased;
            () = interrupted => None,
            done = work => Some(done),
        }
    }

    /// Stops the work under way and waits until it has stopped.
    pub(super) async fn interrupt(&self) {
        self.interrupted.notify_waiters();
        drop(self.running.lock().await);
    }
}
