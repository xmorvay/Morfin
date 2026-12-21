// Shared native SettingsVM layout, binding and widget lifetime logic.
const VT_SETTINGS_APP_RVA: usize = 0x61b31e0;
const SLOT_SETTINGS_ON_EXIT: usize = 12; // +0x60
const FN_SETTINGS_ON_EXIT_RVA: usize = 0x2350ec0;
const SLOT_SETTINGS_UPDATE: usize = 19; // +0x98
const FN_SETTINGS_UPDATE_RVA: usize = 0x2350ff0;
const SETTINGS_APP_STATE: usize = 0x22;
const SETTINGS_APP_ACTIVE: u8 = 2;
const SETTINGS_VM: usize = 0x80;
const SETTINGS_VM_FOCUSED_ROW: usize = 0x1b70;

const FN_CTEXT_GET_RVA: usize = 0x375d280;
const FN_UIFLOW_TRIGGER_EVENT_RVA: usize = 0x4043390;
const FN_POPULATE_TABS_RVA: usize = 0x23a5590;
const FN_POPULATE_FOR_TAB_RVA: usize = 0x239d470;
const FN_SELECT_TAB_RVA: usize = 0x239d1b0;
// Reads the focused row's title, description and grey-out reason into the panel; the title calls it on each focus move.
const FN_REFRESH_INFO_RVA: usize = 0x239b480;
const FN_RESTORE_FOCUSED_RVA: usize = 0x23a70b0;
const FN_RESTORE_ALL_UI_RVA: usize = 0x23ad1c0;
const FN_RESTORE_TAB_UI_RVA: usize = 0x23accd0;
const FN_RESTORE_ALL_CONFIRM_RVA: usize = 0x23a6f10;
const FN_RESTORE_ALL_RVA: usize = 0x2399be0;
const FN_RESTORE_SINGLE_RVA: usize = 0x239ab60;

const FN_CLEAR_TABS_RVA: usize = 0x5999fc0;
const FN_GET_DB_MGR_RVA: usize = 0x0787a40;
const FN_RESET_TAB_IDX_RVA: usize = 0x038ab60;
const FN_ADD_TAB_RVA: usize = 0x23a5790;

const FN_GET_OR_CREATE_SEC_RVA: usize = 0x239e120;
const FN_GROW_PTR_ARRAY_RVA: usize = 0x22be480;
const FN_FINALIZE_SECTIONS_RVA: usize = 0x239e0a0;
const FN_SET_TOTAL_ROWS_RVA: usize = 0x230f020;
const FN_NOTIFY_COUNT_RVA: usize = 0x5a0eca0;

const FN_PUSH_BOOL_RVA: usize = 0x239eee0;
const FN_PUSH_INT_RVA: usize = 0x23a38e0;
const FN_PUSH_FLOAT_RVA: usize = 0x23a3fa0;

const VT_FWUI_TEXT_RVA: usize = 0x61a2c90;
const FN_GET_LAYOUT_SIZE_RVA: usize = 0x593e30;

const FN_BASE_QI_RVA: usize = 0x239ef20;
const FN_REG_QI_RVA: usize = 0x23a34a0;
const FN_REG_IS_TYPE_RVA: usize = 0x23a34d0;
const FN_REG_GET_TYPE_RVA: usize = 0x23a3510;
const FN_REG_S05_RVA: usize = 0x23a3530;
const FN_REG_S06_RVA: usize = 0x22fbba0;

const FN_BASE_IS_TYPE_RVA: usize = 0x239ee10;
const FN_BASE_GET_TYPE_RVA: usize = 0x239ee40;
const FN_BASE_S05_RVA: usize = 0x018ab70;
const FN_BASE_S06_RVA: usize = 0x224d620;
const FN_RET_VOID_RVA: usize = 0x0004380;

const FN_PAR_BOOL_RVA: usize = 0x2381810;
const FN_PAR_FLOAT_RVA: usize = 0x23818e0;
const FN_PAR_INT32_RVA: usize = 0x2381c20;
const FN_PAR_ACTION_RVA: usize = 0x239f9b0;

const FN_VT08_S1_RVA: usize = 0x239eca0;
const FN_VT08_S2_RVA: usize = 0x0426320;
const FN_VT08_S3_RVA: usize = 0x001cef0;
const FN_VT08_S4_RVA: usize = 0x239ecb0;

