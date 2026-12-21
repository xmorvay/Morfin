//! Which screen the player is on, from the title's own state in one look per poll: every active
//! action, the labels of the title's active prompts ([`typing::read_labels`]) and its table
//! of the prompts on screen ([`screen_prompts`]). The screens are rows of [`RULES`]: the first row
//! whose conditions all hold names the screen.
//!
//! Step 1 of #2675: this only logs. [`Watch::poll`] runs in the menu watch next to the rules that
//! drive input now and logs each change of screen with what was seen, and each time its screen and
//! theirs ([`Legacy`]) disagree. Nothing reads [`Screen`] yet.

use super::{
    ACTION_ARRAY, ACTION_COUNT, CELLPHONE_ZOOM, HOTWIRE_ACTION, MAP_ACCEPT_ACTION, MAP_MOVE_ACTION,
    MENU_ACTIONS, MOVE_LR, MOVE_UD, PLAY_ACTION, RADIAL_SLOT_NEXT, RADIAL_SLOT_PREV,
    SCRIPT_TRIGGERS, SELECT_NEXT_WHEEL, VEH_ACCEL_ACTION, WEAPON_WHEEL_TAB, action_active, joaat,
    read, read32, screen_prompts, source_actions, typing,
};

/// The pad sources whose active actions are logged, by group: the right stick (X, Y), the left
/// stick (X, Y), the triggers (left, right).
const SOURCE_GROUPS: [(&str, [u32; 2]); 3] = [
    ("right stick", [0x3012, 0x3013]),
    ("left stick", [0x3010, 0x3011]),
    ("triggers", [0x3009, 0x300c]),
];
/// The camera's look: on the right stick in play.
const LOOK: [u32; 2] = [joaat("INPUT_LOOK_LR"), joaat("INPUT_LOOK_UD")];

