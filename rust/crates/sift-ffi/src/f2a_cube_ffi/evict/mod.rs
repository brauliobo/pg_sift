//! Live Rust replacement for `src/col/f2/cube/evict.c`.
//!
//! Keeps scope summary build accumulators within their memory budget:
//! key accounting, open L1 node eviction, L2 month/day spilling & unspilling,
//! member folding, excluded-row accumulation, and L1 compact row-buffer
//! materialization.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2a_cube_ffi::abi::{
    KeyAccC, KeyExclAccC, NodeRecC, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_L1_ROWBUF_FOLD_SMALL,
    SIFT_L1_ROWBUF_KEEP, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_L1_MIN,
    SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS, SIFT_SMETA_L1_MEAS_ONLY,
    SiftBuildSpecSnapC, SiftBuildViewC, SiftMeasMaskC, SiftMemberFoldC, SiftMemberRunC,
    SiftMonthMapEntryC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDictMapC,
    SiftScopeGranCubeC, SiftScopeMonthTableC, SiftScopeNewestC, SiftScopeRowsC, SiftScopeSectionC,
    SiftScopeShapeC, SiftTopKHeapC, StringInfoDataC, sift_f2a_allocset_create,
    sift_f2a_bld_colz_available, sift_f2a_bld_colz_decompress, sift_f2a_bld_env_info,
    sift_f2a_bld_mem_pressure_ok, sift_f2a_bld_mem_used, sift_f2a_bld_phase_visit,
    sift_f2a_bld_progress_mem, sift_f2a_bld_spec_snap, sift_f2a_bld_testing_before_evict,
    sift_f2a_bld_testing_fanout_folds, sift_f2a_bld_view, sift_f2a_bytes_read,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset, sift_f2a_mcxt_switch,
    sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::assemble::shape_needs_pcontrib;
