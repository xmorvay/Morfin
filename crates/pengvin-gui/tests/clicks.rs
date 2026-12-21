//! One click on a control acts on it, once the launcher shows and while the opening still plays: nothing laid
//! over the window takes the first click for itself (the opening's window-wide key catcher once did, so every
//! control needed two). A click or a key during the opening also ends it.

mod common;

use std::cell::RefCell;
use std::rc::Rc;

use pengvin_gui::slint::platform::{Key, PointerEventButton, WindowEvent};
use pengvin_gui::slint::{ComponentHandle, LogicalPosition, ModelRc, StyledText, VecModel};
use pengvin_gui::{App, AppWindow, BlockKind, Ink, ModEntry, Mods, Offscreen, Page, ReadmeBlock};

fn click(ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let window = ui.window();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
}

fn tab_center_x(ui: &AppWindow, label: &str) -> f32 {
    common::tab_center(ui, label).0
}

#[test]
fn one_click_on_each_tab_opens_its_page_after_the_opening() {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    let opened = Rc::new(RefCell::new(Vec::new()));
    let seen = opened.clone();
    ui.global::<App>().on_navigate(move |page| seen.borrow_mut().push(page));
    ui.show().expect("show");

    // Without motion the opening ends as it starts, as when the launcher has shown itself.
    ui.global::<Ink>().set_motion(false);
    ui.invoke_play_intro();
    surface.frame();

    let tabs = [
        (tab_center_x(&ui, "Mods"), Page::Mods),
        (tab_center_x(&ui, "Settings"), Page::Settings),
        (tab_center_x(&ui, "Experiments"), Page::Experiments),
        (tab_center_x(&ui, "Benchmarks"), Page::Benchmark),
        (tab_center_x(&ui, "PengVIn"), Page::Home),
    ];
    for (x, _) in tabs {
        click(&ui, x, 32.0);
    }

    let expected: Vec<Page> = tabs.iter().map(|(_, page)| *page).collect();
    assert_eq!(*opened.borrow(), expected, "each tab must open on its first click");
}

#[test]
fn header_centers_pengvin_with_symmetric_wings_and_no_overlap() {
    let surface = Offscreen::new(1360, 860).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    ui.global::<App>().set_profile("personal".into());
    ui.show().expect("show");
    surface.frame();

    let rects = common::tab_rects(&ui);
    assert_eq!(
        rects.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>(),
        vec!["Experiments", "Settings", "PengVIn", "Mods", "Benchmarks"]
    );
    let (_, home_x, home_w) = rects[2];
    let home_cx = home_x + home_w / 2.0;
    assert!((home_cx - 680.0).abs() <= 1.0, "PengVIn center {home_cx} must sit on 680");

    let settings_right = rects[1].1 + rects[1].2;
    let mods_left = rects[3].1;
    let left_gap = home_x - settings_right;
    let right_gap = mods_left - (home_x + home_w);
    assert!((left_gap - right_gap).abs() <= 1.0, "flanking gaps differ: {left_gap} vs {right_gap}");
}

#[test]
fn a_click_during_the_opening_acts_and_ends_it() {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    let opened = Rc::new(RefCell::new(Vec::new()));
    let seen = opened.clone();
    ui.global::<App>().on_navigate(move |page| seen.borrow_mut().push(page));
    ui.show().expect("show");

    // Layout first frame with motion still active so the opening has only begun when clicked.
    ui.invoke_play_intro();
    surface.frame();
    let settings_x = tab_center_x(&ui, "Settings");
    assert!(!ui.get_intro_over(), "the opening plays");
    click(&ui, settings_x, 32.0);

    assert_eq!(*opened.borrow(), vec![Page::Settings], "the tab must open on the first click");
    assert!(ui.get_intro_over(), "the click must end the opening");
}

#[test]
fn a_click_on_the_page_or_a_key_ends_the_opening() {
    let _surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.show().expect("show");
    ui.invoke_play_intro();
    // An empty spot on the left side of the header, left of the centered tabs.
    click(&ui, 100.0, 32.0);
    assert!(ui.get_intro_over(), "a click on the page must end the opening");

    let ui = AppWindow::new().expect("window");
    ui.show().expect("show");
    ui.invoke_play_intro();
    let text: pengvin_gui::slint::SharedString = Key::Escape.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    assert!(ui.get_intro_over(), "a key must end the opening");
}

