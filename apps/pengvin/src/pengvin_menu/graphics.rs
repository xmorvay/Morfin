//! The `[graphics]` rows of the PengVIn menu: read from config.toml when the menu opens, saved as its other settings are.

use pengvin_core::config::{Entry, Origins, Section};
use pengvin_probe::Mutex;

use crate::graphics_ui::{self, KEYS, Pick, Row};
use pengvin_loader::graphics_settings::Preset;
use crate::run::failure::Failure;
use crate::settings::{self, Settings, Written};

/// The row of `KEYS[0]`; the others follow in that order.
pub(super) const FIRST_SID: u32 = 100;

/// One row as the page draws it.
pub(super) struct MenuRow {
    pub title: String,
    pub help: String,
    pub labels: Vec<String>,
    /// The place in `labels` the row stands at.
    pub selected: usize,
    /// A `--set` of this run gives the key.
    pub pinned: bool,
}

struct Item {
    key: &'static str,
    row: Row,
    picks: Vec<Pick>,
    selected: usize,
    /// A `--set` of this run gives the key; the row then holds that value.
    pinned: bool,
}

static ROWS: Mutex<Vec<Item>> = Mutex::new(Vec::new());

/// The settings the launcher shows that the pause menu has no row of its own for. Their rows follow the graphics
/// ones, from `FIRST_SID + KEYS.len()`.
pub(super) const LISTED: &[&str] = &[
    "audio.mute",
    "audio.speakers",
    "title.skip_bink",
    "title.add_ons",
    "title.first_person",
    "title.splash",
    "run.warm_objects",
    "display.window_system",
    "display.frame_latency",
    "display.hud",
    "display.hdr_peak",
    "display.hdr_ui_white",
    "display.render_scale",
    "display.load_ray_tracing",
    "display.fast_shaders",
    "input.keyboard_mouse",
    "input.background_gamepad",
    "input.buttons.a",
    "input.buttons.b",
    "input.buttons.x",
    "input.buttons.y",
    "input.buttons.lb",
    "input.buttons.rb",
    "input.buttons.lt",
    "input.buttons.rt",
    "input.buttons.ls",
    "input.buttons.rs",
    "input.buttons.view",
    "input.buttons.menu",
    "input.buttons.up",
    "input.buttons.down",
    "input.buttons.left",
    "input.buttons.right",
    "title.turkish_subtitles",
];

/// The steps a listed number offers; `None` first is the unset value. Labels are percents for the scales.
const LISTED_STEPS: &[(&str, &[f64], bool)] = &[
    ("display.frame_latency", &[1.0, 2.0], false),
    ("display.hdr_peak", &[400.0, 600.0, 800.0, 1000.0, 1500.0, 2000.0, 4000.0, 10000.0], false),
    ("display.hdr_ui_white", &[100.0, 150.0, 203.0, 250.0, 300.0, 400.0], false),
    ("display.render_scale", &[0.5, 0.6, 0.67, 0.75, 0.8, 0.9, 1.0], true),
];

/// A row of [`LISTED`].
struct Listed {
    key: &'static str,
    entry: Entry,
    picks: Vec<Pick>,
    selected: usize,
    pinned: bool,
}

static LISTED_ROWS: Mutex<Vec<Listed>> = Mutex::new(Vec::new());

/// The rows of [`LISTED`] as `resolved` sets them.
fn listed_rows(resolved: &settings::Resolved, pinned: &[String]) -> Vec<Listed> {
    let entries = resolved.entries();
    LISTED
        .iter()
        .filter_map(|&key| {
            let entry = entries.iter().find(|entry| entry.key == key)?.clone();
            let picks = listed_picks(&entry);
            let mut row = Listed { key, entry, picks, selected: 0, pinned: pinned.iter().any(|at| at == key) };
            row.selected = row.at(row.entry.value.as_ref());
            Some(row)
        })
        .collect()
}

fn listed_picks(entry: &Entry) -> Vec<Pick> {
    let pick = |value: toml::Value| Pick { label: graphics_ui::label(entry, &value), value: Some(value) };
    match &entry.shape {
        pengvin_core::config::Shape::Switch => vec![pick(false.into()), pick(true.into())],
        pengvin_core::config::Shape::Choice { options, .. } => options.iter().map(|option| pick(option.value.clone())).collect(),
        _ => {
            let (steps, percent) = LISTED_STEPS
                .iter()
                .find(|(key, ..)| *key == entry.key)
                .map_or((&[][..], false), |(_, steps, percent)| (*steps, *percent));
            let whole = entry.value.as_ref().is_some_and(toml::Value::is_integer);
            let unset = std::iter::once(Pick { value: None, label: "Auto".to_owned() }).filter(|_| entry.value.is_none() || !whole && optional(entry));
            // A value the file holds off the steps stays a step of its own, so the row shows it and keeps it.
            let mut steps = steps.to_vec();
            if let Some(held) = entry.value.as_ref().and_then(toml::Value::as_float)
                && !steps.is_empty()
                && !steps.iter().any(|&step| (step - held).abs() < 1e-6)
            {
                steps.push(held);
                steps.sort_by(f64::total_cmp);
            }
            unset
                .chain(steps.into_iter().map(|step| Pick {
                    label: if percent { format!("{}%", (step * 100.0).round()) } else { format!("{step}") },
                    value: Some(if whole || entry.key == "display.frame_latency" { toml::Value::Integer(step as i64) } else { toml::Value::Float(step) }),
                }))
                .collect()
        }
    }
}

