//! native pause settings for the temporary Windows backend.
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64, rva_if_image};
use super::sys;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
include!("page_common.rs");

pub fn override_choice_text(node: usize, text_addr: usize) -> Option<&'static [u8]> {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) || node < 0x10000 || text_addr < 0x10000 {
        return None;
    }
    let b = peek_cstr_bytes(text_addr, 256)?;
    let len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = std::str::from_utf8(&b[..len]).ok()?.trim();
    if s.is_empty() {
        return None;
    }

    let titled = TAB_TITLES.lock().ok().and_then(|rows| title_row(&rows, s));
    if let Some(sid) = titled {
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            note_row(&mut titles, node, sid);
        }
        if let Some(row) = find_exact_row_node(node)
            && let Ok(mut map) = ROW_SID_MAP.lock()
        {
            note_row(&mut map, row, sid);
        }
        return None;
    }

    let num: usize = s.parse().ok()?;
    if !(1..=256).contains(&num) || !is_stepper_numerator(node) {
        return None;
    }
    let label = lookup_stepper_label(row_sid(node)?, num)?;
    if let Ok(mut counters) = COUNTERS.lock() {
        note_counter(&mut counters, node);
    }
    Some(label)
}

unsafe extern "win64" fn push_binding_int(this: *mut PengIntItem, path: usize) {
    unsafe {
        bind_row(this as usize, ItemKind::Int, path);
        let item = &mut *this;
        let val = selected(item.setting_id).unwrap_or(item.value);
        let val = val.clamp(item.min, item.max);
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_int(&mut item.value, val, path, PROP_VALUE);
        let vmin = item.value.saturating_sub(item.min);
        push_int(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = item.max.max(item.value).saturating_sub(item.min);
        push_int(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}
unsafe extern "win64" fn on_changed_int(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengIntItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value.clamp(item.min, item.max);

    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = v.saturating_sub(item.min);
        unsafe {
            push_int(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN);
        }
    }

    set_value(item.setting_id, v);
}
unsafe extern "win64" fn hk_populate_tabs(vm: usize) {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        let orig: extern "win64" fn(usize) =
            unsafe { std::mem::transmute(ORIG_POPULATE_TABS.load(Ordering::Acquire)) };
        orig(vm);
        return;
    }

    let base = GAME_BASE.load(Ordering::Relaxed);
    unsafe {
        let clear_tabs: extern "win64" fn(usize) = std::mem::transmute(base + FN_CLEAR_TABS_RVA);
        clear_tabs(vm + 0xed8);

        let get_db_mgr: extern "win64" fn() -> usize =
            std::mem::transmute(base + FN_GET_DB_MGR_RVA);
        let db_mgr = get_db_mgr();
        let prop_hash = TAB_RESET_PROP_HASH;
        let reset_idx: extern "win64" fn(usize, i32, usize, usize, *const u32) =
            std::mem::transmute(base + FN_RESET_TAB_IDX_RVA);
        reset_idx(vm + 0x1b6c, -1, db_mgr, vm + 0xe00, &prop_hash);

        let add_tab: extern "win64" fn(usize, *const u32, u32, u32, u32) =
            std::mem::transmute(base + FN_ADD_TAB_RVA);
        for (tab_id, title_hash) in TABS.iter().map(|&(id, _)| (id, id + 0x1000)) {
            add_tab(vm, &tab_id, title_hash, title_hash, TAB_LAYOUT_LIST);
        }
    }
    morfin_host_hle::morfin_shortcut::settings(true);
    super::theme::tint_background();
    SETTINGS_ACCEPT_APP.store(vm - SETTINGS_VM, Ordering::Release);
    super::log("Morfin SettingsVM tabs populated");
}
unsafe extern "win64" fn hk_populate_for_tab(items: usize, tab_id_ptr: *const u32) {
    let orig: extern "win64" fn(usize, *const u32) =
        unsafe { std::mem::transmute(ORIG_POPULATE_FOR_TAB.load(Ordering::Acquire)) };
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        orig(items, tab_id_ptr);
        return;
    }
    let tab_id = if tab_id_ptr.is_null() {
        0
    } else {
        unsafe { *tab_id_ptr }
    };

    // hide the tab from the input poll before native code frees its rows.
    ACTIVE_TAB_ID.swap(0, Ordering::AcqRel);
    if let Ok(mut items_vec) = ACTIVE_TAB_ITEMS.lock() {
        items_vec.clear();
    }
    if let Ok(mut rows) = TAB_TITLES.lock() {
        rows.clear();
    }
    // before the next tab's rows take these widgets; the ones that stay PengVIn rows are hidden again.
    sync_totals(false);
    let zero: u32 = 0;
    orig(items, &zero);
    if tab_id == 0 {
        return;
    }

    clear_rows();
    let base = GAME_BASE.load(Ordering::Relaxed);
    unsafe {
        std::ptr::write_volatile((items + 0x22c) as *mut u32, tab_id);
        let get_sec: extern "win64" fn(usize, *const SectionKey) -> *mut SectionVec =
            std::mem::transmute(base + FN_GET_OR_CREATE_SEC_RVA);
        let sec = get_sec(
            items,
            &SectionKey {
                hash: tab_id + 0x1000,
                sort_order: 10,
            },
        );
        if sec.is_null() {
            return;
        }
        for (i, row) in rows().iter().enumerate().filter(|(_, r)| r.tab == tab_id) {
            let sid = i as u32 + 1;
            let item = new_int_item(
                H_GFX_TITLE + sid,
                H_GFX_DESC + sid,
                sid,
                selected(sid).unwrap_or(0),
                0,
                row.labels.len() as i32 - 1,
                1,
                row.locked,
                0,
            );
            push_item_to_section(base, sec, item);
        }
        super::log(&format!("Morfin tab {tab_id:x} rows {}", (*sec).count));
        let finalize: extern "win64" fn(usize, *mut u32) -> u32 =
            std::mem::transmute(base + FN_FINALIZE_SECTIONS_RVA);
        let mut vis_items: u32 = 0;
        let mut total_rows = finalize(items, &mut vis_items);
        if total_rows >= 2 {
            total_rows -= 1;
        }
        let set_rows: extern "win64" fn(usize, u32) =
            std::mem::transmute(base + FN_SET_TOTAL_ROWS_RVA);
        set_rows(items, total_rows);

        let notify_cnt: extern "win64" fn(usize, u32, u32) =
            std::mem::transmute(base + FN_NOTIFY_COUNT_RVA);
        notify_cnt(items + 0x228, vis_items, 0);
    }
    ACTIVE_TAB_ID.store(tab_id, Ordering::Release);
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);

    unsafe {
        VT_BASE_08 = [
            noop_dtor as *const () as usize,
            base + FN_VT08_S1_RVA,
            base + FN_VT08_S2_RVA,
            base + FN_VT08_S3_RVA,
            base + FN_VT08_S4_RVA,
        ];
        VT_BASE_10 = [
            noop_dtor as *const () as usize,
            base + FN_VT10_S1_RVA,
            base + FN_VT10_S2_RVA,
            base + FN_VT10_S3_RVA,
            base + FN_VT10_S4_RVA,
            base + FN_VT10_S5_RVA,
            base + FN_VT10_S6_RVA,
            base + FN_VT10_S7_RVA,
        ];

        VT_INT_MAIN = [
            dtor_int as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_INT32_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_int as *const () as usize,
        ];
        VT_INT_OBS = [
            noop_dtor as *const () as usize,
            on_changed_int as *const () as usize,
        ];
    }

    hook_vtable_slot(
        "SettingsApp::OnExit",
        base + VT_SETTINGS_APP_RVA,
        SLOT_SETTINGS_ON_EXIT,
        base + FN_SETTINGS_ON_EXIT_RVA,
        hk_settings_on_exit as *const () as usize,
        &ORIG_ON_EXIT,
    );
    hook_vtable_slot(
        "SettingsApp::Update",
        base + VT_SETTINGS_APP_RVA,
        SLOT_SETTINGS_UPDATE,
        base + FN_SETTINGS_UPDATE_RVA,
        hk_settings_update as *const () as usize,
        &ORIG_UPDATE,
    );

    hook_inline_n(
        "CText::Get",
        base + FN_CTEXT_GET_RVA,
        &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40],
        hk_ctext_get as *const () as usize,
        &ORIG_CTEXT_GET,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::PopulateTabs",
        base + FN_POPULATE_TABS_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58],
        hk_populate_tabs as *const () as usize,
        &ORIG_POPULATE_TABS,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsItems::PopulateForTab",
        base + FN_POPULATE_FOR_TAB_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
        hk_populate_for_tab as *const () as usize,
        &ORIG_POPULATE_FOR_TAB,
        cave_cursor,
    );

    // intercepts every Restore dispatcher so PengVIn never resets the title's own settings.
    hook_inline_n(
        "SettingsVM::RestoreFocused",
        base + FN_RESTORE_FOCUSED_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58],
        hk_restore_focused as *const () as usize,
        &ORIG_RESTORE_FOCUSED,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::RestoreAllUI",
        base + FN_RESTORE_ALL_UI_RVA,
        &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30],
        hk_restore_all_ui as *const () as usize,
        &ORIG_RESTORE_ALL_UI,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::RestoreTabUI",
        base + FN_RESTORE_TAB_UI_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
        hk_restore_tab_ui as *const () as usize,
        &ORIG_RESTORE_TAB_UI,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::RestoreAllConfirm",
        base + FN_RESTORE_ALL_CONFIRM_RVA,
        &[0x56, 0x48, 0x83, 0xec, 0x50, 0x48, 0x89, 0xce],
        hk_restore_all_confirm as *const () as usize,
        &ORIG_RESTORE_ALL_CONFIRM,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::RestoreAllDefaults",
        base + FN_RESTORE_ALL_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
        hk_restore_all as *const () as usize,
        &ORIG_RESTORE_ALL,
        cave_cursor,
    );
    hook_inline_n(
        "SettingsVM::RestoreSingleDefault",
        base + FN_RESTORE_SINGLE_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
        hk_restore_single as *const () as usize,
        &ORIG_RESTORE_SINGLE,
        cave_cursor,
    );
}

