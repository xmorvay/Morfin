//! The gym screens (leg press and its like) read both triggers as analog values on
//! INPUT_SCRIPT_LT / INPUT_SCRIPT_RT: a rep counts once they have stayed at full for a second or
//! so, and the next begins once they are back at rest. A mouse button is all or nothing, and a
//! controller's reps let go slowly, so on the keyboard a typing test drives them: one word typed
//! raises both triggers a letter at a time, the next lowers them, each once the screen's trigger
//! prompt asks that way; a wrong letter takes one step back. The level follows the typed target no faster than [`RISE_S`] up and [`FALL_S`] down.

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Upper-case letters only (a key each); the HUD's panel shows the word.
pub(super) const WORDS: [&str; 24] = [
    "QUADS", "SWOLE", "GAINS", "LEGDAY", "SQUAT", "PUMP", "GLUTES", "FLEX", "SHRED", "WHEY",
    "BEAST", "GRIND", "CALVES", "TRAPS", "BURN", "SWEAT", "THIGHS", "KNEES", "POWER", "HEAVY",
    "BULK", "REPS", "CARDIO", "SPOT",
];

/// The next word is this many places on: coprime with the list's length, so every word comes
/// up before one repeats.
const STRIDE: usize = 7;

/// Seconds the triggers take from rest to full.
const RISE_S: f32 = 0.3;
/// Seconds the triggers take from full to rest: inside the releases that counted.
const FALL_S: f32 = 1.5;

/// Where the test is: the `word`-th word of this screen, `at` letters of it typed, raising the
/// triggers or lowering them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Test {
    word: usize,
    at: usize,
    lowering: bool,
}

impl Test {
    pub(super) const fn new(word: usize) -> Self {
        Self { word, at: 0, lowering: false }
    }

    fn letters(self) -> &'static str {
        WORDS[self.word.wrapping_mul(STRIDE) % WORDS.len()]
    }

    /// The letters still to type.
    pub(super) fn left(self) -> &'static str {
        &self.letters()[self.at..]
    }

    /// The trigger level the typed letters ask for.
    pub(super) fn target(self) -> f32 {
        let done = self.at as f32 / self.letters().len() as f32;
        if self.lowering { 1.0 - done } else { done }
    }

    /// The test after `letter` (upper case) is typed.
    pub(super) fn typed(self, letter: u8) -> Self {
        let letters = self.letters().as_bytes();
        if letters[self.at] != letter {
            return Self { at: self.at.saturating_sub(1), ..self };
        }
        if self.at + 1 == letters.len() {
            return Self { word: self.word.wrapping_add(1), at: 0, lowering: !self.lowering };
        }
        Self { at: self.at + 1, ..self }
    }
}

/// `level` moved toward `target` for `dt` seconds.
pub(super) fn eased(level: f32, target: f32, dt: f32) -> f32 {
    if target > level {
        (level + dt / RISE_S).min(target)
    } else {
        (level - dt / FALL_S).max(target)
    }
}

/// The title's prompts (Series 1.0.2.1): the prompt manager's pointer in the image, in it the
/// active prompts' pointer array and its u16 count, and in a prompt the hash of its main label.
/// A gym screen's trigger prompt says which way the triggers go next, and each machine flips it
/// at its own moment: the leg press reads "Pull" until the triggers have stayed at full long
/// enough for the rep to count, then "Return"; the bench reads "Lower" as soon as the bar is
/// up; the squat shows no trigger prompt while the bar is walked out of the rack, then "Lower",
/// then "Lift" at the bottom. The other prompts change too (the bench's and the squat's "Get
/// Up" or "Release" become "Rerack" once the bar is off the rack). So a done word takes no
/// letter until the trigger prompt asks the way the next word goes.
const PROMPT_MANAGER: usize = 0x9e2_5800;
const ACTIVE_PROMPTS: (usize, usize) = (0x118, 0x120);
const PROMPT_LABEL_HASH: usize = 0xb50 + 0x10;