/// Whether the key may be left unset: an `Option` setting, which has no value until set.
fn optional(entry: &Entry) -> bool {
    matches!(entry.key.as_str(), "display.hdr_peak" | "display.hdr_ui_white" | "display.render_scale")
}

impl Listed {
    /// The pick nearest `value`; the unset pick for none.
    fn at(&self, value: Option<&toml::Value>) -> usize {
        let number = |value: &toml::Value| value.as_float().or_else(|| value.as_integer().map(|n| n as f64));
        match value {
            None => 0,
            Some(value) => self
                .picks
                .iter()
                .position(|pick| pick.value.as_ref() == Some(value))
                .or_else(|| {
                    let want = number(value)?;
                    self.picks
                        .iter()
                        .enumerate()
                        .filter_map(|(at, pick)| Some((at, (number(pick.value.as_ref()?)? - want).abs())))
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(at, _)| at)
                })
                .unwrap_or(0),
        }
    }

    fn menu_row(&self) -> MenuRow {
        let mut help = vec![self.entry.help.to_string()];
        if let Some(pick) = self.picks.get(self.selected)
            && let Some((_, to)) = settings::button_pair(self.key, pick.value.as_ref())
        {
            help.push(settings::button_line(&self.entry.title, to, &pick.label));
        }
        if self.pinned {
            help.push("Launch options override saved settings.".to_owned());
        }
        if graphics_ui::next_launch(self.key) {
            help.push(graphics_ui::NEXT_LAUNCH.to_owned());
        }
        help.retain(|line| !line.is_empty());
        MenuRow {
            title: self.entry.title.to_string(),
            help: help.join("\n"),
            labels: self.picks.iter().map(|pick| pick.label.clone()).collect(),
            selected: self.selected,
            pinned: self.pinned,
        }
    }
}

/// The place of a listed row, from its setting id.
fn listed_place(sid: u32) -> Option<usize> {
    let at = usize::try_from(sid.checked_sub(FIRST_SID + KEYS.len() as u32)?).ok()?;
    (at < LISTED.len()).then_some(at)
}

/// The setting id of `key`'s listed row.
pub(super) fn listed_sid(key: &str) -> Option<u32> {
    let at = LISTED_ROWS.lock().ok()?.iter().position(|row| row.key == key)?;
    Some(FIRST_SID + (KEYS.len() + at) as u32)
}

/// Reads the rows again: the launcher or an editor may have written config.toml since.
pub(super) fn reload() {
    // A pick no save has reached yet would read back as the old value.
    super::config::write_back();
    let rows = match settings::written() {
        Some(written) => load(written, settings::get()).unwrap_or_else(|failure| {
            super::log(&format!(
                "graphics: no rows, config.toml does not load: {failure}"
            ));
            Vec::new()
        }),
        None => {
            super::log("graphics: no rows, no run's config.toml");
            Vec::new()
        }
    };
    if let Ok(mut held) = ROWS.lock() {
        *held = rows;
    }
    let listed = settings::written()
        .and_then(|written| {
            let resolved = settings::resolve_run(&written.file, written.profile.as_deref()).ok()?;
            Some(listed_rows(&resolved, &written.pinned))
        })
        .unwrap_or_default();
    if let Ok(mut held) = LISTED_ROWS.lock() {
        *held = listed;
    }
}

pub(super) fn row(sid: u32) -> Option<MenuRow> {
    if let Some(at) = listed_place(sid) {
        return LISTED_ROWS.lock().ok()?.get(at).map(Listed::menu_row);
    }
    let at = place(sid)?;
    ROWS.lock().ok()?.get(at).map(Item::menu_row)
}

/// The preset pick waiting for the title's CONFIRM: the index on the preset row's list.
static ASKED_PRESET: Mutex<Option<usize>> = Mutex::new(None);