use crate::f2a_cube_ffi::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2a_cube_ffi::build_run::{sift_rs_f2a_sbld_cut_if_full, sift_rs_f2a_sbld_runs_allowed};
use crate::f2a_cube_ffi::build_time::sift_rs_f2a_sbld_time_cut;
use crate::f2a_cube_ffi::cube::{
    scube_add_row_inner, scube_init_group_inner, scube_init_inner, sift_rs_f2a_scube_add_rows,
    sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_add_rows, sift_rs_f2a_smonth_get,
    sift_rs_f2a_smonth_merge, sift_rs_f2a_smonth_merge_cube, sift_scope_month_of, sift_scube_bytes,
    sift_scube_free, sift_smonth_bytes, sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2a_cube_ffi::cubewire::{sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_write};
use crate::f2a_cube_ffi::dayblock::{
    sift_day_time_ok, sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_fold,
    sift_rs_f2a_scube_merge_leaves, sift_rs_f2a_sday_add_rows, sift_rs_f2a_sday_merge,
    sift_scope_day_start, sift_scope_month_start, sift_sday_bytes, sift_sday_free, sift_sday_init,
};
use crate::f2a_cube_ffi::extrema::mm_test;
use crate::f2a_cube_ffi::heap::{sift_mheap_remove, sift_mheap_set, sift_mheap_top};
use crate::f2a_cube_ffi::part_contrib::sift_rs_f2a_sbld_pcontrib_flush_key;
use crate::f2a_cube_ffi::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init_blk, sift_rs_f2a_scpool_read,
};
use crate::f2a_cube_ffi::topk::sift_rs_f2a_mmap_add;
use crate::f2a_cube_ffi::{palloc, palloc_in, pfree, repalloc_or_alloc, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod fold;
pub(crate) mod unspill;

pub use fold::{
    sift_rs_f2a_sbld_cut_excl_l1_meas, sift_rs_f2a_sbld_cut_excl_rows,
    sift_rs_f2a_sbld_fold_gran_cube, sift_rs_f2a_sbld_fold_gran_l1_meas,
    sift_rs_f2a_sbld_fold_members, sift_rs_f2a_sbld_free_member_folds,
    sift_rs_f2a_sbld_l1_materialize,
};
pub use unspill::{
    sift_rs_f2a_sbld_drop_l2_run, sift_rs_f2a_sbld_enforce_budget, sift_rs_f2a_sbld_ensure_excl,
    sift_rs_f2a_sbld_evict_if_over, sift_rs_f2a_sbld_measure, sift_rs_f2a_sbld_over_budget,
    sift_rs_f2a_sbld_room, sift_rs_f2a_sbld_unspill,
};

#[inline]
pub(crate) unsafe fn strinfo_init(s: &mut StringInfoDataC) {
    // SAFETY: allocates initial 1024-byte buffer in `CurrentMemoryContext`.
    let d = unsafe { palloc(1024, false) }.cast::<c_char>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d = 0 };
    *s = StringInfoDataC {
        data: d,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
}

#[inline]
pub(crate) unsafe fn strinfo_append(s: *mut StringInfoDataC, src: *const c_void, len: usize) {
    if len == 0 {
        return;
    }
    // SAFETY: grows `StringInfoDataC` in `CurrentMemoryContext` as needed.
    unsafe {
        let sr = &mut *s;
        let need = (sr.len as usize) + len + 1;
        if need > (sr.maxlen as usize) {
            let mut newcap = (sr.maxlen as usize).max(1024);
            while newcap < need {
                newcap *= 2;
            }
            sr.data = repalloc_or_alloc(sr.data.cast::<c_void>(), newcap).cast::<c_char>();
            sr.maxlen = newcap as i32;
        }
        ptr::copy_nonoverlapping(
            src.cast::<u8>(),
            sr.data.cast::<u8>().add(sr.len as usize),
            len,
        );
        sr.len += len as i32;
        *sr.data.add(sr.len as usize) = 0;
    }
}

use sift_abi::format::SIFT_GRANULE_ROWS;
pub(crate) use sift_abi::pg::BLCKSZ;
const SPILL_HEAD_BYTES: usize = 5 * 5 + 10;

// Indices into `SiftBuildViewC.stats_core` (16 contiguous `u64` fields).
pub(crate) const ST_GRANULES: usize = 0;
pub(crate) const ST_SKIPPED: usize = 1;
pub(crate) const ST_PURE: usize = 2;
pub(crate) const ST_IMPURE: usize = 3;
pub(crate) const ST_CUBE_READS: usize = 4;
pub(crate) const ST_TAIL_READS: usize = 5;
pub(crate) const ST_ROW_DECODES: usize = 7;
pub(crate) const ST_EVICTIONS: usize = 9;
pub(crate) const ST_L2_SPILLS: usize = 10;
pub(crate) const ST_L2_SPILL_BYTES: usize = 11;
pub(crate) const ST_PEAK_LIVE: usize = 12;
pub(crate) const ST_RUNS: usize = 13;
pub(crate) const ST_BETWEEN_GRANULES: usize = 14;
pub(crate) const ST_SPLIT_GRANULES: usize = 15;

#[inline]
pub(crate) unsafe fn bld_view(b: *mut c_void) -> SiftBuildViewC {
    let mut v = MaybeUninit::<SiftBuildViewC>::zeroed();
    // SAFETY: `b` points to a valid `SiftScopeBuild`.
    unsafe {
        sift_f2a_bld_view(b, v.as_mut_ptr());
        v.assume_init()
    }
}

#[inline]
pub(crate) unsafe fn bld_spec(v: &SiftBuildViewC) -> SiftBuildSpecSnapC {
    let mut sp = MaybeUninit::<SiftBuildSpecSnapC>::zeroed();
    // SAFETY: `v.spec_ptr` points to a valid `SiftScopeBuildSpec`.
    unsafe {
        sift_f2a_bld_spec_snap(v.spec_ptr, sp.as_mut_ptr());
        sp.assume_init()
    }
}

#[inline]
pub(crate) const fn sbld_l1_meas_only(sp: &SiftBuildSpecSnapC) -> bool {
    (sp.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && !sp.l1_full_shape
}

#[inline]
pub(crate) fn sbld_meas_only_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    SiftScopeShapeC {
        nmeas: s.nmeas,
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        minmax: s.minmax,
        ..SiftScopeShapeC::default()
    }
}

#[inline]
pub(crate) fn sbld_l1_shape(sp: &SiftBuildSpecSnapC) -> SiftScopeShapeC {
    if sbld_l1_meas_only(sp) {
        sbld_meas_only_shape(sp.shape)
    } else {
        sp.shape
    }
}

#[inline]
pub(crate) unsafe fn sbld_track_pcontrib(v: &SiftBuildViewC, sp: &SiftBuildSpecSnapC) -> bool {
    // SAFETY: `v.multi_part_ids` is valid.
    let multi = unsafe { *v.multi_part_ids };
    multi && (sp.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && shape_needs_pcontrib(&sp.shape)
}

#[inline]
pub(crate) unsafe fn sbld_hard_cap(
    b: *const c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
) -> usize {
    // SAFETY: `v.budget` and `v.env_cap` are valid.
    let budget = unsafe { *v.budget };
    if !sp.has_envelope {
        return budget;
    }
    let mut env_used = 0usize;
    let mut env_budget = 0usize;
    let mut env_soft = 0usize;
    // SAFETY: reads envelope budget/soft_limit.
    if !unsafe { sift_f2a_bld_env_info(b, &mut env_used, &mut env_budget, &mut env_soft) } {
        return budget;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let env_cap = unsafe { *v.env_cap };
    budget.min(env_cap + env_budget.saturating_sub(env_soft) / 2)
}

#[inline]
pub(crate) unsafe fn sbld_excl_free(e: *mut *mut KeyExclAccC) {
    // SAFETY: `e` is valid.
    let p = unsafe { *e };
    if !p.is_null() {
        // SAFETY: frees cube/month/day tables and `KeyExclAcc`.
        unsafe {
            crate::f2a_cube_ffi::free_excl_tables(
                &mut (*p).all,
                None,
                &mut (*p).months,
                &mut (*p).days,
                p.cast::<c_void>(),
            );
            *e = ptr::null_mut();
        }
    }
}

#[inline]
pub(crate) unsafe fn sbld_node_at(
    nodes: *const SiftScopeSectionC,
    idx: u32,
    out: &mut NodeRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sz = size_of::<NodeRecC>() as u64;
    // SAFETY: reads `NodeRec` at `idx` from `nodes`.
    unsafe {
        sift_f2a_bytes_read(
            nodes.cast::<c_void>(),
            u64::from(idx) * sz,
            sz,
            ptr::from_mut(out).cast::<c_void>(),
            err,
        )
    }
}

#[inline]
pub(crate) fn put_varint(buf: &mut [u8], pos: &mut usize, mut v: u64) {
    while v >= 0x80 {
        buf[*pos] = ((v as u8) & 0x7F) | 0x80;
        *pos += 1;
        v >>= 7;
    }
    buf[*pos] = v as u8;
    *pos += 1;
}

pub(crate) struct WireSlice<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    pub bad: bool,
}

impl<'a> WireSlice<'a> {
    #[inline]
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bad: false,
        }
    }

    #[inline]
    pub fn get_var(&mut self) -> u64 {
        let mut out = 0u64;
        let mut shift = 0u32;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if shift < 64 {
                out |= u64::from(b & 0x7F) << shift;
            }
            if (b & 0x80) == 0 {
                return out;
            }
            shift += 7;
            if shift >= 70 {
                self.bad = true;
                return 0;
            }
        }
        self.bad = true;
        0
    }

    #[inline]
    pub fn get_bytes(&mut self, dst: &mut [u8]) {
        if self.pos + dst.len() > self.data.len() {
            self.bad = true;
            dst.fill(0);
            return;
        }
        dst.copy_from_slice(&self.data[self.pos..self.pos + dst.len()]);
        self.pos += dst.len();
    }
}