const FN_VT10_S1_RVA: usize = 0x239eb80;
const FN_VT10_S2_RVA: usize = 0x2221120;
const FN_VT10_S3_RVA: usize = 0x239eb90;
const FN_VT10_S4_RVA: usize = 0x2221120;
const FN_VT10_S5_RVA: usize = 0x0004810;
const FN_VT10_S6_RVA: usize = 0x0004380;
const FN_VT10_S7_RVA: usize = 0x0004810;

const TAB_LAYOUT_LIST: u32 = 0xe4df46d5;
const TAB_RESET_PROP_HASH: u32 = 0xb565da65;
const SETTINGS_PAGE_HEADER_HASH: u32 = 0x7021d371;

/// The title sorts a section's rows by priority, descending.
const FIRST_PRIORITY: u32 = 1000;

const TPL_BOOL: u32 = 0x21fd55a2;
const TPL_FLOAT: u32 = 0x80f3187a;
const TPL_INT: u32 = 0xe87016bd;
const TPL_ACTION: u32 = 0x19dc391b;

const FMT_BOOL_ON_OFF: u32 = 0x471b54f1;
const FMT_FLOAT_STD: u32 = 0x0d2a5170;

const PROP_ENABLED_VIS: u32 = 0x769b5cd3;
const PROP_ENABLED: u32 = 0x654f7df1;
const PROP_VALUE: u32 = 0xf4e53011;
const PROP_VAL_MINUS_MIN: u32 = 0x3dbcf2f4;
const PROP_MAX_MINUS_MIN: u32 = 0x3790f4f2;

const TAB_GENERAL_ID: u32 = 0x5056_1007;
const TAB_DISPLAY_ID: u32 = 0x5056_1001;
const TAB_GRAPHICS_ID: u32 = 0x5056_1003;
const TAB_ADVANCED_ID: u32 = 0x5056_1005;
const TAB_MODS_ID: u32 = 0x5056_1006;
const TAB_INPUT_ID: u32 = 0x5056_1009;
const TAB_OVERLAYS_ID: u32 = 0x5056_100b;

// Graphics strings, each base plus an index: the group of a tab and section title, the row of a title and description.
const H_GFX_GROUP: u32 = 0x5058_0000;
const H_GFX_TITLE: u32 = 0x5059_0000;
const H_GFX_DESC: u32 = 0x505a_0000;

fn peek_cstr_bytes(addr: usize, max_len: usize) -> Option<Vec<u8>> {
    if addr < 0x10000 || max_len == 0 {
        return None;
    }
    let first_page_rem = 4096 - (addr & 0xfff);
    let first_chunk = max_len.min(first_page_rem);
    let mut buf = sys::peek(addr, first_chunk)?;
    if buf.contains(&0) || first_chunk >= max_len {
        return Some(buf);
    }
    if let Some(rest) = sys::peek(addr + first_chunk, max_len - first_chunk) {
        buf.extend_from_slice(&rest);
    }
    Some(buf)
}

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static PENGVIN_PAGE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SETTINGS_ACCEPT_APP: AtomicUsize = AtomicUsize::new(0);

static ACTIVE_TAB_ID: AtomicU32 = AtomicU32::new(0);
static PENDING_UI_REFRESH: AtomicBool = AtomicBool::new(false);
static PENDING_INFO_REFRESH: AtomicBool = AtomicBool::new(false);
/// Updates left until the steppers are pushed again, restarted by every new row binding; 0 when none is due.
static REPOLL_IN: AtomicU32 = AtomicU32::new(0);
// A bound row's value is labelled only once its title is read and its widget laid out: push it again, then once more.
const REPOLL_PASS_UPDATES: u32 = 4;
static PAGE_OPEN_COUNT: AtomicU64 = AtomicU64::new(0);

static ORIG_ON_EXIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_CTEXT_GET: AtomicUsize = AtomicUsize::new(0);
static ORIG_UIFLOW_TRIGGER: AtomicUsize = AtomicUsize::new(0);
static ORIG_POPULATE_TABS: AtomicUsize = AtomicUsize::new(0);
static ORIG_POPULATE_FOR_TAB: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL_UI: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_TAB_UI: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL_CONFIRM: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_SINGLE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Bool,
    Float,
    Int,
    Action,
}

/// Indexed by `vm + 0x1b70`, the focused 0-based row index.
static ACTIVE_TAB_ITEMS: Mutex<Vec<(u32, usize, ItemKind)>> = Mutex::new(Vec::new());

