//! Thin C-ABI FFI shim for `src/table/f2/col_delta/foreign.c`.
//!
//! Run-length coalescing, tail merge, settled-writer pruning, newest-first
//! writer scanning, and LRU ordering live in `#![forbid(unsafe_code)]`
//! `sift_table_f2::col_delta::foreign`.
//!
//! When PG host ops are registered (via `sift_rs_foreign_set_host_ops`), each
//! `ForeignLog`'s run array allocates inside its own `SiftBackendCacheContext`
//! child context and requests `sift_cache_room` before growing, preserving
//! exact `foreign.c` budget & RSS accounting (including `6a467ef3c5`).

use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;
use std::collections::HashMap;

use sift_abi::HostMemCtx;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::{
    ForeignEntryHdr, ForeignKey, ForeignRun, lru_remove, lru_touch, merge_runs_tail,
    retain_runs_in_place, scan_matching_runs,
};

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::f1_tbl_dml_ffi::f2_col_delta::CSiftColDeltaWatch;
use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaEntryHdr;

const INITIAL_RUN_CAP: usize = 8;

/// Host cache-context callbacks registered by PostgreSQL at `_PG_init`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CForeignHostOps {
    pub shared_cx: unsafe extern "C" fn() -> *mut HostMemCtx,
    pub resync_cx: unsafe extern "C" fn(),
    pub reset_cx: unsafe extern "C" fn(),
    pub cache_room: unsafe extern "C" fn(bytes: usize) -> bool,
}

impl From<&CSiftColDeltaEntryHdr> for ForeignEntryHdr {
    #[inline]
    fn from(h: &CSiftColDeltaEntryHdr) -> Self {
        Self {
            part_gen: h.part_gen,
            granule_id: h.granule_id,
            tid_blk: h.tid_blk,
            tid_off: h.tid_off,
            row_ordinal: h.row_ordinal,
            rec_bytes: h.rec_bytes,
            ncols: h.ncols,
            flags: h.flags,
            xmin: h.xmin,
            cid: h.cid,
        }
    }
}

impl From<ForeignEntryHdr> for CSiftColDeltaEntryHdr {
    #[inline]
    fn from(h: ForeignEntryHdr) -> Self {
        Self {
            part_gen: h.part_gen,
            granule_id: h.granule_id,
            tid_blk: h.tid_blk,
            tid_off: h.tid_off,
            row_ordinal: h.row_ordinal,
            rec_bytes: h.rec_bytes,
            ncols: h.ncols,
            flags: h.flags,
            xmin: h.xmin,
            cid: h.cid,
        }
    }
}

enum ForeignRuns {
    Pg {
        ptr: *mut ForeignRun,
        len: usize,
        cap: usize,
    },
    Rust(Vec<ForeignRun>),
}