#[inline]
pub(crate) const fn wire_unzig(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

/* ---- Accounting ---- */

unsafe fn ring_bytes(v: &SiftBuildViewC, k: &KeyAccC) -> usize {
    // SAFETY: `v.nrings` is valid.
    let nrings = unsafe { *v.nrings } as usize;
    let mut n = nrings * size_of::<SiftTopKHeapC>();
    for q in 0..nrings {
        // SAFETY: `q < nrings`.
        let cap = unsafe { (*k.ring.add(q)).cap } as usize;
        n += cap * size_of::<SiftScopeNewestC>();
    }
    n += (k.mmap.cap as usize) * size_of::<SiftMonthMapEntryC>()
        + (k.mmap.ht_cap as usize) * size_of::<u32>();
    for i in 0..(k.mmap.n as usize) {
        // SAFETY: `i < k.mmap.n`.
        let cap = unsafe { (*k.mmap.e.add(i)).cap } as usize;
        n += cap * size_of::<u32>();
    }
    n
}

unsafe fn excl_base_bytes(e: *const KeyExclAccC) -> usize {
    if e.is_null() {
        return 0;
    }
    // SAFETY: `e` is non-null.
    size_of::<KeyExclAccC>() - size_of::<SiftScopeCubeAccC>()
        + unsafe { sift_scube_bytes(&(*e).all) }
}

unsafe fn excl_l2m_bytes(e: *const KeyExclAccC) -> usize {
    if e.is_null() {
        return 0;
    }
    // SAFETY: `e` is non-null.
    unsafe { sift_smonth_bytes(&(*e).months) + sift_sday_bytes(&(*e).days) }
}

unsafe fn excl_acc_bytes(e: *const KeyExclAccC) -> usize {
    // SAFETY: `e` is valid or null.
    unsafe { excl_base_bytes(e) + excl_l2m_bytes(e) }
}

/// FFI entrypoint for `sift_sbld_account`.
///
/// # Safety
/// `b` and `k` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_account(
    b: *mut c_void,
    k: *mut KeyAccC,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads build view and borrows `k`.
    let (v, kr) = unsafe { (bld_view(b), &mut *k) };
    // SAFETY: computes memory estimates for `k`.
    let (base, open, l2m) = unsafe {
        let base = size_of::<KeyAccC>() + ring_bytes(&v, kr) + sift_scube_bytes(&kr.l2_all)
            - size_of::<SiftScopeCubeAccC>()
            + excl_base_bytes(kr.excl);
        let open = (sift_scube_bytes(&kr.l1_all) - size_of::<SiftScopeCubeAccC>())
            + sift_smonth_bytes(&kr.l1_months)
            + sift_sday_bytes(&kr.l1_days)
            + (kr.l1_rows.maxlen as usize)
            + (kr.capmembers as usize) * size_of::<i64>()
            + excl_acc_bytes(kr.l1_excl);
        let l2m = sift_smonth_bytes(&kr.l2_months)
            + sift_sday_bytes(&kr.l2_days)
            + excl_l2m_bytes(kr.excl);
        (base, open, l2m)
    };
    // SAFETY: updates running build live counters and max-heaps.
    unsafe {
        *v.live = (*v.live + base + open + l2m)
            .wrapping_sub(kr.est_base)
            .wrapping_sub(kr.est_open)
            .wrapping_sub(kr.est_l2m);
        *v.open_live = (*v.open_live + open).wrapping_sub(kr.est_open);
        *v.l2m_live = (*v.l2m_live + l2m).wrapping_sub(kr.est_l2m);
        kr.est_base = base;
        kr.est_open = open;
        kr.est_l2m = l2m;
        *(*v.open_size_ptr).add(kr.idx as usize) = open;
        if kr.nrefs >= SIFT_SCOPE_L1_MIN {
            sift_mheap_remove(v.open_small, kr.idx);
            sift_mheap_set(v.open, kr.idx);
        } else if kr.nrefs > 0 {
            sift_mheap_remove(v.open, kr.idx);
            sift_mheap_set(v.open_small, kr.idx);
        } else {
            sift_mheap_remove(v.open, kr.idx);
            sift_mheap_remove(v.open_small, kr.idx);
        }
        *(*v.l2m_size_ptr).add(kr.idx as usize) = l2m;
        let has_l2m = kr.l2_months.n > 0
            || kr.l2_days.n > 0
            || (!kr.excl.is_null() && ((*kr.excl).months.n > 0 || (*kr.excl).days.n > 0));
        if has_l2m {
            sift_mheap_set(v.l2m_heap, kr.idx);
        } else {
            sift_mheap_remove(v.l2m_heap, kr.idx);
        }
    }
    SiftStatus::Ok
}

