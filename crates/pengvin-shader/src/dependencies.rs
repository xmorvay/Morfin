use std::cell::Cell;

include!(concat!(env!("OUT_DIR"), "/dependencies.rs"));

thread_local! {
    static USED: Cell<u64> = const { Cell::new(0) };
}

#[inline]
pub(crate) fn record(index: u32) {
    USED.set(USED.get() | (1 << index));
}

pub fn trace<T>(translate: impl FnOnce() -> T) -> (T, u64) {
    let outer = USED.replace(0);
    let result = translate();
    (result, USED.replace(outer))
}