impl ForeignRuns {
    fn new(host: Option<CForeignHostOps>) -> Self {
        if host.is_some() {
            Self::Pg {
                ptr: ptr::null_mut(),
                len: 0,
                cap: 0,
            }
        } else {
            Self::Rust(Vec::new())
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Pg { len, .. } => *len,
            Self::Rust(v) => v.len(),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[ForeignRun] {
        match self {
            Self::Pg { ptr, len, .. } => {
                // SAFETY: `ptr` has `len` initialized `ForeignRun` elements when non-null.
                unsafe { opt_slice(*ptr, *len) }
            }
            Self::Rust(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [ForeignRun] {
        match self {
            Self::Pg { ptr, len, .. } => {
                // SAFETY: `ptr` has `len` initialized `ForeignRun` elements when non-null.
                unsafe { opt_slice_mut(*ptr, *len) }
            }
            Self::Rust(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    fn needs_grow_bytes(&self) -> Option<usize> {
        match self {
            Self::Pg { len, cap, .. } if *len == *cap => {
                let new_cap = (*cap * 2).max(INITIAL_RUN_CAP);
                Some((new_cap - *cap) * size_of::<ForeignRun>())
            }
            _ => None,
        }
    }

    fn push(&mut self, run: ForeignRun, host: Option<CForeignHostOps>) -> bool {
        let mut grew = false;
        match self {
            Self::Pg { ptr, len, cap } => {
                if *len == *cap {
                    let Some(ops) = host else {
                        return false;
                    };
                    let new_cap = (*cap * 2).max(INITIAL_RUN_CAP);
                    let need = new_cap * size_of::<ForeignRun>();
                    // SAFETY: `cache_room` already ran outside `FOREIGN` borrow; allocates in shared `foreign_cx`.
                    let new_ptr = unsafe {
                        let cx = (ops.shared_cx)();
                        if cx.is_null() {
                            return false;
                        }
                        let p = host_alloc(cx, need, align_of::<ForeignRun>(), false)
                            .cast::<ForeignRun>();
                        if p.is_null() {
                            return false;
                        }
                        if !ptr.is_null() {
                            if *len > 0 {
                                ptr::copy_nonoverlapping(*ptr, p, *len);
                            }
                            host_free((*ptr).cast());
                        }
                        p
                    };
                    *ptr = new_ptr;
                    *cap = new_cap;
                    grew = true;
                }
                // SAFETY: `*len < *cap` and `*ptr` is valid for `*cap` elements.
                unsafe { ptr::write((*ptr).add(*len), run) };
                *len += 1;
            }
            Self::Rust(v) => v.push(run),
        }
        grew
    }

    fn retain(&mut self, f: impl FnMut(&ForeignRun) -> bool) {
        match self {
            Self::Pg { ptr, len, .. } => {
                // SAFETY: `ptr` has `*len` initialized elements when non-null.
                let slice = unsafe { opt_slice_mut(*ptr, *len) };
                *len = retain_runs_in_place(slice, f);
            }
            Self::Rust(v) => v.retain(f),
        }
    }

    fn clear_for_reset(&mut self, host: Option<CForeignHostOps>) {
        match self {
            Self::Pg { ptr, len, cap } => {
                *len = 0;
                if !ptr.is_null()
                    && *cap > INITIAL_RUN_CAP
                    && let Some(ops) = host
                {
                    let old_ptr = *ptr;
                    *ptr = ptr::null_mut();
                    *cap = 0;
                    // SAFETY: frees oversized run array in `foreign_cx`.
                    unsafe {
                        host_free(old_ptr.cast());
                        (ops.resync_cx)();
                    }
                }
            }
            Self::Rust(v) => {
                v.clear();
                v.shrink_to_fit();
            }
        }
    }

    fn release_pg(&mut self, host: Option<CForeignHostOps>) {
        if let Self::Pg { ptr, len, cap } = self {
            let old_ptr = *ptr;
            *ptr = ptr::null_mut();
            *len = 0;
            *cap = 0;
            if !old_ptr.is_null()
                && let Some(ops) = host
            {
                // SAFETY: frees run array in `foreign_cx`.
                unsafe {
                    host_free(old_ptr.cast());
                    (ops.resync_cx)();
                }
            }
        }
    }
}

struct ForeignLog {
    watch: CSiftColDeltaWatch,
    appends: u64,
    xmin: u32,
    counted: bool,
    seq: u64,
    following: bool,
    runs: ForeignRuns,
    maxspan: u32,
    tick: u64,
}

impl ForeignLog {
    fn new(host: Option<CForeignHostOps>) -> Self {
        Self {
            watch: CSiftColDeltaWatch::default(),
            appends: 0,
            xmin: 0,
            counted: false,
            seq: 0,
            following: false,
            runs: ForeignRuns::new(host),
            maxspan: 0,
            tick: 0,
        }
    }

    fn reset(&mut self, host: Option<CForeignHostOps>) {
        self.runs.clear_for_reset(host);
        self.seq = 0;
        self.maxspan = 0;
        self.watch.npages = 0;
    }

    fn keep(&mut self, h: &ForeignEntryHdr, seq: u64, host: Option<CForeignHostOps>) -> bool {
        if let Some(last) = self.runs.as_mut_slice().last_mut()
            && last.continues(h, seq)
        {
            let span = last.extend_with(h);
            self.maxspan = self.maxspan.max(span);
            return false;
        }
        let grew = self.runs.push(ForeignRun::new_single(h, seq), host);
        self.maxspan = self.maxspan.max(1);
        grew
    }
}

#[derive(Default)]
struct ForeignCache {
    logs: HashMap<ForeignKey, ForeignLog>,
    lru: Vec<ForeignKey>,
    active: Option<ForeignKey>,
}

impl ForeignCache {
    fn drop_key(&mut self, key: ForeignKey, host: Option<CForeignHostOps>) {
        if self.active == Some(key) {
            self.active = None;
        }
        if let Some(mut log) = self.logs.remove(&key) {
            log.runs.release_pg(host);
        }
        lru_remove(&mut self.lru, key);
        if self.logs.is_empty() {
            let _ = core::mem::take(&mut self.logs);
            let _ = core::mem::take(&mut self.lru);
            if let Some(ops) = host {
                // SAFETY: resets empty `foreign_cx` to reclaim AllocSet blocks.
                unsafe { (ops.reset_cx)() };
            }
        }
    }
}

thread_local! {
    static FOREIGN_HOST: Cell<Option<CForeignHostOps>> = const { Cell::new(None) };
    static FOREIGN: RefCell<ForeignCache> = RefCell::new(ForeignCache::default());
}

/// Registers PG cache-context callbacks for `cd_foreign`.
///
/// # Safety
/// `ops` must be null or point to a valid `CForeignHostOps`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_foreign_set_host_ops(ops: *const CForeignHostOps) {
    // SAFETY: caller guarantees `ops` is null or readable.
    let val = unsafe { ops.as_ref() }.copied();
    FOREIGN_HOST.with(|c| c.set(val));
}

/// Drops all foreign column-delta logs belonging to `loc`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_foreign_forget(loc: *const RelFileLocator) {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    let Some(&target) = (unsafe { loc.as_ref() }) else {
        return;
    };
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        let victims: Vec<ForeignKey> = fc.lru.iter().copied().filter(|k| k.loc == target).collect();
        for k in victims {
            fc.drop_key(k, host);
        }
    });
}

/// Returns the oldest evictable tick (`u64::MAX` when none).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_foreign_oldest(used_in_xact: unsafe extern "C" fn(u64) -> bool) -> u64 {
    FOREIGN.with(|cell| {
        let Ok(fc) = cell.try_borrow() else {
            return u64::MAX;
        };
        for &k in &fc.lru {
            if let Some(l) = fc.logs.get(&k) {
                // SAFETY: `used_in_xact` is a non-throwing PG cache-tick check.
                if fc.active != Some(k) || !unsafe { used_in_xact(l.tick) } {
                    return l.tick;
                }
            }
        }
        u64::MAX
    })
}

/// Evicts the least recently used evictable foreign log.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_foreign_evict_one(
    used_in_xact: unsafe extern "C" fn(u64) -> bool,
) -> bool {
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let Ok(mut fc) = cell.try_borrow_mut() else {
            return false;
        };
        let victim = fc.lru.iter().copied().find(|&k| {
            fc.logs.get(&k).is_some_and(|l| {
                // SAFETY: `used_in_xact` is a non-throwing PG cache-tick check.
                fc.active != Some(k) || !unsafe { used_in_xact(l.tick) }
            })
        });
        if let Some(k) = victim {
            fc.drop_key(k, host);
            true
        } else {
            false
        }
    })
}

