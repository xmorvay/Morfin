//! `RtlLookupFunctionEntry` reads it, and so does a fault's signal handler, which may not wait: entries are added once, never moved, and read without a lock.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use pengvin_probe::Mutex;

use super::RuntimeFunction;
use super::unwind::{Memory, UnwindError, function_at};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    Title,
    /// Our frames: a fault inside them is a bug of ours, never the title's to handle.
    Ours,
}

pub type FunctionCallback = unsafe extern "win64" fn(pc: u64, context: *mut c_void) -> *const RuntimeFunction;

#[derive(Debug)]
pub(crate) struct Table {
    pub base: usize,
    pub start: usize,
    pub end: usize,
    functions: usize,
    count: usize,
    sorted: bool,
    callback: Option<(FunctionCallback, usize)>,
    pub name: &'static str,
    pub owner: Owner,
    order: u64,
}

impl Table {
    fn functions(&self) -> &[RuntimeFunction] {
        if self.functions == 0 || self.count == 0 {
            return &[];
        }
        // SAFETY: registered as `count` entries that live as long as the table is registered.
        unsafe { std::slice::from_raw_parts(self.functions as *const RuntimeFunction, self.count) }
    }

    /// Whether a callback of the title's answers this table's entries: a stack dump never calls it.
    pub(crate) fn has_callback(&self) -> bool {
        self.callback.is_some()
    }

    pub(crate) fn function(&self, pc: usize) -> Option<&RuntimeFunction> {
        let rva = u32::try_from(pc.checked_sub(self.base)?).ok()?;
        let functions = self.functions();
        let found = if let Some((callback, context)) = self.callback {
            // SAFETY: the callback its owner installed for this range; it answers an entry that
            // stays valid, or null.
            let entry = unsafe { callback(pc as u64, context as *mut c_void) };
            // SAFETY: as above.
            unsafe { entry.as_ref() }?
        } else if self.sorted {
            let i = functions.partition_point(|f| f.begin <= rva).checked_sub(1)?;
            functions.get(i).filter(|f| rva < f.end)?
        } else {
            functions.iter().find(|f| f.begin <= rva && rva < f.end)?
        };
        let mut entry = found;
        for _ in 0..8 {
            if entry.unwind & 1 == 0 {
                return Some(entry);
            }
            // SAFETY: an indirect entry names another `RUNTIME_FUNCTION` inside the image.
            entry = unsafe { &*((self.base + (entry.unwind & !1) as usize) as *const RuntimeFunction) };
        }
        None
    }

    /// [`Self::function`] for a stack dump, whose pc can be any word of a stack: the entries are
    /// read through `memory` (`process_vm_readv`), so unreadable ones end the walk instead of
    /// faulting. Never a callback table's: the dump checks [`Self::has_callback`] first.
    pub(crate) fn function_read(&self, pc: usize, memory: &impl Memory) -> Result<Option<RuntimeFunction>, UnwindError> {
        let Some(rva) = pc.checked_sub(self.base).and_then(|r| u32::try_from(r).ok()) else {
            return Ok(None);
        };
        // SAFETY: `memory` reads through `process_vm_readv`, as the dump's does.
        let entry = |i: usize| unsafe { function_at(memory, (self.functions + i * size_of::<RuntimeFunction>()) as u64) };
        let holds = |f: &RuntimeFunction| f.begin <= rva && rva < f.end;
        let mut found = None;
        if self.sorted {
            // The first entry beginning past `rva`; the one before it may hold it.
            let (mut low, mut high) = (0, self.count);
            while low < high {
                let mid = low + (high - low) / 2;
                if entry(mid)?.begin <= rva { low = mid + 1 } else { high = mid }
            }
            if let Some(i) = low.checked_sub(1) {
                found = Some(entry(i)?).filter(holds);
            }
        } else {
            for i in 0..self.count {
                let f = entry(i)?;
                if holds(&f) {
                    found = Some(f);
                    break;
                }
            }
        }
        let Some(mut entry) = found else {
            return Ok(None);
        };
        for _ in 0..8 {
            if entry.unwind & 1 == 0 {
                return Ok(Some(entry));
            }
            // SAFETY: as above.
            entry = unsafe { function_at(memory, (self.base + (entry.unwind & !1) as usize) as u64) }?;
        }
        Ok(None)
    }
}

