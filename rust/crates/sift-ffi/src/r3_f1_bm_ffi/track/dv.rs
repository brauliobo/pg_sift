//! Format 1 dead-address batcher & deletion-vector writer (`src/col/f1/track/dv.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::{host_alloc, host_realloc};
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_IMMUTABLE, SIFT_SEG_SCOPE, SiftMemTrackerC};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint::sift_rs_cseg_find_live;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::r3_f1_bm_ffi::track::{
    SIFT_COL_FORMAT_TOMBDV, SIFT_TOMB_DELETE, SiftTombC, TrackSegInfoC,
};

const DV_ROW_INSTR: u64 = 31;
const DV_GAIN_INSTR: u64 = 6200;
const DV_MIN_ROWS: u32 = 64;
const MARKS_CHUNK: usize = 8192;
const DV_ROUTE_PROBE: u32 = 256;

/// Test counter matching C `int64 sift_col_dead_segments`.
#[unsafe(no_mangle)]
pub static sift_col_dead_segments: AtomicI64 = AtomicI64::new(0);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DvCutInitC {
    pub flush_at: u32,
    pub xid: u32,
    pub cid: u32,
    pub cut_leaf: c_int,
    pub cut_att: i16,
    pub cut_name: bool,
    pub _pad: u8,
    pub cut_def_ptr: *const c_void,
}