/* ---- Spill & Unspill ---- */

#[derive(Copy, Clone, Default)]
struct SpillHead {
    prev_file: i32,
    prev_off: i64,
    nmonths: u32,
    nexcl_months: u32,
    raw_bytes: u32,
    comp_bytes: u32,
}

unsafe fn spill_codec() -> i32 {
    // SAFETY: queries compression availability.
    if unsafe { sift_f2a_bld_colz_available(i32::from(SIFT_CC_ALG_ZSTD)) } {
        i32::from(SIFT_CC_ALG_ZSTD)
    } else {
        i32::from(SIFT_CC_ALG_LZ4)
    }
}

unsafe fn spill_head_write(
    pool: *mut crate::f2a_cube_ffi::abi::SiftScopePoolC,
    h: &SpillHead,
    len_out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = [0u8; 1 + SPILL_HEAD_BYTES];
    let mut pos = 1usize;
    put_varint(
        &mut buf,
        &mut pos,
        u64::from(h.prev_file.wrapping_add(1) as u32),
    );
    put_varint(&mut buf, &mut pos, h.prev_off as u64);
    put_varint(&mut buf, &mut pos, u64::from(h.nmonths));
    put_varint(&mut buf, &mut pos, u64::from(h.nexcl_months));
    put_varint(&mut buf, &mut pos, u64::from(h.raw_bytes));
    put_varint(&mut buf, &mut pos, u64::from(h.comp_bytes));
    buf[0] = (pos - 1) as u8;
    *len_out = pos;
    // SAFETY: appends encoded header to `pool`.
    unsafe { sift_rs_f2a_scpool_append(pool, buf.as_ptr().cast::<c_void>(), pos as u64, err) }
}

