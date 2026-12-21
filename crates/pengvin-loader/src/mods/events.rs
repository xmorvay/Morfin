//! Cross-mod pub/sub event bus mapped to [`pengvin_mod::events::EventsApi`].

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pengvin_mod::Utf8;
use pengvin_mod::events::{EVENT_DEFERRED, EVENT_EXCLUDE_SELF, EventFn, EventsApi};

pub(super) const DEFERRED: u32 = EVENT_DEFERRED;
pub(super) const EXCLUDE_SELF: u32 = EVENT_EXCLUDE_SELF;

const MAX_NAME_LEN: usize = 128;
const MAX_PAYLOAD_LEN: usize = 32768;
const MAX_RECURSION_DEPTH: u8 = 16;
const MAX_QUEUED: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Handle {
    pub(super) id: u32,
    pub(super) generation: u32,
}

impl Handle {
    pub(super) const fn to_u64(self) -> u64 {
        ((self.generation as u64) << 32) | (self.id as u64)
    }

    pub(super) const fn from_u64(raw: u64) -> Option<Self> {
        let id = raw as u32;
        let generation = (raw >> 32) as u32;
        if id == 0 || generation == 0 {
            None
        } else {
            Some(Self { id, generation })
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EmitError {
    Invalid,
    Unavailable,
}

type Listener = Arc<dyn Fn(&str, &str) + Send + Sync>;

struct Subscription {
    client: u64,
    topic: Arc<str>,
    listener: Listener,
}

struct Slot {
    generation: u32,
    active: Option<Subscription>,
}

struct Message {
    sender: u64,
    name: String,
    payload: String,
    exclude_self: bool,
}

#[derive(Default)]
struct Inner {
    next_client: AtomicU64,
    slots: Mutex<Vec<Slot>>,
    queue: Mutex<VecDeque<Message>>,
}

#[derive(Clone, Default)]
pub(super) struct Bus(Arc<Inner>);

pub(super) struct Client {
    id: u64,
    bus: Bus,
    closed: AtomicBool,
}

impl Bus {
    pub(super) fn client(&self) -> Client {
        let id = self.0.next_client.fetch_add(1, Ordering::Relaxed) + 1;
        Client {
            id,
            bus: self.clone(),
            closed: AtomicBool::new(false),
        }
    }

    pub(super) fn drain(&self) {
        let pending = std::mem::take(&mut *self.0.queue.lock().unwrap_or_else(|e| e.into_inner()));
        for msg in pending {
            self.deliver(msg);
        }
    }

    /// Drains queued init-time cross-mod events once all mod entry points have returned.
    /// Bounded to a few passes so multi-step startup handshakes (e.g. `ready` -> `register`)
    /// complete before the title starts without spinning on cyclic emitters.
    pub(super) fn drain_init(&self) {
        const MAX_INIT_DRAIN_PASSES: usize = 8;
        for _ in 0..MAX_INIT_DRAIN_PASSES {
            let pending =
                std::mem::take(&mut *self.0.queue.lock().unwrap_or_else(|e| e.into_inner()));
            if pending.is_empty() {
                break;
            }
            for msg in pending {
                self.deliver(msg);
            }
        }
    }

    /// Publishes a host-originated event (`sender = 0`) without requiring JSON formatting so
    /// host bridge topics can deliver plain UTF-8 strings (e.g. `"Off"`, `"ok"`, `"err:..."`).
    pub(super) fn emit_host(&self, name: &str, payload: &str) {
        if !valid_name(name)
            || name == "*"
            || payload.len() > MAX_PAYLOAD_LEN
            || payload.contains('\0')
        {
            return;
        }
        let msg = Message {
            sender: 0,
            name: name.to_owned(),
            payload: payload.to_owned(),
            exclude_self: false,
        };
        if super::natives::on_script_thread() {
            self.deliver(msg);
        } else {
            let mut queue = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.len() < MAX_QUEUED {
                queue.push_back(msg);
            }
        }
    }

    fn deliver(&self, msg: Message) {
        thread_local! {
            static DEPTH: Cell<u8> = const { Cell::new(0) };
        }
        let depth = DEPTH.get();
        if depth >= MAX_RECURSION_DEPTH {
            return;
        }
        struct DepthGuard(u8);
        impl Drop for DepthGuard {
            fn drop(&mut self) {
                DEPTH.set(self.0);
            }
        }
        DEPTH.set(depth + 1);
        let _guard = DepthGuard(depth);

        // Snapshot matching handles first so foreign callbacks can subscribe or
        // unsubscribe without deadlocking or reading stale slot state.
        let handles: Vec<Handle> = self
            .0
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let sub = slot.active.as_ref()?;
                if msg.exclude_self && sub.client == msg.sender {
                    return None;
                }
                if sub.topic.as_ref() != "*" && sub.topic.as_ref() != msg.name {
                    return None;
                }
                let id = u32::try_from(i).ok()?.checked_add(1)?;
                Some(Handle {
                    id,
                    generation: slot.generation,
                })
            })
            .collect();

        for h in handles {
            let listener = self
                .0
                .slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get((h.id - 1) as usize)
                .filter(|s| s.generation == h.generation)
                .and_then(|s| s.active.as_ref())
                .filter(|sub| {
                    (!msg.exclude_self || sub.client != msg.sender)
                        && (sub.topic.as_ref() == "*" || sub.topic.as_ref() == msg.name)
                })
                .map(|sub| Arc::clone(&sub.listener));
            if let Some(listener) = listener {
                listener(&msg.name, &msg.payload);
            }
        }
    }
}

impl Client {
    /// # Safety
    /// This client must remain pinned and outlive all copies of the returned [`EventsApi`].
    pub(super) unsafe fn api(&self) -> EventsApi {
        EventsApi {
            ctx: std::ptr::from_ref(self) as usize,
            subscribe: subscribe_ffi,
            unsubscribe: unsubscribe_ffi,
            emit: emit_ffi,
        }
    }