/// Picks `index` of the row's labels and queues it for the next save. A preset pick sets every graphics setting,
/// so it waits for the title's CONFIRM first.
pub(super) fn choose(sid: u32, index: usize) {
    if let Some(at) = listed_place(sid) {
        let change = LISTED_ROWS.lock().ok().and_then(|mut rows| {
            let row = rows.get_mut(at).filter(|row| !row.pinned && row.selected != index)?;
            let value = row.picks.get(index)?.value.clone();
            row.selected = index;
            Some((row.key, value))
        });
        if let Some((key, value)) = change {
            apply_live(key, value.as_ref());
            super::config::queue(key, value);
            super::config::mark_dirty();
        }
        return;
    }
    if place(sid) == Some(0) {
        if ROWS.lock().ok().and_then(|rows| rows.first().map(|item| item.pinned)) != Some(false) {
            return;
        }
        if let Ok(mut asked) = ASKED_PRESET.lock() {
            *asked = Some(index);
        }
        super::menu::push_preset_confirm_modal();
        return;
    }
    let change = place(sid).and_then(|at| pick_at(&mut ROWS.lock().ok()?, at, index));
    if let Some((key, value)) = change {
        super::config::queue(key, value);
        super::config::mark_dirty();
    }
}

/// The title's answer to the preset question: CONFIRM sets the preset and every graphics setting to its values.
pub(super) fn answer_preset(confirmed: bool) {
    let asked = ASKED_PRESET.lock().ok().and_then(|mut asked| asked.take());
    let fill = asked.filter(|_| confirmed).and_then(|index| fill_preset(&mut ROWS.lock().ok()?, index));
    if let Some(fill) = fill {
        for (key, value) in &fill {
            if super::config::pinned(key) {
                continue;
            }
            match *key {
                "graphics.lod_scale" => super::config::draft::set_lod_scale(number(value)),
                "graphics.grass_lod" => super::config::draft::set_grass_lod(number(value)),
                "graphics.motion_blur" => super::config::draft::set_motion_blur(value.as_bool().unwrap_or(true)),
                "graphics.motion_blur_scale" => super::config::draft::set_motion_blur_scale(number(value)),
                _ => {}
            }
        }
        super::log(&format!("graphics: preset applied, {} settings set", fill.len()));
        for (key, value) in fill {
            super::config::queue(key, Some(value));
        }
        super::config::mark_dirty();
    }
    super::page::show_tab_in_place();
}

pub(super) fn sync_slider(sid: u32, reset: bool) {
    use super::config::draft::{self, ids::*};
    let (key, value) = match sid {
        SID_LOD => ("graphics.lod_scale", toml::Value::Float(draft::lod_scale().into())),
        SID_GRASS => ("graphics.grass_lod", toml::Value::Float(draft::grass_lod().into())),
        SID_MBLUR => ("graphics.motion_blur", toml::Value::Boolean(draft::motion_blur())),
        SID_MBLUR_SCALE => ("graphics.motion_blur_scale", toml::Value::Float(draft::motion_blur_scale().into())),
        _ => return,
    };
    let Ok(mut rows) = ROWS.lock() else { return };
    let Some(item) = rows.iter_mut().find(|item| item.key == key && !item.pinned) else { return };
    item.row.put((!reset).then_some(&graphics_ui::shortest(&value)));
    graphics_ui::mark_custom(rows.iter_mut().map(|item| &mut item.row));
    if let Some(preset) = rows.first_mut() {
        (preset.picks, preset.selected) = options(&preset.row);
    }
}

fn number(value: &toml::Value) -> f32 {
    value.as_float().or_else(|| value.as_integer().map(|n| n as f64)).unwrap_or(1.0) as f32
}

/// Sets the preset at `index` of its row's list and every row to the value it gives; gives the writes.
fn fill_preset(rows: &mut [Item], index: usize) -> Option<Vec<(&'static str, toml::Value)>> {
    let preset: Preset = rows.first()?.picks.get(index)?.value.clone()?.try_into().ok()?;
    let fill = graphics_ui::preset_fill(preset);
    for (key, value) in &fill {
        if let Some(item) = rows.iter_mut().find(|item| item.key == *key && !item.pinned) {
            item.row.put(Some(value));
        }
    }
    follow_preset(rows, 0);
    Some(fill)
}

fn apply_live(key: &str, value: Option<&toml::Value>) {
    if let Some((from, to)) = settings::button_pair(key, value) {
        rico::pad::layout::set(from, to);
        pengvin_loader::pad_effects::follow_button_layout();
    }
}

/// Queues the removal of the row's key and gives the key; None for a pinned row or one that is not a graphics one.
pub(super) fn reset(sid: u32) -> Option<&'static str> {
    if let Some(at) = listed_place(sid) {
        let entries = entries(super::config::inherited_settings());
        let mut rows = LISTED_ROWS.lock().ok()?;
        let row = rows.get_mut(at).filter(|row| !row.pinned)?;
        let value = entries.iter().find(|entry| entry.key == row.key).and_then(|entry| entry.value.clone());
        row.selected = row.at(value.as_ref());
        apply_live(row.key, value.as_ref());
        super::config::queue::<toml::Value>(row.key, None);
        return Some(row.key);
    }
    let at = place(sid)?;
    let pinned = settings::written().map_or(&[][..], |written| &written.pinned);
    let key = restore(&mut ROWS.lock().ok()?, pinned, at)?;
    super::config::queue::<toml::Value>(key, None);
    Some(key)
}