use morfin_host_hle::settings::{morfin_change, morfin_options, morfin_value};
use std::ffi::CString;

const TABS: &[(u32, &[u8])] = &[
    (TAB_GENERAL_ID, c"Genel".to_bytes_with_nul()),
    (TAB_DISPLAY_ID, c"Ekran".to_bytes_with_nul()),
    (TAB_GRAPHICS_ID, c"Grafik".to_bytes_with_nul()),
    (TAB_INPUT_ID, c"Kontroller".to_bytes_with_nul()),
    (TAB_OVERLAYS_ID, c"Göstergeler".to_bytes_with_nul()),
];
const DOT: &str = "morfin_dot";
const TREE: &str = "morfin_tree";

fn tree_step(scale: f32) -> i32 {
    use crate::tree_lod::{MAX, MIN, STEP};
    ((scale.clamp(MIN, MAX) - MIN) / STEP).round() as i32
}

fn tree_scale(step: i32) -> f32 {
    crate::tree_lod::MIN + step as f32 * crate::tree_lod::STEP
}

#[test]
fn tree_menu_keeps_every_launcher_quarter_step() {
    for i in 4..=40 {
        let scale = i as f32 / 4.0;
        assert_eq!(tree_step(scale), i - 4);
        assert_eq!(tree_scale(tree_step(scale)), scale);
    }
}


