use std::collections::{HashMap, HashSet};

use crate::gfx::{self, Change, Contour, Depth, Edge, Movie, Placement, Point, ShapeBody, Sprite};
use crate::pad::PadControl;

pub(crate) mod art;
mod art_data;
pub(crate) mod action;
mod classes;
mod playstation;
mod font_native;
use font_native as font;
pub(crate) mod gamefont;
pub mod hook;

#[derive(Debug, Clone, Copy)]
pub struct PointerOffset(pub u32);

#[derive(Debug, Clone, Copy)]
pub struct CodeOffset(pub u32);

#[derive(Debug, Clone, Copy)]
pub struct HookOffsets {
    pub movie_address_builder: PointerOffset,
    pub string_assign: CodeOffset,
}

const ICONS: &[(u32, &[PadControl])] = {
    use PadControl as C;
    const LEFT: &[PadControl] = &[
        C::LeftStickUp,
        C::LeftStickLeft,
        C::LeftStickDown,
        C::LeftStickRight,
    ];
    const RIGHT: &[PadControl] = &[
        C::RightStickUp,
        C::RightStickLeft,
        C::RightStickDown,
        C::RightStickRight,
    ];
    const PAD: &[PadControl] = &[C::Up, C::Down, C::Left, C::Right];
    &[
        (4, &[C::Up]),
        (5, &[C::Down]),
        (6, &[C::Left]),
        (7, &[C::Right]),
        (8, PAD),
        (9, PAD),
        (10, &[C::Up, C::Down]),
        (11, &[C::Left, C::Right]),
        (12, &[C::LeftStickUp]),
        (13, &[C::LeftStickDown]),
        (14, &[C::LeftStickLeft]),
        (15, &[C::LeftStickRight]),
        (16, &[C::LeftStick]),
        (17, LEFT),
        (18, &[C::LeftStickUp, C::LeftStickDown]),
        (19, &[C::LeftStickLeft, C::LeftStickRight]),
        (20, LEFT),
        (21, &[C::RightStickUp]),
        (22, &[C::RightStickDown]),
        (23, &[C::RightStickLeft]),
        (24, &[C::RightStickRight]),
        (25, &[C::RightStick]),
        (26, RIGHT),
        (27, &[C::RightStickUp, C::RightStickDown]),
        (28, &[C::RightStickLeft, C::RightStickRight]),
        (29, RIGHT),
        (30, &[C::A]),
        (31, &[C::B]),
        (32, &[C::X]),
        (33, &[C::Y]),
        (34, &[C::LeftShoulder]),
        (35, &[C::LeftTrigger]),
        (36, &[C::RightShoulder]),
        (37, &[C::RightTrigger]),
        (38, &[C::Menu]),
        (39, &[C::View]),
        (58, LEFT),
        (59, RIGHT),
    ]
};

const FEWEST_ICONS: usize = 20;
const FACE_BUTTONS: [PadControl; 4] = [PadControl::A, PadControl::B, PadControl::X, PadControl::Y];

const CELL_TWIPS: i32 = 1280;
const CAP_MARGIN_TWIPS: i32 = 50;
const CAP_RADIUS_TWIPS: i32 = 220;
const LABEL_MARGIN_TWIPS: i32 = 250;
const TALLEST_ROW_TWIPS: f64 = 640.0;
const ROW_EMS: f64 = 1.05;

const WHITE: [u8; 4] = [0xFF; 4];
const BLACK: [u8; 4] = [0, 0, 0, 0xFF];

pub(crate) type EmPoint = [f64; 2];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Glyph {
    pub(crate) contours: Vec<Contour<EmPoint>>,
    pub(crate) advance_ems: f64,
}

pub(crate) const SLOTS: &[(u32, &str)] = &[
    (4, "<SPACE>"),
    (5, "<ENTER>"),
    (6, "<BKSP>"),
    (7, "Esc"),
    (8, "Tab"),
    (9, "Shift"),
    (10, "Ctrl"),
    (11, "Alt"),
    (12, "Caps"),
    (13, "<LMB>"),
    (14, "<RMB>"),
    (15, "<MMB>"),
    (16, "<MOUSE>"),
    (17, "WASD"),
    (18, "Q"),
    (19, "E"),
    (20, "R"),
    (21, "F"),
    (22, "G"),
    (23, "H"),
    (24, "Z"),
    (25, "X"),
    (26, "C"),
    (27, "V"),
    (28, "B"),
    (29, "N"),
    (30, "M"),
    (31, "L"),
    (32, "I"),
    (33, "U"),
    (34, "O"),
    (35, "T"),
    (36, "<UP>"),
    (37, "<DOWN>"),
    (38, "<LEFT>"),
    (39, "<RIGHT>"),
    (58, "<WHEELUP>"),
    (59, "<WHEELDOWN>"),
];

pub(crate) fn token_for_number(number: u32) -> Option<&'static str> {
    SLOTS.iter().find(|s| s.0 == number).map(|s| s.1)
}

fn number_for_token(token: &str) -> Option<u32> {
    SLOTS.iter().find(|s| s.1 == token).map(|s| s.0)
}

fn token_for_vk(vk: u32) -> Option<&'static str> {
    Some(match vk {
        0x20 => "<SPACE>",
        0x0d => "<ENTER>",
        0x08 => "<BKSP>",
        0x1b => "Esc",
        0x09 => "Tab",
        0x10 | 0xa0 | 0xa1 => "Shift",
        0x11 | 0xa2 | 0xa3 => "Ctrl",
        0x12 | 0xa4 | 0xa5 => "Alt",
        0x14 => "Caps",
        0x7c => "<LMB>",
        0x7d => "<RMB>",
        0x7e => "<MMB>",
        0x7f => "Mouse4",
        0x80 => "Mouse5",
        0x26 => "<UP>",
        0x28 => "<DOWN>",
        0x25 => "<LEFT>",
        0x27 => "<RIGHT>",
        0x81 => "<WHEELUP>",
        0x82 => "<WHEELDOWN>",
        0x41..=0x5a => {
            const LETTERS: [&str; 26] = [
                "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P",
                "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
            ];
            let letter = LETTERS[(vk - 0x41) as usize];
            SLOTS.iter().find(|s| s.1 == letter).map(|s| s.1)?
        }
        _ => return None,
    })
}

fn token_for_pad(code: u32) -> Option<&'static str> {
    // Generic controller-shaped prompts still need the active profile's keys.
    if let Some(token) = crate::keyboard_events::pad_home(code).and_then(cap_token_for_vk) {
        return Some(token);
    }
    Some(match code {
        0x3000 => "B",
        0x3001 => "<RIGHT>",
        0x3002 => "Z",
        0x3003 => "L",
        0x3004 => "E",
        0x3005 => "<BKSP>",
        0x3006 => "R",
        0x3007 => "F",
        0x3008 => "Tab",
        0x3009 => "<RMB>",
        0x300a => "Shift",
        0x300b => "Q",
        0x300c => "<LMB>",
        0x300d => "C",
        0x300e => "Esc",
        0x300f => "M",
        0x3010 | 0x3011 => "WASD",
        0x3012 | 0x3013 => "<MOUSE>",
        _ => return None,
    })
}

const KEY_CAP_BASE: u32 = 100;
const CONTROLLER_BASE: u32 = 600;
const KEY_ART_BASE: u32 = 300;
const CAP_ART_BASE: u32 = 700;
const _: () = assert!(CAP_ART_BASE + KEY_CAP_BASE + KEY_CAPS.len() as u32 <= LIVE_BASE);
const _: () = assert!(KEY_CAP_BASE + KEY_CAPS.len() as u32 <= KEY_ART_BASE);
static KEY_ART: std::sync::RwLock<Vec<u32>> = std::sync::RwLock::new(Vec::new());

