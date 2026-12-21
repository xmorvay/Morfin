//! End-to-end integration test loading the real compiled `mods/example-mod`
//! `.so` cdylib through `pengvin_loader::mods` (`packages::discover` -> `dlopen` ->
//! `dlsym("pengvin_mod_entry")` -> `ModRuntime`).
//!
//! Build the example cdylib first:
//! ```sh
//! cargo build --manifest-path mods/example-mod/Cargo.toml
//! cargo test -p pengvin-loader --test native_mod_cdylib -- --ignored
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use pengvin_loader::mods::{
    HostServices, MeshVertex, Overlay, Utf8, load_offline, save_enabled_override,
};
use pengvin_mod::input::{VK_CONTROL, VK_F7, VK_F8, VK_F9, VK_F11, VK_RETURN};

fn dummy_services() -> HostServices {
    HostServices::noop()
}

#[derive(Default)]
struct DrawCounts {
    rects: AtomicU32,
    outlines: AtomicU32,
    circles: AtomicU32,
    texts: AtomicU32,
    canvas_creates: AtomicU32,
    canvas_updates: AtomicU32,
    canvas_draws: AtomicU32,
}

impl DrawCounts {
    fn reset(&self) {
        self.rects.store(0, Ordering::Relaxed);
        self.outlines.store(0, Ordering::Relaxed);
        self.circles.store(0, Ordering::Relaxed);
        self.texts.store(0, Ordering::Relaxed);
        self.canvas_creates.store(0, Ordering::Relaxed);
        self.canvas_updates.store(0, Ordering::Relaxed);
        self.canvas_draws.store(0, Ordering::Relaxed);
    }
}

