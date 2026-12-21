//! The title subscribes its event buffer (`+0x41c94d0`) to the first pad and none to the keyboard (registry slot 0); each RAGE device keeps a null-terminated subscriber list `{object, handler, next}` at `device+8`.

mod exclusive;
mod listen;
mod partial;
mod screen;
mod typing;

pub(crate) use typing::{left as typing_left, on as typing_on, screen as typing_screen_up};

/// The title asked for a trigger's prompt picture: the typing test's screen is drawing it.
pub(crate) fn note_trigger_prompt() {
    typing::note_prompt(rotate_ms());
}
pub use partial::{
    BINDING as PARTIAL_PRESS, Row as PartialPressRow, View as PartialPressView, scroll as partial_press_scroll,
    view as partial_press_view,
};
pub use typing::{View as TypingView, view as typing_view};

use pengvin_linux::title;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

const KEYBOARD_SLOT: usize = 0x9ab_14c8;
const PAD_SLOT: usize = 0x9ab_14d0;
const BUFFER_HANDLER: usize = 0x41c_94d0;
const BUFFER_COUNT: usize = 0x26b8;

type Handler = unsafe extern "win64" fn(*mut c_void, *const Event);

// RAGE event wire layout: `source = code << 8 | device`, `kind`: 7 pressed / 11 released / 3 axis.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Event {
    source: u32,
    kind: u32,
    extra: u32,
    value: f32,
}

#[repr(C)]
struct Relay {
    object: *mut c_void,
    handler: Handler,
}

static SEEN: AtomicU64 = AtomicU64::new(0);
static TAKEN: AtomicU64 = AtomicU64::new(0);

unsafe extern "win64" fn relay(me: *mut c_void, event: *const Event) {
    // SAFETY: `me` is our leaked `Relay`; `event` the title's, for this call.
    let (me, e) = unsafe { (&*me.cast::<Relay>(), *event) };
    flush(&e);
    static MENU_WAS_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let menu_open = SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
    if MENU_WAS_OPEN.swap(menu_open, Ordering::Relaxed) != menu_open && menu_open {
        release_all_held(true);
    }
    if menu_open {
        return;
    }
    if e.kind == 7 {
        keys_used();
    }
    if !(typing::on() && quits_minigame(e.source >> 8)) && typing::key(e.kind, e.source >> 8) {
        return;
    }
    // SAFETY: on the title's thread, with the title's handler and object.
    unsafe { translate(me, &e) };
    if !cfg!(feature = "diagnostics") {
        // SAFETY: the title's handler with its own object and the event it was given.
        unsafe { (me.handler)(me.object, event) };
        return;
    }
    let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
    let count = (me.object as usize + BUFFER_COUNT) as *const u16;
    // SAFETY: the buffer object's count; read without its lock, for the log only.
    let before = unsafe { count.read_volatile() };
    // SAFETY: the title's handler with its own object and the event it was given.
    unsafe { (me.handler)(me.object, event) };
    // SAFETY: as above.
    let after = unsafe { count.read_volatile() };
    let took = after != before;
    let taken = if took {
        TAKEN.fetch_add(1, Ordering::Relaxed) + 1
    } else {
        TAKEN.load(Ordering::Relaxed)
    };
    if n <= 64 || n.is_power_of_two() {
        tracing::info!(target: "keyboard_events", n, taken, took, source = format_args!("{:#x}", e.source), key = format_args!("{:#x}", e.source >> 8), kind = e.kind, value = e.value, "keyboard event to the title's buffer");
    }
}

// Input system 0x14ab77b90 has count at +0x44 and array at +0x48; each 0x160-byte action has binding-list pointer at +0x08 and id at +0x128. Each binding-list entry +0x10 points to `{capacity, count, records}` (12 B `{source, second_or_0xf000, flags}`).
const ACTION_COUNT: usize = 0xab7_7bd4;
const ACTION_ARRAY: usize = 0xab7_7bd8;
const PAD_INDEX: u32 = 1;

type KeyEntry = (u32, Vec<u32>, Vec<u32>);

static KEY_MAP: pengvin_probe::Mutex<Vec<KeyEntry>> = pengvin_probe::Mutex::new(Vec::new());

pub const MOVEMENT: [(&str, &str); 4] =
    [("MOVE_FORWARD", "W"), ("MOVE_BACK", "S"), ("MOVE_LEFT", "A"), ("MOVE_RIGHT", "D")];

/// Optional right stick aliases, useful on keyboards without a number pad.
pub const LOOK: [&str; 4] = ["LOOK_UP", "LOOK_DOWN", "LOOK_LEFT", "LOOK_RIGHT"];
static LOOK_KEYS: std::sync::OnceLock<[u32; 4]> = std::sync::OnceLock::new();

pub(crate) fn look_key(axis: u32, negative: bool) -> Option<u32> {
    let offset = match axis {
        0x3012 => 2,
        0x3013 => 0,
        _ => return None,
    };
    LOOK_KEYS.get().map(|keys| keys[offset + usize::from(!negative)]).filter(|&vk| vk != 0)
}

fn look_keys(text: &str) -> [u32; 4] {
    let mut keys = [0; 4];
    for line in text.lines().map(|s| s.split('#').next().unwrap_or_default()) {
        if let Some((name, key)) = line.split_once('=')
            && let Some(i) = LOOK.iter().position(|&action| action == name.trim())
            && let Some(vk) = key_code(key)
        {
            keys[i] = vk;
        }
    }
    keys
}

pub(crate) const MOVE_DEFAULTS: [u32; 4] = [0x57, 0x53, 0x41, 0x44];

static MOVE_KEYS: [AtomicU32; 4] =
    [AtomicU32::new(0x57), AtomicU32::new(0x53), AtomicU32::new(0x41), AtomicU32::new(0x44)];

pub(crate) fn movement(name: &str) -> Option<usize> {
    MOVEMENT.iter().position(|(known, _)| *known == name)
}

pub(crate) fn move_keys() -> [u32; 4] {
    [0, 1, 2, 3].map(|direction: usize| MOVE_KEYS[direction].load(Ordering::Relaxed))
}

fn move_direction(key: u32) -> Option<usize> {
    move_keys().iter().position(|&bound| bound == key)
}

pub fn move_key(key: u8) -> bool {
    move_direction(u32::from(key)).is_some()
}

fn movement_keys(text: &str) -> [u32; 4] {
    let mut keys = MOVE_DEFAULTS;
    for line in text.lines().map(|line| line.split('#').next().unwrap_or("")) {
        let Some((name, key)) = line.split_once('=') else { continue };
        let Some(direction) = movement(name.trim()) else { continue };
        match key_code(key) {
            Some(vk) => keys[direction] = vk,
            None => tracing::warn!(target: "keyboard_events", key = key.trim(), name = name.trim(), "key binds: unknown key name"),
        }
    }
    keys
}

fn partial_key(text: &str) -> u32 {
    let mut key = partial::KEY;
    for line in text.lines().map(|line| line.split('#').next().unwrap_or("")) {
        let Some((name, named)) = line.split_once('=') else { continue };
        if name.trim() != PARTIAL_PRESS.0 {
            continue;
        }
        match key_code(named) {
            Some(vk) => key = vk,
            None => tracing::warn!(target: "keyboard_events", key = named.trim(), name = name.trim(), "key binds: unknown key name"),
        }
    }
    key
}

fn swapped(vk: u32, a: u32, b: u32) -> u32 {
    if vk == a {
        b
    } else if vk == b {
        a
    } else {
        vk
    }
}

fn rekeyed(vk: u32, keys: [u32; 4]) -> u32 {
    if let Some(direction) = MOVE_DEFAULTS.iter().position(|&default| default == vk) {
        keys[direction]
    } else if let Some(direction) = keys.iter().position(|&bound| bound == vk) {
        MOVE_DEFAULTS[direction]
    } else {
        vk
    }
}

// A profile can give a throttle action its own key. Free its old native
// movement key for pitch without changing ground driving or other profiles.
fn flight_bindings(map: &mut [KeyEntry], deep: &[(u32, Vec<u32>)], moves: [u32; 4]) {
    for (key, throttle, pitch) in [
        (moves[0], joaat("INPUT_VEH_FLY_THROTTLE_UP"), joaat("INPUT_VEH_FLY_PITCH_DOWN_ONLY")),
        (moves[1], joaat("INPUT_VEH_PLANE_THROTTLE_DOWN"), joaat("INPUT_VEH_PLANE_PITCH_DOWN_ONLY")),
    ] {
        if deep.iter().any(|(_, actions)| actions.contains(&throttle))
            && let Some((_, play, _)) = map.iter_mut().find(|entry| entry.0 == key)
            && let Some(action) = play.iter_mut().find(|id| **id == throttle)
        {
            *action = pitch;
        }
    }
}

fn moved(map: Vec<KeyEntry>, keys: [u32; 4]) -> Vec<KeyEntry> {
    let (moves, rest): (Vec<KeyEntry>, Vec<KeyEntry>) =
        map.into_iter().partition(|(vk, _, _)| MOVE_DEFAULTS.contains(vk));
    let mut out: Vec<KeyEntry> =
        moves.into_iter().map(|(vk, play, menu)| (rekeyed(vk, keys), play, menu)).collect();
    for (vk, play, menu) in rest {
        let vk = rekeyed(vk, keys);
        if !out.iter().any(|(taken, _, _)| *taken == vk) {
            out.push((vk, play, menu));
        }
    }
    out
}

/// The action whose activity tells play from a menu: on foot and in vehicles it is active (+0x158
/// bit 2); the pause menu and the like turn it off (seen in the title: 0x0a in play, 0x08 in a menu).
const PLAY_ACTION: u32 = 0x8fd0_15d8; // INPUT_MOVE_UP_ONLY
const MAP_MOVE_ACTION: u32 = 0x6140_af6c;
const MAP_ACCEPT_ACTION: u32 = 0x8ddd_c16e;
const MENU_ACTIONS: [u32; 12] = [
    joaat("INPUT_FRONTEND_ACCEPT"),
    joaat("INPUT_FRONTEND_CANCEL"),
    joaat("INPUT_FRONTEND_UP"),
    joaat("INPUT_FRONTEND_DOWN"),
    joaat("INPUT_GAME_MENU_ACCEPT"),
    joaat("INPUT_GAME_MENU_CANCEL"),
    joaat("INPUT_GAME_MENU_UP"),
    joaat("INPUT_GAME_MENU_DOWN"),
    joaat("INPUT_MAP_MENU_ACCEPT"),
    joaat("INPUT_MAP_MENU_CANCEL"),
    joaat("INPUT_CURSOR_ACCEPT"),
    joaat("INPUT_FRONTEND_MAP_MOVE_LR"),
];
const ARROWS: [u32; 4] = [0x25, 0x26, 0x27, 0x28];

/// title's scripts poll the d-pad of the pad's reading: through the first
/// mission's binoculars the mouse's menu steps (d-pad presses in that reading)
/// zoomed, and the arrow keys sent as actions did not. `gameinput` presses
/// the d-pad while they are down; here they are not translated in play.
pub fn arrows_are_dpad() -> bool {
    crate::enabled() && crate::settings::settings().rico.arrows_dpad
}

fn dpad_arrow(key: u32) -> bool {
    ARROWS.contains(&key) && move_direction(key).is_none() && arrows_are_dpad()
}

static DOWN: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());

const VEH_ACCEL_ACTION: u32 = 0x5b9f_d4e2;
const RADIAL_SLOT_NEXT: u32 = 0xe71f_89b8; // INPUT_RADIAL_MENU_SLOT_NAV_NEXT
const RADIAL_SLOT_PREV: u32 = 0x93d6_723f; // INPUT_RADIAL_MENU_SLOT_NAV_PREV
const SELECT_NEXT_WHEEL: u32 = 0x77e5_6fb3;
/// The weapon wheel's own Weapons / Items tab action (unnamed, the pad's RB there): on only while a weapon wheel shows,
/// the one in a vehicle too, where the radial slot actions stay off.
const WEAPON_WHEEL_TAB: u32 = 0x7bf4_4e8b;
/// INPUT_VEH_CAR_AIM (the pad's LB in a car).
const VEH_CAR_AIM: u32 = 0x6777_b840;
const OPEN_WHEEL_ACTION: u32 = 0xac4b_d4f1;
const OPEN_EMOTE_WHEEL: u32 = 0xe2b5_57a3;
const SELECT_ITEM_WHEEL: u32 = 0x1f6d_95e5;
const VEH_RADIO_ACTION: u32 = 0x22e0_f7e7;
/// INPUT_VEH_RADIO_WHEEL: the radio wheel. In a car NEXT_RADIO was off and this one is what the
const VEH_RADIO_WHEEL: u32 = joaat("INPUT_VEH_RADIO_WHEEL");

fn is_radio(id: u32) -> bool {
    id == VEH_RADIO_ACTION || id == VEH_RADIO_WHEEL
}
const WALK_TOGGLE: u32 = joaat("VERTEX_WALK_TOGGLE");
const WALK_HOLD: u32 = joaat("VERTEX_WALK_HOLD");
const WALK_SCALE: f32 = 0.42;
const PARTIAL_TOGGLE: u32 = joaat("VERTEX_PARTIAL_PRESS");

pub static IN_MENU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static IN_MAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static IN_WHEEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) static LURING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static IN_MINIGAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The hotwiring minigame's left stick X action (unnamed; on only while it is on screen, run
/// 2026-12-04 `dev.rico.listen`: on in both hotwire rounds, off while driving and on foot). Its
/// left Y, right X and right Y are 0xd155cccb, 0xbd2044f6 and 0x1aaae62a.
const HOTWIRE_ACTION: u32 = 0xf742_c141;

pub static IN_HOTWIRE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the gym screens (the leg press and its like) have on that play on foot has not: both
/// script triggers, with the minigames' quit.
const SCRIPT_TRIGGERS: [u32; 3] = [
    joaat("INPUT_SCRIPT_LT"),
    joaat("INPUT_SCRIPT_RT"),
    joaat("INPUT_MINIGAME_QUIT"),
];

/// A key the binds give the minigames' quit: the typing test leaves it to the screen, so a quit
/// bound to a letter still leaves.
fn quits_minigame(key: u32) -> bool {
    let quit = SCRIPT_TRIGGERS[2];
    BY_ACTION.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|(id, keys)| *id == quit && keys.contains(&key))
}

/// Whether the typing test drives the triggers: a screen that reads both script triggers with
/// walking off and the keyboard in use.
fn typing_screen(walking: bool, script_triggers: bool, pad_in_use: bool) -> bool {
    script_triggers && !walking && !pad_in_use
}

/// Right-stick actions seen in recorded listen rounds; others are logged only ([`log_unseen_right_stick`]), a screen that reads the stick for itself gets its own rule once a run names it.
const RIGHT_STICK_SEEN: [u32; 47] = [
    0x00c2_7653, 0x08f8_bc6d, 0x3909_48dc, 0x3d23_549a, 0x4685_aa33, 0x5a0d_179f, 0x6bc9_04fc,
    0x8ca2_e22a, 0x91b0_43f1, 0xa1eb_1353, 0xa987_235f, 0xb6f3_e4fe, 0xbd20_44f6, 0xc3f3_5f77,
    0xf6ff_a20a, 0x16d7_3e1d, 0x1aaa_e62a, 0x23ae_34a2, 0x2b98_1f4f, 0x4530_2126, 0x4825_60ee,
    0x4aa1_560e, 0x60c6_5eb4, 0x642d_e054, 0x7a90_93de, 0x8457_4ae8, 0x8ed9_2e16, 0xaaa3_b5de,
    0xba60_039f, 0xbba2_a415, 0xc065_1d40, 0xcf0b_92e6, 0xd085_019c, 0xd204_7988, 0xd234_fbfa,
    0xdebd_7ef6, 0xe456_28f2, 0xeb41_30df, 0xefcf_e6b7, 0xf1f9_cd26, 0xa6b7_69e9, 0x27a5_ebc0,
    0x7043_ca3e, 0x2ceb_131b, 0x69cf_4b1f, 0x7e8d_b55c, CUE_AIM,
];

/// The pool cue reads the horizontal stick while INPUT_LOOK_LR is still active.
const CUE_AIM: u32 = 0xeafa_d9ba;
pub static CUE_AIM_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const LOOK_LR: u32 = joaat("INPUT_LOOK_LR");

/// The title's picture of the right stick turned around: screens that read the stick's angle ask for it every frame it shows.
const ROTATE_PICTURE: u32 = 26;

static ROTATE_ASKED_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const ROTATE_PROMPT_HOLD_MS: u64 = 500;

fn rotate_clock() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

fn rotate_ms() -> u64 {
    (rotate_clock().elapsed().as_millis() as u64).max(1)
}

/// The last time INPUT_AIM was seen held (`rotate_clock` ms, 0 = never). The title also asks for
/// picture 26 as an aim begins, 70–140 ms after the aim's press; a lockpick never has INPUT_AIM
/// held.
static AIM_SEEN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Asks this soon after INPUT_AIM was last held still belong to the aim (the title may redraw
/// the aim's hint as it ends).
const ROTATE_AIM_GRACE_MS: u64 = 300;

/// Whether an ask for picture 26 at `now` is a screen that reads the stick's angle, not an aim.
fn rotate_ask_counts(now: u64, aim_seen: u64) -> bool {
    aim_seen == 0 || now.saturating_sub(aim_seen) > ROTATE_AIM_GRACE_MS
}

/// Whether the mouse goes on the right stick for a screen that reads its angle: a counted ask
/// within the hold, and no aim now.
fn rotate_up(now: u64, asked: u64, aiming: bool) -> bool {
    !aiming && asked != 0 && now.saturating_sub(asked) <= ROTATE_PROMPT_HOLD_MS
}

fn note_aim(aiming: bool, now: u64) {
    if aiming {
        AIM_SEEN_MS.store(now, Ordering::Relaxed);
    }
}

/// The title's right-stick pictures a screen that reads the stick draws: the stick pushed one way
/// (21–24), the stick (25, 26), moved (29, 59). Its lock-on pictures (27, 28: the next target) are
/// the camera's. A borescope's BEND showed the stick while the mouse moved nothing.
fn stick_screen_picture(number: u32) -> bool {
    number == ROTATE_PICTURE || matches!(number, 21..=26 | 29 | 59)
}

pub(crate) fn note_prompt_picture(number: u32) {
    if !stick_screen_picture(number) {
        return;
    }
    let now = rotate_ms();
    let aiming = crate::turn::aiming_now();
    note_aim(aiming, now);
    let aim_seen = AIM_SEEN_MS.load(Ordering::Relaxed);
    let counts = rotate_ask_counts(now, aim_seen);
    if counts {
        ROTATE_ASKED_MS.store(now, Ordering::Relaxed);
    }
    if pengvin_probe::ON || cfg!(feature = "diagnostics") {
        static LAST: pengvin_probe::Mutex<Option<(u64, bool)>> = pengvin_probe::Mutex::new(None);
        let previous = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace((now, counts));
        if previous.is_none_or(|(at, last)| last != counts || now.saturating_sub(at) > ROTATE_PROMPT_HOLD_MS) {
            tracing::info!(
                target: "keyboard_events",
                counts,
                aiming,
                since_aim_ms = (aim_seen != 0).then(|| now.saturating_sub(aim_seen)),
                "minigame: turned-stick prompt"
            );
        }
    }
}

/// Where a screen that reads the right stick's angle is: its prompt (picture 26) asked, and the
/// camera's look (INPUT_LOOK_LR) on the right stick or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rotate {
    /// No such screen: the prompt not asked, or asked with the look still on the right stick (a
    /// hint that only shows the picture: up for two minutes on foot and driving, 2026-12-11 00:26).
    Idle,
    /// The prompt asked and the look off the right stick: the screen has the stick.
    LookOff,
    /// The look came back while the prompt was still asked: the screen is over and its hint is
    /// fading. Until the prompt stops being asked.
    Ended,
}

/// One step of [`Rotate`]: the next state, and whether the mouse goes on the right stick.
fn rotate_step(state: Rotate, asked: bool, look: bool) -> (Rotate, bool) {
    match (state, asked, look) {
        (_, false, _) => (Rotate::Idle, false),
        (Rotate::Ended, true, _) | (Rotate::LookOff, true, true) => (Rotate::Ended, false),
        (_, true, false) => (Rotate::LookOff, true),
        (Rotate::Idle, true, true) => (Rotate::Idle, false),
    }
}

/// Whether the mouse goes on the right stick for a screen that reads its angle: its prompt asked
/// with the camera's look off the right stick, until the look comes back (a hint beside a live
/// camera, or one still up after a lock breaks, would turn the camera with the stick held at its
/// edge).
fn rotate_screen(asked: bool, look: bool) -> bool {
    static STATE: pengvin_probe::Mutex<Rotate> = pengvin_probe::Mutex::new(Rotate::Idle);
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let (next, on) = rotate_step(*state, asked, look);
    if next != *state && matches!(next, Rotate::LookOff | Rotate::Ended) {
        tracing::info!(target: "keyboard_events", from = ?*state, to = ?next, look, "minigame: the turned-stick screen and the camera's look on the right stick");
    }
    *state = next;
    on
}

fn rotate_prompt_up() -> bool {
    let now = rotate_ms();
    let aiming = crate::turn::aiming_now();
    note_aim(aiming, now);
    rotate_up(now, ROTATE_ASKED_MS.load(Ordering::Relaxed), aiming)
}

/// INPUT_CELLPHONE_ZOOM: on while the phone is up (the camera zooms on it, the d-pad's up / down).
const CELLPHONE_ZOOM: u32 = joaat("INPUT_CELLPHONE_ZOOM");

/// Whether the phone is up (its zoom action is on): the mouse wheel then works its d-pad up / down,
/// as the arrows do, so it zooms the camera; the wheel's own keys reach only the sniper zoom actions.
pub fn phone_up() -> bool {
    static CACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || !crate::enabled() {
        return false;
    }
    let mut cached = CACHED.load(Ordering::Relaxed);
    let action = find_action(base, CELLPHONE_ZOOM, &mut cached);
    CACHED.store(cached, Ordering::Relaxed);
    action_active(action)
}

fn unseen_right_stick(bound: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = bound.iter().copied().filter(|id| !RIGHT_STICK_SEEN.contains(id)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn log_unseen_right_stick(base: usize, unseen: &[u32], look: bool) {
    static LAST: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_slice() == unseen {
        return;
    }
    *last = unseen.to_vec();
    if unseen.is_empty() {
        tracing::info!(target: "keyboard_events", "minigame: the right stick holds only actions seen before");
        return;
    }
    let ids: Vec<String> = unseen.iter().map(|id| format!("{id:08x}")).collect();
    let sources: Vec<String> = (0x3000..=0x3013u32)
        .filter_map(|code| {
            let active: Vec<String> = source_actions(base, code)
                .into_iter()
                .filter(|&(_, a)| action_active(a))
                .map(|(id, _)| format!("{id:08x}"))
                .collect();
            (!active.is_empty()).then(|| format!("{code:#x}:{}", active.join(",")))
        })
        .collect();
    tracing::info!(
        target: "keyboard_events",
        unseen = %ids.join(" "),
        look,
        sources = %sources.join(" "),
        "minigame: actions not seen on the right stick before (logged only: the mouse stays where it was)"
    );
}

/// Use the physical d-pad-down binding even before the game's HUD action is active.
pub(crate) fn reveal_hud_held() -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    let key = pad_home(DPAD_DOWN).unwrap_or(u32::from(b'Z'));
    base != 0 && key_down_in_title(base, key)
}

pub(crate) fn unarmed_parts() -> (bool, bool) {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return (false, false);
    }
    (
        cond_active(base, joaat("INPUT_EMOTE_GREET")),
        cond_active(base, joaat("INPUT_OPEN_EMOTE_WHEEL")),
    )
}

pub(crate) fn key_for_pad_source(code: u32, negative: Option<bool>) -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    source_actions(base, code)
        .into_iter()
        .filter(|&(_, a)| action_active(a))
        .find_map(|(id, _)| key_for_action(base, id, code, negative))
}

pub(crate) fn key_of_action(id: u32, code: u32, negative: Option<bool>) -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return own_key(id);
    }
    key_for_action(base, id, code, negative)
}

fn own_key(id: u32) -> Option<u32> {
    first_key_of(id)
        .or_else(|| {
            DEEP.get()
                .and_then(|d| d.iter().find(|(_, ids)| ids.contains(&id)))
                .map(|(vk, _)| *vk)
        })
        // An action with no key of its own that took its button's home key.
        .or_else(|| HOMED.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|h| h.0 == id).map(|h| h.1))
        .map(real_key)
}

fn key_for_action(base: usize, id: u32, code: u32, negative: Option<bool>) -> Option<u32> {
    if let Some(vk) = own_key(id) {
        return Some(vk);
    }
    let in_menu = IN_MENU.load(Ordering::Relaxed);
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    native_prompt_key(&map, in_menu, id, code, negative, negations(), |actions| resolve_active_sources(base, actions))
}

fn native_prompt_key(
    map: &[KeyEntry],
    in_menu: bool,
    id: u32,
    code: u32,
    negative: Option<bool>,
    negated: &[(u32, u32)],
    resolve: impl Fn(&[u32]) -> Option<(u32, Vec<(u32, bool, f32)>)>,
) -> Option<u32> {
    for (vk, play, menu) in map {
        let actions: Vec<u32> = if in_menu {
            menu.iter().chain(play.iter()).copied().collect()
        } else {
            play.clone()
        };
        if !actions.contains(&id) {
            continue;
        }
        let Some((first, sources)) = resolve(&actions) else {
            continue;
        };
        // A directional picture asks for the half this key sends, including its native line's minus.
        let sources = signed(*vk, first, sources, negated);
        let Some(&(source, _, value)) = sources.first() else {
            continue;
        };
        if first == id && source == code && negative.is_none_or(|n| n == (value < 0.0)) {
            return Some(*vk);
        }
    }
    None
}

pub(crate) fn aim_key() -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    key_for_action(base, joaat("INPUT_AIM"), 0x3009, None)
}

/// Whether INPUT_AIM's key is down in the title's own keyboard state (right click by default).
pub(crate) fn aim_key_held() -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    base != 0 && aim_key().is_some_and(|vk| vk <= 0xff && key_down_in_title(base, vk))
}

pub(crate) fn audit_source(code: u32) -> Vec<(u32, Option<u32>, bool)> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return Vec::new();
    }
    source_actions(base, code)
        .into_iter()
        .filter(|&(_, a)| action_active(a))
        .map(|(id, _)| {
            let key = key_for_action(base, id, code, None);
            (id, key, key.is_some() && key == own_key(id))
        })
        .collect()
}

pub(crate) fn borrowed_prompt_key(audit: &[(u32, Option<u32>, bool)]) -> Option<(u32, Vec<u32>)> {
    let &(_, shown, own) = audit.iter().find(|e| e.1.is_some())?;
    let shown = shown?;
    if !own {
        return None;
    }
    let ids: Vec<u32> = audit
        .iter()
        .filter(|e| e.1 != Some(shown))
        .map(|e| e.0)
        .collect();
    (!ids.is_empty()).then_some((shown, ids))
}

// The title's own threads free and rebuild its arrays while ours walk them: read through the
// guard, 0 where nothing is mapped.
fn read8(at: usize) -> u8 {
    title::read(at).unwrap_or(0)
}

fn read32(at: usize) -> u32 {
    title::read(at).unwrap_or(0)
}

fn read(at: usize) -> usize {
    title::read(at).unwrap_or(0)
}

fn source_actions(base: usize, code: u32) -> Vec<(u32, usize)> {
    let Some(slot) = source_slot(base, code) else {
        return Vec::new();
    };
    let array = read(base + ACTION_ARRAY);
    let mut out = Vec::new();
    for list in [slot + 8, slot + 0x18] {
        let data = read(list + 8);
        for i in 0..(read32(list + 4) as usize).min(64) {
            let binding = read(data + 8 * i);
            let index = usize::from(title::read::<u16>(binding + 0x18).unwrap_or(0));
            let action = array + index * 0x160;
            out.push((read32(action + 0x128), action));
        }
    }
    out
}

pub(crate) fn hotwire_flags() -> [u32; 6] {
    const IDS: [u32; 6] = [
        HOTWIRE_ACTION,
        0xd155_cccb,
        0xbd20_44f6,
        0x1aaa_e62a,
        0x7e30_d44e,
        0x88a0_eb6e,
    ];
    let base = IMAGE.load(Ordering::Relaxed);
    IDS.map(|id| {
        let mut cached = 0;
        let action = if base == 0 {
            0
        } else {
            find_action(base, id, &mut cached)
        };
        if action == 0 {
            0
        } else {
            // SAFETY: the title's action, read only.
            unsafe { std::ptr::read_volatile((action + 0x158) as *const u32) }
        }
    })
}

pub(crate) fn minigame_now() -> bool {
    if IN_HOTWIRE.load(Ordering::Relaxed) {
        return true;
    }
    static CACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    let mut cached = CACHED.load(Ordering::Relaxed);
    let action = find_action(base, HOTWIRE_ACTION, &mut cached);
    CACHED.store(cached, Ordering::Relaxed);
    !IN_MENU.load(Ordering::Relaxed) && action_active(action)
}

/// The on-foot move actions (the left stick): INPUT_MOVE_LR, INPUT_MOVE_UD. Active in a menu
/// only where something moves freely in it: photo mode's camera (dev.rico.listen binding audit,
/// 2026-12-05: active there, not on the map nor in the pause menu).
const MOVE_LR: u32 = joaat("INPUT_MOVE_LR");
const MOVE_UD: u32 = joaat("INPUT_MOVE_UD");

fn free_move_stick(key: u32) -> Option<(u32, f32)> {
    Some(match move_direction(key)? {
        0 => (0x3011, -1.0),
        1 => (0x3011, 1.0),
        2 => (0x3010, -1.0),
        _ => (0x3010, 1.0),
    })
}

pub static IN_SHOP_PREVIEW: AtomicBool = AtomicBool::new(false);
pub static IN_FREE_MOVE: AtomicBool = AtomicBool::new(false);

fn free_move_menu(base: usize) -> bool {
    static CACHED: [std::sync::atomic::AtomicUsize; 2] =
        [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
    [MOVE_LR, MOVE_UD].iter().zip(&CACHED).any(|(&id, slot)| {
        let mut cached = slot.load(Ordering::Relaxed);
        let action = find_action(base, id, &mut cached);
        slot.store(cached, Ordering::Relaxed);
        action_active(action)
    })
}

fn minigame_key(key: u32) -> bool {
    move_direction(key).is_some()
}

static TAP_LEVEL: pengvin_probe::Mutex<(f32, Option<std::time::Instant>)> =
    pengvin_probe::Mutex::new((0.0, None));

const TAP_TOP: f32 = 0.5;

fn tap_level(add: f32) -> f32 {
    let (fall, now) = (crate::turn::tap_tune().1, std::time::Instant::now());
    let mut t = TAP_LEVEL.lock().unwrap_or_else(|p| p.into_inner());
    let dt =
        t.1.map_or(0.0, |was| now.duration_since(was).as_secs_f32().min(0.5));
    t.0 = ((t.0 - fall * dt).max(0.0) + add).min(TAP_TOP);
    t.1 = Some(now);
    t.0
}

pub fn minigame_left() -> (f32, f32) {
    let level = tap_level(0.0);
    if level <= 0.0 {
        return (0.0, 0.0);
    }
    let angle = (-0.25 + level) * std::f32::consts::TAU;
    (angle.cos(), angle.sin())
}

fn set_in_wheel(on: bool) {
    // A new press cannot borrow confirmation from the previous hold.
    WHEEL_TABS_ACTIVE.store(false, Ordering::Relaxed);
    IN_WHEEL.store(on, Ordering::Relaxed);
    if !on {
        WEAPON_WHEEL.store(false, Ordering::Relaxed);
    }
}

static WEAPON_WHEEL: AtomicBool = AtomicBool::new(false);

// Mouse motion can select a slot from key-down. Only show the pointer once
// the title enables the wheel's tabs, so a quick tap keeps the pointer locked.
static WHEEL_TABS_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn wheel_cursor_ready() -> bool {
    !WEAPON_WHEEL.load(Ordering::Relaxed) || WHEEL_TABS_ACTIVE.load(Ordering::Relaxed)
}

fn wheel_key_opens() -> bool {
    !prompt_shown_for(0xb8cf_12de)
}

// The opening key owns the hold until release. Only seed the pointer once, so the
// mouse can change slots without fighting the held key.
pub fn wheel_start_slot() -> Option<usize> {
    let hold = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
    let (key, _, _) = (*hold)?;
    if weapon_wheel_open() { bound_slot(key) } else { None }
}

fn bound_slot(key: u32) -> Option<usize> {
    if !(0x31..=0x34).contains(&key) {
        return None;
    }
    let (_, ids) = DEEP.get()?.iter().find(|(k, _)| *k == key)?;
    digit_slot(key, ids)
}

fn digit_slot(key: u32, ids: &[u32]) -> Option<usize> {
    // The two LB actions keep the wheel open after the initial press. Leave
    // custom keys with unrelated actions on their normal route.
    let wheel = [OPEN_WHEEL_ACTION, 0xc294_bf44, 0x16b3_b441];
    if ids.len() != wheel.len() || !wheel.iter().all(|id| ids.contains(id)) {
        return None;
    }
    match key {
        0x31 => Some(2),
        0x32 => Some(1),
        0x33 => Some(3),
        0x34 => Some(5),
        _ => None,
    }
}

// Another open key (normally Tab) can outlast the digit. Transfer ownership
// without starting a new wheel or moving the pointer back to its centre.
fn remaining_opener(held: &[DeepPress], binds: &[(u32, Vec<u32>)]) -> Option<u32> {
    held.iter().find_map(|press| {
        (press.own && binds.iter().any(|(k, ids)| *k == press.key && ids.contains(&OPEN_WHEEL_ACTION)))
            .then_some(press.key)
    })
}

fn weapon_wheel_open() -> bool {
    IN_WHEEL.load(Ordering::Relaxed) && WEAPON_WHEEL.load(Ordering::Relaxed)
}

/// A wheel's key opened one since its actions were last off: only then do the
/// wheel's own actions say it is open. In the first mission's boat the title
/// turned them on with no wheel open (its prompt to open one, session
/// play-1202-2047, 7 s before Tab): the mouse drove the wheel's held stick, and
/// a slight move turned the camera on and on.
static WHEEL_OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) static IN_VEHICLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

static WALKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static WHEEL_HOLD: pengvin_probe::Mutex<Option<(u32, std::time::Instant, std::time::Duration)>> =
    pengvin_probe::Mutex::new(None);

/// Off by default: the ramp's steps after the first reach the title only in the stand-in pad's reading ([`held_axes`]),
/// which it reads only while the pad is claimed, so steering stayed at the first steps (about a tenth of full lock).
struct SteerRamp {
    current: f32,
    target: f32,
    active: bool,
    last: Option<std::time::Instant>,
    ramp_ms: f32,
}

impl SteerRamp {
    const INITIAL_BITE: f32 = 0.28;

    const fn new(ramp_ms: f32) -> Self {
        Self {
            current: 0.0,
            target: 0.0,
            active: false,
            last: None,
            ramp_ms,
        }
    }

    fn configured_ms() -> f32 {
        crate::settings::settings().rico.steer_ramp_ms.get()
    }

    fn set_target(&mut self, target: f32, now: std::time::Instant, ramp_ms: f32) -> f32 {
        self.ramp_ms = ramp_ms;
        self.target = target.clamp(-1.0, 1.0);
        if self.target.abs() < 1e-4 || ramp_ms <= 0.0 {
            self.current = self.target;
            self.active = false;
            self.last = None;
            return self.current;
        }
        if self.current * self.target <= 0.0 {
            self.current = Self::INITIAL_BITE * self.target.signum();
        }
        self.active = (self.target - self.current).abs() > 1e-3;
        self.last = self.active.then_some(now);
        self.current
    }

    fn tick(&mut self, now: std::time::Instant) -> Option<f32> {
        if !self.active || self.ramp_ms <= 0.0 {
            return None;
        }
        let dt_s = self.last.map_or(0.016, |t| {
            now.saturating_duration_since(t)
                .as_secs_f32()
                .clamp(0.001, 0.1)
        });
        self.last = Some(now);
        let rate = (1.0 - Self::INITIAL_BITE) / (self.ramp_ms * 0.001);
        let diff = self.target - self.current;
        let step = rate * dt_s;
        if diff.abs() <= step {
            self.current = self.target;
            self.active = false;
            self.last = None;
        } else {
            self.current += diff.signum() * step;
        }
        Some(self.current)
    }

    fn reset(&mut self) {
        self.current = 0.0;
        self.target = 0.0;
        self.active = false;
        self.last = None;
    }
}

static STEER_RAMP: pengvin_probe::Mutex<SteerRamp> = pengvin_probe::Mutex::new(SteerRamp::new(110.0));

static RELAY_TARGET: pengvin_probe::Mutex<Option<(usize, Handler)>> = pengvin_probe::Mutex::new(None);

const MAP_ACTION: u32 = joaat("INPUT_MAP");
static MAP_SHORTCUT: AtomicU32 = AtomicU32::new(0);
static MAP_KEY_TAKEN: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
enum MapVia {
    Idle,
    Pause { since: std::time::Instant },
    Menu { since: std::time::Instant },
    Accept { shown: std::time::Instant, tap: std::time::Instant, down: bool, taps: u32 },
    /// The list took the accept; the map is coming.
    Opening { since: std::time::Instant },
    /// The map is up; when it closes back to the pause list, that list is closed too.
    Map,
    Closing { since: std::time::Instant },
    /// Back on the pause list: Esc tapped like Enter on the way in, until the list goes.
    Back { shown: std::time::Instant, tap: std::time::Instant, down: bool, taps: u32 },
}

impl MapVia {
    const HOLD: std::time::Duration = std::time::Duration::from_millis(100);
    const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
    const TAP: std::time::Duration = std::time::Duration::from_millis(150);
    const WAIT: std::time::Duration = std::time::Duration::from_secs(2);
    const TAPS: u32 = 6;
}

struct MapShortcut {
    step: MapVia,
    pause: u32,
    accept: u32,
    back: u32,
}

impl MapShortcut {
    fn cancel(&self, object: usize, handler: Handler) {
        let code = match self.step {
            MapVia::Pause { .. } => self.pause,
            MapVia::Accept { down: true, .. } => self.accept,
            MapVia::Back { down: true, .. } => self.back,
            _ => return,
        };
        send_pad_event_now(object, handler, code, 11, 0.0);
    }
}

static MAP_VIA: pengvin_probe::Mutex<Option<MapShortcut>> = pengvin_probe::Mutex::new(None);

fn map_via_pause(me: &Relay, key: u32, kind: u32) -> bool {
    if key == 0 {
        return false;
    }
    if kind == 11 {
        return MAP_KEY_TAKEN.compare_exchange(key, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok();
    }
    if kind != 7 {
        return false;
    }
    if MAP_KEY_TAKEN.load(Ordering::Relaxed) == key {
        return true;
    }
    let shortcut = MAP_SHORTCUT.load(Ordering::Relaxed);
    if shortcut == 0 {
        return false;
    }
    let mut via = MAP_VIA.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(active) = via.as_ref() {
        if !matches!(active.step, MapVia::Map | MapVia::Opening { .. }) {
            active.cancel(me.object as usize, me.handler);
            *via = None;
        }
        return false;
    }
    if key != shortcut || IN_MENU.load(Ordering::Relaxed) || IN_MAP.load(Ordering::Relaxed)
        || IN_WHEEL.load(Ordering::Relaxed) || IN_MINIGAME.load(Ordering::Relaxed) || IN_HOTWIRE.load(Ordering::Relaxed)
    {
        return false;
    }
    let code = |id| deep_codes(first_key_of(id)?).first().copied();
    let (Some(pause), Some(accept), Some(back)) = (
        code(joaat("INPUT_FRONTEND_PAUSE")),
        code(joaat("INPUT_GAME_MENU_ACCEPT")),
        code(joaat("INPUT_GAME_MENU_CANCEL")),
    ) else {
        return false;
    };
    send_pad_event_now(me.object as usize, me.handler, pause, 7, 1.0);
    *via = Some(MapShortcut { step: MapVia::Pause { since: std::time::Instant::now() }, pause, accept, back });
    MAP_KEY_TAKEN.store(key, Ordering::Relaxed);
    true
}

fn map_via_pause_poll(object: usize, handler: Handler) {
    let mut via = MAP_VIA.lock().unwrap_or_else(|p| p.into_inner());
    let Some(active) = via.as_mut() else { return };
    if SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || pad_first() || MAP_SHORTCUT.load(Ordering::Relaxed) == 0 {
        active.cancel(object, handler);
        *via = None;
        return;
    }
    let send = |code, kind| send_pad_event_now(object, handler, code, kind, if kind == 7 { 1.0 } else { 0.0 });
    let now = std::time::Instant::now();
    let (menu, map) = (IN_MENU.load(Ordering::Relaxed), IN_MAP.load(Ordering::Relaxed));
    let after = |since: std::time::Instant, wait: std::time::Duration| now.saturating_duration_since(since) >= wait;
    active.step = match active.step {
        MapVia::Idle => MapVia::Idle,
        MapVia::Pause { since } if after(since, MapVia::HOLD) => {
            send(active.pause, 11);
            MapVia::Menu { since }
        }
        MapVia::Menu { .. } if menu => MapVia::Accept { shown: now, tap: now, down: false, taps: 0 },
        MapVia::Menu { since } if after(since, MapVia::WAIT) => {
            tracing::info!(target: "keyboard_events", "map shortcut: the pause menu did not open");
            MapVia::Idle
        }
        MapVia::Accept { shown, tap, down: true, taps } if after(tap, MapVia::HOLD) => {
            send(active.accept, 11);
            MapVia::Accept { shown, tap: now, down: false, taps }
        }
        MapVia::Accept { down: false, .. } if map => MapVia::Map,
        MapVia::Accept { down: false, .. } if !menu => MapVia::Opening { since: now },
        MapVia::Accept { down: false, taps, .. } if taps >= MapVia::TAPS => {
            tracing::info!(target: "keyboard_events", taps, "map shortcut: the pause menu's Map row was not taken");
            MapVia::Idle
        }
        MapVia::Accept { shown, tap, down: false, taps }
            if after(shown, MapVia::SETTLE) && (taps == 0 || after(tap, MapVia::TAP)) =>
        {
            send(active.accept, 7);
            MapVia::Accept { shown, tap: now, down: true, taps: taps + 1 }
        }
        MapVia::Opening { .. } if map => MapVia::Map,
        MapVia::Opening { since } if menu || after(since, MapVia::WAIT) => {
            tracing::info!(target: "keyboard_events", menu, "map shortcut: the map did not open");
            MapVia::Idle
        }
        MapVia::Map if !map => MapVia::Closing { since: now },
        MapVia::Closing { .. } if map => MapVia::Map,
        // Closed back to the pause list M opened: close that too, back to play.
        MapVia::Closing { .. } if menu => MapVia::Back { shown: now, tap: now, down: false, taps: 0 },
        MapVia::Closing { since } if after(since, MapVia::WAIT) => MapVia::Idle,
        MapVia::Back { shown, tap, down: true, taps } if after(tap, MapVia::HOLD) => {
            send(active.back, 11);
            MapVia::Back { shown, tap: now, down: false, taps }
        }
        MapVia::Back { down: false, .. } if !menu => MapVia::Idle,
        MapVia::Back { down: false, taps, .. } if taps >= MapVia::TAPS => {
            tracing::info!(target: "keyboard_events", taps, "map shortcut: the pause menu did not close");
            MapVia::Idle
        }
        MapVia::Back { shown, tap, down: false, taps }
            if after(shown, MapVia::SETTLE) && (taps == 0 || after(tap, MapVia::TAP)) =>
        {
            send(active.back, 7);
            MapVia::Back { shown, tap: now, down: true, taps: taps + 1 }
        }
        same => same,
    };
    if active.step == MapVia::Idle {
        *via = None;
    }
}

/// How long a weapon wheel key's hold counts as the wheel before the wheel's own actions say so.
/// They come on a frame or two after the key; while the phone rings they never do (no wheel), and the
/// mouse, taken for the wheel's pointer, showed the cursor and pushed a stick for as long as Tab was
/// held.
const WHEEL_SHOW_GRACE: std::time::Duration = std::time::Duration::from_millis(300);

fn wheel_hold_counts(weapon: bool, at_once: bool, radial: bool, held_for: std::time::Duration) -> bool {
    !weapon || !at_once || radial || held_for < WHEEL_SHOW_GRACE
}

fn wheel_hold_active(now: std::time::Instant, radial: bool) -> bool {
    let hold = *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
    hold.is_some_and(|(_, since, delay)| {
        let elapsed = now.saturating_duration_since(since);
        elapsed >= delay && wheel_hold_counts(WEAPON_WHEEL.load(Ordering::Relaxed), delay.is_zero(), radial, elapsed)
    })
}

/// Walking alone said "menu" in scripted scenes (the first mission's boat), where the mouse then stepped as through a menu;
/// a menu is walking off with a menu's own action on.
fn context(play: bool, nav: bool, held: bool, radial: bool) -> (bool, bool) {
    let menu = !play && nav && !held;
    (menu, held || (!menu && radial))
}

fn in_menu_now(base: usize) -> bool {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if array == 0 {
        return false;
    }
    let (mut play, mut nav) = (false, false);
    for a in (0..count).map(|i| array + i * 0x160) {
        let id = read32(a + 0x128);
        let active = read32(a + 0x158) & 2 != 0;
        if id == PLAY_ACTION {
            play = active;
        } else if active && MENU_ACTIONS.contains(&id) {
            nav = true;
        }
    }
    context(play, nav, false, false).0
}

fn find_action(base: usize, id: u32, cached: &mut usize) -> usize {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return 0;
    }
    if *cached == 0 || read32(*cached + 0x128) != id {
        *cached = (0..count)
            .map(|i| array + i * 0x160)
            .find(|&a| read32(a + 0x128) == id)
            .unwrap_or(0);
    }
    *cached
}

pub(crate) fn action_active(action: usize) -> bool {
    action != 0 && read32(action + 0x158) & 2 != 0
}

/// The title's own keyboard state: two tables of 256 bytes (one per key code, not 0 = down) at
/// title +0x9ab17e8, the current one by the index at +0x9ab1ae8; the keyboard device's update
/// (+0x5457890) sends a key's event when the two differ (Series 1.0.2.1). The mouse buttons are
/// in it as F13 to F17 (0x7c..0x80), the codes RICO gives them.
const KEY_TABLES: usize = 0x9ab_17e8;
const KEY_TABLE_INDEX: usize = 0x9ab_1ae8;

fn key_down_in_title(base: usize, vk: u32) -> bool {
    if vk > 0xff {
        return true;
    }
    // SAFETY: the title's keyboard tables in its image, read only.
    unsafe {
        let current = std::ptr::read_volatile((base + KEY_TABLE_INDEX) as *const u32) as usize & 1;
        std::ptr::read_volatile((base + KEY_TABLES + current * 0x100 + vk as usize) as *const u8)
            != 0
    }
}

fn prune_presses(
    held: &mut Vec<DeepPress>,
    down: impl Fn(u32) -> bool,
    mut release: impl FnMut(u32),
) -> Vec<u32> {
    let mut stale = Vec::new();
    held.retain_mut(|press| {
        if down(press.key) {
            press.missed = false;
            return true;
        }
        if !press.missed {
            press.missed = true;
            return true;
        }
        if press.own {
            stale.push(press.key);
        } else {
            // Only a direct press has a hold under this mark. Release it before
            // a new press of the same key can take its place.
            release(DIRECT_MARK | press.key);
        }
        false
    });
    stale
}

/// Deep keys the code thinks are held but that are up in the title's own keyboard state in two
/// checks running (a release lost, e.g. in a menu's change of screen): released now. Without this the key's next
/// press was taken for a repeat and dropped, so Q / E switched the map's tabs once, then never.
fn prune_deep_held() {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let stale = prune_presses(
        &mut DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner()),
        |key| {
            let real = real_key(key);
            matches!(real, 0x81 | 0x82) || key_down_in_title(base, real)
        },
        |mark| {
            apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), mark, send_pad_event);
            CHECK_PICKUP_HOLDS.store(true, Ordering::Relaxed);
        },
    );
    if stale.is_empty() {
        return;
    }
    {
        let mut hold = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
        if hold.is_some_and(|(k, _, _)| stale.contains(&k) && bound_slot(k).is_some()) {
            *hold = None;
            set_in_wheel(false);
        }
    }
    if RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
    {
        for &k in &stale {
            for code in deep_codes(k) {
                send_pad_event(code, 11, 0.0);
            }
        }
    }
    tracing::info!(target: "keyboard_events", keys = ?stale.iter().map(|k| format!("{k:#x}")).collect::<Vec<_>>(), "deep bind: keys held but physically up, released (a release was lost)");
}

// The fishing axes are active even before casting. Only the live Lure Fish
// prompt asks for a circle while the grip and camera look are still active.
fn lure_stick(bound: &[u32], mut prompts: impl Iterator<Item = DrawnPrompt>) -> bool {
    const LURE_FISH: u32 = 0x2d1c_8549;
    bound.contains(&joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_X"))
        && bound.contains(&joaat("INPUT_MINIGAME_FISHING_RIGHT_AXIS_Y"))
        && prompts.any(|p| p.live && p.usable && p.action == LURE_FISH && p.picture == 29)
}

fn watch_menus(base: usize) {
    let mut play_ptr = 0usize;
    let mut map_move_ptr = 0usize;
    let mut map_acc_ptr = 0usize;
    let mut veh_ptr = 0usize;
    let mut hotwire_ptr = 0usize;
    let mut script_ptrs = [0usize; SCRIPT_TRIGGERS.len()];
    let mut rad_next_ptr = 0usize;
    let mut rad_prev_ptr = 0usize;
    let mut rad_tab_ptr = 0usize;
    let mut weapon_tab_ptr = 0usize;
    let mut menu_ptrs = [0usize; MENU_ACTIONS.len()];
    let mut was_veh = false;
    let mut retranslate_tick = 0u32;
    let mut screen_watch = screen::Watch::new();
    loop {
        let ramp_running = STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).active;
        std::thread::sleep(std::time::Duration::from_millis(if ramp_running {
            16
        } else {
            50
        }));
        let now = std::time::Instant::now();
        if ramp_running {
            // The ramp's steps after the first reach the title in the stand-in
            // pad's reading only ([`held_axes`]), which it steers by: as
            // events of their own they put up its controller screen
            // ([`PENDING`]).
            STEER_RAMP
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tick(now);
        }
        prune_deep_held();
        let play = find_action(base, PLAY_ACTION, &mut play_ptr);
        if play == 0 {
            LURING.store(false, Ordering::Relaxed);
            continue;
        }
        let tabs = action_active(find_action(base, SELECT_NEXT_WHEEL, &mut rad_tab_ptr))
            || action_active(find_action(base, WEAPON_WHEEL_TAB, &mut weapon_tab_ptr));
        WHEEL_TABS_ACTIVE.store(tabs, Ordering::Relaxed);
        let radial = tabs
            || action_active(find_action(base, RADIAL_SLOT_NEXT, &mut rad_next_ptr))
            || action_active(find_action(base, RADIAL_SLOT_PREV, &mut rad_prev_ptr));
        let navs: Vec<u32> = MENU_ACTIONS
            .iter()
            .zip(menu_ptrs.iter_mut())
            .filter_map(|(&id, cached)| action_active(find_action(base, id, cached)).then_some(id))
            .collect();
        let nav = !navs.is_empty();
        // (Not while the key is still down: the actions come on a frame or two after it.)
        if !radial
            && WHEEL_HOLD
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
        {
            WHEEL_OPENED.store(false, Ordering::Relaxed);
        }
        let radial = radial && WHEEL_OPENED.load(Ordering::Relaxed);
        let (menu, wheel) = context(action_active(play), nav, wheel_hold_active(now, radial), radial);
        let map_move = find_action(base, MAP_MOVE_ACTION, &mut map_move_ptr);
        let map_acc = find_action(base, MAP_ACCEPT_ACTION, &mut map_acc_ptr);
        let free_move = menu && free_move_menu(base);
        IN_FREE_MOVE.store(free_move, Ordering::Relaxed);
        let map = menu && !free_move && (action_active(map_move) || action_active(map_acc));
        let preview = menu && !map && !free_move && !wheel && screen::shop_preview(base);
        IN_SHOP_PREVIEW.store(preview, Ordering::Relaxed);
        let veh = !menu && action_active(find_action(base, VEH_ACCEL_ACTION, &mut veh_ptr));
        let hotwire = !menu && action_active(find_action(base, HOTWIRE_ACTION, &mut hotwire_ptr));
        let bound: Vec<u32> = if menu || wheel || crate::turn::in_alt_view() {
            Vec::new()
        } else {
            [0x3012u32, 0x3013]
                .into_iter()
                .flat_map(|code| source_actions(base, code))
                .filter(|&(_, a)| action_active(a))
                .map(|(id, _)| id)
                .collect()
        };
        if cfg!(feature = "diagnostics") {
            log_unseen_right_stick(base, &unseen_right_stick(&bound), bound.contains(&LOOK_LR));
        }
        CUE_AIM_ACTIVE.store(bound.contains(&CUE_AIM), Ordering::Relaxed);
        let prompts = std::iter::once_with(drawn_prompts).flatten().flatten();
        LURING.store(lure_stick(&bound, prompts), Ordering::Relaxed);
        let rotate = !menu && !wheel && !crate::turn::in_alt_view() && rotate_screen(rotate_prompt_up(), bound.contains(&LOOK_LR));
        IN_HOTWIRE.store(hotwire, Ordering::Relaxed);
        let triggers = typing_screen(
            action_active(play),
            SCRIPT_TRIGGERS
                .iter()
                .zip(script_ptrs.iter_mut())
                .all(|(&id, cached)| action_active(find_action(base, id, cached))),
            pad_first(),
        );
        typing::set_screen(triggers && !menu && !wheel);
        // The trigger prompt turns the test on, and only one whose label the test knows (a
        // machine it has not met, or one with a trigger per arm, keeps the mouse); once on it
        // stays for as long as the screen's actions do. Only while the prompts' labels can be
        // read: without them a done word's wait would never end, so the mouse stays the input.
        let seen = (typing::screen() && (typing::on() || typing::prompt_up(rotate_ms())))
            .then(|| typing::read_labels(base))
            .flatten();
        let on = typing::stays_on(typing::on(), seen.as_deref());
        typing::set_on(on, rotate_ms() as usize);
        if let Some(seen) = seen.filter(|_| on) {
            typing::labels(&seen);
        }
        if typing::on() && script_ptrs[0] != 0 && crate::settings::settings().rico.listen {
            // The left script trigger as the title holds it (the word the listen watch reads)
            // beside the level given: whether the reading reaches the screen.
            let title = f32::from_bits(read32(script_ptrs[0] + 0xe4));
            let given = typing::last_level();
            static SAID: pengvin_probe::Mutex<(f32, f32)> = pengvin_probe::Mutex::new((0.0, 0.0));
            let mut said = SAID.lock().unwrap_or_else(|p| p.into_inner());
            if (title - said.0).abs() > 0.1 || (given - said.1).abs() > 0.1 {
                *said = (title, given);
                tracing::info!(target: "keyboard_events", title, given, "typing test: the left script trigger in the title, and the level given");
            }
        }
        let minigame = hotwire || rotate;
        if IN_MINIGAME.swap(minigame, Ordering::Relaxed) != minigame {
            tracing::info!(target: "keyboard_events", minigame, hotwire, rotate, "input context changed: minigame");
            release_all_held(false);
            *TAP_LEVEL.lock().unwrap_or_else(|p| p.into_inner()) = (0.0, None);
            if !minigame && !menu {
                press_again(base, veh);
            }
        }

        let menu_changed = IN_MENU.swap(menu, Ordering::Relaxed) != menu;
        let map_changed = IN_MAP.swap(map, Ordering::Relaxed) != map;
        if map_changed {
            LEGEND_OPEN.store(false, Ordering::Relaxed);
        }
        let wheel_changed = IN_WHEEL.load(Ordering::Relaxed) != wheel;
        IN_WHEEL.store(wheel, Ordering::Relaxed);
        if IN_VEHICLE.swap(veh, Ordering::Relaxed) != veh {
            tracing::info!(target: "keyboard_events", veh, "input context changed: vehicle");
        }
        if menu_changed || map_changed || wheel_changed {
            tracing::info!(
                target: "keyboard_events",
                menu,
                map,
                wheel,
                veh,
                walking = action_active(play),
                menu_actions = ?navs.iter().map(|id| format!("{id:#010x}")).collect::<Vec<_>>(),
                "input context changed"
            );
        }
        SCRIPTED_SCREEN.store(!menu && !wheel && !veh && !action_active(play), Ordering::Relaxed);
        if menu_changed {
            WALKING.store(false, Ordering::Relaxed);
            STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).reset();
            if !wheel {
                if menu {
                    release_all_held_into_menu();
                } else {
                    release_all_held(false);
                }
                if !menu {
                    press_again(base, veh);
                }
            }
        } else if veh != was_veh {
            if veh {
                WALKING.store(false, Ordering::Relaxed);
            } else {
                STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).reset();
            }
            retranslate_held(base, menu);
        } else if !menu && !wheel && !veh && !minigame {
            // On foot a held key follows its line: an action that comes on while the key is down
            // (walking, a few seconds after a save loads) takes the key from the one it went to.
            retranslate_tick += 1;
            if retranslate_tick.is_multiple_of(5) {
                retranslate_held(base, false);
            }
        }
        was_veh = veh;
        if crate::settings::settings().rico.listen {
            let legacy = screen::Legacy {
                menu,
                map,
                free_move,
                wheel,
                phone: phone_up(),
                hotwire,
                rotate,
                gym: typing::screen(),
                vehicle: veh,
                walking: action_active(play),
            };
            screen_watch.poll(base, &legacy);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HeldKey {
    key: u32,
    source: u32,
    axis: bool,
    value: f32,
}

impl HeldKey {
    fn part(&self) -> usize {
        if self.key & PARTIAL_MARK != 0 { partial::part(self.source) } else { partial::MOVE }
    }
}

static HELD: pengvin_probe::Mutex<Vec<HeldKey>> = pengvin_probe::Mutex::new(Vec::new());

fn is_trigger(source: u32) -> bool {
    matches!(source, 0x3009 | 0x300c)
}

fn axis_value(held: &[HeldKey], source: u32) -> f32 {
    let in_menu = IN_MENU.load(Ordering::Relaxed);
    let sum: f32 = held
        .iter()
        .filter(|h| h.source == source)
        .map(|h| if in_menu { h.value } else { h.value * partial::scale(h.part()) })
        .sum();
    if is_trigger(source) {
        sum.clamp(0.0, 1.0)
    } else {
        sum.clamp(-1.0, 1.0)
    }
}

fn button_down(held: &[HeldKey], source: u32) -> bool {
    held.iter().any(|h| h.source == source)
}

#[cfg(test)]
fn apply_press(
    held: &mut Vec<HeldKey>,
    key: u32,
    source: u32,
    axis: bool,
    value: f32,
    emit: impl FnMut(u32, u32, f32),
) {
    apply_press_many(held, key, &[(source, axis, value)], emit);
}

fn apply_press_many(
    held: &mut Vec<HeldKey>,
    key: u32,
    sources: &[(u32, bool, f32)],
    mut emit: impl FnMut(u32, u32, f32),
) {
    if held.iter().any(|h| h.key == key) || sources.is_empty() {
        return;
    }
    for &(source, axis, value) in sources {
        if axis {
            let before = axis_value(held, source);
            held.push(HeldKey {
                key,
                source,
                axis,
                value,
            });
            let after = axis_value(held, source);
            if (after - before).abs() > 1e-4 {
                emit(source, 3, after);
            }
        } else {
            let was_down = button_down(held, source);
            held.push(HeldKey {
                key,
                source,
                axis,
                value,
            });
            if !was_down {
                emit(source, 7, 1.0);
            }
        }
    }
}

fn apply_release(held: &mut Vec<HeldKey>, key: u32, mut emit: impl FnMut(u32, u32, f32)) {
    let mut touched: Vec<(u32, bool, f32, bool)> = Vec::new();
    for h in held.iter().filter(|h| h.key == key) {
        if !touched.iter().any(|t| t.0 == h.source) {
            let before_val = if h.axis {
                axis_value(held, h.source)
            } else {
                0.0
            };
            let was_down = if !h.axis {
                button_down(held, h.source)
            } else {
                false
            };
            touched.push((h.source, h.axis, before_val, was_down));
        }
    }
    if touched.is_empty() {
        return;
    }
    held.retain(|h| h.key != key);
    for (source, axis, before_val, was_down) in touched {
        if axis {
            let after = axis_value(held, source);
            if (after - before_val).abs() > 1e-4 {
                emit(source, 3, after);
            }
        } else if was_down && !button_down(held, source) {
            emit(source, 11, 0.0);
        }
    }
}

/// Sent at once, on their own, any of them put up the title's "controller
/// disconnected" screen within 50 ms, and it stayed while the key was held.
/// screen. A key's own pad event followed by the key's event never did; the
/// two the other way round did at every press, W's too. The title's thread
/// is not it: the keyboard's events come on several of its threads.
static PENDING: pengvin_probe::Mutex<Vec<Event>> = pengvin_probe::Mutex::new(Vec::new());

fn send_pad_event(source: u32, kind: u32, value: f32) {
    PENDING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Event {
            source: source << 8 | PAD_INDEX,
            kind,
            extra: 0,
            value,
        });
}

/// A pad event sent at once (this fork): for a key's own pad events, sent inside that key's
/// event ahead of the key itself (the order upstream found never shows the controller screen),
fn send_pad_event_now(object: usize, handler: Handler, source: u32, kind: u32, value: f32) {
    let ev = Event {
        source: source << 8 | PAD_INDEX,
        kind,
        extra: 0,
        value,
    };
    // SAFETY: the title's event buffer handler locks object+8 internally before appending.
    unsafe { handler(object as *mut c_void, &ev) };
}

fn flush(event: &Event) {
    if event.kind == 11 {
        let _held = HELD.lock().unwrap_or_else(|p| p.into_inner());
        DOWN.lock().unwrap_or_else(|p| p.into_inner()).retain(|&key| key != event.source >> 8);
    }
    let events = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|p| p.into_inner()));
    if events.is_empty() {
        return;
    }
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return;
    };
    for ev in &events {
        // SAFETY: the title's event buffer handler locks object+8 internally before appending.
        unsafe { handler(object as *mut c_void, ev) };
    }
}

fn press_again(base: usize, veh: bool) {
    if SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none()
    {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let down = DOWN.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if down.is_empty() {
        return;
    }
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    for key in down {
        if held.iter().any(|h| h.key == key) || dpad_arrow(key) {
            continue;
        }
        let Some((_, play, _)) = map.iter().find(|(k, _, _)| *k == key) else {
            continue;
        };
        if matches!(play.first(), Some(&WALK_TOGGLE | &WALK_HOLD)) {
            continue;
        }
        let Some((id, sources)) = resolve_active_sources(base, play) else {
            continue;
        };
        let sources = signed(key, id, sources, negations());
        if matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL)
            || (is_radio(id) && veh)
        {
            continue;
        }
        apply_press_many(&mut held, key, &sources, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), action = format_args!("{id:#010x}"), "key still down pressed again on return to play");
    }
}

static NUMPAD: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

static MAP_WASD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn map_wasd() -> (f32, f32) {
    let b = MAP_WASD.load(Ordering::Relaxed);
    let on = |bit: u8| f32::from(u8::from(b & (1 << bit) != 0));
    (on(3) - on(2), on(0) - on(1))
}

// I/J/K/L control pitch and bank in the pilot's seat, leaving the camera on the mouse.
fn flight_stick(bit: u8) -> Option<(u32, bool, f32)> {
    Some(match bit {
        4 => (0x3011, true, -1.0),
        5 => (0x3011, true, 1.0),
        6 => (0x3010, true, -1.0),
        7 => (0x3010, true, 1.0),
        _ => return None,
    })
}

fn piloting() -> bool {
    in_aircraft() && SEAT.load(Ordering::Relaxed) == SEAT_DRIVER && !IN_MENU.load(Ordering::Relaxed)
}

fn stick_bit(key: u32, aliases: &[u32; 4]) -> Option<u8> {
    match key {
        0x68 => Some(0),
        0x65 => Some(1),
        0x64 => Some(2),
        0x66 => Some(3),
        0x62 => Some(9),
        0 => None,
        _ => aliases.iter().position(|&vk| vk == key).map(|bit| bit as u8 + 4),
    }
}

fn numpad_stick() -> (f32, f32) {
    stick_axes(NUMPAD.load(Ordering::Relaxed))
}

fn stick_axes(mask: u16) -> (f32, f32) {
    // Give each physical key its own bit. Releasing I while Num8 is
    // still held, for instance, must not release the upward axis.
    let b = (mask | (mask >> 4) | (mask >> 8)) as u8;
    let on = |bit: u8| f32::from(u8::from(b & (1 << bit) != 0));
    (on(3) - on(2), on(0) - on(1))
}

/// The title's last input source (title 0x14ab7b114, `code << 8 | device`: keyboard 0, first
/// pad 1), found by snapshots after keyboard and pad inputs: after number pad 0 it held 0x6000, after the right stick's click
/// 0x300d01. The input frame (0x142232ff0) keeps it until an input event replaces it, and the
/// title takes the device in its low byte for the device in use (on the map it reads the pad's
/// sticks only while that is the pad, seen in the title).
const LAST_SOURCE: usize = 0xab7_b114;

/// The first pad's "connected" byte (its RAGE device 0x149ab1ce0 + 0x45c, what the
/// controller-disconnected check 0x142234800 asks through vtable +0x38 = 0x140329950). The pad
/// update 0x1407a4150 sets it each frame from the player's paired devices; a pad is paired once
/// its reading has a button down (seen in the title with a watch on the byte).
const PAD_CONNECTED: usize = 0x9ab_213c;

static PAIR_TAP: pengvin_probe::Mutex<Option<std::time::Instant>> = pengvin_probe::Mutex::new(None);

pub fn pair_tap_active() -> bool {
    PAIR_TAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(150))
}

/// Whether the stand-in pad is paired with the player (pad 1's connected byte).
pub fn pad_paired() -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    // SAFETY: the title's own image data, a byte it reads (pad 1's connected byte).
    base != 0 && unsafe { ((base + PAD_CONNECTED) as *const u8).read_volatile() } != 0
}

/// Arms the pairing tap (a right stick click in the stand-in pad's reading), at most every 2 s.
fn arm_pairing(why: &str) {
    let mut tap = PAIR_TAP.lock().unwrap_or_else(|p| p.into_inner());
    if tap.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(2)) {
        *tap = Some(std::time::Instant::now());
        tracing::info!(target: "keyboard_events", why, "stand-in pad not paired with the player: one right stick click in its reading pairs it");
    }
}

/// Whether RICO may press a pad button for a key now: only once the stand-in pad is paired. A pad
/// button's event from an unpaired pad makes the pad the device in use with nothing connected, and
/// the title shows its controller-disconnected screen (a prompt's E sent its button, the next B
/// brought the screen up). Unpaired, it arms the pairing and says no.
fn pad_ready(why: &str) -> bool {
    if pad_paired() {
        return true;
    }
    arm_pairing(why);
    false
}