// Sized for a title plus a folder of mods: every mapped image registers
// one table, and exhaustion leaves that image's code unable to unwind.
const SLOTS: usize = 1024;

static TABLES: [AtomicPtr<Table>; SLOTS] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; SLOTS];
static GEN: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static REMOVED: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];
static USED: AtomicUsize = AtomicUsize::new(0);
static NEXT_ORDER: AtomicU64 = AtomicU64::new(0);
static ADDING: Mutex<()> = Mutex::new(());
static FREE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn add(mut table: Table) -> Option<usize> {
    let _adding = ADDING.lock().unwrap_or_else(|e| e.into_inner());
    let slot = {
        let mut free = FREE.lock().unwrap_or_else(|e| e.into_inner());
        free.pop().or_else(|| {
            let used = USED.load(Ordering::Acquire);
            (used < SLOTS).then(|| {
                USED.store(used + 1, Ordering::Release);
                used
            })
        })
    };
    let Some(slot) = slot else {
        tracing::error!(name = table.name, "no slot left for another function table; its code cannot be unwound");
        return None;
    };
    table.order = NEXT_ORDER.fetch_add(1, Ordering::AcqRel);
    // Leaked, never freed: a lock-free find() that loaded this pointer just
    // before removal must keep reading valid memory (rejected by the
    // generation/REMOVED checks in find()).
    let leaked: *mut Table = Box::leak(Box::new(table));
    TABLES[slot].store(leaked, Ordering::Release);
    GEN[slot].fetch_add(1, Ordering::AcqRel);
    REMOVED[slot].store(false, Ordering::Release);
    Some(slot)
}

fn remove(slot: usize) -> bool {
    if REMOVED[slot].swap(true, Ordering::AcqRel) {
        return false;
    }
    GEN[slot].fetch_add(1, Ordering::AcqRel);
    FREE.lock().unwrap_or_else(|e| e.into_inner()).push(slot);
    true
}

/// The table covering `pc`. Lock-free, so a signal handler may ask.
pub(crate) fn find(pc: u64) -> Option<&'static Table> {
    let pc = pc as usize;
    let used = USED.load(Ordering::Acquire);
    let mut found: Option<&'static Table> = None;
    for i in 0..used {
        let gen_before = GEN[i].load(Ordering::Acquire);
        let ptr = TABLES[i].load(Ordering::Acquire);
        if ptr.is_null() || REMOVED[i].load(Ordering::Acquire) {
            continue;
        }
        if GEN[i].load(Ordering::Acquire) != gen_before {
            continue;
        }
        // SAFETY: tables are leaked at registration and never freed, so the
        // pointer stays valid; generation + REMOVED checks above reject
        // slots removed or reused since the load.
        let table = unsafe { &*ptr };
        if table.start <= pc
            && pc < table.end
            && found.is_none_or(|best| table.order < best.order)
        {
            found = Some(table);
            if table.order == 0 {
                break;
            }
        }
    }
    found
}

pub(crate) fn is_title_code(pc: u64) -> bool {
    find(pc).is_some_and(|t| t.owner == Owner::Title)
}

fn ascending(functions: &[RuntimeFunction]) -> bool {
    functions.windows(2).all(|w| w[0].begin <= w[1].begin)
}

/// # Safety
/// `base` is a mapped PE32+ image `size` bytes long that stays mapped until removed.
pub(crate) unsafe fn add_image(base: usize, size: usize, name: &str) -> Option<usize> {
    // SAFETY: the caller's contract.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    let (functions, count) = pdata(image).unwrap_or((0, 0));
    let functions = if count == 0 { 0 } else { base + functions };
    let mut table = Table {
        base,
        start: base,
        end: base + size,
        functions,
        count,
        sorted: false,
        callback: None,
        name: Box::leak(name.to_owned().into_boxed_str()),
        owner: Owner::Title,
        order: 0,
    };
    table.sorted = ascending(table.functions());
    add(table)
}