unsafe extern "C" {
    fn sift_r3_dv_init(
        index: *mut c_void,
        old_rel: *mut c_void,
        out: *mut DvCutInitC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_slot_cut_val(
        slot: *mut c_void,
        upto: i16,
        cut_att: i16,
        cut_def: *const c_void,
        cut_name: bool,
        out_isnull: *mut bool,
        out_val: *mut i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_dir_read(
        index: *mut c_void,
        cut_leaf: c_int,
        has_val: bool,
        has_null: bool,
        lo: i64,
        hi: i64,
        out_snap: *mut *mut c_void,
        out_partial: *mut bool,
        out_segs: *mut *mut TrackSegInfoC,
        out_nsegs: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_dir_free(snap: *mut c_void, segs: *mut TrackSegInfoC);
    fn sift_r3_dv_append_many(
        index: *mut c_void,
        log: *mut c_void,
        ents: *const SiftTombC,
        n: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_lock_tomb(index: *mut c_void, lock: bool, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_dv_stamp_format(
        index: *mut c_void,
        log: *mut c_void,
        fmt: u8,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_encode_into(
        slots_ptr: *mut *mut SiftTombC,
        nslots: *mut u32,
        capslots: *mut u32,
        mcxt: *mut HostMemCtx,
        seg_gen: u64,
        unit: u32,
        xid: u32,
        cid: u32,
        rows: *const u32,
        nrows: u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_addr_idx_make(
        keys: *const u64,
        n: u32,
        mcxt: *mut HostMemCtx,
        out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_mem_begin(
        mt: *mut SiftMemTrackerC,
        mcxt: *mut HostMemCtx,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_dv_mem_check(mt: *mut SiftMemTrackerC, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_dv_test_phase_wait(eb: *mut SiftErrBuf) -> SiftStatus;
}

/// Rust-owned state backing opaque `SiftColDead *`.
#[derive(Debug)]
pub struct SiftColDeadRs {
    index: *mut c_void,
    log: *mut c_void,
    cxt: *mut HostMemCtx,
    xid: u32,
    cid: u32,
    keys: *mut u64,
    n: usize,
    cap: usize,
    flush_at: usize,
    cut_leaf: c_int,
    cut_att: i16,
    cut_def_ptr: *const c_void,
    cut_name: bool,
    cut_value: bool,
    cut_null: bool,
    cut_rows: u32,
    cut_lo: i64,
    cut_hi: i64,
}

struct FoundState<'a> {
    keys: &'a [u64],
    xid: u32,
    cid: u32,
    seg_gen: u64,
    mcxt: *mut HostMemCtx,
    slots: *mut SiftTombC,
    nslots: u32,
    capslots: u32,
    resolved: Vec<u64>,
    err: Option<SiftError>,
}

fn u64_lower_bound_from(keys: &[u64], mut lo: usize, target: u64) -> usize {
    let mut hi = keys.len();
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        if keys[mid] < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

unsafe extern "C" fn found_unit_cb(
    u: u32,
    rows: *const u32,
    at: *const u64,
    nrows: u32,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to stack-owned `FoundState` in `write_records`.
    let f = unsafe { &mut *(arg as *mut FoundState<'_>) };
    if f.err.is_some() || nrows == 0 {
        return;
    }
    // SAFETY: `rows` has `nrows` valid u32 elements.
    let dv_slots = unsafe { crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_count(rows, nrows) };
    if dv_slots >= nrows {
        return;
    }
    let mut eb = SiftErrBuf::default();
    // SAFETY: `f.slots`, `f.mcxt`, `rows` are valid for the duration of `write_records`.
    let st = unsafe {
        sift_r3_dv_encode_into(
            &mut f.slots,
            &mut f.nslots,
            &mut f.capslots,
            f.mcxt,
            f.seg_gen,
            u,
            f.xid,
            f.cid,
            rows,
            nrows,
            &mut eb,
        )
    };
    if let Err(e) = check_host_st(st, &eb) {
        f.err = Some(e);
        return;
    }
    // SAFETY: `at` has `nrows` ascending keys present in `f.keys`.
    let at_slice = unsafe { core::slice::from_raw_parts(at, nrows as usize) };
    let mut k = 0usize;
    for &key in at_slice {
        k = u64_lower_bound_from(f.keys, k, key);
        if k < f.keys.len() && f.keys[k] == key {
            f.resolved[k / 64] |= 1u64 << (k % 64);
        }
    }
}

impl SiftColDeadRs {
    fn keys_slice(&self) -> &[u64] {
        if self.n == 0 || self.keys.is_null() {
            &[]
        } else {
            // SAFETY: `self.keys` holds `self.n` initialized elements in `self.cxt`.
            unsafe { core::slice::from_raw_parts(self.keys, self.n) }
        }
    }

    fn dir_read(&self) -> Result<(*mut c_void, bool, *mut TrackSegInfoC, usize), SiftError> {
        let mut snap: *mut c_void = ptr::null_mut();
        let mut partial = false;
        let mut segs: *mut TrackSegInfoC = ptr::null_mut();
        let mut nsegs: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `self.index` is a valid Relation for the lifetime of `SiftColDeadRs`.
            unsafe {
                sift_r3_dv_dir_read(
                    self.index,
                    self.cut_leaf,
                    self.cut_value,
                    self.cut_null,
                    self.cut_lo,
                    self.cut_hi,
                    &mut snap,
                    &mut partial,
                    &mut segs,
                    &mut nsegs,
                    eb,
                )
            }
        })?;
        Ok((snap, partial, segs, nsegs.max(0) as usize))
    }

    fn append_marks(&self, keys: &[u64]) -> Result<(), SiftError> {
        if keys.is_empty() {
            return Ok(());
        }
        let chunk_len = keys.len().min(MARKS_CHUNK);
        let mut buf = vec![SiftTombC::default(); chunk_len];
        let mut done = 0usize;
        while done < keys.len() {
            let k = (keys.len() - done).min(MARKS_CHUNK);
            for i in 0..k {
                buf[i] = SiftTombC {
                    key: keys[done + i],
                    xid: self.xid,
                    cid: self.cid,
                    succ: 0,
                    kind: SIFT_TOMB_DELETE,
                    flags: 0,
                    seq: 0,
                };
            }
            crate::guard::host_try(|eb| {
                // SAFETY: `self.index`, `self.log`, `buf` are valid.
                unsafe {
                    sift_r3_dv_append_many(self.index, self.log, buf.as_ptr(), k as c_int, eb)
                }
            })?;
            done += k;
        }
        Ok(())
    }

    fn records_pay(&self) -> Result<bool, SiftError> {
        if (self.n as u32) < DV_MIN_ROWS {
            return Ok(false);
        }
        let (snap, _partial, segs, nsegs) = self.dir_read()?;
        let mut rows: u64 = 0;
        if !segs.is_null() {
            // SAFETY: `segs` holds `nsegs` initialized `TrackSegInfoC` items.
            let slice = unsafe { core::slice::from_raw_parts(segs, nsegs) };
            for s in slice {
                if s.kind == SIFT_SEG_IMMUTABLE {
                    rows = rows.saturating_add(s.ndocs);
                }
            }
        }
        // SAFETY: `snap` and `segs` were allocated by `sift_r3_dv_dir_read`.
        unsafe { sift_r3_dv_dir_free(snap, segs) };
        let thresh = rows.saturating_mul(DV_ROW_INSTR) / DV_GAIN_INSTR;
        Ok((self.n as u64) >= thresh)
    }

    fn write_records(&self) -> Result<Option<Vec<u64>>, SiftError> {
        let mut tmp_mcxt: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: static NUL-terminated label string, child of `self.cxt`.
            unsafe {
                crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_create(
                    self.cxt,
                    c"sift dead addresses lookup".as_ptr(),
                    false,
                    &mut tmp_mcxt,
                    eb,
                )
            }
        })?;

        let mut locked = false;
        let mut snap_out: *mut c_void = ptr::null_mut();
        let mut segs_out: *mut TrackSegInfoC = ptr::null_mut();

        let res: Result<Option<Vec<u64>>, SiftError> = (|| {
            crate::guard::host_try(|eb2| {
                // SAFETY: `self.index` is valid.
                unsafe { sift_r3_dv_lock_tomb(self.index, true, eb2) }
            })?;
            locked = true;

            let (snap, _partial, segs, nsegs) = self.dir_read()?;
            snap_out = snap;
            segs_out = segs;

            let seg_slice = if segs.is_null() {
                &[][..]
            } else {
                // SAFETY: `segs` has `nsegs` valid entries.
                unsafe { core::slice::from_raw_parts(segs, nsegs) }
            };
            let has_scope = seg_slice
                .iter()
                .any(|s| s.kind == SIFT_SEG_IMMUTABLE && (s.flags & SIFT_SEG_SCOPE) != 0);

            let keys = self.keys_slice();
            let nwords = keys.len().div_ceil(64);
            let mut found = FoundState {
                keys,
                xid: self.xid,
                cid: self.cid,
                seg_gen: 0,
                mcxt: tmp_mcxt,
                slots: ptr::null_mut(),
                nslots: 0,
                capslots: 0,
                resolved: vec![0u64; nwords],
                err: None,
            };

            if !has_scope {
                let mut addr_idx: *mut c_void = ptr::null_mut();
                crate::guard::host_try(|eb3| {
                    // SAFETY: `keys` and `tmp_mcxt` are valid.
                    unsafe {
                        sift_r3_dv_addr_idx_make(
                            keys.as_ptr(),
                            keys.len() as u32,
                            tmp_mcxt,
                            &mut addr_idx,
                            eb3,
                        )
                    }
                })?;

                for s in seg_slice {
                    if s.kind != SIFT_SEG_IMMUTABLE {
                        continue;
                    }
                    // SAFETY: `self.index`, `s.entry_ptr`, `tmp_mcxt` are valid.
                    let seg: *mut SiftColSegmentC = unsafe {
                        cseg_open_impl(self.index, s.entry_ptr.cast::<SiftSegEntry>(), tmp_mcxt)?
                    };
                    sift_col_dead_segments.fetch_add(1, Ordering::Relaxed);
                    found.seg_gen = s.seg_gen;
                    let mut eb_fl = SiftErrBuf::default();
                    // SAFETY: `seg`, `keys`, `addr_idx`, `found_unit_cb` are valid.
                    let fl_st = unsafe {
                        sift_rs_cseg_find_live(
                            seg,
                            keys.as_ptr(),
                            keys.len() as u32,
                            addr_idx,
                            found_unit_cb as *const c_void,
                            (&mut found as *mut FoundState<'_>).cast::<c_void>(),
                            &mut eb_fl,
                        )
                    };
                    let find_res = check_host_st(fl_st, &eb_fl);
                    // SAFETY: `seg` was opened by `cseg_open_impl`.
                    let close_res = unsafe { cseg_close_impl(seg) };
                    find_res?;
                    close_res?;
                    if let Some(e) = found.err.take() {
                        return Err(e);
                    }
                }
            }

            // SAFETY: no-op outside `SIFT_TESTING`; inside testing waits on delete phase.
            crate::guard::host_try(|eb4| unsafe { sift_r3_dv_test_phase_wait(eb4) })?;

            if found.nslots > 0 {
                crate::guard::host_try(|eb5| {
                    // SAFETY: `self.index` and `self.log` are valid.
                    unsafe {
                        sift_r3_dv_stamp_format(self.index, self.log, SIFT_COL_FORMAT_TOMBDV, eb5)
                    }
                })?;
                crate::guard::host_try(|eb6| {
                    // SAFETY: `found.slots` holds `found.nslots` valid `SiftTombC`.
                    unsafe {
                        sift_r3_dv_append_many(
                            self.index,
                            self.log,
                            found.slots,
                            found.nslots as c_int,
                            eb6,
                        )
                    }
                })?;
                let mut rest = Vec::with_capacity(keys.len());
                for (i, &k) in keys.iter().enumerate() {
                    if ((found.resolved[i / 64] >> (i % 64)) & 1) == 0 {
                        rest.push(k);
                    }
                }
                return Ok(Some(rest));
            }
            Ok(None)
        })();

        if locked {
            let mut eb_u = SiftErrBuf::default();
            // SAFETY: unlocking previously locked tombstone lock page.
            let _ = unsafe { sift_r3_dv_lock_tomb(self.index, false, &mut eb_u) };
        }
        if !snap_out.is_null() || !segs_out.is_null() {
            // SAFETY: freeing snapshot and segment list from `dir_read`.
            unsafe { sift_r3_dv_dir_free(snap_out, segs_out) };
        }
        if !tmp_mcxt.is_null() {
            // SAFETY: deleting temporary memory context created at top of function.
            unsafe { crate::r3_aex_ffi::sift_r3_mcxt_delete(tmp_mcxt) };
        }
        res
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        let mut mt = SiftMemTrackerC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `self.cxt` is valid.
            unsafe { sift_r3_dv_mem_begin(&mut mt, self.cxt, heb) }
        })?;
        if self.n == 0 {
            return Ok(());
        }
        // SAFETY: `self.keys` has `self.n` initialized elements.
        let ks = unsafe { core::slice::from_raw_parts_mut(self.keys, self.n) };
        ks.sort_unstable();
        let mut w = 1usize;
        for r in 1..ks.len() {
            if ks[r] != ks[w - 1] {
                ks[w] = ks[r];
                w += 1;
            }
        }
        self.n = w;
        if self.records_pay()?
            && let Some(rest) = self.write_records()?
        {
            self.append_marks(&rest)?;
            self.n = 0;
            // SAFETY: checks `col_dead_keys` budget and records highwater.
            crate::guard::host_try(|heb| unsafe { sift_r3_dv_mem_check(&mut mt, heb) })?;
            return Ok(());
        }
        self.append_marks(self.keys_slice())?;
        self.n = 0;
        // SAFETY: checks `col_dead_keys` budget and records highwater.
        crate::guard::host_try(|heb| unsafe { sift_r3_dv_mem_check(&mut mt, heb) })?;
        Ok(())
    }
}

/// # Safety
/// `index`, `log`, `old_rel`, `out`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dead_begin(
    index: *mut c_void,
    log: *mut c_void,
    old_rel: *mut c_void,
    out: *mut *mut SiftColDeadRs,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut init = DvCutInitC::default();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` and `old_rel` are valid PG Relations.
            unsafe { sift_r3_dv_init(index, old_rel, &mut init, heb) }
        })?;
        let mut cxt: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|heb| {
            // SAFETY: creates PG MemoryContext for `col_dead_keys` tracking.
            unsafe {
                let cur = crate::flip5_agg_exec::sift_host_current_mcxt();
                crate::r3_f1_bm_ffi::abi::sift_r3_mcxt_create(
                    cur,
                    c"sift dead addresses".as_ptr(),
                    false,
                    &mut cxt,
                    heb,
                )
            }
        })?;
        let state = Box::new(SiftColDeadRs {
            index,
            log,
            cxt,
            xid: init.xid,
            cid: init.cid,
            keys: ptr::null_mut(),
            n: 0,
            cap: 0,
            flush_at: (init.flush_at as usize).max(DV_MIN_ROWS as usize),
            cut_leaf: init.cut_leaf,
            cut_att: init.cut_att,
            cut_def_ptr: init.cut_def_ptr,
            cut_name: init.cut_name,
            cut_value: false,
            cut_null: false,
            cut_rows: 0,
            cut_lo: 0,
            cut_hi: 0,
        });
        // SAFETY: `out` is a valid non-null out pointer from C caller.
        unsafe { *out = Box::into_raw(state) };
        Ok(())
    })
}

/// # Safety
/// `d`, `old`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dead_note_row(
    d: *mut SiftColDeadRs,
    old: *mut c_void,
    upto: i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if d.is_null() {
            return Ok(());
        }
        // SAFETY: `d` was created by `sift_rs_col_dead_begin`.
        let st = unsafe { &mut *d };
        if st.cut_leaf < 0 {
            return Ok(());
        }
        let mut isnull = false;
        let mut val: i64 = 0;
        crate::guard::host_try(|heb| {
            // SAFETY: `old` is a valid TupleTableSlot and `cut_def_ptr` outlives `SiftColDeadRs`.
            unsafe {
                sift_r3_dv_slot_cut_val(
                    old,
                    upto,
                    st.cut_att,
                    st.cut_def_ptr,
                    st.cut_name,
                    &mut isnull,
                    &mut val,
                    heb,
                )
            }
        })?;
        if isnull {
            st.cut_null = true;
        } else {
            if st.cut_value {
                st.cut_lo = st.cut_lo.min(val);
                st.cut_hi = st.cut_hi.max(val);
            } else {
                st.cut_lo = val;
                st.cut_hi = val;
                st.cut_value = true;
            }
        }
        st.cut_rows += 1;
        if st.cut_rows == DV_ROUTE_PROBE {
            let (snap, partial, segs, _nsegs) = st.dir_read()?;
            if !partial {
                st.cut_leaf = -1;
            }
            // SAFETY: freeing snapshot from `dir_read`.
            unsafe { sift_r3_dv_dir_free(snap, segs) };
        }
        Ok(())
    })
}

/// # Safety
/// `d`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dead_add(
    d: *mut SiftColDeadRs,
    key: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `d` was created by `sift_rs_col_dead_begin`.
        let st = unsafe { &mut *d };
        if st.n >= st.flush_at {
            st.flush()?;
        }
        if st.n == st.cap {
            let mut mt = SiftMemTrackerC::default();
            crate::guard::host_try(|heb| {
                // SAFETY: tracks `col_dead_keys` allocation in `st.cxt`.
                unsafe { sift_r3_dv_mem_begin(&mut mt, st.cxt, heb) }
            })?;
            let new_cap = (st.cap * 2).max(1024).min(st.flush_at);
            let bytes = new_cap * size_of::<u64>();
            st.keys = if st.keys.is_null() {
                // SAFETY: allocates in `st.cxt`.
                unsafe { host_alloc(st.cxt, bytes, 8, false) }.cast::<u64>()
            } else {
                // SAFETY: reallocates previous `host_alloc` pointer in `st.cxt`.
                unsafe { host_realloc(st.keys.cast(), bytes) }.cast::<u64>()
            };
            st.cap = new_cap;
            // SAFETY: checks `col_dead_keys` budget and records highwater.
            crate::guard::host_try(|heb| unsafe { sift_r3_dv_mem_check(&mut mt, heb) })?;
        }
        // SAFETY: `st.n < st.cap` and `st.keys` is valid.
        unsafe { *st.keys.add(st.n) = key };
        st.n += 1;
        Ok(())
    })
}

/// # Safety
/// `d`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dead_end(
    d: *mut SiftColDeadRs,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if d.is_null() {
            return Ok(());
        }
        // SAFETY: `d` was created by `sift_rs_col_dead_begin` and is consumed here.
        let mut boxed = unsafe { Box::from_raw(d) };
        let res = boxed.flush();
        if !boxed.cxt.is_null() {
            // SAFETY: deletes PG MemoryContext owned by `boxed`.
            unsafe { crate::r3_aex_ffi::sift_r3_mcxt_delete(boxed.cxt) };
        }
        res
    })
}