/// A live icon must build the drawing, since placing its own class would
/// create another live icon inside it.
fn drawing(number: i32, redrawn: &[u32]) -> i32 {
    match u32::try_from(number) {
        Ok(n) if is_key_cap(n) => (CAP_ART_BASE + n) as i32,
        Ok(n) if redrawn.binary_search(&n).is_ok() => (KEY_ART_BASE + n) as i32,
        _ => number,
    }
}

pub(crate) fn built_as(number: i32) -> i32 {
    let art = KEY_ART.read().ok();
    drawing(number, art.as_deref().map_or(&[], Vec::as_slice))
}

const PLAYSTATION_BASE: u32 = 400;
static PLAYSTATION_DRAWN: std::sync::RwLock<Vec<u32>> = std::sync::RwLock::new(Vec::new());
/// The Nintendo Switch pictures of the title's pad pictures: their letters at the buttons' places.
const NINTENDO_BASE: u32 = 500;
static NINTENDO_DRAWN: std::sync::RwLock<Vec<u32>> = std::sync::RwLock::new(Vec::new());
pub(crate) const LIVE_BASE: u32 = 1000;

/// What a trigger's prompt shows while the typing test is on: the key to press next, as any key
/// prompt does (the word itself is on the HUD's panel).
pub(crate) fn typing_picture() -> Option<i32> {
    let left = crate::keyboard_events::typing_left()?;
    Some(key_cap_number(left.get(..1)?)).filter(|&cap| cap >= 0)
}

static LIVE_ICONS: std::sync::RwLock<Vec<u32>> = std::sync::RwLock::new(Vec::new());

pub(crate) fn is_live(number: u32) -> bool {
    LIVE_ICONS.read().is_ok_and(|live| live.binary_search(&number).is_ok())
}

static CAP_KEYS: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

fn remember_cap_key(cap: u32, vk: u32) {
    let mut held = CAP_KEYS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match held.iter_mut().find(|(c, _)| *c == cap) {
        Some(entry) => entry.1 = vk,
        None => held.push((cap, vk)),
    }
}

// Whole-axis caps have no single key in CAP_KEYS. Recover the original
// stick picture on a device switch or the controller diagram.
fn axis_pad_picture(cap: u32) -> Option<i32> {
    match *KEY_CAPS.get(cap.checked_sub(KEY_CAP_BASE)? as usize)? {
        "<WHEELUD>" => title_icon(0x3013, 0, 0),
        "<LIFT>" => title_icon(0x3011, 0, 0),
        _ => None,
    }
}

pub(crate) fn controller_picture_for_cap(cap: u32) -> Option<i32> {
    if !crate::keyboard_events::pad_first() {
        return None;
    }
    let vk = CAP_KEYS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(c, _)| *c == cap)
        .map(|&(_, vk)| vk)?;
    // The button of the action the prompt was made for, when its maker was seen
    // (`action::cap_action`); else the button of the key's first active action, a guess when the
    // key has actions on several buttons.
    let source = action::cap_action(cap)
        .and_then(crate::keyboard_events::first_pad_source)
        .or_else(|| crate::keyboard_events::pad_source_of_key(vk))?;
    title_icon(source, 0, 0).and_then(pressed_art)
}

fn pressed_art(number: i32) -> Option<i32> {
    match pressed_picture(number) {
        Some(cap) if u32::try_from(cap).is_ok_and(is_key_cap) => Some(cap),
        picture => controller_picture(picture.unwrap_or(number)),
    }
}

pub(crate) fn pressed_picture(number: i32) -> Option<i32> {
    use crate::pad::layout::{self, Button};
    if !crate::keyboard_events::pad_first() {
        return None;
    }
    let asked = u32::try_from(number).ok()?;
    let to = ICONS.iter().find_map(|&(n, controls)| match controls {
        [control] if n == asked => Button::of_control(*control),
        _ => None,
    })?;
    match layout::pressed_by(to) {
        Some(from) if from == to => None,
        Some(from) => {
            let control = from.control()?;
            ICONS.iter().find(|(_, controls)| *controls == [control]).map(|&(n, _)| n as i32)
        }
        None => Some(unbound_cap()).filter(|&cap| cap >= 0),
    }
}

pub(crate) fn is_key_cap(number: u32) -> bool {
    (KEY_CAP_BASE..KEY_CAP_BASE + KEY_CAPS.len() as u32).contains(&number)
}

/// The title's icon number for each pad source `0x3000..=0x3013` (its table at title
/// +0x619d170, read by its icon function +0x1b4e7c0, Series 1.0.2.1): the d-pad up / right / down
const TITLE_PAD_ICONS: [i32; 20] = [
    4, 7, 5, 6, 33, 31, 30, 32, 34, 35, 16, 36, 37, 25, 39, 38, 19, 18, 28, 27,
];

fn title_icon(code: u32, a: u8, b: u8) -> Option<i32> {
    match code {
        0x3010..=0x3013 if (a | b) & 1 != 0 => {
            let axis = (code - 0x3010) as usize;
            Some([14, 15, 12, 13, 23, 24, 21, 22][axis * 2 + usize::from(a & 1)])
        }
        0x3000..=0x3013 => Some(TITLE_PAD_ICONS[(code - 0x3000) as usize]),
        _ => None,
    }
}

pub(crate) fn live_key_cap(code: u32, a: u8, b: u8) -> Option<i32> {
    let negative = match code {
        0x3000..=0x300f => None,
        0x3010..=0x3013 if (a | b) & 1 != 0 => Some(a & 1 == 0),
        _ => return None,
    };
    // In a vehicle the left stick's axes are the keys whose stick lines hold them (the forklift's
    // MOVE FORKS showed W/S, which drive: the forks are Shift / Ctrl).
    if let Some(cap) = vehicle_stick_cap(code, negative, crate::keyboard_events::vehicle_stick_keys(code)) {
        return Some(cap);
    }
    // The prompt's own action's key, when its maker named an action with one; else the key of
    // the source's first active action that has one, which may drive another action.
    let vk = action::source_action(code, a, b)
        .and_then(|id| crate::keyboard_events::key_of_action(id, code, negative))
        .or_else(|| crate::keyboard_events::key_for_pad_source(code, negative));
    let vk = vk.map(|vk| movement_key_for_left_stick(code, negative, vk));
    if let Some(None) = vk {
        // A left-stick prompt with no direction: the movement keys' art (WASD).
        return token_for_pad(code).and_then(number_for_token).map(|n| n as i32);
    }
    let vk = vk.flatten();
    if vk.is_none_or(|key| numpad_on_right_stick(code, key))
        && let Some(key) = negative.and_then(|side| crate::keyboard_events::look_key(code, side))
        && let Some(cap) = key_cap_for_vk(key)
    {
        return Some(cap);
    }
    let Some(vk) = vk.filter(|&vk| !numpad_on_right_stick(code, vk)) else {
        // The mouse is the right stick: a right-stick prompt no key drives shows the mouse.
        return mouse_cap_for(code);
    };
    let cap = cap_token_for_vk(vk).map(key_cap_number)?;
    (cap >= 0).then_some(cap)
}

/// A numpad key found for a right-stick prompt: the numpad is only the right stick's spare (its
/// native lines end on the scripts' right axes), the mouse is the stick. A lock-picking ring
/// showed "Num 5" (INPUT_SCRIPT_RIGHT_AXIS_Y's key) where the mouse turns it.
fn numpad_on_right_stick(code: u32, vk: u32) -> bool {
    matches!(code, 0x3012 | 0x3013) && (0x60..=0x69).contains(&vk)
}

