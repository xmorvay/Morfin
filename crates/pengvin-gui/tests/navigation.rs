mod common;

use pengvin_gui::controller::{Action, Direction};
use pengvin_gui::navigation::dispatch;
use pengvin_gui::slint::platform::{Key, PointerEventButton, WindowEvent};
use pengvin_gui::slint::{ComponentHandle, LogicalPosition, ModelRc, SharedString, VecModel};
use pengvin_gui::{
    App, AppWindow, BindingRow, BlockKind, ControllerFamily, Ink, Locale, ModEntry, Mods, Nav,
    Offscreen, Page, PreviousBuild, ReadmeBlock,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const UP: Action = Action::Move(Direction::Up);
const DOWN: Action = Action::Move(Direction::Down);
const RIGHT: Action = Action::Move(Direction::Right);

fn launcher(page: Page) -> (Offscreen, AppWindow) {
    let surface = Offscreen::new(1100, 700).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    ui.global::<App>().set_ready(true);
    ui.global::<App>().set_page(page);
    let weak = ui.as_weak();
    ui.global::<App>()
        .on_navigate(move |page| weak.unwrap().global::<App>().set_page(page));
    ui.show().unwrap();
    surface.frame();
    (surface, ui)
}

fn press(surface: &Offscreen, ui: &AppWindow, actions: &[Action]) {
    for action in actions {
        dispatch(ui, *action);
        surface.frame();
    }
}

fn key(surface: &Offscreen, ui: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    surface.frame();
}

fn plays(ui: &AppWindow) -> Rc<Cell<u32>> {
    let played = Rc::new(Cell::new(0));
    let count = played.clone();
    ui.global::<App>()
        .on_play(move || count.set(count.get() + 1));
    played
}

fn strings(values: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .iter()
            .map(|value| SharedString::from(*value))
            .collect::<Vec<_>>(),
    ))
}

#[test]
fn the_first_press_only_shows_focus_and_the_next_one_activates() {
    let (surface, ui) = launcher(Page::Home);
    let played = plays(&ui);

    press(&surface, &ui, &[Action::Activate]);
    let after_first = played.get();
    press(&surface, &ui, &[Action::Activate]);

    assert_eq!((after_first, played.get()), (0, 1));
}

#[test]
fn a_control_that_is_off_takes_no_activation() {
    let (surface, ui) = launcher(Page::Home);
    ui.global::<App>().set_ready(false);
    let played = plays(&ui);

    press(&surface, &ui, &[Action::Activate, Action::Activate]);

    assert_eq!(played.get(), 0);
}

#[test]
fn dpad_navigation_never_focuses_the_main_tabs() {
    use i_slint_core::{items::AccessibleRole, window::WindowInner};

    let (surface, ui) = launcher(Page::Home);
    key(&surface, &ui, Key::Tab);
    let focused = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade()
        .unwrap();
    assert_eq!(
        focused.accessible_role(),
        AccessibleRole::Tab,
        "keyboard access"
    );

    for page in [Page::Home, Page::Settings, Page::Benchmark, Page::Mods] {
        ui.global::<App>().set_page(page);
        surface.frame();
        press(&surface, &ui, &[DOWN]);
        for action in [
            UP,
            Action::Move(Direction::Left),
            Action::Move(Direction::Left),
            Action::Move(Direction::Left),
            Action::Move(Direction::Left),
            RIGHT,
            RIGHT,
            RIGHT,
            RIGHT,
        ] {
            press(&surface, &ui, &[action]);
            let focused = WindowInner::from_pub(ui.window())
                .focus_item
                .borrow()
                .upgrade()
                .unwrap();
            assert_ne!(
                focused.accessible_role(),
                AccessibleRole::Tab,
                "{page:?}, {action:?}"
            );
        }
    }
}

#[test]
fn shoulders_step_through_the_tabs_and_stop_at_both_ends() {
    let (surface, ui) = launcher(Page::Home);
    let steps = [
        (Action::PreviousTab, Page::Settings),
        (Action::PreviousTab, Page::Experiments),
        (Action::PreviousTab, Page::Experiments),
        (Action::NextTab, Page::Settings),
        (Action::NextTab, Page::Home),
        (Action::NextTab, Page::Mods),
        (Action::NextTab, Page::Benchmark),
        (Action::NextTab, Page::Benchmark),
        (Action::Cancel, Page::Benchmark),
        (Action::PreviousTab, Page::Mods),
        (Action::PreviousTab, Page::Home),
    ];
    for (step, (action, page)) in steps.into_iter().enumerate() {
        press(&surface, &ui, &[action]);
        assert_eq!(ui.global::<App>().get_page(), page, "step {step}");
    }
}