/// Opens/activates the foreign log for `(loc, part_id, part_gen, granule)`, prunes settled
/// runs against `tx_xmin`, and returns whether the log must re-follow the chain.
///
/// # Safety
/// `loc` and `watch_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_foreign_prepare(
    loc: *const RelFileLocator,
    part_id: u64,
    part_gen: u64,
    granule: u32,
    tx_xmin: u32,
    primary: bool,
    appends: u64,
    tick: u64,
    xid_precedes: unsafe extern "C" fn(u32, u32) -> bool,
    watch_out: *mut CSiftColDeltaWatch,
    need_follow_out: *mut bool,
    sorted_out: *mut c_int,
) {
    // SAFETY: caller guarantees `loc` is valid when non-null.
    let Some(&l) = (unsafe { loc.as_ref() }) else {
        return;
    };
    let host = FOREIGN_HOST.with(Cell::get);
    let key = ForeignKey {
        part_id,
        part_gen,
        loc: l,
        granule,
    };
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        fc.logs.entry(key).or_insert_with(|| ForeignLog::new(host));
        lru_touch(&mut fc.lru, key);
        fc.active = Some(key);
        if let Some(log) = fc.logs.get_mut(&key) {
            if log.following {
                log.reset(host);
            }
            if log.xmin != tx_xmin {
                // SAFETY: `xid_precedes` is non-throwing `TransactionIdPrecedes`.
                if unsafe { xid_precedes(tx_xmin, log.xmin) } {
                    log.reset(host);
                } else {
                    log.runs.retain(|r| {
                        // SAFETY: `xid_precedes` is non-throwing.
                        !unsafe { xid_precedes(r.xmin, tx_xmin) }
                    });
                }
                log.xmin = tx_xmin;
            }
            log.tick = tick;
            let need_meta = !primary || !log.counted || log.appends != appends;
            // SAFETY: non-null output pointers are writable per caller contract.
            unsafe {
                if !watch_out.is_null() {
                    *watch_out = log.watch;
                }
                if !need_follow_out.is_null() {
                    *need_follow_out = need_meta;
                }
                if !sorted_out.is_null() {
                    *sorted_out = log.runs.len() as c_int;
                }
            }
        }
    });
}