/// Takes the stand-in pad for the title's device in use, once it is paired. The key's or mouse
/// button's device it replaces is kept for [`give_back_pad_device`].
pub fn claim_pad_device() {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: the title's own image data, a byte it reads (pad 1's connected byte).
    let paired = unsafe { ((base + PAD_CONNECTED) as *const u8).read_volatile() } != 0;
    static PAIRED: AtomicU8 = AtomicU8::new(2);
    if PAIRED.load(Ordering::Relaxed) != u8::from(paired)
        && PAIRED.swap(u8::from(paired), Ordering::Relaxed) != u8::from(paired)
    {
        tracing::info!(
            target: "keyboard_events",
            paired,
            "the player's pad pairs with the title, or is let go: its own connected byte"
        );
    }
    if !paired {
        arm_pairing("claim");
        // The pad is taken for the device in use only once it is paired: taken a frame before,
        // the title flashed its controller-disconnected screen once (seen in the title).
        return;
    }
    *LAST_CLAIM.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
    let at = (base + LAST_SOURCE) as *mut u32;
    // SAFETY: the title's own image data, an aligned u32 it reads and writes the same way.
    let before = unsafe { at.read_volatile() };
    let pad = 0x3012 << 8 | PAD_INDEX;
    if before != pad {
        // SAFETY: as above.
        unsafe { at.write_volatile(pad) };
        if is_keys_source(before) {
            let _ = CLAIMED_FROM.compare_exchange(0, before, Ordering::Relaxed, Ordering::Relaxed);
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed).is_multiple_of(50)
        {
            tracing::info!(target: "keyboard_events", before = format_args!("{before:#x}"), now = format_args!("{pad:#x}"), "mouse on a wheel / the map: the pad taken for the device in use");
        }
    }
}

/// The key's or mouse button's device in use a claim replaced (0: none since the last give-back).
static CLAIMED_FROM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_CLAIM: pengvin_probe::Mutex<Option<std::time::Instant>> = pengvin_probe::Mutex::new(None);

/// How long after the last claim the pad is still the screen's: claims come every poll while a
/// wheel, the map's keys, a minigame's stick or a flick holds it.
const CLAIM_GRACE: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a device-in-use source is a key's or a mouse button's (`vk << 8`), not a pad's.
pub fn is_keys_source(source: u32) -> bool {
    source != 0 && source >> 8 < 0x3000
}

/// In play, once nothing has claimed the pad for [`CLAIM_GRACE`] and no real controller was used
/// last: gives the title's device in use back to the key's or mouse button's device the claim
/// replaced, while the stand-in pad is still it. Left with the pad, the title reads the mouse's stick as a held right stick.
pub fn give_back_pad_device() {
    if CLAIMED_FROM.load(Ordering::Relaxed) == 0 {
        return;
    }
    if pad_first() {
        // A real controller was used last: the pad is the player's, not ours to give back.
        CLAIMED_FROM.store(0, Ordering::Relaxed);
        return;
    }
    if LAST_CLAIM.lock().unwrap_or_else(|p| p.into_inner()).is_some_and(|at| at.elapsed() < CLAIM_GRACE) {
        return;
    }
    let keys = CLAIMED_FROM.swap(0, Ordering::Relaxed);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || keys == 0 {
        return;
    }
    let at = (base + LAST_SOURCE) as *mut u32;
    // SAFETY: the title's own image data, an aligned u32 it reads and writes the same way.
    let now = unsafe { at.read_volatile() };
    if is_keys_source(now) || now & 0xff != PAD_INDEX {
        return;
    }
    // SAFETY: as above.
    unsafe { at.write_volatile(keys) };
    tracing::info!(target: "keyboard_events", before = format_args!("{now:#x}"), now = format_args!("{keys:#x}"), "the device in use given back to the keys");
}

/// The keys reach the title as events of the pad's sources while its reading stays at rest, so the title took the keyboard
/// for the device in use and showed its controller-disconnected screen; with the keys in the reading too, the pad stays in use.
/// took the keyboard for the device in use: in the first mission's boat,
/// steering with A or D, it turned walking off and only its cursor's accept on
/// use while they are. Axes only: a value given twice is the same value, a
/// button pressed twice is two presses.
pub fn held_axes() -> [f32; 6] {
    let mut axes = keys_axes();
    // The typing test's triggers go in the reading only, as the hotwiring taps' stick does: the
    // title reads the pad's reading while the pad is the device in use.
    let typed = typing::level();
    if typed > 0.0 {
        claim_pad_device();
        axes[4] = axes[4].max(typed);
        axes[5] = axes[5].max(typed);
    }
    axes
}

fn keys_axes() -> [f32; 6] {
    let (nx, ny) = numpad_stick();
    let (mx, my) = map_wasd();
    if (mx, my) != (0.0, 0.0) {
        // The map reads the pad's sticks only while the pad is the device in use.
        claim_pad_device();
        return [mx, my, nx, ny, 0.0, 0.0];
    }
    let held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if IN_HOTWIRE.load(Ordering::Relaxed) && !IN_MENU.load(Ordering::Relaxed) {
        let (lx, ly) = minigame_left();
        return [
            lx,
            ly,
            (axis_value(&held, 0x3012) + nx).clamp(-1.0, 1.0),
            (-axis_value(&held, 0x3013) + ny).clamp(-1.0, 1.0),
            axis_value(&held, 0x3009),
            axis_value(&held, 0x300c),
        ];
    }
    if held.is_empty() {
        return [0.0, 0.0, nx, ny, 0.0, 0.0];
    }
    let in_veh = IN_VEHICLE.load(Ordering::Relaxed);
    let walk = WALKING.load(Ordering::Relaxed) && !in_veh && !IN_MENU.load(Ordering::Relaxed);
    let stick = |source: u32| {
        let v = axis_value(&held, source);
        if walk { v * WALK_SCALE } else { v }
    };
    let lx = {
        let ramp = STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner());
        if in_veh && ramp.active {
            ramp.current
        } else {
            stick(0x3010)
        }
    };
    [
        lx,
        -stick(0x3011),
        (axis_value(&held, 0x3012) + nx).clamp(-1.0, 1.0),
        (-axis_value(&held, 0x3013) + ny).clamp(-1.0, 1.0),
        axis_value(&held, 0x3009),
        axis_value(&held, 0x300c),
    ]
}

/// A key can be waiting for a hold, supplying a reading, or have sent a press.
/// Only the last needs an up. The ordinary pad sources (including a promoted
/// button and a panel's button) share ownership in `held`.
struct KeyHolds<'a> {
    deep: &'a mut Vec<DeepPress>,
    conditional: &'a mut Vec<u32>,
    buttons: &'a mut Vec<ButtonKey>,
    sight: &'a mut Option<(u32, bool)>,
    menu_rs: &'a mut Option<u32>,
    panel: &'a mut PanelLatch,
    radio: &'a mut RadioZ,
    camera: &'a mut CameraKey,
    wheel: &'a mut Option<(u32, std::time::Instant, std::time::Duration)>,
    held: &'a mut Vec<HeldKey>,
}

impl KeyHolds<'_> {
    fn cancel(&mut self, codes: impl Fn(u32) -> Vec<u32>, mut emit: impl FnMut(u32, u32, f32)) {
        let sight = self.sight.take();
        let menu_rs = self.menu_rs.take();
        *self.panel = PanelLatch::Idle;
        *self.radio = RadioZ::Idle;
        *self.camera = CameraKey::Idle;
        *self.wheel = None;

        let mut own: Vec<_> = self.deep.drain(..).filter(|p| p.own).map(|p| p.key).collect();
        for state in self.buttons.drain(..) {
            if let ButtonKey::Tap { key, pad: None, .. } = state {
                own.push(key);
            }
        }
        own.append(self.conditional);
        for key in own {
            for code in codes(key) {
                emit(code, 11, 0.0);
            }
        }
        if (sight.is_some_and(|(_, down)| down) || menu_rs.is_some()) && !button_down(self.held, PAD_R3) {
            emit(PAD_R3, 11, 0.0);
        }
        while let Some(key) = self.held.last().map(|h| h.key) {
            apply_release(self.held, key, &mut emit);
        }
    }
}

/// Into a menu the buffer handler needs a thread with a TEB (see [`release_all_held_into_menu`]).
fn release_all_held(into_menu: bool) {
    let target = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner());
    let send = |source, kind, value| {
        if let Some((object, handler)) = target {
            if into_menu {
                send_pad_event_now(object, handler, source, kind, value);
            } else {
                send_pad_event(source, kind, value);
            }
        }
    };
    // Take the same order as the press and poll paths: per-key owners before
    // HELD, then the radio and wheel that a native press can set under HELD.
    KeyHolds {
        deep: &mut DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner()),
        conditional: &mut DEEP_COND_HELD.lock().unwrap_or_else(|p| p.into_inner()),
        buttons: &mut BUTTON_STATE.lock().unwrap_or_else(|p| p.into_inner()),
        sight: &mut SIGHT_TAKEN.lock().unwrap_or_else(|p| p.into_inner()),
        menu_rs: &mut MENU_RS_TAKEN.lock().unwrap_or_else(|p| p.into_inner()),
        panel: &mut PANEL.lock().unwrap_or_else(|p| p.into_inner()),
        camera: &mut CAMERA_KEY.lock().unwrap_or_else(|p| p.into_inner()),
        held: &mut HELD.lock().unwrap_or_else(|p| p.into_inner()),
        radio: &mut RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()),
        wheel: &mut WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()),
    }.cancel(deep_codes, send);
    MENU_NATIVE.lock().unwrap_or_else(|p| p.into_inner()).clear();
    for (active, axis) in [
        (MAP_WASD.swap(0, Ordering::Relaxed) != 0, 0x3010),
        (NUMPAD.swap(0, Ordering::Relaxed) != 0, 0x3012),
    ] {
        if active {
            send(axis, 3, 0.0);
            send(axis + 1, 3, 0.0);
        }
    }
}

/// [`release_all_held`] into a menu from the menu watch ([`watch_menus`]), which has no TEB: on
/// a thread of its own that gets one, joined, so the keys are let go before the watch goes on as
/// when it sent them itself. From the watch the handler took a SIGSEGV at title +0x4b52 (`mov
/// rax, gs:[0x58]`) on the bar's menu opened with E. If the thread does not start,
/// the release goes with the next key ([`PENDING`]).
fn release_all_held_into_menu() {
    let started = pengvin_win32::thread::spawn_with_teb(
        pengvin_linux::thread::Class::Io,
        "menu release",
        0,
        || release_all_held(true),
    );
    match started {
        Ok(thread) => match thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(code)) => {
                tracing::warn!(target: "keyboard_events", code, "the menu's key release thread was ended by ExitThread");
            }
            Err(_) => tracing::warn!(target: "keyboard_events", "the menu's key release panicked"),
        },
        Err(e) => {
            tracing::warn!(target: "keyboard_events", "no thread for the menu's key release ({e}): sent with the next key");
            release_all_held(false);
        }
    }
}

/// A held key's moves between its line's actions this hold: `(key, from, to, when)`, the last one
/// per key, and the sources it may not move to again (`bounced`).
struct Moves {
    last: Vec<(u32, Vec<u32>, Vec<u32>, std::time::Instant)>,
    bounced: Vec<(u32, Vec<u32>)>,
}

static MOVES: pengvin_probe::Mutex<Moves> =
    pengvin_probe::Mutex::new(Moves { last: Vec::new(), bounced: Vec::new() });

/// Within this of a move A to B, a move back B to A says B ended because the key left A.
const BOUNCE: std::time::Duration = std::time::Duration::from_secs(3);

impl Moves {
    /// Whether the held key may move `from` -> `to` now; records the move if so. A move back
    /// within [`BOUNCE`] of the move that left `to` for `from` marks `from` bounced: the action
    /// there came on because the key held `to`, and it ended when the key left (the binoculars:
    /// raised by right click's L2, they put an L1 action on right click's line). The key does
    /// not go there again this hold.
    fn may_move(&mut self, key: u32, from: &[u32], to: &[u32], now: std::time::Instant) -> bool {
        if self.bounced.iter().any(|(k, s)| *k == key && s == to) {
            return false;
        }
        let back = self.last.iter().any(|(k, f, t, at)| {
            *k == key && f == to && t == from && now.duration_since(*at) < BOUNCE
        });
        if back {
            self.bounced.push((key, from.to_vec()));
        }
        self.last.retain(|(k, ..)| *k != key);
        self.last.push((key, from.to_vec(), to.to_vec(), now));
        true
    }

    /// Forgets the keys no longer held.
    fn keep(&mut self, held: &[u32]) {
        self.last.retain(|(k, ..)| held.contains(k));
        self.bounced.retain(|(k, _)| held.contains(k));
    }
}

/// Whether a held home key is on its own button with an action of that button still on: it
/// stays there. A home key stands for its button (`PAD_L2 = RightClick`), and another action of
/// its line coming on (the binoculars, raised by right click's INPUT_AIM on L2, put 0x6777b840 on
/// L1 ahead of it) does not take it off while its button's action holds.
fn holds_home_button(base: usize, key: u32, from: &[u32], actions: &[u32]) -> bool {
    let Some(button) = HOME_KEYS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|&&(_, vk)| vk == key)
        .map(|&(button, _)| button)
    else {
        return false;
    };
    from == [button]
        && actions.iter().any(|&id| {
            resolve_active_sources(base, &[id]).is_some_and(|(_, sources)| sources.iter().any(|s| s.0 == button))
        })
}

fn retranslate_held(base: usize, in_menu: bool) {
    if RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none()
    {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let mut keys: Vec<u32> = Vec::new();
    for h in held.iter() {
        if !keys.contains(&h.key) {
            keys.push(h.key);
        }
    }
    let mut moves = MOVES.lock().unwrap_or_else(|p| p.into_inner());
    moves.keep(&keys);
    if held.is_empty() {
        return;
    }
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    for key in keys {
        let Some((_, play, menu)) = map.iter().find(|(k, _, _)| *k == key) else {
            continue;
        };
        let actions: Vec<u32> = if in_menu {
            menu.iter().chain(play.iter()).copied().collect()
        } else {
            play.clone()
        };
        let Some((id, new_sources)) = resolve_active_sources(base, &actions) else {
            continue;
        };
        // As the press sent it: an axis the native keys negate for this key ("-ACTION") pushed the
        // other way. Unsigned, A held on the excavator's turn was re-sent pushing right.
        let new_sources = signed(key, id, new_sources, negations());
        let old_sources: Vec<(u32, bool, f32)> = held
            .iter()
            .filter(|h| h.key == key)
            .map(|h| (h.source, h.axis, h.value))
            .collect();
        let same = old_sources.len() == new_sources.len()
            && old_sources
                .iter()
                .zip(new_sources.iter())
                .all(|(a, b)| a.0 == b.0 && a.1 == b.1 && (a.2 - b.2).abs() <= 1e-4);
        if same {
            continue;
        }
        let from: Vec<u32> = old_sources.iter().map(|s| s.0).collect();
        let to: Vec<u32> = new_sources.iter().map(|s| s.0).collect();
        if holds_home_button(base, key, &from, &actions) {
            continue;
        }
        if !moves.may_move(key, &from, &to, std::time::Instant::now()) {
            continue;
        }
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), from = ?from.iter().map(|s| format!("{s:#x}")).collect::<Vec<_>>(), to = ?to.iter().map(|s| format!("{s:#x}")).collect::<Vec<_>>(), action = format_args!("{id:#010x}"), bounced = moves.bounced.iter().any(|(k, _)| *k == key), "held key re-sent: its line's active action changed");
        apply_release(&mut held, key, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
        apply_press_many(&mut held, key, &new_sources, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
    }
}

const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i].to_ascii_lowercase();
        h = h.wrapping_add(c as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn key_code(name: &str) -> Option<u32> {
    let n = name.trim();
    let named = match n.to_ascii_lowercase().as_str() {
        "space" => 0x20,
        "shift" => 0xa0,
        "rightshift" => 0xa1,
        "ctrl" => 0xa2,
        "rightctrl" => 0xa3,
        "alt" => 0xa4,
        "rightalt" => 0xa5,
        "tab" => 0x09,
        "esc" => 0x1b,
        "enter" => 0x0d,
        "backspace" => 0x08,
        "capslock" => 0x14,
        "insert" => 0x2d,
        "delete" => 0x2e,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "arrowup" => 0x26,
        "arrowdown" => 0x28,
        "arrowleft" => 0x25,
        "arrowright" => 0x27,
        "comma" => 0xbc,
        "period" => 0xbe,
        "minus" => 0xbd,
        "equals" => 0xbb,
        "leftbracket" => 0xdb,
        "rightbracket" => 0xdd,
        "semicolon" => 0xba,
        "quote" => 0xde,
        "slash" => 0xbf,
        "backslash" => 0xdc,
        "backquote" => 0xc0,
        "leftclick" => 0x7c,
        "rightclick" => 0x7d,
        "middleclick" => 0x7e,
        "mouse4" => 0x7f,
        "mouse5" => 0x80,
        "wheelup" => 0x81,
        "wheeldown" => 0x82,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let up = n.to_ascii_uppercase();
    if n == "ı" {
        return Some(u32::from(b'I'));
    }
    if up.len() == 1 && up.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(u32::from(up.as_bytes()[0]));
    }
    if let Some(f) = up
        .strip_prefix('F')
        .and_then(|d| d.parse::<u32>().ok())
        .filter(|f| (1..=12).contains(f))
    {
        return Some(0x6f + f);
    }
    if let Some(d) = up
        .strip_prefix("NUMPAD")
        .and_then(|d| d.parse::<u32>().ok())
        .filter(|d| *d <= 9)
    {
        return Some(0x60 + d);
    }
    None
}

fn parse_native_keys(text: &str) -> Vec<KeyEntry> {
    let ids = |s: &str| -> Vec<u32> {
        s.split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| a.strip_prefix('-').unwrap_or(a))
            .map(|a| match a.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).unwrap_or(0),
                None => joaat(a),
            })
            .filter(|&id| id != 0)
            .collect()
    };
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .filter_map(|l| {
            let (key, actions) = l.split_once('=')?;
            let key = key_code(key)?;
            let (play, menu) = actions.split_once('|').unwrap_or((actions, ""));
            let (play, menu) = (ids(play), ids(menu));
            (!play.is_empty() || !menu.is_empty()).then_some((key, play, menu))
        })
        .collect()
}

/// The (key, action) pairs of a native keys text written "-ACTION": the key drives that axis action
/// on its negative half (W and A on the movement axes, whose pad binding is the whole stick).
fn negated_axes(text: &str) -> Vec<(u32, u32)> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .filter_map(|l| {
            let (key, actions) = l.split_once('=')?;
            Some((key_code(key)?, actions))
        })
        .flat_map(|(key, actions)| {
            actions
                .split([',', '|'])
                .filter_map(|a| a.trim().strip_prefix('-'))
                .map(|a| match a.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16).unwrap_or(0),
                    None => joaat(a),
                })
                .filter(|&id| id != 0)
                .map(move |id| (key, id))
                .collect::<Vec<_>>()
        })
        .collect()
}

static NEGATED: std::sync::OnceLock<Vec<(u32, u32)>> = std::sync::OnceLock::new();

fn negations() -> &'static [(u32, u32)] {
    NEGATED.get().map_or(&[], Vec::as_slice)
}

/// `sources` of action `id` as key `vk` sends them: an axis the native keys negate for that key
/// pushed the other way.
fn signed(vk: u32, id: u32, mut sources: Vec<(u32, bool, f32)>, negated: &[(u32, u32)]) -> Vec<(u32, bool, f32)> {
    if negated.contains(&(vk, id)) {
        for s in sources.iter_mut().filter(|s| s.1) {
            s.2 = -s.2;
        }
    }
    sources
}

fn is_axis(source: u32) -> bool {
    matches!(source, 0x3009 | 0x300c | 0x3010..=0x3013)
}

/// Chord/combo binding entry vtable (`0x1465B4E00`, e.g. `INPUT_SPECIAL_ABILITY` = `L3 + R3`,
/// `INPUT_SELECT_ITEM_WHEEL` = `RB + DDown`): ALL pad sources in `desc` must be held together.
const CHORD_ENTRY_VTABLE: usize = 0x65b_4e00;

/// A scripted screen: not on foot, not driving, no menu or wheel (a minigame, a mission's machine).
/// Its scripts turn on their d-pad and stick actions together, and a key's line meets the d-pad's
/// first ([`resolve_active_sources`]).
static SCRIPTED_SCREEN: AtomicBool = AtomicBool::new(false);

fn is_left_stick(source: u32) -> bool {
    matches!(source, 0x3010 | 0x3011)
}

/// Of a key's active actions (their sources, in the line's order), the one it sends: the first, but
/// on a scripted screen the first on the left stick when the first is not, so W pushes the stick a
/// screen reads (the borescope's push / pull, the excavator's arm) and not the script's d-pad up
/// or a vehicle's trigger that came first on its line.
fn pick_active<T: Copy>(found: &[(T, u32)], scripted: bool) -> Option<T> {
    let first = found.first()?;
    if scripted && !is_left_stick(first.1)
        && let Some(stick) = found.iter().find(|f| is_left_stick(f.1))
    {
        return Some(stick.0);
    }
    Some(first.0)
}

/// Where the player sits, as the loader reads it from the title: [`SEAT_NONE`] on foot (or not
/// read), [`SEAT_DRIVER`], [`SEAT_PASSENGER`].
static SEAT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(SEAT_NONE);
/// The vehicle the player is in is a helicopter or a plane.
static AIRCRAFT: AtomicBool = AtomicBool::new(false);
const SEAT_NONE: u8 = 0;
const SEAT_DRIVER: u8 = 1;
const SEAT_PASSENGER: u8 = 2;

/// The player's seat and vehicle, from the loader's read of the title each few frames. The title
/// keeps the driver's and a passenger's actions on in every seat, and every vehicle's actions in
/// every vehicle, so the actions alone cannot say either.
pub fn set_vehicle(in_vehicle: bool, driver: bool, aircraft: bool) {
    let seat = seat_of(in_vehicle, driver);
    let was = SEAT.swap(seat, Ordering::Relaxed);
    let was_aircraft = AIRCRAFT.swap(in_vehicle && aircraft, Ordering::Relaxed);
    if was != seat || was_aircraft != (in_vehicle && aircraft) {
        tracing::info!(target: "keyboard_events", seat, aircraft = in_vehicle && aircraft, "player's seat");
    }
}

fn in_aircraft() -> bool {
    AIRCRAFT.load(Ordering::Relaxed)
}

fn seat_of(in_vehicle: bool, driver: bool) -> u8 {
    match (in_vehicle, driver) {
        (false, _) => SEAT_NONE,
        (true, true) => SEAT_DRIVER,
        (true, false) => SEAT_PASSENGER,
    }
}

/// The seat conditions ([`DRIVER_ID`], [`PASSENGER_ID`], [`AIRCRAFT_ID`]) for a seat and vehicle;
/// None for any other condition.
fn seat_condition(id: u32, seat: u8, aircraft: bool) -> Option<bool> {
    match id {
        DRIVER_ID => Some(seat == SEAT_DRIVER),
        PASSENGER_ID => Some(seat == SEAT_PASSENGER),
        AIRCRAFT_ID => Some(seat != SEAT_NONE && aircraft),
        _ => None,
    }
}

fn resolve_active_sources(base: usize, actions: &[u32]) -> Option<(u32, Vec<(u32, bool, f32)>)> {
    let scripted = SCRIPTED_SCREEN.load(Ordering::Relaxed);
    if !scripted || actions.len() < 2 {
        return resolve_first_active(base, actions);
    }
    let found: Vec<(usize, u32)> = actions
        .iter()
        .enumerate()
        .filter_map(|(i, &id)| resolve_first_active(base, &[id]).and_then(|(_, s)| s.first().map(|f| (i, f.0))))
        .collect();
    let i = pick_active(&found, true)?;
    resolve_first_active(base, &[actions[i]])
}

fn resolve_first_active(base: usize, actions: &[u32]) -> Option<(u32, Vec<(u32, bool, f32)>)> {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return None;
    }
    for &id in actions {
        let Some(action) = (0..count)
            .map(|i| array + i * 0x160)
            .find(|&a| read32(a + 0x128) == id)
        else {
            continue;
        };
        if read32(action + 0x158) & 2 == 0 || read32(action + 4) == 0 || read(action + 8) == 0 {
            continue;
        }
        // The first binding with a pad record, not just the first binding: a key's own binding
        // put first (`reorder`, keys in use) has none, and the arrow keys then sent nothing for
        // the menus' up / down, whose first binding is the wheel's (photo mode).
        let list = read(action + 8);
        for b in 0..(read32(action + 4) as usize).min(16) {
            let entry = read(list + 8 * b);
            let desc = if entry == 0 { 0 } else { read(entry + 0x10) };
            let rec_count = if desc == 0 {
                0
            } else {
                read32(desc + 4) as usize
            };
            if rec_count == 0 {
                continue;
            }
            let is_chord = read(entry) == base + CHORD_ENTRY_VTABLE;
            let records = read(desc + 8);
            let mut out: Vec<(u32, bool, f32)> = Vec::new();
            for r in 0..rec_count {
                let rec = records + r * 12;
                let (source, flags) = (read32(rec), read32(rec + 8) & 0xff);
                if !(0x3000..=0x3013).contains(&source) {
                    continue;
                }
                if out.iter().any(|&(s, _, _)| s == source) {
                    continue;
                }
                let axis = is_axis(source);
                let value = if axis && flags == 1 { -1.0 } else { 1.0 };
                out.push((source, axis, value));
                if !is_chord {
                    break;
                }
            }
            if !out.is_empty() {
                return Some((id, out));
            }
        }
    }
    None
}

/// A radio key (one the binds give INPUT_VEH_NEXT_RADIO or INPUT_VEH_RADIO_WHEEL: Period, or a
/// key of the player's) in a vehicle: held past [`RADIO_HOLD`], d-pad left (held: the radio menu;
/// in a car both radio actions are off and the d-pad is what opens it); tapped, the d-pad button of
/// its other action that is on (a key also on INPUT_REVEAL_HUD: d-pad down, the HUD and the objective), else
/// a double tap of d-pad left: in a car d-pad left tapped once is the left indicator, and twice the
/// radio on / off (a player's taps of X in a car, run 20261213-014720). A key press
/// comes once, with no repeats while it is held, so the hold is timed by the pad's poll and both
/// buttons go in the stand-in pad's reading ([`radio_key_buttons`]), as the arrows' d-pad does.
const RADIO_HOLD: std::time::Duration = std::time::Duration::from_millis(175);
/// How long a tap holds its button in the reading: polls come every frame or so.
const RADIO_TAP: std::time::Duration = std::time::Duration::from_millis(150);
/// A d-pad left tap's two presses: each this long, with as long between them.
const RADIO_DOUBLE: std::time::Duration = std::time::Duration::from_millis(80);

#[derive(Debug, Clone, Copy, PartialEq)]
enum RadioZ {
    Idle,
    Down { key: u32, at: std::time::Instant, tap: u32 },
    Radio { key: u32 },
    /// `again`: a d-pad left tap, pressed a second time after [`RADIO_DOUBLE`] up.
    Tap { until: std::time::Instant, source: u32, again: bool },
    /// Between a double tap's two presses.
    Gap { until: std::time::Instant, source: u32 },
}

impl RadioZ {
    /// `tap`: the d-pad source a tap of the key holds.
    fn press(&mut self, key: u32, tap: u32, now: std::time::Instant) {
        if !matches!(*self, Self::Down { key: k, .. } | Self::Radio { key: k } if k == key) {
            *self = Self::Down { key, at: now, tap };
        }
    }

    /// Whether the release was this key's.
    fn release(&mut self, key: u32, now: std::time::Instant) -> bool {
        match *self {
            Self::Down { key: k, at, tap } if k == key => {
                *self = if now.duration_since(at) >= RADIO_HOLD {
                    Self::Idle
                } else if tap == DPAD_LEFT {
                    Self::Tap { until: now + RADIO_DOUBLE, source: tap, again: true }
                } else {
                    Self::Tap { until: now + RADIO_TAP, source: tap, again: false }
                };
                true
            }
            Self::Radio { key: k } if k == key => {
                *self = Self::Idle;
                true
            }
            _ => false,
        }
    }

    fn holds(&self, key: u32) -> bool {
        matches!(*self, Self::Down { key: k, .. } | Self::Radio { key: k } if k == key)
    }

    /// (a tap's d-pad source, d-pad left held) in the reading now.
    fn buttons(&mut self, now: std::time::Instant) -> (Option<u32>, bool) {
        match *self {
            Self::Down { key, at, .. } if now.duration_since(at) >= RADIO_HOLD => {
                *self = Self::Radio { key };
                (None, true)
            }
            Self::Radio { .. } => (None, true),
            Self::Tap { until, source, .. } if now < until => (Some(source), false),
            Self::Tap { until, source, again: true } => {
                *self = Self::Gap { until: until + RADIO_DOUBLE, source };
                (None, false)
            }
            Self::Gap { until, .. } if now < until => (None, false),
            Self::Gap { source, .. } => {
                *self = Self::Tap { until: now + RADIO_DOUBLE, source, again: false };
                (Some(source), false)
            }
            Self::Tap { .. } => {
                *self = Self::Idle;
                (None, false)
            }
            _ => (None, false),
        }
    }
}

static RADIO_Z: pengvin_probe::Mutex<RadioZ> = pengvin_probe::Mutex::new(RadioZ::Idle);

/// On in a vehicle (RICO's own condition, "Key unless RICO_IN_VEHICLE").
const IN_VEHICLE_ID: u32 = joaat("RICO_IN_VEHICLE");
const NEXT_CAMERA: u32 = joaat("INPUT_NEXT_CAMERA");
/// The camera key let go within this long in a vehicle is a camera change; held longer it is only
/// the cinematic camera (its own lines).
const CAMERA_HOLD: std::time::Duration = std::time::Duration::from_millis(250);
/// How long a camera change's tap holds the camera lines' inputs down.
const CAMERA_TAP: std::time::Duration = std::time::Duration::from_millis(100);

/// The camera key (the binds give it INPUT_NEXT_CAMERA "unless RICO_IN_VEHICLE") in a vehicle: the
/// key holds the cinematic camera through its own lines, and the camera change, which at the press
/// undid the cinematic camera, comes only from a tap: the camera lines' own inputs (the stand-ins'
/// codes, bound to those actions alone) go down at the release and up [`CAMERA_TAP`] later. The pad's
/// camera button is not pulsed: in a vehicle it is also the door and the vehicle's other actions.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CameraKey {
    Idle,
    Down { key: u32, at: std::time::Instant },
    Tap { until: std::time::Instant },
}

impl CameraKey {
    fn press(&mut self, key: u32, now: std::time::Instant) {
        if !matches!(*self, Self::Down { key: k, .. } if k == key) {
            *self = Self::Down { key, at: now };
        }
    }

    /// Whether the release is a tap: the camera change's inputs go down now.
    fn release(&mut self, key: u32, now: std::time::Instant) -> bool {
        let Self::Down { key: k, at } = *self else {
            return false;
        };
        if k != key {
            return false;
        }
        let tap = now.duration_since(at) < CAMERA_HOLD;
        *self = if tap { Self::Tap { until: now + CAMERA_TAP } } else { Self::Idle };
        tap
    }

    /// Whether a tap's inputs go up now.
    fn tap_over(&mut self, now: std::time::Instant) -> bool {
        match *self {
            Self::Tap { until } if now >= until => {
                *self = Self::Idle;
                true
            }
            _ => false,
        }
    }
}

static CAMERA_KEY: pengvin_probe::Mutex<CameraKey> = pengvin_probe::Mutex::new(CameraKey::Idle);
/// The codes a camera change's tap holds down until [`camera_key_poll`] lets them go.
static CAMERA_CODES: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
/// A camera change in a vehicle under way: (when the view's button went down, steps done).
static CAMERA_STEP: pengvin_probe::Mutex<Option<(std::time::Instant, u8)>> = pengvin_probe::Mutex::new(None);
/// The pad's d-pad down (the vehicle's HUD view, held).
const DPAD_DOWN: u32 = 0x3002;
/// The HUD view's CAMERA button (the pad's 0x3007 while the view is up).
const VIEW_CAMERA: u32 = 0x3007;
/// The HUD view's CAMERA button pressed for the camera key: (when, the button), let go 80 ms in.
static VIEW_CAMERA_TAP: pengvin_probe::Mutex<Option<(std::time::Instant, u32)>> = pengvin_probe::Mutex::new(None);

/// The loader has the title's view update ask [`take_view_step`] with its View query (a vehicle's
/// camera change without the HUD view).
pub static VIEW_STEP_HOOKED: AtomicBool = AtomicBool::new(false);
/// When a camera change was asked of the view update (ms since [`view_epoch`], 0: none).
static VIEW_STEP_AT: AtomicU64 = AtomicU64::new(0);
/// How long an asked camera change waits for the view update before it is dropped (the update
/// runs each frame in play; where it does not, a change asked then must not come later).
const VIEW_STEP_WAIT_MS: u64 = 250;