/// The trigger prompts' labels, by hash: "Pull" (leg press), "Lift" (bench and squat), "Push"
/// (chest fly). Only machines that fail a quick release: the dip station's and the pull-up bar's
/// "Lift" / "Lower" (0x0031_645f / 0xd21a_514c, the same on both) are left out, as their reps
/// count with the mouse's all-or-nothing clicks and a typed word only slows them.
const RAISE_LABELS: [u32; 3] = [0x9d78_f1a8, 0x6335_312a, 0x8d6b_6e6e];
/// "Return" (leg press, chest fly), "Lower" (bench and squat).
const LOWER_LABELS: [u32; 2] = [0x8b54_8ac6, 0x82d7_ad42];
/// "Put Down": the dumbbells (curls, shoulder press). They count each arm on its own, with a
/// trigger prompt per arm, so one arm gets a rep ahead and the two ask different ways; and the
/// mouse's clicks count there. No test with it on screen.
const PUT_DOWN: u32 = 0x10d3_78cc;

/// Which way a screen's trigger prompt asks the triggers to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Raise,
    Lower,
}

/// The way the trigger prompt among `labels` asks, or `None` with no trigger prompt known to
/// this test, one asking both ways, or the dumbbells' "Put Down".
pub(super) fn ask(labels: &[u32]) -> Option<Ask> {
    if labels.contains(&PUT_DOWN) {
        return None;
    }
    let raise = labels.iter().any(|l| RAISE_LABELS.contains(l));
    let lower = labels.iter().any(|l| LOWER_LABELS.contains(l));
    match (raise, lower) {
        (true, false) => Some(Ask::Raise),
        (false, true) => Some(Ask::Lower),
        _ => None,
    }
}


/// The label hashes of the title's active prompts, or `None` while they cannot be read.
pub(super) fn read_labels(base: usize) -> Option<Vec<u32>> {
    fn word<const N: usize>(at: usize) -> Option<[u8; N]> {
        let mut bytes = [0u8; N];
        (at > 0x1_0000 && pengvin_linux::fault::read(at, &mut bytes)).then_some(bytes)
    }
    let pointer = |at: usize| word::<8>(at).map(usize::from_le_bytes).filter(|&p| p != 0);
    let manager = pointer(base + PROMPT_MANAGER)?;
    let prompts = pointer(manager + ACTIVE_PROMPTS.0)?;
    let count = usize::from(u16::from_le_bytes(word::<2>(manager + ACTIVE_PROMPTS.1)?)).min(64);
    (0..count)
        .map(|i| word::<4>(pointer(prompts + 8 * i)? + PROMPT_LABEL_HASH).map(u32::from_le_bytes))
        .collect()
}

struct Live {
    test: Test,
    level: f32,
    eased_at: Option<Instant>,
    /// Physical virtual keys held down: layout changes must not strand a letter.
    down: [u64; 4],
    /// A word is done and no letter is taken: until the trigger prompt asks the other way.
    waiting: bool,
}

impl Live {
    const fn new(word: usize) -> Self {
        Self { test: Test::new(word), level: 0.0, eased_at: None, down: [0; 4], waiting: false }
    }

    /// The way the current word goes.
    fn way(&self) -> Ask {
        if self.test.lowering { Ask::Lower } else { Ask::Raise }
    }
}

/// The screen's prompt labels at this look: a done word's wait is over once the trigger prompt
/// asks the way the next word goes (the other way from the done word's).
pub(super) fn labels(seen: &[u32]) {
    let mut live = LIVE.lock().unwrap_or_else(|p| p.into_inner());
    if live.waiting && ask(seen) == Some(live.way()) {
        live.waiting = false;
        tracing::info!(target: "keyboard_events", lowering = live.test.lowering, "typing test: the title's prompt says the next word can be typed");
    }
}

/// Whether the test is on, given whether it was on and the prompts' labels this look (`None`:
/// not read, or no trigger screen): it comes on only with a trigger prompt it knows, and stays
/// on while the labels can be read.
pub(super) fn stays_on(was_on: bool, seen: Option<&[u32]>) -> bool {
    seen.is_some_and(|seen| was_on || ask(seen).is_some())
}

static ON: AtomicBool = AtomicBool::new(false);
static LIVE: Mutex<Live> = Mutex::new(Live::new(0));

