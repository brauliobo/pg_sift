//! Rust orchestration for Format 1 DV settle/fold/rekey and net preagg sidecar maintenance
//! (`maint/{dvfold,net}.c`).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_reset;
use crate::r3_f1_bm_ffi::maint::pick::{SiftDvMoveC, sift_rs_dv_rekey_target};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint_ffi::{sift_rs_cseg_clear_rows, sift_rs_cseg_row_keys};
use crate::r3_f1_bm_ffi::seg::net_ffi::{sift_rs_cseg_net_build, sift_rs_cseg_net_due};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_close, sift_rs_cseg_live, sift_rs_cseg_open,
};
use crate::r3_f1_bm_ffi::track::SiftTombC;

const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_COL_UNIT_MAX_ROWS: usize = 74_496;
const SIFT_MAX_EXTENTS: usize = 1002;

/// C-ABI mirror of `SiftExtent` (`src/core/f1/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftExtentC {
    pub start: u32,
    pub nblocks: u32,
}

/// Rust-managed `DvSettle` (replaces `struct DvSettle` in `dvfold.c`).
#[derive(Debug)]
pub struct DvSettleRs {
    index: *mut c_void,
    segcx: *mut HostMemCtx,
    segs: Vec<SiftSegEntry>,
    seg: *mut SiftColSegmentC,
    cur_gen: u64,
    rows: Vec<u32>,
    live: Vec<u64>,
    mask: Vec<u64>,
}

impl DvSettleRs {
    fn open_seg(&mut self, gen_id: u64) -> Result<*mut SiftColSegmentC, SiftError> {
        if !self.seg.is_null() && self.cur_gen == gen_id {
            return Ok(self.seg);
        }
        if !self.seg.is_null() {
            let old = self.seg;
            self.seg = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_close(old, eb) })?;
        }
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(self.segcx, eb) })?;
        self.cur_gen = gen_id;
        if let Ok(pos) = self.segs.binary_search_by_key(&gen_id, |e| e.seg_gen) {
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_rs_cseg_open(self.index, &self.segs[pos], self.segcx, &mut seg, eb)
            })?;
            self.seg = seg;
        }
        Ok(self.seg)
    }

    fn close_seg(&mut self) -> Result<(), SiftError> {
        if !self.seg.is_null() {
            let old = self.seg;
            self.seg = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_close(old, eb) })?;
        }
        Ok(())
    }
}

/// Allocates a `DvSettleRs` sorted by immutable segment generation.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dv_settle_new(
    index: *mut c_void,
    segcx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
) -> *mut c_void {
    let mut imm: Vec<SiftSegEntry> = (0..(nsegs.max(0) as usize))
        .map(|i| unsafe { *segs.add(i) })
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
        .collect();
    imm.sort_unstable_by_key(|e| e.seg_gen);
    let nw = (SIFT_COL_UNIT_MAX_ROWS + 63) / 64;
    let st = Box::new(DvSettleRs {
        index,
        segcx,
        segs: imm,
        seg: ptr::null_mut(),
        cur_gen: 0,
        rows: vec![0u32; SIFT_COL_UNIT_MAX_ROWS],
        live: vec![0u64; nw],
        mask: vec![0u64; nw],
    });
    Box::into_raw(st).cast()
}

/// Closes any open segment and frees `DvSettleRs`.
///
/// # Safety
/// `st` must come from `sift_rs_dv_settle_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dv_settle_free(
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !st.is_null() {
            let mut boxed = unsafe { Box::from_raw(st.cast::<DvSettleRs>()) };
            boxed.close_seg()?;
        }
        Ok(())
    })
}