pub(crate) fn remove_image(slot: usize) {
    remove(slot);
}

/// Deregister every table covering `base` (unload path: the NativeLoadedImage
/// handle was forgotten at load, so the slot is not reachable from there).
pub(crate) fn remove_base(base: usize) {
    let used = USED.load(Ordering::Acquire);
    let _adding = ADDING.lock().unwrap_or_else(|e| e.into_inner());
    // Lock order: ADDING -> ADDED -> FREE (matching add and delete_function_table).
    let mut added = ADDED.lock().unwrap_or_else(|e| e.into_inner());
    let mut removed = Vec::new();
    for (slot, entry) in TABLES.iter().enumerate().take(used) {
        let ptr = entry.load(Ordering::Acquire);
        if ptr.is_null() {
            continue;
        }
        // SAFETY: registered tables are leaked and stay valid (see find()).
        let table = unsafe { &*ptr };
        if table.base == base && remove(slot) {
            removed.push(slot);
        }
    }
    added.retain(|&(_, slot)| !removed.contains(&slot));
}

/// # Safety
/// The entries, and the unwind data they name, stay where they are while registered.
pub(crate) unsafe fn add_functions(
    functions: *const RuntimeFunction,
    count: usize,
    base: usize,
    name: &'static str,
    owner: Owner,
) -> Option<usize> {
    if functions.is_null() || count == 0 {
        return None;
    }
    // SAFETY: the caller's contract.
    let list = unsafe { std::slice::from_raw_parts(functions, count) };
    let start = base + list.iter().map(|f| f.begin).min()? as usize;
    let end = base + list.iter().map(|f| f.end).max()? as usize;
    add(Table {
        base,
        start,
        end,
        functions: functions as usize,
        count,
        sorted: ascending(list),
        callback: None,
        name,
        owner,
        order: 0,
    })
}

/// # Safety
/// The callback answers entries that stay valid while registered.
pub(crate) unsafe fn add_callback(
    base: usize,
    length: usize,
    callback: FunctionCallback,
    context: usize,
    name: &'static str,
    owner: Owner,
) -> Option<usize> {
    add(Table {
        base,
        start: base,
        end: base.checked_add(length)?,
        functions: 0,
        count: 0,
        sorted: true,
        callback: Some((callback, context)),
        name,
        owner,
        order: 0,
    })
}

fn pdata(image: &[u8]) -> Option<(usize, usize)> {
    const EXCEPTION_DIRECTORY: usize = 3;
    let dir = pengvin_pe::layout::data_directory_offset(image, EXCEPTION_DIRECTORY)?;
    let rva = pengvin_pe::layout::read_u32(image, dir)? as usize;
    let size = pengvin_pe::layout::read_u32(image, dir + 4)? as usize;
    let count = size / size_of::<RuntimeFunction>();
    let end = rva.checked_add(count * size_of::<RuntimeFunction>())?;
    (rva != 0 && count != 0 && end <= image.len()).then_some((rva, count))
}

/// `RtlLookupFunctionEntry`: the `RUNTIME_FUNCTION` holding `pc`, its table's base in `*base`.
/// Null with a zero base outside every table; null with the table's base in a function without
/// unwind data (a leaf).
pub(crate) fn lookup(pc: u64, base: &mut u64) -> *const RuntimeFunction {
    let Some(table) = find(pc) else {
        *base = 0;
        return std::ptr::null();
    };
    *base = table.base as u64;
    table.function(pc as usize).map_or(std::ptr::null(), |f| f as *const RuntimeFunction)
}

unsafe extern "win64" fn rtl_lookup_function_entry(pc: u64, base: *mut u64, _history: *mut c_void) -> *const RuntimeFunction {
    let mut found = 0;
    let entry = lookup(pc, &mut found);
    if !base.is_null() {
        // SAFETY: the caller's out parameter.
        unsafe { base.write(found) };
    }
    entry
}

