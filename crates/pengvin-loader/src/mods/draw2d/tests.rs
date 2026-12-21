use std::cell::RefCell;
use std::collections::HashSet;

use pengvin_mod::overlay::MeshVertex;

use super::*;

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Rect,
    Line,
    Circle,
    Text(String),
    Image {
        path: String,
        h: f32,
        additive: bool,
    },
    Release(String),
    Load(u64),
    DrawMemory {
        key: u64,
        additive: bool,
    },
    ReleaseMemory(u64),
}

#[derive(Default)]
struct Recorder {
    ops: RefCell<Vec<Op>>,
    decoded: RefCell<HashSet<u64>>,
}

impl Recorder {
    fn take(&self) -> Vec<Op> {
        std::mem::take(&mut *self.ops.borrow_mut())
    }

    fn surface(&self) -> Overlay {
        Overlay {
            size: size_of::<Overlay>() as u32,
            ctx: std::ptr::from_ref(self) as usize,
            width: 1920.0,
            height: 1080.0,
            rect,
            outline,
            line,
            text,
            measure,
            image,
            push_clip,
            pop_clip,
            canvas_create,
            canvas_update,
            canvas_draw,
            canvas_destroy,
            image_add,
            image_release,
            image_load_memory,
            image_draw_memory,
            image_release_memory,
            canvas_update_rect,
            canvas_draw_add: canvas_draw,
            circle,
            triangle,
            rect_gradient,
            draw_mesh,
        }
    }
}

fn rec<'a>(ctx: usize) -> &'a Recorder {
    // SAFETY: `ctx` is the `Recorder` that built the surface.
    unsafe { &*(ctx as *const Recorder) }
}

fn push(ctx: usize, op: Op) {
    rec(ctx).ops.borrow_mut().push(op);
}

fn path_of(p: Utf8) -> String {
    // SAFETY: the renderer passes a live `&str`.
    unsafe { p.text(4096) }.unwrap().to_owned()
}