/// The cap for a vehicle's left-stick prompt from the keys holding its axis (`keys`: negative,
/// positive): a direction's key, or for the whole axis both keys in one cap ("Shift/Ctrl").
fn vehicle_stick_cap(code: u32, negative: Option<bool>, keys: (Option<u32>, Option<u32>)) -> Option<i32> {
    let cap = key_cap_number(&vehicle_stick_token(code, negative, keys)?);
    (cap >= 0).then_some(cap)
}

fn vehicle_stick_token(code: u32, negative: Option<bool>, keys: (Option<u32>, Option<u32>)) -> Option<String> {
    if !matches!(code, 0x3010 | 0x3011) {
        return None;
    }
    let token = |vk: u32| cap_token_for_vk(vk).map(str::to_string);
    match (negative, keys) {
        (Some(true), (Some(vk), _)) | (Some(false), (_, Some(vk))) => token(vk),
        // The generic pair lists the positive half first.
        (None, (Some(neg), Some(pos))) => Some(format!("{}/{}", token(pos)?, token(neg)?)),
        _ => None,
    }
}

/// A scroll-wheel key found for a left-stick prompt gives the movement key instead (W / S on the
/// stick's Y, A / D on its X; `None`: no direction, the WASD art). Wheel lines on a stick half
/// (document scrolling, the menus' wheel lines) came first: carrying a TV, MOVE showed the scroll
/// wheel where W moves. Other keys and other sources are kept.
fn movement_key_for_left_stick(code: u32, negative: Option<bool>, vk: u32) -> Option<u32> {
    if !matches!(code, 0x3010 | 0x3011) || !matches!(vk, 0x81 | 0x82) {
        return Some(vk);
    }
    let keys = crate::keyboard_events::move_keys();
    Some(keys[match (code, negative?) {
        (0x3011, true) => 0,
        (0x3011, false) => 1,
        (_, true) => 2,
        (_, false) => 3,
    }])
}

/// The mouse's cap for a right-stick source (0x3012, 0x3013), when it is drawn. With the radio menu
/// open (held open by a key, or opened by X) the scroll wheel is the stick's up / down (its tabs): the
/// wheel's cap (the mouse with its wheel lit; the title draws the arrows). Asked only while held, a
/// radio opened by X showed the plain mouse, as if the mouse moved the tabs.
fn mouse_cap_for(code: u32) -> Option<i32> {
    let token = match code {
        0x3013 if crate::keyboard_events::radio_wheel_open() => "<MMB>",
        0x3012 | 0x3013 => "<MOUSE>",
        _ => return None,
    };
    Some(key_cap_number(token)).filter(|&cap| cap >= 0)
}

/// picture `number` stands for, as its icon function takes them: the inverse of its tables
/// (buttons and the d-pad, +0x619d170; a stick's directions, +0x619d150).
pub(crate) fn pad_source_of_picture(number: i32) -> Option<(u32, u8, u8)> {
    if let Some(i) = TITLE_PAD_ICONS[..16].iter().position(|&n| n == number) {
        return Some((0x3000 + i as u32, 0, 0));
    }
    let i = [14, 15, 12, 13, 23, 24, 21, 22]
        .iter()
        .position(|&n| n == number)?;
    Some((0x3010 + (i / 2) as u32, (i % 2) as u8, 1))
}

/// The settings' CONTROL SCHEME page is up: its controller diagram asks the plain pad pictures
/// (L3 = 16, …) outside any prompt, and a key cap for one is a guess (the first active action of
/// that button with a key: on foot L3 read L Shift, sprint, where nitrous is G). Set by the menu's
/// page hooks.
static CONTROL_SCHEME_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The settings page (opened on its CONTROL SCHEME tab, the controller diagram) attaching or
/// detaching.
pub fn set_control_scheme_page(up: bool) {
    CONTROL_SCHEME_UP.store(up, std::sync::atomic::Ordering::Relaxed);
}

/// On the CONTROL SCHEME page a pad picture is the controller's own: the diagram is a reference for
/// the pad, the keys are on the Key Bindings page. Key caps (100 up: the legends' keys) are kept.
pub(crate) fn control_scheme_picture(number: i32) -> Option<i32> {
    diagram_picture(number, CONTROL_SCHEME_UP.load(std::sync::atomic::Ordering::Relaxed))
}

fn diagram_picture(number: i32, up: bool) -> Option<i32> {
    let n = u32::try_from(number).ok()?;
    if !up || !is_pad_picture(n) {
        return None;
    }
    let drawn = ART_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) && meaning(n).is_some();
    Some(if drawn { controller_art(n) } else { number })
}

/// A title pad picture (below the key caps' numbers), not one of RICO's.
fn is_pad_picture(n: u32) -> bool {
    n < KEY_CAP_BASE
}

pub(crate) fn controller_picture(number: i32) -> Option<i32> {
    let n = u32::try_from(number).ok()?;
    if !(ART_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        && crate::keyboard_events::pad_first()
        && meaning(n).is_some())
    {
        return None;
    }
    Some(controller_art(n))
}

fn controller_art(n: u32) -> i32 {
    let sony = crate::keyboard_events::playstation()
        && PLAYSTATION_DRAWN.read().is_ok_and(|drawn| drawn.contains(&n));
    let nintendo = crate::keyboard_events::nintendo()
        && NINTENDO_DRAWN.read().is_ok_and(|drawn| drawn.contains(&n));
    let base = if sony {
        PLAYSTATION_BASE
    } else if nintendo {
        NINTENDO_BASE
    } else {
        CONTROLLER_BASE
    };
    (base + n) as i32
}
pub(crate) const KEY_CAPS: &[&str] = &[
    "<SPACE>",
    "<ENTER>",
    "<BKSP>",
    "Esc",
    "Tab",
    "Shift",
    "Ctrl",
    "Alt",
    "Caps",
    "<LMB>",
    "<RMB>",
    "<MMB>",
    "Mouse4",
    "Mouse5",
    "<MOUSE>",
    "WASD",
    "<UP>",
    "<DOWN>",
    "<LEFT>",
    "<RIGHT>",
    "<WHEELUP>",
    "<WHEELDOWN>",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "Home",
    "End",
    "Ins",
    "Del",
    "PgUp",
    "PgDn",
    "[",
    "]",
    ",",
    ".",
    "-",
    "=",
    ";",
    "'",
    "/",
    "\\",
    "`",
    "Num 0",
    "Num 1",
    "Num 2",
    "Num 3",
    "Num 4",
    "Num 5",
    "Num 6",
    "Num 7",
    "Num 8",
    "Num 9",
    "Num *",
    "Num +",
    "Num -",
    "Num .",
    "Num /",
    "?",
    "<WHEELUD>",
    // A vehicle's left-stick axis on two keys (the forklift's forks, a plane's pitch).
    "Shift/Ctrl",
    "<LIFT>",
];