unsafe fn spill_head_read(
    pool: *mut crate::f2a_cube_ffi::abi::SiftScopePoolC,
    pos: u64,
    h: &mut SpillHead,
    next_pos: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut len = 0u8;
    // SAFETY: reads 1-byte header length.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_read(
            pool.cast::<c_void>(),
            pos,
            1,
            ptr::from_mut(&mut len).cast::<c_void>(),
            err,
        )
    });
    if usize::from(len) > SPILL_HEAD_BYTES {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope summary: invalid spill header length",
        );
    }
    let mut buf = [0u8; SPILL_HEAD_BYTES];
    // SAFETY: reads `len` header bytes.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_read(
            pool.cast::<c_void>(),
            pos + 1,
            u64::from(len),
            buf.as_mut_ptr().cast::<c_void>(),
            err,
        )
    });
    let mut c = WireSlice::new(&buf[..usize::from(len)]);
    h.prev_file = (c.get_var() as i64 - 1) as i32;
    h.prev_off = c.get_var() as i64;
    h.nmonths = c.get_var() as u32;
    h.nexcl_months = c.get_var() as u32;
    h.raw_bytes = c.get_var() as u32;
    h.comp_bytes = c.get_var() as u32;
    if c.bad || c.pos != c.data.len() {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope summary: damaged spill header",
        );
    }
    *next_pos = pos + 1 + u64::from(len);
    SiftStatus::Ok
}