unsafe extern "C" fn rec_rect(
    ctx: usize,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .rects
            .fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn rec_outline(
    ctx: usize,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .outlines
            .fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn rec_circle(
    ctx: usize,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .circles
            .fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn rec_text(
    ctx: usize,
    _: f32,
    _: f32,
    _: Utf8,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: i32,
) {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .texts
            .fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn noop_shape(
    _: usize,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
}

unsafe extern "C" fn measure_text(
    _: usize,
    text: Utf8,
    scale: f32,
    out_w: *mut f32,
    out_h: *mut f32,
) {
    unsafe {
        *out_w = (text.len as f32) * 8.0 * scale;
        *out_h = 14.0 * scale;
    }
}

unsafe extern "C" fn noop_img(
    _: usize,
    _: Utf8,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) -> i32 {
    0
}
unsafe extern "C" fn noop_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
unsafe extern "C" fn noop_pop(_: usize) {}
unsafe extern "C" fn rec_canvas_create(ctx: usize, _: u32, _: u32) -> u32 {
    if ctx != 0 {
        return unsafe { &*(ctx as *const DrawCounts) }
            .canvas_creates
            .fetch_add(1, Ordering::Relaxed)
            + 1;
    }
    1
}
unsafe extern "C" fn rec_canvas_update(ctx: usize, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .canvas_updates
            .fetch_add(1, Ordering::Relaxed);
    }
    1
}
unsafe extern "C" fn rec_canvas_draw(
    ctx: usize,
    _: u32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) -> i32 {
    if ctx != 0 {
        unsafe { &*(ctx as *const DrawCounts) }
            .canvas_draws
            .fetch_add(1, Ordering::Relaxed);
    }
    1
}
unsafe extern "C" fn noop_cdestroy(_: usize, _: u32) {}
unsafe extern "C" fn noop_irel(_: usize, _: Utf8) -> i32 {
    0
}
unsafe extern "C" fn noop_ilm(
    _: usize,
    _: u64,
    _: *const u8,
    _: usize,
    _: *mut u32,
    _: *mut u32,
) -> i32 {
    0
}
unsafe extern "C" fn noop_idm(
    _: usize,
    _: u64,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: i32,
) -> i32 {
    0
}
unsafe extern "C" fn noop_irm(_: usize, _: u64) -> i32 {
    0
}
unsafe extern "C" fn noop_cur(
    _: usize,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: *const u8,
    _: usize,
    _: u32,
) -> i32 {
    0
}
unsafe extern "C" fn noop_tri(
    _: usize,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) {
}
unsafe extern "C" fn noop_grad(_: usize, _: f32, _: f32, _: f32, _: f32, _: *const [f32; 4]) {}
unsafe extern "C" fn noop_mesh(
    _: usize,
    _: u32,
    _: *const MeshVertex,
    _: usize,
    _: *const u32,
    _: usize,
) {
}

fn recording_overlay(counts: &DrawCounts) -> Overlay {
    Overlay {
        size: size_of::<Overlay>() as u32,
        ctx: std::ptr::from_ref(counts) as usize,
        width: 1920.0,
        height: 1080.0,
        rect: rec_rect,
        outline: rec_outline,
        line: noop_shape,
        text: rec_text,
        measure: measure_text,
        image: noop_img,
        push_clip: noop_clip,
        pop_clip: noop_pop,
        canvas_create: rec_canvas_create,
        canvas_update: rec_canvas_update,
        canvas_draw: rec_canvas_draw,
        canvas_destroy: noop_cdestroy,
        image_add: noop_img,
        image_release: noop_irel,
        image_load_memory: noop_ilm,
        image_draw_memory: noop_idm,
        image_release_memory: noop_irm,
        canvas_update_rect: noop_cur,
        canvas_draw_add: rec_canvas_draw,
        circle: rec_circle,
        triangle: noop_tri,
        rect_gradient: noop_grad,
        draw_mesh: noop_mesh,
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("pengvin-loader resides under <repo>/crates/pengvin-loader")
        .to_path_buf()
}

fn find_built_so(mod_dir: &Path, filename: &str) -> PathBuf {
    let debug = mod_dir.join("target/debug").join(filename);
    if debug.is_file() {
        return debug;
    }
    let release = mod_dir.join("target/release").join(filename);
    assert!(
        release.is_file(),
        "prebuilt {filename} not found at {} or {}; run cargo build --manifest-path {}/Cargo.toml",
        debug.display(),
        release.display(),
        mod_dir.display(),
    );
    release
}

#[test]
#[ignore = "requires prebuilt mods/example-mod cdylib"]
fn loads_real_example_mod_cdylib_end_to_end() {
    let root = repo_root();
    let example_src = root.join("mods/example-mod");

    let example_so = find_built_so(&example_src, "libexample_mod.so");

    let mods_dir = tempfile::tempdir().unwrap();

    // Stage `example-mod` package.
    let ex_pkg = mods_dir.path().join("example-mod");
    std::fs::create_dir_all(&ex_pkg).unwrap();
    std::fs::copy(example_src.join("mod.toml"), ex_pkg.join("mod.toml")).unwrap();
    std::fs::copy(&example_so, ex_pkg.join("libexample_mod.so")).unwrap();

    // Mods start disabled by default until enabled in `.pengvin/state.toml`.
    // SAFETY: `mods_dir` contains only the freshly built `example-mod` ABI v1 cdylib.
    let disabled_runtime = unsafe { load_offline(mods_dir.path(), dummy_services()) }.unwrap();
    assert!(
        disabled_runtime.active_mod_ids().is_empty(),
        "example-mod must start disabled by default"
    );
    drop(disabled_runtime);

    // Enable `example-mod` just as the Launcher Mods page does.
    save_enabled_override(mods_dir.path(), "example-mod", true).unwrap();

    // SAFETY: `mods_dir` contains only the freshly built `example-mod` ABI v1 cdylib.
    let runtime = unsafe { load_offline(mods_dir.path(), dummy_services()) }.unwrap();
    assert_eq!(
        runtime.active_mod_ids(),
        vec!["example-mod".to_owned()],
        "compiled .so package must load via pengvin_mod_entry once enabled"
    );
    assert!(runtime.has_overlay());

    // Tick frames and verify `example-mod` renders its status badge.
    runtime.tick(1, false);
    runtime.tick(2, true);
    let counts = DrawCounts::default();
    let surface = recording_overlay(&counts);
    runtime.overlay(&surface);
    assert!(counts.rects.load(Ordering::Relaxed) >= 1);
    assert!(counts.outlines.load(Ordering::Relaxed) >= 1);
    assert!(counts.circles.load(Ordering::Relaxed) >= 1);
    assert!(counts.texts.load(Ordering::Relaxed) >= 1);

    // Press Ctrl+F7 -> triggers `toggle_hud`, hides badge, pushes toast, persists config.
    runtime.keys(&[VK_CONTROL, VK_F7]);
    runtime.keys(&[]);
    runtime.tick(3, true);
    counts.reset();
    runtime.overlay(&surface);
    assert_eq!(
        counts.circles.load(Ordering::Relaxed),
        0,
        "Ctrl+F7 must hide the status badge so no status circle is drawn"
    );
    assert!(
        runtime.has_active_toasts(),
        "Ctrl+F7 action must trigger a host toast"
    );
    let saved = std::fs::read_to_string(
        mods_dir
            .path()
            .join(".pengvin/config/example-mod.toml"),
    )
    .unwrap();
    assert!(
        saved.contains("enabled = false"),
        "hotkey toggle must persist enabled = false, got:\n{saved}"
    );

    // Use the native Settings bridge to re-enable `enabled`, trigger `ping`, and test hotkey capture.
    let sections = runtime.settings_sections();
    let example_section = sections
        .iter()
        .find(|s| s.mod_id == "example-mod")
        .expect("example-mod must appear in settings_sections");
    let enabled_cfg = example_section
        .configs
        .iter()
        .find(|c| c.key == "enabled")
        .expect("example-mod must expose `enabled` config")
        .id;
    let ping_cfg = example_section
        .configs
        .iter()
        .find(|c| c.key == "ping")
        .expect("example-mod must expose `ping` button")
        .id;
    let toggle_action = example_section
        .hotkeys
        .iter()
        .find(|h| h.action_id == "toggle_hud")
        .expect("example-mod must expose `toggle_hud` hotkey")
        .id;

    assert!(runtime.set_config_bool(enabled_cfg, true));
    assert!(runtime.trigger_config_button(ping_cfg));

    // Rebind `toggle_hud` to F8 via live hotkey capture, then reset back to default.
    assert!(runtime.start_hotkey_capture(toggle_action));
    assert!(runtime.hotkey_capture_active());
    assert_eq!(runtime.capturing_hotkey(), Some(toggle_action));
    runtime.keys(&[VK_F8]);
    assert!(!runtime.hotkey_capture_active());
    assert!(runtime.take_settings_dirty());
    assert!(runtime.captures(VK_F8));
    runtime.keys(&[]);
    assert!(!runtime.captures(VK_F8));
    let updated_sections = runtime.settings_sections();
    let updated_ex = updated_sections
        .iter()
        .find(|s| s.mod_id == "example-mod")
        .unwrap();
    assert_eq!(updated_ex.hotkeys[0].key_display, "F8");
    assert!(runtime.reset_action_hotkey(toggle_action));
    let reset_sections = runtime.settings_sections();
    let reset_ex = reset_sections
        .iter()
        .find(|s| s.mod_id == "example-mod")
        .unwrap();
    assert_eq!(reset_ex.hotkeys[0].key_display, "Ctrl+F7");

    runtime.tick(4, true);
    counts.reset();
    runtime.overlay(&surface);
    assert!(
        counts.circles.load(Ordering::Relaxed) >= 1,
        "re-enabling badge via Settings bridge must resume drawing the status circle"
    );

    runtime.shutdown();

    let ex_log = std::fs::read_to_string(
        mods_dir
            .path()
            .join(".pengvin/logs/example-mod.log"),
    )
    .unwrap();
    assert!(ex_log.contains("example-mod initialized"), "log:\n{ex_log}");
    assert!(ex_log.contains("player ready at frame 2"), "log:\n{ex_log}");
    assert!(ex_log.contains("example-mod shutting down"), "log:\n{ex_log}");
}

#[test]
#[ignore = "requires prebuilt mods/cheat-menu and mods/villain-wear cdylibs"]
fn loads_cheat_menu_and_villain_wear_cdylibs_end_to_end() {
    let root = repo_root();
    let cheat_src = root.join("mods/cheat-menu");
    let wear_src = root.join("mods/villain-wear");

    let cheat_so = find_built_so(&cheat_src, "libcheat_menu.so");
    let wear_so = find_built_so(&wear_src, "libvillain_wear.so");

    let mods_dir = tempfile::tempdir().unwrap();

    // Stage both `cheat-menu` and `villain-wear` packages.
    for (id, src, so, lib_name) in [
        ("cheat-menu", &cheat_src, &cheat_so, "libcheat_menu.so"),
        ("villain-wear", &wear_src, &wear_so, "libvillain_wear.so"),
    ] {
        let pkg = mods_dir.path().join(id);
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::copy(src.join("mod.toml"), pkg.join("mod.toml")).unwrap();
        std::fs::copy(so, pkg.join(lib_name)).unwrap();
    }

    // Both mods must start disabled by default until enabled via `.pengvin/state.toml`.
    // SAFETY: `mods_dir` contains only the freshly built ABI v1.1 cdylibs.
    let disabled_runtime = unsafe { load_offline(mods_dir.path(), dummy_services()) }.unwrap();
    assert!(
        disabled_runtime.active_mod_ids().is_empty(),
        "cheat-menu and villain-wear must start disabled by default"
    );
    drop(disabled_runtime);

    // Enable both mods just as the Launcher Mods tab does.
    save_enabled_override(mods_dir.path(), "cheat-menu", true).unwrap();
    save_enabled_override(mods_dir.path(), "villain-wear", true).unwrap();

    // SAFETY: `mods_dir` contains only the freshly built ABI v1.1 cdylibs.
    let runtime = unsafe { load_offline(mods_dir.path(), dummy_services()) }.unwrap();
    let active = runtime.active_mod_ids();
    assert!(
        active.iter().any(|id| id == "cheat-menu"),
        "cheat-menu must load once enabled, active={active:?}"
    );
    assert!(
        active.iter().any(|id| id == "villain-wear"),
        "villain-wear must load once enabled, active={active:?}"
    );
    assert!(runtime.has_overlay(), "cheat-menu provides an overlay callback");

    // Verify Villain Wear registers all 7 hotkeys and live capture rebinds `toggle_studio`.
    let sections = runtime.settings_sections();
    let wear_section = sections
        .iter()
        .find(|s| s.mod_id == "villain-wear")
        .expect("villain-wear must appear in settings_sections");
    let expected_hotkeys = [
        "toggle_studio",
        "anim_wheel",
        "section_cam",
        "compare_look",
        "cycle_focus",
        "save_look",
        "wear_look",
    ];
    let got_hotkeys: Vec<&str> = wear_section
        .hotkeys
        .iter()
        .map(|h| h.action_id.as_str())
        .collect();
    assert_eq!(
        got_hotkeys, expected_hotkeys,
        "villain-wear must register all 7 hotkeys in order"
    );
    let toggle_studio = wear_section
        .hotkeys
        .iter()
        .find(|h| h.action_id == "toggle_studio")
        .unwrap();
    assert_eq!(toggle_studio.key_display, "F5");
    assert!(runtime.start_hotkey_capture(toggle_studio.id));
    assert!(runtime.hotkey_capture_active());
    runtime.keys(&[VK_F9]);
    assert!(!runtime.hotkey_capture_active());
    assert!(runtime.take_settings_dirty());
    runtime.keys(&[]);
    let updated_wear = runtime
        .settings_sections()
        .into_iter()
        .find(|s| s.mod_id == "villain-wear")
        .unwrap();
    let rebound = updated_wear
        .hotkeys
        .iter()
        .find(|h| h.action_id == "toggle_studio")
        .unwrap();
    assert_eq!(rebound.key_display, "F9");
    assert!(runtime.reset_action_hotkey(toggle_studio.id));
    let reset_wear = runtime
        .settings_sections()
        .into_iter()
        .find(|s| s.mod_id == "villain-wear")
        .unwrap();
    assert_eq!(
        reset_wear
            .hotkeys
            .iter()
            .find(|h| h.action_id == "toggle_studio")
            .unwrap()
            .key_display,
        "F5"
    );

    // Verify Cheat Menu starts closed: no overlay draw, VK_RETURN not captured.
    let counts = DrawCounts::default();
    let surface = recording_overlay(&counts);
    runtime.overlay(&surface);
    assert_eq!(
        counts.canvas_draws.load(Ordering::Relaxed),
        0,
        "cheat-menu must draw nothing while closed"
    );
    runtime.keys(&[VK_RETURN]);
    assert!(
        !runtime.captures(VK_RETURN),
        "VK_RETURN must not be captured while cheat-menu is closed"
    );
    runtime.keys(&[]);

    // Toggle Cheat Menu open via F11: captures VK_RETURN and renders its overlay canvas.
    runtime.keys(&[VK_F11]);
    runtime.keys(&[]);
    runtime.keys(&[VK_RETURN]);
    assert!(
        runtime.captures(VK_RETURN),
        "cheat-menu must consume VK_RETURN while open"
    );
    runtime.keys(&[]);
    counts.reset();
    runtime.overlay(&surface);
    assert!(
        counts.canvas_creates.load(Ordering::Relaxed) >= 1,
        "cheat-menu must allocate an overlay canvas when open"
    );
    assert!(
        counts.canvas_updates.load(Ordering::Relaxed) >= 1,
        "cheat-menu must upload its rendered card when open"
    );
    assert!(
        counts.canvas_draws.load(Ordering::Relaxed) >= 1,
        "cheat-menu must draw its overlay canvas when open"
    );

    // Toggle Cheat Menu closed via F11: stops capturing VK_RETURN and draws nothing.
    runtime.keys(&[VK_F11]);
    runtime.keys(&[]);
    runtime.keys(&[VK_RETURN]);
    assert!(
        !runtime.captures(VK_RETURN),
        "VK_RETURN must be released once cheat-menu closes"
    );
    runtime.keys(&[]);
    counts.reset();
    runtime.overlay(&surface);
    assert_eq!(
        counts.canvas_draws.load(Ordering::Relaxed),
        0,
        "cheat-menu must draw nothing after closing"
    );

    runtime.shutdown();
}
