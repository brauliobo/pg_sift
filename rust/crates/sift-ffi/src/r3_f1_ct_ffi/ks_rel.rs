//! Live C-ABI cutover for `src/col/keystore/rel.c` (deleted), backed by `sift-keystore`.
//!
//! Owns `sift_drop_stats`, the bounded external-merge `DropSet` spill/sort engine,
//! subtransaction/transaction lifecycle state, and store catalog orchestration.

use crate::guard::host_try;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::pg::INVALID_OID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_keystore::SIFT_KEYSTORE_META_FLAG;

use crate::ffi_guard;
use crate::r3_f1_ct_ffi::err_from_buf;

const SIFT_DROP_PAGE_EVENTS: usize = 1024;

/// C-ABI `SiftDropStats` matching `src/col/keystore/keystore.h` (80 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftDropStats {
    pub events: AtomicU64,
    pub owners: AtomicU64,
    pub deferred: AtomicU64,
    pub unique_heaps: AtomicU64,
    pub cleanups: AtomicU64,
    pub runs: AtomicU64,
    pub temp_read: AtomicU64,
    pub temp_written: AtomicU64,
    pub queued: AtomicU64,
    pub peak_bytes: AtomicU64,
}

const _: () = assert!(size_of::<CSiftDropStats>() == 80);

/// Global backend drop statistics (`extern SiftDropStats sift_drop_stats;` in `keystore.h`).
#[unsafe(no_mangle)]
pub static sift_drop_stats: CSiftDropStats = CSiftDropStats {
    events: AtomicU64::new(0),
    owners: AtomicU64::new(0),
    deferred: AtomicU64::new(0),
    unique_heaps: AtomicU64::new(0),
    cleanups: AtomicU64::new(0),
    runs: AtomicU64::new(0),
    temp_read: AtomicU64::new(0),
    temp_written: AtomicU64::new(0),
    queued: AtomicU64::new(0),
    peak_bytes: AtomicU64::new(0),
};

const REL_VISIT_WRITE_PAGE: i32 = 10;
const REL_VISIT_READ_PAGE: i32 = 11;
const REL_VISIT_MERGE_PAIR: i32 = 12;
const REL_VISIT_MERGE_DROPS: i32 = 13;
const REL_VISIT_CLEAN_HEAPS: i32 = 14;
const REL_VISIT_NEW_DROPS: i32 = 15;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CKeystoreNeed {
    pub heap: *mut c_void,
    pub relid: u32,
    pub attno: i16,
    pub _pad: i16,
}