unsafe extern "C" fn rect(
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
    push(ctx, Op::Rect);
}
unsafe extern "C" fn outline(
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
unsafe extern "C" fn line(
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
    push(ctx, Op::Line);
}
unsafe extern "C" fn text(
    ctx: usize,
    _: f32,
    _: f32,
    t: Utf8,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: i32,
) {
    push(ctx, Op::Text(path_of(t)));
}
unsafe extern "C" fn measure(_: usize, _: Utf8, _: f32, _: *mut f32, _: *mut f32) {}
unsafe extern "C" fn image(
    ctx: usize,
    p: Utf8,
    _: f32,
    _: f32,
    _: f32,
    h: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) -> i32 {
    push(
        ctx,
        Op::Image {
            path: path_of(p),
            h,
            additive: false,
        },
    );
    1
}
unsafe extern "C" fn image_add(
    ctx: usize,
    p: Utf8,
    _: f32,
    _: f32,
    _: f32,
    h: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
) -> i32 {
    push(
        ctx,
        Op::Image {
            path: path_of(p),
            h,
            additive: true,
        },
    );
    1
}
unsafe extern "C" fn push_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
unsafe extern "C" fn pop_clip(_: usize) {}
unsafe extern "C" fn canvas_create(_: usize, _: u32, _: u32) -> u32 {
    0
}
unsafe extern "C" fn canvas_update(_: usize, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
    0
}
unsafe extern "C" fn canvas_draw(
    _: usize,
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
    0
}
unsafe extern "C" fn canvas_destroy(_: usize, _: u32) {}
unsafe extern "C" fn image_release(ctx: usize, p: Utf8) -> i32 {
    push(ctx, Op::Release(path_of(p)));
    1
}
unsafe extern "C" fn image_load_memory(
    ctx: usize,
    key: u64,
    _: *const u8,
    _: usize,
    _: *mut u32,
    _: *mut u32,
) -> i32 {
    rec(ctx).decoded.borrow_mut().insert(key);
    push(ctx, Op::Load(key));
    1
}
unsafe extern "C" fn image_draw_memory(
    ctx: usize,
    key: u64,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    _: f32,
    additive: i32,
) -> i32 {
    if !rec(ctx).decoded.borrow().contains(&key) {
        return 0;
    }
    push(
        ctx,
        Op::DrawMemory {
            key,
            additive: additive != 0,
        },
    );
    1
}
unsafe extern "C" fn image_release_memory(ctx: usize, key: u64) -> i32 {
    rec(ctx).decoded.borrow_mut().remove(&key);
    push(ctx, Op::ReleaseMemory(key));
    1
}
unsafe extern "C" fn canvas_update_rect(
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
unsafe extern "C" fn circle(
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
    push(ctx, Op::Circle);
}
unsafe extern "C" fn triangle(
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
unsafe extern "C" fn rect_gradient(_: usize, _: f32, _: f32, _: f32, _: f32, _: *const [f32; 4]) {}
unsafe extern "C" fn draw_mesh(
    _: usize,
    _: u32,
    _: *const MeshVertex,
    _: usize,
    _: *const u32,
    _: usize,
) {
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&width.to_be_bytes());
    b.extend_from_slice(&height.to_be_bytes());
    b
}

const WHITE: u32 = 0xFFFF_FFFF;

#[test]
fn each_tick_replaces_the_previous_list_and_an_empty_tick_clears_it() {
    let c = Client::new(PathBuf::new(), PathBuf::new());
    let r = Recorder::default();
    let surface = r.surface();

    c.begin_tick();
    c.rect(1.0, 1.0, 10.0, 10.0, WHITE);
    c.line(0.0, 0.0, 5.0, 5.0, 2.0, WHITE);
    c.text("hi", 0.0, 0.0, 1.0, WHITE, 1);
    c.rect(1.0, 1.0, 10.0, 10.0, 0xFFFF_FF00);
    c.circle(f32::NAN, 0.0, 3.0, WHITE);
    assert!(!c.has_content(), "staging shows before the tick ends");
    c.commit_tick();
    assert!(c.has_content());
    c.render(&surface);
    c.render(&surface);
    let one = [Op::Rect, Op::Line, Op::Text("hi".into())];
    assert_eq!(
        r.take(),
        [one.as_slice(), one.as_slice()].concat(),
        "drawn on every frame until the next tick"
    );

    c.begin_tick();
    c.circle(5.0, 5.0, 3.0, WHITE);
    c.commit_tick();
    c.render(&surface);
    assert_eq!(r.take(), [Op::Circle]);

    c.begin_tick();
    for _ in 0..MAX_COMMANDS_PER_TICK + 10 {
        c.rect(0.0, 0.0, 1.0, 1.0, WHITE);
    }
    c.commit_tick();
    c.render(&surface);
    assert_eq!(r.take().len(), MAX_COMMANDS_PER_TICK);

    c.begin_tick();
    c.commit_tick();
    assert!(!c.has_content());
    c.render(&surface);
    assert!(r.take().is_empty());
}

#[test]
fn textures_are_jailed_shared_by_path_or_bytes_released_and_evicted_from_the_overlay() {
    let root = tempfile::tempdir().unwrap();
    let (mod_dir, data_dir, outside) = (
        root.path().join("mod"),
        root.path().join("data"),
        root.path().join("out"),
    );
    for dir in [&mod_dir, &data_dir, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(mod_dir.join("icon.png"), png(20, 10)).unwrap();
    std::fs::write(mod_dir.join("notes.txt"), b"not an image").unwrap();
    std::fs::write(data_dir.join("saved.png"), png(4, 4)).unwrap();
    std::fs::write(outside.join("x.png"), png(4, 4)).unwrap();
    let c = Client::new(mod_dir.clone(), data_dir.clone());
    let r = Recorder::default();
    let surface = r.surface();

    let icon = c.create_texture("icon.png");
    assert!(icon > 0);
    assert_eq!(c.create_texture(".\\icon.png"), icon);
    assert!(c.create_texture(data_dir.join("saved.png").to_str().unwrap()) > 0);
    for refused in [
        "../out/x.png",
        outside.join("x.png").to_str().unwrap(),
        "notes.txt",
        "missing.png",
        "",
    ] {
        assert_eq!(c.create_texture(refused), -1, "{refused}");
    }
    let mem = c.create_texture_memory(&png(8, 8));
    assert!(mem > 0);
    assert_eq!(c.create_texture_memory(&png(8, 8)), mem);
    assert_eq!(c.create_texture_memory(b"garbage"), -1);

    c.begin_tick();
    c.draw_image(icon, 0.0, 0.0, 40.0, 0.0, 1.0);
    c.draw_image_add(mem, 0.0, 0.0, 8.0, 8.0, WHITE);
    c.commit_tick();
    c.render(&surface);
    let ops = r.take();
    let icon_path = mod_dir
        .join("icon.png")
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        ops[0],
        Op::Image {
            path: icon_path.clone(),
            h: 20.0,
            additive: false
        },
        "height kept to aspect"
    );
    let Op::Load(key) = ops[1] else {
        panic!("memory texture not decoded: {ops:?}")
    };
    assert_eq!(
        ops[2..],
        [Op::DrawMemory {
            key,
            additive: true
        }]
    );
    c.render(&surface);
    assert_eq!(
        r.take()[1],
        Op::DrawMemory {
            key,
            additive: true
        },
        "decoded once, then drawn from cache"
    );

    assert!(c.release_texture(icon));
    assert!(!c.release_texture(icon));
    assert!(c.release_texture(mem));
    assert!(!c.release_texture(0) && !c.release_texture(-1));
    c.render(&surface);
    assert_eq!(
        r.take(),
        [Op::Release(icon_path), Op::ReleaseMemory(key)],
        "released ids are skipped and evicted"
    );
    assert_eq!(c.create_texture("icon.png"), icon, "freed slot reused");

    c.close();
    assert!(!c.has_content());
    c.render(&surface);
    assert_eq!(r.take().len(), 2, "close evicts every texture");
}