/// Checks if a decoded DV record `(gen, part, row_lo, span)` still has live rows in its segment.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dv_settle_rec_live(
    st_p: *mut c_void,
    seg_gen: u64,
    part: u32,
    row_lo: u32,
    span: u32,
    or_bits_cb: unsafe extern "C" fn(rec: *const c_void, mask: *mut u64),
    rec: *const c_void,
    seg_out: *mut *mut SiftColSegmentC,
    live_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let st = unsafe { &mut *st_p.cast::<DvSettleRs>() };
        let seg = st.open_seg(seg_gen)?;
        if !seg_out.is_null() {
            unsafe { *seg_out = seg };
        }
        if seg.is_null() {
            unsafe { *live_out = false };
            return Ok(());
        }
        let nsb = unsafe { (*seg).nsb };
        if part >= nsb {
            unsafe { *live_out = false };
            return Ok(());
        }
        let nrows = unsafe { (*(*seg).sbdir.add(part as usize)).nrows };
        if row_lo + span > nrows {
            unsafe { *live_out = false };
            return Ok(());
        }
        let nw = ((nrows as usize) + 63) / 64;
        st.mask[..nw].fill(0);
        unsafe { or_bits_cb(rec, st.mask.as_mut_ptr()) };
        host_try(|eb| unsafe { sift_rs_cseg_live(seg, part, st.live.as_mut_ptr(), eb) })?;
        let any = st.mask[..nw]
            .iter()
            .zip(st.live[..nw].iter())
            .any(|(&m, &l)| (m & l) != 0);
        unsafe { *live_out = any };
        Ok(())
    })
}

impl DvSettleRs {
    fn open_part_rows(
        &mut self,
        seg_gen: u64,
        part: u32,
        row_lo: u32,
        span: u32,
        rows_cb: unsafe extern "C" fn(rec: *const c_void, rows: *mut u32),
        rec: *const c_void,
    ) -> Result<*mut SiftColSegmentC, SiftError> {
        let seg = self.open_seg(seg_gen)?;
        if seg.is_null() {
            return Ok(ptr::null_mut());
        }
        let nsb = unsafe { (*seg).nsb };
        if part >= nsb || row_lo + span > unsafe { (*(*seg).sbdir.add(part as usize)).nrows } {
            return Ok(ptr::null_mut());
        }
        unsafe { rows_cb(rec, self.rows.as_mut_ptr()) };
        Ok(seg)
    }
}

/// Resolves row keys for a decoded DV record into `keys_out[0..count]`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dv_settle_rec_keys(
    st_p: *mut c_void,
    seg_gen: u64,
    part: u32,
    row_lo: u32,
    span: u32,
    count: u32,
    only_live: bool,
    rows_cb: unsafe extern "C" fn(rec: *const c_void, rows: *mut u32),
    rec: *const c_void,
    keys_out: *mut u64,
    nkeys_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let st = unsafe { &mut *st_p.cast::<DvSettleRs>() };
        let seg = st.open_part_rows(seg_gen, part, row_lo, span, rows_cb, rec)?;
        if seg.is_null() {
            unsafe { *nkeys_out = 0 };
            return Ok(());
        }
        let mut n = count as usize;
        if only_live {
            let mut nm = 0usize;
            for i in 0..n {
                let r = st.rows[i] as usize;
                if ((st.live[r / 64] >> (r % 64)) & 1) != 0 {
                    st.rows[nm] = st.rows[i];
                    nm += 1;
                }
            }
            n = nm;
        }
        if n > 0 {
            host_try(|eb| unsafe {
                sift_rs_cseg_row_keys(seg, part, st.rows.as_ptr(), n as u32, keys_out, eb)
            })?;
        }
        unsafe { *nkeys_out = n as u32 };
        Ok(())
    })
}

/// Clears rows for a foldable DV record in `DvSettleRs`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dv_settle_fold_rec(
    st_p: *mut c_void,
    seg_gen: u64,
    part: u32,
    row_lo: u32,
    span: u32,
    count: u32,
    rows_cb: unsafe extern "C" fn(rec: *const c_void, rows: *mut u32),
    rec: *const c_void,
    cleared_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let st = unsafe { &mut *st_p.cast::<DvSettleRs>() };
        let seg = st.open_part_rows(seg_gen, part, row_lo, span, rows_cb, rec)?;
        if seg.is_null() {
            unsafe { *cleared_out = 0 };
            return Ok(());
        }
        let mut cl: i64 = 0;
        host_try(|eb| unsafe {
            sift_rs_cseg_clear_rows(seg, part, st.rows.as_ptr(), count, &mut cl, eb)
        })?;
        unsafe { *cleared_out = cl.max(0) as u64 };
        Ok(())
    })
}