/// `row_container_node -> sid`; the node is the single-row container (`w >= 1200 && 80 <= h <= 220`), never the shared `SettingsList`.
static ROW_SID_MAP: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

/// `(title_fwuiText_node, sid)` pairs: Scaleform calls `ApplyText` on row titles before layout sizes the containers, so `ROW_SID_MAP` resolves from these later.
static ROW_TITLE_NODES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
/// Stepper numerators met on PengVIn rows, each with the "/" and total nodes hidden beside it.
static COUNTERS: Mutex<Vec<(usize, Option<[usize; 2]>)>> = Mutex::new(Vec::new());

/// The rows of the tab on screen, as `title_row` reads them.
static TAB_TITLES: Mutex<Vec<(&[u8], Option<u32>)>> = Mutex::new(Vec::new());

static mut VT_BASE_08: [usize; 5] = [0; 5];
static mut VT_BASE_10: [usize; 8] = [0; 8];
static mut VT_BOOL_MAIN: [usize; 10] = [0; 10];
static mut VT_BOOL_OBS: [usize; 2] = [0; 2];
static mut VT_FLOAT_MAIN: [usize; 10] = [0; 10];
static mut VT_FLOAT_OBS: [usize; 2] = [0; 2];
static mut VT_INT_MAIN: [usize; 10] = [0; 10];
static mut VT_INT_OBS: [usize; 2] = [0; 2];
static mut VT_ACTION_MAIN: [usize; 10] = [0; 10];

#[repr(C)]
struct SectionKey {
    hash: u32,
    sort_order: u32,
}

#[repr(C)]
struct SectionVec {
    cap: u32,
    count: u32,
    items: *mut *mut u8,
    title_hash: u32,
    sort_order: u32,
    has_visible: u8,
    _pad: [u8; 7],
}

#[repr(C)]
struct PengItemHeader {
    vt0: *const usize,      // +0x00
    vt08: *const usize,     // +0x08
    vt10: *const usize,     // +0x10
    priority: u32,          // +0x18
    title_hash: u32,        // +0x1c
    desc_hash: u32,         // +0x20
    preview_hash: u32,      // +0x24
    disabled_hash: u32,     // +0x28
    action_hash: u32,       // +0x2c
    extra_hash: u32,        // +0x30
    template_hash: u32,     // +0x34
    state: u8,              // +0x38 (0=normal, 1=disabled/greyed out, 2=hidden)
    cached_vis: u8,         // +0x39
    cached_enabled: u8,     // +0x3a
    _pad3b: [u8; 5],        // +0x3b..0x40
    /// +0x40..0x58: the native setting row's binding pointers, copied in by its constructor.
    /// visitor at `game+0x239b8d0`, taken when SettingsVM+0x370 is set, as it was from the pause
    /// menu): they must stay zero here. A setting ID at +0x40 crashed opening the page (read at `1 + 8`).
    _native40: [u64; 3],
    format_hash: u32,       // +0x58
    _pad5c: u32,            // +0x5c
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FwuiPath {
    ptr: *const u32,
    len: usize,
    data: [u32; 48],
    count: i32,
    _pad: u32,
}

impl Default for FwuiPath {
    fn default() -> Self {
        Self { ptr: std::ptr::null(), len: 0, data: [0; 48], count: 0, _pad: 0 }
    }
}

unsafe fn copy_fwui_path(src_addr: usize, dst: &mut FwuiPath) -> bool {
    if src_addr < 0x10000 {
        return false;
    }
    if src_addr == (dst as *const FwuiPath) as usize {
        dst.ptr = dst.data.as_ptr();
        return true;
    }
    let src = unsafe { &*(src_addr as *const FwuiPath) };
    let n = src.len.min(48);
    dst.data = [0; 48];
    if n > 0 && !src.ptr.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(src.ptr, dst.data.as_mut_ptr(), n); }
    }
    dst.len = n;
    dst.count = n as i32;
    dst.ptr = dst.data.as_ptr();
    true
}

#[repr(C)]
struct PengBoolItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: u8,
    min: u8,
    max: u8,
    step: u8,
    val_minus_min: u8,
    max_minus_min: u8,
    _pad6e: [u8; 2],
    has_path: u8,
    _pad71: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengFloatItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    val_minus_min: f32,
    max_minus_min: f32,
    has_path: u8,
    _pad81: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengIntItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    val_minus_min: i32,
    max_minus_min: i32,
    has_path: u8,
    _pad81: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengActionItem {
    hdr: PengItemHeader,
}