pub(crate) fn cap_token_for_vk(vk: u32) -> Option<&'static str> {
    const LETTERS: [&str; 26] = [
        "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R",
        "S", "T", "U", "V", "W", "X", "Y", "Z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    const FKEYS: [&str; 12] = [
        "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    ];
    const NUMPAD: [&str; 10] = [
        "Num 0", "Num 1", "Num 2", "Num 3", "Num 4", "Num 5", "Num 6", "Num 7", "Num 8", "Num 9",
    ];
    Some(match vk {
        0x41..=0x5a => LETTERS[(vk - 0x41) as usize],
        0x30..=0x39 => DIGITS[(vk - 0x30) as usize],
        // F13–F17 (0x7c–0x80) are the mouse buttons in the native input, not keys.
        0x7f => "Mouse4",
        0x80 => "Mouse5",
        0x70..=0x7b => FKEYS[(vk - 0x70) as usize],
        0x60..=0x69 => NUMPAD[(vk - 0x60) as usize],
        0x6a => "Num *",
        0x6b => "Num +",
        0x6d => "Num -",
        0x6e => "Num .",
        0x6f => "Num /",
        0x24 => "Home",
        0x23 => "End",
        0x2d => "Ins",
        0x2e => "Del",
        0x21 => "PgUp",
        0x22 => "PgDn",
        0xba => ";",
        0xbb => "=",
        0xbc => ",",
        0xbd => "-",
        0xbe => ".",
        0xbf => "/",
        0xc0 => "`",
        0xdb => "[",
        0xdc => "\\",
        0xdd => "]",
        0xde => "'",
        0xf0 => "<MOUSE>",
        _ => return token_for_vk(vk),
    })
}

#[derive(Clone, Copy)]
enum Meaning {
    Art(&'static str),
    Key(&'static str),
}

fn movement(directions: &[usize], default: Meaning) -> Meaning {
    use crate::keyboard_events::MOVE_DEFAULTS;
    const ARROWS: [u32; 4] = [0x26, 0x28, 0x25, 0x27];
    let keys = crate::keyboard_events::move_keys();
    if directions.iter().all(|&d| keys[d] == MOVE_DEFAULTS[d]) {
        return default;
    }
    let tokens: Vec<&'static str> =
        directions.iter().filter_map(|&d| cap_token_for_vk(keys[d])).collect();
    let plain = |token: &str| token.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ');
    let drawn = |token: &str| art::for_token(token).is_some_and(|(_, label)| label.is_none());
    if tokens.len() != directions.len() {
        return Meaning::Key("Move");
    }
    if let [token] = tokens[..] {
        return Meaning::Key(if plain(token) || drawn(token) { token } else { "Move" });
    }
    if directions.iter().all(|&d| keys[d] == ARROWS[d]) {
        return Meaning::Art(match directions {
            [0, 1] => "Arrows up/down",
            [2, 3] => "Arrows left/right",
            _ => "Arrows all",
        });
    }
    if !tokens.iter().all(|token| plain(token)) {
        return Meaning::Key("Move");
    }
    let letters = tokens.len() == 4 && tokens.iter().all(|token| token.len() == 1);
    Meaning::Key(kept_label(tokens.join(if letters { "" } else { " " })))
}

fn kept_label(text: String) -> &'static str {
    static LABELS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut labels = LABELS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(known) = labels.iter().find(|known| **known == text) {
        return known;
    }
    let kept: &'static str = Box::leak(text.into_boxed_str());
    labels.push(kept);
    kept
}

fn meaning(number: u32) -> Option<Meaning> {
    use Meaning::{Art, Key};
    let pad = |code| token_for_pad(code).map(Key);
    Some(match number {
        4 => Art("Up"),
        5 => Art("Down"),
        6 => Art("Left"),
        7 => Art("Right"),
        8 => Art("Arrows none"),
        9 => Art("Arrows all"),
        10 => Art("Arrows up/down"),
        11 => Art("Arrows left/right"),
        12 => movement(&[0], Key("W")),
        13 => movement(&[1], Key("S")),
        14 => movement(&[2], Key("A")),
        15 => movement(&[3], Key("D")),
        16 => pad(0x300a)?,
        17 | 20 | 58 => movement(&[0, 2, 1, 3], Art("WASD")),
        18 => movement(&[0, 1], Art("W/S")),
        19 => movement(&[2, 3], Art("A/D")),
        21 => Art("Mouse up"),
        22 => Art("Mouse down"),
        23 => Art("Mouse left"),
        24 => Art("Mouse right"),
        25 => pad(0x300d)?,
        26 => Art("Mouse"),
        27 => Art("Mouse up/down"),
        28 => Art("Mouse left/right"),
        29 => Art("Mouse move"),
        30 => pad(0x3006)?,
        31 => pad(0x3005)?,
        32 => pad(0x3007)?,
        33 => pad(0x3004)?,
        34 => pad(0x3008)?,
        35 => pad(0x3009)?,
        36 => pad(0x300b)?,
        37 => pad(0x300c)?,
        38 => pad(0x300f)?,
        39 => pad(0x300e)?,
        59 => Art("Mouse move alt"),
        _ => return None,
    })
}

static ART_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ART_KEYS: std::sync::RwLock<Vec<u32>> = std::sync::RwLock::new(Vec::new());

/// The cap picture key `vk` is shown with, when one is drawn.
pub(crate) fn key_cap_for_vk(vk: u32) -> Option<i32> {
    cap_token_for_vk(vk).map(key_cap_number).filter(|&n| n >= 0)
}

pub(crate) fn key_cap_number(token: &str) -> i32 {
    let Some(at) = KEY_CAPS.iter().position(|t| *t == token) else {
        return -1;
    };
    let number = KEY_CAP_BASE + at as u32;
    let drawn = ART_KEYS.read().is_ok_and(|keys| keys.contains(&number));
    if drawn { number as i32 } else { -1 }
}

/// direction as the title picks it (tables 0x14619d170 / 0x14619d150, Series 1.0.2.1).
pub(crate) fn icon_number_for(code: u32, a: u8, b: u8) -> i32 {
    let asked = action::asking();
    let number = icon_number_inner(code, a, b, asked.map(|(id, _)| id));
    note_asked_action(code, a, b, number, asked);
    if cfg!(feature = "diagnostics") {
        log_prompt_picture(code, a, b, number);
    }
    number
}

/// The action a picture is asked for ([`action::asking`]): logged, and kept for a key cap made
/// with the keyboard in use, so the cap shows that action's button on a controller.
fn note_asked_action(code: u32, a: u8, b: u8, number: i32, asked: Option<(u32, usize)>) {
    if cfg!(feature = "diagnostics") {
        action::log_asked(code, a, b, number, asked);
    }
    if let Some((id, object)) = asked
        && code >> 16 != 0
        && code & 0xffff == 0x30ff
        && !crate::keyboard_events::pad_first()
        && let Ok(cap) = u32::try_from(number)
        && is_key_cap(cap)
    {
        action::note_cap(cap, id, object);
    }
    if let Some((id, object)) = asked
        && (0x3000..=0x3013).contains(&code)
        && !crate::keyboard_events::pad_first()
    {
        action::note_source(code, a, b, id, object);
    }
}

fn log_prompt_picture(code: u32, a: u8, b: u8, number: i32) {
    static SEEN: pengvin_probe::Mutex<Vec<(u32, u8, u8, i32)>> = pengvin_probe::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    if seen.len() >= 256 || seen.contains(&(code, a, b, number)) {
        return;
    }
    seen.push((code, a, b, number));
    tracing::info!(
        target: "prompts",
        code = format_args!("{code:#x}"),
        a,
        b,
        number,
        in_wheel = crate::keyboard_events::IN_WHEEL.load(std::sync::atomic::Ordering::Relaxed),
        vehicle_wheel = crate::keyboard_events::vehicle_wheel_up(),
        "prompts: a prompt asks its picture"
    );
}

// Choose while the maker still names the action. Picture 18 alone
// also appears on unrelated axes, including aircraft pitch.
fn lift_prompt(code: u32, a: u8, b: u8, action: Option<u32>) -> bool {
    code == 0x3011 && (a | b) & 1 == 0 && action == Some(0x8a81_c00c)
}

// The excavator arm and forklift forks rise on negative Y. Only draw
// these named keys when the active bindings drive the matching halves.
fn lift_keys(keys: (Option<u32>, Option<u32>)) -> bool {
    let (negative, positive) = keys;
    negative.and_then(cap_token_for_vk) == Some("Ctrl")
        && positive.and_then(cap_token_for_vk) == Some("Shift")
}

fn icon_number_inner(code: u32, a: u8, b: u8, action: Option<u32>) -> i32 {
    if !ART_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        return icon_number_for_code(code);
    }
    if lift_prompt(code, a, b, action)
        && lift_keys(crate::keyboard_events::vehicle_stick_keys(code))
    {
        let cap = key_cap_number("<LIFT>");
        if cap >= 0 {
            return cap;
        }
    }
    // The right stick's up / down as a whole (the title's own picture 27, the mouse moved up / down)
    // scrolls lists: the radio menu's tabs (asked as it opens), the phone's messages. Its cap is the
    // scroll wheel, except in a minigame, where the mouse moved is the stick.
    let minigame = crate::keyboard_events::IN_MINIGAME.load(std::sync::atomic::Ordering::Relaxed);
    if code == 0x3013 && (a | b) & 1 == 0 && (crate::keyboard_events::vehicle_wheel_up() || !minigame) {
        let cap = key_cap_number("<WHEELUD>");
        if cap >= 0 {
            return cap;
        }
    }
    let vk = code >> 16;
    if vk != 0 && code & 0xffff == 0x30ff {
        // On a weapon wheel a hat's WEAR STYLE shows the keys that change it (1 / 2). That cap is
        // not remembered against this stand-in: on a controller it would resolve to the menu
        // up / down's pad source (review of #1724).
        if let Some(style) = crate::keyboard_events::wheel_style_prompt_key(vk) {
            return cap_token_for_vk(style).map_or(-1, key_cap_number);
        }
        let vk = if crate::keyboard_events::IN_MAP.load(std::sync::atomic::Ordering::Relaxed) {
            action.and_then(crate::keyboard_events::map_option_key).unwrap_or(vk)
        } else {
            vk
        };
        let cap =
            cap_token_for_vk(crate::keyboard_events::prompt_key(vk)).map_or(-1, key_cap_number);
        if let Ok(cap) = u32::try_from(cap) {
            remember_cap_key(cap, vk);
        }
        return cap;
    }
    if let Some(picture) = title_icon(code, a, b)
        && u32::try_from(picture).is_ok_and(is_live)
    {
        return picture;
    }
    if let Some(picture) = title_icon(code, a, b).and_then(pressed_art) {
        return picture;
    }
    if let Some(cap) = live_key_cap(code, a, b) {
        return cap;
    }
    match code {
        0x3012 | 0x3013 if (a | b) & 1 == 0 && lock_on_cap().is_some() => {
            lock_on_cap().unwrap_or(-1)
        }
        0x3010..=0x3013 if (a | b) & 1 == 0 => [19, 18, 28, 27][(code - 0x3010) as usize],
        0x3000..=0x3013 => match unbound_cap() {
            -1 => title_icon(code, a, b).unwrap_or(-1),
            cap => {
                log_unbound("icon", cap, code, a, b);
                cap
            }
        },
        _ => -1,
    }
}