pub extern "C" fn sift_rs_foreign_begin_follow() {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.following = true;
        }
    });
}

/// Resets the active foreign log and writes its cleared watch to `watch_out`.
///
/// # Safety
/// `watch_out` must be null or writable.
pub unsafe extern "C" fn sift_rs_foreign_reset_active(watch_out: *mut CSiftColDeltaWatch) {
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.reset(host);
            if !watch_out.is_null() {
                // SAFETY: caller guarantees `watch_out` is writable.
                unsafe { *watch_out = log.watch };
            }
        }
    });
}

pub(crate) fn sift_rs_foreign_advance_seq(delta: u64) {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.seq = log.seq.wrapping_add(delta);
        }
    });
}

/// Appends one decoded record header to the active foreign log (coalescing into runs).
///
/// # Safety
/// `h` must be a valid `CSiftColDeltaEntryHdr` pointer.
pub unsafe extern "C" fn sift_rs_foreign_keep(h: *const CSiftColDeltaEntryHdr) {
    // SAFETY: caller guarantees `h` is valid when non-null.
    let Some(hdr_ref) = (unsafe { h.as_ref() }) else {
        return;
    };
    let hdr = ForeignEntryHdr::from(hdr_ref);
    let host = FOREIGN_HOST.with(Cell::get);
    let room_need = FOREIGN.with(|cell| {
        let fc = cell.borrow();
        let k = fc.active?;
        let log = fc.logs.get(&k)?;
        if let Some(last) = log.runs.as_slice().last()
            && last.continues(&hdr, log.seq)
        {
            return None;
        }
        log.runs.needs_grow_bytes()
    });
    if let (Some(need), Some(ops)) = (room_need, host) {
        // SAFETY: invoked outside `FOREIGN` borrow so cache eviction callbacks may re-enter.
        let _ = unsafe { (ops.cache_room)(need) };
    }
    let grew = FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            let seq = log.seq;
            log.seq = log.seq.wrapping_add(1);
            return log.keep(&hdr, seq, host);
        }
        false
    });
    if grew && let Some(ops) = host {
        // SAFETY: invoked outside `FOREIGN` borrow.
        unsafe { (ops.resync_cx)() };
    }
}

/// Finalizes a follow pass on the active foreign log: updates watch, merges newly added runs,
/// and updates appends/counted/tick metadata.
///
/// # Safety
/// `watch` may be null (if not followed) or valid.
pub unsafe extern "C" fn sift_rs_foreign_finish(
    followed: bool,
    sorted: c_int,
    watch: *const CSiftColDeltaWatch,
    appends: u64,
    primary: bool,
    tick: u64,
) {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            if followed {
                // SAFETY: `watch` is valid when `followed` is true and non-null.
                if let Some(&w) = unsafe { watch.as_ref() } {
                    log.watch = w;
                }
                merge_runs_tail(log.runs.as_mut_slice(), sorted.max(0) as usize);
                log.following = false;
                log.tick = tick;
            }
            log.appends = appends;
            log.counted = primary;
        }
    });
}