/// A screen that reads both script triggers is up, by its actions. They are on before the
/// workout begins, so the test comes on with the screen's trigger prompt drawn; from then it
/// stays on while the actions do, about 5 s past the workout's end.
static SCREEN: AtomicBool = AtomicBool::new(false);
/// When the title last asked for a trigger's prompt picture on such a screen, in the caller's
/// milliseconds (0: never). It asks when the picture changes, not every frame: a hold at full
/// goes without an ask, so the asks turn the test on and never off.
static PROMPT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// A prompt asked for within this long counts as drawn.
const PROMPT_HOLD_MS: u64 = 500;

pub(crate) fn screen() -> bool {
    SCREEN.load(Ordering::Relaxed)
}

pub(super) fn set_screen(up: bool) {
    SCREEN.store(up, Ordering::Relaxed);
}

/// The title asked for a trigger's prompt picture, at `now_ms`.
pub(super) fn note_prompt(now_ms: u64) {
    PROMPT_MS.store(now_ms, Ordering::Relaxed);
}

/// Whether the trigger prompt last asked at `asked_ms` is still drawn at `now_ms`.
pub(super) fn prompt_drawn(now_ms: u64, asked_ms: u64) -> bool {
    asked_ms != 0 && now_ms.saturating_sub(asked_ms) <= PROMPT_HOLD_MS
}

/// Whether the screen's trigger prompt is drawn now.
pub(super) fn prompt_up(now_ms: u64) -> bool {
    prompt_drawn(now_ms, PROMPT_MS.load(Ordering::Relaxed))
}

pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// A gym screen came up or went: the test starts from rest at a word picked by `seed`.
pub(super) fn set_on(on: bool, seed: usize) {
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let mut live = LIVE.lock().unwrap_or_else(|p| p.into_inner());
    *live = Live::new(seed);
    tracing::info!(target: "keyboard_events", on, word = live.test.left(), "typing test: a screen that reads both script triggers");
}

/// A key event while the test may be on. Whether the test took it: a letter's press is typed,
/// and neither RICO's bindings nor the title's own keys see it.
pub(super) fn key(kind: u32, key: u32) -> bool {
    key_with(kind, key, pengvin_win32::window::key_letter)
}

fn key_with(kind: u32, key: u32, letter: impl FnOnce(u8) -> Option<u8>) -> bool {
    let Ok(key) = u8::try_from(key) else { return false; };
    LIVE.lock().unwrap_or_else(|p| p.into_inner()).key(kind, key, on(), letter)
}

impl Live {
    fn key(&mut self, kind: u32, key: u8, on: bool, letter: impl FnOnce(u8) -> Option<u8>) -> bool {
        let slot = usize::from(key / 64);
        let bit = 1u64 << (key % 64);
        match kind {
            7 if on => {
                if self.down[slot] & bit != 0 {
                    return true;
                }
                let Some(letter) = letter(key) else { return false; };
                self.down[slot] |= bit;
                if !self.waiting {
                    let before = self.test;
                    self.test = before.typed(letter);
                    self.waiting = self.test.word != before.word;
                    tracing::info!(target: "keyboard_events", letter = %(letter as char), right = self.test.at > before.at || self.test.word != before.word, left = self.test.left(), target = self.test.target(), level = self.level, "typing test: a letter typed");
                }
                true
            }
            11 => {
                self.down[slot] &= !bit;
                false
            }
            _ => false,
        }
    }
}

/// The level both triggers are at now.
pub(super) fn level() -> f32 {
    level_at(Instant::now())
}

fn level_at(now: Instant) -> f32 {
    if !on() {
        return 0.0;
    }
    let mut live = LIVE.lock().unwrap_or_else(|p| p.into_inner());
    let dt = live.eased_at.map_or(0.0, |was| now.duration_since(was).as_secs_f32().min(0.1));
    live.level = eased(live.level, live.test.target(), dt);
    live.eased_at = Some(now);
    live.level
}

/// The level the triggers were last given at, for a log.
pub(super) fn last_level() -> f32 {
    LIVE.lock().unwrap_or_else(|p| p.into_inner()).level
}

/// What a panel on screen shows of the test: the word, how many of its letters are typed,
/// whether typing it lowers the triggers, and whether no letter is taken yet (the hold at full,
/// the rest: until the title's prompt changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub word: &'static str,
    pub typed: usize,
    pub lowering: bool,
    pub waiting: bool,
}