struct Row {
    tab: u32,
    key: &'static str,
    name: CString,
    help: CString,
    labels: Vec<CString>,
    locked: bool,
}

fn rows() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(||{
        let mut rows=Vec::new();
        let mut add=|tab,key:&'static str,name:&str,help:&str|{
            let (values,locked)=if key==TREE{
                let values=(0..=tree_step(crate::tree_lod::MAX))
                    .map(|i|format!("{}×",tree_scale(i)).replace('.', ","))
                    .collect();
                (values,!crate::tree_lod::available())
            }else if key==DOT {
                (vec!["Kapalı".into(), "Nişanda".into(), "Nişan ve ateşte".into()],false)
            }else if let Some(info)=morfin_options(key){info}else{return};
            if values.len()<2{return;}
            let labels=values.iter().map(|v|CString::new(match v.as_str(){
                "Off"=>"Kapalı","On"=>"Açık","Quality"=>"Kalite","Balanced"=>"Dengeli",
                "Performance"=>"Performans","Ultra performance"=>"En yüksek hız",
                "Fine detail"=>"İnce ayrıntı","Ultra quality"=>"Ultra kalite","Native"=>"Doğal",
                "Low"=>"Düşük","Medium"=>"Orta","High"=>"Yüksek","Full"=>"Tam",
                "Borderless"=>"Kenarlıksız","Windowed"=>"Pencereli","Fullscreen"=>"Tam ekran",
                other=>other
            }).unwrap()).collect();
            rows.push(Row{tab,key,name:CString::new(name).unwrap(),help:CString::new(help).unwrap(),labels,locked});
        };
        let g=TAB_GENERAL_ID;
        add(g,"frame_rate","Kare hızı sınırı","Oyunun bir saniyede ürettiği kare sayısını sınırlar. Ara kareler bu sınıra dahil değildir.");
        add(g,"first_person","Birinci şahıs","Birinci şahıs kamerasını kullanıma açar.");
        add(g,"first_person_fov","Görüş açısı","Birinci şahıs kamerasının görüş açısını değiştirir.");
        add(g,"crowd_density","Yaya yoğunluğu","Şehirdeki yaya sayısını etkiler.");
        add(g,"traffic_density","Trafik yoğunluğu","Yollardaki araç sayısını etkiler.");
        let d=TAB_DISPLAY_ID;
        add(d,"display_mode","Pencere modu","Oyunun masaüstünde nasıl görüneceğini belirler.");
        add(d,"resolution","Çözünürlük","Ekrana gönderilen görüntünün boyutunu değiştirir.");
        add(d,"sync_interval","Dikey eşitleme","Ekran yenilemesiyle kare sunumunu eşitler.");
        add(d,"hdr","HDR","Destekleyen ekranlarda yüksek dinamik aralığı kullanır.");
        add(d,"gamma","Gama","Orta tonların parlaklığını değiştirir.");
        let a=TAB_GRAPHICS_ID;
        add(a,"upscaler","Görüntü yükseltme","Oyunun kendi çözümünü veya NVIDIA DLSS teknolojisini seçer.");
        add(a,"upscaler_mode","DLSS kalitesi","1080p çıkışta Kalite 1280×720, Ultra kalite 1472×832, İnce ayrıntı 1696×960 piksel çizer.");
        add(a,"frame_generation","DLSS kare üretimi","DLSS ile iki oyun karesi arasına bir ara kare ekler. Desteklenen NVIDIA donanımı gerektirir.");
        add(a,"reflex","NVIDIA Reflex","Giriş gecikmesini ve işlemci kuyruğunu yönetir.");
        add(a,"upscaler_sharpener","Keskinleştirme","Yükseltilen görüntü için keskinleştirme yöntemini seçer.");
        add(a,"upscaler_sharpening","Keskinlik","İnce çizgilerin ve dokuların belirginliğini ayarlar.");
        add(a,TREE,"Ağaç detay mesafesi","Ağaçların üç boyutlu modellerini daha uzak mesafeye kadar korur. Bu değişiklik oturum boyunca geçerlidir.");
        add(a,"texture_detail","Doku çözünürlüğü","Daha düşük çözünürlükte dokular kullanarak video belleği tüketimini azaltır.");
        add(a,"draw_scale","Çizim mesafesi","Uzak nesnelerin ayrıntı düzeyini etkiler.");
        add(a,"lod_scale","Nesne ayrıntı mesafesi","Nesnelerin ayrıntılı modelini ne kadar uzakta koruyacağını seçer. Genel çizim mesafesini geçersiz kılar.");
        add(a,"grass_lod","Çim ayrıntı mesafesi","Çimlerin daha uzakta görünmesini sağlar. Yüksek değerler çizim yükünü artırır.");
        add(a,"small_cull_threshold","Küçük nesne eşiği","Ekranda daha az yer kaplayan nesneler için çizim eşiği. Yükseldikçe daha az nesne çizilir.");
        add(a,"tex_lod_scale_global","Doku ayrıntı mesafesi","Doku seçiminin genel mesafe katsayısını değiştirir. Yüksek değerler daha fazla ekran kartı belleği kullanabilir.");
        add(a,"tex_lod_scale_lod","Uzak model dokuları","Uzaktaki bina ve nesnelerin ayrıntılı doku mesafesini ayarlar.");
        add(a,"tex_lod_scale_slod1","Ufuk dokuları","Çok uzakta tek modele dönüşen yapı gruplarının doku mesafesini ayarlar.");
        add(a,"tex_lod_scale_buildings","Bina dokuları","Bina dokularının ayrıntı mesafesini ayarlar.");
        add(a,"tex_lod_scale_objects","Nesne dokuları","Nesne dokularının ayrıntı mesafesini ayarlar.");
        add(a,"texture_streaming_quality","Doku yükleme","Yüklenen dokuların kalite düzeyini belirler.");
        add(a,"max_tex_upgrades_per_frame","Kare başına doku yenileme","Bir karede daha ayrıntılı hâle gelebilecek doku sayısını sınırlar. Yüksek değerler yükleme sırasında takılmaya yol açabilir.");
        add(a,"tree_quality","Ağaç kalitesi","Ağaç modellerinin ayrıntı düzeyini ayarlar.");
        add(a,"imposter_quality","Uzak modeller","Uzaktaki modellerin basitleştirilmiş görünümlerini ayarlar.");
        add(a,"lighting_quality","Doğrudan aydınlatma","Lambalar ve farlar gibi ışık kaynaklarının çevreyi nasıl aydınlattığını ayarlar.");
        add(a,"directional_screen_space_shadow_quality","Temas gölgeleri","Güneş altında birbirine yakın yüzeylerin arasındaki ince gölgeleri belirginleştirir. Sıfır değeri efekti kapatır.");
        add(a,"motion_blur","Hareket bulanıklığı","Hızlı kamera hareketinde bulanıklığı ayarlar.");
        add(a,"depth_of_field","Alan derinliği","Odak dışı bulanıklığı ayarlar. Yeniden başlatma gerekebilir.");
        add(a,"heat_haze","Sıcak hava etkisi","Uzakta görülen sıcak hava dalgalanmalarını ayarlar.");
        let i=TAB_INPUT_ID;
        add(i,"left_stick_sensitivity","Sol çubuk hassasiyeti","Oyun kumandasının sol çubuğunun hassasiyetini ayarlar.");
        add(i,"right_stick_sensitivity","Sağ çubuk hassasiyeti","Oyun kumandasının sağ çubuğunun hassasiyetini ayarlar.");
        add(i,"left_stick_curve","Sol çubuk tepkisi","Sol çubuğun tepki eğrisini ayarlar.");
        add(i,"right_stick_curve","Sağ çubuk tepkisi","Sağ çubuğun tepki eğrisini ayarlar.");
        let o=TAB_OVERLAYS_ID;
        add(o,DOT,"Nokta nişangâh","Yaya olarak nişan alırken veya ateş ederken ekranın ortasında sabit beyaz bir nokta gösterir. Silahın kendi işaretleri görünmeye devam eder.");
        add(o,"panel_scale","Gösterge boyutu","F9 performans göstergesinin boyutunu ayarlar.");
        add(o,"panel_position","Gösterge konumu","Performans bilgilerinin gösterildiği köşeyi seçer.");
        add(o,"overlay_opacity","Opaklık","Gösterge arka planının opaklığını ayarlar.");
        add(o,"perf_alerts","Performans uyarıları","Performansla ilgili uyarıları gösterir.");
        rows
    })
}
fn row(sid: u32) -> Option<&'static Row> {
    rows().get(sid.checked_sub(1)? as usize)
}
fn selected(sid: u32) -> Option<i32> {
    let key = row(sid)?.key;
    if key == DOT {
        Some(i32::from(morfin_host_gpu::overlay::sight_mode()))
    } else if key == TREE {
        Some(tree_step(crate::tree_lod::scale()))
    } else {
        morfin_value(key)
    }
}
fn set_value(sid: u32, v: i32) {
    let Some(r) = row(sid) else { return };
    if r.locked || v < 0 || v as usize >= r.labels.len() {
        return;
    }
    if r.key == DOT {
        morfin_host_gpu::overlay::set_sight_mode(v as u8);
    } else if r.key == TREE {
        crate::tree_lod::set(tree_scale(v));
    } else if !morfin_change(r.key, Some(v as usize)) {
        REPOLL_IN.store(1, Ordering::Release);
        return;
    }
    super::log(&format!(
        "Morfin native setting {} -> {:?}",
        r.key, r.labels[v as usize]
    ));
}
fn lookup_stepper_label(sid: u32, num: usize) -> Option<&'static [u8]> {
    Some(
        row(sid)?
            .labels
            .get(num.checked_sub(1)?)?
            .as_bytes_with_nul(),
    )
}
fn rewrites_choice(kind: ItemKind, _: u32) -> bool {
    kind == ItemKind::Int
}
fn own_text(hash: u32) -> Option<&'static [u8]> {
    if let Some((_, s)) = TABS.iter().find(|(id, _)| *id + 0x1000 == hash) {
        return Some(s);
    }
    let r = row(hash & 0xffff)?;
    match hash & 0xffff_0000 {
        H_GFX_TITLE => Some(r.name.as_bytes_with_nul()),
        H_GFX_DESC => Some(r.help.as_bytes_with_nul()),
        _ => None,
    }
}
unsafe extern "win64" fn hk_ctext_get(ctx: usize, hash: u32, flag: u32) -> *const u8 {
    if is_active() {
        if hash == SETTINGS_PAGE_HEADER_HASH {
            return c"MORFIN".as_ptr().cast();
        }
        if (0x5056..=0x505a).contains(&(hash >> 16))
            && let Some(text) = own_text(hash)
        {
            return text.as_ptr();
        }
    }
    let orig: extern "win64" fn(usize, u32, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIG_CTEXT_GET.load(Ordering::Acquire)) };
    orig(ctx, hash, flag)
}
pub fn enter_pengvin_page() {
    let _ = rows();
    PENGVIN_PAGE_ACTIVE.store(true, Ordering::Release);
    super::theme::tint_background();
    super::log("Morfin native settings entered");
}
fn clear_rows() {
    if let Ok(mut ids) = ROW_SID_MAP.lock() {
        ids.clear();
    }
    if let Ok(mut nodes) = ROW_TITLE_NODES.lock() {
        nodes.clear();
    }
    if let Ok(mut counters) = COUNTERS.lock() {
        counters.clear();
    }
    REPOLL_IN.store(0, Ordering::Release);
}
unsafe extern "win64" fn hk_settings_on_exit(app: usize) {
    if PENGVIN_PAGE_ACTIVE.swap(false, Ordering::AcqRel) {
        morfin_host_hle::morfin_shortcut::settings(false);
        ACTIVE_TAB_ID.store(0, Ordering::Release);
        SETTINGS_ACCEPT_APP.store(0, Ordering::Release);
        sync_totals(false);
        clear_rows();
        if let Ok(mut items) = ACTIVE_TAB_ITEMS.lock() {
            items.clear();
        }
        if let Ok(mut titles) = TAB_TITLES.lock() {
            titles.clear();
        }
        super::theme::on_settings_exit();
        super::log("Morfin native settings closed");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_ON_EXIT.load(Ordering::Acquire)) };
    orig(app);
}
unsafe extern "win64" fn hk_settings_update(app: usize) {
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    orig(app);
    if is_active() && SETTINGS_ACCEPT_APP.load(Ordering::Acquire) == app {
        if let Ok(left) =
            REPOLL_IN.try_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_sub(1))
            && (left - 1).is_multiple_of(REPOLL_PASS_UPDATES)
        {
            unsafe { repoll_active_tab_steppers() };
        }
        sync_totals(true);
    }
}
fn restore(sid: u32) {
    if let Some(r) = row(sid)
        && !r.locked
    {
        if r.key == DOT {
            morfin_host_gpu::overlay::set_sight_mode(2);
        } else if r.key == TREE {
            crate::tree_lod::set(1.0);
        } else {
            morfin_change(r.key, None);
        }
        REPOLL_IN.store(1, Ordering::Release);
    }
}
fn restore_focused_item(vm: usize, _: &str) {
    let Some(idx) = read32(vm + SETTINGS_VM_FOCUSED_ROW) else {
        return;
    };
    let sid = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|items| items.get(idx as usize).map(|v| v.0));
    if let Some(sid) = sid {
        restore(sid);
    }
}
fn restore_current_tab_items(_: &str) {
    let active = ACTIVE_TAB_ID.load(Ordering::Acquire);
    for (i, r) in rows().iter().enumerate() {
        if r.tab == active {
            restore(i as u32 + 1);
        }
    }
}