/// Picks `index` on the row at `at` and gives the change to save.
fn pick_at(
    rows: &mut [Item],
    at: usize,
    index: usize,
) -> Option<(&'static str, Option<toml::Value>)> {
    let change = rows.get_mut(at)?.choose(index)?;
    follow_preset(rows, at);
    mark_custom(rows);
    Some(change)
}

/// After the preset row changed, every row shows what it inherits from the new preset.
fn follow_preset(rows: &mut [Item], at: usize) {
    if KEYS[at] != "graphics.preset" {
        return;
    }
    let preset = rows[at]
        .row
        .entry
        .value
        .clone()
        .expect("the preset has a value");
    for item in rows.iter_mut() {
        item.row.follow(&preset);
    }
    mark_custom(rows);
}

/// Names the preset "Custom" while a row's value differs from it, and lists every row again.
fn mark_custom(rows: &mut [Item]) {
    graphics_ui::mark_custom(rows.iter_mut().map(|item| &mut item.row));
    for item in rows {
        (item.picks, item.selected) = options(&item.row);
    }
}

/// The row's list minus the set copy of its unset value, unless selected: a preset pick overwrites both anyway.
fn options(row: &Row) -> (Vec<Pick>, usize) {
    let (mut picks, mut selected) = row.options();
    if picks.first().is_some_and(|pick| pick.value.is_none()) {
        let inherited = row.inherited();
        if let Some(at) = picks
            .iter()
            .position(|pick| pick.value.as_ref().is_some_and(|value| graphics_ui::same(value, &inherited)))
            .filter(|&at| at != selected)
        {
            picks.remove(at);
            selected -= usize::from(selected > at);
        }
    }
    (picks, selected)
}

/// Moves the row at `at` to what removing its key leaves and gives the key: none if it is pinned or not loaded.
fn restore(rows: &mut [Item], pinned: &[String], at: usize) -> Option<&'static str> {
    let key = KEYS[at];
    if pinned.iter().any(|pinned| pinned == key) {
        return None;
    }
    rows.get_mut(at)?.remove();
    follow_preset(rows, at);
    mark_custom(rows);
    Some(key)
}

fn place(sid: u32) -> Option<usize> {
    let at = usize::try_from(sid.checked_sub(FIRST_SID)?).ok()?;
    (at < KEYS.len()).then_some(at)
}

/// The rows of the run's file and profile; `booted` gives the values of the keys a `--set` pins.
fn load(written: &Written, booted: &Settings) -> Result<Vec<Item>, Failure> {
    let resolved = settings::resolve_run(&written.file, written.profile.as_deref())?;
    // Only a --set of title.console outranks the one the file gives now.
    let console_pinned = written
        .pinned
        .iter()
        .any(|pinned| pinned == "title.console");
    // A pinned console decides the preset with none set, as it did at boot.
    let unset = matches!(resolved.origins.of("graphics.preset"), pengvin_core::config::Source::Default);
    let console_preset = console_pinned.then(|| settings::console_preset(booted.title.console));
    let booted = entries(booted);
    let mut items: Vec<Item> = graphics_ui::rows(&resolved)?
        .into_iter()
        .zip(KEYS)
        .map(|(mut row, &key)| {
            if let Some(console_preset) = console_preset {
                row.console_preset = console_preset;
                if unset && key == "graphics.preset" {
                    row.entry.value = pengvin_core::config::shown(&console_preset);
                }
            }
            let pin = written.pinned.iter().any(|pinned| pinned == key);
            let pin = pin.then(|| value_of(&booted, key)).flatten();
            // A locked row stands at what this run booted with; nothing of that is saved.
            if let Some(value) = &pin {
                row.put(Some(value));
            }
            let (picks, selected) = options(&row);
            Item {
                key,
                picks,
                selected,
                pinned: pin.is_some(),
                row,
            }
        })
        .collect();
    // Unset rows take a pinned preset, not the saved one.
    follow_preset(&mut items, 0);
    Ok(items)
}

fn entries(settings: &Settings) -> Vec<Entry> {
    let mut out = Vec::new();
    settings.entries("", &Origins::default(), &mut out);
    out
}

fn value_of(entries: &[Entry], key: &str) -> Option<toml::Value> {
    entries.iter().find(|entry| entry.key == key)?.value.clone()
}

impl Item {
    fn menu_row(&self) -> MenuRow {
        let value = self.row.entry.value.as_ref();
        let warning = graphics_ui::warning(self.key, value);
        let mut help = vec![self.row.entry.help.to_owned()];
        help.extend(Some(self.row.source_note()).filter(|note| !note.is_empty()));
        help.extend(warning.map(str::to_owned));
        help.extend(value.filter(|_| self.pinned).map(|value| {
            format!(
                "Launch options override saved settings ({}).",
                graphics_ui::label(&self.row.entry, value)
            )
        }));
        if graphics_ui::next_launch(self.key) {
            help.push(graphics_ui::NEXT_LAUNCH.to_owned());
        }
        help.retain(|line| !line.is_empty());
        MenuRow {
            title: self.row.entry.title.clone(),
            help: help.join("\n"),
            labels: self.picks.iter().map(|pick| pick.label.clone()).collect(),
            selected: self.selected,
            pinned: self.pinned,
        }
    }

