//! Notifications and completion point shared by the platform memory feeds.
use super::ffi::VkSemaphore;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Given(u64, u64),
    /// `[at, at + len)` is bound to the piece `[from, from + len)` holds: a page that takes
    /// `from`'s shadow is not sent whole over what the card wrote through `from`.
    Joined {
        at: u64,
        from: u64,
        len: u64,
    },
    Fresh(u64, u64),
    Taken(u64, u64),
    /// The CPU rewrote `[at, end)`, even where the bytes match the shadow.
    Announced {
        at: u64,
        end: u64,
    },
}

#[derive(Clone)]
pub(super) struct Point {
    pub(super) clock: VkSemaphore,
    pub(super) last: Arc<AtomicU64>,
}

impl Point {
    pub fn wait(&self) -> Option<(VkSemaphore, u64)> {
        let value = self.last.load(Ordering::Acquire);
        (value != 0).then_some((self.clock, value))
    }
}