/// Logs a prompt that fell back to the unbound cap ("?"), once per source, picture and action,
/// while `dev.rico.listen` (or the diagnostics feature) is on. The action and the source's
/// active actions name the binding the prompt is missing.
pub(crate) fn log_unbound(at: &'static str, number: i32, code: u32, a: u8, b: u8) {
    if !crate::settings::settings().rico.listen && !cfg!(feature = "diagnostics") {
        return;
    }
    let asked = action::source_action(code, a, b).or_else(|| action::asking().map(|(id, _)| id));
    let id = asked.unwrap_or(0);
    static SEEN: pengvin_probe::Mutex<Vec<(u32, u8, u8, i32, u32)>> =
        pengvin_probe::Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        if seen.len() >= 512 || seen.contains(&(code, a, b, number, id)) {
            return;
        }
        seen.push((code, a, b, number, id));
    }
    let actions: Vec<String> = crate::keyboard_events::audit_source(code)
        .iter()
        .map(|&(id, vk, own)| match vk {
            Some(vk) => format!("{id:08x}={vk:#x}{}", if own { "!" } else { "" }),
            None => format!("{id:08x}=-"),
        })
        .collect();
    tracing::warn!(
        target: "prompts",
        at,
        code = format_args!("{code:#x}"),
        a,
        b,
        number,
        action = ?asked.map(|id| format!("{id:08x}")),
        actions = %actions.join(" "),
        pad_in_use = crate::keyboard_events::pad_first(),
        "prompts: a prompt is the unbound cap (?); its source's actions name the binding it lacks"
    );
}

pub(crate) fn lock_on_cap() -> Option<i32> {
    if !crate::turn::lock_on_now() {
        return None;
    }
    let vk = crate::keyboard_events::aim_key()?;
    let cap = cap_token_for_vk(vk).map(key_cap_number)?;
    (cap >= 0).then_some(cap)
}

pub(crate) fn unbound_cap() -> i32 {
    key_cap_number("?")
}

pub(crate) fn icon_number_for_code(code: u32) -> i32 {
    let vk = code >> 16;
    let token = if vk != 0 && code & 0xffff == 0x30ff {
        token_for_vk(crate::keyboard_events::real_key(vk))
    } else {
        token_for_pad(code)
    };
    token.and_then(number_for_token).map_or(-1, |n| n as i32)
}

fn drawn(name: &str) -> Option<Vec<Contour>> {
    fn poly(points: &[(i32, i32)]) -> Contour {
        let area: i64 = points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .map(|(a, b)| i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1))
            .sum();
        let mut pts: Vec<(i32, i32)> = points.to_vec();
        if area < 0 {
            pts.reverse();
        }
        let point = |(x, y): (i32, i32)| Point { x, y };
        Contour {
            start: point(pts[0]),
            edges: pts[1..]
                .iter()
                .chain(std::iter::once(&pts[0]))
                .map(|&p| Edge::Line(point(p)))
                .collect(),
        }
    }
    fn hole(points: &[(i32, i32)]) -> Contour {
        let mut c = poly(points);
        let mut pts: Vec<Point> = std::iter::once(c.start)
            .chain(c.edges.iter().map(|e| e.points()[1]))
            .collect();
        pts.pop();
        pts.reverse();
        c.start = pts[0];
        c.edges = pts[1..]
            .iter()
            .chain(std::iter::once(&pts[0]))
            .map(|&p| Edge::Line(p))
            .collect();
        c
    }
    let rect = |x0: i32, y0: i32, x1: i32, y1: i32| poly(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
    let mouse = |pressed: Option<&str>| {
        let mut out = vec![
            rect(400, 250, 880, 1030),
            hole(&[(455, 305), (825, 305), (825, 975), (455, 975)]),
            rect(455, 535, 825, 585),
        ];
        match pressed {
            Some("left") => out.push(rect(455, 305, 668, 535)),
            Some("right") => out.push(rect(612, 305, 825, 535)),
            Some("middle") => out.push(rect(585, 340, 695, 500)),
            _ => out.push(rect(612, 305, 668, 535)),
        }
        out
    };
    let arrow_up = [
        (640, 300),
        (870, 560),
        (720, 560),
        (720, 980),
        (560, 980),
        (560, 560),
        (410, 560),
    ];
    let turn = |points: &[(i32, i32)], quarter: u8| -> Vec<(i32, i32)> {
        points
            .iter()
            .map(|&(x, y)| {
                let (dx, dy) = (x - 640, y - 640);
                let (rx, ry) = match quarter % 4 {
                    0 => (dx, dy),
                    1 => (-dy, dx),
                    2 => (-dx, -dy),
                    _ => (dy, -dx),
                };
                (640 + rx, 640 + ry)
            })
            .collect()
    };
    Some(match name {
        "<LMB>" => mouse(Some("left")),
        "<RMB>" => mouse(Some("right")),
        "<MMB>" => mouse(Some("middle")),
        "<MOUSE>" => mouse(None),
        "<WHEELUP>" | "<WHEELDOWN>" => {
            let mut out = mouse(Some("middle"));
            let up = name == "<WHEELUP>";
            let (tip, base) = if up { (250, 470) } else { (1030, 810) };
            out.push(poly(&[(1000, tip), (1110, base), (890, base)]));
            out.push(rect(
                965,
                if up { base } else { 520 },
                1035,
                if up { 760 } else { base },
            ));
            out
        }
        "<ENTER>" => vec![poly(&[
            (760, 330),
            (850, 330),
            (850, 730),
            (560, 730),
            (560, 820),
            (400, 685),
            (560, 550),
            (560, 640),
            (760, 640),
        ])],
        "<BKSP>" => vec![poly(&[
            (330, 640),
            (540, 470),
            (540, 590),
            (950, 590),
            (950, 690),
            (540, 690),
            (540, 810),
        ])],
        "<SPACE>" => vec![poly(&[
            (330, 560),
            (420, 560),
            (420, 720),
            (860, 720),
            (860, 560),
            (950, 560),
            (950, 810),
            (330, 810),
        ])],
        "<UP>" => vec![poly(&arrow_up)],
        "<RIGHT>" => vec![poly(&turn(&arrow_up, 1))],
        "<DOWN>" => vec![poly(&turn(&arrow_up, 2))],
        "<LEFT>" => vec![poly(&turn(&arrow_up, 3))],
        _ => return None,
    })
}