/// The test as a panel shows it, while it is on.
pub fn view() -> Option<View> {
    on().then(|| {
        let live = LIVE.lock().unwrap_or_else(|p| p.into_inner());
        View {
            word: live.test.letters(),
            typed: live.test.at,
            lowering: live.test.lowering,
            waiting: live.waiting,
        }
    })
}

/// The letters still to type, while the test is on.
pub(crate) fn left() -> Option<&'static str> {
    on().then(|| LIVE.lock().unwrap_or_else(|p| p.into_inner()).test.left())
}

#[cfg(test)]
mod tests {
    use super::*;

    // These state-machine tests supply letters without opening a desktop connection.
    fn key(kind: u32, key: u32) -> bool {
        key_with(kind, key, |vk| vk.is_ascii_uppercase().then_some(vk))
    }

    #[test]
    fn typing_uses_layout_letters_and_tracks_repeats_by_physical_key() {
        let mut live = Live::new(0); // QUADS
        assert!(live.key(7, b'A', true, |_| Some(b'Q'))); // French AZERTY
        assert_eq!(live.test.left(), "UADS");
        assert!(live.key(7, b'A', true, |_| panic!("repeat must not translate again")));
        assert_eq!(live.test.left(), "UADS");
        assert!(!live.key(11, b'A', true, |_| panic!("release must not translate")));
        assert!(live.key(7, b'A', true, |_| Some(b'A'))); // Layout switched while held
        assert_eq!(live.test.left(), "QUADS", "a wrong letter still steps back");
        assert!(!live.key(7, b'Q', true, |_| None));
        assert_eq!(live.test.left(), "QUADS", "nonletters do not use the QWERTY label");

        live.test = Test::new(11); // PUMP
        for (physical, letter) in [(b'P', b'P'), (b'U', b'U'), (0xBA, b'M'), (b'P', b'P')] {
            assert!(live.key(7, physical, true, |_| Some(letter)));
            live.key(11, physical, true, |_| None);
        }
        assert!(live.waiting && live.test.lowering, "AZERTY M completes the word");
    }

    fn type_all(mut test: Test, letters: &str) -> Test {
        for letter in letters.bytes() {
            test = test.typed(letter);
        }
        test
    }

    #[test]
    fn the_trigger_prompt_is_drawn_while_the_title_keeps_asking_for_it() {
        assert!(!prompt_drawn(1000, 0), "never asked");
        assert!(prompt_drawn(1000, 1000) && prompt_drawn(1500, 1000), "asked this frame, or half a second ago");
        assert!(!prompt_drawn(1501, 1000), "asked too long ago to start the test on");
    }

    #[test]
    fn a_word_raises_the_triggers_a_letter_at_a_time_and_the_next_lowers_them() {
        let start = Test::new(3);
        let word = start.left();
        assert_eq!(start.target(), 0.0);
        let half = type_all(start, &word[..2]);
        assert_eq!(half.left(), &word[2..]);
        assert!((half.target() - 2.0 / word.len() as f32).abs() < 1e-6);
        let raised = type_all(start, word);
        assert_eq!(raised.target(), 1.0, "the whole word: full, and the next word lowers");
        let lower = raised.left();
        assert_ne!(lower, word);
        let one = raised.typed(lower.as_bytes()[0]);
        assert!((one.target() - (1.0 - 1.0 / lower.len() as f32)).abs() < 1e-6);
        assert_eq!(type_all(raised, lower).target(), 0.0);
    }

    #[test]
    fn a_wrong_letter_takes_one_step_back() {
        let start = Test::new(0);
        let word = start.left();
        let wrong = if word.as_bytes()[2] == b'Z' { b'Y' } else { b'Z' };
        let two = type_all(start, &word[..2]);
        assert_eq!(two.typed(wrong).left(), &word[1..]);
        assert_eq!(start.typed(wrong), start, "none typed: nothing to take back");
    }

    // Labels logged on the gym screens: the trigger prompts' ways, and the others.
    const PULL: u32 = 0x9d78_f1a8;
    const RETURN: u32 = 0x8b54_8ac6;
    const LIFT: u32 = 0x6335_312a;
    const LOWER: u32 = 0x82d7_ad42;
    const GET_UP: u32 = 0xb196_80d1;
    const RERACK: u32 = 0xf29e_3959;
    const RELEASE: u32 = 0x72e8_7200;