#[test]
fn a_click_on_a_control_that_is_off_ends_the_opening() {
    let _surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    let played = Rc::new(RefCell::new(0));
    let seen = played.clone();
    ui.global::<App>().on_play(move || *seen.borrow_mut() += 1);
    ui.show().expect("show");
    ui.invoke_play_intro();
    // Play, off while nothing is ready, on Home's left.
    assert!(!ui.global::<App>().get_ready());
    let (px, py) = common::button_center(&ui, "Play");
    click(&ui, px, py);
    assert_eq!(*played.borrow(), 0, "Play is off");
    assert!(ui.get_intro_over(), "the click falls through to the opening's skip");
}

#[test]
fn play_works_from_the_first_frame_of_the_opening() {
    let _surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    let played = Rc::new(RefCell::new(0));
    let seen = played.clone();
    ui.global::<App>().set_ready(true);
    ui.global::<App>().on_play(move || *seen.borrow_mut() += 1);
    ui.show().expect("show");
    ui.invoke_play_intro();
    assert!(!ui.get_intro_over(), "the opening plays");
    let (px, py) = common::button_center(&ui, "Play");
    click(&ui, px, py);
    assert_eq!(*played.borrow(), 1, "one click on Play starts the game while the opening still plays");
    assert!(ui.get_intro_over(), "and ends the opening");
}

#[test]
fn a_click_on_a_link_in_a_readme_opens_it() {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    ui.global::<App>().set_page(Page::Mods);
    let mods = ui.global::<Mods>();
    mods.set_items(ModelRc::new(VecModel::from(vec![ModEntry::default()])));
    let text = StyledText::from_markdown(&format!("[{}](<https://example.com>)", "link ".repeat(900).trim())).unwrap();
    let block = ReadmeBlock { kind: BlockKind::Paragraph, text, ..Default::default() };
    mods.set_readme(ModelRc::new(VecModel::from(vec![block])));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let seen = opened.clone();
    mods.on_open_link(move |link| seen.borrow_mut().push(link.to_string()));
    ui.show().expect("show");
    surface.frame();

    // A line low in the card, just above its foot: the link runs past it at any README width.
    for _ in 0..2 {
        click(&ui, 700.0, 590.0);
    }

    assert_eq!(*opened.borrow(), ["https://example.com", "https://example.com"]);
}

#[test]
fn clicking_fluxer_on_home_invokes_open_fluxer() {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    let opened = Rc::new(RefCell::new(0));
    let seen = opened.clone();
    ui.global::<App>().on_open_fluxer(move || *seen.borrow_mut() += 1);
    ui.show().expect("show");
    surface.frame();

    let (fx, fy) = common::button_center(&ui, "Fluxer");
    click(&ui, fx, fy);

    assert_eq!(*opened.borrow(), 1);
}

#[test]
fn fluxer_modal_distinguishes_temporary_and_permanent_dismissal() {
    let surface = Offscreen::new(1280, 800).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    let joined = Rc::new(RefCell::new(0));
    let dismissed = Rc::new(RefCell::new(0));
    let j = joined.clone();
    let d = dismissed.clone();
    let app = ui.global::<App>();
    app.on_join_fluxer(move || *j.borrow_mut() += 1);
    app.on_dismiss_fluxer_forever(move || *d.borrow_mut() += 1);
    ui.show().expect("show");

    // Clicking "Later" closes for the session without permanent callbacks.
    app.set_fluxer_open(true);
    surface.frame();
    let (lx, ly) = common::button_center(&ui, "Later");
    click(&ui, lx, ly);
    assert!(!app.get_fluxer_open());
    assert_eq!((*joined.borrow(), *dismissed.borrow()), (0, 0));

    // Pressing Escape also closes for the session only.
    app.set_fluxer_open(true);
    surface.frame();
    let esc: pengvin_gui::slint::SharedString = Key::Escape.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: esc.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: esc });
    assert!(!app.get_fluxer_open());
    assert_eq!((*joined.borrow(), *dismissed.borrow()), (0, 0));

    // "Never show again" and "Join Fluxer" fire their respective callbacks.
    app.set_fluxer_open(true);
    surface.frame();
    let (nx, ny) = common::button_center(&ui, "Never show again");
    click(&ui, nx, ny);
    let (jx, jy) = common::button_center(&ui, "Join Fluxer");
    click(&ui, jx, jy);
    assert_eq!((*joined.borrow(), *dismissed.borrow()), (1, 1));
}