static ADDED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn added(key: usize, slot: Option<usize>) -> bool {
    let Some(slot) = slot else {
        return false;
    };
    ADDED.lock().unwrap_or_else(|e| e.into_inner()).push((key, slot));
    true
}

/// # Safety
/// The entries, and the `UNWIND_INFO` they name, stay where they are until deleted.
pub unsafe fn add_function_table(functions: *const RuntimeFunction, count: u32, base: u64) -> bool {
    // SAFETY: the caller's contract.
    let slot = unsafe { add_functions(functions, count as usize, base as usize, "a function table added at run time", Owner::Title) };
    added(functions as usize, slot)
}

/// # Safety
/// The callback answers entries that stay valid until deleted.
pub unsafe fn install_function_table_callback(
    identifier: u64,
    base: u64,
    length: u32,
    callback: FunctionCallback,
    context: *mut c_void,
) -> bool {
    if identifier & 3 != 3 {
        return false;
    }
    // SAFETY: the caller's contract.
    let slot = unsafe {
        add_callback(base as usize, length as usize, callback, context as usize, "a callback table added at run time", Owner::Title)
    };
    added(identifier as usize, slot)
}

pub fn delete_function_table(key: *const RuntimeFunction) -> bool {
    let mut added = ADDED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(at) = added.iter().position(|&(k, _)| k == key as usize) else {
        return false;
    };
    remove(added.swap_remove(at).1);
    true
}

unsafe extern "win64" fn rtl_add_function_table(functions: *const RuntimeFunction, count: u32, base: u64) -> u8 {
    // SAFETY: the title keeps its table where it is until it deletes it.
    u8::from(unsafe { add_function_table(functions, count, base) })
}

unsafe extern "win64" fn rtl_install_function_table_callback(
    identifier: u64,
    base: u64,
    length: u32,
    callback: FunctionCallback,
    context: *mut c_void,
    _dll: *const u16,
) -> u8 {
    // SAFETY: the title's callback answers its own entries.
    u8::from(unsafe { install_function_table_callback(identifier, base, length, callback, context) })
}