fn view_epoch() -> std::time::Instant {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

fn view_ms() -> u64 {
    // 1 at the earliest, so 0 stays "none".
    view_epoch().elapsed().as_millis() as u64 + 1
}

/// A camera change for the view update's next View query.
pub fn ask_view_step() {
    view_epoch();
    VIEW_STEP_AT.store(view_ms(), Ordering::Relaxed);
}

/// A camera change asked at `at` (0: none) is still for the view update at `now`.
fn view_step_in_time(at: u64, now: u64) -> bool {
    at != 0 && now.saturating_sub(at) <= VIEW_STEP_WAIT_MS
}

/// Whether a camera change is waiting for the view update (still in time); it stays asked.
pub fn view_step_asked() -> bool {
    view_step_in_time(VIEW_STEP_AT.load(Ordering::Relaxed), view_ms())
}

/// The view update's View query: whether a camera change was asked (in time), taken once.
pub fn take_view_step() -> bool {
    view_step_in_time(VIEW_STEP_AT.swap(0, Ordering::Relaxed), view_ms())
}

/// Each poll: a camera change's steps: the view's CAMERA button down 450 ms after the view's
/// button (the view is up about 300 ms after its button; at 250 ms the press came before it and
/// did nothing), up 80 ms later, the view's button up at 650 ms.
fn camera_step_poll(object: usize, handler: Handler) {
    let mut step = CAMERA_STEP.lock().unwrap_or_else(|p| p.into_inner());
    let Some((at, done)) = *step else {
        return;
    };
    let ms = at.elapsed().as_millis();
    let (next, source, kind, value) = match done {
        0 if ms >= 450 => (1, VIEW_CAMERA, 7, 1.0),
        1 if ms >= 530 => (2, VIEW_CAMERA, 11, 0.0),
        2 if ms >= 650 => (3, DPAD_DOWN, 11, 0.0),
        _ => return,
    };
    send_pad_event_now(object, handler, source, kind, value);
    *step = (next < 3).then_some((at, next));
}

// The menu watch has no TEB. The next pad poll or key event on a title
// thread must retire lost holds before accepting a new press of the same key.
static CHECK_PICKUP_HOLDS: AtomicBool = AtomicBool::new(false);

fn check_pickup_holds(deep: &[DeepPress], object: usize, handler: Handler) {
    if CHECK_PICKUP_HOLDS.swap(false, Ordering::Relaxed) {
        let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
        release_lost_pickups(deep, &mut held, |source, kind, value| {
            send_pad_event_now(object, handler, source, kind, value);
        });
    }
}

/// Each poll of the stand-in pad (the title's thread): a camera change's inputs go up when its tap is over.
pub fn camera_key_poll() {
    let target = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((object, handler)) = target {
        if CHECK_PICKUP_HOLDS.load(Ordering::Relaxed) {
            check_pickup_holds(&DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner()), object, handler);
        }
        map_via_pause_poll(object, handler);
        camera_step_poll(object, handler);
        let mut tap = VIEW_CAMERA_TAP.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, button)) = *tap
            && at.elapsed() >= std::time::Duration::from_millis(80)
        {
            send_pad_event_now(object, handler, button, 11, 0.0);
            *tap = None;
        }
    }
    if !CAMERA_KEY.lock().unwrap_or_else(|p| p.into_inner()).tap_over(std::time::Instant::now()) {
        return;
    }
    let codes = std::mem::take(&mut *CAMERA_CODES.lock().unwrap_or_else(|p| p.into_inner()));
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return;
    };
    for code in codes {
        send_pad_event_now(object, handler, code, 11, 0.0);
    }
}

/// The camera lines (INPUT_NEXT_CAMERA, INPUT_SWITCH_CAMERA) `key` reaches through a stand-in (a
/// conditional line): their codes.
fn camera_codes(key: u32) -> Vec<u32> {
    let stand_ins: Vec<u32> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(id, _)| CAMERA_ACTIONS.contains(id))
        .flat_map(|(_, keys)| keys.iter().copied().filter(|&k| k != key && real_key(k) == key).collect::<Vec<_>>())
        .collect();
    let mut codes: Vec<u32> = Vec::new();
    for stand_in in stand_ins {
        for code in deep_codes(stand_in) {
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
    }
    codes
}

const CAMERA_ACTIONS: [u32; 2] = [NEXT_CAMERA, joaat("INPUT_SWITCH_CAMERA")];

/// A key's press or release, for [`CameraKey`]: in a vehicle, out of menus.
fn camera_key(me: &Relay, key: u32, kind: u32) {
    let now = std::time::Instant::now();
    let send = |code: u32, kind: u32, value: f32| send_pad_event_now(me.object as usize, me.handler, code, kind, value);
    if kind == 11 {
        if !CAMERA_KEY.lock().unwrap_or_else(|p| p.into_inner()).release(key, now) {
            return;
        }
        if !IN_VEHICLE.load(Ordering::Relaxed) {
            // On foot the key's camera lines reach no camera step of the title's (V tapped four
            // times: the view stayed). A tap is View's step there, as the pad's View button: not
            // while aiming (the key is the sight), nor while a prompt shows the key (inspect, a
            // smoke: the key is that prompt's), and only where the title's View would step.
            let free = !crate::turn::aiming_now()
                && prompt_showing(key).is_none()
                && !IN_WHEEL.load(Ordering::Relaxed)
                && !prompt_for_any(&MENU_BACK_ACTIONS);
            static FOOT_SAID: AtomicU64 = AtomicU64::new(0);
            if FOOT_SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), free, "camera key: a tap on foot, the camera change");
            }
            if free {
                ask_view_step();
            }
            return;
        }
        // The HUD view open (Z held): its CAMERA line shows the key. The key's camera line is
        // blocked in a vehicle, so the prompt gives the key no button of its own: the tap presses
        // the view's CAMERA button (the prompt's), once, as the pad does there.
        let view_prompt = prompt_showing(key).filter(|p| p.action == Some(NEXT_CAMERA));
        let in_view = view_prompt.is_some();
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 200 {
            tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), in_view, "camera key: a tap in a vehicle, the camera change");
        }
        if let Some(prompt) = view_prompt {
            if pad_ready("camera") {
                let button = prompt.source.unwrap_or(VIEW_CAMERA);
                send(button, 7, 1.0);
                *VIEW_CAMERA_TAP.lock().unwrap_or_else(|p| p.into_inner()) = Some((now, button));
            }
        } else if VIEW_STEP_HOOKED.load(Ordering::Relaxed) {
            // The title's view update takes it as a View press of its own: the next camera at once,
            // with no HUD view opened.
            ask_view_step();
        } else if pad_ready("camera") {
            // Out of the view a vehicle's camera changes only there: the view's button (d-pad down)
            // held and its CAMERA button (the pad's 0x3007 there) tapped, as on the pad. The key's
            // own camera inputs did nothing in a vehicle.
            send(DPAD_DOWN, 7, 1.0);
            *CAMERA_STEP.lock().unwrap_or_else(|p| p.into_inner()) = Some((now, 0));
        }
        let _ = camera_codes;
        return;
    }
    if kind != 7 {
        return;
    }
    // A new press before the last tap's inputs went up: up first, so this one is a press of its own.
    for code in std::mem::take(&mut *CAMERA_CODES.lock().unwrap_or_else(|p| p.into_inner())) {
        send(code, 11, 0.0);
    }
    let on_foot_without_hook = !IN_VEHICLE.load(Ordering::Relaxed) && !VIEW_STEP_HOOKED.load(Ordering::Relaxed);
    if on_foot_without_hook || IN_MENU.load(Ordering::Relaxed) || camera_codes(key).is_empty() {
        *CAMERA_KEY.lock().unwrap_or_else(|p| p.into_inner()) = CameraKey::Idle;
        return;
    }
    CAMERA_KEY.lock().unwrap_or_else(|p| p.into_inner()).press(key, now);
}

pub fn radio_wheel_held() -> bool {
    matches!(*RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()), RadioZ::Radio { .. })
}

/// The radio menu is open: held open by a radio key ([`radio_wheel_held`]), or any other wheel in a
/// vehicle that no weapon wheel key or the car's aim opened (X, the d-pad left's home key, opens the
/// radio too; the weapon wheel's tab action is on there, so it read as a weapon wheel and the mouse
/// scrolled the stations).
pub fn radio_wheel_open() -> bool {
    radio_wheel_held()
        || (IN_VEHICLE.load(Ordering::Relaxed)
            && IN_WHEEL.load(Ordering::Relaxed)
            && !WEAPON_WHEEL.load(Ordering::Relaxed))
}

/// A wheel is up in a vehicle (the radio menu, as soon as it opens: its prompts ask their pictures
/// before [`radio_wheel_open`] can tell the radio from the weapon wheel).
pub fn vehicle_wheel_up() -> bool {
    IN_VEHICLE.load(Ordering::Relaxed) && IN_WHEEL.load(Ordering::Relaxed)
}

/// The radio key's buttons for the stand-in pad's reading, each poll: (a tap's d-pad source
/// 0x3000..=0x3003, d-pad left held).
pub fn radio_key_buttons() -> (Option<u32>, bool) {
    let dpad = button_key_poll();
    panel_poll();
    let now = std::time::Instant::now();
    let (tap, held) = RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()).buttons(now);
    (tap.or(dpad), held)
}

fn radio_held(key: u32) -> bool {
    RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()).holds(key)
}

/// Whether `key` is a radio key: the binds give it a radio action.
fn is_radio_key(key: u32) -> bool {
    BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|(id, keys)| is_radio(*id) && keys.contains(&key))
}

/// The d-pad source a tap of radio key `key` holds: that of its first other bound action that is
/// on, if it is on the d-pad, else d-pad left (the next station).
fn radio_tap_source(base: usize, key: u32) -> u32 {
    let others: Vec<u32> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(id, keys)| !is_radio(*id) && keys.contains(&key))
        .map(|(id, _)| *id)
        .collect();
    let source = if base == 0 {
        None
    } else {
        resolve_active_sources(base, &others).and_then(|(_, sources)| sources.first().map(|s| s.0))
    };
    source.filter(|s| (0x3000..=0x3003).contains(s)).unwrap_or(DPAD_LEFT)
}

/// The pad's d-pad left (the title's picture table +0x619d170: 0x3003 is its left arrow).
const DPAD_LEFT: u32 = 0x3003;

/// The yaw actions of planes and helicopters (the rudder).
const YAW_ACTIONS: [u32; 4] = [
    joaat("INPUT_VEH_PLANE_YAW_LEFT"),
    joaat("INPUT_VEH_FLY_YAW_LEFT"),
    joaat("INPUT_VEH_PLANE_YAW_RIGHT"),
    joaat("INPUT_VEH_FLY_YAW_RIGHT"),
];

/// Whether `key` is bound to a yaw action that is on: in a plane Z is the rudder, not the radio
/// (the radio key's press went to [`RadioZ`] in every vehicle, and Z never yawed a plane).
fn yaw_key(base: usize, key: u32) -> bool {
    if base == 0 {
        return false;
    }
    let ids: Vec<u32> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(id, keys)| YAW_ACTIONS.contains(id) && keys.contains(&key))
        .map(|(id, _)| *id)
        .collect();
    ids.into_iter().any(|id| action_active(find_action(base, id, &mut 0)))
}

/// Whether the key's event is a radio key's in a vehicle ([`RadioZ`]), and so not its deep binds':
/// on foot, and in menus, the key does its binds.
fn radio_key(key: u32, kind: u32) -> bool {
    let now = std::time::Instant::now();
    let mut z = RADIO_Z.lock().unwrap_or_else(|p| p.into_inner());
    if kind == 11 {
        return z.release(key, now);
    }
    if kind != 7 {
        return z.holds(key);
    }
    if !is_radio_key(key) {
        return z.holds(key);
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let veh = IN_VEHICLE.load(Ordering::Relaxed);
    let menu = IN_MENU.load(Ordering::Relaxed);
    if !veh || menu || yaw_key(base, key) {
        return z.holds(key);
    }
    let tap = radio_tap_source(base, key);
    if cfg!(feature = "diagnostics") {
        let radio_on = base != 0 && action_active(find_action(base, VEH_RADIO_ACTION, &mut 0));
        let wheel_on = base != 0 && action_active(find_action(base, VEH_RADIO_WHEEL, &mut 0));
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), radio_on, wheel_on, tap = format_args!("{tap:#x}"), "radio key: a press in a vehicle");
    }
    z.press(key, tap, now);
    true
}

/// Deep bindings (`input.key_binds = { keys = "Space=INPUT_JUMP,INPUT_VEH_HANDBRAKE;F=INPUT_..." }`): each
/// key gets a source of its own in the title's input system, code `DEEP_BASE | vk` (an unused
/// code of the pad's class, which the title's buffer lets through), and that source is added
/// only to the actions named for it. The key then does those actions and nothing else: it is
static DEEP: std::sync::OnceLock<Vec<(u32, Vec<u32>)>> = std::sync::OnceLock::new();
/// A deep bind in `BINDS`: the key's virtual-key code with this mark. Its real source code is
/// made at activation from the action's own first button: `vk << 16 | button` (Space on JUMP's
/// A, 0x3006: 0x203006). The game's logic reads the button from the low bits, so it takes the
/// press as that button, while the source is the key's own and bound only where asked.
const DEEP_MARK: u32 = 0x8000_0000;
/// The low bits of every key's source code: the pad's class (0x3000, which the title's buffer
/// lets through), a button number no pad has.
const DEEP_LOW: u32 = 0x30ff;
/// Repeat suppression covers every route. Only a key sent as its own input
/// has deep sources to release when a physical up is missing.
#[derive(Debug)]
struct DeepPress {
    key: u32,
    own: bool,
    missed: bool,
}

static DEEP_HELD: pengvin_probe::Mutex<Vec<DeepPress>> = pengvin_probe::Mutex::new(Vec::new());
static DEEP_CODES: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

fn deep_codes(vk: u32) -> Vec<u32> {
    DEEP_CODES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(k, _)| *k == vk)
        .map(|&(_, c)| c)
        .collect()
}

pub(crate) type DeepKeys = (Vec<(u32, Vec<u32>)>, [u32; 4], u32);

pub(crate) fn parse_deep_binds(spec: &str) -> Result<DeepKeys, String> {
    let mut keys: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut moves = MOVE_DEFAULTS;
    let mut partial = partial::KEY;
    for bind in spec.split(';').filter(|bind| !bind.trim().is_empty()) {
        let (key, actions) = bind
            .split_once('=')
            .ok_or_else(|| format!("`{bind}` is not KEY=ACTION,ACTION"))?;
        let vk = key_code(key.trim()).ok_or_else(|| format!("`{}` is not a key", key.trim()))?;
        let mut placed = false;
        let ids = actions
            .split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .filter(|a| {
                if *a == PARTIAL_PRESS.0 {
                    partial = vk;
                    placed = true;
                    return false;
                }
                let direction = movement(a);
                if let Some(direction) = direction {
                    moves[direction] = vk;
                    placed = true;
                }
                direction.is_none()
            })
            .map(|a| match a.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok().ok_or_else(|| format!("`{a}` is not an action")),
                None if a.starts_with("INPUT_") => Ok(joaat(a)),
                None => Ok(joaat(&format!("INPUT_{a}"))),
            })
            .collect::<Result<Vec<u32>, String>>()?;
        if ids.is_empty() {
            if placed {
                continue;
            }
            return Err(format!("`{bind}` names no action"));
        }
        if let Some((_, saved)) = keys.iter_mut().find(|(key, _)| *key == vk) {
            saved.extend(ids);
        } else {
            keys.push((vk, ids));
        }
    }
    Ok((keys, moves, partial))
}

/// A key's conditions: "K unless A + B" (blocked while any is active), "K if A + B" (only while all
/// are), or both, "K if A unless B". "exclusive A" is A held exclusive by a screen, not A active.
/// Up to four in all; None without one.
fn conditions(key: &str) -> Option<(&str, [u64; 4])> {
    let (rest, unless) = match key.split_once(" unless ") {
        Some((k, c)) => (k, Some(c)),
        None => (key, None),
    };
    let (k, when) = match rest.split_once(" if ") {
        Some((k, c)) => (k, Some(c)),
        None => (rest, None),
    };
    if unless.is_none() && when.is_none() {
        return None;
    }
    let id_of = |term: &str| -> u64 {
        let (name, mark) = match term.strip_prefix("exclusive ") {
            Some(name) => (name.trim(), EXCLUSIVE_MARK),
            None => match term.strip_prefix("shown ") {
                Some(name) => (name.trim(), SHOWN_CONDITION_MARK),
                None => term.strip_prefix("prompt ").map_or((term, 0), |name| (name.trim(), PROMPT_CONDITION_MARK)),
            },
        };
        let id = name
            .strip_prefix("0x")
            .map_or_else(|| joaat(name), |hex| u32::from_str_radix(hex, 16).unwrap_or(0));
        u64::from(id) | mark
    };
    let terms = |c: Option<&str>, mark: u64| -> Vec<u64> {
        c.map(|c| {
            c.split('+')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|n| id_of(n) | mark)
                .collect()
        })
        .unwrap_or_default()
    };
    let mut ids = [0u64; 4];
    for (slot, id) in ids.iter_mut().zip(terms(when, IF_MARK).into_iter().chain(terms(unless, 0))) {
        *slot = id;
    }
    Some((k.trim(), ids))
}

pub struct Binding<'a> {
    pub action: &'a str,
    pub key: &'a str,
    pub qualifier: &'a str,
    pub range: std::ops::Range<usize>,
}

pub fn bindings(text: &str) -> Result<Vec<Binding<'_>>, String> {
    let mut bindings = Vec::new();
    for (index, row) in text.lines().enumerate() {
        let line = row.split('#').next().unwrap_or_default().trim();
        if line.is_empty() { continue; }
        let invalid = || format!("Invalid key binding on line {}.", index + 1);
        let (action, keys) = line.split_once('=').ok_or_else(invalid)?;
        let action = action.trim();
        let single = pad_button(action).is_some() || movement(action).is_some()
            || LOOK.contains(&action) || action == PARTIAL_PRESS.0;
        if action.is_empty() || (action.starts_with("PAD_") && !single)
            || action.strip_prefix("0x").is_some_and(|hex| u32::from_str_radix(hex, 16).unwrap_or(0) == 0)
        {
            return Err(invalid());
        }
        if keys.trim_matches(|c: char| c == ',' || c.is_whitespace()).is_empty() {
            return Err(invalid());
        }
        for part in keys.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            let key = if single {
                keys.trim()
            } else if let Some(key) = part.strip_suffix('!').or_else(|| part.strip_suffix('^')).or_else(|| part.strip_suffix('@')) {
                key.trim()
            } else {
                conditions(part).map_or(part, |(name, _)| name)
            };
            if key_code(key).is_none() {
                return Err(format!("Unknown key on line {}: {}", index + 1, key.chars().take(40).collect::<String>()));
            }
            let start = key.as_ptr() as usize - text.as_ptr() as usize;
            bindings.push(Binding { action, key, qualifier: part[key.len()..].trim(), range: start..start + key.len() });
        }
    }
    if bindings.is_empty() { return Err("No key bindings found.".into()); }
    Ok(bindings)
}

fn parse_key_binds_file(text: &str) -> Vec<(u32, Vec<u32>)> {
    let mut out: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut by_action: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut homes: Vec<(u32, u32)> = Vec::new();
    let mut button_keys: Vec<(u32, u32)> = Vec::new();
    let mut direct_keys: Vec<(u32, u32)> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((action, keys)) = line.split_once('=') else {
            continue;
        };
        let action = action.trim();
        if movement(action).is_some() || LOOK.contains(&action) || action == PARTIAL_PRESS.0 {
            continue;
        }
        if let Some(source) = pad_button(action) {
            match key_code(keys.trim()) {
                Some(vk) => homes.push((source, vk)),
                None => tracing::warn!(target: "keyboard_events", key = keys.trim(), action, "key binds: unknown key name"),
            }
            continue;
        }
        let id = if let Some(hex) = action.strip_prefix("0x") {
            u32::from_str_radix(hex, 16).unwrap_or(0)
        } else {
            joaat(action)
        };
        if id == 0 {
            continue;
        }
        for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            // "F unless INPUT_RELOAD": the key does this action only while that one is
            // inactive (F attacks only without a gun out). It goes through a stand-in key.
            // Several conditions with '+': any of them active blocks the key.
            // "F if INPUT_X": the reverse, the key does this action only while all are active
            // (kept as ids with the top bit set).
            // "R!": the key does this action through an input of its own, apart from the key's
            // other actions (block keeps working while right click's lock-on actions are up).
            // "B^": the key presses the action's own pad button while the action is on (instead of
            // its own input), so the title's tap and hold on that button apply: a tap of B is the
            // phone, a hold wAInk, as the pad's d-pad up.
            // "Z@": while the action is on, the key holds the action's own pad button from the press
            // and sends nothing else (the title reads some actions only from the button: a key's
            // own yaw input turned a helicopter ~10° in 4 s, the pad's button ~150°).
            let key = match key.strip_suffix('^') {
                Some(k) => {
                    if let Some(real) = key_code(k.trim()) {
                        button_keys.push((real, id));
                    }
                    k.trim()
                }
                None => match key.strip_suffix('@') {
                    Some(k) => {
                        if let Some(real) = key_code(k.trim()) {
                            direct_keys.push((real, id));
                        }
                        k.trim()
                    }
                    None => key,
                },
            };
            let (key, unless) = if let Some(k) = key.strip_suffix('!') {
                (k.trim(), Some([0u64; 4]))
            } else {
                match conditions(key) {
                    Some((k, ids)) => (k, Some(ids)),
                    None => (key, None),
                }
            };
            let Some(real) = key_code(key) else {
                tracing::warn!(target: "keyboard_events", key, action, "key binds: unknown key name");
                continue;
            };
            let vk = match unless {
                None => real,
                Some(cond) => {
                    let mut conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner());
                    match conds.iter().find(|c| c.0 == real && c.2 == cond) {
                        Some(c) => c.1,
                        None if conds.len() < STAND_INS => {
                            let n = conds.len() as u32;
                            let stand_in = stand_in_code(n);
                            conds.push((real, stand_in, cond));
                            stand_in
                        }
                        None => {
                            tracing::warn!(target: "keyboard_events", key, action, "key binds: no stand-in key left, this binding is dropped");
                            continue;
                        }
                    }
                }
            };
            let Some(vk) = Some(vk) else {
                tracing::warn!(target: "keyboard_events", key, action, "key binds: unknown key name");
                continue;
            };
            match out.iter_mut().find(|(k, _)| *k == vk) {
                Some((_, ids)) if !ids.contains(&id) => ids.push(id),
                Some(_) => {}
                None => out.push((vk, vec![id])),
            }
            match by_action.iter_mut().find(|(a, _)| *a == id) {
                Some((_, keys)) if !keys.contains(&vk) => keys.push(vk),
                Some(_) => {}
                None => by_action.push((id, vec![vk])),
            }
        }
    }
    *BY_ACTION.lock().unwrap_or_else(|p| p.into_inner()) = by_action;
    *BUTTON_KEYS.lock().unwrap_or_else(|p| p.into_inner()) = button_keys;
    *DIRECT_KEYS.lock().unwrap_or_else(|p| p.into_inner()) = direct_keys;
    // A home key is a key the binds file names (it drives the actions through the key's own
    // source) or a native key (they go on the end of its line).
    {
        let natives = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        homes.retain(|&(_, vk)| out.iter().any(|(k, _)| *k == vk) || natives.iter().any(|(k, _, _)| *k == vk));
    }
    *HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()) = homes;
    out
}

/// Each action that took its button's home key, with the key.
static HOMED: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

/// Each pad button's home key (`PAD_SQUARE = F`): it drives every action whose first binding is
/// that button and that the binds file gives no key, as the button would.
static HOME_KEYS: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());
/// Stable snapshot for icon generation and HUD queries, including calls that already hold input locks.
static HOME_PROMPTS: std::sync::OnceLock<Vec<(u32, u32)>> = std::sync::OnceLock::new();

pub(crate) fn pad_home(code: u32) -> Option<u32> {
    home_key(HOME_PROMPTS.get()?, code, true)
}

/// The pad source a `PAD_…` name in the binds file stands for.
fn pad_button(name: &str) -> Option<u32> {
    Some(match name {
        "PAD_DPAD_UP" => 0x3000,
        "PAD_DPAD_RIGHT" => 0x3001,
        "PAD_DPAD_DOWN" => 0x3002,
        "PAD_DPAD_LEFT" => 0x3003,
        "PAD_TRIANGLE" => 0x3004,
        "PAD_CIRCLE" => 0x3005,
        "PAD_CROSS" => 0x3006,
        "PAD_SQUARE" => 0x3007,
        "PAD_L1" => 0x3008,
        "PAD_L2" => 0x3009,
        "PAD_L3" => 0x300a,
        "PAD_R1" => 0x300b,
        "PAD_R2" => 0x300c,
        "PAD_R3" => 0x300d,
        "PAD_VIEW" => 0x300e,
        "PAD_OPTIONS" => 0x300f,
        _ => return None,
    })
}

/// Whether the line of a native key names action `id` (W accelerates, the arrows, right click): it
/// has a key, though the binds file gives it none. Only keys the binds file does not name work by
/// their native line.
fn native_key_has(id: u32) -> bool {
    let named = DEEP.get().map_or(&[][..], Vec::as_slice);
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner());
    let named: Vec<u32> = named.iter().filter_map(|(vk, _)| {
        match conds.iter().find(|c| c.1 == *vk) {
            Some(c) if c.2.iter().any(|id| id & PROMPT_CONDITION_MARK != 0) => None,
            Some(c) => Some(c.0),
            None => Some(*vk),
        }
    }).collect();
    drop(conds);
    KEY_MAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(vk, _, _)| !named.contains(vk))
        .any(|(_, play, menu)| play.contains(&id) || menu.contains(&id))
}

/// The home key of `button` when the action has no key of its own.
fn home_key(homes: &[(u32, u32)], button: u32, keyless: bool) -> Option<u32> {
    if !keyless {
        return None;
    }
    homes.iter().find(|h| h.0 == button).map(|h| h.1)
}

static BY_ACTION: pengvin_probe::Mutex<Vec<(u32, Vec<u32>)>> = pengvin_probe::Mutex::new(Vec::new());

fn binding_records(deep: &[(u32, Vec<u32>)]) -> Vec<(u32, u32, u32)> {
    let by_action = BY_ACTION.lock().unwrap_or_else(|p| p.into_inner());
    if by_action.is_empty() {
        return deep
            .iter()
            .flat_map(|(vk, actions)| actions.iter().map(move |&a| (a, DEEP_MARK | vk, 0)))
            .collect();
    }
    by_action
        .iter()
        .flat_map(|(a, keys)| keys.iter().map(move |vk| (*a, DEEP_MARK | vk, 0)))
        .collect()
}

fn primary_keys_snapshot() -> Vec<(u32, u32)> {
    BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter_map(|(id, keys)| {
            keys.first()
                .map(|&vk| (*id, ((vk & 0xff) << 16) | DEEP_LOW))
        })
        .collect()
}

fn first_key_of(id: u32) -> Option<u32> {
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())?;
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let base = IMAGE.load(Ordering::Relaxed);
    first_live(&keys, |vk| key_live(base, &conds, vk))
}

/// Whether a key (a stand-in for a conditional one) does its action now: a key with no
/// condition always does; a conditional one while its condition lets it through.
fn key_live(base: usize, conds: &[(u32, u32, [u64; 4])], vk: u32) -> bool {
    match conds.iter().find(|c| c.1 == vk) {
        Some(c) => base != 0 && cond_blocked(base, c.0, &c.2).is_empty(),
        None => true,
    }
}

/// The key a prompt shows of an action's keys in written order: the first that does the action
/// now, else the first written. So "R unless RICO_WEAPON_WHEEL_OPEN, E if RICO_WEAPON_WHEEL_OPEN"
/// shows R on the radio's wheel and E on the weapon wheel, and swapping keys stays one line.
fn first_live(keys: &[u32], live: impl Fn(u32) -> bool) -> Option<u32> {
    keys.iter().copied().find(|&vk| live(vk)).or_else(|| keys.first().copied())
}

// The map reads its own option actions even when the title builds the icon
// from the corresponding game menu action (Invite Partner at an activity).
const MAP_OPTIONS: [(u32, u32); 2] = [
    (joaat("INPUT_GAME_MENU_OPTION"), joaat("INPUT_MAP_MENU_OPTION")),
    (joaat("INPUT_GAME_MENU_EXTRA_OPTION"), joaat("INPUT_MAP_MENU_EXTRA_OPTION")),
];

pub(crate) fn map_option_key(asked: u32) -> Option<u32> {
    let &(_, id) = MAP_OPTIONS.iter().find(|&&(menu, _)| menu == asked)?;
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || !IN_MAP.load(Ordering::Relaxed) || !cond_active(base, id) || cond_active(base, asked) {
        return None;
    }
    own_key(id)
}

fn drives_map_option(key: u32) -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    base != 0 && IN_MAP.load(Ordering::Relaxed)
        && MAP_OPTIONS.iter().any(|&(_, id)| key_drives(key, id) && cond_active(base, id))
}

/// The key a prompt shows for a key's code the title asked: the key itself while it does its
/// action now; a conditional one that is blocked shows the live key of the action it is for.
pub fn prompt_key(vk: u32) -> u32 {
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let base = IMAGE.load(Ordering::Relaxed);
    if key_live(base, &conds, vk) {
        return real_key(vk);
    }
    let lists: Vec<Vec<u32>> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(_, keys)| keys.contains(&vk))
        .map(|(_, keys)| keys.clone())
        .collect();
    lists
        .iter()
        .find_map(|keys| keys.iter().copied().find(|&k| key_live(base, &conds, k)))
        .map_or_else(|| real_key(vk), real_key)
}

/// The keys that open the pause menu now, for the exit hold: a conditional one (Esc, only while
/// INPUT_FRONTEND_CANCEL is on) counts only while its condition lets it through, so holding Esc
/// where it is another screen's held Exit (the wardrobe) does not end the title.
/// Esc went down for a prompt and is still held: it is not the pause, and
/// not the host's exit hold either, until let go (an "Esc (hold)" exit or a put down whose prompt
/// went away while Esc was still held began the 2 s exit countdown and could end the title).
static ESC_SPENT: AtomicBool = AtomicBool::new(false);

pub fn pause_keys() -> Vec<u8> {
    let id = joaat("INPUT_FRONTEND_PAUSE");
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())
        .unwrap_or_default();
    let base = IMAGE.load(Ordering::Relaxed);
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    keys.into_iter()
        .filter(|&vk| key_live(base, &conds, vk))
        .map(real_key)
        .filter(|&vk| !(vk == ESC && ESC_SPENT.load(Ordering::Relaxed)))
        .filter_map(|vk| u8::try_from(vk).ok())
        .collect()
}

pub fn real_key(vk: u32) -> u32 {
    DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|c| c.1 == vk)
        .map_or(vk, |c| c.0)
}

/// asks for the menu up / down's WheelUp / WheelDown "unless INPUT_MOVE_LR" (0x9930ff / 0x9a30ff), which on foot never fire there; the style is the wheel's own d-pad up /
/// run 2026-12-08 21:55), which on foot never fire there; the style is the wheel's own d-pad up /
pub(crate) fn wheel_style_prompt_key(vk: u32) -> Option<u32> {
    if !weapon_wheel_open() {
        return None;
    }
    let move_lr = u64::from(joaat("INPUT_MOVE_LR"));
    let (real, cond) = DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|c| c.1 == vk)
        .map(|c| (c.0, c.2))?;
    if !cond.contains(&move_lr) {
        return None;
    }
    let action = match real {
        0x81 => WHEEL_STYLE_UP,
        0x82 => WHEEL_STYLE_DOWN,
        _ => return None,
    };
    let base = IMAGE.load(Ordering::Relaxed);
    if base != 0 && !action_active(find_action(base, action, &mut 0)) {
        return None;
    }
    let key = first_key_of(action)?;
    Some(real_key(key))
}

const WHEEL_STYLE_UP: u32 = 0xcb73_efb9;
const WHEEL_STYLE_DOWN: u32 = 0x5726_0f88;

const STAND_INS: usize = 36;

/// Key codes past the first 24 stand-ins: reserved or unassigned ones no keyboard sends, none in
/// the gamepad range 0xc3..=0xda.
const MORE_STAND_INS: [u32; 12] = [0x0a, 0x0b, 0x0e, 0x0f, 0x5e, 0xb8, 0xb9, 0xe8, 0x07, 0xc1, 0xc2, 0xe0];

/// The stand-in key code for the `n`th conditional or own-input binding: 0x88..=0x8f, then
/// 0x97..=0x9f, then 0x3a..=0x40, then [`MORE_STAND_INS`] (key codes no keyboard sends).
const fn stand_in_code(n: u32) -> u32 {
    if n < 8 {
        0x88 + n
    } else if n < 17 {
        0x97 + n - 8
    } else if n < 24 {
        0x3a + n - 17
    } else {
        MORE_STAND_INS[(n - 24) as usize]
    }
}
/// Its open and closed states have the same actions on, so no action of the title's tells them apart.
static LEGEND_OPEN: AtomicBool = AtomicBool::new(false);
const LEGEND_OPEN_ID: u32 = joaat("RICO_LEGEND_OPEN");

/// On while a prompt on screen shows the Esc key, for any action but the pause: the pause lines
/// give way to it ("Esc ... unless RICO_ESC_PROMPT"), and Esc does that prompt's action instead
/// ([`prompt_button`]). Several of these exits are holds (a shop's "Esc (hold)", a kettlebell
/// put down), which a pause on the press never lets through, and no action of the title's tells
/// these screens from play: their back actions are on in all of play too.
const ESC_PROMPT_ID: u32 = joaat("RICO_ESC_PROMPT");
const ESC: u32 = 0x1b;
/// A prompt's live icon asks for its picture every frame it is drawn ([`note_shown_picture`]); one
/// not asked for this long has gone.
const PROMPT_GONE_MS: u64 = 250;
/// Each key cap a live icon showed: (cap, the picture it was made with, when, `rotate_ms`). The
/// picture is the key's own cap, or a pad button's picture shown as that key (a prompt of an action
/// with no key, showing the key of another action on its button).
static SHOWN: pengvin_probe::Mutex<Vec<(i32, u32, u64)>> = pengvin_probe::Mutex::new(Vec::new());
/// The pause actions: a prompt for one of them is Esc's pause, not something to give way to.
const PAUSES: [u32; 4] = [
    joaat("INPUT_FRONTEND_PAUSE"),
    joaat("INPUT_FRONTEND_PAUSE_ALTERNATE"),
    joaat("INPUT_SCRIPT_PAUSE"),
    joaat("INPUT_SCRIPT_PAUSE_ALTERNATE"),
];
/// Marks a key's entry in [`HELD`] for its prompt's button, apart from its own sources.
const PROMPT_MARK: u32 = 0x4000_0000;

/// A live icon asked for `picture` and is shown as `shown` (`classes::live_answer`).
pub(crate) fn note_shown_picture(picture: u32, shown: i32) {
    if pad_first() || !u32::try_from(shown).is_ok_and(crate::prompts::is_key_cap) {
        return;
    }
    let now = rotate_ms();
    let mut kept = SHOWN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(k) = kept.iter_mut().find(|k| k.0 == shown) {
        (k.1, k.2) = (picture, now);
    } else if kept.len() < 128 {
        kept.push((shown, picture, now));
    }
}