const _: () = {
    assert!(std::mem::size_of::<PengItemHeader>() == 0x60);
    assert!(std::mem::offset_of!(PengItemHeader, _native40) == 0x40);
    assert!(std::mem::offset_of!(PengBoolItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengBoolItem, value) == 0x68);
    assert!(std::mem::offset_of!(PengFloatItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengFloatItem, value) == 0x68);
    assert!(std::mem::offset_of!(PengIntItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengIntItem, value) == 0x68);
};

pub fn is_active() -> bool {
    PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire)
}

/// The row of the tab on screen titled `s`, with its setting if `override_choice_text` rewrites its values.
fn title_row(rows: &[(&[u8], Option<u32>)], s: &str) -> Option<Option<u32>> {
    rows.iter()
        .find(|(title, _)| title.strip_suffix(b"\0") == Some(s.as_bytes()))
        .map(|&(_, sid)| sid)
}

/// Records the setting of the row a node shows; widgets are recycled, so a node showing a row without one forgets it.
fn note_row(map: &mut Vec<(usize, u32)>, node: usize, sid: Option<u32>) {
    match (map.iter().position(|e| e.0 == node), sid) {
        (Some(at), Some(sid)) => map[at].1 = sid,
        (Some(at), None) => {
            map.remove(at);
        }
        (None, Some(sid)) => {
            if map.len() >= 128 {
                map.drain(0..32);
            }
            map.push((node, sid));
        }
        (None, None) => {}
    }
}

fn is_stepper_numerator(node: usize) -> bool {
    let Some(parent) = read64(node + 0x70) else { return false };
    if parent < 0x10000 {
        return false;
    }
    let nch = read32(parent + 0x16c).unwrap_or(0);
    let ch = read64(parent + 0x170).unwrap_or(0);
    if nch < 3 || ch < 0x10000 {
        return false;
    }
    if read64(ch).unwrap_or(0) != node {
        return false;
    }
    let c1 = read64(ch + 8).unwrap_or(0);
    let c2 = read64(ch + 16).unwrap_or(0);
    let vt1 = read64(c1).and_then(rva_if_image).unwrap_or(0);
    let vt2 = read64(c2).and_then(rva_if_image).unwrap_or(0);
    vt1 == VT_FWUI_TEXT_RVA && vt2 == VT_FWUI_TEXT_RVA
}

fn note_counter(counters: &mut Vec<(usize, Option<[usize; 2]>)>, node: usize) {
    if !counters.iter().any(|counter| counter.0 == node) {
        counters.push((node, None));
    }
}

/// Hides the total of each numerator on a PengVIn row and shows it again once its widget is on another row.
/// `look_up` gives whether it is on one and its total's nodes, or None for a node that is no numerator any more.
fn update_counters(
    counters: &mut Vec<(usize, Option<[usize; 2]>)>,
    look_up: impl Fn(usize) -> Option<(bool, [usize; 2])>,
    mut set_visible: impl FnMut(usize, bool),
) {
    counters.retain_mut(|(numerator, hidden)| {
        let found = look_up(*numerator);
        let hide = found.and_then(|(graphics, total)| graphics.then_some(total));
        // Shown by the nodes remembered from hiding them: a numerator that fails the lookup no longer leads there.
        if *hidden != hide {
            (*hidden).into_iter().flatten().for_each(|node| set_visible(node, true));
        }
        hide.into_iter().flatten().for_each(|node| set_visible(node, false));
        *hidden = hide;
        found.is_some()
    });
}

/// Judged by the exact row alone, so a counter outside any row, like the list's own, is never hidden.
fn counter_on_own_row(node: usize) -> Option<(bool, [usize; 2])> {
    if read64(node).and_then(rva_if_image) != Some(VT_FWUI_TEXT_RVA) || !is_stepper_numerator(node) {
        return None;
    }
    let children = read64(node + 0x70).and_then(|parent| read64(parent + 0x170))?;
    let total = [read64(children + 8)?, read64(children + 16)?];
    let row = find_exact_row_node(node);
    let map = ROW_SID_MAP.lock().ok()?;
    Some((map.iter().any(|&(of, _)| Some(of) == row), total))
}

