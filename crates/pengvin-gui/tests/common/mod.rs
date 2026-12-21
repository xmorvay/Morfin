#![allow(dead_code)]

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use pengvin_gui::AppWindow;
use pengvin_gui::slint::ComponentHandle;

fn walk(item: &ItemRc, visit: &mut impl FnMut(&ItemRc) -> bool) -> bool {
    if !visit(item) {
        return false;
    }
    let mut child = item.first_child();
    while let Some(c) = child {
        if !walk(&c, visit) {
            return false;
        }
        child = c.next_sibling();
    }
    true
}

fn root_item(ui: &AppWindow) -> ItemRc {
    ItemRc::new(WindowInner::from_pub(ui.window()).component(), 0)
}

/// Header tab rectangles as `(label, x, width)` in window coordinates.
pub fn tab_rects(ui: &AppWindow) -> Vec<(String, f32, f32)> {
    let mut out = Vec::new();
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::Tab
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
        {
            let g = item.geometry();
            let o = item.map_to_window(g.origin);
            if g.size.width > 0.0 && o.y < 64.0 {
                out.push((label.to_string(), o.x, g.size.width));
            }
        }
        true
    });
    out
}

pub fn tab_center(ui: &AppWindow, label: &str) -> (f32, f32) {
    let mut hit = None;
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::Tab
            && item.accessible_string_property(AccessibleStringProperty::Label).as_deref() == Some(label)
        {
            let g = item.geometry();
            if g.size.width > 0.0 && g.size.height > 0.0 {
                let o = item.map_to_window(g.origin);
                hit = Some((o.x + g.size.width / 2.0, o.y + g.size.height / 2.0));
                return false;
            }
        }
        true
    });
    hit.unwrap_or_else(|| panic!("missing tab {label}"))
}

pub fn button_center(ui: &AppWindow, label: &str) -> (f32, f32) {
    let mut hit = None;
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::Button
            && item.accessible_string_property(AccessibleStringProperty::Label).as_deref() == Some(label)
        {
            let g = item.geometry();
            if g.size.width > 0.0 && g.size.height > 0.0 {
                let o = item.map_to_window(g.origin);
                hit = Some((o.x + g.size.width / 2.0, o.y + g.size.height / 2.0));
                return false;
            }
        }
        true
    });
    hit.unwrap_or_else(|| panic!("missing button {label}"))
}

pub fn log_body_rect(ui: &AppWindow) -> (f32, f32, f32, f32) {
    let mut best: Option<(f32, f32, f32, f32)> = None;
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::TextInput {
            let g = item.geometry();
            if g.size.width > 100.0 && g.size.height > 30.0 {
                let o = item.map_to_window(g.origin);
                if best.is_none_or(|b| g.size.height > b.3) {
                    best = Some((o.x, o.y, g.size.width, g.size.height));
                }
            }
        }
        true
    });
    best.expect("missing log body TextInput")
}

/// Each button with this label as `(x, y, width, height)` in window coordinates, in the order the window holds them.
pub fn button_rects(ui: &AppWindow, label: &str) -> Vec<(f32, f32, f32, f32)> {
    let mut out = Vec::new();
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::Button
            && item.accessible_string_property(AccessibleStringProperty::Label).as_deref() == Some(label)
        {
            let g = item.geometry();
            if g.size.width > 0.0 && g.size.height > 0.0 {
                let o = item.map_to_window(g.origin);
                out.push((o.x, o.y, g.size.width, g.size.height));
            }
        }
        true
    });
    out
}

/// Whether each button with this label is marked as the chosen one, in the order the window holds them.
pub fn selected(ui: &AppWindow, label: &str) -> Vec<bool> {
    let mut out = Vec::new();
    walk(&root_item(ui), &mut |item| {
        if item.accessible_role() == AccessibleRole::Button
            && item.accessible_string_property(AccessibleStringProperty::Label).as_deref() == Some(label)
            && item.geometry().size.width > 0.0
        {
            out.push(item.accessible_string_property(AccessibleStringProperty::ItemSelected).as_deref() == Some("true"));
        }
        true
    });
    out
}