unsafe extern "C" {
    fn sift_ks_visit(which: i32);
    fn sift_ks_drop_page_events() -> i32;
    fn sift_ks_drop_file_open_try(fd_out: *mut i32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_drop_file_write_try(
        fd: i32,
        data: *const u64,
        n: usize,
        offset_elems: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_drop_file_read_try(
        fd: i32,
        data: *mut u64,
        n: usize,
        offset_elems: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_drop_file_close(fd: i32);
    fn sift_ks_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_is_subxact_xid_current(xid: u32) -> bool;
    fn sift_ks_current_subxid() -> u32;
    fn sift_ks_note_drop_xid_try(xid_out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_drop_unused_for_heap_try(
        heapoid: u32,
        cleaned_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_finish_drops_begin_try(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_finish_drops_end_try(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_collect_all_drop_heaps_try(
        heaps_out: *mut *mut u32,
        n_out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_ensure_one_try(
        heap: *mut c_void,
        index: *mut c_void,
        attno: i16,
        pending_store_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_init_store_if_exists_try(store: u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_rel_finish_layout_try(
        rel: *mut c_void,
        meta_flag: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_recovery_in_progress() -> bool;
    fn sift_ks_xact_is_end(event: i32) -> bool;
    fn sift_ks_xact_is_pre_end(event: i32) -> bool;
    fn sift_ks_register_callbacks();
    fn sift_ks_follow_owner_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_follow_names_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_find_try(
        heapoid: u32,
        attno: i16,
        out_oid: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

struct DropSet {
    keys: Vec<u64>,
    n: usize,
    width: usize,
    file: i32,
    written: u64,
}

impl DropSet {
    fn new() -> Self {
        // SAFETY: increments backend visit counter.
        unsafe { sift_ks_visit(REL_VISIT_NEW_DROPS) };
        // SAFETY: queries bounded page events count.
        let width =
            (unsafe { sift_ks_drop_page_events() } as usize).clamp(1, SIFT_DROP_PAGE_EVENTS);
        let alloc_bytes = (SIFT_DROP_PAGE_EVENTS * size_of::<u64>() + 32) as u64;
        sift_drop_stats
            .peak_bytes
            .fetch_max(alloc_bytes, Ordering::Relaxed);
        Self {
            keys: vec![0u64; SIFT_DROP_PAGE_EVENTS],
            n: 0,
            width,
            file: -1,
            written: 0,
        }
    }

    fn write_page(&mut self) -> Result<(), sift_host::SiftError> {
        // SAFETY: increments backend visit counter.
        unsafe { sift_ks_visit(REL_VISIT_WRITE_PAGE) };
        let bytes = (self.n * size_of::<u64>()) as u64;
        // SAFETY: writes `self.n` u64s to PG temp file under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_ks_drop_file_write_try(self.file, self.keys.as_ptr(), self.n, self.written, eb)
        })?;
        sift_drop_stats
            .temp_written
            .fetch_add(bytes, Ordering::Relaxed);
        self.written += self.n as u64;
        self.n = 0;
        Ok(())
    }

    fn spill_page(&mut self) -> Result<(), sift_host::SiftError> {
        if self.file < 0 {
            let mut fd = -1i32;
            // SAFETY: opens PG temp file under SIFT_HOST_TRY.
            host_try(|eb| unsafe { sift_ks_drop_file_open_try(&mut fd, eb) })?;
            self.file = fd;
        }
        self.keys[..self.n].sort_unstable();
        self.write_page()?;
        sift_drop_stats.runs.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn add_drop(&mut self, heap: u32, xid: u32) -> Result<(), sift_host::SiftError> {
        if self.n == self.width {
            self.spill_page()?;
        }
        self.keys[self.n] = (u64::from(heap) << 32) | u64::from(xid);
        self.n += 1;
        Ok(())
    }

    fn close_file(&mut self) {
        if self.file >= 0 {
            // SAFETY: closes PG temp file.
            unsafe { sift_ks_drop_file_close(self.file) };
            self.file = -1;
        }
    }
}

fn read_page(
    file: i32,
    dst: &mut [u64],
    start: u64,
    end: u64,
    width: usize,
) -> Result<usize, sift_host::SiftError> {
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(REL_VISIT_READ_PAGE) };
    let n = ((end - start) as usize).min(width);
    // SAFETY: reads `n` u64s from PG temp file under SIFT_HOST_TRY.
    host_try(|eb| unsafe { sift_ks_drop_file_read_try(file, dst.as_mut_ptr(), n, start, eb) })?;
    sift_drop_stats
        .temp_read
        .fetch_add((n * size_of::<u64>()) as u64, Ordering::Relaxed);
    Ok(n)
}

struct DropRun {
    base_off: usize,
    pos: u64,
    end: u64,
    at: usize,
    n: usize,
}

impl DropRun {
    fn ready(
        &mut self,
        buf: &mut [u64],
        src: i32,
        width: usize,
    ) -> Result<bool, sift_host::SiftError> {
        if self.pos == self.end {
            return Ok(false);
        }
        if self.at == self.n {
            self.at = 0;
            self.n = read_page(
                src,
                &mut buf[self.base_off..self.base_off + width],
                self.pos,
                self.end,
                width,
            )?;
        }
        Ok(true)
    }
}

fn merge_pair(
    set: &mut DropSet,
    src: i32,
    start: u64,
    mid: u64,
    end: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(REL_VISIT_MERGE_PAIR) };
    let width = (set.width / 3).max(1);
    let mut left = DropRun {
        base_off: width,
        pos: start,
        end: mid,
        at: 0,
        n: 0,
    };
    let mut right = DropRun {
        base_off: 2 * width,
        pos: mid,
        end,
        at: 0,
        n: 0,
    };
    while left.pos < mid || right.pos < end {
        let have_left = left.ready(&mut set.keys, src, width)?;
        let have_right = right.ready(&mut set.keys, src, width)?;
        let take_left = !have_right
            || (have_left
                && set.keys[left.base_off + left.at] <= set.keys[right.base_off + right.at]);
        if set.n == width {
            // SAFETY: checks PG interrupts under SIFT_HOST_TRY.
            host_try(|eb| unsafe { sift_ks_check_interrupts_try(eb) })?;
            set.write_page()?;
        }
        let val = if take_left {
            let v = set.keys[left.base_off + left.at];
            left.at += 1;
            left.pos += 1;
            v
        } else {
            let v = set.keys[right.base_off + right.at];
            right.at += 1;
            right.pos += 1;
            v
        };
        set.keys[set.n] = val;
        set.n += 1;
    }
    Ok(())
}

fn merge_drops(set: &mut DropSet) -> Result<(), sift_host::SiftError> {
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(REL_VISIT_MERGE_DROPS) };
    let count = set.written;
    let mut run = set.width as u64;
    while run < count {
        let src = set.file;
        let mut new_fd = -1i32;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens new temp file under SIFT_HOST_TRY.
        let st = unsafe { sift_ks_drop_file_open_try(&mut new_fd, &mut eb) };
        if st != SiftStatus::Ok {
            // SAFETY: closes source temp file before returning error.
            unsafe { sift_ks_drop_file_close(src) };
            set.file = -1;
            return Err(err_from_buf(st, &eb));
        }
        set.file = new_fd;
        set.written = 0;
        let mut base = 0u64;
        let res = (|| -> Result<(), sift_host::SiftError> {
            while base < count {
                merge_pair(
                    set,
                    src,
                    base,
                    (base + run).min(count),
                    (base + 2 * run).min(count),
                )?;
                base += 2 * run;
            }
            if set.n > 0 {
                set.write_page()?;
            }
            Ok(())
        })();
        // SAFETY: closes source temp file.
        unsafe { sift_ks_drop_file_close(src) };
        res?;
        run *= 2;
    }
    Ok(())
}

fn clean_heaps(set: &mut DropSet) -> Result<bool, sift_host::SiftError> {
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(REL_VISIT_CLEAN_HEAPS) };
    let mut last: u32 = INVALID_OID;
    let count = set.written + set.n as u64;
    if set.file < 0 {
        set.keys[..set.n].sort_unstable();
    } else {
        set.spill_page()?;
        merge_drops(set)?;
    }
    let mut pos = 0u64;
    while pos < count {
        if set.file >= 0 {
            let mut tmp = vec![0u64; set.width];
            let n = read_page(set.file, &mut tmp, pos, count, set.width)?;
            set.keys[..n].copy_from_slice(&tmp[..n]);
            set.n = n;
        }
        for i in 0..set.n {
            let key = set.keys[i];
            let heapoid = (key >> 32) as u32;
            let xid = key as u32;
            // SAFETY: checks whether subtransaction `xid` is current.
            if heapoid == last || (xid != 0 && !unsafe { sift_ks_is_subxact_xid_current(xid) }) {
                continue;
            }
            last = heapoid;
            sift_drop_stats.unique_heaps.fetch_add(1, Ordering::Relaxed);
            let mut cleaned = false;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: drops unused stores for `heapoid` under SIFT_HOST_TRY.
            let st = unsafe { sift_ks_drop_unused_for_heap_try(heapoid, &mut cleaned, &mut eb) };
            if st != SiftStatus::Ok {
                set.close_file();
                return Err(err_from_buf(st, &eb));
            }
            if cleaned {
                sift_drop_stats.cleanups.fetch_add(1, Ordering::Relaxed);
            }
        }
        pos += set.width as u64;
    }
    set.close_file();
    Ok(last != INVALID_OID)
}

#[derive(Default)]
struct RelBackendState {
    drops: Option<DropSet>,
    first_drop: u32,
    pending_layout: Vec<u32>,
}

thread_local! {
    static REL_STATE: RefCell<RelBackendState> = RefCell::new(RelBackendState::default());
}

const SUBXACT_EVENT_COMMIT_SUB: i32 = 1;
const SUBXACT_EVENT_ABORT_SUB: i32 = 2;

/// Subtransaction callback for `sift_keystore_init` (`drop_subxact`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ks_drop_subxact(event: i32, sub: u32, parent: u32) {
    REL_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.drops.is_none() || sub != st.first_drop {
            return;
        }
        if event == SUBXACT_EVENT_COMMIT_SUB {
            st.first_drop = parent;
        } else if event == SUBXACT_EVENT_ABORT_SUB {
            if let Some(mut ds) = st.drops.take() {
                ds.close_file();
            }
            sift_drop_stats.queued.store(0, Ordering::Relaxed);
        }
    });
}

/// Transaction callback for `sift_keystore_init` (`layout_xact`).
///
/// # Safety
/// Called via `SIFT_RS_CALL` trampoline from PG's XactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_layout_xact(event: i32, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pure event classification helpers.
        let is_end = unsafe { sift_ks_xact_is_end(event) };
        // SAFETY: pure event classification helpers.
        let is_pre_end = unsafe { sift_ks_xact_is_pre_end(event) };
        if is_end {
            REL_STATE.with(|cell| {
                let mut st = cell.borrow_mut();
                st.drops = None;
                st.pending_layout.clear();
            });
            sift_drop_stats.queued.store(0, Ordering::Relaxed);
        }
        // SAFETY: queries `RecoveryInProgress()`.
        if !is_pre_end || unsafe { sift_ks_recovery_in_progress() } {
            return Ok(());
        }
        let stores: Vec<u32> = REL_STATE.with(|cell| cell.borrow().pending_layout.clone());
        for store in stores {
            // SAFETY: initializes store layout if it still exists in syscache.
            host_try(|eb| unsafe { sift_ks_init_store_if_exists_try(store, eb) })?;
        }
        Ok(())
    })
}

/// Registers xact and subxact callbacks (`sift_keystore_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_keystore_init() {
    // SAFETY: registers PG xact and subxact callbacks.
    unsafe { sift_ks_register_callbacks() };
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_find`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_find(
    heapoid: u32,
    attno: i16,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: queries pg_depend and pg_attribute under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_find_try(heapoid, attno, out_oid, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_finish_layout`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_finish_layout(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: writes empty keystore metapage/directory under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_rel_finish_layout_try(rel, SIFT_KEYSTORE_META_FLAG, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_ensure_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_ensure_all(
    needs: *const CKeystoreNeed,
    nneeds: usize,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nneeds == 0 || needs.is_null() {
            return Ok(());
        }
        // SAFETY: `needs` holds `nneeds` entries.
        let mut list: Vec<CKeystoreNeed> = unsafe { slice::from_raw_parts(needs, nneeds) }.to_vec();
        list.sort_by(|a, b| a.relid.cmp(&b.relid).then_with(|| a.attno.cmp(&b.attno)));
        let mut prev: Option<(u32, i16)> = None;
        for n in list {
            if prev == Some((n.relid, n.attno)) {
                continue;
            }
            let mut pending_store: u32 = INVALID_OID;
            // SAFETY: ensures keystore for `(n.heap, n.attno)` under SIFT_HOST_TRY.
            host_try(|eb| unsafe {
                sift_ks_ensure_one_try(n.heap, index, n.attno, &mut pending_store, eb)
            })?;
            if pending_store != INVALID_OID {
                REL_STATE.with(|cell| {
                    cell.borrow_mut().pending_layout.push(pending_store);
                });
            }
            prev = Some((n.relid, n.attno));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_note_drop`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_note_drop(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let mut xid = 0u32;
        // SAFETY: gets current xid if inside subtransaction under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_note_drop_xid_try(&mut xid, eb) })?;
        REL_STATE.with(|cell| {
            let mut st_rel = cell.borrow_mut();
            if st_rel.drops.is_none() {
                st_rel.drops = Some(DropSet::new());
                // SAFETY: reads current subtransaction ID.
                st_rel.first_drop = unsafe { sift_ks_current_subxid() };
            }
            if let Some(ds) = st_rel.drops.as_mut() {
                ds.add_drop(heapoid, xid)?;
            }
            Ok::<(), sift_host::SiftError>(())
        })?;
        sift_drop_stats.queued.fetch_add(1, Ordering::Relaxed);
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_finish_drops`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_finish_drops(
    deleted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let has_drops = REL_STATE.with(|cell| cell.borrow().drops.is_some());
        if !has_drops {
            // SAFETY: `deleted_out` is writable.
            unsafe { *deleted_out = false };
            return Ok(());
        }
        // SAFETY: pushes snapshot and drops unused scope journals (which may append to `drops`).
        host_try(|eb| unsafe { sift_ks_finish_drops_begin_try(eb) })?;
        let mut ds = REL_STATE.with(|cell| cell.borrow_mut().drops.take());
        sift_drop_stats.queued.store(0, Ordering::Relaxed);
        let deleted = match ds.as_mut() {
            Some(set) => clean_heaps(set)?,
            None => false,
        };
        // SAFETY: pops snapshot and calls `CommandCounterIncrement`.
        host_try(|eb| unsafe { sift_ks_finish_drops_end_try(eb) })?;
        // SAFETY: `deleted_out` is writable.
        unsafe { *deleted_out = deleted };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_col_value_store_drop_unused`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_drop_unused(err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let mut heaps_ptr: *mut u32 = ptr::null_mut();
        let mut nheaps: usize = 0;
        // SAFETY: scans pg_depend for keystore tables under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_ks_collect_all_drop_heaps_try(&mut heaps_ptr, &mut nheaps, eb)
        })?;
        if nheaps == 0 || heaps_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: `heaps_ptr` holds `nheaps` OIDs.
        let heaps = unsafe { slice::from_raw_parts(heaps_ptr, nheaps) };
        let mut set = DropSet::new();
        for &h in heaps {
            set.add_drop(h, 0)?;
        }
        // SAFETY: frees temporary heap OID array.
        unsafe { crate::r3_f1_ct_ffi::pg_free(heaps_ptr.cast::<c_void>()) };
        let _ = clean_heaps(&mut set)?;
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_follow_owner`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_follow_owner(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates owner of all keystores of `heapoid` under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_follow_owner_try(heapoid, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_follow_names`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_follow_names(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates names/namespaces of all keystores of `heapoid` under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_follow_names_try(heapoid, eb) })
    })
}

/// Suppresses unused import warning for `c_char`/`c_int` if needed.
const _: Option<(c_char, c_int)> = None;