/// A prompt on screen showing a key: the action it is for and that action's pad button, when known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyPrompt {
    action: Option<u32>,
    source: Option<u32>,
    /// Drawn in full, not greyed out: the pad's button would do it now.
    usable: bool,
}

/// The title's own table of the prompts on screen (its instructional buttons): `[image +
/// PROMPT_TABLE]` is a header (+0x0 the entries, +0x8 an entry's size, 0x58, +0xc capacity, +0x10
/// entries in use, which entries past it can still be drawn). An entry's +0x0 is the number shown
/// (the key cap RICO gave), +0x8 the action, +0x10 -1 once it is gone (0 or 1 while it is up),
/// +0x38 bit 1 set while it can be used (clear: drawn greyed out, as wAInk's WAINK IT with nothing
/// to study), +0x4c 1 while it is drawn. Found by scanning the title's memory across scripted
/// prompts coming and going (wAInk with and without a target, the weapon wheel, the pause menu,
/// the interaction prompts); the header's path held across runs, the entries move.
const PROMPT_TABLE: usize = 0x7bc_5dd8;

struct DrawnPrompt {
    picture: u32,
    action: u32,
    live: bool,
    usable: bool,
}

/// A pressed row stays drawn (+0x4c) as it fades, after +0x10 has changed to -1.
/// The label still belongs to that row, but it must no longer take input.
fn drawn_prompts() -> Option<impl Iterator<Item = DrawnPrompt>> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let in_guest = |a: usize| (0x1_0000_0000..0x7_8040_0000).contains(&a);
    let header = read(base + PROMPT_TABLE);
    if !in_guest(header) {
        return None;
    }
    let entries = read(header);
    let size = read32(header + 0x8) as usize;
    let capacity = read32(header + 0xc) as usize;
    if size != 0x58 || capacity == 0 || capacity > 64 || !in_guest(entries) {
        return None;
    }
    Some(
        (0..capacity)
            .map(move |i| entries + i * size)
            .filter(|&e| read32(e + 0x4c) == 1)
            .map(|e| DrawnPrompt {
                picture: read32(e),
                action: read32(e + 0x8),
                live: read32(e + 0x10) != u32::MAX,
                usable: read32(e + 0x38) & 0x2 != 0,
            }),
    )
}

/// The prompts on screen now, as the title has them: (the number shown, the action, usable). None
/// when the table does not read as one (not made yet, another build).
fn screen_prompts() -> Option<Vec<(u32, u32, bool)>> {
    Some(drawn_prompts()?.filter(|p| p.live).map(|p| (p.picture, p.action, p.usable)).collect())
}

/// The pad's right stick click: the sight while aiming, a menu's RS.
const PAD_R3: u32 = 0x300d;
/// A menu's own right stick click (a wAInk card's tabs, the map's): its prompt shows the key that
/// does it (C), so R3's home key there does nothing.
const MENU_RS_ACTIONS: [u32; 3] = [joaat("INPUT_GAME_MENU_RS"), joaat("INPUT_FRONTEND_RS"), joaat("INPUT_MAP_MENU_RS")];
/// A menu's back prompt (wAInk's and the phone's BACK, the pause menu's): a menu is up, so R3's
/// home key is no camera step there. wAInk's vehicle card draws its tabs outside the title's
/// prompt table; only its BACK is in it.
const MENU_BACK_ACTIONS: [u32; 2] = [joaat("INPUT_GAME_MENU_CANCEL"), joaat("INPUT_FRONTEND_CANCEL")];

/// Whether a usable prompt on screen shows key `vk`.
fn usable_prompt_showing(vk: u32) -> bool {
    prompt_showing(vk).is_some_and(|p| p.usable)
}
/// R3's home key taken by [`sight_key`]: (the key, whether it holds the pad's R3).
static SIGHT_TAKEN: pengvin_probe::Mutex<Option<(u32, bool)>> = pengvin_probe::Mutex::new(None);

/// Whether a prompt on screen is for one of `ids`, whatever key it shows.
fn prompt_for_any(ids: &[u32]) -> bool {
    if let Some(shown) = screen_prompts() {
        return shown.iter().any(|(_, action, _)| ids.contains(action));
    }
    let now = rotate_ms();
    let shown: Vec<u32> = SHOWN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|k| now.saturating_sub(k.2) <= PROMPT_GONE_MS)
        .map(|k| k.1)
        .collect();
    shown.into_iter().any(|picture| {
        let action = if crate::prompts::is_key_cap(picture) {
            crate::prompts::action::cap_action(picture)
                // SAFETY: an action of the title's array (cap_action checked its id), read only.
                .map(|o| unsafe { std::ptr::read_volatile((o + 0x128) as *const u32) })
        } else {
            i32::try_from(picture)
                .ok()
                .and_then(crate::prompts::pad_source_of_picture)
                .and_then(|(code, a, b)| crate::prompts::action::source_action(code, a, b))
        };
        action.is_some_and(|id| ids.contains(&id))
    })
}

/// The key of a menu's right stick click (INPUT_GAME_MENU_RS's, C) taken by [`menu_rs_key`].
static MENU_RS_TAKEN: pengvin_probe::Mutex<Option<u32>> = pengvin_probe::Mutex::new(None);

/// A press or release of the menus' RS key (C) while a menu's back prompt is on screen and none of
/// the key's own actions is on: the key holds the pad's R3, as R3's home key (V) did there before
/// it went quiet in menus. Cards whose page flip is an unnamed R3 action with no key of its own
/// (the gun shop's, gun modding's) flip on C as their prompt shows. Whether the event was taken.
fn menu_rs_key(me: &Relay, key: u32, kind: u32) -> bool {
    let send = |kind: u32, value: f32| send_pad_event_now(me.object as usize, me.handler, PAD_R3, kind, value);
    let mut taken = MENU_RS_TAKEN.lock().unwrap_or_else(|p| p.into_inner());
    if kind == 11 {
        if *taken != Some(key) {
            return false;
        }
        send(11, 0.0);
        *taken = None;
        return true;
    }
    if kind != 7 || IN_VEHICLE.load(Ordering::Relaxed) {
        return false;
    }
    let rs_key = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(id, _)| *id == joaat("INPUT_GAME_MENU_RS"))
        .is_some_and(|(_, keys)| keys.iter().any(|&k| real_key(k) == key));
    if !rs_key || !prompt_for_any(&MENU_BACK_ACTIONS) || key_busy(IMAGE.load(Ordering::Relaxed), key) || !pad_ready("menu rs") {
        return false;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 200 {
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), "menu RS key: a menu's back on screen and none of the key's own actions on, the pad's R3");
    }
    send(7, 1.0);
    *taken = Some(key);
    true
}

/// A press or release of R3's home key (V) on foot, taken whole:
/// - aiming, with no prompt showing the key: the key holds the pad's R3 itself and sends nothing
///   of its own. The pad's R3 there is the sight alone; the key's own input also reached the RB
///   actions bound to it (the lock-on study swung the view up as a scope came on) and the title
///   reads the sight from the button;
/// - a menu's RS or back prompt on screen (wAInk, its vehicle card's tabs shown on C, the pause
///   menu) and no usable prompt showing the key: the key does nothing (its own input reached the
///   card's R3 actions and switched the tab).
///
/// Whether the event was taken.
fn sight_key(me: &Relay, key: u32, kind: u32) -> bool {
    let send = |kind: u32, value: f32| send_pad_event_now(me.object as usize, me.handler, PAD_R3, kind, value);
    let mut taken = SIGHT_TAKEN.lock().unwrap_or_else(|p| p.into_inner());
    if kind == 11 {
        let Some((k, holds)) = *taken else {
            return false;
        };
        if k != key {
            return false;
        }
        if holds {
            send(11, 0.0);
        }
        *taken = None;
        return true;
    }
    if kind != 7 || IN_VEHICLE.load(Ordering::Relaxed) {
        return false;
    }
    let r3_home = HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|&(button, vk)| button == PAD_R3 && vk == key);
    if !r3_home {
        return false;
    }
    let sight = crate::turn::aiming_now() && prompt_showing(key).is_none();
    // Map options can appear inside a marker card, outside the prompt table.
    let menu = !sight && !usable_prompt_showing(key) && !drives_map_option(key)
        && prompt_for_any(&[MENU_RS_ACTIONS.as_slice(), &MENU_BACK_ACTIONS].concat());
    if sight && !pad_ready("sight") {
        return false;
    }
    if !sight && !menu {
        return false;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 200 {
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), sight, menu, "R3's home key: aiming, the pad's R3 alone (the sight); a menu's RS on screen, nothing");
    }
    if sight {
        send(7, 1.0);
    }
    *taken = Some((key, sight));
    true
}

/// The prompt on screen that shows key `vk`, if one does: from the title's own table of the
/// prompts on screen; where that does not read, from the pictures asked lately (a prompt asks its
/// picture once when it is made, so one that stays up drops out of these after `PROMPT_GONE_MS`).
fn prompt_showing(vk: u32) -> Option<KeyPrompt> {
    if let Some(shown) = screen_prompts() {
        let cap = crate::prompts::key_cap_for_vk(vk)?;
        // A usable prompt with the key first: a greyed one beside it does not take the key.
        let (_, action, usable) = shown
            .into_iter()
            .filter(|&(n, _, _)| i32::try_from(n).ok() == Some(cap))
            .max_by_key(|&(_, _, usable)| usable)?;
        // Some prompts draw a picture made for another action and are for an action with no pad
        // button of its own (wAInk's WAINK IT with a target: the study's V, the pad's RB): then the
        // button is that of the action the picture was made for.
        let object = find_action(IMAGE.load(Ordering::Relaxed), action, &mut 0);
        let source = first_pad_source(object)
            .or_else(|| u32::try_from(cap).ok().and_then(crate::prompts::action::cap_action).and_then(first_pad_source));
        return Some(KeyPrompt { action: Some(action), source, usable });
    }
    let cap = crate::prompts::key_cap_for_vk(vk)?;
    let (_, picture, at) = SHOWN.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|k| k.0 == cap).copied()?;
    if rotate_ms().saturating_sub(at) > PROMPT_GONE_MS {
        return None;
    }
    if crate::prompts::is_key_cap(picture) {
        let object = crate::prompts::action::cap_action(picture);
        Some(KeyPrompt {
            // SAFETY: an action of the title's array (cap_action checked its id), read only.
            action: object.map(|o| unsafe { std::ptr::read_volatile((o + 0x128) as *const u32) }),
            source: object.and_then(first_pad_source),
            usable: true,
        })
    } else {
        let (code, a, b) = crate::prompts::pad_source_of_picture(i32::try_from(picture).ok()?)?;
        Some(KeyPrompt {
            action: crate::prompts::action::source_action(code, a, b),
            source: Some(code),
            usable: true,
        })
    }
}

/// Whether a prompt on screen is for action `id`, whatever key or button it shows.
fn prompt_shown_for(id: u32) -> bool {
    let now = rotate_ms();
    let shown: Vec<u32> = SHOWN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|k| now.saturating_sub(k.2) <= PROMPT_GONE_MS)
        .map(|k| k.1)
        .collect();
    shown.into_iter().any(|picture| {
        let action = if crate::prompts::is_key_cap(picture) {
            crate::prompts::action::cap_action(picture)
                // SAFETY: an action of the title's array (cap_action checked its id), read only.
                .map(|o| unsafe { std::ptr::read_volatile((o + 0x128) as *const u32) })
        } else {
            i32::try_from(picture)
                .ok()
                .and_then(crate::prompts::pad_source_of_picture)
                .and_then(|(code, a, b)| crate::prompts::action::source_action(code, a, b))
        };
        action == Some(id)
    })
}

fn esc_prompt() -> Option<KeyPrompt> {
    prompt_showing(ESC).filter(|&p| obeys_esc_prompt(p))
}

/// A prompt showing Esc is followed unless it is the pause's own (its action a pause, or the pad's
/// Menu / View button).
fn obeys_esc_prompt(prompt: KeyPrompt) -> bool {
    !prompt.action.is_some_and(|id| PAUSES.contains(&id)) && !matches!(prompt.source, Some(0x300e | 0x300f))
}

/// Whether the binds give key `vk` action `id` now: a conditional line only while its condition
/// lets it through. A line blocked now gives the key nothing: `0x465e9946 = V unless RICO_AIMING`
/// (inspect) did not keep V, aiming, off the INSPECT prompt's button, which swung the view onto
/// the thing nearby as the sight came on.
fn key_drives(vk: u32, id: u32) -> bool {
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())
        .unwrap_or_default();
    // Inline bindings only populate DEEP. A file's conditional stand-ins
    // must still go through key_live even when the condition is false.
    if id == PICKUP && keys.is_empty() && DEEP.get().is_some_and(|binds| {
        binds.iter().any(|(key, actions)| *key == vk && actions.contains(&id))
    }) {
        return true;
    }
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let base = IMAGE.load(Ordering::Relaxed);
    drives_now(&keys, vk, |k| key_live(base, &conds, k))
        || HOMED.lock().unwrap_or_else(|p| p.into_inner()).contains(&(id, vk))
}

/// Of an action's keys (`keys`, conditional ones as the binds write them), whether one is key `vk`
/// and `live` (its line lets it through now).
fn drives_now(keys: &[u32], vk: u32, live: impl Fn(u32) -> bool) -> bool {
    keys.iter().any(|&k| real_key(k) == vk && live(k))
}

/// Whether key `vk` does something now: an action the binds give it is active, through a line whose
/// condition lets it through.
fn key_busy(base: usize, vk: u32) -> bool {
    key_busy_beyond(base, vk, &[])
}

/// [`key_busy`], not counting the actions in `skip`.
fn key_busy_beyond(base: usize, vk: u32, skip: &[u32]) -> bool {
    if base == 0 {
        return true;
    }
    let by_action = BY_ACTION.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    by_action.iter().any(|(id, keys)| {
        !skip.contains(id)
            && keys.iter().any(|&k| real_key(k) == vk && key_live(base, &conds, k))
            && cond_active(base, *id)
    })
}

const PICKUP: u32 = joaat("INPUT_PICKUP");
const PICKUP_MARK: u32 = 0x0800_0000;

/// Pickup and reload share a keyboard source but have different buttons. Keep the
/// title's pickup button first for the prompt maker, including after a device switch.
/// RICO still resolves the picture to the configured key through key_of_action.
fn binding_front(id: u32, codes: &[u32], pad_first: bool, primary: Option<u32>) -> Option<usize> {
    if id == PICKUP && codes.iter().any(|&code| is_deep_key_code(code))
        && let Some(lb) = codes.iter().position(|&code| code == 0x3008)
    {
        return (lb != 0).then_some(lb);
    }
    preferred_front_index(codes, pad_first, primary)
}

/// The range and ground pickups can both use the generic interaction ID.
/// Only its LB picture while the title marks pickup exclusive identifies it.
/// Activity alone is insufficient: pickup stays active away from an item.
fn is_pickup(picture: u32, id: u32, exclusive: impl Fn() -> bool) -> bool {
    const GENERIC_INTERACTION: u32 = 0x76a2_73f9;
    id == PICKUP || (id == GENERIC_INTERACTION
        && crate::prompts::pad_source_of_picture(picture as i32) == Some((0x3008, 0, 0))
        && exclusive())
}

fn pickup_offered(shown: &[(u32, u32, bool)], exclusive: impl Fn() -> bool) -> bool {
    shown.iter().any(|&(n, id, usable)| usable && is_pickup(n, id, &exclusive))
}

fn pickup_picture(shown: impl Iterator<Item = DrawnPrompt>, picture: u32, exclusive: impl Fn() -> bool) -> bool {
    // Prefer a live row to a fading one. Among equally usable rows, keep a
    // pickup regardless of the order in which the title filled the table.
    shown
        .filter(|p| p.picture == picture)
        .map(|p| (p.live, p.usable, is_pickup(p.picture, p.action, &exclusive)))
        .max()
        .is_some_and(|(_, _, pickup)| pickup)
}

pub(crate) fn pickup_picture_key(picture: u32) -> Option<u32> {
    if IN_MENU.load(Ordering::Relaxed) || IN_WHEEL.load(Ordering::Relaxed)
        || IN_VEHICLE.load(Ordering::Relaxed)
    {
        return None;
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let offered = pickup_picture(drawn_prompts()?, picture, || {
        let action = find_action(base, PICKUP, &mut 0);
        action_active(action) && exclusive::now(base, action)
    });
    offered.then(|| own_key(PICKUP)).flatten()
}

fn release_lost_pickups(deep: &[DeepPress], held: &mut Vec<HeldKey>, mut send: impl FnMut(u32, u32, f32)) {
    while let Some(marked) = held.iter().map(|h| h.key).find(|&marked| {
        marked & PICKUP_MARK != 0 && !deep.iter().any(|p| p.key == (marked & !PICKUP_MARK))
    }) {
        apply_release(held, marked, &mut send);
    }
}

fn release_pickup(held: &mut Vec<HeldKey>, key: u32, send: impl FnMut(u32, u32, f32)) -> bool {
    let marked = PICKUP_MARK | key;
    if !held.iter().any(|h| h.key == marked) {
        return false;
    }
    apply_release(held, marked, send);
    true
}

fn pickup_key(me: &Relay, key: u32, kind: u32) -> bool {
    let marked = PICKUP_MARK | key;
    let send = |source, kind, value| send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    if kind == 11 {
        // The prompt can disappear before the physical key comes up.
        return release_pickup(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), key, send);
    }
    if kind != 7 || IN_MENU.load(Ordering::Relaxed) || IN_WHEEL.load(Ordering::Relaxed)
        || IN_VEHICLE.load(Ordering::Relaxed) || !key_drives(key, PICKUP)
    {
        return false;
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let Some(shown) = screen_prompts() else { return false };
    let action = find_action(base, PICKUP, &mut 0);
    if !action_active(action) || !pickup_offered(&shown, || exclusive::now(base, action))
        || first_pad_source(action) != Some(0x3008) || !pad_ready("pickup")
    {
        return false;
    }
    apply_press_many(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), marked, &[(0x3008, false, 1.0)], send);
    true
}

/// The pad button a key holds for a prompt that shows it: the prompt's action's button, also when
/// the binds give the key that action. The title reads many of its prompts' holds and lifts from the
/// pad button itself, not from the action a key's own input holds: the kettlebell's LIFT (left and
/// right click, the pad's triggers) did nothing with both actions held at 1.0 by the keys, and lifted
/// with the triggers' buttons held. Both inputs go down and up together, so the action is pressed once.
fn prompt_source(prompt: KeyPrompt) -> Option<u32> {
    prompt.source.filter(|s| (0x3000..=0x300d).contains(s))
}

/// A key of the binds pressed or released while a prompt shows it: the prompt's button is held for
/// as long as the key is, so the key shown does what the prompt says, as the button would. Esc does
/// it always (its pause gives way, `RICO_ESC_PROMPT`); another key only while none of its own
/// actions is active, so it never does two things at once.
fn prompt_button(me: &Relay, key: u32, kind: u32) {
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    if kind == 11 {
        if key == ESC {
            ESC_SPENT.store(false, Ordering::Relaxed);
        }
        apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), PROMPT_MARK | key, send);
        return;
    }
    let prompt = if key == ESC { esc_prompt() } else { prompt_showing(key) };
    if key == ESC {
        ESC_SPENT.store(prompt.is_some(), Ordering::Relaxed);
    }
    if key != ESC && prompt.is_none() {
        return;
    }
    // A greyed-out prompt's button does nothing on the pad either: the key does nothing there.
    let wanted = prompt.filter(|p| p.usable).and_then(prompt_source);
    // A key the binds give the prompt's action does that action; its other actions being on does not
    // keep it off the prompt's button. Another key only takes the button while none of its own is on.
    let drives_it = prompt.and_then(|p| p.action).is_some_and(|id| key_drives(key, id));
    let busy = key != ESC && !drives_it && wanted.is_some() && key_busy(IMAGE.load(Ordering::Relaxed), key);
    let source = wanted.filter(|_| !busy);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 400 {
        tracing::info!(
            target: "keyboard_events",
            key = format_args!("{key:#x}"),
            prompt = prompt.is_some(),
            action = ?prompt.and_then(|p| p.action).map(|id| format!("{id:08x}")),
            prompt_source = ?prompt.and_then(|p| p.source).map(|s| format!("{s:#x}")),
            busy,
            sent = ?source.map(|s| format!("{s:#x}")),
            "key pressed: a prompt on screen shows it (Esc then not the pause)"
        );
    }
    // Not before the stand-in pad is paired: an unpaired pad's button brings up the title's
    // controller-disconnected screen. The key then acts as the key alone.
    if let Some(source) = source.filter(|_| pad_ready("prompt")) {
        apply_press_many(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), PROMPT_MARK | key, &[(source, false, 1.0)], send);
    }
}

/// The binds' `Key^` lines: (key, action). See [`button_key`].
static BUTTON_KEYS: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());
/// Marks a key's entry in [`HELD`] for a `Key^` line's button, apart from its own sources.
const BUTTON_MARK: u32 = 0x2000_0000;
/// A `Key^` key held this long is a hold: from then it holds its action's pad button.
const BUTTON_HOLD: std::time::Duration = std::time::Duration::from_millis(250);
/// How long a `Key^` key's tap holds the key's own input down (the title reads it each frame).
const BUTTON_TAP: std::time::Duration = std::time::Duration::from_millis(60);

#[derive(Debug, Clone, Copy, PartialEq)]
enum ButtonKey {
    /// Pressed, not yet a hold: nothing sent.
    Down { key: u32, at: std::time::Instant, button: u32 },
    /// A hold: the action's pad button is held.
    Holding { key: u32 },
    /// A tap: the key's own input (or, `pad`, the d-pad button pulsed for it) is down until then.
    Tap { key: u32, until: std::time::Instant, pad: Option<u32> },
}

impl ButtonKey {
    fn key(self) -> u32 {
        match self {
            Self::Down { key, .. } | Self::Holding { key } | Self::Tap { key, .. } => key,
        }
    }
}

static BUTTON_STATE: pengvin_probe::Mutex<Vec<ButtonKey>> = pengvin_probe::Mutex::new(Vec::new());

/// The pad button a press of `key` waits on for its `Key^` lines: the button of the first such
/// action that is on (out of menus, and not for a key with conditional lines).
fn button_for(base: usize, key: u32) -> Option<u32> {
    if base == 0 || IN_MENU.load(Ordering::Relaxed) {
        return None;
    }
    if DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|c| c.0 == key) {
        return None;
    }
    let ids: Vec<u32> = BUTTON_KEYS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|&&(vk, _)| vk == key)
        .map(|&(_, id)| id)
        .collect();
    ids.into_iter().find_map(|id| {
        let action = find_action(base, id, &mut 0);
        if !action_active(action) {
            return None;
        }
        first_pad_source(action).filter(|s| (0x3000..=0x300d).contains(s))
    })
}

/// The binds' `Key@` lines: (key, action). See [`direct_key`].
static DIRECT_KEYS: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());
/// Marks a `Key@` key's entry in [`HELD`], apart from its own sources and a `Key^` button. That
/// entry is the only record of the press [`direct_key`] took, so whatever lets [`HELD`] go (a menu,
/// lost focus: [`release_all_held`]) also ends the `Key@` hold, and the next press presses again.
const DIRECT_MARK: u32 = 0x1000_0000;

/// The pad button a press of `key` holds for its `Key@` lines: the button of the first such action
/// that is on, in a helicopter or a plane (out of menus): every vehicle's actions are on in every
/// vehicle, and in a car Z is the HUD view and C the look behind.
fn direct_button(base: usize, key: u32) -> Option<u32> {
    if base == 0 || IN_MENU.load(Ordering::Relaxed) || !in_aircraft() {
        return None;
    }
    let ids: Vec<u32> = DIRECT_KEYS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|&&(vk, _)| vk == key)
        .map(|&(_, id)| id)
        .collect();
    ids.into_iter().find_map(|id| {
        let action = find_action(base, id, &mut 0);
        if !action_active(action) {
            return None;
        }
        first_pad_source(action).filter(|s| (0x3000..=0x300d).contains(s))
    })
}

/// A press or release of a key with `Key@` lines: while such an action is on, the press holds that
/// action's pad button until the key is let go, and the key's own input is not sent (in an aircraft
/// Z is the rudder alone, not the HUD view as well). Whether the event was taken.
fn direct_key(me: &Relay, key: u32, kind: u32) -> bool {
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    let mark = DIRECT_MARK | key;
    let down = HELD.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|h| h.key == mark);
    match kind {
        11 => {
            if !down {
                return false;
            }
            apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), mark, send);
            true
        }
        7 => {
            if down {
                return true;
            }
            let Some(button) = direct_button(IMAGE.load(Ordering::Relaxed), key).filter(|_| pad_ready("Key@")) else {
                return false;
            };
            tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), button = format_args!("{button:#x}"), "key pressed: a Key@ key, its action's pad button");
            apply_press_many(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), mark, &[(button, false, 1.0)], send);
            true
        }
        _ => false,
    }
}

/// A press or release of a key with `Key^` lines while such an action is on: the title tells a
/// tap of a pad button from a hold (the pad's d-pad up: a tap the phone, a hold wAInk), but the
/// key's own input does the action at the press. So the press waits: let go within
/// [`BUTTON_HOLD`], the key's own input is sent as a tap (all its actions, as before); held longer,
/// it holds the action's pad button until let go, and the title's own hold applies. Whether the
/// event was taken.
fn button_key(me: &Relay, key: u32, kind: u32) -> bool {
    let now = std::time::Instant::now();
    let mut states = BUTTON_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let at = states.iter().position(|s| s.key() == key);
    if kind == 11 {
        let Some(i) = at else {
            return false;
        };
        match states[i] {
            ButtonKey::Down { button, .. } => {
                let pad = tap_dpad(IN_VEHICLE.load(Ordering::Relaxed), button);
                let duration = if pad.is_some() {
                    RADIO_TAP
                } else {
                    for code in deep_codes(key) {
                        send_pad_event_now(me.object as usize, me.handler, code, 7, 1.0);
                    }
                    BUTTON_TAP
                };
                states[i] = ButtonKey::Tap { key, until: now + duration, pad };
                tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), ?pad, "button key tapped");
            }
            ButtonKey::Holding { .. } => {
                states.swap_remove(i);
                let send = |source: u32, kind: u32, value: f32| {
                    send_pad_event_now(me.object as usize, me.handler, source, kind, value);
                };
                apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), BUTTON_MARK | key, send);
            }
            ButtonKey::Tap { .. } => return false,
        }
        return true;
    }
    if kind != 7 {
        return false;
    }
    if let Some(i) = at {
        // A new press during the last tap: that tap goes up first.
        if let ButtonKey::Tap { pad, .. } = states[i] {
            tap_up(me.object as usize, me.handler, key, pad);
            states.swap_remove(i);
        } else {
            return true;
        }
    }
    let Some(button) = button_for(IMAGE.load(Ordering::Relaxed), key) else {
        return false;
    };
    states.push(ButtonKey::Down { key, at: now, button });
    true
}

/// The d-pad button a tap of a `Key^` key pulses instead of its own input: in a vehicle, its
/// action's d-pad button. The title takes the phone in a vehicle from the pad's reading (its d-pad
/// up, as Arrow Up gives it through `gameinput`); B's own input (INPUT_PHONE's key binding) and an
/// Arrow Up key event did nothing there. On foot the key's own input keeps B's other actions (fire
/// mode, scope).
fn tap_dpad(in_vehicle: bool, button: u32) -> Option<u32> {
    (in_vehicle && (0x3000..=0x3003).contains(&button)).then_some(button)
}

fn tap_up(object: usize, handler: Handler, key: u32, pad: Option<u32>) {
    if pad.is_none() {
        for code in deep_codes(key) {
            send_pad_event_now(object, handler, code, 11, 0.0);
        }
    }
}

/// Each poll of the stand-in pad: a `Key^` key held past [`BUTTON_HOLD`] holds its button, a tap's
/// own input goes up when the tap is over.
fn button_key_poll() -> Option<u32> {
    // Pair the stand-in pad as soon as there is play, so the pad buttons keys press (B's hold)
    // never come from an unpaired pad.
    if IMAGE.load(Ordering::Relaxed) != 0 && !IN_MENU.load(Ordering::Relaxed) && !pad_paired() {
        arm_pairing("play");
    }
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return None;
    };
    let now = std::time::Instant::now();
    let mut states = BUTTON_STATE.lock().unwrap_or_else(|p| p.into_inner());
    let mut dpad = None;
    let mut i = 0;
    while i < states.len() {
        match states[i] {
            ButtonKey::Down { key, at, button } if now.duration_since(at) >= BUTTON_HOLD && pad_ready("Key^ hold") => {
                tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), button = format_args!("{button:#x}"), "key held: a hold of a Key^ key, its action's pad button");
                let send = |source: u32, kind: u32, value: f32| send_pad_event_now(object, handler, source, kind, value);
                apply_press_many(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), BUTTON_MARK | key, &[(button, false, 1.0)], send);
                states[i] = ButtonKey::Holding { key };
            }
            ButtonKey::Tap { key, until, pad } if now >= until => {
                tap_up(object, handler, key, pad);
                states.swap_remove(i);
                continue;
            }
            ButtonKey::Tap { pad: Some(button), .. } => dpad = Some(button),
            _ => {}
        }
        i += 1;
    }
    dpad
}

/// The character panel's key (a native key whose line opens it: Alt) let go within this long, with
/// no other key pressed meanwhile, is a tap: the panel stays open.
const PANEL_TAP: std::time::Duration = std::time::Duration::from_millis(250);
const SHOW_SWITCH_CHARACTER: u32 = joaat("INPUT_SHOW_SWITCH_CHARACTER");

/// The character panel (the pad holds d-pad right; with the partner near, his actions are on its face
/// buttons). Held, the panel's key holds the button as before. Tapped, the panel stays open, so its
/// actions are taken with their own keys alone and not with the panel's key held (Alt with Enter and
/// with Esc are the window's and the desktop's): the next key does its action, and the panel closes
/// when that key is let go. The panel's key again, a menu, or losing keyboard focus closes it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum PanelLatch {
    Idle,
    Down { key: u32, at: std::time::Instant, other: bool },
    Open { key: u32 },
    /// Open, and `by` (another key) is down: the panel closes when `by` is let go.
    Closing { key: u32, by: u32 },
}

static PANEL: pengvin_probe::Mutex<PanelLatch> = pengvin_probe::Mutex::new(PanelLatch::Idle);

fn panel_key(key: u32) -> bool {
    KEY_MAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(k, _, _)| *k == key)
        .is_some_and(|(_, play, _)| play.first() == Some(&SHOW_SWITCH_CHARACTER))
}

/// The character panel is up: its key held or tapped open. Esc there is the panel's (the pad's B:
/// the partner's hand over), never the pause, as `RICO_ESC_PROMPT`.
fn panel_open() -> bool {
    !matches!(*PANEL.lock().unwrap_or_else(|p| p.into_inner()), PanelLatch::Idle)
}

/// Lets the panel's button go (the panel key's own held sources).
fn panel_close(key: u32, send: impl FnMut(u32, u32, f32)) {
    apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), key, send);
    tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), "character panel: closed");
}

impl PanelLatch {
    /// The next state for a key's press (7) or release (11), whether the event is taken, and the
    /// panel key whose button to let go now. `panel_key`: `key` is the panel's key.
    fn step(self, key: u32, kind: u32, now: std::time::Instant, panel_key: bool, in_menu: bool, focused: bool) -> (Self, bool, Option<u32>) {
        match (self, kind) {
            (Self::Open { key: k } | Self::Closing { key: k, .. }, 7) if k == key => (Self::Idle, true, Some(k)),
            (Self::Open { key: k }, 7) => (Self::Closing { key: k, by: key }, false, None),
            (Self::Open { key: k } | Self::Closing { key: k, .. }, 11) if k == key => (self, true, None),
            (Self::Closing { key: k, by }, 11) if by == key => (Self::Idle, false, Some(k)),
            (Self::Down { key: k, at, other }, 7) if k != key && !other => (Self::Down { key: k, at, other: true }, false, None),
            (Self::Down { key: k, at, other }, 11) if k == key => {
                // Focus loss can synthesize a quick release; it must let the button go.
                if focused && !other && now.duration_since(at) < PANEL_TAP && !in_menu {
                    (Self::Open { key }, true, None)
                } else {
                    (Self::Idle, false, None)
                }
            }
            (Self::Idle, 7) if focused && !in_menu && panel_key => (Self::Down { key, at: now, other: false }, false, None),
            _ => (self, false, None),
        }
    }

    /// Close active panels without focus; menus only close panels latched by a tap.
    /// The caller must have a relay target before committing this transition.
    fn poll(&mut self, in_menu: bool, focused: bool) -> Option<u32> {
        let key = match *self {
            Self::Down { key, .. } if !focused => key,
            Self::Open { key } | Self::Closing { key, .. } if !focused || in_menu => key,
            _ => return None,
        };
        *self = Self::Idle;
        Some(key)
    }
}

/// A key's event for [`PanelLatch`]. Whether it was taken.
fn panel_latch(me: &Relay, key: u32, kind: u32) -> bool {
    let mut panel = PANEL.lock().unwrap_or_else(|p| p.into_inner());
    let is_panel = kind == 7 && matches!(*panel, PanelLatch::Idle) && panel_key(key);
    // Only latch creation and the panel key's own release need a focus check.
    let needs_focus = is_panel || (kind == 11 && matches!(*panel, PanelLatch::Down { key: k, .. } if k == key));
    let focused = !needs_focus || pengvin_win32::window::focused();
    let (next, taken, close) = panel.step(key, kind, std::time::Instant::now(), is_panel, IN_MENU.load(Ordering::Relaxed), focused);
    if matches!(next, PanelLatch::Open { .. }) && !matches!(*panel, PanelLatch::Open { .. }) {
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), "character panel: its key tapped, the panel stays open");
    }
    *panel = next;
    if let Some(k) = close {
        panel_close(k, |source, kind, value| send_pad_event_now(me.object as usize, me.handler, source, kind, value));
    }
    taken
}

