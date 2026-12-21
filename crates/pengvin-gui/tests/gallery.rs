//! A mod's pictures in its detail, two at a time: a click on a small one or an arrow moves them along, a click
//! on a large one shows it over the page, and the one last shown there stays among the large ones.

mod common;

use pengvin_gui::slint::platform::{Key, PointerEventButton, WindowEvent};
use pengvin_gui::slint::{
    ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, SharedString,
    StyledText, VecModel,
};
use pengvin_gui::{App, AppWindow, BlockKind, Ink, ModEntry, ModPicture, Mods, Offscreen, Page, ReadmeBlock};

const LARGE: &str = "Show larger";
const SMALL: &str = "Show this picture";
const NEXT: &str = "Next picture";
const PREVIOUS: &str = "Previous picture";

type Rect = (f32, f32, f32, f32);

fn click(ui: &AppWindow, (x, y, width, height): Rect) {
    let position = LogicalPosition::new(x + width / 2.0, y + height / 2.0);
    let button = PointerEventButton::Left;
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
}

/// The wheel turned all the way down over `at`.
fn scroll_down(ui: &AppWindow, (x, y, ..): Rect) {
    let position = LogicalPosition::new(x + 8.0, y + 8.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -5000.0 });
}

fn key(ui: &AppWindow, key: Key) {
    let text: SharedString = key.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

fn button(ui: &AppWindow, label: &str) -> Option<Rect> {
    common::button_rects(ui, label).first().copied()
}

/// The small pictures marked as shown large.
fn marked(ui: &AppWindow) -> Vec<usize> {
    common::selected(ui, SMALL).iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| i).collect()
}

/// Pictures of different shapes, and ones much taller than wide.
const MIXED: &[(u32, u32)] = &[(16, 16), (40, 16), (16, 18)];
const TALL: &[(u32, u32)] = &[(16, 32)];

/// A detail with a short README and `count` pictures, the shapes in turn.
fn detail(ui: &AppWindow, count: usize, shapes: &[(u32, u32)]) {
    let mods = ui.global::<Mods>();
    mods.set_items(ModelRc::new(VecModel::from(vec![ModEntry::default()])));
    let text = StyledText::from_markdown("A mod.").unwrap();
    mods.set_readme(ModelRc::new(VecModel::from(vec![ReadmeBlock { kind: BlockKind::Paragraph, text, ..Default::default() }])));
    let wide: Vec<f32> = shapes.iter().cycle().take(count).map(|&(w, h)| w as f32 / h as f32).collect();
    let mut start = 0.0;
    let pictures: Vec<ModPicture> = shapes
        .iter()
        .copied()
        .cycle()
        .take(count)
        .zip(&wide)
        .map(|((width, height), wide)| {
            let shot = ModPicture { picture: Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(width, height)), start };
            start += wide;
            shot
        })
        .collect();
    let pair = wide.windows(2).map(|two| two[0] + two[1]).fold(wide[0], f32::max);
    mods.set_gallery(ModelRc::new(VecModel::from(pictures)));
    mods.set_gallery_span(start);
    mods.set_gallery_pair(pair);
    mods.set_featured(0);
    mods.set_zoomed(-1);
}