fn cap() -> Contour {
    let (low, high) = (CAP_MARGIN_TWIPS, CELL_TWIPS - CAP_MARGIN_TWIPS);
    let (near, far) = (low + CAP_RADIUS_TWIPS, high - CAP_RADIUS_TWIPS);
    let point = |x, y| Point { x, y };
    let corner = |cx, cy, x, y| Edge::Curve {
        control: point(cx, cy),
        to: point(x, y),
    };
    Contour {
        start: point(near, low),
        edges: vec![
            Edge::Line(point(far, low)),
            corner(high, low, high, near),
            Edge::Line(point(high, far)),
            corner(high, high, far, high),
            Edge::Line(point(near, high)),
            corner(low, high, low, far),
            Edge::Line(point(low, near)),
            corner(low, low, near, low),
        ],
    }
}

fn label(keys: &[&str], glyphs: &HashMap<char, Glyph>) -> Option<Vec<Contour>> {
    let rows: Vec<String> = if keys.len() == 4 {
        keys.chunks(2).map(<[&str]>::concat).collect()
    } else {
        vec![keys.concat()]
    };
    let mut placed: Vec<Vec<Contour<EmPoint>>> = Vec::new();
    let mut down = 0.0;
    for row in rows {
        let mut contours = Vec::new();
        let mut pen = 0.0;
        for character in row.chars() {
            let glyph = glyphs.get(&character)?;
            let place = |[x, y]: EmPoint| [x + pen, down - y];
            contours.extend(glyph.contours.iter().map(|contour| contour.map(place)));
            pen += glyph.advance_ems;
        }
        placed.push(contours);
        down += ROW_EMS;
    }
    let extent = |contours: &[Contour<EmPoint>], axis: usize| {
        contours
            .iter()
            .flat_map(Contour::points)
            .fold((f64::MAX, f64::MIN), |(low, high), point| {
                (low.min(point[axis]), high.max(point[axis]))
            })
    };
    let widths: Vec<(f64, f64)> = placed.iter().map(|row| extent(row, 0)).collect();
    let heights: Vec<(f64, f64)> = placed.iter().map(|row| extent(row, 1)).collect();
    let widest = widths
        .iter()
        .map(|(low, high)| high - low)
        .fold(0.0, f64::max);
    let tallest_row = heights
        .iter()
        .map(|(low, high)| high - low)
        .fold(0.0, f64::max);
    let (top, bottom) = heights
        .iter()
        .fold((f64::MAX, f64::MIN), |(low, high), &(a, b)| {
            (low.min(a), high.max(b))
        });
    if !(widest > 0.0 && tallest_row > 0.0) {
        return None;
    }
    let room = f64::from(CELL_TWIPS - 2 * LABEL_MARGIN_TWIPS);
    let scale = (room / widest)
        .min(room / (bottom - top))
        .min(TALLEST_ROW_TWIPS / tallest_row);
    let middle = f64::from(CELL_TWIPS) / 2.0;
    let mut contours = Vec::new();
    for (row, (low, high)) in placed.iter().zip(&widths) {
        let twips = |[x, y]: EmPoint| Point {
            x: (middle + (x - (low + high) / 2.0) * scale).round() as i32,
            y: (middle + (y - (top + bottom) / 2.0) * scale).round() as i32,
        };
        contours.extend(row.iter().map(|contour| contour.map(twips)));
    }
    Some(contours)
}

fn icon_number(name: &[u8]) -> Option<u32> {
    let digits = name.get(name.iter().rposition(|&byte| byte == b'_')? + 1..)?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

fn still_shapes(sprite: &Sprite) -> Option<Vec<u16>> {
    let mut placed: Vec<(Depth, u16)> = sprite
        .placements
        .iter()
        .map(|placement| match placement.change {
            Change::Place(character) if placement.frame == 0 => Some((placement.depth, character)),
            Change::Place(_)
            | Change::Mask(_)
            | Change::Replace(_)
            | Change::Modify
            | Change::Remove
            | Change::Unread => None,
        })
        .collect::<Option<_>>()?;
    placed.sort_unstable();
    if placed.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(placed.into_iter().map(|(_, shape)| shape).collect())
}

fn controls(number: u32) -> Option<&'static [PadControl]> {
    ICONS
        .iter()
        .find(|(known, _)| *known == number)
        .map(|(_, controls)| *controls)
}

fn uses(sprites: &[Sprite], timeline: &[Placement]) -> Option<HashMap<u16, u32>> {
    let mut uses = HashMap::new();
    let placements = sprites
        .iter()
        .flat_map(|sprite| &sprite.placements)
        .chain(timeline);
    for placement in placements {
        match placement.change {
            Change::Place(character) | Change::Mask(character) | Change::Replace(character) => {
                *uses.entry(character).or_insert(0) += 1;
            }
            Change::Modify | Change::Remove => {}
            Change::Unread => return None,
        }
    }
    Some(uses)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NotIconMovie,
    Unreadable,
    NothingDrawn,
}

