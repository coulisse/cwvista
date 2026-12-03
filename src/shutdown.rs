//! A shared "please stop" request, raised once and observed by many threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A one-way stop request that clones share. Used for program shutdown (signals,
/// errors, end of input), for "input threads may finish" and for Esc.
#[derive(Clone, Default)]
pub struct Shutdown(Arc<AtomicBool>);

impl Shutdown {
    /// Ask every holder of this request to stop.
    pub fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Withdraw the request, to reuse it for the next operation.
    pub fn clear(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// The underlying flag, for APIs that take a plain `AtomicBool`.
    pub fn as_atomic(&self) -> &AtomicBool {
        &self.0
    }

    /// A shared handle to the flag, for APIs that need ownership (signal handlers).
    pub fn to_arc(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_the_request_and_it_can_be_cleared() {
        let shutdown = Shutdown::default();
        let other = shutdown.clone();
        assert!(!other.is_requested());
        shutdown.request();
        assert!(other.is_requested());
        assert!(other.as_atomic().load(Ordering::Relaxed));
        other.clear();
        assert!(!shutdown.is_requested());
    }
}