#[test]
fn the_pictures_move_along_two_at_a_time_and_a_large_one_shows_over_the_page() {
    // As large as the largest window below, which each smaller one draws into.
    let surface = Offscreen::new(2560, 1440).expect("offscreen window");
    let ui = AppWindow::new().expect("window");
    ui.global::<Ink>().set_motion(false);
    ui.invoke_skip_intro();
    ui.global::<App>().set_page(Page::Mods);
    ui.show().expect("show");
    let mods = ui.global::<Mods>();
    // (window, pictures, beside the README rather than above it, a row longer than the space for it)
    let cases = [
        ((2560, 1440), 3, MIXED, true, true),
        ((2560, 1440), 6, MIXED, true, true),
        ((1280, 800), 3, MIXED, false, true),
        ((1100, 700), 3, MIXED, false, true),
        ((1100, 700), 6, MIXED, false, true),
        ((2560, 1440), 2, MIXED, true, false),
        ((1280, 800), 3, TALL, false, false),
        ((2560, 1440), 1, MIXED, true, false),
    ];
    for ((width, height), count, shapes, beside, longer) in cases {
        let case = format!("{width}x{height}, {count} pictures");
        let last = count - 1;
        ui.window().set_size(PhysicalSize::new(width, height));
        detail(&ui, count, shapes);
        surface.frame();
        let large = |ui: &AppWindow, i: usize| common::button_rects(ui, LARGE)[i];
        let (left, ..) = large(&ui, 0);
        // The README starts within 500 px of the window's left and is 860 px wide at most.
        assert_eq!(left > 1360.0, beside, "{case}: where the large pictures are");
        // In a short window the pictures are under the settings, and the detail scrolls to them.
        scroll_down(&ui, large(&ui, 0));
        surface.frame();
        let small = common::button_rects(&ui, SMALL);
        assert_eq!(small.len(), if count > 1 { count } else { 0 }, "{case}: a small one for each, with more than one");
        // The first large picture starts where the room for them does.
        let (left, ..) = large(&ui, 0);
        for &(x, y, w, h) in &small {
            assert!(x >= left - 0.5 && x + w <= width as f32 && y + h <= height as f32, "{case}: a small picture is cut off");
        }

        // Last to first: each click moves the two, and its large one shows over the page.
        for (i, &at) in small.iter().enumerate().rev() {
            click(&ui, at);
            surface.frame();
            let first = i.min(last - 1);
            assert_eq!((mods.get_featured(), marked(&ui)), (i as i32, vec![first, first + 1]), "{case}: small picture {i}");
            click(&ui, large(&ui, i));
            assert_eq!(mods.get_zoomed(), i as i32, "{case}: large picture {i}");
            key(&ui, Key::Escape);
            surface.frame();
        }

        // The arrows move the two along one at a time, as far as the row goes.
        let mut steps = 0i32;
        while let Some(next) = button(&ui, NEXT) {
            assert!((steps as usize) < count, "{case}: Next never ends");
            click(&ui, next);
            surface.frame();
            steps += 1;
            assert_eq!(mods.get_featured(), steps, "{case}: Next {steps}");
        }
        assert_eq!(steps as usize, if longer { last - 1 } else { 0 }, "{case}: Next as far as the row goes");
        while let Some(previous) = button(&ui, PREVIOUS) {
            click(&ui, previous);
            surface.frame();
            steps -= 1;
            assert_eq!(mods.get_featured(), steps, "{case}: Previous back to {steps}");
        }
        assert_eq!(steps, 0, "{case}: Previous back to the first");

        // Stepping over the page leaves the last one shown there among the large ones, forward and back.
        click(&ui, large(&ui, 0));
        assert_eq!(mods.get_zoomed(), 0, "{case}: the first picture shows over the page");
        key(&ui, Key::RightArrow);
        key(&ui, Key::Escape);
        surface.frame();
        assert_eq!(mods.get_zoomed(), -1, "{case}: Escape closes it");
        assert_eq!(mods.get_featured(), 1.min(last.saturating_sub(1)) as i32, "{case}: the one after the first");
        if count > 1 {
            click(&ui, common::button_rects(&ui, SMALL)[last]);
            surface.frame();
            click(&ui, large(&ui, last));
            key(&ui, Key::LeftArrow);
            key(&ui, Key::Escape);
            surface.frame();
            assert_eq!(mods.get_featured(), last as i32 - 1, "{case}: the one before the last");
        }

        // Pictures gone from under the first large one, as when the README is read again: the last two show.
        mods.set_featured(count as i32 + 1);
        surface.frame();
        assert_eq!(marked(&ui), if count > 1 { vec![last - 1, last] } else { vec![] }, "{case}: past the last picture");
    }
}