    #[test]
    fn the_trigger_prompt_says_which_way_the_triggers_go() {
        assert_eq!(ask(&[0, 0, PULL, GET_UP]), Some(Ask::Raise), "leg press at rest");
        assert_eq!(ask(&[0, 0, RETURN, GET_UP]), Some(Ask::Lower), "leg press, the rep counted");
        assert_eq!(ask(&[0, 0, LIFT, RERACK]), Some(Ask::Raise), "bench or squat, bar off the rack");
        assert_eq!(ask(&[0, 0, LOWER, RERACK]), Some(Ask::Lower));
        assert_eq!(ask(&[0, 0, 0x8d6b_6e6e, GET_UP]), Some(Ask::Raise), "chest fly: Push");
        assert_eq!(ask(&[0, 0, LIFT, RELEASE]), Some(Ask::Raise), "the barbell");
        assert_eq!(ask(&[0, 0, RERACK]), None, "the squat's walk-out: no trigger prompt");
        assert_eq!(ask(&[0, 0]), None, "no prompt with a label (the curls' are not read)");
        assert_eq!(ask(&[0, 0, 0x1234_5678, RELEASE]), None, "a machine the test has not met");
        assert_eq!(ask(&[LIFT, LOWER]), None, "both ways at once");
    }

    #[test]
    fn machines_whose_reps_count_with_clicks_ask_nothing() {
        // Logged 2026-12-16: the pull-up bar's labels are the dip station's.
        assert_eq!(ask(&[0, 0, 0x0031_645f, RELEASE]), None, "dips or pull-ups: Lift");
        assert_eq!(ask(&[0, 0, 0xd21a_514c, RELEASE]), None, "dips or pull-ups: Lower");
        // The shoulder press: a prompt per arm and Put Down, both arms asking the same way...
        assert_eq!(ask(&[0, 0, 0x23c5_272b, LIFT, PUT_DOWN]), None);
        assert_eq!(ask(&[0, 0, 0x39fb_fe70, LOWER, PUT_DOWN]), None);
        // ...or, one arm a rep ahead, different ways.
        assert_eq!(ask(&[0, 0, 0x23c5_272b, LOWER, PUT_DOWN]), None);
        assert!(!stays_on(false, Some(&[0, 0, 0x23c5_272b, LIFT, PUT_DOWN])));
        assert!(!stays_on(false, Some(&[0, 0, 0x0031_645f, RELEASE])));
    }

    #[test]
    fn the_test_comes_on_only_with_a_trigger_prompt_it_knows() {
        assert!(stays_on(false, Some(&[0, 0, PULL, GET_UP])));
        assert!(!stays_on(false, Some(&[0, 0])), "the curls: the mouse stays the input");
        assert!(!stays_on(false, Some(&[0, 0, 0x1234_5678, RELEASE])), "a machine not met");
        assert!(stays_on(true, Some(&[0, 0, RERACK])), "on: the walk-out keeps it");
        assert!(!stays_on(true, None), "the labels cannot be read");
        assert!(!stays_on(false, None));
    }