/// Splits old extents at `keep_pages` and appends new extents for `sift_col_net_write`.
///
/// # Safety
/// All slices must have sufficient capacity (`old_ext[..nold]`, `add_ext[..nadd]`,
/// `list_out[..nold+nadd]`, `rel_out[..nold+1]`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_net_split_extents(
    old_ext: *const SiftExtentC,
    nold: u32,
    keep_pages: u32,
    add_ext: *const SiftExtentC,
    nadd: c_int,
    list_out: *mut SiftExtentC,
    nlist_out: *mut c_int,
    rel_out: *mut SiftExtentC,
    nrel_out: *mut c_int,
    blocks_out: *mut u64,
) -> bool {
    let mut left = keep_pages;
    let mut nlist = 0usize;
    let mut nrel = 0usize;
    for e in 0..(nold as usize) {
        let ex = unsafe { *old_ext.add(e) };
        let n = ex.nblocks.min(left);
        left -= n;
        if n > 0 {
            unsafe {
                *list_out.add(nlist) = SiftExtentC {
                    start: ex.start,
                    nblocks: n,
                };
            }
            nlist += 1;
        }
        if n < ex.nblocks {
            unsafe {
                *rel_out.add(nrel) = SiftExtentC {
                    start: ex.start + n,
                    nblocks: ex.nblocks - n,
                };
            }
            nrel += 1;
        }
    }
    let mut blocks = 0u64;
    for i in 0..(nadd.max(0) as usize) {
        let ex = unsafe { *add_ext.add(i) };
        unsafe { *list_out.add(nlist) = ex };
        nlist += 1;
        blocks += u64::from(ex.nblocks);
    }
    unsafe {
        *nlist_out = nlist as c_int;
        *nrel_out = nrel as c_int;
        *blocks_out = blocks;
    }
    nlist <= SIFT_MAX_EXTENTS
}

/// Rust implementation of `maint_net_refresh` segment scan loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_net_refresh_scan(
    index: *mut c_void,
    scx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    write_cb: unsafe extern "C" fn(
        index: *mut c_void,
        entry: *const SiftSegEntry,
        net: *mut StringInfoDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    switch_cb: unsafe extern "C" fn(cx: *mut HostMemCtx) -> *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nsegs.max(0) as usize;
        let mut largest = 0u64;
        for i in 0..n {
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_IMMUTABLE {
                largest = largest.max(e.ndocs);
            }
        }
        for i in 0..n {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE
                || (e.flags & SIFT_SEG_DIRTY) == 0
                || e.ndocs.saturating_mul(2) < largest
            {
                continue;
            }
            let old = unsafe { switch_cb(scx) };
            let step = (|| -> Result<(), SiftError> {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, scx, &mut seg, eb) })?;
                let mut due = false;
                let mut net: *mut StringInfoDataC = ptr::null_mut();
                let inner = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe { sift_rs_cseg_net_due(seg, &mut due, eb) })?;
                    if due {
                        host_try(|eb| unsafe { sift_rs_cseg_net_build(seg, &mut net, eb) })?;
                    }
                    Ok(())
                })();
                let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                inner?;
                cl?;
                if !net.is_null() {
                    host_try(|eb| unsafe { write_cb(index, e, net, eb) })?;
                }
                Ok(())
            })();
            let _ = unsafe { switch_cb(old) };
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(scx, eb) })?;
            step?;
        }
        Ok(())
    })
}

/// Pure-Rust helper checking whether `gen` is in sorted `old_gens[..nold]` and looking up DV rekey target.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_dv_rekey_plan(
    old_gens: *const u64,
    nold: c_int,
    moves: *const SiftDvMoveC,
    nmoves: c_int,
    seg_gen: u64,
    part: u32,
    gen2_out: *mut u64,
    unit2_out: *mut u32,
) -> c_int {
    let ng = unsafe { crate::guard::opt_slice(old_gens, nold.max(0) as usize) };
    if ng.binary_search(&seg_gen).is_err() {
        return 0;
    }
    if unsafe { sift_rs_dv_rekey_target(moves, nmoves, seg_gen, part, gen2_out, unit2_out) } {
        2
    } else {
        1
    }
}

#[allow(dead_code)]
fn _keep_types(_: MaybeUninit<SiftTombC>) {}