    pub(super) fn subscribe(
        &self,
        name: &str,
        listener: impl Fn(&str, &str) + Send + Sync + 'static,
    ) -> Option<Handle> {
        if !valid_name(name) {
            return None;
        }
        let mut slots = self.bus.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let idx = slots
            .iter()
            .position(|s| s.active.is_none())
            .unwrap_or(slots.len());
        let id = u32::try_from(idx).ok()?.checked_add(1)?;
        if idx == slots.len() {
            slots.push(Slot {
                generation: 0,
                active: None,
            });
        }
        let slot = &mut slots[idx];
        slot.generation = slot.generation.wrapping_add(1).max(1);
        slot.active = Some(Subscription {
            client: self.id,
            topic: Arc::from(name),
            listener: Arc::new(listener),
        });
        Some(Handle {
            id,
            generation: slot.generation,
        })
    }

    pub(super) fn unsubscribe(&self, handle: Handle) -> bool {
        let Some(idx) = handle.id.checked_sub(1) else {
            return false;
        };
        if handle.generation == 0 {
            return false;
        }
        let mut slots = self.bus.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = slots
            .get_mut(idx as usize)
            .filter(|s| s.generation == handle.generation)
        else {
            return false;
        };
        if slot.active.as_ref().is_none_or(|sub| sub.client != self.id) {
            return false;
        }
        slot.active = None;
        true
    }

    pub(super) fn emit(&self, name: &str, payload: &str, flags: u32) -> Result<(), EmitError> {
        if flags & !(DEFERRED | EXCLUDE_SELF) != 0
            || !valid_name(name)
            || name == "*"
            || payload.len() > MAX_PAYLOAD_LEN
            || payload.contains('\0')
        {
            return Err(EmitError::Invalid);
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(EmitError::Unavailable);
        }
        if let Some(handled) = super::try_handle_host_event(&self.bus, name, payload) {
            return if handled {
                Ok(())
            } else {
                Err(EmitError::Invalid)
            };
        }
        if !payload.is_empty()
            && serde_json::from_str::<serde::de::IgnoredAny>(payload).is_err()
        {
            return Err(EmitError::Invalid);
        }
        let msg = Message {
            sender: self.id,
            name: name.to_owned(),
            payload: payload.to_owned(),
            exclude_self: flags & EXCLUDE_SELF != 0,
        };
        if super::natives::on_script_thread() && flags & DEFERRED == 0 {
            self.bus.deliver(msg);
        } else {
            let mut queue = self.bus.0.queue.lock().unwrap_or_else(|e| e.into_inner());
            if queue.len() >= MAX_QUEUED {
                return Err(EmitError::Unavailable);
            }
            queue.push_back(msg);
        }
        Ok(())
    }