extern "win64" fn rtl_delete_function_table(key: *const RuntimeFunction) -> u8 {
    u8::from(delete_function_table(key))
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    match function {
        "RtlLookupFunctionEntry" => Some(rtl_lookup_function_entry as *const c_void),
        "RtlAddFunctionTable" => Some(rtl_add_function_table as *const c_void),
        "RtlInstallFunctionTableCallback" => Some(rtl_install_function_table_callback as *const c_void),
        "RtlDeleteFunctionTable" => Some(rtl_delete_function_table as *const c_void),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Output;
    use std::sync::Barrier;

    /// Runs `body` alone in a child process, so the process-global slot table is not shared with
    /// the other tests in this binary.
    fn isolated(test: &str, body: fn()) -> Option<Output> {
        const CHILD: &str = "table-test-child";
        if std::env::args().any(|a| a == CHILD) {
            body();
            return None;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--include-ignored", "--nocapture", "--test-threads=1", CHILD])
            .output()
            .unwrap();
        Some(out)
    }

    fn passed(out: Option<Output>) {
        if let Some(out) = out {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
        }
    }

    fn entries(begin: u32, end: u32) -> &'static [RuntimeFunction] {
        Box::leak(Box::new([RuntimeFunction { begin, end, unwind: 0 }]))
    }

    fn race_name(generation: usize) -> &'static str {
        Box::leak(format!("race-{generation}").into_boxed_str())
    }

    #[test]
    fn a_table_answers_the_function_holding_a_pc_and_follows_an_indirect_entry() {
        let functions: &'static [RuntimeFunction] = Box::leak(Box::new([
            RuntimeFunction { begin: 0x100, end: 0x200, unwind: 0x1000 },
            RuntimeFunction { begin: 0x200, end: 0x300, unwind: 0x1 },
        ]));
        let base = functions.as_ptr() as usize;
        // SAFETY: the two entries are leaked, so they stay put while registered; their range is
        // heap memory that runs no code, so no unwind reads their (unreal) unwind data.
        let slot = unsafe { add_functions(functions.as_ptr(), 2, base, "test", Owner::Title) }.unwrap();
        let mut found = 0;
        assert!(lookup(base as u64 + 0xff, &mut found).is_null());
        assert_eq!(found, 0, "outside every table");
        let first = lookup(base as u64 + 0x1ff, &mut found);
        assert_eq!(found, base as u64);
        // SAFETY: `lookup` found `base + 0x1ff` (asserted), so `first` is an entry of the leaked table.
        assert_eq!(unsafe { *first }.unwind, 0x1000);
        let indirect = lookup(base as u64 + 0x200, &mut found);
        assert_eq!(indirect, functions.as_ptr(), "the odd RVA names the first entry");
        assert!(is_title_code(base as u64 + 0x250));
        remove(slot);
        assert!(!is_title_code(base as u64 + 0x250));
    }

    fn slot_reuse_body() {
        const FIRST: usize = 0x6000_0000;
        const SECOND: usize = 0x6000_1000;
        let first = entries(0x10, 0x20);
        let slot =
            unsafe { add_functions(first.as_ptr(), 1, FIRST, "first", Owner::Title) }.unwrap();
        let first_pc = (FIRST + 0x18) as u64;
        let second_pc = (SECOND + 0x18) as u64;
        assert_eq!(find(first_pc).map(|t| t.name), Some("first"));
        let before = GEN[slot].load(Ordering::Acquire);
        remove_image(slot);
        assert!(find(first_pc).is_none(), "the removed table no longer answers");
        let after_remove = GEN[slot].load(Ordering::Acquire);
        assert!(after_remove > before, "removal advances the generation");
        let second = entries(0x10, 0x20);
        let reused =
            unsafe { add_functions(second.as_ptr(), 1, SECOND, "second", Owner::Title) }.unwrap();
        assert_eq!(reused, slot, "the freed slot is reused");
        assert!(GEN[reused].load(Ordering::Acquire) > after_remove, "reuse advances it again");
        assert!(find(first_pc).is_none(), "the old range stays gone");
        assert_eq!(find(second_pc).map(|t| (t.base, t.name)), Some((SECOND, "second")));
        remove_image(reused);
    }

    #[test]
    fn slot_reuse_serves_new_table_and_advances_generation() {
        passed(isolated(
            "seh::table::tests::slot_reuse_serves_new_table_and_advances_generation",
            slot_reuse_body,
        ));
    }

    fn remove_base_body() {
        const OLD_BASE: usize = 0x6100_0000;
        const OTHER_BASE: usize = 0x6100_1000;
        const FRESH_BASE: usize = 0x6100_2000;
        let old = entries(0x10, 0x20);
        let old_key = old.as_ptr();
        // SAFETY: the entries are leaked and stay put while registered.
        assert!(unsafe { add_function_table(old_key, 1, OLD_BASE as u64) });
        let other = entries(0x10, 0x20);
        let other_key = other.as_ptr();
        // SAFETY: as above.
        assert!(unsafe { add_function_table(other_key, 1, OTHER_BASE as u64) });
        assert!(find((OLD_BASE + 0x18) as u64).is_some());
        remove_base(OLD_BASE);
        assert!(find((OLD_BASE + 0x18) as u64).is_none(), "remove_base removed the table");
        assert!(find((OTHER_BASE + 0x18) as u64).is_some(), "another base is untouched");
        assert!(!delete_function_table(old_key), "remove_base purged the old key");
        let fresh = entries(0x10, 0x20);
        let fresh_key = fresh.as_ptr();
        // SAFETY: the entries are leaked and stay put while registered.
        assert!(unsafe { add_function_table(fresh_key, 1, FRESH_BASE as u64) });
        assert_eq!(find((FRESH_BASE + 0x18) as u64).map(|t| t.base), Some(FRESH_BASE));
        assert!(!delete_function_table(old_key), "the stale key cannot reach the reused slot");
        assert_eq!(
            find((FRESH_BASE + 0x18) as u64).map(|t| t.base),
            Some(FRESH_BASE),
            "the new table stays live"
        );
        assert!(delete_function_table(fresh_key));
        assert!(delete_function_table(other_key));
    }

    #[test]
    fn remove_base_purges_added_entries_for_old_keys() {
        passed(isolated(
            "seh::table::tests::remove_base_purges_added_entries_for_old_keys",
            remove_base_body,
        ));
    }

    fn overlap_order_body() {
        const PLACEHOLDER_BASE: usize = 0x6200_0000;
        const OVERLAP_BASE: usize = 0x6200_1000;
        let placeholder = entries(0x10, 0x20);
        let low_slot = unsafe {
            add_functions(placeholder.as_ptr(), 1, PLACEHOLDER_BASE, "placeholder", Owner::Title)
        }
        .unwrap();
        let earlier = entries(0x10, 0x20);
        let earlier_slot = unsafe {
            add_functions(earlier.as_ptr(), 1, OVERLAP_BASE, "earlier", Owner::Title)
        }
        .unwrap();
        remove_image(low_slot);
        let later = entries(0x10, 0x20);
        let later_slot = unsafe {
            add_functions(later.as_ptr(), 1, OVERLAP_BASE, "later", Owner::Title)
        }
        .unwrap();
        assert_eq!(later_slot, low_slot, "the later table took the lower slot");
        let pc = (OVERLAP_BASE + 0x18) as u64;
        assert_eq!(
            find(pc).map(|t| t.name),
            Some("earlier"),
            "registration order beats slot order"
        );
        remove_image(earlier_slot);
        assert_eq!(find(pc).map(|t| t.name), Some("later"), "the later table is still live");
        remove_image(later_slot);
    }

    #[test]
    fn overlapping_tables_keep_registration_order_after_slot_reuse() {
        passed(isolated(
            "seh::table::tests::overlapping_tables_keep_registration_order_after_slot_reuse",
            overlap_order_body,
        ));
    }

    fn reader_race_body() {
        const BASE: usize = 0x6300_0000;
        const ROUNDS: usize = 32;
        let pc_usize = BASE + 0x18;
        let pc = pc_usize as u64;
        let start = Barrier::new(2);
        let done = Barrier::new(2);
        let first = entries(0x10, 0x20);
        let mut slot =
            unsafe { add_functions(first.as_ptr(), 1, BASE, race_name(0), Owner::Title) }.unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for generation in 1..=ROUNDS {
                    start.wait();
                    let allowed = [race_name(generation - 1), race_name(generation)];
                    for _ in 0..16 {
                        if let Some(table) = find(pc) {
                            assert!(
                                allowed.contains(&table.name),
                                "round {generation} saw {}",
                                table.name
                            );
                            assert!(table.start <= pc_usize && pc_usize < table.end);
                        }
                    }
                    done.wait();
                    assert_eq!(
                        find(pc).map(|t| t.name),
                        Some(race_name(generation)),
                        "round {generation} ended on the new table"
                    );
                }
            });
            for generation in 1..=ROUNDS {
                start.wait();
                remove_image(slot);
                let entries = entries(0x10, 0x20);
                let reused = unsafe {
                    add_functions(entries.as_ptr(), 1, BASE, race_name(generation), Owner::Title)
                }
                .unwrap();
                assert_eq!(reused, slot, "the writer reuses its own freed slot");
                done.wait();
                slot = reused;
            }
        });
        remove_image(slot);
    }

    #[test]
    fn a_reader_racing_add_and_remove_sees_only_adjacent_generations() {
        passed(isolated(
            "seh::table::tests::a_reader_racing_add_and_remove_sees_only_adjacent_generations",
            reader_race_body,
        ));
    }
}