/// The ids of the active actions on `codes`, sorted.
fn source_active(base: usize, codes: [u32; 2]) -> Vec<u32> {
    let mut ids: Vec<u32> = codes
        .into_iter()
        .flat_map(|code| source_actions(base, code))
        .filter(|&(_, action)| action_active(action))
        .map(|(id, _)| id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

// The right menu axes and look also coexist while taking a seat and on the way to
// the map. The shop directions on the other stick arrive with the rotate prompt.
fn preview_sticks(left: &[u32], right: &[u32]) -> bool {
    [joaat("INPUT_SHOP_MENU_STICK_LEFT"), joaat("INPUT_SHOP_MENU_STICK_RIGHT")]
        .iter().all(|id| left.contains(id))
        && right.len() == 4
        && [joaat("INPUT_GAME_MENU_RIGHT_AXIS_X"), joaat("INPUT_GAME_MENU_RIGHT_AXIS_Y"), LOOK[0], LOOK[1]]
            .iter().all(|id| right.contains(id))
}

pub(super) fn shop_preview(base: usize) -> bool {
    let right = source_active(base, [0x3012, 0x3013]);
    right.len() == 4 && preview_sticks(&source_active(base, [0x3010, 0x3011]), &right)
}

/// The rule on trial (#2675): the mouse drives the right stick when the camera's look is off it
/// and another of its actions is on. `active` is the right stick's active actions, sorted.
fn mouse_on_right_stick(active: &[u32]) -> bool {
    !active.iter().any(|id| LOOK.contains(id)) && !active.is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Screen {
    /// None of the rows: no play, no menu (a cutscene, a load, a screen no row names yet).
    Unknown,
    OnFoot,
    Vehicle,
    /// The pause menu, wAInk, a shop: the menus' navigation on and play off.
    Menu,
    Map,
    /// Photo mode: a menu whose camera moves on the left stick.
    PhotoMode,
    /// The weapon, item, emote or radio wheel.
    Wheel,
    Phone,
    Hotwire,
    /// A screen that reads the right stick's angle (a lockpick). Named only by the rules that
    /// drive input now (picture 26): no row has its labels yet.
    Rotate,
    /// A gym screen (the leg press and its like).
    Gym,
}

/// One condition of a row of [`RULES`].
enum Cond {
    /// The action is active.
    On(u32),
    /// The action is not active.
    Off(u32),
    /// One of the actions is active.
    Any(&'static [u32]),
    /// All the actions are active.
    All(&'static [u32]),
    /// One of the active prompts has one of these main labels.
    Label(&'static [u32]),
}

const WHEEL_ACTIONS: [u32; 4] = [
    RADIAL_SLOT_NEXT,
    RADIAL_SLOT_PREV,
    SELECT_NEXT_WHEEL,
    WEAPON_WHEEL_TAB,
];
const MAP_ACTIONS: [u32; 2] = [MAP_MOVE_ACTION, MAP_ACCEPT_ACTION];
const FREE_MOVE_ACTIONS: [u32; 2] = [MOVE_LR, MOVE_UD];
/// The gym screens' trigger prompt: "Pull", then "Return" while the rep counts (run
/// 20261214-041542). Their "Get Up" is left out: it is not only the gym's.
const GYM_LABELS: [u32; 2] = [0x9d78_f1a8, 0x8b54_8ac6];

/// The screens, first match wins. A wheel before the menus: its slot actions are on only while
/// one is up, and the menu rule alone would take it whenever play goes off under it.
const RULES: &[(Screen, &[Cond])] = &[
    (Screen::Wheel, &[Cond::Any(&WHEEL_ACTIONS)]),
    (
        Screen::PhotoMode,
        &[
            Cond::Off(PLAY_ACTION),
            Cond::Any(&MENU_ACTIONS),
            Cond::Any(&FREE_MOVE_ACTIONS),
        ],
    ),
    (
        Screen::Map,
        &[
            Cond::Off(PLAY_ACTION),
            Cond::Any(&MENU_ACTIONS),
            Cond::Any(&MAP_ACTIONS),
        ],
    ),
    (
        Screen::Menu,
        &[Cond::Off(PLAY_ACTION), Cond::Any(&MENU_ACTIONS)],
    ),
    (Screen::Phone, &[Cond::On(CELLPHONE_ZOOM)]),
    (Screen::Hotwire, &[Cond::On(HOTWIRE_ACTION)]),
    (Screen::Gym, &[Cond::Label(&GYM_LABELS)]),
    (
        Screen::Gym,
        &[Cond::Off(PLAY_ACTION), Cond::All(&SCRIPT_TRIGGERS)],
    ),
    (Screen::Vehicle, &[Cond::On(VEH_ACCEL_ACTION)]),
    (Screen::OnFoot, &[Cond::On(PLAY_ACTION)]),
];

/// What the title shows in one look.
#[derive(Default)]
pub(super) struct Snapshot {
    /// The ids of the active actions, sorted.
    active: Vec<u32>,
    /// The main labels of the active prompts, in their order; `None` when they cannot be read.
    labels: Option<Vec<u32>>,
    /// The prompts on screen as the title's table has them: (the number shown, the action,
    /// usable); `None` when the table does not read as one.
    prompts: Option<Vec<(u32, u32, bool)>>,
}

impl Snapshot {
    fn read(base: usize) -> Self {
        let count = (read32(base + ACTION_COUNT) as usize).min(0x4000);
        let array = read(base + ACTION_ARRAY);
        let mut active: Vec<u32> = if array == 0 {
            Vec::new()
        } else {
            (0..count)
                .map(|i| array + i * 0x160)
                .filter(|&a| read32(a + 0x158) & 2 != 0)
                .map(|a| read32(a + 0x128))
                .collect()
        };
        active.sort_unstable();
        active.dedup();
        Self {
            active,
            labels: typing::read_labels(base),
            prompts: screen_prompts(),
        }
    }

    fn on(&self, id: u32) -> bool {
        self.active.binary_search(&id).is_ok()
    }

    fn holds(&self, cond: &Cond) -> bool {
        match *cond {
            Cond::On(id) => self.on(id),
            Cond::Off(id) => !self.on(id),
            Cond::Any(ids) => ids.iter().any(|&id| self.on(id)),
            Cond::All(ids) => ids.iter().all(|&id| self.on(id)),
            Cond::Label(hashes) => self
                .labels
                .as_ref()
                .is_some_and(|l| l.iter().any(|h| hashes.contains(h))),
        }
    }
}

fn classify(seen: &Snapshot) -> Screen {
    RULES
        .iter()
        .find(|(_, conds)| conds.iter().all(|c| seen.holds(c)))
        .map_or(Screen::Unknown, |&(screen, _)| screen)
}

/// Polls a new screen must be seen in a row before it is taken (the menu watch polls every
/// 16-50 ms): actions come on a frame or two apart as a screen opens.
const SETTLE_POLLS: u8 = 2;

/// The screen taken, and the one seen lately that differs from it.
#[derive(Clone, Copy, Debug)]
struct Settled {
    shown: Screen,
    next: Screen,
    polls: u8,
}

impl Settled {
    const fn new() -> Self {
        Self {
            shown: Screen::Unknown,
            next: Screen::Unknown,
            polls: 0,
        }
    }

    /// One poll that saw `seen`. Whether the screen taken changed.
    fn step(&mut self, seen: Screen) -> bool {
        if seen == self.shown {
            self.polls = 0;
            return false;
        }
        if seen == self.next {
            self.polls = self.polls.saturating_add(1);
        } else {
            (self.next, self.polls) = (seen, 1);
        }
        if self.polls < SETTLE_POLLS {
            return false;
        }
        (self.shown, self.polls) = (seen, 0);
        true
    }
}

/// What the rules that drive input now decided in the same poll ([`super::watch_menus`]).
#[allow(clippy::struct_excessive_bools)]
pub(super) struct Legacy {
    pub(super) menu: bool,
    pub(super) map: bool,
    pub(super) free_move: bool,
    pub(super) wheel: bool,
    pub(super) phone: bool,
    pub(super) hotwire: bool,
    pub(super) rotate: bool,
    pub(super) gym: bool,
    pub(super) vehicle: bool,
    pub(super) walking: bool,
}

impl Legacy {
    fn screen(&self) -> Screen {
        match self {
            Self {
                menu: true,
                free_move: true,
                ..
            } => Screen::PhotoMode,
            Self {
                menu: true,
                map: true,
                ..
            } => Screen::Map,
            Self { menu: true, .. } => Screen::Menu,
            Self { wheel: true, .. } => Screen::Wheel,
            Self { phone: true, .. } => Screen::Phone,
            Self { hotwire: true, .. } => Screen::Hotwire,
            Self { rotate: true, .. } => Screen::Rotate,
            Self { gym: true, .. } => Screen::Gym,
            Self { vehicle: true, .. } => Screen::Vehicle,
            Self { walking: true, .. } => Screen::OnFoot,
            _ => Screen::Unknown,
        }
    }
}

/// Lines a run logs for disagreements, at most.
const DISAGREE_LINES: u32 = 400;
/// Actions listed per line as come on or gone off, at most.
const ACTIONS_LISTED: usize = 32;

/// The menu watch's screen detector, kept between its polls.
pub(super) struct Watch {
    settled: Settled,
    /// The active actions when the screen taken last changed.
    active_then: Vec<u32>,
    /// The labels at the last poll (listen only).
    labels_then: Option<Vec<u32>>,
    /// Polls in a row the two screens have differed, and the pair.
    apart: (u32, Screen, Screen),
    lines: u32,
    /// Each of [`SOURCE_GROUPS`]' active actions at the last poll.
    sources: [Vec<u32>; SOURCE_GROUPS.len()],
    source_lines: u32,
}

/// Lines a run logs for changes of a source's active actions, at most.
const SOURCE_LINES: u32 = 5000;

fn hex(ids: &[u32]) -> String {
    let mut out: Vec<String> = ids
        .iter()
        .take(ACTIONS_LISTED)
        .map(|id| format!("{id:08x}"))
        .collect();
    if ids.len() > ACTIONS_LISTED {
        out.push(format!("+{}", ids.len() - ACTIONS_LISTED));
    }
    out.join(" ")
}

/// The items of `a` not in `b`, both sorted.
fn missing(a: &[u32], b: &[u32]) -> Vec<u32> {
    a.iter()
        .copied()
        .filter(|x| b.binary_search(x).is_err())
        .collect()
}

fn prompts_text(prompts: Option<&Vec<(u32, u32, bool)>>) -> String {
    prompts.map_or_else(
        || "unread".into(),
        |p| {
            p.iter()
                .map(|&(cap, action, usable)| {
                    format!("{action:08x}/{cap}{}", if usable { "" } else { "/grey" })
                })
                .collect::<Vec<_>>()
                .join(" ")
        },
    )
}

impl Watch {
    pub(super) const fn new() -> Self {
        Self {
            settled: Settled::new(),
            active_then: Vec::new(),
            labels_then: None,
            apart: (0, Screen::Unknown, Screen::Unknown),
            lines: 0,
            sources: [const { Vec::new() }; SOURCE_GROUPS.len()],
            source_lines: 0,
        }
    }

    /// Logs each change of a source group's active actions, with the right stick's verdict under
    /// the rule on trial ([`mouse_on_right_stick`]) beside the screen and the rules that drive input
    /// now: a record of what the title reads on each stick, checked against the run afterwards.
    fn sources(&mut self, base: usize, legacy: &Legacy) {
        for (i, &(group, codes)) in SOURCE_GROUPS.iter().enumerate() {
            let active = source_active(base, codes);
            if active == self.sources[i] {
                continue;
            }
            if self.source_lines < SOURCE_LINES {
                self.source_lines += 1;
                // The groups go in order, so the right stick's (the first) is this poll's already.
                let right = if i == 0 { &active } else { &self.sources[0] };
                tracing::info!(
                    target: "keyboard_events::screen",
                    group,
                    active = hex(&active),
                    look = active.iter().any(|id| LOOK.contains(id)),
                    mouse_on_right_stick = mouse_on_right_stick(right),
                    screen = ?self.settled.shown,
                    legacy = ?legacy.screen(),
                    legacy_rotate = legacy.rotate,
                    "screen: a source's active actions changed"
                );
            }
            self.sources[i] = active;
        }
    }

    pub(super) fn poll(&mut self, base: usize, legacy: &Legacy) {
        let seen = Snapshot::read(base);
        let labels = seen.labels.as_deref().map_or_else(|| "unread".into(), hex);
        if self.settled.step(classify(&seen)) {
            tracing::info!(
                target: "keyboard_events::screen",
                screen = ?self.settled.shown,
                legacy = ?legacy.screen(),
                labels,
                prompts = prompts_text(seen.prompts.as_ref()),
                on = hex(&missing(&seen.active, &self.active_then)),
                off = hex(&missing(&self.active_then, &seen.active)),
                "screen changed"
            );
            self.active_then.clone_from(&seen.active);
        }
        if seen.labels != self.labels_then {
            tracing::info!(target: "keyboard_events::screen", labels, prompts = prompts_text(seen.prompts.as_ref()), "screen: the prompts' labels changed");
            self.labels_then.clone_from(&seen.labels);
        }
        self.compare(legacy.screen(), &seen, &labels);
        self.sources(base, legacy);
    }

    /// Logs a disagreement once it has held [`SETTLE_POLLS`] polls, with the actions that came on
    /// or went off since the screen was taken (a screen with no labelled prompt, as the slim jim's,
    /// is named by those), and its end with how long.
    fn compare(&mut self, legacy: Screen, seen: &Snapshot, labels: &str) {
        let ours = self.settled.shown;
        let (polls, was_ours, was_legacy) = self.apart;
        if ours == legacy {
            if polls >= u32::from(SETTLE_POLLS) && self.lines < DISAGREE_LINES {
                self.lines += 1;
                tracing::info!(target: "keyboard_events::screen", screen = ?ours, ours = ?was_ours, legacy = ?was_legacy, polls, "screen: agree again");
            }
            self.apart = (0, ours, legacy);
            return;
        }
        let polls = if (was_ours, was_legacy) == (ours, legacy) {
            polls + 1
        } else {
            1
        };
        self.apart = (polls, ours, legacy);
        if polls == u32::from(SETTLE_POLLS) && self.lines < DISAGREE_LINES {
            self.lines += 1;
            tracing::info!(
                target: "keyboard_events::screen",
                ours = ?ours,
                legacy = ?legacy,
                labels,
                prompts = prompts_text(seen.prompts.as_ref()),
                on = hex(&missing(&seen.active, &self.active_then)),
                off = hex(&missing(&self.active_then, &seen.active)),
                "screen: disagree with the input rules"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(active: &[u32], labels: &[u32]) -> Snapshot {
        let mut active = active.to_vec();
        active.sort_unstable();
        Snapshot {
            active,
            labels: Some(labels.to_vec()),
            prompts: None,
        }
    }

    #[test]
    fn each_screen_is_named_by_its_first_matching_row() {
        let nav = MENU_ACTIONS[0];
        let cases: [(&str, &[u32], &[u32], Screen); 12] = [
            ("nothing on", &[], &[], Screen::Unknown),
            ("walking", &[PLAY_ACTION], &[], Screen::OnFoot),
            (
                "driving",
                &[PLAY_ACTION, VEH_ACCEL_ACTION],
                &[],
                Screen::Vehicle,
            ),
            ("pause menu", &[nav], &[], Screen::Menu),
            (
                "menu nav with play still on is no menu",
                &[PLAY_ACTION, nav],
                &[],
                Screen::OnFoot,
            ),
            ("map", &[nav, MAP_MOVE_ACTION], &[], Screen::Map),
            ("photo mode", &[nav, MOVE_LR], &[], Screen::PhotoMode),
            (
                "wheel over a menu's navigation",
                &[nav, RADIAL_SLOT_NEXT],
                &[],
                Screen::Wheel,
            ),
            (
                "phone while walking",
                &[PLAY_ACTION, CELLPHONE_ZOOM],
                &[],
                Screen::Phone,
            ),
            (
                "hotwire in a vehicle",
                &[VEH_ACCEL_ACTION, HOTWIRE_ACTION],
                &[],
                Screen::Hotwire,
            ),
            (
                "gym by its label with walking on",
                &[PLAY_ACTION],
                &[0x1234, GYM_LABELS[1]],
                Screen::Gym,
            ),
            (
                "gym by both script triggers",
                &SCRIPT_TRIGGERS,
                &[],
                Screen::Gym,
            ),
        ];
        for (what, active, labels, want) in cases {
            assert_eq!(classify(&snapshot(active, labels)), want, "{what}");
        }
    }

    #[test]
    fn shop_preview_starts_after_the_seating_transition() {
        let right = [0x4685aa33, 0x60c65eb4, 0xa987235f, 0xd2047988];
        let left = [0x06c089d4, 0x226eb1ef, 0x31dd5833, 0x3f8d1351, 0x56b16645,
            0x5bdbe841, 0x63898d36, 0x9ca97399, 0xe4530f9e, 0xf431d57a];
        assert!(!preview_sticks(&[0x226eb1ef, 0xf431d57a], &right));
        assert!(preview_sticks(&left, &right));
        assert!(!preview_sticks(&left, &right[2..]));
        assert!(!preview_sticks(&left[3..], &right));
    }

    #[test]
    fn the_mouse_takes_the_right_stick_only_with_the_look_off_and_another_action_on() {
        let lockpick = 0x1aaa_e62a;
        let cases: [(&str, &[u32], bool); 5] = [
            ("nothing on the stick", &[], false),
            ("the camera's look", &[LOOK[0], LOOK[1]], false),
            (
                "the look beside another action",
                &[LOOK[0], lockpick],
                false,
            ),
            ("another action, the look off", &[lockpick], true),
            ("only the look's up/down", &[LOOK[1]], false),
        ];
        for (what, active, want) in cases {
            assert_eq!(mouse_on_right_stick(active), want, "{what}");
        }
    }

    #[test]
    fn unread_labels_name_no_gym() {
        let seen = Snapshot {
            active: vec![PLAY_ACTION],
            labels: None,
            prompts: None,
        };
        assert_eq!(classify(&seen), Screen::OnFoot);
    }

    #[test]
    fn a_screen_is_taken_only_after_it_is_seen_in_settle_polls_in_a_row() {
        let mut s = Settled::new();
        assert!(!s.step(Screen::Menu), "one poll is a blip");
        assert!(
            !s.step(Screen::OnFoot),
            "another screen starts the count again"
        );
        assert!(s.step(Screen::OnFoot), "seen twice in a row");
        assert_eq!(s.shown, Screen::OnFoot);
        assert!(!s.step(Screen::Menu));
        assert!(!s.step(Screen::OnFoot), "back to the screen taken");
        assert!(
            !s.step(Screen::Menu),
            "the count began again after the screen taken came back"
        );
        assert!(s.step(Screen::Menu));
    }
}
