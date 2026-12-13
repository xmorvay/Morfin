//! Edge-triggered local player commands from the existing focused keyboard poll.
use super::KeyState;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
    mpsc::{self, Receiver, SyncSender},
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Command {
    Previous,
    Toggle,
    Next,
    Quieter,
    Louder,
    Playlist,
    Mute,
    Stop,
}

const KEYS: [(u8, Command); 8] = [
    (0x70, Command::Previous),
    (0x71, Command::Toggle),
    (0x72, Command::Next),
    (0x22, Command::Quieter),
    (0x21, Command::Louder),
    (0x2d, Command::Playlist),
    (0x2e, Command::Mute),
    (0x23, Command::Stop),
];

static TX: OnceLock<SyncSender<Command>> = OnceLock::new();
pub fn subscribe() -> Option<Receiver<Command>> {
    let (tx, rx) = mpsc::sync_channel(32);
    TX.set(tx).ok()?;
    Some(rx)
}

pub fn settings_open() -> bool {
    super::f10_open()
}

pub(super) fn poll(keys: &mut Vec<KeyState>) {
    static PREV: AtomicU32 = AtomicU32::new(0);
    let Some(tx) = TX.get() else { return };
    filter(
        keys,
        &PREV,
        tx,
        settings_open(),
        crate::native_actions::radio_open(),
    );
}
fn filter(
    keys: &mut Vec<KeyState>,
    prev: &AtomicU32,
    tx: &SyncSender<Command>,
    menu: bool,
    radio: bool,
) {
    let blocked = menu
        || radio
        || keys
            .iter()
            .any(|k| matches!(k.virtual_key, 0x5b | 0x5c | 0xa0..=0xa5));
    let mut now = 0;
    keys.retain(|k| {
        let Some(i) = KEYS.iter().position(|&(vk, _)| vk == k.virtual_key) else {
            return true;
        };
        now |= 1 << i;
        blocked
    });
    let pressed = now & !prev.swap(now, Ordering::Relaxed);
    if !blocked && pressed != 0 {
        for (i, &(_, cmd)) in KEYS.iter().enumerate() {
            if pressed & (1 << i) != 0 {
                let _ = tx.try_send(cmd);
            }
        }
    }
}

#[test]
fn shortcuts_are_exclusive_and_edge_triggered() {
    let (tx, rx) = mpsc::sync_channel(32);
    let prev = AtomicU32::new(0);
    let poll = |v: &[u8], menu| {
        let mut k = v
            .iter()
            .map(|&virtual_key| KeyState {
                virtual_key,
                ..Default::default()
            })
            .collect();
        filter(&mut k, &prev, &tx, menu, false);
        k.into_iter().map(|key| key.virtual_key).collect::<Vec<_>>()
    };
    for (vk, cmd) in KEYS {
        assert_eq!(
            poll(&[vk, b'E', b'F', b'Q', 9], false),
            [b'E', b'F', b'Q', 9]
        );
        poll(&[vk], false);
        assert_eq!(rx.try_recv().unwrap(), cmd);
        assert!(rx.try_recv().is_err());
        poll(&[], false);
    }
    poll(&[0xa4, 0x71], false);
    poll(&[0x71], false);
    poll(&[0x21], true);
    assert!(rx.try_recv().is_err());
}

#[test]
fn station_input_belongs_to_game() {
    let (tx, rx) = mpsc::sync_channel(8);
    let prev = AtomicU32::new(0);
    let v = [9, b'Q', 13, 37, 39, 0x71, 0x73];
    let mut keys = v
        .map(|virtual_key| KeyState {
            virtual_key,
            ..Default::default()
        })
        .to_vec();
    filter(&mut keys, &prev, &tx, false, true);
    assert_eq!(keys.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), v);
    assert!(rx.try_recv().is_err());
}