/// Each poll: menus close latched panels; loss of keyboard focus releases any active panel.
fn panel_poll() {
    let mut panel = PANEL.lock().unwrap_or_else(|p| p.into_inner());
    if matches!(*panel, PanelLatch::Idle) {
        return;
    }
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return;
    };
    if let Some(key) = panel.poll(IN_MENU.load(Ordering::Relaxed), pengvin_win32::window::focused()) {
        panel_close(key, |source, kind, value| send_pad_event_now(object, handler, source, kind, value));
    }
}

fn cond_blocked(base: usize, key: u32, cond: &[u64; 4]) -> Vec<u64> {
    cond.iter()
        .filter(|&&id| id != 0)
        .filter(|&&id| {
            let action = id as u32;
            let active = if id & PROMPT_CONDITION_MARK != 0 {
                prompt_showing(key).is_some_and(|p| p.action == Some(action))
            } else if id & SHOWN_CONDITION_MARK != 0 {
                prompt_shown_for(action)
            } else if id & EXCLUSIVE_MARK != 0 {
                exclusive::now(base, find_action(base, action, &mut 0))
            } else {
                cond_active(base, action)
            };
            if id & IF_MARK != 0 { !active } else { active }
        })
        .copied()
        .collect()
}

fn is_stick(source: u32) -> bool {
    matches!(source, 0x3010..=0x3013)
}

fn key_stick(base: usize, vk: u32) -> Option<(u32, bool, f32)> {
    if base == 0 || matches!(real_key(vk), 0x81 | 0x82) {
        return None;
    }
    let (_, actions) = DEEP.get()?.iter().find(|(k, _)| *k == vk)?;
    actions.iter().find_map(|&id| {
        let (_, sources) = resolve_active_sources(base, &[id])?;
        match sources[..] {
            [stick] if is_stick(stick.0) => Some(stick),
            _ => None,
        }
    })
}

/// In a vehicle, the keys that hold a left-stick axis now through their stick lines (the forklift's
/// forks, a plane's pitch: Shift and Ctrl on the stick's Y), as (the key pushing it negative, the key
/// pushing it positive). Elsewhere, or for another source: none.
pub(crate) fn vehicle_stick_keys(code: u32) -> (Option<u32>, Option<u32>) {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || !IN_VEHICLE.load(Ordering::Relaxed) || !matches!(code, 0x3010 | 0x3011) {
        return (None, None);
    }
    if piloting() {
        let axis = code + 2;
        let pair = (look_key(axis, true), look_key(axis, false));
        if pair.0.is_some() && pair.1.is_some() {
            return pair;
        }
    }
    let Some(deep) = DEEP.get() else {
        return (None, None);
    };
    let candidates = source_actions(base, code);
    let (mut negative, mut positive) = (None, None);
    for (vk, ids) in deep {
        if !candidates.iter().any(|(id, action)| ids.contains(id) && action_active(*action)) {
            continue;
        }
        let vk = *vk;
        match key_stick(base, vk) {
            Some((source, _, value)) if source == code && value < 0.0 => {
                negative.get_or_insert(vk);
            }
            Some((source, _, value)) if source == code && value > 0.0 => {
                positive.get_or_insert(vk);
            }
            _ => {}
        }
        if negative.is_some() && positive.is_some() {
            break;
        }
    }
    (negative, positive)
}

fn hold_stick(me: &Relay, base: usize, vk: u32, press: bool) {
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    let stick = if press { key_stick(base, vk) } else { None };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if !press {
        apply_release(&mut held, DEEP_MARK | vk, send);
    } else if let Some(stick) = stick {
        apply_press_many(&mut held, DEEP_MARK | vk, &[stick], send);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
            tracing::info!(target: "keyboard_events", key = format_args!("{vk:#x}"), source = format_args!("{:#x}", stick.0), value = stick.2, "deep bind: key held as its stick action's stick");
        }
    }
}

const PARTIAL_MARK: u32 = 0x1000_0000;

fn partial_trigger(me: &Relay, key: u32, kind: u32) -> bool {
    let marked = PARTIAL_MARK | key;
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let pressed = held.iter().find(|h| h.key == marked).map(|h| h.source);
    match (kind, pressed) {
        (11, Some(trigger)) => {
            apply_release(&mut held, marked, send);
            partial::select(partial::part(trigger));
            true
        }
        (7, Some(_)) => true,
        (7, None) => {
            let base = IMAGE.load(Ordering::Relaxed);
            if !partial::on()
                || base == 0
                || IN_VEHICLE.load(Ordering::Relaxed)
                || IN_WHEEL.load(Ordering::Relaxed)
                || in_menu_now(base)
            {
                return false;
            }
            let Some(trigger) = HOME_KEYS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .find(|&&(button, vk)| vk == key && is_trigger(button))
                .map(|&(button, _)| button)
            else {
                return false;
            };
            if !source_actions(base, trigger).iter().any(|&(_, action)| action_active(action)) {
                return false;
            }
            apply_press_many(&mut held, marked, &[(trigger, true, 1.0)], send);
            partial::select(partial::part(trigger));
            tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), source = format_args!("{trigger:#x}"), percent = partial::percent(partial::part(trigger)), "partial press: the key holds its trigger part way");
            true
        }
        _ => false,
    }
}

/// Keys pressed in a menu list that went their native line's menu half instead of their deep binds
/// ([`menu_native_key`]), so their release goes the same way.
static MENU_NATIVE: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());

/// Whether a deep-bound key goes its native line's menu half, as the arrows do: in a menu list
/// (`in_list`: not the map, the weapon wheel or the PengVIn settings) while none of the actions
/// the binds give it is on, but those of that menu half, and no prompt shows it. A key's deep
/// binds send its own sources, which reach only the actions they are for, and menu lists read the
/// pad's buttons: the wheel (its binds' INPUT_FRONTEND_UP among them) left Help's list still, and
/// Arrow Right, once it unhooked a tow, no longer changed a setting. The menu half sends the first
/// active action's pad button. A release follows its press's way.
fn menu_native_key(key: u32, kind: u32, in_list: impl FnOnce() -> bool) -> bool {
    let mut keys = MENU_NATIVE.lock().unwrap_or_else(|p| p.into_inner());
    let was = keys.iter().position(|&k| k == key);
    match kind {
        7 => {
            if let Some(i) = was {
                keys.swap_remove(i);
            }
            let on = in_list();
            if on {
                keys.push(key);
            }
            on
        }
        11 => was.map(|i| keys.swap_remove(i)).is_some(),
        _ => was.is_some(),
    }
}

/// Key `vk`'s native line's menu half (the actions after its `|`).
fn menu_half(vk: u32) -> Vec<u32> {
    KEY_MAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(k, _, _)| *k == vk)
        .map(|(_, _, menu)| menu.clone())
        .unwrap_or_default()
}

// Allow A/D to yaw on aircraft without stealing walking and steering.
fn movement_yaw(key: u32, deep: &[(u32, Vec<u32>)], moves: &[u32; 4]) -> bool {
    moves.contains(&key) && deep.iter().any(|(vk, actions)| {
        *vk == key && !actions.is_empty() && actions.iter().all(|id| YAW_ACTIONS.contains(id))
    })
}

fn bound_key(key: u32, kind: u32) -> bool {
    if DEEP.get().is_some_and(|deep| movement_yaw(key, deep, &move_keys())) {
        // Repeats and key-up follow the press even if the player has since changed seats.
        if DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|p| p.key == key) {
            return true;
        }
        return kind == 7 && piloting()
            && !DOWN.lock().unwrap_or_else(|p| p.into_inner()).contains(&key);
    }
    if DEEP.get().is_some_and(|d| d.iter().any(|(k, _)| *k == key)) {
        return true;
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let conds: Vec<(u32, u32, [u64; 4])> = DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|c| c.0 == key)
        .copied()
        .collect();
    if conds.is_empty() {
        return false;
    }
    match kind {
        7 => conds.iter().any(|c| cond_blocked(base, c.0, &c.2).is_empty()),
        11 => {
            // Pickup consumes the press before a conditional key registers
            // its stand-in. Its own hold still needs the physical release.
            if HELD.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|h| h.key == (PICKUP_MARK | key)) {
                return true;
            }
            let held = DEEP_COND_HELD.lock().unwrap_or_else(|p| p.into_inner());
            conds.iter().any(|c| held.contains(&c.1))
        }
        _ => false,
    }
}

/// On foot INPUT_MOVE_LR, the `unless` of the menu up / down keys, stays active with the wheel open.
/// It is on from the press of the wheel's key, a frame or two before the wheel shows.
const WHEEL_OPEN_ID: u32 = joaat("RICO_WEAPON_WHEEL_OPEN");
/// The radio wheel held open by a key ([`radio_wheel_held`]): its tab actions are on in play too
/// (one of them is INPUT_COVER_AIM), so a key for its tab is gated on the wheel being open.
const RADIO_WHEEL_OPEN_ID: u32 = joaat("RICO_RADIO_WHEEL_OPEN");
/// On while the aim is held (RICO's own condition, "Key unless RICO_AIMING").
const AIMING_ID: u32 = joaat("RICO_AIMING");
/// The player's seat and vehicle ([`set_vehicle`]): "RightClick unless RICO_PASSENGER" keeps the
/// driver's aim off a passenger's right click.
const DRIVER_ID: u32 = joaat("RICO_DRIVER");
const PASSENGER_ID: u32 = joaat("RICO_PASSENGER");
const AIRCRAFT_ID: u32 = joaat("RICO_AIRCRAFT");

/// Movement and lock-on stay active at an object with menu controls. Walking also
/// keeps the menu actions active, but shares their d-pad buttons with play actions.
fn menu_scroll<I: Iterator<Item = u32>>(lock_on: bool, mut bindings: impl FnMut(u32) -> I) -> bool {
    if !lock_on {
        return true;
    }
    [(0x3000, joaat("INPUT_GAME_MENU_UP")), (DPAD_DOWN, joaat("INPUT_GAME_MENU_DOWN"))]
        .into_iter()
        .all(|(button, expected)| {
            let mut actions = bindings(button);
            actions.next() == Some(expected) && actions.all(|id| id == expected)
        })
}

fn cond_active(base: usize, id: u32) -> bool {
    if id == joaat("RICO_MENU_SCROLL") {
        let lock_on = action_active(find_action(base, joaat("INPUT_INTERACT_LOCKON"), &mut 0));
        return menu_scroll(lock_on, |button| source_actions(base, button).into_iter().map(|(id, _)| id));
    }
    if id == IN_VEHICLE_ID {
        return IN_VEHICLE.load(Ordering::Relaxed);
    }
    if id == LEGEND_OPEN_ID {
        return LEGEND_OPEN.load(Ordering::Relaxed);
    }
    if id == ESC_PROMPT_ID {
        return esc_prompt().is_some() || panel_open();
    }
    if id == WHEEL_OPEN_ID {
        return weapon_wheel_open();
    }
    if id == RADIO_WHEEL_OPEN_ID {
        return radio_wheel_open();
    }
    if let Some(on) = seat_condition(id, SEAT.load(Ordering::Relaxed), in_aircraft()) {
        return on;
    }
    if id == AIMING_ID {
        return crate::turn::aiming_now();
    }
    let mut c = 0;
    action_active(find_action(base, id, &mut c))
}

static DEEP_CONDS: pengvin_probe::Mutex<Vec<(u32, u32, [u64; 4])>> = pengvin_probe::Mutex::new(Vec::new());
/// A condition id with this bit: the action must be active (an `if`), not inactive. Above the
/// 32-bit name hash (inside it, a name whose hash had the top bit, `RICO_LEGEND_OPEN`, was an
/// `if` both ways, and its `unless` and `if` keys were one).
const IF_MARK: u64 = 1 << 32;
const EXCLUSIVE_MARK: u64 = 1 << 33;
const PROMPT_CONDITION_MARK: u64 = 1 << 34;
/// "shown A": a prompt on screen is for action A, whatever key it shows.
const SHOWN_CONDITION_MARK: u64 = 1 << 35;
static DEEP_COND_HELD: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());

/// The source map slot of `code` (its 0x78 bytes start at the code), for `dev.rico.listen`.
fn source_slot(base: usize, code: u32) -> Option<usize> {
    let map = base + SOURCE_MAP;
    let groups = read32(map) as usize;
    let table = read(map + 8);
    if groups == 0 || table == 0 || !groups.is_power_of_two() {
        return None;
    }
    for g in 0..groups {
        let group = table + g * 0x790;
        for i in 0..16 {
            if read8(group + i) & 0x80 == 0 && read32(group + 0x10 + i * 0x78) == code {
                return Some(group + 0x10 + i * 0x78);
            }
        }
    }
    None
}

unsafe fn translate(me: &Relay, e: &Event) {
    let key = e.source >> 8;
    if panel_latch(me, key, e.kind) {
        return;
    }
    // Left / right click on a weapon or item wheel: nothing (they would be its triggers and step
    // through the slot's items; the scroll wheel does that). Releases still go through.
    if e.kind == 7 && matches!(key, 0x7c | 0x7d) && IN_WHEEL.load(Ordering::Relaxed) {
        return;
    }
    if partial_trigger(me, key, e.kind) {
        return;
    }
    if matches!(e.kind, 7 | 11) && move_direction(key).is_some() {
        partial::select(partial::MOVE);
    }
    if e.kind == 7 && IN_MAP.load(Ordering::Relaxed) {
        match key {
            0x27 => LEGEND_OPEN.store(true, Ordering::Relaxed),
            0x25 => LEGEND_OPEN.store(false, Ordering::Relaxed),
            _ => {}
        }
    }
    let direction = move_direction(key);
    if let Some(bit) = direction {
        let held = MAP_WASD.load(Ordering::Relaxed) & (1 << bit) != 0;
        if (e.kind == 7 && IN_MAP.load(Ordering::Relaxed)) || (e.kind == 11 && held) {
            if e.kind == 7 {
                MAP_WASD.fetch_or(1 << bit, Ordering::Relaxed);
            } else {
                MAP_WASD.fetch_and(!(1 << bit), Ordering::Relaxed);
            }
            let (x, y) = map_wasd();
            send_pad_event_now(me.object as usize, me.handler, 0x3010, 3, x);
            send_pad_event_now(me.object as usize, me.handler, 0x3011, 3, -y);
            return;
        }
        if e.kind == 7 && held {
            return;
        }
    }
    if direction.is_none()
        && let Some(bit) = stick_bit(key, LOOK_KEYS.get().unwrap_or(&[0; 4]))
    {
        if let Some(source) = flight_stick(bit) {
            let send = |axis, kind, value| send_pad_event_now(me.object as usize, me.handler, axis, kind, value);
            let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
            if e.kind == 7 && piloting() && NUMPAD.load(Ordering::Relaxed) & (1 << bit) == 0 {
                apply_press_many(&mut held, key, &[source], send);
                return;
            }
            if held.iter().any(|h| h.key == key) {
                if e.kind == 11 {
                    apply_release(&mut held, key, send);
                }
                return;
            }
        }
        if matches!(e.kind, 7 | 11) {
            if e.kind == 7 {
                NUMPAD.fetch_or(1 << bit, Ordering::Relaxed);
            } else {
                NUMPAD.fetch_and(!(1 << bit), Ordering::Relaxed);
            }
            let (x, y) = numpad_stick();
            send_pad_event_now(me.object as usize, me.handler, 0x3012, 3, x);
            send_pad_event_now(me.object as usize, me.handler, 0x3013, 3, -y);
        }
        return;
    }
    if map_via_pause(me, key, e.kind) {
        return;
    }
    let menu_native = menu_native_key(key, e.kind, || {
        let base = IMAGE.load(Ordering::Relaxed);
        in_menu_now(base)
            && !IN_MAP.load(Ordering::Relaxed)
            && !IN_WHEEL.load(Ordering::Relaxed)
            && !SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
            && bound_key(key, e.kind)
            && {
                let menu = menu_half(key);
                !menu.is_empty() && !key_busy_beyond(base, key, &menu)
            }
            && prompt_showing(key).is_none()
            && !BUTTON_KEYS.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|&(k, _)| k == key)
    });
    if !menu_native && bound_key(key, e.kind) && !radio_key(key, e.kind) {
        let (kind, value) = match e.kind {
            7 => (7, 1.0),
            11 => (11, 0.0),
            _ => return,
        };
        // The digits have a second job inside the wheel. Decide before opening
        // it, and release only the route chosen on the original key-down.
        let slot_key = bound_slot(key).is_some();
        let may_open = !slot_key || (kind == 7
            && !IN_WHEEL.load(Ordering::Relaxed) && !IN_MENU.load(Ordering::Relaxed)
            && !IN_VEHICLE.load(Ordering::Relaxed) && !IN_MINIGAME.load(Ordering::Relaxed)
            && !SCRIPTED_SCREEN.load(Ordering::Relaxed) && !phone_up()
            && cond_active(IMAGE.load(Ordering::Relaxed), PLAY_ACTION) && wheel_key_opens());
        let codes = {
            let mut held = DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner());
            if CHECK_PICKUP_HOLDS.load(Ordering::Relaxed) {
                check_pickup_holds(&held, me.object as usize, me.handler);
            }
            let was = held.iter().position(|p| p.key == key);
            if kind == 7 && was.is_some() {
                return;
            }
            let taken = direct_key(me, key, kind)
                || pickup_key(me, key, kind)
                || button_key(me, key, kind)
                || sight_key(me, key, kind)
                || menu_rs_key(me, key, kind);
            let own = if kind == 7 {
                held.push(DeepPress { key, own: !taken && may_open, missed: false });
                !taken && may_open
            } else {
                was.is_some_and(|i| held.swap_remove(i).own)
            };
            if taken {
                return;
            }
            let codes = if own { deep_codes(key) } else { Vec::new() };
            for &code in &codes {
                send_pad_event_now(me.object as usize, me.handler, code, kind, value);
            }
            codes
        };
        let base = IMAGE.load(Ordering::Relaxed);
        hold_stick(me, base, key, kind == 7);
        let wheel_action = BINDS.get().and_then(|b| {
            b.iter().find_map(|&(id, k, _)| {
                (k == DEEP_MARK | key
                    && matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL))
                .then_some(id)
            })
        });
        if let Some(wheel_action) = wheel_action
            && (!slot_key || !codes.is_empty())
            && !(kind == 7 && (IN_MENU.load(Ordering::Relaxed) || !wheel_key_opens()))
        {
            // (Not a press in a menu: Tab there is the map's legend, not the wheel.)
            let next = if slot_key && kind == 11 {
                let held = DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner());
                DEEP.get().and_then(|binds| remaining_opener(&held, binds))
            } else {
                None
            };
            let mut hold = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
            if kind == 7 {
                // Releasing Tab during a digit hold must not re-centre the pointer.
                if wheel_action == OPEN_WHEEL_ACTION && hold.is_some_and(|(k, _, _)| bound_slot(k).is_some()) {
                    return;
                }
                *hold = Some((key, std::time::Instant::now(), std::time::Duration::ZERO));
                set_in_wheel(true);
                WEAPON_WHEEL.store(wheel_action == OPEN_WHEEL_ACTION, Ordering::Relaxed);
                WHEEL_OPENED.store(true, Ordering::Relaxed);
            } else if let Some((owner, _, _)) = hold.as_mut() && *owner == key {
                if let Some(next) = next {
                    *owner = next;
                } else {
                    *hold = None;
                    set_in_wheel(false);
                }
            }
        }
        if slot_key && !codes.is_empty() {
            return;
        }
        let conds: Vec<(u32, u32, [u64; 4])> = DEEP_CONDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|c| c.0 == key)
            .copied()
            .collect();
        for (_, stand_in, cond) in conds {
            let mut held = DEEP_COND_HELD.lock().unwrap_or_else(|p| p.into_inner());
            let pressed = held.contains(&stand_in);
            let blocked = cond_blocked(base, key, &cond);
            if kind == 7 && !pressed {
                static SAID: AtomicU64 = AtomicU64::new(0);
                if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                    tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), stand_in = format_args!("{stand_in:#x}"), codes = ?deep_codes(stand_in), blocked_by = ?blocked, "conditional key");
                }
            }
            if kind == 7 && !pressed && blocked.is_empty() {
                held.push(stand_in);
                for code in deep_codes(stand_in) {
                    send_pad_event_now(me.object as usize, me.handler, code, 7, 1.0);
                }
                hold_stick(me, base, stand_in, true);
            } else if kind == 11 && pressed {
                held.retain(|&k| k != stand_in);
                for code in deep_codes(stand_in) {
                    send_pad_event_now(me.object as usize, me.handler, code, 11, 0.0);
                }
                hold_stick(me, base, stand_in, false);
            }
        }
        prompt_button(me, key, kind);
        camera_key(me, key, kind);
        if kind == 7 && IN_MAP.load(Ordering::Relaxed) {
            match key {
                0x09 => {
                    let open = !LEGEND_OPEN.fetch_xor(true, Ordering::Relaxed);
                    tracing::info!(target: "keyboard_events", open, "map legend");
                }
                0x1b => LEGEND_OPEN.store(false, Ordering::Relaxed),
                _ => {}
            }
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics")
            && (IN_MENU.load(Ordering::Relaxed) || SAID.fetch_add(1, Ordering::Relaxed) < 40)
        {
            tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), codes = ?codes, kind, "deep bind: key sent as its own sources");
        }
        return;
    }
    let (play, menu) = {
        let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        let Some((_, play, menu)) = map.iter().find(|(k, _, _)| *k == key) else {
            return;
        };
        (play.clone(), menu.clone())
    };
    if e.kind == 7 {
        let mut down = DOWN.lock().unwrap_or_else(|p| p.into_inner());
        if !down.contains(&key) {
            down.push(key);
        }
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let in_menu = in_menu_now(base) && !IN_WHEEL.load(Ordering::Relaxed);
    if e.kind == 7 && !in_menu && dpad_arrow(key) {
        return;
    }
    let actions: Vec<u32> = if in_menu {
        menu.iter().chain(play.iter()).copied().collect()
    } else {
        play
    };
    let in_veh = !in_menu && IN_VEHICLE.load(Ordering::Relaxed);
    let send = |source: u32, kind: u32, value: f32| {
        let final_val = if kind == 3 {
            if in_veh && source == 0x3010 {
                STEER_RAMP
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .set_target(value, std::time::Instant::now(), SteerRamp::configured_ms())
            } else if !in_menu
                && !in_veh
                && !IN_HOTWIRE.load(Ordering::Relaxed)
                && WALKING.load(Ordering::Relaxed)
                && matches!(source, 0x3010 | 0x3011)
            {
                value * WALK_SCALE
            } else {
                value
            }
        } else {
            value
        };
        let ev = Event {
            source: source << 8 | PAD_INDEX,
            kind,
            extra: 0,
            value: final_val,
        };
        // SAFETY: the title's handler with its own object and an event of the pad's form.
        unsafe { (me.handler)(me.object, &ev) };
    };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if !in_menu && actions.first().copied() == Some(PARTIAL_TOGGLE) {
        if e.kind == 7 {
            partial::toggle();
            for src in [0x3009u32, 0x300c, 0x3010, 0x3011, 0x3012, 0x3013] {
                if held.iter().any(|h| h.axis && h.source == src) {
                    send(src, 3, axis_value(&held, src));
                }
            }
        }
        return;
    }
    if !in_menu && !in_veh {
        if actions.first().copied() == Some(WALK_TOGGLE) {
            if e.kind == 7 {
                let walking = !WALKING.load(Ordering::Relaxed);
                WALKING.store(walking, Ordering::Relaxed);
                for src in [0x3010u32, 0x3011] {
                    let v = axis_value(&held, src);
                    if v.abs() > 1e-4 {
                        send(src, 3, v);
                    }
                }
            }
            return;
        }
        if actions.first().copied() == Some(WALK_HOLD) {
            if matches!(e.kind, 7 | 11) {
                WALKING.store(e.kind == 7, Ordering::Relaxed);
                for src in [0x3010u32, 0x3011] {
                    let v = axis_value(&held, src);
                    if v.abs() > 1e-4 {
                        send(src, 3, v);
                    }
                }
            }
            return;
        }
    }
    match e.kind {
        7 => {
            if held.iter().any(|h| h.key == key) {
                return;
            }
            if in_menu
                && free_move_menu(base)
                && let Some((source, value)) = free_move_stick(key)
            {
                apply_press_many(&mut held, key, &[(source, true, value)], send);
                return;
            }
            if !in_menu && IN_HOTWIRE.load(Ordering::Relaxed) && minigame_key(key) {
                if move_direction(key) == Some(0) {
                    tap_level(crate::turn::tap_tune().0);
                }
                return;
            }
            if radio_held(key) {
                // Its buttons go in the stand-in pad's reading ([`radio_key_buttons`]).
                WHEEL_OPENED.store(true, Ordering::Relaxed);
                WEAPON_WHEEL.store(false, Ordering::Relaxed);
                *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) = Some((
                    key,
                    std::time::Instant::now(),
                    RADIO_HOLD + std::time::Duration::from_millis(160),
                ));
                return;
            }
            if let Some((id, sources)) = resolve_active_sources(base, &actions) {
                let sources = signed(key, id, sources, negations());
                if matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL) && wheel_key_opens() {
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some((key, std::time::Instant::now(), std::time::Duration::ZERO));
                    set_in_wheel(true);
                    WEAPON_WHEEL.store(id == OPEN_WHEEL_ACTION, Ordering::Relaxed);
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                } else if id == VEH_CAR_AIM && in_veh {
                    // The car's aim is the pad's LB: with no gun ready it brings up the weapon picker, a wheel
                    // the mouse must point at. Its own actions say when it shows (`radial`); the hold never
                    // says so itself (a long delay), so aiming with a gun ready keeps the mouse on the aim.
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                    WEAPON_WHEEL.store(true, Ordering::Relaxed);
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some((key, std::time::Instant::now(), std::time::Duration::from_secs(86_400)));
                } else if is_radio(id) && in_veh {
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                    WEAPON_WHEEL.store(false, Ordering::Relaxed);
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) = Some((
                        key,
                        std::time::Instant::now(),
                        std::time::Duration::from_millis(160),
                    ));
                }
                let (source, value) = (sources[0].0, sources[0].2);
                let chord = sources.len();
                apply_press_many(&mut held, key, &sources, send);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 2000 {
                    tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), action = format_args!("{id:#010x}"), source = format_args!("{source:#x}"), chord, value, "key sent as its active action's pad source");
                }
            }
        }
        11 => {
            {
                let mut wh = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
                if wh.is_some_and(|(k, _, _)| k == key) {
                    *wh = None;
                    set_in_wheel(false);
                }
            }
            apply_release(&mut held, key, send);
        }
        _ => {}
    }
}

/// The title's action activation (it links an action's sources to it), its first 19 bytes (all
/// position independent), and its allocator `(align, size) -> block`.
const ACTIVATE: usize = 0x1d_67c0;
const ACTIVATE_PROLOGUE: [u8; 19] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xc8,
    0, 0, 0,
];
const ALLOCATE: usize = 0x4d9_c140;
const FREE: usize = 0x4d9_c130;

static BINDS: std::sync::OnceLock<Vec<(u32, u32, u32)>> = std::sync::OnceLock::new();
static TRAMPOLINE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ADDED: AtomicU64 = AtomicU64::new(0);

/// Before the title links an action's sources: the asked keyboard records go into its bindings,
/// in a block of the title's own allocator (the title frees and rebuilds these arrays, e.g. around
/// the pause menu, then links again: this runs each time).
unsafe extern "win64" fn activate(action: usize) {
    // SAFETY: the title's action object, on the title's thread, before its activation reads it.
    unsafe { add_to(action) };
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: the trampoline runs the displaced prologue and goes on in the title's function.
    unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(original)(action) }
}

/// Standard 0x60-byte binding entry vtable (`0x1465B4C80`) and the title's own parallel-array
/// resize helpers (from `0x141405630` / `0x141405790`). Growing `desc->records` without also
/// growing `entry+0x28`, `entry+0x48`, and `action+0xD0` overwrote past the 0x60-byte entry object.
const ENTRY_VTABLE: usize = 0x65b_4c80;
const ENTRY_RESIZE_28: usize = 0x140_5720;
const ENTRY_GROW_48: usize = 0x575_af60;
const ACTION_GROW_D0: usize = 0x575_ae80;

/// # Safety
/// `action` is one of the title's input actions, being activated on this thread.
unsafe fn add_to(action: usize) {
    let Some(binds) = BINDS.get() else { return };
    let id = read32(action + 0x128);
    let mut wanted: Vec<(u32, u32)> = binds
        .iter()
        .filter(|b| b.0 == id)
        .map(|b| (b.1, b.2))
        .collect();
    let unbound = read32(action + 4) == 0 || read(action + 8) == 0;
    if id == MAP_ACTION {
        let key = wanted.iter().find(|(key, _)| key & DEEP_MARK != 0).map(|(key, _)| real_key(key & 0xff));
        MAP_SHORTCUT.store(if unbound { key.unwrap_or(0) } else { 0 }, Ordering::Relaxed);
    }
    if unbound {
        return;
    }
    let entry = read(read(action + 8));
    let base = IMAGE.load(Ordering::Relaxed);
    if entry == 0 || read(entry + 0x10) == 0 {
        return;
    }
    let plain = read(entry) == base + ENTRY_VTABLE;
    let desc = read(entry + 0x10);
    let n = read32(desc + 4) as usize;
    let old = read(desc + 8);
    let mut records: Vec<u32> = (0..n * 3).map(|i| read32(old + 4 * i)).collect();
    let button = records.first().copied().unwrap_or(0) & 0xffff;
    let keyless = wanted.is_empty() && !native_key_has(id);
    let home = home_key(&HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()), button, keyless);
    if let Some(vk) = home
        && !DEEP.get().is_some_and(|d| d.iter().any(|(k, _)| *k == vk))
    {
        // A native key (right click on L2): the action goes on the end of its line, so the key
        // sends the button for it when none of the line's own actions is active.
        let mut map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(line) = map.iter_mut().find(|(k, _, _)| *k == vk)
            && !line.1.contains(&id)
        {
            line.1.push(id);
            HOMED.lock().unwrap_or_else(|p| p.into_inner()).push((id, vk));
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), button = format_args!("{button:#x}"), key = format_args!("{vk:#x}"), "deep bind: an action with no key goes on its button's native home key's line");
        }
    } else if let Some(vk) = home {
        wanted.push((DEEP_MARK | vk, 0));
        {
            let mut homed = HOMED.lock().unwrap_or_else(|p| p.into_inner());
            if !homed.iter().any(|h| h.0 == id) {
                homed.push((id, vk));
            }
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 2000 {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), button = format_args!("{button:#x}"), key = format_args!("{vk:#x}"), "deep bind: an action with no key gets its button's home key");
        }
    }
    if wanted.is_empty() {
        return;
    }
    let wanted: Vec<(u32, u32, bool)> = wanted
        .into_iter()
        .filter_map(|(key, flags)| {
            if key & DEEP_MARK == 0 {
                return Some((key, flags, false));
            }
            if button & 0xf000 != 0x3000 {
                return None;
            }
            let vk = key & 0xff;
            let code = vk << 16 | DEEP_LOW;
            let mut codes = DEEP_CODES.lock().unwrap_or_else(|p| p.into_inner());
            if !codes.contains(&(vk, code)) {
                codes.push((vk, code));
                tracing::info!(target: "keyboard_events", vk = format_args!("{vk:#x}"), action = format_args!("{id:#010x}"), code = format_args!("{code:#x}"), "deep bind: key's source for this action");
            }
            Some((code, flags, true))
        })
        .collect();
    // Deep binds get a binding of their own on the action, made and added by the title's own
    // code, beside the binding of its button: within one binding only the first record's
    // press starts the action (Space as a second record of JUMP's A binding held JUMP but never
    // jumped; alone on JUMP it jumped).
    let like = if records.len() >= 3 {
        (records[1], records[2])
    } else {
        (0xf000, 0)
    };
    let (deep, wanted): (Vec<_>, Vec<_>) = wanted.into_iter().partition(|w| w.2);
    for &(code, _, _) in &deep {
        // SAFETY: the title's action and binding, on its thread, before its activation.
        unsafe { add_own_binding(base, action, entry, code, like) };
    }
    if let Some(&(primary, _, _)) = deep.first() {
        let _held = REORDER.lock().unwrap_or_else(|p| p.into_inner());
        let pad_first = PAD_FIRST.load(Ordering::Relaxed);
        // SAFETY: `action` and its binding list, on the title's thread under `REORDER`.
        unsafe { order_action_bindings(action, pad_first, Some(primary)) };
    }
    if !plain {
        return;
    }
    let (absent, missing): (Vec<_>, Vec<_>) = wanted
        .into_iter()
        .filter(|&(key, _, _)| !records.chunks(3).any(|r| r[0] == key))
        .partition(|&(key, _, deep)| !deep && !has_record(base, key));
    let absent: Vec<(u32, u32)> = absent.into_iter().map(|(k, f, _)| (k, f)).collect();
    let missing: Vec<(u32, u32)> = missing.into_iter().map(|(k, f, _)| (k, f)).collect();
    if cfg!(feature = "diagnostics") && !absent.is_empty() {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), keys = ?absent, "keys left out: no source record yet (the next activation adds them)");
        }
    }
    if missing.is_empty() {
        return;
    }
    let like = if records.len() >= 3 {
        (records[1], records[2])
    } else {
        (0xf000, 0)
    };
    if cfg!(feature = "diagnostics") {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 24 {
            let text: Vec<String> = records
                .chunks(3)
                .map(|r| format!("{:x}/{:x}/{:x}", r[0], r[1], r[2]))
                .collect();
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), records = %text.join(" "), "action's records before keys are added");
        }
    }
    for &(key, flags) in &missing {
        let (second, flags) = if flags == 0 { like } else { (0xf000, flags) };
        records.extend([key, second, flags]);
    }
    let new_n = records.len() / 3;
    // SAFETY: the title's allocator, called on the title's thread as its own code calls it.
    let block = unsafe {
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u32>(
            base + ALLOCATE,
        )(4, records.len() * 4)
    };
    if block.is_null() {
        return;
    }
    // SAFETY: install the new records array, then resize the three parallel per-record arrays
    // (`entry+0x28`, `entry+0x48`, and `action+0xD0`) using the title's own helpers so evaluator
    // `0x140EE8C00` never writes past the 0x60-byte entry object.
    unsafe {
        std::ptr::copy_nonoverlapping(records.as_ptr(), block, records.len());
        // The record list belongs to the binding's definition and other bindings share it (the
        // binding's destructor does not free it): changed in place, those bindings read more
        // records than their own per-record arrays hold and wrote past their 0x60 bytes into
        // the next binding (its vtable's byte 4 became 3; the crash at 0x140ee8afb). So this
        // binding gets a list of its own: { capacity, count, records }.
        let own = std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u8>(
            base + ALLOCATE,
        )(8, 16);
        if own.is_null() {
            return;
        }
        std::ptr::write_volatile(own.cast::<u32>(), new_n as u32);
        std::ptr::write_volatile(own.add(4).cast::<u32>(), new_n as u32);
        std::ptr::write_volatile(own.add(8).cast::<usize>(), block as usize);
        std::ptr::write_volatile((entry + 0x10) as *mut usize, own as usize);

        // 1. Parallel array entry+0x28 (8B per record, initialized to 0x000F000FF).
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(base + ENTRY_RESIZE_28)(
            entry,
            new_n as u32,
        );

        // 2. Parallel array entry+0x48 (8B per record, initialized to *(owner + 0x10)).
        let old_4c = read32(entry + 0x4c) as usize;
        let cap_48 = read32(entry + 0x48) as usize;
        if new_n > cap_48 {
            std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(
                base + ENTRY_GROW_48,
            )(entry + 0x48, new_n as u32);
        }
        let arr_50 = read(entry + 0x50);
        if arr_50 != 0 {
            let owner = read(entry + 8);
            let fill = if owner != 0 {
                u64::from(read32(owner + 0x10))
            } else {
                0
            };
            for i in old_4c..new_n {
                std::ptr::write_volatile((arr_50 + i * 8) as *mut u64, fill);
            }
            std::ptr::write_volatile((entry + 0x4c) as *mut u32, new_n as u32);
        }

        // 3. Action-level scratch array action+0xD0 sized to max(entry+0x2C).
        if new_n > read32(action + 0xd4) as usize {
            std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(
                base + ACTION_GROW_D0,
            )(action + 0xd0, new_n as u32);
        }
    }
    // 4. The action's own list of source codes (cap +0x18, count +0x1c, data +0x20, one inline
    // slot at +0x28), as the title's add-binding (0x141405790) keeps it: the title unhooks the
    // action's bindings from the sources named there, so a code left out kept a pointer to a
    // binding the title then freed (the crash at 0x140ee8afb).
    for &(key, _) in &missing {
        // SAFETY: the action's code list, grown the way the title grows it.
        unsafe { add_action_code(base, action, key) };
    }
    if cfg!(feature = "diagnostics") {
        watch_entry(action, entry, desc);
        let times = ADDED.fetch_add(1, Ordering::Relaxed) + 1;
        if times <= 64 || times.is_power_of_two() {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), keys = ?missing, records = new_n, times, "keyboard bindings added at activation (parallel arrays resized)");
        }
    }
}