#[test]
fn a_page_opened_with_the_mouse_leaves_the_keyboard_focus_alone() {
    let (surface, ui) = launcher(Page::Settings);
    let played = plays(&ui);
    let (tx, ty) = common::tab_center(&ui, "PengVIn");
    let position = LogicalPosition::new(tx, ty);
    let button = PointerEventButton::Left;

    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    surface.frame();
    key(&surface, &ui, Key::Return);

    assert_eq!(ui.global::<App>().get_page(), Page::Home);
    assert_eq!(played.get(), 0);
}

#[test]
fn a_popup_keeps_the_focus_until_it_closes_and_hands_it_back() {
    let (surface, ui) = launcher(Page::Home);
    let played = plays(&ui);
    ui.global::<App>().set_gpus(strings(&["First", "Second"]));
    let picked = Rc::new(RefCell::new(Vec::new()));
    let seen = picked.clone();
    ui.global::<App>()
        .on_select_gpu(move |index| seen.borrow_mut().push(index));
    surface.frame();

    press(&surface, &ui, &[Action::Activate, RIGHT, Action::Activate]);
    press(
        &surface,
        &ui,
        &[DOWN, DOWN, RIGHT, Action::NextTab, Action::Activate],
    );
    assert_eq!(*picked.borrow(), [1]);
    assert_eq!(ui.global::<App>().get_page(), Page::Home);

    press(&surface, &ui, &[Action::Cancel, Action::Move(Direction::Left), Action::Activate]);
    assert_eq!(played.get(), 1);
}