/// Shows or hides a counter's "/" or total; the arrows step the item, which this leaves alone.
fn set_total_node_visible(node: usize, visible: bool) {
    // A remembered address may since hold something else.
    if read64(node).and_then(rva_if_image) == Some(VT_FWUI_TEXT_RVA) {
        super::menu::set_node_visible(node, visible);
    }
}

/// Brings every noted total in line with its row; `hide` false shows them all.
fn sync_totals(hide: bool) {
    // Taken out of the lock: showing a node runs title code, which may draw a text and note a counter.
    let Ok(mut counters) = COUNTERS.lock().map(|mut counters| std::mem::take(&mut *counters)) else { return };
    let look_up = |node| counter_on_own_row(node).map(|(own, total)| (own && hide, total));
    update_counters(&mut counters, look_up, set_total_node_visible);
    if let Ok(mut kept) = COUNTERS.lock() {
        for (node, _) in std::mem::replace(&mut *kept, counters) {
            note_counter(&mut kept, node);
        }
    }
}

/// Stops before the shared `SettingsList` (`h > 220`) so two rows never share a key in `ROW_SID_MAP`.
fn find_exact_row_node(node: usize) -> Option<usize> {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || node < 0x10000 {
        return None;
    }
    let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
        unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
    let mut cur = node;
    for _ in 0..12 {
        let p = read64(cur + 0x70)?;
        if p < 0x10000 || p == cur {
            break;
        }
        let sz_ptr = get_sz(p);
        if !sz_ptr.is_null() {
            let sz = unsafe { *sz_ptr };
            if sz[0] >= 1200.0 && (80.0..=220.0).contains(&sz[1]) {
                return Some(p);
            }
            if sz[1] > 260.0 {
                break;
            }
        }
        cur = p;
    }
    None
}

fn row_ancestors_of(node: usize) -> ([usize; 8], usize) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let get_sz: Option<extern "win64" fn(usize) -> *const [f32; 2]> = if base != 0 {
        Some(unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> *const [f32; 2]>(base + FN_GET_LAYOUT_SIZE_RVA) })
    } else {
        None
    };
    let mut out = [0usize; 8];
    let mut len = 0usize;
    let mut cur = node;
    for _ in 0..8 {
        let Some(p) = read64(cur + 0x70) else { break };
        if p < 0x10000 || p == cur {
            break;
        }
        if let Some(f) = get_sz {
            let sz_ptr = f(p);
            if !sz_ptr.is_null() {
                let sz = unsafe { *sz_ptr };
                if sz[1] > 260.0 {
                    break;
                }
            }
        }
        out[len] = p;
        len += 1;
        cur = p;
    }
    (out, len)
}

fn resolve_pending_title_rows() {
    let titles: Vec<(usize, u32)> = ROW_TITLE_NODES
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    if titles.is_empty() {
        return;
    }
    for (tnode, sid) in titles {
        if let Some(row) = find_exact_row_node(tnode)
            && let Ok(mut map) = ROW_SID_MAP.lock() {
                note_row(&mut map, row, Some(sid));
            }
    }
}

/// Needs at least 2 distinct row titles registered, so a shared multi-row container is ambiguous rather than a wrong label.
fn find_row_sid_by_lca(num_node: usize) -> Option<u32> {
    let titles: Vec<(usize, u32)> = ROW_TITLE_NODES
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    if titles.len() < 2 {
        return None;
    }
    let first_sid = titles[0].1;
    if !titles.iter().any(|t| t.1 != first_sid) {
        return None;
    }
    let (num_anc, num_len) = row_ancestors_of(num_node);
    for &cand in &num_anc[..num_len.min(5)] {
        let mut matched_sid: Option<u32> = None;
        let mut ambiguous = false;
        for &(tnode, sid) in &titles {
            let (t_anc, t_len) = row_ancestors_of(tnode);
            if t_anc[..t_len.min(5)].contains(&cand) {
                if let Some(prev) = matched_sid {
                    if prev != sid {
                        ambiguous = true;
                        break;
                    }
                } else {
                    matched_sid = Some(sid);
                }
            }
        }
        if ambiguous {
            return None;
        }
        if let Some(sid) = matched_sid {
            return Some(sid);
        }
    }
    None
}