/// The title's map of source state records (title 0x14ab77e80: `{u32 groups, u32 size, groups}`;
/// a group is 16 control bytes and 16 records of 0x78 bytes, the code first), looked up the way
/// title +0x5091ff0 does, without inserting.
const SOURCE_MAP: usize = 0xab7_7e80;

fn has_record(base: usize, code: u32) -> bool {
    let map = base + SOURCE_MAP;
    let groups = read32(map) as usize;
    let table = read(map + 8);
    if groups == 0 || table == 0 || !groups.is_power_of_two() {
        return false;
    }
    let mut h = code ^ (code >> 16);
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    let tag = (h & 0x7f) as u8;
    let mut g = (h >> 7) as usize & (groups - 1);
    for _ in 0..groups {
        let group = table + g * 0x790;
        let mut empty = false;
        for i in 0..16 {
            let c = read8(group + i);
            if c == tag && read32(group + 0x10 + i * 0x78) == code {
                return true;
            }
            // vpsignb + vpmovmskb in the title: only 0x80 (empty) ends the search.
            empty |= c == 0x80;
        }
        if empty {
            return false;
        }
        g = (g + 1) & (groups - 1);
    }
    false
}

/// # Safety
/// The image at `base` is mapped and none of its code has run yet.
/// Debugging the deep-binds crash: the bindings changed, watched from another thread so the
/// log says when one of them, or the 0x60 bytes on either side, changes its first word.
static WATCHED: pengvin_probe::Mutex<Vec<(usize, [u64; 36])>> = pengvin_probe::Mutex::new(Vec::new());

fn snapshot(at: usize) -> [u64; 36] {
    // SAFETY: heap memory around a live binding of the title, read only (debug).
    std::array::from_fn(|i| unsafe { std::ptr::read_volatile((at - 0x60 + i * 8) as *const u64) })
}

fn watch_entry(action: usize, entry: usize, desc: usize) {
    let snap = snapshot(entry);
    let words: Vec<String> = snap.iter().map(|w| format!("{w:x}")).collect();
    tracing::info!(target: "keyboard_events", action = format_args!("{action:#x}"), entry = format_args!("{entry:#x}"), desc = format_args!("{desc:#x}"), around = %words.join(" "), "deep binds: binding changed (entry-0x60 .. entry+0xc0)");
    let mut w = WATCHED.lock().unwrap_or_else(|p| p.into_inner());
    let first = w.is_empty();
    w.push((entry, snap));
    drop(w);
    if first {
        let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "deep watch", 0, || {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(20) {
                let mut w = WATCHED.lock().unwrap_or_else(|p| p.into_inner());
                for (entry, old) in w.iter_mut() {
                    let now = snapshot(*entry);
                    if now != *old {
                        let diff: Vec<String> = (0..36)
                            .filter(|&i| now[i] != old[i])
                            .map(|i| format!("{:+#x}: {:x} -> {:x}", i as isize * 8 - 0x60, old[i], now[i]))
                            .collect();
                        tracing::info!(target: "keyboard_events", entry = format_args!("{:#x}", *entry), ms = start.elapsed().as_millis() as u64, changes = %diff.join(", "), "deep binds: memory around a binding changed");
                        *old = now;
                    }
                }
                drop(w);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        });
    }
}

/// The title's binding factory (a definition's vtable slot 4: `(definition, records,
/// &action_ref) -> binding`, 0x60 bytes, vtable `ENTRY_VTABLE`) and its add-binding
/// `(action, binding)`, which grows the action's lists and adds the binding's codes.
const MAKE_BINDING: usize = 0x140_5630;
const ADD_BINDING: usize = 0x140_5790;

/// # Safety
/// `action` is one of the title's input actions and `like_entry` one of its bindings, on the
/// title's thread before the action's activation.
unsafe fn add_own_binding(
    base: usize,
    action: usize,
    like_entry: usize,
    code: u32,
    like: (u32, u32),
) {
    // SAFETY: the action's bindings and their record lists, and the title's own
    // allocator, factory and add-binding, called as its code calls them.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let n = read32(action + 4) as usize;
        let list = read(action + 8);
        let mut all = Vec::new();
        for i in 0..n {
            let e = read(list + 8 * i);
            let desc = read(e + 0x10);
            if desc == 0 {
                continue;
            }
            let recs = read(desc + 8);
            if cfg!(feature = "diagnostics") {
                for r in 0..read32(desc + 4) as usize {
                    all.push(format!(
                        "{:x}/{:x}/{:x}",
                        read32(recs + 12 * r),
                        read32(recs + 12 * r + 4),
                        read32(recs + 12 * r + 8)
                    ));
                }
            }
            if (0..read32(desc + 4) as usize).any(|r| read32(recs + 12 * r) == code) {
                return;
            }
        }
        if cfg!(feature = "diagnostics") {
            static SEEN: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
            let id = read32(action + 0x128);
            let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
            if !seen.contains(&id) {
                seen.push(id);
                tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), bindings = n, records = %all.join(" "), "deep bind: action's records");
            }
        }
        let alloc = std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u8>(
            base + ALLOCATE,
        );
        let records = alloc(4, 12);
        let desc = alloc(8, 16);
        if records.is_null() || desc.is_null() {
            return;
        }
        std::ptr::write_volatile(records.cast::<u32>(), code);
        // One button: a combo's second button (focus mode's L3 + R3) is not the key's.
        let _ = like.0;
        std::ptr::write_volatile(records.add(4).cast::<u32>(), 0xf000);
        std::ptr::write_volatile(records.add(8).cast::<u32>(), like.1);
        std::ptr::write_volatile(desc.cast::<u32>(), 1);
        std::ptr::write_volatile(desc.add(4).cast::<u32>(), 1);
        std::ptr::write_volatile(desc.add(8).cast::<usize>(), records as usize);
        let reference: u32 = read32(like_entry + 0x18) & 0x00ff_ffff;
        let definition = read(like_entry + 8);
        // The definition's own factory (its vtable slot 4: 0x141405630 for plain presses,
        // 0x141405930 for hold / tap definitions, which make their own kind of binding).
        if definition == 0 || read(definition) == 0 {
            return;
        }
        let factory = read(read(definition) + 0x20);
        let image = base..base + 0x5f4_0000;
        if !image.contains(&factory) {
            tracing::warn!(target: "keyboard_events", code = format_args!("{code:#x}"), "deep bind: no binding factory in the definition");
            return;
        }
        let _ = MAKE_BINDING;
        let made = std::mem::transmute::<
            usize,
            unsafe extern "win64" fn(usize, usize, *const u32) -> usize,
        >(factory)(definition, desc as usize, &reference);
        if made == 0 || read(made + 8) != definition || read(made + 0x10) != desc as usize {
            tracing::warn!(target: "keyboard_events", action = format_args!("{:#010x}", read32(action + 0x128)), code = format_args!("{code:#x}"), made = format_args!("{made:#x}"), def_vtable = format_args!("{:#x}", read(definition).wrapping_sub(base) + 0x1_4000_0000), "deep bind: the title made no binding");
            return;
        }
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize)>(base + ADD_BINDING)(
            action, made,
        );
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 600 {
            tracing::info!(target: "keyboard_events", action = format_args!("{:#010x}", read32(action + 0x128)), code = format_args!("{code:#x}"), bindings = read32(action + 4), "deep bind: binding of its own added");
        }
    }
}

/// An action fires only its **first** binding (seen in the title: INPUT_ATTACK
/// fires RT with the pad's binding first and left click with the key's first, never both). So the
static PAD_FIRST: AtomicBool = AtomicBool::new(false);
static REORDER: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());

pub fn pad_first() -> bool {
    !crate::enabled() || PAD_FIRST.load(Ordering::Relaxed)
}

pub fn keys_used() {
    if crate::enabled() && PAD_FIRST.load(Ordering::Relaxed) {
        set_order(false);
    }
}

/// Which pad's labels the prompts show: its face buttons' names and places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PadKind {
    Xbox = 0,
    PlayStation = 1,
    Nintendo = 2,
}

pub fn pad_used(kind: PadKind) {
    if PAD_KIND.swap(kind as u8, Ordering::Relaxed) != kind as u8 {
        tracing::info!(target: "keyboard_events", ?kind, "prompts: the controller in use changed kind");
    }
    if !PAD_FIRST.load(Ordering::Relaxed) {
        set_order(true);
    }
    claim_pad_device();
}

static PAD_KIND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(PadKind::Xbox as u8);

pub fn playstation() -> bool {
    PAD_KIND.load(Ordering::Relaxed) == PadKind::PlayStation as u8
}

pub fn nintendo() -> bool {
    PAD_KIND.load(Ordering::Relaxed) == PadKind::Nintendo as u8
}

pub(crate) fn pad_source_of_key(vk: u32) -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let ids: Vec<u32> = DEEP
        .get()?
        .iter()
        .filter(|(k, _)| k & 0xff == vk & 0xff)
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    let actions: Vec<usize> = ids
        .iter()
        .map(|&id| find_action(base, id, &mut 0))
        .filter(|&a| a != 0)
        .collect();
    actions
        .iter()
        .filter(|&&a| action_active(a))
        .chain(actions.iter())
        .find_map(|&a| first_pad_source(a))
}

/// The pad source (0x3000..=0x3013) of the first of `action`'s bindings that has one.
pub(crate) fn first_pad_source(action: usize) -> Option<u32> {
    if action == 0 {
        return None;
    }
    // SAFETY: the action's binding list and descriptors, read only, as `reorder`.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    let n = read32(action + 4) as usize;
    let list = read(action + 8);
    if list == 0 || n > 64 {
        return None;
    }
    (0..n).find_map(|k| {
        let binding = read(list + 8 * k);
        if binding == 0 {
            return None;
        }
        let desc = read(binding + 0x10);
        if desc == 0 || read32(desc + 4) == 0 || read(desc + 8) == 0 {
            return None;
        }
        let code = read32(read(desc + 8));
        (code >> 16 == 0 && (0x3000..=0x3013).contains(&code)).then_some(code)
    })
}

/// Whether binding descriptor `desc` is one of `action`'s.
fn action_has_descriptor(action: usize, desc: usize) -> bool {
    // SAFETY: the action's binding list, read only, as `first_pad_source`.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    let n = read32(action + 4) as usize;
    let list = read(action + 8);
    if list == 0 || n > 64 {
        return false;
    }
    (0..n).any(|k| {
        let binding = read(list + 8 * k);
        binding != 0 && read(binding + 0x10) == desc
    })
}

/// The action (its id and object) one of whose bindings has descriptor `desc`: what the title is
/// making a prompt for when it builds icons from `desc` ([`crate::prompts::action`]). Kept per
/// descriptor and checked again on each use, since the title rebuilds bindings.
pub(crate) fn action_of_descriptor(desc: usize) -> Option<(u32, usize)> {
    static KEPT: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || desc == 0 {
        return None;
    }
    // SAFETY: the title's action array and its actions' binding lists, read only.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    {
        let kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(&(_, action)) = kept.iter().find(|k| k.0 == desc)
            && action_has_descriptor(action, desc)
        {
            return Some((read32(action + 0x128), action));
        }
    }
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return None;
    }
    let action = (0..count)
        .map(|i| array + i * 0x160)
        .find(|&a| action_has_descriptor(a, desc))?;
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    kept.retain(|k| k.0 != desc);
    if kept.len() >= 4096 {
        kept.clear();
    }
    kept.push((desc, action));
    Some((read32(action + 0x128), action))
}

fn is_deep_key_code(code: u32) -> bool {
    code >> 16 != 0 && code & 0xffff == DEEP_LOW
}

fn is_pad_code(code: u32) -> bool {
    code >> 16 == 0 && code & 0xf000 == 0x3000
}

/// Picks which binding belongs at `list[0]` for `pad_first`, or `None` if `list[0]` is already
/// right. When keys lead, an action's primary key from the binds file takes precedence over any
/// secondary or conditional key that may sit earlier in the list.
fn preferred_front_index(codes: &[u32], pad_first: bool, primary_key: Option<u32>) -> Option<usize> {
    if codes.len() < 2 {
        return None;
    }
    let want = if pad_first {
        codes
            .iter()
            .any(|&c| is_deep_key_code(c))
            .then(|| codes.iter().position(|&c| is_pad_code(c)))
            .flatten()
    } else {
        primary_key
            .and_then(|pk| codes.iter().position(|&c| c == pk))
            .or_else(|| {
                codes
                    .iter()
                    .any(|&c| is_pad_code(c))
                    .then(|| codes.iter().position(|&c| is_deep_key_code(c)))
                    .flatten()
            })
    };
    want.filter(|&k| k != 0)
}

/// # Safety
/// `action` is one of the title's input actions with a readable binding list, under `REORDER`.
unsafe fn order_action_bindings(action: usize, pad_first: bool, primary_key: Option<u32>) -> bool {
    // SAFETY: as the caller's.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let n = read32(action + 4) as usize;
        let list = read(action + 8);
        if !(2..=64).contains(&n) || list == 0 {
            return false;
        }
        let first_code = |binding: usize| -> u32 {
            if binding == 0 {
                return 0;
            }
            let desc = read(binding + 0x10);
            if desc == 0 || read32(desc + 4) == 0 || read(desc + 8) == 0 {
                return 0;
            }
            read32(read(desc + 8))
        };
        let codes: Vec<u32> = (0..n).map(|k| first_code(read(list + 8 * k))).collect();
        let Some(k) = binding_front(read32(action + 0x128), &codes, pad_first, primary_key) else {
            return false;
        };
        let a = read(list);
        let b = read(list + 8 * k);
        std::ptr::write_volatile(list as *mut usize, b);
        std::ptr::write_volatile((list + 8 * k) as *mut usize, a);
        true
    }
}

fn set_order(pad_first: bool) {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || DEEP.get().is_none() {
        PAD_FIRST.store(pad_first, Ordering::Relaxed);
        return;
    }
    let primaries = primary_keys_snapshot();
    let _held = REORDER.lock().unwrap_or_else(|p| p.into_inner());
    if PAD_FIRST.swap(pad_first, Ordering::Relaxed) == pad_first {
        return;
    }
    // SAFETY: the title's action array and binding lists, read and reordered as add_own_binding
    // does, on the title's input thread.
    let moved = unsafe { reorder(base, pad_first, &primaries) };
    tracing::info!(target: "keyboard_events", pad_first, moved, "deep binds: first bindings follow the device in use");
}

/// # Safety
/// The title's actions; on its input thread under `REORDER`.
unsafe fn reorder(base: usize, pad_first: bool, primaries: &[(u32, u32)]) -> usize {
    // SAFETY: as the caller's.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let array = read(base + ACTION_ARRAY);
        let count = read32(base + ACTION_COUNT) as usize;
        if array == 0 {
            return 0;
        }
        let mut moved = 0;
        for i in 0..count {
            let action = array + i * 0x160;
            let id = read32(action + 0x128);
            let primary = primaries
                .iter()
                .find(|&&(a, _)| a == id)
                .map(|&(_, code)| code);
            if order_action_bindings(action, pad_first, primary) {
                moved += 1;
            }
        }
        moved
    }
}

/// # Safety
/// `action` is one of the title's input actions, on the title's thread.
unsafe fn add_action_code(base: usize, action: usize, code: u32) {
    // SAFETY: the action's fields and blocks of the title's own allocator.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let count = read32(action + 0x1c) as usize;
        let data = read(action + 0x20);
        if (0..count).any(|i| read32(data + 4 * i) == code) {
            return;
        }
        let cap = read32(action + 0x18) as usize;
        let mut data = data;
        if count == cap {
            let new_cap = cap + if cap < 2 { 1 } else { cap / 2 };
            let inline = action + 0x28;
            let block = if new_cap < 2 {
                inline
            } else {
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> usize>(
                    base + ALLOCATE,
                )(4, new_cap * 4)
            };
            if block == 0 {
                return;
            }
            if count != 0 && block != data {
                std::ptr::copy_nonoverlapping(data as *const u32, block as *mut u32, count);
            }
            if data != 0 && data != inline && data != block {
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(base + FREE)(data);
            }
            std::ptr::write_volatile((action + 0x20) as *mut usize, block);
            std::ptr::write_volatile((action + 0x18) as *mut u32, new_cap as u32);
            data = block;
        }
        std::ptr::write_volatile((data + 4 * count) as *mut u32, code);
        std::ptr::write_volatile((action + 0x1c) as *mut u32, (count + 1) as u32);
    }
}

unsafe fn hook_activation(base: usize) {
    let at = base + ACTIVATE;
    // SAFETY: inside the mapped image; nothing runs yet.
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, ACTIVATE_PROLOGUE.len()) };
    if found != ACTIVATE_PROLOGUE {
        tracing::warn!(target: "keyboard_events", "the action activation is not the expected code (another build?); no bindings");
        return;
    }
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    let mut code = ACTIVATE_PROLOGUE.to_vec();
    code.extend(jump(at + ACTIVATE_PROLOGUE.len()));
    let Ok(trampoline) = pengvin_linux::mem::code(&code) else {
        return;
    };
    TRAMPOLINE.store(trampoline.as_ptr() as usize, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    let mut patch = [0x90u8; 19];
    patch[..14].copy_from_slice(&jump(activate as unsafe extern "win64" fn(usize) as usize));
    // SAFETY: the title's function head (checked above), made writable for the write and put back.
    if unsafe { pengvin_linux::mem::patch(at, patch.len(), |bytes| bytes.copy_from_slice(&patch)) }.is_err() {
        return;
    }
    tracing::info!(target: "keyboard_events", binds = BINDS.get().map_or(0, Vec::len), "keyboard bindings go in at each action activation");
}

#[must_use]
pub fn started() -> bool {
    IMAGE.load(Ordering::Relaxed) != 0
}

pub const DEFAULT_KEY_BINDS: &str = include_str!("../../../config/key-binds.rdr2.txt");
pub const TR_Q_KEY_BINDS: &str = include_str!("../../../config/key-binds.trq.txt");