    pub(super) fn close(&self) {
        let mut slots = self.bus.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        self.closed.store(true, Ordering::Release);
        for slot in &mut *slots {
            if slot
                .active
                .as_ref()
                .is_some_and(|sub| sub.client == self.id)
            {
                slot.active = None;
            }
        }
    }
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_LEN).contains(&name.len()) && !name.contains('\0')
}

// SAFETY: `ctx` is a live pinned `Client` address when non-zero.
unsafe fn client_ref<'a>(ctx: usize) -> Option<&'a Client> {
    (ctx != 0).then(|| unsafe { &*(ctx as *const Client) })
}

unsafe extern "C" fn subscribe_ffi(ctx: usize, name: Utf8, callback: EventFn, user: usize) -> u64 {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return 0;
    };
    let Some(name) = (unsafe { name.text(MAX_NAME_LEN) }) else {
        return 0;
    };
    c.subscribe(name, move |event, payload| {
        // SAFETY: the subscriber registered this C callback and user context;
        // event and payload views remain valid for the duration of the call.
        unsafe {
            callback(user, Utf8::new(event), Utf8::new(payload));
        }
    })
    .map_or(0, Handle::to_u64)
}

unsafe extern "C" fn unsubscribe_ffi(ctx: usize, raw: u64) -> bool {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return false;
    };
    let Some(handle) = Handle::from_u64(raw) else {
        return false;
    };
    c.unsubscribe(handle)
}