    /// Moves the row to `index` and gives the change to save: None when pinned, there already or out of the list.
    fn choose(&mut self, index: usize) -> Option<(&'static str, Option<toml::Value>)> {
        if self.pinned || index == self.selected {
            return None;
        }
        let value = self.picks.get(index)?.value.clone();
        self.row.put(value.as_ref());
        self.selected = index;
        Some((self.key, value))
    }

    fn remove(&mut self) {
        self.row.put(None);
        self.selected = self
            .picks
            .iter()
            .position(|pick| pick.value.is_none() || pick.value == self.row.entry.value)
            .expect("the inherited value is listed");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::settings::Flag;
    use pengvin_loader::graphics_settings::Graphics;

    struct Tree {
        _dir: tempfile::TempDir,
        written: Written,
    }

    fn tree(text: &str, profile: Option<&str>, pinned: &[&str]) -> Tree {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, text).expect("config.toml");
        let written = Written {
            file,
            profile: profile.map(str::to_owned),
            pinned: pinned.iter().map(|key| (*key).to_owned()).collect(),
        };
        Tree { _dir: dir, written }
    }

    fn open(tree: &Tree) -> Vec<Item> {
        load(&tree.written, &Settings::default()).expect("loads")
    }

    fn item<'a>(items: &'a mut [Item], key: &str) -> &'a mut Item {
        items
            .iter_mut()
            .find(|item| item.key == key)
            .expect("a row")
    }

    fn shown(items: &mut [Item], key: &str) -> String {
        let row = item(items, key).menu_row();
        row.labels[row.selected].clone()
    }

    fn pick(items: &mut [Item], key: &str, label: &str) -> (&'static str, Option<toml::Value>) {
        let item = item(items, key);
        let index = item
            .menu_row()
            .labels
            .iter()
            .position(|at| at == label)
            .expect("offered");
        item.choose(index).expect("a change")
    }

    fn save(tree: &Tree, changes: impl IntoIterator<Item = (&'static str, Option<toml::Value>)>) {
        let mut pending: BTreeMap<_, _> = changes.into_iter().collect();
        assert!(
            super::super::config::write_pending(Some(&tree.written), &mut pending),
            "written"
        );
    }

    fn warned(items: &mut [Item], key: &str, value: &str) -> bool {
        let warning = graphics_ui::warning(key, Some(&toml::Value::String(value.to_owned())))
            .expect("a warned value");
        item(items, key).menu_row().help.contains(warning)
    }

    #[test]
    fn a_row_lists_the_inherited_value_once_unless_it_is_set_to_it() {
        let cases = [("", "Medium *", false), ("sun_shadow_quality = \"medium\"\n", "Medium", true)];
        for (set, want, listed_twice) in cases {
            let tree = tree(&format!("[graphics]\npreset = \"series_x\"\n{set}"), None, &[]);
            let row = item(&mut open(&tree), "graphics.sun_shadow_quality").menu_row();
            assert_eq!(row.labels[row.selected], want, "{set:?}");
            assert_eq!(row.labels.iter().any(|label| label == "Medium"), listed_twice, "{set:?}: {:?}", row.labels);
        }
    }

    #[test]
    fn series_x_sun_settings_are_saved_for_the_next_boot_only() {
        let tree = tree("[graphics]\npreset = \"series_x\"\n", None, &[]);
        let resolve = || settings::resolve(Some(&tree.written.file), None, &[]).unwrap().settings.graphics;
        let boot = resolve();
        let mut rows = open(&tree);
        let sun = "graphics.sun_shadow_quality";
        let long = "graphics.shadow_long_shadows";
        assert_eq!(shown(&mut rows, sun), "Medium *");
        assert_eq!(shown(&mut rows, long), "Off *");
        save(&tree, [pick(&mut rows, sun, "High"), pick(&mut rows, long, "On")]);
        assert!(!crate::shadows::Preset::from_graphics(&boot).needs_hooks());
        assert!(!boot.needs_larger_pools());
        let next = resolve();
        assert!(crate::shadows::Preset::from_graphics(&next).needs_hooks());
        assert_eq!(next.shadow_long_shadows, Some(true));
        assert_eq!(shown(&mut open(&tree), sun), "High");
        save(&tree, [pick(&mut rows, long, "Off *")]);
        assert!(resolve().needs_larger_pools(), "High still needs the larger atlas");
        save(&tree, [pick(&mut rows, sun, "Medium *")]);
        assert!(!resolve().needs_larger_pools());
    }

    #[test]
    fn a_listed_row_offers_its_values_and_stands_at_the_saved_one() {
        let tree = tree("[audio]\nmute = true\n[display]\nrender_scale = 0.7\n", None, &[]);
        let resolved = settings::resolve_run(&tree.written.file, None).expect("resolves");
        let rows = listed_rows(&resolved, &[]);
        assert_eq!(rows.len(), LISTED.len(), "every listed key has a row");
        let shown = |key: &str| {
            let row = rows.iter().find(|row| row.key == key).expect("a row").menu_row();
            assert!(row.labels.len() >= 2, "{key}: {:?}", row.labels);
            row.labels[row.selected].clone()
        };
        assert_eq!(shown("audio.mute"), "On");
        assert_eq!(shown("display.render_scale"), "70%", "a value off the steps is a step of its own");
        let scale = rows.iter().find(|row| row.key == "display.render_scale").expect("a row").menu_row();
        assert_eq!(scale.labels[scale.selected - 1..=scale.selected + 1], ["67%", "70%", "75%"]);
        assert_eq!(shown("display.hdr_peak"), "Auto", "unset: the display's own");
        assert_eq!(shown("display.frame_latency"), "1");
    }

    #[test]
    fn a_confirmed_preset_sets_every_row_and_saves_each() {
        let tree = tree("[graphics]\npreset = \"ps5\"\nlocal_shadow_quality = \"low\"\n", None, &[]);
        let mut items = open(&tree);
        assert_eq!(shown(&mut items, "graphics.preset"), "Custom PS5");
        let index = item(&mut items, "graphics.preset").menu_row().labels.iter().position(|at| at == "Xbox Series S").expect("offered");
        let fill = fill_preset(&mut items, index).expect("filled");
        assert_eq!(fill.len(), KEYS.len());
        assert_eq!(shown(&mut items, "graphics.preset"), "Xbox Series S");
        assert_eq!(shown(&mut items, "graphics.local_shadow_quality"), "Low");
        assert_eq!(shown(&mut items, "graphics.vehicle_hd_count"), "0");
        save(&tree, fill.into_iter().map(|(key, value)| (key, Some(value))));
        let next = settings::resolve(Some(&tree.written.file), None, &[]).expect("resolves").settings.graphics;
        assert_eq!(next.fields(), Graphics::preset_values(Preset::SeriesS).fields(), "the next launch reads the preset's values");
    }

    #[test]
    fn a_pick_and_a_write_from_outside_both_show_on_the_next_load() {
        let tree = tree("[profile.p.graphics]\n", Some("p"), &[]);
        let mut items = open(&tree);
        let change = pick(&mut items, "graphics.local_shadow_quality", "Ultra");
        save(&tree, [change]);
        settings::write(
            &tree.written.file,
            Some("p"),
            "graphics.lighting_quality",
            Some(&"low".into()),
        )
        .expect("written");

        let mut items = open(&tree);
        assert_eq!(shown(&mut items, "graphics.local_shadow_quality"), "Ultra");
        assert_eq!(shown(&mut items, "graphics.lighting_quality"), "Low");
        let top = settings::resolve(Some(&tree.written.file), None, &[]).expect("resolves");
        assert_eq!(
            top.settings.graphics.local_shadow_quality, None,
            "the pick goes to the run's profile"
        );
    }

    #[test]
    fn a_removed_key_stands_where_the_next_load_puts_it() {
        let tree = tree(
            "[graphics]\npreset = \"ps5\"\nlocal_shadow_quality = \"high\"\n\
             [profile.p.graphics]\npreset = \"ps5_pro\"\nlocal_shadow_quality = \"low\"\n\
             lighting_quality = \"ultra\"\n",
            Some("p"),
            &[],
        );
        // The preset goes last: until the other two go, their values make it custom.
        let cases = [
            ("graphics.local_shadow_quality", "High *"),
            ("graphics.lighting_quality", "Medium *"),
            ("graphics.preset", "PS5"),
        ];
        let mut items = open(&tree);
        let mut changes = Vec::new();
        for (key, want) in cases {
            let at = KEYS.iter().position(|at| *at == key).expect("a key");
            restore(&mut items, &[], at).expect("a row");
            changes.push((key, None));
            assert_eq!(shown(&mut items, key), want, "{key} at once");
        }
        save(&tree, changes);
        let mut items = open(&tree);
        for (key, want) in cases {
            assert_eq!(shown(&mut items, key), want, "{key} after a load");
        }
    }

    fn view(items: &[Item]) -> Vec<(Vec<String>, usize, String)> {
        items
            .iter()
            .map(|item| {
                let row = item.menu_row();
                (row.labels, row.selected, row.help)
            })
            .collect()
    }

    #[test]
    fn after_a_preset_change_the_rows_are_those_the_next_load_reads() {
        const BASE: &str =
            "[graphics]\npreset = \"ps5\"\nlighting_quality = \"medium\"\n[profile.p.graphics]\n";
        let cases = [
            ("picked", BASE.to_owned(), None, Some("PS5 Pro")),
            ("reset to the console's", BASE.to_owned(), None, None),
            (
                "picked in a profile",
                BASE.to_owned(),
                Some("p"),
                Some("PS5 Pro"),
            ),
            (
                "reset to the base file's",
                format!("{BASE}preset = \"ps5_pro\"\n"),
                Some("p"),
                None,
            ),
        ];
        for (name, text, profile, label) in cases {
            let tree = tree(&text, profile, &[]);
            let mut items = open(&tree);
            let before = view(&items);
            let change = match label {
                Some(label) => {
                    let index = items[0].picks.iter().position(|pick| pick.label == label);
                    pick_at(&mut items, 0, index.expect("offered")).expect("a change")
                }
                None => (restore(&mut items, &[], 0).expect("a row"), None),
            };
            assert!(
                view(&items)[1..] != before[1..],
                "{name}: an unset row moved"
            );
            save(&tree, [change]);
            for ((at, got), want) in KEYS.iter().zip(view(&items)).zip(view(&open(&tree))) {
                assert_eq!(got, want, "{name}: {at}");
            }
        }
    }

    #[test]
    fn a_row_is_changed_only_by_another_place_in_its_list() {
        let tree = tree("", None, &[]);
        let mut items = open(&tree);
        for key in ["graphics.preset", "graphics.lighting_quality"] {
            let item = item(&mut items, key);
            let row = item.menu_row();
            assert_eq!(item.choose(row.selected), None, "{key} where it stands");
            assert_eq!(item.choose(row.labels.len()), None, "{key} past its end");
        }
    }

    #[test]
    fn only_deferred_rows_show_the_next_launch_note() {
        let tree = tree(
            "[graphics]\npreset = \"ps5_pro\"\nglobal_illumination_quality = \"ultra\"\n[profile.p.graphics]\n",
            Some("p"),
            &[],
        );
        let mut items = open(&tree);
        assert_eq!(items.len(), KEYS.len());
        assert!(
            items
                .iter()
                .all(|item| item.menu_row().help.starts_with(item.row.entry.help)
                    && item.menu_row().help.ends_with(graphics_ui::NEXT_LAUNCH) == graphics_ui::next_launch(item.key))
        );
        assert!(
            warned(&mut items, "graphics.global_illumination_quality", "ultra"),
            "inherited from the base"
        );
        assert!(!warned(
            &mut items,
            "graphics.local_shadow_quality",
            "ultra"
        ));
        assert!(
            !warned(&mut items, "graphics.rt_local_shadows", "high"),
            "the preset's own value"
        );
        pick(&mut items, "graphics.global_illumination_quality", "High");
        assert!(!warned(
            &mut items,
            "graphics.global_illumination_quality",
            "ultra"
        ));
        pick(&mut items, "graphics.local_shadow_quality", "Ultra");
        assert!(warned(&mut items, "graphics.local_shadow_quality", "ultra"));
        // A pick warns at once, before the next load.
        pick(&mut items, "graphics.preset", "Xbox Series S");
        assert!(warned(&mut items, "graphics.preset", "series_s"));
    }

    #[test]
    fn a_run_without_a_config_file_offers_every_row_and_the_first_save_writes_it() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let written = Written {
            file: dir.path().join("fresh/config.toml"),
            profile: None,
            pinned: Vec::new(),
        };
        let mut items = load(&written, &Settings::default()).expect("loads without a file");
        assert_eq!(items.len(), KEYS.len());
        let picks: Vec<_> = items
            .iter_mut()
            .map(|item| {
                let last = item.picks.len() - 1;
                let index = if item.selected == last { 0 } else { last };
                let label = item.picks[index].label.clone();
                (label, item.choose(index).expect("a change"))
            })
            .collect();
        let tree = Tree { _dir: dir, written };
        save(&tree, picks.iter().map(|(_, change)| change.clone()));
        for (item, (label, (key, _))) in open(&tree).iter_mut().zip(&picks) {
            let row = item.menu_row();
            assert_eq!(row.labels[row.selected].trim_start_matches("Custom "), label, "{key}");
        }
    }

    #[test]
    fn only_a_missing_file_reads_as_the_defaults() {
        let cases = [
            ("not TOML", Some("[graphics\n"), None),
            ("a folder in its place", None, None),
            ("a profile of a file that is gone", Some(""), Some("p")),
        ];
        for (name, text, profile) in cases {
            let mut tree = tree(text.unwrap_or(""), profile, &[]);
            match (text, profile) {
                (None, _) => tree.written.file = tree._dir.path().to_path_buf(),
                (_, Some(_)) => std::fs::remove_file(&tree.written.file).expect("removed"),
                _ => {}
            }
            assert!(
                load(&tree.written, &Settings::default()).is_err(),
                "case {name}"
            );
        }
    }

    #[test]
    fn a_pinned_row_shows_this_runs_value_and_keeps_the_saved_one() {
        const TEXT: &str = "[graphics]\npreset = \"ps5\"\nsubsurface_scatter_quality = \"high\"\n\
                            local_shadow_quality = \"ultra\"\nlod_scale = 1.5\n[profile.p.graphics]\n";
        // The key, what --set gives it and the label the locked row then shows.
        let pins = [
            ("graphics.preset", "ps5_pro", "PS5 Pro"),
            ("graphics.subsurface_scatter_quality", "low", "Low"),
            ("graphics.local_shadow_quality", "low", "Low"),
            ("graphics.global_illumination_quality", "ultra", "Ultra"),
            ("graphics.lod_scale", "1.35", "135%"),
        ];
        for profile in [None, Some("p")] {
            let tree = tree(TEXT, profile, &pins.map(|(key, ..)| key));
            let flags =
                pins.map(|(key, value, _)| Flag::set(&format!("{key}={value}")).expect("a flag"));
            let saved = || {
                let resolved = settings::resolve(Some(&tree.written.file), None, &[]);
                let all = entries(&resolved.expect("resolves").settings);
                pins.map(|(key, ..)| value_of(&all, key))
            };
            let before = saved();
            let booted = settings::resolve(Some(&tree.written.file), profile, &flags)
                .expect("resolves")
                .settings;
            let mut items = load(&tree.written, &booted).expect("loads");
            let restored: Vec<_> = (0..KEYS.len())
                .filter_map(|at| restore(&mut items, &tree.written.pinned, at))
                .collect();
            assert_eq!(restored.len(), KEYS.len() - pins.len(), "{profile:?}");
            for (key, _, want) in pins {
                // The pinned rows differ from the PS5 Pro preset.
                let shown_as = if key == "graphics.preset" { format!("Custom {want}") } else { want.to_owned() };
                assert_eq!(shown(&mut items, key), shown_as, "{key} in {profile:?}");
                let item = item(&mut items, key);
                let row = item.menu_row();
                let note = format!("Launch options override saved settings ({want}).");
                assert!(
                    row.pinned && row.help.contains(&note),
                    "{key}: {}",
                    row.help
                );
                assert!(!row.help.contains("From the"), "{key}: {}", row.help);
                assert_eq!(item.choose(0), None, "{key} picked");
            }
            assert!(!warned(
                &mut items,
                "graphics.local_shadow_quality",
                "ultra"
            ));
            assert!(warned(
                &mut items,
                "graphics.global_illumination_quality",
                "ultra"
            ));
            // The pinned preset gives the unset rows: the saved PS5 leaves these shadows Low.
            let unset = item(&mut items, "graphics.rt_local_shadows").menu_row();
            assert_eq!(unset.labels[unset.selected], "High *", "{profile:?}");
            assert!(
                unset.help.contains("From the PS5 Pro preset"),
                "{profile:?}"
            );
            save(&tree, restored.into_iter().map(|key| (key, None)));
            assert_eq!(saved(), before, "{profile:?}");
        }
        assert_eq!(restore(&mut [], &[], 0), None, "no row is loaded");
    }

    /// The rows of a run booted with `set` over the text `booted`, read after the file became `saved`.
    fn reopened(booted: &str, set: Option<String>, saved: &str) -> (Written, Vec<Item>) {
        let tree = tree(booted, None, &[]);
        let flags: Vec<Flag> = set
            .map(|pair| Flag::set(&pair).expect("a flag"))
            .into_iter()
            .collect();
        let run = settings::resolve(Some(&tree.written.file), None, &flags).expect("resolves");
        let written = crate::run::menu_written(&run);
        std::fs::write(&tree.written.file, saved).expect("config.toml");
        let items = load(&written, &run.settings).expect("loads");
        (written, items)
    }

    #[test]
    fn the_console_preset_takes_a_pinned_console_and_otherwise_the_saved_one() {
        let text = |console: &str, preset: &str| {
            let preset = if preset.is_empty() { String::new() } else { format!("[graphics]\npreset = \"{preset}\"\n") };
            format!("[title]\nconsole = \"{console}\"\n{preset}")
        };
        // The --set, the console saved since boot, the preset, then the row before and after removing the preset.
        let cases = [
            (Some("series-s"), "series-x", "", "0 *", "0 *"),
            (Some("series-x"), "series-s", "", "2 *", "2 *"),
            (None, "series-s", "", "0 *", "0 *"),
            (None, "series-x", "console", "2 *", "2 *"),
            (Some("series-s"), "series-x", "series_x", "2 *", "0 *"),
        ];
        for (set, saved, preset, want, removed) in cases {
            let case = format!("--set {set:?}, saved {saved}, preset {preset}");
            let set = set.map(|console| format!("title.console={console}"));
            let (booted, saved) = (text("series-x", preset), text(saved, preset));
            let (written, mut items) = reopened(&booted, set, &saved);
            assert_eq!(
                shown(&mut items, "graphics.vehicle_hd_count"),
                want,
                "{case}"
            );
            restore(&mut items, &written.pinned, 0).expect("the preset is not pinned");
            assert_eq!(
                shown(&mut items, "graphics.vehicle_hd_count"),
                removed,
                "{case}"
            );
        }
    }
}