pub fn start(base: usize) {
    IMAGE.store(base, Ordering::Relaxed);
    const NATIVE_KEYS: &str = include_str!("../../../config/native-keys.default.txt");
    let text = if !crate::enabled() {
        None
    } else {
        match &crate::settings::settings().key_binds {
            crate::settings::KeyBinds::BuiltIn => Some(DEFAULT_KEY_BINDS.to_owned()),
            crate::settings::KeyBinds::TurkishQ => Some(TR_Q_KEY_BINDS.to_owned()),
            crate::settings::KeyBinds::Keys(_) => None,
            crate::settings::KeyBinds::File(file) => std::fs::read_to_string(file)
                .inspect_err(|e| tracing::warn!(target: "keyboard_events", error = %e, file = %file, "key binds: file not read"))
                .ok(),
        }
    };
    let _ = LOOK_KEYS.set(text.as_deref().map_or([0; 4], look_keys));
    let mut moves = match &crate::settings::settings().key_binds {
        crate::settings::KeyBinds::Keys(binds) if crate::enabled() => binds.moves,
        _ => text.as_deref().map_or(MOVE_DEFAULTS, movement_keys),
    };
    if (1..4).any(|i| moves[..i].contains(&moves[i])) {
        tracing::warn!(target: "keyboard_events", keys = ?moves, "key binds: two movement directions share a key, the defaults are kept");
        moves = MOVE_DEFAULTS;
    }
    for (slot, key) in MOVE_KEYS.iter().zip(moves) {
        slot.store(key, Ordering::Relaxed);
    }
    let mut partial = match &crate::settings::settings().key_binds {
        crate::settings::KeyBinds::Keys(binds) if crate::enabled() => binds.partial,
        _ => text.as_deref().map_or(partial::KEY, partial_key),
    };
    let map = moved(parse_native_keys(NATIVE_KEYS), moves);
    let toggle = map.iter().find(|(_, play, _)| play.first() == Some(&PARTIAL_TOGGLE)).map_or(partial, |(vk, _, _)| *vk);
    if moves.contains(&partial) {
        tracing::warn!(target: "keyboard_events", key = format_args!("{partial:#x}"), kept = format_args!("{toggle:#x}"), "key binds: the partial press key is a movement key, partial press keeps the key it had");
        partial = toggle;
    }
    *KEY_MAP.lock().unwrap_or_else(|p| p.into_inner()) =
        map.into_iter().map(|(vk, play, menu)| (swapped(vk, toggle, partial), play, menu)).collect();
    let _ = NEGATED.set(
        negated_axes(NATIVE_KEYS).into_iter().map(|(vk, id)| (swapped(rekeyed(vk, moves), toggle, partial), id)).collect(),
    );
    let _ = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Io,
        "menu watch",
        0,
        move || watch_menus(base),
    );
    let mut binds = Vec::new();
    let deep_spec = match &crate::settings::settings().key_binds {
        crate::settings::KeyBinds::Keys(binds) if crate::enabled() => Some(binds.keys.clone()),
        _ => text.as_deref().map(parse_key_binds_file),
    };
    if let Some(deep) = deep_spec {
        flight_bindings(&mut KEY_MAP.lock().unwrap_or_else(|p| p.into_inner()), &deep, moves);
        let _ = HOME_PROMPTS.set(HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()).clone());
        for key in moves.into_iter().filter(|key| {
            !movement_yaw(*key, &deep, &moves) && deep.iter().any(|(bound, _)| bound == key)
        }) {
            tracing::warn!(target: "keyboard_events", key = format_args!("{key:#x}"), "key binds: a movement key has actions of its own and does not move");
        }
        if deep.iter().any(|(bound, _)| *bound == partial) {
            tracing::warn!(target: "keyboard_events", key = format_args!("{partial:#x}"), "key binds: the partial press key has actions of its own and does not turn partial press on or off");
        }
        let spec = format!("{} keys", deep.len());
        binds.extend(binding_records(&deep));
        tracing::info!(target: "keyboard_events", keys = deep.len(), records = binds.len(), spec, "deep binds: keys get sources of their own");
        let _ = DEEP.set(deep);
    }
    // SAFETY: called before the title runs, as the activation hook.
    unsafe { crate::turn::install(base) };
    {
        if !binds.is_empty() && BINDS.set(binds).is_ok() {
            // SAFETY: called before the title runs (run.rs, with the other image patches).
            unsafe { hook_activation(base) };
            // SAFETY: as above.
            unsafe { exclusive::install(base) };
        }
    }
    listen::start(base);
    let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "keyboard events", 0, move || {
        let read = |at: usize| -> usize {
            // SAFETY: pointer-sized words of the mapped image or of title objects it points at.
            unsafe { std::ptr::read_volatile(at as *const usize) }
        };
        let (keyboard, object, handler) = loop {
            let keyboard = read(base + KEYBOARD_SLOT);
            let pad = read(base + PAD_SLOT);
            if keyboard != 0 && pad != 0 {
                let node = read(pad + 8);
                if node != 0 {
                    break (keyboard, read(node), read(node + 8));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        if handler != base + BUFFER_HANDLER {
            tracing::warn!(target: "keyboard_events", handler = format_args!("+{:#x}", handler.wrapping_sub(base)), "the pad's subscriber is not the expected buffer; left alone");
            return;
        }
        if read(keyboard + 8) != 0 {
            tracing::warn!(target: "keyboard_events", "the keyboard already has a subscriber; left alone");
            return;
        }
        // SAFETY: `handler` is the title's function at `BUFFER_HANDLER` (checked above), of the
        // `Handler` signature.
        let handler_fn: Handler = unsafe { std::mem::transmute::<usize, Handler>(handler) };
        *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) = Some((object, handler_fn));
        let me = Box::leak(Box::new(Relay {
            object: object as *mut c_void,
            handler: handler_fn,
        }));
        let node: &'static mut [usize; 8] = Box::leak(Box::new([0usize; 8]));
        node[0] = std::ptr::from_mut(me) as usize;
        node[1] = relay as Handler as usize;
        // SAFETY: the keyboard device's list head, one pointer-sized store.
        unsafe { std::ptr::write_volatile((keyboard + 8) as *mut usize, node.as_ptr() as usize) };
        tracing::info!(
            target: "keyboard_events",
            keyboard = format_args!("{keyboard:#x}"),
            buffer = format_args!("{object:#x}"),
            "the keyboard's events now reach the title's input buffer"
        );
    });
    if let Err(e) = spawned {
        tracing::warn!(target: "keyboard_events", error = %e, "keyboard events did not start");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lost_direct_up_releases_only_its_button_after_two_consecutive_misses() {
        let key = 0x5a;
        let mut deep = vec![
            DeepPress { key, own: false, missed: false },
            DeepPress { key: 0x45, own: true, missed: false },
        ];
        let mut held = Vec::new();
        apply_press(&mut held, DIRECT_MARK | key, 0x300d, false, 1.0, |_, _, _| {});
        apply_press(&mut held, BUTTON_MARK | key, 0x300a, false, 1.0, |_, _, _| {});
        let mut sent = Vec::new();
        for (poll, down) in [false, true, false, false].into_iter().enumerate() {
            let stale = prune_presses(&mut deep, |_| down, |mark| {
                apply_release(&mut held, mark, |s, k, v| sent.push((s, k, v)));
            });
            if poll == 3 {
                assert_eq!(stale, [0x45]);
            } else {
                assert!(stale.is_empty() && sent.is_empty());
            }
        }
        assert!(deep.is_empty());
        assert_eq!(sent, [(0x300d, 11, 0.0)]);
        assert!(button_down(&held, 0x300a));
    }

    #[test]
    fn cancelling_a_key_releases_only_the_sources_it_pressed_and_leaves_no_poll_work() {
        let at = std::time::Instant::now();
        let key = 0x42;
        let button = 0x3000;
        for (name, state, up) in [
            ("pending", ButtonKey::Down { key, at, button }, None),
            ("held", ButtonKey::Holding { key }, Some(button)),
            ("own tap", ButtonKey::Tap { key, until: at, pad: None }, Some(0x5042)),
            ("reading", ButtonKey::Tap { key, until: at, pad: Some(button) }, None),
        ] {
            let mut keys = KeyHolds {
                deep: &mut vec![
                    DeepPress { key, own: false, missed: false },
                    DeepPress { key: 0x56, own: false, missed: false },
                    DeepPress { key: 0x45, own: true, missed: true },
                ],
                conditional: &mut vec![0x88],
                buttons: &mut vec![state],
                sight: &mut Some((0x56, true)),
                menu_rs: &mut None,
                panel: &mut PanelLatch::Open { key: 0x12 },
                radio: &mut RadioZ::Radio { key: 0x5a },
                camera: &mut CameraKey::Down { key: 0x43, at },
                wheel: &mut Some((9, at, std::time::Duration::ZERO)),
                held: &mut Vec::new(),
            };
            if matches!(state, ButtonKey::Holding { .. }) {
                apply_press(keys.held, BUTTON_MARK | key, button, false, 1.0, |_, _, _| {});
            }
            let mut sent = Vec::new();
            keys.cancel(|k| vec![0x5000 | k], |s, kind, v| sent.push((s, kind, v)));
            sent.sort_by_key(|e| e.0);
            let mut want = vec![(0x5045, 11, 0.0), (0x5088, 11, 0.0), (PAD_R3, 11, 0.0)];
            if let Some(source) = up {
                want.push((source, 11, 0.0));
            }
            want.sort_by_key(|e| e.0);
            assert_eq!(sent, want, "{name}");
            assert!(keys.buttons.is_empty() && keys.held.is_empty() && keys.deep.is_empty()
                && keys.conditional.is_empty() && keys.sight.is_none() && keys.menu_rs.is_none()
                && keys.wheel.is_none() && matches!(keys.panel, PanelLatch::Idle)
                && matches!(keys.camera, CameraKey::Idle) && matches!(keys.radio, RadioZ::Idle), "{name}");
        }
    }

    #[test]
    fn only_a_live_lure_prompt_with_both_fishing_axes_takes_the_mouse() {
        let cast = [0x4fd4_e558, 0x95f2_f193, 0xa987_235f, 0xd204_7988];
        let lure = || DrawnPrompt { picture: 29, action: 0x2d1c_8549, live: true, usable: true };
        for (name, axes, row, expected) in [
            ("luring", &cast[..], Some(lure()), true),
            ("before casting", &cast, None, false),
            ("fading", &cast, Some(DrawnPrompt { live: false, ..lure() }), false),
            ("disabled", &cast, Some(DrawnPrompt { usable: false, ..lure() }), false),
            ("other action", &cast, Some(DrawnPrompt { action: 0x76a2_73f9, ..lure() }), false),
            ("other picture", &cast, Some(DrawnPrompt { picture: 28, ..lure() }), false),
            ("look only", &cast[2..], Some(lure()), false),
            ("missing x", &cast[1..], Some(lure()), false),
            ("missing y", &cast[..1], Some(lure()), false),
        ] {
            assert_eq!(lure_stick(axes, row.into_iter()), expected, "{name}");
        }
    }

    #[test]
    fn a_key_tap_in_a_vehicle_pulses_its_dpad_button() {
        assert_eq!(tap_dpad(true, 0x3000), Some(0x3000), "B in a car: the pad's d-pad up, the title's phone there");
        assert_eq!(tap_dpad(false, 0x3000), None, "on foot: B's own input");
        assert_eq!(tap_dpad(true, 0x3006), None, "not a d-pad button: its own input");
    }

    use super::*;

    #[test]
    fn the_seat_conditions_follow_the_seat_and_vehicle_read() {
        for (in_vehicle, driver, aircraft, expect) in [
            (true, true, false, [true, false, false]),
            (true, false, true, [false, true, true]),
            // On foot: no seat, and no aircraft whatever the last vehicle was.
            (false, true, true, [false, false, false]),
        ] {
            let seat = seat_of(in_vehicle, driver);
            let got = [DRIVER_ID, PASSENGER_ID, AIRCRAFT_ID].map(|id| seat_condition(id, seat, aircraft));
            assert_eq!(got, expect.map(Some), "in_vehicle={in_vehicle} driver={driver} aircraft={aircraft}");
        }
        assert_eq!(seat_condition(AIMING_ID, SEAT_DRIVER, false), None, "not a seat condition");
    }

    #[test]
    fn an_asked_camera_change_is_taken_once_and_dropped_when_it_waited_too_long() {
        ask_view_step();
        assert!(view_step_asked(), "asked, and asking does not take it");
        assert!(view_step_asked(), "still asked");
        assert!(take_view_step(), "the view update takes it");
        assert!(!take_view_step(), "once: the next update takes nothing");
        assert!(!view_step_asked());

        // Asked longer ago than the wait (the view update did not run meanwhile): dropped.
        assert!(view_step_in_time(1000, 1000 + VIEW_STEP_WAIT_MS), "at the wait: still in time");
        assert!(!view_step_in_time(1000, 1001 + VIEW_STEP_WAIT_MS), "past the wait: dropped");
        assert!(!view_step_in_time(0, 1), "none asked");
    }

    #[test]
    fn a_digit_release_leaves_the_pointer_with_another_held_opener_only() {
        let binds = [(0x09, vec![OPEN_WHEEL_ACTION]), (0x32, vec![OPEN_WHEEL_ACTION]), (0x52, vec![WEAPON_WHEEL_TAB])];
        let mut held = vec![DeepPress { key: 0x32, own: false, missed: false },
                            DeepPress { key: 0x52, own: true, missed: false }];
        assert_eq!(remaining_opener(&held, &binds), None);
        held.push(DeepPress { key: 0x09, own: true, missed: false });
        assert_eq!(remaining_opener(&held, &binds), Some(0x09));
    }

    #[test]
    fn only_dedicated_number_keys_seed_weapon_slots() {
        let actions = [0x16b3_b441, OPEN_WHEEL_ACTION, 0xc294_bf44];
        for (key, slot) in [(0x31, 2), (0x32, 1), (0x33, 3), (0x34, 5)] {
            assert_eq!(digit_slot(key, &actions), Some(slot));
            assert_eq!(digit_slot(key, &actions[1..]), None);
            assert_eq!(digit_slot(key, &[OPEN_WHEEL_ACTION, 0xc294_bf44, PLAY_ACTION]), None);
        }
        for key in [0x09, 0x35, 0x61] {
            assert_eq!(digit_slot(key, &actions), None);
        }
    }

    #[test]
    fn a_weapon_wheel_hold_needs_the_wheel_after_its_grace() {
        let ms = std::time::Duration::from_millis;
        assert!(wheel_hold_counts(true, true, false, ms(100)), "the wheel's actions come a frame or two after the key");
        assert!(!wheel_hold_counts(true, true, false, ms(400)), "no wheel (a call ringing): the mouse is the camera's again");
        assert!(wheel_hold_counts(true, true, true, ms(5000)), "the wheel up: held as long as the key");
        assert!(wheel_hold_counts(false, true, false, ms(5000)), "emotes / items: as before");
        assert!(wheel_hold_counts(true, false, false, ms(5000)), "a hold with its own delay: as before");
    }

    #[test]
    fn the_radio_key_tapped_is_d_pad_down_and_held_is_d_pad_left_until_let_go() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let z = u32::from(b'Z');

        let mut tap = RadioZ::Idle;
        tap.press(z, 0x3002, at(0));
        assert_eq!(tap.buttons(at(100)), (None, false), "not yet a hold: nothing");
        assert!(tap.release(z, at(120)));
        assert_eq!(tap.buttons(at(130)), (Some(0x3002), false), "a tap: its own button (Z: d-pad down)");
        assert_eq!(tap.buttons(at(120) + RADIO_TAP), (None, false), "the tap's pulse ends");
        assert_eq!(tap, RadioZ::Idle);

        let mut hold = RadioZ::Idle;
        hold.press(z, 0x3002, at(0));
        assert_eq!(hold.buttons(at(0) + RADIO_HOLD), (None, true), "held: d-pad left");
        hold.press(z, 0x3002, at(400));
        assert_eq!(hold.buttons(at(2_000)), (None, true), "still held: still the radio");
        assert!(!hold.release(u32::from(b'Q'), at(2_100)), "another key's release is not its");
        assert!(hold.release(z, at(2_200)));
        assert_eq!(hold.buttons(at(2_210)), (None, false), "let go: no button, no tap");
    }

    #[test]
    fn the_radio_key_tapped_with_no_d_pad_action_double_taps_d_pad_left() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let x = u32::from(b'X');
        let mut tap = RadioZ::Idle;
        tap.press(x, DPAD_LEFT, at(0));
        assert!(tap.release(x, at(100)));
        assert_eq!(tap.buttons(at(110)), (Some(DPAD_LEFT), false), "the first press");
        assert_eq!(tap.buttons(at(100) + RADIO_DOUBLE), (None, false), "up");
        assert_eq!(tap.buttons(at(99) + RADIO_DOUBLE * 2), (None, false), "still up");
        let second = at(100) + RADIO_DOUBLE * 2;
        assert_eq!(tap.buttons(second), (Some(DPAD_LEFT), false), "the second press");
        assert_eq!(tap.buttons(second + RADIO_DOUBLE), (None, false), "up again");
        assert_eq!(tap, RadioZ::Idle, "and done");
    }

    /// An ask for picture 26 while aiming, or within the grace after the aim lets go, does not
    /// hand the mouse to the right stick; a lockpick's asks (no aim) do, for the hold.
    #[test]
    fn the_turned_stick_picture_counts_only_away_from_an_aim() {
        let asks = [
            ("never aimed: a lockpick", 5_000, 0, true),
            ("the aim's own ask, while aiming", 10_120, 10_120, false),
            ("280 ms after the aim: still the aim's", 10_400, 10_120, false),
            ("301 ms after the aim", 10_421, 10_120, true),
        ];
        for (case, now, aim_seen, counts) in asks {
            assert_eq!(rotate_ask_counts(now, aim_seen), counts, "{case}");
        }
        let modes = [
            ("a counted ask within the hold", 5_400, 5_000, false, true),
            ("the hold has passed", 5_501, 5_000, false, false),
            ("aiming", 5_100, 5_000, true, false),
            ("never asked", 5_100, 0, false, false),
        ];
        for (case, now, asked, aiming, up) in modes {
            assert_eq!(rotate_up(now, asked, aiming), up, "{case}");
        }
    }

    #[test]
    fn a_turned_stick_screen_holds_the_stick_only_while_the_look_is_off_it() {
        use Rotate::*;
        let cases = [
            ("no prompt", Idle, false, true, Idle, false),
            ("a hint beside a live camera", Idle, true, true, Idle, false),
            ("prompt, look off", Idle, true, false, LookOff, true),
            ("look back while the hint stays", LookOff, true, true, Ended, false),
            ("ended until the prompt goes", Ended, true, false, Ended, false),
            ("prompt gone", Ended, false, true, Idle, false),
        ];
        for (case, state, asked, look, next, on) in cases {
            assert_eq!(rotate_step(state, asked, look), (next, on), "{case}");
        }
    }

    #[test]
    fn the_typing_test_is_for_a_script_trigger_screen_on_the_keyboard() {
        assert!(typing_screen(false, true, false));
        assert!(!typing_screen(true, true, false), "walking: play, not a gym screen");
        assert!(!typing_screen(false, false, false), "no script triggers");
        assert!(!typing_screen(false, true, true), "a controller has real triggers");
    }

    #[test]
    fn only_a_key_or_mouse_button_is_a_keys_source() {
        let cases = [
            ("right click", 0x7d00, true),
            ("W", 0x5700, true),
            ("the stand-in's right stick", 0x30_1101, false),
            ("the stand-in's pad, taken", 0x30_1201, false),
            ("none", 0, false),
        ];
        for (case, source, keys) in cases {
            assert_eq!(is_keys_source(source), keys, "{case}");
        }
    }

    /// The menu watch's release reaches the title's handler on a thread the loader's start hook
    /// gave a TEB, not on the watch's own (#1823), and lets the keys go.
    #[test]
    fn a_release_into_a_menu_runs_on_a_thread_with_a_teb() {
        static STARTED: pengvin_probe::Mutex<Vec<std::thread::ThreadId>> =
            pengvin_probe::Mutex::new(Vec::new());
        static HANDLED: pengvin_probe::Mutex<Vec<(std::thread::ThreadId, u32, u32)>> =
            pengvin_probe::Mutex::new(Vec::new());
        fn on_start(_tid: u32, _low: usize, _high: usize) {
            STARTED.lock().unwrap().push(std::thread::current().id());
        }
        fn on_exit(_tid: u32, _code: u32) {}
        unsafe extern "win64" fn handler(_object: *mut c_void, event: *const Event) {
            // SAFETY: the event `release_all_held` made, for this call.
            let e = unsafe { *event };
            HANDLED
                .lock()
                .unwrap()
                .push((std::thread::current().id(), e.source, e.kind));
        }
        use pengvin_win32::thread::{ThreadHooks, register_thread_hooks};
        register_thread_hooks(Some(ThreadHooks {
            on_thread_start: on_start,
            on_thread_exit: on_exit,
        }));
        *RELAY_TARGET.lock().unwrap() = Some((0x1000, handler));
        apply_press(
            &mut HELD.lock().unwrap(),
            0x57,
            0x3011,
            true,
            -1.0,
            |_, _, _| {},
        );

        release_all_held_into_menu();

        *RELAY_TARGET.lock().unwrap() = None;
        register_thread_hooks(None);
        let handled = HANDLED.lock().unwrap().clone();
        let started = STARTED.lock().unwrap().clone();
        assert_eq!(handled.len(), 1, "{handled:?}");
        let (on, source, kind) = handled[0];
        assert_eq!((source, kind), (0x3011 << 8 | PAD_INDEX, 3));
        assert_ne!(on, std::thread::current().id());
        assert!(started.contains(&on), "{started:?}");
        assert!(HELD.lock().unwrap().is_empty());
    }

    #[test]
    fn pad_first_stays_true_when_keyboard_mouse_is_disabled() {
        crate::settings::install(crate::settings::Settings {
            keyboard_mouse: false,
            style: crate::settings::Style::Rdr2,
            key_binds: crate::settings::KeyBinds::BuiltIn,
            mouse_tune: None,
            rico: crate::settings::Rico::default(),
        });
        PAD_FIRST.store(false, Ordering::Relaxed);
        assert!(pad_first(), "controller prompts must be active when keyboard_mouse is false");
        keys_used();
        assert!(pad_first(), "keys_used must not disable controller prompts when keyboard_mouse is false");
    }

    #[test]
    fn the_camera_key_changes_the_camera_only_on_a_tap() {
        let t0 = std::time::Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let mut quick = CameraKey::Idle;
        quick.press(0x56, t0);
        assert!(!quick.tap_over(ms(100)), "nothing while the key is down");
        assert!(quick.release(0x56, ms(120)), "let go quickly: a tap, the camera change goes down");
        assert!(!quick.tap_over(ms(150)), "held down a little");
        assert!(quick.tap_over(ms(120) + CAMERA_TAP), "then let go");
        assert!(!quick.tap_over(ms(400)), "once");
        let mut long = CameraKey::Idle;
        long.press(0x56, t0);
        assert!(!long.release(0x56, ms(2000)), "held (the cinematic camera): no camera change at its release");
        let mut other = CameraKey::Idle;
        other.press(0x56, t0);
        assert!(!other.release(0x57, ms(50)), "another key's release is not the camera key's");
    }

    #[test]
    fn menu_dpad_requires_both_directions_without_play_bindings() {
        assert!(menu_scroll(false, |_| std::iter::empty()));
        let up = 0x911c_b09e;
        let down = 0x4403_f97f;
        let phone = joaat("INPUT_PHONE");
        let radial = joaat("INPUT_SELECT_ITEM_WHEEL");
        for (name, above, below, expected) in [
            ("menu", vec![up], vec![down], true),
            ("walking", vec![up, phone], vec![down, radial], false),
            ("shared up", vec![phone, up], vec![down], false),
            ("shared down", vec![up], vec![down, radial], false),
            ("missing down", vec![up], vec![], false),
            ("reversed", vec![down], vec![up], false),
        ] {
            let active = menu_scroll(true, |code| match code {
                0x3000 => above.iter().copied(),
                0x3002 => below.iter().copied(),
                _ => unreachable!(),
            });
            assert_eq!(active, expected, "{name}");
        }
    }

    #[test]
    fn a_key_can_have_if_and_unless_conditions_together() {
        let lr = u64::from(joaat("INPUT_MOVE_LR"));
        let lock = u64::from(joaat("INPUT_INTERACT_LOCKON"));
        let cases = [
            ("WheelUp unless INPUT_MOVE_LR", Some(("WheelUp", [lr, 0, 0, 0]))),
            ("Tab if 0x10", Some(("Tab", [0x10 | IF_MARK, 0, 0, 0]))),
            ("WheelUp if INPUT_MOVE_LR unless INPUT_INTERACT_LOCKON", Some(("WheelUp", [lr | IF_MARK, lock, 0, 0]))),
            ("E if A + B", Some(("E", [u64::from(joaat("A")) | IF_MARK, u64::from(joaat("B")) | IF_MARK, 0, 0]))),
            ("Space", None),
        ];
        for (spec, want) in cases {
            assert_eq!(conditions(spec), want, "{spec}");
        }
    }

    #[test]
    fn a_prompt_shows_the_first_key_that_does_its_action_now() {
        // R (0x9b, live off the weapon wheel), E (0x9c, live on it), as the radio's turn-off.
        let keys = [0x9b, 0x9c];
        assert_eq!(first_live(&keys, |vk| vk == 0x9b), Some(0x9b));
        assert_eq!(first_live(&keys, |vk| vk == 0x9c), Some(0x9c));
        // None live (no title yet): the first written.
        assert_eq!(first_live(&keys, |_| false), Some(0x9b));
        assert_eq!(first_live(&[], |_| true), None);
    }

    #[test]
    fn the_shipped_binds_fit_the_stand_in_keys() {
        // Each distinct (key, condition) and each "Key!" takes a stand-in key; past STAND_INS a
        // binding is dropped at start with only a warning.
        for text in [DEFAULT_KEY_BINDS, TR_Q_KEY_BINDS] {
            check_stand_ins(text);
        }
    }

    fn check_stand_ins(text: &str) {
        let mut pairs: Vec<(u32, [u64; 4])> = Vec::new();
        for line in text.lines().map(|l| l.split('#').next().unwrap_or("")) {
            let Some((_, keys)) = line.split_once('=') else { continue };
            for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                let pair = match key.strip_suffix('!') {
                    Some(k) => key_code(k.trim()).map(|c| (c, [0u64; 4])),
                    None => conditions(key).and_then(|(k, ids)| key_code(k).map(|c| (c, ids))),
                };
                if let Some(p) = pair.filter(|p| !pairs.contains(p)) {
                    pairs.push(p);
                }
            }
        }
        assert!(pairs.len() <= STAND_INS, "{} stand-ins wanted, {STAND_INS} kept", pairs.len());
        let codes: Vec<u32> = (0..STAND_INS as u32).map(stand_in_code).collect();
        assert!(codes.iter().all(|c| codes.iter().filter(|d| *d == c).count() == 1));
    }

    #[test]
    fn a_native_keys_minus_is_the_axis_negative_half_for_that_key() {
        let text = "W = INPUT_MOVE_UP_ONLY, -INPUT_MOVE_UD | -0x1234\nS = INPUT_MOVE_UD\n";
        let map = parse_native_keys(text);
        assert_eq!(map[0].1, vec![joaat("INPUT_MOVE_UP_ONLY"), joaat("INPUT_MOVE_UD")]);
        assert_eq!(map[0].2, vec![0x1234]);
        let negated = negated_axes(text);
        assert_eq!(negated, vec![(0x57, joaat("INPUT_MOVE_UD")), (0x57, 0x1234)]);
        let stick = vec![(0x3011, true, 1.0), (0x3006, false, 1.0)];
        assert_eq!(signed(0x57, joaat("INPUT_MOVE_UD"), stick.clone(), &negated), vec![(0x3011, true, -1.0), (0x3006, false, 1.0)]);
        assert_eq!(signed(0x53, joaat("INPUT_MOVE_UD"), stick.clone(), &negated), stick);
    }

    #[test]
    fn a_directional_prompt_picks_the_key_that_sends_that_half_of_the_axis() {
        let text = include_str!("../../../config/native-keys.default.txt");
        let map = parse_native_keys(text);
        let negated = negated_axes(text);
        let id = joaat("INPUT_SCRIPT_LEFT_AXIS_Y");
        for (raw, negative, want) in [(1.0, true, 0x57), (1.0, false, 0x53), (-1.0, true, 0x53), (-1.0, false, 0x57)] {
            let key = native_prompt_key(&map, false, id, 0x3011, Some(negative), &negated, |_| {
                Some((id, vec![(0x3011, true, raw)]))
            });
            assert_eq!(key, Some(want), "raw={raw}, negative={negative}");
        }
    }

    #[test]
    fn right_stick_pictures_but_lock_on_make_a_stick_screen() {
        for n in [21, 22, 23, 24, 25, 26, 29, 59] {
            assert!(stick_screen_picture(n), "{n}");
        }
        for n in [27, 28, 17, 19, 35, 143] {
            assert!(!stick_screen_picture(n), "{n}");
        }
    }

    #[test]
    fn a_scripted_screen_takes_the_stick_before_the_dpad() {
        // W's line: the script's d-pad up first, then the stick's Y (the borescope's push / pull).
        let found = [(0usize, 0x3000u32), (1, 0x3011)];
        assert_eq!(pick_active(&found, true), Some(1), "scripted screen: the stick");
        assert_eq!(pick_active(&found, false), Some(0), "elsewhere: the line's order");
        // A vehicle's trigger before the stick (the excavator's arm while W accelerates).
        assert_eq!(pick_active(&[(0usize, 0x300cu32), (3, 0x3011)], true), Some(3));
        // No stick on the line: the first, as before.
        assert_eq!(pick_active(&[(0usize, 0x3000u32), (1, 0x3006)], true), Some(0));
        // The stick already first: kept.
        assert_eq!(pick_active(&[(2usize, 0x3010u32), (4, 0x3000)], true), Some(2));
        assert_eq!(pick_active::<usize>(&[], true), None);
    }

    #[test]
    fn native_keys_lines_take_names_and_hex_ids() {
        let map = parse_native_keys("RightClick = INPUT_AIM, 0x51104035 | INPUT_FRONTEND_CANCEL\nF5 = 0xzz\n");
        assert_eq!(map[0].1, vec![joaat("INPUT_AIM"), 0x5110_4035]);
        assert_eq!(map[0].2, vec![joaat("INPUT_FRONTEND_CANCEL")]);
        assert_eq!(map.len(), 1, "a line with no valid id is dropped");
    }

    #[test]
    fn a_keyless_action_gets_its_buttons_home_key_from_pad_lines() {
        parse_key_binds_file("INPUT_JUMP = Space\nPAD_SQUARE = F\nINPUT_X = F\nPAD_CROSS = Space\nPAD_R1 = Nope\nPAD_L1 = K\n");
        let homes = HOME_KEYS.lock().unwrap().clone();
        assert_eq!(homes, vec![(0x3007, 0x46), (0x3006, 0x20)], "K names no action: no home");
        let cases = [
            ("keyless, Square", 0x3007, true, Some(0x46)),
            ("keyless, Cross", 0x3006, true, Some(0x20)),
            ("has a key of its own", 0x3007, false, None),
            ("a button with no home key", 0x300b, true, None),
        ];
        for (case, button, keyless, want) in cases {
            assert_eq!(home_key(&homes, button, keyless), want, "{case}");
        }
    }

    #[test]
    fn a_caret_key_waits_on_its_actions_button_and_still_binds_the_key_for_its_prompt() {
        let text = "INPUT_PHONE = B^\nINPUT_SWITCH_FIRING_MODE = B\nINPUT_VEH_FLY_YAW_LEFT = Z@\n";
        assert!(bindings(text).is_ok(), "the binds check takes a caret key and an at key");
        parse_key_binds_file(text);
        let phone = joaat("INPUT_PHONE");
        let yaw = joaat("INPUT_VEH_FLY_YAW_LEFT");
        assert_eq!(*BUTTON_KEYS.lock().unwrap(), vec![(0x42, phone)], "only the caret line waits on the button");
        assert_eq!(*DIRECT_KEYS.lock().unwrap(), vec![(0x5a, yaw)], "only the at line holds the button at once");
        let keys = BY_ACTION.lock().unwrap().iter().find(|(id, _)| *id == phone).map(|(_, k)| k.clone());
        assert_eq!(keys, Some(vec![0x42]), "the key stays the action's own, so its prompt shows it");
        let keys = BY_ACTION.lock().unwrap().iter().find(|(id, _)| *id == yaw).map(|(_, k)| k.clone());
        assert_eq!(keys, Some(vec![0x5a]), "so does the at key");
    }

    #[test]
    fn the_panel_key_tapped_keeps_the_panel_open_until_the_next_key_is_let_go() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        let (alt, esc) = (0xa4, 0x1b);
        // A tap: open, and the release is taken (the button stays down).
        let (p, _, _) = PanelLatch::Idle.step(alt, 7, ms(0), true, false, true);
        let (p, taken, close) = p.step(alt, 11, ms(100), false, false, true);
        assert_eq!((p, taken, close), (PanelLatch::Open { key: alt }, true, None), "a tap keeps it open");
        // The next key does its action; the panel closes when that key is let go.
        let (p, taken, _) = p.step(esc, 7, ms(500), false, false, true);
        assert!(!taken, "the next key's press goes on to its action");
        let (p, _, close) = p.step(esc, 11, ms(600), false, false, true);
        assert_eq!((p, close), (PanelLatch::Idle, Some(alt)), "closed at that key's release");
        // Held past a tap, or with another key pressed meanwhile: as before, the release lets go.
        let cases = [("held", 400, false), ("Alt with another key", 100, true)];
        for (case, up, other) in cases {
            let (mut p, _, _) = PanelLatch::Idle.step(alt, 7, ms(0), true, false, true);
            if other {
                p = p.step(esc, 7, ms(50), false, false, true).0;
            }
            let (p, taken, _) = p.step(alt, 11, ms(up), false, false, true);
            assert_eq!((p, taken), (PanelLatch::Idle, false), "{case}");
        }
        // Open, the panel's key again closes it and its press is taken.
        let (p, taken, close) = PanelLatch::Open { key: alt }.step(alt, 7, ms(0), true, false, true);
        assert_eq!((p, taken, close), (PanelLatch::Idle, true, Some(alt)));
    }

    #[test]
    fn panel_focus_loss_releases_instead_of_latching() {
        let now = std::time::Instant::now();
        let alt = 0xa4;
        let (down, _, _) = PanelLatch::Idle.step(alt, 7, now, true, false, true);
        let released = down.step(alt, 11, now + std::time::Duration::from_millis(30), false, false, false);
        assert_eq!(released, (PanelLatch::Idle, false, None));
        assert_eq!(PanelLatch::Idle.step(alt, 7, now, true, false, false), (PanelLatch::Idle, false, None));
    }

    #[test]
    fn panel_poll_preserves_menu_behavior_and_releases_without_focus() {
        let now = std::time::Instant::now();
        let alt = 0xa4;
        // Expected closure for (focused, playing), (focused, menu), then either unfocused case.
        let states = [
            (PanelLatch::Idle, [None, None, None, None]),
            (PanelLatch::Down { key: alt, at: now, other: false }, [None, None, Some(alt), Some(alt)]),
            (PanelLatch::Open { key: alt }, [None, Some(alt), Some(alt), Some(alt)]),
            (PanelLatch::Closing { key: alt, by: 0x1b }, [None, Some(alt), Some(alt), Some(alt)]),
        ];
        for (initial, expected) in states {
            for ((focused, menu), expected) in [(true, false), (true, true), (false, false), (false, true)].into_iter().zip(expected) {
                let mut panel = initial;
                assert_eq!(panel.poll(menu, focused), expected, "{initial:?}, menu={menu}, focused={focused}");
                assert_eq!(panel, if expected.is_some() { PanelLatch::Idle } else { initial });
                assert_eq!(panel.poll(menu, focused), None, "a repeated poll never releases twice");
            }
        }
    }

    #[test]
    fn panel_poll_release_preserves_shared_sources_and_tolerates_late_key_up() {
        let now = std::time::Instant::now();
        let (alt, other, source) = (0xa4, 0x42, 0x3001);
        for shared in [false, true] {
            let mut panel = PanelLatch::Open { key: alt };
            let mut held = Vec::new();
            apply_press_many(&mut held, alt, &[(source, false, 1.0)], |_, _, _| {});
            if shared {
                apply_press_many(&mut held, other, &[(source, false, 1.0)], |_, _, _| {});
            }
            let mut events = Vec::new();
            let key = panel.poll(false, false).expect("focus loss closes the panel");
            apply_release(&mut held, key, |s, k, v| events.push((s, k, v)));
            assert_eq!(events.len(), usize::from(!shared));
            assert!(!held.iter().any(|h| h.key == alt));
            assert_eq!(button_down(&held, source), shared);

            let (next, taken, close) = panel.step(alt, 11, now, false, false, false);
            assert_eq!((next, taken, close), (PanelLatch::Idle, false, None));
            apply_release(&mut held, alt, |s, k, v| events.push((s, k, v)));
            assert_eq!(events.len(), usize::from(!shared), "late release emits nothing extra");
            if shared {
                apply_release(&mut held, other, |s, k, v| events.push((s, k, v)));
            }
            assert_eq!(events, [(source, 11, 0.0)]);
        }
    }

    #[test]
    fn a_held_key_that_bounced_back_does_not_move_to_the_action_its_own_hold_put_up_again() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let (l2, l1) = (vec![0x3009], vec![0x3008]);
        let mut moves = Moves { last: Vec::new(), bounced: Vec::new() };

        assert!(moves.may_move(0x7d, &l2, &l1, at(0)), "a new action takes the key");
        assert!(moves.may_move(0x7d, &l1, &l2, at(250)), "it ended at once: back");
        assert!(!moves.may_move(0x7d, &l2, &l1, at(1_000)), "not there again this hold");

        moves.keep(&[]);
        assert!(moves.may_move(0x7d, &l2, &l1, at(2_000)), "let go: a new hold starts afresh");

        let mut slow = Moves { last: Vec::new(), bounced: Vec::new() };
        assert!(slow.may_move(0x57, &[0x3000], &[0x3011], at(0)));
        assert!(slow.may_move(0x57, &[0x3011], &[0x3000], at(0) + BOUNCE));
        assert!(slow.may_move(0x57, &[0x3000], &[0x3011], at(0) + BOUNCE * 2), "a slow change is not a bounce");
    }

    #[test]
    fn a_lost_pickup_release_lifts_lb_once_without_releasing_reload() {
        let key = 0x52;
        let mut deep = vec![
            DeepPress { key, own: false, missed: false },
            DeepPress { key: 0x45, own: true, missed: false },
            DeepPress { key: 0x51, own: false, missed: false },
        ];
        let mut held = Vec::new();
        let mut sent = Vec::new();
        // A direct button owner on the same physical key must be left alone.
        apply_press(&mut held, DIRECT_MARK | key, 0x3006, false, 1.0, |_, _, _| {});
        apply_press(&mut held, PICKUP_MARK | key, 0x3008, false, 1.0, |_, _, _| {});
        let mut poll = |down| {
            let mut check = false;
            let stale = prune_presses(&mut deep, |_| down, |_| check = true);
            if check {
                release_lost_pickups(&deep, &mut held, |s, kind, v| sent.push((s, kind, v)));
            }
            stale
        };
        assert!(poll(false).is_empty());
        assert!(poll(true).is_empty());
        assert!(poll(false).is_empty());
        assert_eq!(poll(false), [0x45]);
        assert!(poll(false).is_empty());
        assert!(deep.is_empty());
        assert_eq!(sent, [(0x3008, 11, 0.0)]);
        assert!(button_down(&held, 0x3006));
        assert!(!release_pickup(&mut held, key, |_, _, _| panic!("duplicate release")));

        deep.push(DeepPress { key, own: false, missed: false });
        apply_press(&mut held, PICKUP_MARK | key, 0x3008, false, 1.0, |_, _, _| {});
        release_lost_pickups(&deep, &mut held, |_, _, _| panic!("released a fresh press"));
        assert!(button_down(&held, 0x3008));
    }

    #[test]
    fn only_the_pickup_picture_overrides_the_shared_button_label() {
        let ground = || DrawnPrompt { picture: 34, action: 0x76a2_73f9, live: true, usable: true };
        let fading = || DrawnPrompt { live: false, ..ground() };
        let equip = || DrawnPrompt { action: joaat("INPUT_QUICK_EQUIP_ITEM"), ..ground() };
        let explicit = DrawnPrompt { action: PICKUP, usable: false, ..ground() };
        let cases = [
            ("ground", vec![ground()], 34, true, true),
            ("other interaction", vec![ground()], 34, false, false),
            ("other picture", vec![ground()], 30, true, false),
            ("pressed", vec![fading()], 34, true, true),
            ("new LB first", vec![equip(), fading()], 34, true, false),
            ("new LB last", vec![fading(), equip()], 34, true, false),
            ("pickup first", vec![ground(), equip()], 34, true, true),
            ("pickup last", vec![equip(), ground()], 34, true, true),
            ("grey pickup", vec![explicit], 34, false, true),
            ("gone", vec![], 34, true, false),
        ];
        for (name, rows, picture, exclusive, want) in cases {
            assert_eq!(pickup_picture(rows.into_iter(), picture, || exclusive), want, "{name}");
        }
    }

    #[test]
    fn generic_pickup_needs_a_usable_lb_and_exclusive_pickup() {
        let generic = 0x76a2_73f9;
        let reload = joaat("INPUT_RELOAD");
        let equip = joaat("INPUT_QUICK_EQUIP_ITEM");
        let cases = [
            ("range", vec![(34, generic, true)], true, true),
            ("no exclusive", vec![(34, generic, true)], false, false),
            ("grey", vec![(34, generic, false)], true, false),
            ("other picture", vec![(30, generic, true)], true, false),
            ("quick equip", vec![(34, equip, true)], true, false),
            ("gone", vec![], true, false),
            ("reload", vec![(139, reload, true), (139, PICKUP, false)], true, false),
            ("explicit", vec![(139, reload, true), (34, PICKUP, true)], false, true),
        ];
        for (name, shown, exclusive, want) in cases {
            assert_eq!(pickup_offered(&shown, || exclusive), want, "{name}");
        }
    }

    #[test]
    fn pickup_and_reload_share_a_key_but_only_pickup_keeps_its_button() {
        let r = 0x52 << 16 | DEEP_LOW;
        let reload = joaat("INPUT_RELOAD");
        for pad in [false, true] {
            assert_eq!(binding_front(PICKUP, &[r, 0x3008], pad, Some(r)), Some(1));
            assert_eq!(binding_front(PICKUP, &[r, 0x3007, 0x3008], pad, Some(r)), Some(2));
            assert_eq!(binding_front(PICKUP, &[0x3008, r], pad, Some(r)), None);
            assert_eq!(binding_front(reload, &[0x3007, r], pad, Some(r)), (!pad).then_some(1));
        }
        assert_eq!(binding_front(PICKUP, &[0x3007, r], false, Some(r)), Some(1));
    }

    #[test]
    fn reorder_promotes_primary_key_ahead_of_secondary_bindings() {
        let pad_rt = 0x300c;
        let left_click = 0x7c << 16 | DEEP_LOW;
        let emote_e = 0x8c << 16 | DEEP_LOW;
        let cases = [
            (
                "pad first at activation leaves stand-in ahead; keys-first still promotes primary",
                &[pad_rt, emote_e, left_click] as &[u32],
                false,
                Some(left_click),
                Some(2),
            ),
            (
                "stand-in already first; keys-first promotes primary",
                &[emote_e, pad_rt, left_click],
                false,
                Some(left_click),
                Some(2),
            ),
            (
                "primary already first; no swap",
                &[left_click, pad_rt, emote_e],
                false,
                Some(left_click),
                None,
            ),
            (
                "pad-first promotes pad binding even when secondary key sits earlier",
                &[emote_e, pad_rt, left_click],
                true,
                Some(left_click),
                Some(1),
            ),
            (
                "multi-key action with no pad binding still puts primary first",
                &[emote_e, left_click],
                false,
                Some(left_click),
                Some(1),
            ),
            (
                "home-key action without BY_ACTION entry falls back to first deep key",
                &[pad_rt, left_click],
                false,
                None,
                Some(1),
            ),
            (
                "pad-only action is left alone",
                &[pad_rt, 0x300b],
                false,
                None,
                None,
            ),
            (
                "single binding cannot swap",
                &[pad_rt],
                false,
                Some(left_click),
                None,
            ),
        ];
        for (case, codes, pad_first, primary, want) in cases {
            assert_eq!(preferred_front_index(codes, pad_first, primary), want, "{case}");
        }
    }

    #[test]
    fn a_key_follows_a_prompt_that_shows_it_and_holds_the_prompts_button() {
        let back = joaat("INPUT_GAME_MENU_CANCEL");
        let exit = joaat("INPUT_CURSOR_CANCEL_HOLD");
        let pause = joaat("INPUT_FRONTEND_PAUSE");
        let p = |action: Option<u32>, source: Option<u32>| KeyPrompt { action, source, usable: true };
        let cases = [
            ("action Esc does: its button too", p(Some(back), Some(0x3005)), true, Some(0x3005)),
            ("action Esc misses: its button", p(Some(exit), Some(0x3005)), true, Some(0x3005)),
            ("action unknown, a pad picture: its button", p(None, Some(0x3005)), true, Some(0x3005)),
            ("action unknown, no button: only no pause", p(None, None), true, None),
            ("the pause's own prompt", p(Some(pause), Some(0x300f)), false, None),
            ("the Menu button's prompt", p(None, Some(0x300f)), false, None),
            ("a stick is no button", p(Some(exit), Some(0x3010)), true, None),
        ];
        for (name, prompt, obeyed, sent) in cases {
            assert_eq!(obeys_esc_prompt(prompt), obeyed, "{name}");
            assert_eq!(prompt_source(prompt), sent, "{name}");
        }
    }

    #[test]
    fn a_deep_key_in_a_menu_list_takes_the_arrows_way_and_its_release_follows() {
        assert!(menu_native_key(0x82, 7, || true));
        // The menu closed between the notch's press and its release: the release still goes its way.
        assert!(menu_native_key(0x82, 11, || false));
        assert!(!menu_native_key(0x82, 11, || true), "a second release has no press");
        assert!(!menu_native_key(0x27, 7, || false), "a deep bind on: its own sources");
        assert!(!menu_native_key(0x27, 11, || true));
    }

    #[test]
    fn a_key_whose_line_is_blocked_now_does_not_drive_the_prompts_action() {
        let v = u32::from(b'V');
        let keys = [v, u32::from(b'E')];
        assert!(drives_now(&keys, v, |_| true), "V's line live: V drives it");
        assert!(!drives_now(&keys, v, |k| k != v), "V's line blocked (aiming): V does not");
        assert!(!drives_now(&keys, u32::from(b'Q'), |_| true), "a key the binds do not give it");
    }
}


#[cfg(test)]
mod trq_tests;