/// The setting of the row `node` is in, from the row titles seen so far.
fn row_sid(node: usize) -> Option<u32> {
    resolve_pending_title_rows();
    if let Some(row) = find_exact_row_node(node)
        && let Ok(map) = ROW_SID_MAP.lock()
        && let Some(&(_, sid)) = map.iter().find(|e| e.0 == row)
    {
        return Some(sid);
    }
    find_row_sid_by_lca(node)
}

#[inline]
unsafe fn push_bool(cached: *mut u8, val: u8, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut u8, u8, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_BOOL_RVA) };
    f(cached, val, path, prop_hash);
}

#[inline]
unsafe fn push_int(cached: *mut i32, val: i32, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut i32, i32, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_INT_RVA) };
    f(cached, val, path, prop_hash);
}

#[inline]
unsafe fn push_float(cached: *mut f32, val: f32, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut f32, f32, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_FLOAT_RVA) };
    f(cached, val, path, prop_hash);
}

unsafe extern "win64" fn noop_dtor(this: usize, _flags: u32) -> usize { this }
unsafe extern "win64" fn noop_sync(_this: usize) {}

unsafe extern "win64" fn eval_visibility(this: *mut PengItemHeader) -> u8 {
    let st = unsafe { (*this).state };
    u8::from(st != 2)
}

unsafe extern "win64" fn dtor_bool(this: *mut PengBoolItem, flags: u32) -> *mut PengBoolItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_float(this: *mut PengFloatItem, flags: u32) -> *mut PengFloatItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_int(this: *mut PengIntItem, flags: u32) -> *mut PengIntItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_action(this: *mut PengActionItem, flags: u32) -> *mut PengActionItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}

/// Where a value row keeps the widget path it pushes to; action rows push none.
unsafe fn binding<'a>(ptr: usize, kind: ItemKind) -> Option<(&'a mut u8, &'a mut FwuiPath)> {
    unsafe {
        match kind {
            ItemKind::Bool => {
                let item = &mut *(ptr as *mut PengBoolItem);
                Some((&mut item.has_path, &mut item.saved_path))
            }
            ItemKind::Float => {
                let item = &mut *(ptr as *mut PengFloatItem);
                Some((&mut item.has_path, &mut item.saved_path))
            }
            ItemKind::Int => {
                let item = &mut *(ptr as *mut PengIntItem);
                Some((&mut item.has_path, &mut item.saved_path))
            }
            ItemKind::Action => None,
        }
    }
}

/// Widgets are recycled, so a binding takes its path from any other row, which then pushes nothing; true when new.
unsafe fn claim_path(items: &[(u32, usize, ItemKind)], owner: usize, kind: ItemKind, src: usize) -> bool {
    unsafe {
        let Some((has_path, path)) = binding(owner, kind) else { return false };
        let before = (*has_path != 0).then_some((path.data, path.len));
        if !copy_fwui_path(src, path) {
            return false;
        }
        *has_path = 1;
        if before == Some((path.data, path.len)) {
            return false;
        }
        for &(_, other, kind) in items {
            if other != owner
                && path.len > 0
                && let Some((has_other, taken)) = binding(other, kind)
                && *has_other != 0
                && (taken.data, taken.len) == (path.data, path.len)
            {
                *has_other = 0;
            }
        }
        true
    }
}