/// Emits matching headers for `tid` from the active foreign log in newest-first `seq` order,
/// invoking `emit(emit_ctx, &hdr)` until `emit` returns true (stop) or all matches end.
///
/// # Safety
/// `emit` must not longjmp across Rust frames.
pub unsafe extern "C" fn sift_rs_foreign_scan_writers(
    tid: u64,
    emit: unsafe extern "C" fn(
        ctx: *mut core::ffi::c_void,
        hdr: *const CSiftColDeltaEntryHdr,
    ) -> bool,
    emit_ctx: *mut core::ffi::c_void,
) {
    let hdrs = FOREIGN.with(|cell| {
        let fc = cell.borrow();
        let Some(k) = fc.active else {
            return sift_table_f2::col_delta::ScanHdrs::new();
        };
        let Some(log) = fc.logs.get(&k) else {
            return sift_table_f2::col_delta::ScanHdrs::new();
        };
        scan_matching_runs(log.runs.as_slice(), log.maxspan, tid)
    });
    for &h in hdrs.as_slice() {
        let ch = CSiftColDeltaEntryHdr::from(h);
        // SAFETY: `emit` is a non-throwing C writer accumulator.
        if unsafe { emit(emit_ctx, &ch) } {
            break;
        }
    }
}

/// Scans records on `page` from `from_used` for `(part_gen, granule)` with `xmin >= tx_xmin`,
/// advancing `seq` for skipped records and coalescing kept headers into the active foreign log.
///
/// # Safety
/// `page` must point to an 8192-byte column-delta page; `xid_precedes` must not longjmp.
pub unsafe extern "C" fn sift_rs_foreign_visit_page_recs(
    page: *const core::ffi::c_char,
    from_used: u32,
    part_gen: u64,
    granule: u32,
    tx_xmin: u32,
    xid_precedes: unsafe extern "C" fn(u32, u32) -> bool,
) {
    use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
        CSiftColDeltaRecs, sift_col_delta_rec_rows, sift_col_delta_recs_init_hdrs,
        sift_col_delta_recs_next,
    };
    use sift_abi::SIFT_RS_BLCKSZ;
    use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
    use sift_host::SIFT_PAGE_DATA_OFFSET;

    // SAFETY: `page` points to an 8192-byte page when non-null.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    if buf.is_empty() {
        return;
    }
    let data_off = SIFT_PAGE_DATA_OFFSET as usize;
    let start_off = if from_used > 0 {
        data_off + from_used as usize
    } else {
        data_off + 64
    };
    let end_off =
        (data_off + sift_table_f2::col_delta::watch_page_used(buf) as usize).min(buf.len());
    let mut off = start_off;
    while let Some((rec_bytes, rec_pg, rec_gran, rec_xmin)) =
        sift_table_f2::col_delta::foreign::decode_foreign_rec_prefix(&buf[off..end_off])
    {
        // SAFETY: `xid_precedes` is non-throwing `TransactionIdPrecedes`; `buf[off..off+rec_bytes]` is valid.
        unsafe {
            if rec_pg != part_gen || rec_gran != granule || xid_precedes(rec_xmin, tx_xmin) {
                let rows = sift_col_delta_rec_rows(buf.as_ptr().add(off));
                sift_rs_foreign_advance_seq(u64::from(rows));
            } else {
                let mut recs: CSiftColDeltaRecs = core::mem::MaybeUninit::zeroed().assume_init();
                let mut rec_ptr: *const u8 = ptr::null();
                let mut row = SiftColDeltaEntryHdr::default();
                sift_col_delta_recs_init_hdrs(
                    &mut recs,
                    buf.as_ptr().add(off),
                    buf.as_ptr().add(off + rec_bytes),
                );
                while sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut row) {
                    let ch = CSiftColDeltaEntryHdr {
                        part_gen: row.part_gen,
                        granule_id: row.granule_id,
                        tid_blk: row.tid_blk,
                        tid_off: row.tid_off,
                        row_ordinal: row.row_ordinal,
                        rec_bytes: row.rec_bytes,
                        ncols: row.ncols,
                        flags: row.flags,
                        xmin: row.xmin,
                        cid: row.cid,
                    };
                    sift_rs_foreign_keep(&ch);
                }
            }
        }
        off += rec_bytes;
    }
}