fn bindings(rows: i32) -> (Offscreen, AppWindow) {
    let (surface, ui) = launcher(Page::Bindings);
    ui.global::<App>().set_keys(strings(&["A", "B", "C"]));
    ui.global::<App>()
        .set_binding_rows(ModelRc::new(VecModel::from(
            (0..rows)
                .map(|index| BindingRow {
                    index,
                    action: format!("Action {index}").into(),
                    key: "A".into(),
                    choice: 0,
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )));
    surface.frame();
    (surface, ui)
}

#[test]
fn the_dpad_reaches_list_rows_below_the_viewport() {
    let (surface, ui) = bindings(40);
    let captured = Rc::new(RefCell::new(Vec::new()));
    let seen = captured.clone();
    ui.global::<App>()
        .on_capture_binding(move |row, key| seen.borrow_mut().push((row, key.to_string())));

    press(&surface, &ui, &[Action::Activate, DOWN]);
    press(&surface, &ui, &[DOWN; 31]);
    press(&surface, &ui, &[RIGHT, Action::Activate]);
    key(&surface, &ui, "x");

    assert_eq!(*captured.borrow(), [(30, "x".to_string())]);
}

#[test]
fn a_select_opens_and_changes_its_value_from_the_controller() {
    let (surface, ui) = bindings(4);
    let rebound = Rc::new(RefCell::new(Vec::new()));
    let seen = rebound.clone();
    ui.global::<App>()
        .on_rebind(move |row, choice| seen.borrow_mut().push((row, choice)));

    press(&surface, &ui, &[Action::Activate, DOWN, DOWN, DOWN]);
    press(&surface, &ui, &[Action::Activate, DOWN, Action::Cancel]);
    press(&surface, &ui, &[DOWN]);
    press(&surface, &ui, &[Action::Activate, DOWN, Action::Activate]);

    assert_eq!(*rebound.borrow(), [(1, 1), (2, 1)]);
}

#[test]
fn a_previous_build_is_restored_only_after_it_is_confirmed() {
    let (surface, ui) = launcher(Page::Updates);
    let app = ui.global::<App>();
    app.set_has_install(true);
    app.set_previous_builds(ModelRc::new(VecModel::from(
        (0..12)
            .map(|index| PreviousBuild {
                id: format!("build-{index}").into(),
                short: format!("build-{index}").into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    let restored = Rc::new(RefCell::new(Vec::new()));
    let seen = restored.clone();
    app.on_restore_build(move |index| seen.borrow_mut().push(index));
    surface.frame();

    press(&surface, &ui, &[Action::Activate]);
    press(&surface, &ui, &[DOWN; 11]);
    press(&surface, &ui, &[Action::Activate]);
    let after_selecting = restored.borrow().clone();
    press(&surface, &ui, &[RIGHT, Action::Activate]);

    assert_eq!(after_selecting, []);
    assert_eq!(*restored.borrow(), [8]);
}

/// The shown rows of the earlier-builds list, each as `(focus stops, widths of its buttons)`.
fn previous_build_rows(ui: &AppWindow) -> Vec<(usize, Vec<f32>)> {
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::{AccessibleRole, FocusScope};
    use i_slint_core::window::WindowInner;

    fn inside(item: &ItemRc, stops: &mut usize, buttons: &mut Vec<f32>) {
        if item
            .downcast::<FocusScope>()
            .is_some_and(|scope| scope.as_pin_ref().enabled())
        {
            *stops += 1;
        }
        if item.accessible_role() == AccessibleRole::Button {
            buttons.push(item.geometry().size.width);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            inside(&c, stops, buttons);
            child = c.next_sibling();
        }
    }
    fn rows(item: &ItemRc, out: &mut Vec<(usize, Vec<f32>)>) {
        if item.accessible_role() == AccessibleRole::ListItem && item.geometry().size.height > 0.0 {
            let (mut stops, mut buttons) = (0, Vec::new());
            inside(item, &mut stops, &mut buttons);
            out.push((stops, buttons));
            return;
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            rows(&c, out);
            child = c.next_sibling();
        }
    }

    let mut out = Vec::new();
    let root = ItemRc::new(WindowInner::from_pub(ui.window()).component(), 0);
    rows(&root, &mut out);
    out
}

fn previous_builds(rows: usize) -> (Offscreen, AppWindow) {
    let (surface, ui) = launcher(Page::Updates);
    let app = ui.global::<App>();
    app.set_has_install(true);
    let builds = vec![PreviousBuild::default(); rows];
    app.set_previous_builds(ModelRc::new(VecModel::from(builds)));
    surface.frame();
    (surface, ui)
}

/// Every shown button in the window as `(label, centre x, centre y, width)`.
fn buttons(ui: &AppWindow) -> Vec<(String, f32, f32, f32)> {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::AccessibleRole;
    use i_slint_core::window::WindowInner;

    fn walk(item: &ItemRc, out: &mut Vec<(String, f32, f32, f32)>) {
        let size = item.geometry().size;
        if item.accessible_role() == AccessibleRole::Button && size.width > 0.0 {
            let origin = item.map_to_window(item.geometry().origin);
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            out.push((
                label.unwrap_or_default().to_string(),
                origin.x + size.width / 2.0,
                origin.y + size.height / 2.0,
                size.width,
            ));
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            walk(&c, out);
            child = c.next_sibling();
        }
    }
    let mut out = Vec::new();
    let root = ItemRc::new(WindowInner::from_pub(ui.window()).component(), 0);
    walk(&root, &mut out);
    out
}

fn focused_label(ui: &AppWindow) -> String {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::window::WindowInner;

    let focused = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    focused
        .and_then(|item| item.accessible_string_property(AccessibleStringProperty::Label))
        .unwrap_or_default()
        .to_string()
}

fn click(surface: &Offscreen, ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    surface.frame();
}

#[test]
fn each_previous_build_row_is_a_single_focus_stop() {
    let (_surface, ui) = previous_builds(3);

    let stops: Vec<_> = previous_build_rows(&ui)
        .into_iter()
        .map(|(stops, _)| stops)
        .collect();

    assert_eq!(stops, [1, 1, 1]);
}

#[test]
fn a_click_on_a_previous_build_row_or_its_button_picks_it_once() {
    let (surface, ui) = previous_builds(1);
    // The row's button and the confirmation's button, as (label, width) where shown.
    let shown = |ui: &AppWindow| {
        let all = buttons(ui);
        let row = all
            .iter()
            .find(|b| b.0 == "Roll back" || b.0 == "Selected")
            .map(|b| (b.0.clone(), b.3));
        let confirmations = all
            .iter()
            .filter(|b| b.0 == "Roll back and restart")
            .count();
        (row, confirmations)
    };
    let (_, _, row_y, width) = buttons(&ui)
        .into_iter()
        .find(|b| b.0 == "Roll back")
        .expect("the row's button");

    // A click on the row's text, away from its button.
    click(&surface, &ui, 400.0, row_y);
    assert_eq!(
        shown(&ui),
        (Some(("Selected".into(), width)), 1),
        "row click"
    );
    click(&surface, &ui, 400.0, row_y);
    assert_eq!(
        shown(&ui),
        (Some(("Roll back".into(), width)), 0),
        "second row click"
    );

    // A click on the button itself, which also takes the focus.
    let (_, x, y, _) = buttons(&ui)
        .into_iter()
        .find(|b| b.0 == "Roll back")
        .expect("the row's button");
    click(&surface, &ui, x, y);
    assert_eq!(
        shown(&ui),
        (Some(("Selected".into(), width)), 1),
        "button click"
    );
    assert_eq!(focused_label(&ui), "Selected");
}

#[test]
fn a_previous_build_button_widens_for_a_longer_translated_label() {
    let (surface, ui) = previous_builds(1);
    let english = previous_build_rows(&ui)[0].1.clone();
    let locale = ui.global::<Locale>();
    locale.on_lookup(|_, source| format!("{source} in a much longer translation").into());
    locale.set_language("xx".into());
    surface.frame();

    let translated = previous_build_rows(&ui)[0].1.clone();

    assert_eq!((english.len(), translated.len()), (1, 1));
    assert!(translated[0] > english[0], "{english:?} -> {translated:?}");
}

#[test]
fn shoulder_hints_show_only_while_a_connected_controller_is_in_use() {
    let (surface, ui) = launcher(Page::Home);
    let nav = ui.global::<Nav>();
    let ink = ui.global::<Ink>();
    let plain = surface.frame();

    nav.set_controller_family(ControllerFamily::Xbox);
    let connected_but_idle = surface.frame();
    ink.set_controller_active(true);
    let in_use = surface.frame();
    nav.set_controller_family(ControllerFamily::Disconnected);
    let unplugged = surface.frame();

    assert!(connected_but_idle == plain);
    assert!(in_use != plain);
    assert!(unplugged == plain);
}

#[test]
fn shoulder_hints_are_named_after_the_controller_family() {
    let (_surface, ui) = launcher(Page::Home);
    let nav = ui.global::<Nav>();
    for (family, left, right) in [
        (ControllerFamily::Xbox, "LB", "RB"),
        (ControllerFamily::PlayStation, "L1", "R1"),
        (ControllerFamily::Nintendo, "L", "R"),
    ] {
        nav.set_controller_family(family);
        assert_eq!(
            (
                nav.get_left_shoulder().as_str(),
                nav.get_right_shoulder().as_str()
            ),
            (left, right),
            "{family:?}"
        );
    }
}

#[test]
fn the_play_button_of_the_mods_page_keeps_the_mods_that_are_on() {
    let (surface, ui) = launcher(Page::Mods);
    let mods = ui.global::<Mods>();
    let launched = Rc::new(RefCell::new(Vec::new()));
    let seen = launched.clone();
    mods.on_launch(move |with_mods| seen.borrow_mut().push(with_mods));
    // The button ends the page's last row.
    let position = LogicalPosition::new(1000.0, 650.0);
    let button = PointerEventButton::Left;
    for modded in [false, true] {
        mods.set_modded(modded);
        surface.frame();
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        surface.frame();
        assert_eq!(launched.take(), [true], "modded: {modded}");
    }
}

#[test]
fn a_readme_is_read_to_its_end_before_the_focus_leaves_it() {
    let (surface, ui) = launcher(Page::Mods);
    let mods = ui.global::<Mods>();
    let block = ReadmeBlock {
        kind: BlockKind::Code,
        plain: "line\n".repeat(20).into(),
        ..Default::default()
    };
    mods.set_folder("/mods".into());
    mods.set_in_profile(true);
    mods.set_enabled_count(1);
    mods.set_chosen(ModEntry {
        file: "Mod.so".into(),
        readme: "/mods/Mod.md".into(),
        ..Default::default()
    });
    mods.set_items(ModelRc::new(VecModel::from(vec![mods.get_chosen()])));
    mods.set_readme(ModelRc::new(VecModel::from(vec![block; 3])));
    let launched = Rc::new(Cell::new(0));
    let count = launched.clone();
    mods.on_launch(move |_| count.set(count.get() + 1));
    surface.frame();

    // Keys scroll it once a click gives it the focus.
    let position = LogicalPosition::new(700.0, 500.0);
    let button = PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    key(&surface, &ui, Key::End);
    let end = mods.get_scrolled();
    key(&surface, &ui, Key::PageUp);
    let page_up = mods.get_scrolled();
    key(&surface, &ui, Key::Home);
    assert!(end < page_up && page_up < 0.0, "{end} {page_up}");
    assert_eq!(mods.get_scrolled(), 0.0);

    // Less than a page at a time, so that no line goes by unseen.
    let page = page_up - end;
    let read = |direction: Action, until: f32| {
        let mut places = vec![mods.get_scrolled()];
        while *places.last().unwrap() != until && places.len() < 30 {
            press(&surface, &ui, &[direction]);
            places.push(mods.get_scrolled());
        }
        places
    };
    let down = read(DOWN, end);
    assert!(down.is_sorted_by(|a, b| a > b && a - b < page), "{down:?}");
    press(&surface, &ui, &[DOWN, Action::Activate]);
    assert_eq!((mods.get_scrolled(), launched.get()), (end, 1));
    press(&surface, &ui, &[UP]);
    assert_eq!(mods.get_scrolled(), end);
    let up = read(UP, 0.0);
    assert!(up.is_sorted_by(|a, b| a < b && b - a < page), "{up:?}");
}