unsafe fn bind_row(owner: usize, kind: ItemKind, path: usize) {
    let items = ACTIVE_TAB_ITEMS.lock().map(|v| v.clone()).unwrap_or_default();
    if unsafe { claim_path(&items, owner, kind, path) } {
        REPOLL_IN.store(2 * REPOLL_PASS_UPDATES, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn make_header(
    vt0: *const usize,
    title_hash: u32,
    desc_hash: u32,
    preview_hash: u32,
    disabled_hash: u32,
    template_hash: u32,
    format_hash: u32,
    disabled: bool,
) -> PengItemHeader {
    PengItemHeader {
        vt0,
        vt08: (&raw const VT_BASE_08) as *const usize,
        vt10: (&raw const VT_BASE_10) as *const usize,
        priority: 0,
        title_hash,
        desc_hash,
        preview_hash,
        disabled_hash: if disabled { disabled_hash } else { 0 },
        action_hash: 0,
        extra_hash: 0,
        template_hash,
        state: u8::from(disabled),
        cached_vis: u8::from(!disabled),
        cached_enabled: u8::from(!disabled),
        _pad3b: [0; 5],
        _native40: [0; 3],
        format_hash,
        _pad5c: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn new_int_item(
    title: u32,
    desc: u32,
    sid: u32,
    val: i32,
    min: i32,
    max: i32,
    step: i32,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let b = Box::new(PengIntItem {
        hdr: make_header(
            (&raw const VT_INT_MAIN) as *const usize,
            title, desc, 0, disabled_reason, TPL_INT, 0, disabled,
        ),
        vt60: (&raw const VT_INT_OBS) as *const usize,
        value: val, min, max, step,
        val_minus_min: val.saturating_sub(min), max_minus_min: max.saturating_sub(min),
        has_path: 0, _pad81: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}


unsafe fn push_item_to_section(base: usize, sec: *mut SectionVec, item: *mut u8) {
    unsafe {
        if !item.is_null() {
            let hdr = &*(item as *const PengItemHeader);
            let (kind, sid) = if hdr.template_hash == TPL_BOOL {
                (ItemKind::Bool, (*(item as *const PengBoolItem)).setting_id)
            } else if hdr.template_hash == TPL_FLOAT {
                (ItemKind::Float, (*(item as *const PengFloatItem)).setting_id)
            } else if hdr.template_hash == TPL_INT {
                (ItemKind::Int, (*(item as *const PengIntItem)).setting_id)
            } else {
                (ItemKind::Action, 0)
            };
            if let Ok(mut list) = ACTIVE_TAB_ITEMS.lock() {
                list.push((sid, item as usize, kind));
            }
            if let Some(title) = own_text(hdr.title_hash)
                && let Ok(mut rows) = TAB_TITLES.lock() {
                    rows.push((title, (rewrites_choice(kind, sid)).then_some(sid)));
                }
            // Push order is display order, which the focused row index into `ACTIVE_TAB_ITEMS` relies on.
            (*item.cast::<PengItemHeader>()).priority = FIRST_PRIORITY - (*sec).count;
        }
        let s = &mut *sec;
        if s.count >= s.cap {
            let add = if s.count >= 2 { s.count >> 1 } else { 1 };
            let new_cap = s.count + add;
            let grow: extern "win64" fn(*mut SectionVec, u32) =
                std::mem::transmute(base + FN_GROW_PTR_ARRAY_RVA);
            grow(sec, new_cap);
        }
        let idx = s.count as usize;
        s.count += 1;
        if !s.items.is_null() {
            *s.items.add(idx) = item;
        }
    }
}

unsafe fn repoll_active_tab_steppers() {
    resolve_pending_title_rows();
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut repolled = 0usize;
    for (_sid, ptr, kind) in snapshot {
        if kind != ItemKind::Int || ptr < 0x10000 {
            continue;
        }
        unsafe {
            let item = &mut *(ptr as *mut PengIntItem);
            if item.has_path != 0 {
                item.saved_path.ptr = item.saved_path.data.as_ptr();
                let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                // Force a real value diff so the title's binding re-runs `fwuiText::ApplyText`.
                item.value = item.value.wrapping_add(1);
                item.val_minus_min = item.val_minus_min.wrapping_add(1);
                push_binding_int(ptr as *mut PengIntItem, path_ptr);
                repolled += 1;
            }
        }
    }
    if repolled > 0 {
        let mapped = ROW_SID_MAP.lock().map(|m| m.len()).unwrap_or(0);
        let titles = ROW_TITLE_NODES.lock().map(|t| t.len()).unwrap_or(0);
        super::log(&format!(
            "[PengVIn] repolled {repolled} stepper(s) on tab={:#x} (titles={titles}, rows={mapped})",
            ACTIVE_TAB_ID.load(Ordering::Relaxed)
        ));
    }
}

unsafe extern "win64" fn hk_restore_focused(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_focused_item(vm, "RESTORE DEFAULT (X/F)");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore focused callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_FOCUSED.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all_ui(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE TAB (Space/Y)");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore all UI callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL_UI.load(Ordering::Acquire)) };
    orig(vm);
}

/// Restore Tab action (`0x23accd0`) -> resets ONLY settings on the current PengVIn tab!
unsafe extern "win64" fn hk_restore_tab_ui(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE TAB");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore tab UI callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_TAB_UI.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all_confirm(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE ALL CONFIRM (Space)");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL_CONFIRM.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE ALL (Tab)");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_single(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_focused_item(vm, "RESTORE DEFAULT");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_SINGLE.load(Ordering::Acquire)) };
    orig(vm);
}