    #[test]
    fn every_word_comes_up_before_one_repeats() {
        let mut seen: Vec<&str> = (0..WORDS.len()).map(|n| Test::new(n).left()).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), WORDS.len());
    }

    #[test]
    fn words_are_capital_letters() {
        for word in WORDS {
            assert!(word.len() >= 2, "{word}");
            assert!(word.bytes().all(|b| b.is_ascii_uppercase()), "{word}");
        }
    }

    #[test]
    fn the_level_falls_no_faster_than_a_release_that_counted() {
        // Full to rest in steps of a 60 Hz poll: 1.2 s at the least (the quickest release that
        // counted on a controller), however fast the word was typed.
        let (mut level, mut steps) = (1.0f32, 0);
        while level > 0.0 {
            level = eased(level, 0.0, 1.0 / 60.0);
            steps += 1;
        }
        assert!((72..=95).contains(&steps), "{steps} polls");
        assert_eq!(eased(0.2, 0.5, 10.0), 0.5, "never past the target");
        assert_eq!(eased(0.9, 0.5, 10.0), 0.5);
        assert!(eased(0.0, 1.0, 0.1) > 1.0 - eased(1.0, 0.0, 0.1), "up is quicker than down");
    }

    fn type_word(word: &str) {
        for letter in word.bytes() {
            assert!(key(7, u32::from(letter)));
            key(11, u32::from(letter));
        }
    }

    /// The one test that turns the shared test on.
    #[test]
    fn a_letter_is_taken_only_while_the_test_is_on_and_a_held_one_types_once() {
        assert!(!key(7, 0x51), "off: the key is the title's");
        set_on(true, 0);
        let at_rest = [0, 0, PULL, GET_UP];
        labels(&at_rest);
        let word = left().expect("on");
        let first = u32::from(word.as_bytes()[0]);
        assert!(key(7, first), "taken: no binding sees it");
        assert_eq!(left(), Some(&word[1..]));
        assert!(key(7, first), "its repeat is taken too");
        assert_eq!(left(), Some(&word[1..]), "and types nothing");
        assert_eq!(view(), Some(View { word, typed: 1, lowering: false, waiting: false }));
        assert!(!key(11, first), "the release goes on");
        assert!(!key(7, 0x20), "Space is not a letter: the extra effort still works");
        assert!(!key(7, 0x1b), "nor is Esc: the screen can be left");
        let start = Instant::now();
        level_at(start);
        assert!(level_at(start + std::time::Duration::from_millis(20)) > 0.0, "the first letter raises the triggers");
        // The rest of the word: full, and no letter is taken through the hold.
        for letter in word.bytes().skip(1) {
            assert!(key(7, u32::from(letter)));
            key(11, u32::from(letter));
        }
        let lower = left().expect("on");
        assert_ne!(lower, word);
        assert!(view().expect("on").waiting, "the hold at full");
        let next = u32::from(lower.as_bytes()[0]);
        assert!(key(7, next), "taken from the title all the same");
        assert_eq!(left(), Some(lower), "but not typed");
        key(11, next);
        // The prompt still reads "Pull", then "Return": the rep counted.
        labels(&at_rest);
        assert!(view().expect("on").waiting, "the rep has not counted");
        labels(&[0, 0, RETURN, GET_UP]);
        assert!(!view().expect("on").waiting);
        type_word(lower);
        assert_ne!(left(), Some(lower), "the lowering word was typed");
        // The next rep's word waits for the prompt to read "Pull" again.
        labels(&[0, 0, RETURN, GET_UP]);
        assert!(view().expect("on").waiting);
        labels(&at_rest);
        assert!(!view().expect("on").waiting);
        set_on(false, 0);
        assert_eq!(level(), 0.0);

        // The squat: its other prompt changes once the bar is off the rack ("Release" becomes
        // "Rerack"), the walk-out shows no trigger prompt, and the triggers go down first.
        set_on(true, 1);
        labels(&[0, 0, LIFT, RELEASE]);
        let unrack = left().expect("on");
        type_word(unrack);
        labels(&[0, 0, RERACK]);
        assert!(view().expect("on").waiting, "the walk-out: the triggers stay up");
        labels(&[0, 0, LOWER, RERACK]);
        let view_down = view().expect("on");
        assert!(!view_down.waiting && view_down.lowering, "squat down: the next word lowers");
        type_word(view_down.word);
        labels(&[0, 0, LOWER, RERACK]);
        assert!(view().expect("on").waiting, "still on the way down");
        labels(&[0, 0, LIFT, RERACK]);
        let view_up = view().expect("on");
        assert!(!view_up.waiting && !view_up.lowering, "at the bottom: the next word raises (the rep)");
        type_word(view_up.word);
        labels(&[0, 0, LOWER, RERACK]);
        assert!(view().expect("on").lowering && !view().expect("on").waiting, "the rep counted at the top");
        set_on(false, 0);

        // A "Lower" prompt as the test comes on (mid-set) does not raise the triggers untyped:
        // the first word raises.
        set_on(true, 3);
        labels(&[0, 0, LOWER, RERACK]);
        assert!(!view().expect("on").lowering);
        set_on(false, 0);
        assert_eq!(level(), 0.0);
        assert_eq!(left(), None);
        assert_eq!(view(), None);
        assert!(!key(7, first));
    }
}