pub(crate) fn key_caps(
    movie: &[u8],
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    let movie = Movie::parse(movie).ok_or(Refusal::NotIconMovie)?;
    let mut numbers = HashSet::new();
    let mut wanted: HashMap<u16, &'static str> = HashMap::new();
    for (sprite, name) in movie.classes().ok_or(Refusal::NotIconMovie)? {
        let Some(number) = icon_number(name).filter(|&n| controls(n).is_some()) else {
            continue;
        };
        if numbers.insert(number)
            && let Some(token) = token_for_number(number)
        {
            wanted.entry(sprite).or_insert(token);
        }
    }
    let has_icon = |button: PadControl| {
        ICONS
            .iter()
            .any(|&(number, controls)| controls == [button] && numbers.contains(&number))
    };
    if numbers.len() < FEWEST_ICONS || !FACE_BUTTONS.into_iter().all(has_icon) {
        return Err(Refusal::NotIconMovie);
    }
    if movie.defines_buttons() {
        return Err(Refusal::Unreadable);
    }
    let sprites = movie.sprites().ok_or(Refusal::Unreadable)?;
    let timeline = movie.timeline().ok_or(Refusal::Unreadable)?;
    let uses = uses(&sprites, &timeline).ok_or(Refusal::Unreadable)?;
    let icons: Vec<(&'static str, Vec<u16>)> = sprites
        .iter()
        .filter_map(|sprite| Some((wanted.remove(&sprite.id)?, still_shapes(sprite)?)))
        .collect();
    if icons.iter().filter(|(_, shapes)| shapes.len() >= 2).count() < FEWEST_ICONS {
        return Err(Refusal::NotIconMovie);
    }
    let definitions = movie.shape_counts();
    let mut asked = HashSet::new();
    let mut glyphs: HashMap<char, Glyph> = HashMap::new();
    for character in icons
        .iter()
        .filter(|(token, _)| !token.starts_with('<'))
        .flat_map(|(token, _)| token.chars())
    {
        if asked.insert(character)
            && let Some(found) = glyph(character)
        {
            glyphs.insert(character, found);
        }
    }
    let mut bodies: Vec<ShapeBody> = Vec::new();
    for (token, shapes) in &icons {
        let [back, front, rest @ ..] = shapes.as_slice() else {
            continue;
        };
        if shapes
            .iter()
            .any(|shape| uses.get(shape) != Some(&1) || definitions.get(shape) != Some(&1))
        {
            continue;
        }
        let keys = vec![*token];
        let contours = match keys.as_slice() {
            [one] if one.starts_with('<') => drawn(one),
            _ if keys.iter().any(|k| k.starts_with('<')) => keys.first().and_then(|k| drawn(k)),
            _ => label(&keys, &glyphs),
        };
        let Some(label) = contours.and_then(|label| gfx::shape(*front, BLACK, &label)) else {
            continue;
        };
        bodies.push(gfx::shape(*back, WHITE, &[cap()]).ok_or(Refusal::Unreadable)?);
        bodies.push(label);
        for &shape in rest {
            bodies.push(gfx::shape(shape, BLACK, &[]).ok_or(Refusal::Unreadable)?);
        }
    }
    if bodies.is_empty() {
        return Err(Refusal::NothingDrawn);
    }
    let drawn = movie.replace_shapes(&bodies).ok_or(Refusal::Unreadable)?;
    Ok(drawn)
}

pub(crate) fn key_caps_with_art(
    movie: &[u8],
    glyph: &dyn Fn(char) -> Option<Glyph>,
    text: &dyn art::TextFonts,
) -> Result<Vec<u8>, Refusal> {
    let classic = key_caps(movie, glyph)?;
    match icon_art(movie, text) {
        Ok(drawn) => {
            tracing::info!(
                bytes = drawn.len(),
                "prompts: key-cap art drawn into the icon movie"
            );
            Ok(drawn)
        }
        Err(why) => {
            tracing::warn!(
                why,
                "prompts: key-cap art not drawn; the classic caps instead"
            );
            Ok(classic)
        }
    }
}

fn icon_art(bytes: &[u8], text: &dyn art::TextFonts) -> Result<Vec<u8>, &'static str> {
    let movie = Movie::parse(bytes).ok_or("not a movie")?;
    let classes = movie.classes().ok_or("no class table")?;
    let sprites = movie.sprites().ok_or("sprites unreadable")?;
    let taken = movie.character_ids();
    let mut next: u16 = 20_000;
    let mut alloc = || -> Result<u16, &'static str> {
        while taken.contains(&next) {
            next = next.checked_add(1).ok_or("ids")?;
        }
        let id = next;
        next = next.checked_add(1).ok_or("ids")?;
        Ok(id)
    };
    let prefix = classes
        .iter()
        .find_map(|(_, name)| {
            let name = std::str::from_utf8(name).ok()?;
            let at = name.rfind("Main_Button_")?;
            Some(name[..at + "Main_Button_".len()].to_owned())
        })
        .ok_or("no icon classes")?;
    let mut shapes = Vec::new();
    let mut draw = |art: &art::Art,
                    label: Option<&str>,
                    alloc: &mut dyn FnMut() -> Result<u16, &'static str>|
     -> Result<Option<Vec<u16>>, &'static str> {
        let Some(layers) = art::render(art, label, text) else {
            return Ok(None);
        };
        let mut ids = Vec::new();
        for (colour, contours) in layers {
            let id = alloc()?;
            shapes.push(gfx::shape(id, colour, &contours).ok_or("a shape could not be written")?);
            ids.push(id);
        }
        Ok(Some(ids))
    };
    let mut replace: HashMap<u16, Vec<u16>> = HashMap::new();
    let mut add: Vec<gfx::NewIcon> = Vec::new();
    let mut wrappers: HashMap<u32, u16> = HashMap::new();
    let mut key_art = Vec::new();
    for (sprite, name) in &classes {
        let Some(number) = icon_number(name) else {
            continue;
        };
        let Some(meant) = meaning(number) else {
            continue;
        };
        let (art, label) = match meant {
            Meaning::Art(name) => (art::find(name).ok_or("art missing")?, None),
            Meaning::Key(token) => art::for_token(token).ok_or("no art for a key")?,
        };
        let ids = draw(art, label, &mut alloc)?.ok_or("a title icon's text has no glyph")?;
        add.push(gfx::NewIcon {
            class: format!("{prefix}{}", KEY_ART_BASE + number),
            sprite: alloc()?,
            shapes: ids,
            live: false,
        });
        key_art.push(number);
        let wrapper = alloc()?;
        wrappers.insert(number, wrapper);
        replace.insert(*sprite, vec![wrapper]);
        let original = sprites.iter().find(|s| s.id == *sprite).and_then(|s| {
            let mut placed: Vec<(u16, u16)> = Vec::new();
            for p in &s.placements {
                match p.change {
                    Change::Place(id) if p.frame == 0 => placed.push((p.depth.0, id)),
                    _ => return None,
                }
            }
            placed.sort_unstable();
            Some(placed.into_iter().map(|(_, id)| id).collect::<Vec<_>>())
        });
        if let Some(original) = original {
            add.push(gfx::NewIcon {
                class: format!("{prefix}{}", CONTROLLER_BASE + number),
                sprite: alloc()?,
                shapes: original,
                live: false,
            });
        }
    }
    if replace.len() < FEWEST_ICONS {
        return Err("too few icons drawn");
    }
    let mut keys = Vec::new();
    let mut missing = Vec::new();
    for (at, token) in KEY_CAPS.iter().enumerate() {
        let number = KEY_CAP_BASE + at as u32;
        let Some((art, label)) = art::for_token(token) else {
            missing.push(*token);
            continue;
        };
        match draw(art, label, &mut alloc)? {
            Some(ids) => {
                // Some lists place the class directly. Give it the same live child
                // as the title's button classes and keep the drawing separate.
                let wrapper = alloc()?;
                wrappers.insert(number, wrapper);
                add.push(gfx::NewIcon {
                    class: format!("{prefix}{number}"),
                    sprite: alloc()?,
                    shapes: vec![wrapper],
                    live: false,
                });
                add.push(gfx::NewIcon {
                    class: format!("{prefix}{}", CAP_ART_BASE + number),
                    sprite: alloc()?,
                    shapes: ids,
                    live: false,
                });
                keys.push(number);
            }
            None => missing.push(*token),
        }
    }
    if !missing.is_empty() {
        tracing::warn!(?missing, "prompts: key caps not drawn (no art or no glyph)");
    }
    let mut sony = Vec::new();
    for number in playstation::PICTURES {
        let has_class = classes
            .iter()
            .any(|(_, name)| icon_number(name) == Some(number));
        let Some(layers) = playstation::art(number, text).filter(|_| has_class) else {
            continue;
        };
        let mut ids = Vec::new();
        for (colour, contours) in layers {
            let id = alloc()?;
            shapes.push(gfx::shape(id, colour, &contours).ok_or("a shape could not be written")?);
            ids.push(id);
        }
        add.push(gfx::NewIcon {
            class: format!("{prefix}{}", PLAYSTATION_BASE + number),
            sprite: alloc()?,
            shapes: ids,
            live: false,
        });
        sony.push(number);
    }
    let mut switch = Vec::new();
    for number in playstation::PICTURES {
        let has_class = classes
            .iter()
            .any(|(_, name)| icon_number(name) == Some(number));
        let Some(layers) = playstation::nintendo_art(number, text).filter(|_| has_class) else {
            continue;
        };
        let mut ids = Vec::new();
        for (colour, contours) in layers {
            let id = alloc()?;
            shapes.push(gfx::shape(id, colour, &contours).ok_or("a shape could not be written")?);
            ids.push(id);
        }
        add.push(gfx::NewIcon {
            class: format!("{prefix}{}", NINTENDO_BASE + number),
            sprite: alloc()?,
            shapes: ids,
            live: false,
        });
        switch.push(number);
    }
    let mut live: Vec<u32> = classes
        .iter()
        .filter_map(|(_, name)| icon_number(name))
        .filter(|&n| n < KEY_CAP_BASE)
        .collect();
    live.extend(&keys);
    live.sort_unstable();
    live.dedup();
    for &number in &live {
        let sprite = match wrappers.get(&number) {
            Some(&sprite) => sprite,
            None => alloc()?,
        };
        add.push(gfx::NewIcon {
            class: format!("{prefix}{}", LIVE_BASE + number),
            sprite,
            shapes: Vec::new(),
            live: true,
        });
    }
    let frames = replace
        .keys()
        .find_map(|&id| movie.sprite_frames(id))
        .unwrap_or(1);
    let drawn = gfx::with_icons(bytes, &shapes, &replace, &add, frames)
        .ok_or("the movie could not be rewritten")?;
    if let Ok(mut held) = ART_KEYS.write() {
        *held = keys;
    }
    if let Ok(mut held) = LIVE_ICONS.write() {
        *held = live;
    }
    if let Ok(mut held) = PLAYSTATION_DRAWN.write() {
        *held = sony;
    }
    if let Ok(mut held) = NINTENDO_DRAWN.write() {
        *held = switch;
    }
    key_art.sort_unstable();
    if let Ok(mut held) = KEY_ART.write() {
        *held = key_art;
    }
    ART_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        title_icons = replace.len(),
        added = add.len(),
        "prompts: icons by meaning, key caps from 100, controller originals from 600"
    );
    Ok(drawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_icons_build_the_drawing_once_without_reentering_the_wrapper() {
        let redrawn = [34, 36];
        for (name, requested, expected) in [
            ("wardrobe left key", 138, 838),
            ("wardrobe right key", 126, 826),
            ("redrawn bumper", 34, 334),
            ("original button", 31, 31),
            ("controller art", 636, 636),
            ("no icon", -1, -1),
        ] {
            let art = drawing(requested, &redrawn);
            assert_eq!(art, expected, "{name}");
            assert_eq!(drawing(art, &redrawn), art, "{name} must be a leaf");
        }
    }

    #[test]
    fn a_vehicle_left_stick_prompt_shows_the_keys_holding_its_axis() {
        let lift = Some(0x8a81_c00c);
        assert!(lift_prompt(0x3011, 0, 0, lift));
        assert!(lift_prompt(0x3011, 2, 0, lift));
        for (code, a, b, action) in [
            (0x3011, 1, 0, lift),
            (0x3011, 0, 1, lift),
            (0x3011, 1, 1, lift),
            (0x3010, 0, 0, lift),
            (0x3013, 0, 0, lift),
            (0x3011, 0, 0, None),
            (0x3011, 0, 0, Some(0x76a2_73f9)),
        ] {
            assert!(!lift_prompt(code, a, b, action), "{code:x} {a} {b} {action:?}");
        }
        // The forklift: Ctrl pushes the stick's Y negative, Shift positive.
        let keys = (Some(0xa2), Some(0xa0));
        assert!(lift_keys(keys));
        assert!(!lift_keys((keys.1, keys.0)), "swapped bindings");
        assert!(!lift_keys((None, keys.1)), "unbound raise");
        assert!(!lift_keys((keys.0, Some(0x46))), "lower rebound to F");
        assert_eq!(vehicle_stick_token(0x3011, None, keys).as_deref(), Some("Shift/Ctrl"));
        assert_eq!(vehicle_stick_token(0x3011, Some(false), keys).as_deref(), Some("Shift"));
        assert_eq!(vehicle_stick_token(0x3011, Some(true), keys).as_deref(), Some("Ctrl"));
        assert_eq!(vehicle_stick_token(0x3011, None, (None, Some(0xa0))), None, "one key alone: as before");
        assert_eq!(vehicle_stick_token(0x3012, None, keys), None, "the right stick: as before");
    }

    #[test]
    fn a_left_stick_prompt_shows_the_movement_keys_not_the_wheel() {
        assert_eq!(movement_key_for_left_stick(0x3011, Some(true), 0x81), Some(0x57), "up: W");
        assert_eq!(movement_key_for_left_stick(0x3011, Some(false), 0x82), Some(0x53), "down: S");
        assert_eq!(movement_key_for_left_stick(0x3010, Some(true), 0x81), Some(0x41), "left: A");
        assert_eq!(movement_key_for_left_stick(0x3010, Some(false), 0x82), Some(0x44), "right: D");
        assert_eq!(movement_key_for_left_stick(0x3011, None, 0x81), None, "no direction: the WASD art");
        assert_eq!(movement_key_for_left_stick(0x3011, Some(true), 0xa0), Some(0xa0), "Shift (forks) stays");
        assert_eq!(movement_key_for_left_stick(0x3013, Some(true), 0x81), Some(0x81), "the right stick's wheel (radio tabs) stays");
    }

    #[test]
    fn a_right_stick_prompt_shows_the_mouse_not_the_numpad() {
        assert!(numpad_on_right_stick(0x3013, 0x65), "Num 5 on the right stick's Y: the mouse");
        assert!(numpad_on_right_stick(0x3012, 0x64));
        assert!(!numpad_on_right_stick(0x3013, 0x21), "PgUp (the radio's track) stays");
        assert!(!numpad_on_right_stick(0x3011, 0x65), "a left-stick prompt keeps its key");
    }

    #[test]
    fn combined_caps_recover_their_own_stick_axis() {
        let cap =
            |name: &str| KEY_CAP_BASE + KEY_CAPS.iter().position(|t| *t == name).unwrap() as u32;
        assert_eq!(axis_pad_picture(cap("<WHEELUD>")), Some(27));
        assert_eq!(axis_pad_picture(cap("<LIFT>")), Some(18));
        for key in ["Shift/Ctrl", "<WHEELUP>", "<WHEELDOWN>", "<MMB>"] {
            assert_eq!(axis_pad_picture(cap(key)), None);
        }
    }

    #[test]
    fn the_control_scheme_page_keeps_pad_pictures_only_while_up() {
        assert_eq!(diagram_picture(16, false), None, "elsewhere: as before");
        assert!(diagram_picture(16, true).is_some(), "L3 on the diagram: the controller's picture");
        assert_eq!(diagram_picture(103, true), None, "a legend's key cap (Esc): kept");
    }
}