unsafe fn unspill_months(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v.spills_open` and `k` are valid.
    let (spills_open, kr) = unsafe { (*v.spills_open, &mut *k) };
    if !spills_open || kr.spill_file < 0 {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope summary: could not seek the spill pool",
        );
    }
    let mut h = SpillHead::default();
    let mut pos = 0u64;
    // SAFETY: reads spill header.
    crate::try_status!(unsafe {
        spill_head_read(v.spills, kr.spill_off as u64, &mut h, &mut pos, err)
    });
    if h.nexcl_months > 0 && kr.excl.is_null() {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope summary: spilled excl cubes without KeyExclAcc",
        );
    }
    let ntotal = (h.nmonths as usize) + (h.nexcl_months as usize);
    let mut dir = vec![0u32; ntotal * 2];
    let mut cubes = vec![0u8; h.raw_bytes as usize];
    let dir_bytes = (ntotal * 2 * 4) as u64;
    // SAFETY: reads directory.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_read(
            v.spills.cast::<c_void>(),
            pos,
            dir_bytes,
            dir.as_mut_ptr().cast::<c_void>(),
            err,
        )
    });
    pos += dir_bytes;
    let read_spill = |dst: &mut [u8]| -> SiftStatus {
        // SAFETY: reads spill payload bytes from `v.spills` at `pos`.
        unsafe {
            sift_rs_f2a_scpool_read(
                v.spills.cast::<c_void>(),
                pos,
                dst.len() as u64,
                dst.as_mut_ptr().cast::<c_void>(),
                err,
            )
        }
    };
    if h.comp_bytes > 0 {
        let mut packed = vec![0u8; h.comp_bytes as usize];
        crate::try_status!(read_spill(&mut packed));
        // SAFETY: decompresses spill frame.
        let ok = unsafe {
            sift_f2a_bld_colz_decompress(
                spill_codec(),
                packed.as_ptr().cast::<c_char>(),
                packed.len(),
                cubes.as_mut_ptr().cast::<c_char>(),
                cubes.len(),
            )
        };
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope summary: damaged spill frame",
            );
        }
    } else if h.raw_bytes > 0 {
        crate::try_status!(read_spill(&mut cubes[..h.raw_bytes as usize]));
    }
    let mut off = 0usize;
    let mut merge_range =
        |range: core::ops::Range<usize>, dst: *mut SiftScopeMonthTableC, msg: &str| -> SiftStatus {
            for i in range {
                let clen = dir[2 * i + 1];
                let mut cube = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut ok = false;
                // SAFETY: decodes spilled month cube `i`.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scube_read_bytes(
                        cubes.as_ptr().add(off).cast::<c_char>(),
                        clen,
                        cube.as_mut_ptr(),
                        true,
                        true,
                        &mut ok,
                        err,
                    )
                });
                if !ok {
                    return set_err(err, SiftStatus::ErrInvariant, msg);
                }
                // SAFETY: merges month cube into `dst` and frees temporary cube.
                let st = unsafe {
                    let st = sift_rs_f2a_smonth_merge_cube(
                        dst,
                        sp.shape,
                        dir[2 * i] as i32,
                        cube.as_ptr(),
                        ptr::null(),
                        err,
                    );
                    sift_scube_free(cube.as_mut_ptr());
                    st
                };
                crate::try_status!(st);
                off += clen as usize;
            }
            SiftStatus::Ok
        };
    crate::try_status!(merge_range(
        0..(h.nmonths as usize),
        &mut kr.l2_months,
        "scope summary: a damaged spilled month cube",
    ));
    if (h.nmonths as usize) < ntotal {
        // SAFETY: `kr.excl` was verified non-null above.
        let excl_months = unsafe { &mut (*kr.excl).months };
        crate::try_status!(merge_range(
            (h.nmonths as usize)..ntotal,
            excl_months,
            "scope summary: a damaged spilled excl month cube",
        ));
    }
    kr.spill_file = h.prev_file;
    kr.spill_off = h.prev_off;
    SiftStatus::Ok
}

unsafe fn read_spill_subblock(
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    err_msg: &str,
    err: *mut SiftErrBuf,
    decode: impl FnOnce(*const c_char, &mut bool) -> SiftStatus,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: views section bytes.
    let (owned, bytes) = match unsafe {
        crate::f2a_cube_ffi::bytes_view(sec.cast::<c_void>(), off, u64::from(len), err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut ok = false;
    let st = decode(bytes, &mut ok);
    // SAFETY: frees owned view buffer if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    crate::try_status!(st);
    if !ok {
        return set_err(err, SiftStatus::ErrInvariant, err_msg);
    }
    SiftStatus::Ok
}

unsafe fn read_spill_node_days(
    sec: *const SiftScopeSectionC,
    nd: &NodeRecC,
    days: *mut SiftScopeDayTableC,
    excl_days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = &nd.d;
    // SAFETY: decodes L1 day block.
    crate::try_status!(unsafe {
        read_spill_subblock(
            sec,
            nd.block_off + u64::from(d.day_off),
            d.day_len,
            "scope build: damaged spilled L1 day block",
            err,
            |bytes, ok| sift_rs_f2a_l1_days_read(bytes, d.day_len, days, ok, err),
        )
    });
    // SAFETY: folds excluded L1 days.
    unsafe {
        read_spill_subblock(
            sec,
            nd.block_off + u64::from(d.excl_off),
            d.excl_len,
            "scope build: damaged spilled L1 excl block",
            err,
            |bytes, ok| {
                sift_rs_f2a_l1_excl_fold(
                    bytes,
                    d.excl_len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    excl_days,
                    ok,
                    err,
                )
            },
        )
    }
}