unsafe extern "C" fn emit_ffi(ctx: usize, name: Utf8, payload: Utf8, flags: u32) -> bool {
    let Some(c) = (unsafe { client_ref(ctx) }) else {
        return false;
    };
    let (Some(name), Some(payload)) = (unsafe { name.text(MAX_NAME_LEN) }, unsafe {
        payload.text(MAX_PAYLOAD_LEN)
    }) else {
        return false;
    };
    c.emit(name, payload, flags).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::natives;
    use pengvin_mod::events::Events;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn events_dispatch_synchronously_in_tick_and_defer_otherwise_with_wildcard_and_self_exclusion()
    {
        unsafe extern "C" fn record(user: usize, name: Utf8, payload: Utf8) {
            let log = unsafe { &mut *(user as *mut Vec<(String, String)>) };
            let name = unsafe { name.text(MAX_NAME_LEN) }.unwrap();
            let payload = unsafe { payload.text(MAX_PAYLOAD_LEN) }.unwrap();
            log.push((name.to_owned(), payload.to_owned()));
        }

        let bus = Bus::default();
        let client_a = bus.client();
        let client_b = bus.client();
        let api_a = Events::new(unsafe { client_a.api() });
        let api_b = Events::new(unsafe { client_b.api() });

        let mut seen_a = Vec::<(String, String)>::new();
        let mut seen_b = Vec::<(String, String)>::new();
        let ptr_a = std::ptr::from_mut(&mut seen_a) as usize;
        let ptr_b = std::ptr::from_mut(&mut seen_b) as usize;

        let h_a_topic = api_a.subscribe("topic.a", record, ptr_a).unwrap();
        let h_a_wild = api_a.subscribe("*", record, ptr_a).unwrap();
        let _h_b_wild = api_b.subscribe("*", record, ptr_b).unwrap();

        assert!(api_a.emit("topic.a", "{\"v\":1}", 0));
        assert!(seen_a.is_empty() && seen_b.is_empty());

        natives::during_tick(|| {
            bus.drain();
            assert_eq!(
                seen_a,
                [
                    ("topic.a".to_owned(), "{\"v\":1}".to_owned()),
                    ("topic.a".to_owned(), "{\"v\":1}".to_owned()),
                ]
            );
            assert_eq!(seen_b, [("topic.a".to_owned(), "{\"v\":1}".to_owned())]);

            assert!(api_a.emit("topic.a", "", EXCLUDE_SELF));
            assert_eq!(seen_a.len(), 2);
            assert_eq!(
                seen_b.last().unwrap(),
                &("topic.a".to_owned(), String::new())
            );

            assert!(api_a.emit("topic.b", "42", DEFERRED));
            assert_eq!(seen_a.len(), 2);
            assert_eq!(seen_b.len(), 2);

            bus.drain();
            assert_eq!(
                seen_a.last().unwrap(),
                &("topic.b".to_owned(), "42".to_owned())
            );
            assert_eq!(
                seen_b.last().unwrap(),
                &("topic.b".to_owned(), "42".to_owned())
            );
        });

        assert!(!api_b.unsubscribe(h_a_topic));
        assert!(api_a.unsubscribe(h_a_wild));
        assert!(!api_a.unsubscribe(h_a_wild));
        let replacement = api_a.subscribe("other", record, ptr_a).unwrap();
        assert_ne!(replacement, h_a_wild);
        assert!(!api_a.unsubscribe(h_a_wild));
    }

    #[test]
    fn invalid_names_payloads_and_flags_are_rejected_at_boundaries() {
        unsafe extern "C" fn noop(_: usize, _: Utf8, _: Utf8) {}

        let bus = Bus::default();
        let client = bus.client();
        let api = Events::new(unsafe { client.api() });

        let max_name = "x".repeat(MAX_NAME_LEN);
        let over_name = "x".repeat(MAX_NAME_LEN + 1);
        for bad_sub in ["", "a\0b", over_name.as_str()] {
            assert_eq!(api.subscribe(bad_sub, noop, 0), None, "sub {bad_sub:?}");
        }
        assert_eq!(
            unsafe {
                subscribe_ffi(
                    std::ptr::from_ref(&client) as usize,
                    Utf8 {
                        data: std::ptr::null(),
                        len: 1,
                    },
                    noop,
                    0,
                )
            },
            0
        );
        assert_eq!(unsafe { subscribe_ffi(0, Utf8::new("ok"), noop, 0) }, 0);
        assert!(!unsafe { unsubscribe_ffi(0, 1) });
        assert!(!unsafe { emit_ffi(0, Utf8::new("ok"), Utf8::empty(), 0) });

        assert!(api.subscribe(&max_name, noop, 0).is_some());
        assert!(api.subscribe("*", noop, 0).is_some());

        let max_payload = format!("\"{}\"", "y".repeat(MAX_PAYLOAD_LEN - 2));
        let over_payload = format!("\"{}\"", "y".repeat(MAX_PAYLOAD_LEN - 1));
        let bad_emits = [
            ("", "1", 0),
            ("*", "1", 0),
            ("a\0b", "1", 0),
            (over_name.as_str(), "1", 0),
            ("ok", "{", 0),
            ("ok", "\"a\0b\"", 0),
            ("ok", over_payload.as_str(), 0),
            ("ok", "1", 1 << 2),
            ("ok", "1", u32::MAX),
        ];
        for (name, payload, flags) in bad_emits {
            assert_eq!(
                client.emit(name, payload, flags),
                Err(EmitError::Invalid),
                "emit name={name:?} flags={flags}"
            );
            assert!(!api.emit(name, payload, flags));
        }

        assert!(api.emit(&max_name, &max_payload, 0));
        assert!(unsafe {
            emit_ffi(
                std::ptr::from_ref(&client) as usize,
                Utf8::new("ok"),
                Utf8::empty(),
                0,
            )
        });
    }

    #[test]
    fn recursion_cap_queue_limit_and_client_close_enforce_isolation() {
        let bus = Bus::default();
        let sender = bus.client();
        let peer = bus.client();

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cl = Arc::clone(&hits);
        let reentrant = bus.client();
        let reentrant_ref = Arc::new(reentrant);
        let reentrant_cb = Arc::clone(&reentrant_ref);
        reentrant_ref
            .subscribe("ping", move |_, _| {
                hits_cl.fetch_add(1, Ordering::Relaxed);
                let _ = reentrant_cb.emit("ping", "0", 0);
            })
            .unwrap();

        natives::during_tick(|| {
            sender.emit("ping", "0", 0).unwrap();
            assert_eq!(
                hits.load(Ordering::Relaxed),
                usize::from(MAX_RECURSION_DEPTH)
            );
            sender.emit("ping", "0", 0).unwrap();
            assert_eq!(
                hits.load(Ordering::Relaxed),
                usize::from(MAX_RECURSION_DEPTH) * 2
            );
        });
        reentrant_ref.close();

        let drained = Arc::new(Mutex::new(Vec::new()));
        let drained_peer = Arc::clone(&drained);
        peer.subscribe("q", move |_, payload| {
            drained_peer.lock().unwrap().push(payload.to_owned());
        })
        .unwrap();

        let doomed = bus.client();
        let doomed_hits = Arc::new(AtomicUsize::new(0));
        let doomed_hits_cl = Arc::clone(&doomed_hits);
        doomed
            .subscribe("q", move |_, _| {
                doomed_hits_cl.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();

        for i in 0..MAX_QUEUED {
            assert_eq!(sender.emit("q", &i.to_string(), 0), Ok(()));
        }
        assert_eq!(sender.emit("q", "256", 0), Err(EmitError::Unavailable));

        doomed.close();
        assert!(doomed.subscribe("q", |_, _| {}).is_none());
        assert_eq!(doomed.emit("q", "1", 0), Err(EmitError::Unavailable));

        bus.drain();
        assert_eq!(doomed_hits.load(Ordering::Relaxed), 0);
        let log = drained.lock().unwrap();
        assert_eq!(log.len(), MAX_QUEUED);
        assert_eq!(log.first().map(String::as_str), Some("0"));
        assert_eq!(log.last().map(String::as_str), Some("255"));
        drop(log);

        assert_eq!(sender.emit("q", "0", 0), Ok(()));
    }

    #[test]
    fn drain_init_completes_two_hop_addon_handshake_in_both_load_orders() {
        for host_first in [true, false] {
            let bus = Bus::default();
            let host = Arc::new(bus.client());
            let addon = Arc::new(bus.client());
            let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

            let setup_host = || {
                let order_reg = Arc::clone(&order);
                host.subscribe("villain_wear:register_addon", move |_, payload| {
                    assert!(payload.contains("0x1234"));
                    let mut g = order_reg.lock().unwrap();
                    if !g.contains(&"addon_registered") {
                        g.push("addon_registered");
                    }
                })
                .unwrap();
                let host_bar = Arc::clone(&host);
                let order_bar = Arc::clone(&order);
                host.subscribe("villain_wear:startup_barrier", move |_, payload| match payload {
                    "1" => {
                        host_bar
                            .emit("villain_wear:startup_barrier", "2", 0)
                            .unwrap();
                    }
                    "2" => {
                        order_bar.lock().unwrap().push("catalog_started");
                    }
                    _ => {}
                })
                .unwrap();
                host.emit("villain_wear:ready", "", EXCLUDE_SELF).unwrap();
                host.emit("villain_wear:startup_barrier", "1", 0).unwrap();
            };

            let setup_addon = || {
                let addon_cb = Arc::clone(&addon);
                addon
                    .subscribe("villain_wear:ready", move |_, _| {
                        addon_cb
                            .emit(
                                "villain_wear:register_addon",
                                r#"{"init":"0x1234","dir":"/mods/NSFWear"}"#,
                                0,
                            )
                            .unwrap();
                    })
                    .unwrap();
                addon
                    .emit(
                        "villain_wear:register_addon",
                        r#"{"init":"0x1234","dir":"/mods/NSFWear"}"#,
                        0,
                    )
                    .unwrap();
            };

            if host_first {
                setup_host();
                setup_addon();
            } else {
                setup_addon();
                setup_host();
            }

            bus.drain_init();
            assert_eq!(
                *order.lock().unwrap(),
                vec!["addon_registered", "catalog_started"],
                "host_first={host_first}"
            );
        }
    }
}
