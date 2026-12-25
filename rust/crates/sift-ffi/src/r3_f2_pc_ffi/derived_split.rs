//! Live C-ABI cutover replacing `src/col/f2/derived/dirty_plan_split.c` and
//! `src/col/f2/derived/dirty_apply.c`, backed by `sift-f2-derived`.

use crate::f2c_preagg_derived_ffi::derived_dirty::sift_derived_range_has_dirty;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{INVALID_BLOCK_NUMBER, SiftPartDesc};
use crate::f2c_preagg_derived_ffi::sift_format_write_ceiling;
use crate::f2d_storage_ffi::abi::{CGranuleDesc, SIFT_PART_FLAG_DV_SETTLED};
use crate::ffi_guard;

use super::pg_alloc_cur;

const SIFT_DERIVED_BASE_DICT_REF: u32 = 1 << 3;
const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1 << 4;
const SIFT_DERIVED_SRC_PATCHED: u32 = 1 << 5;
const SIFT_DERIVED_UNSETTLED_DV: u32 = 1 << 6;
const SIFT_DERIVED_BATCH_DV: u32 = 1 << 8;
const SIFT_DERIVED_LOOKUP_STAMPS: u32 = 1 << 9;
const SIFT_DERIVED_RETAINED: u32 = 1 << 10;
const SIFT_DERIVED_BATCH_CD: u32 = 1 << 12;

const SIFT_CLNG_GRAN_EXACT: u32 = 1 << 0;
const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1 << 1;
const SIFT_CLNG_GRAN_FOLDED: u32 = 1 << 2;
const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1 << 3;

const OFF_REC_SRC_GEN: usize = 0;
const OFF_REC_DERIVED_GEN: usize = 8;
const OFF_REC_SRC_DV_GEN: usize = 16;
const OFF_REC_SRC_NDEAD: usize = 24;
const OFF_REC_FLAGS: usize = 28;
const OFF_REC_PART: usize = 32;
const SIZEOF_DERIVED_REC: usize = 384;

const OFF_SPART_PART_ID: usize = 312;
const OFF_SPART_PATCHED: usize = 316;

const OFF_PP_HAS_OLD: usize = 322;
const OFF_PP_NGRANULES: usize = 328;
const OFF_PP_DIRTY_BITS: usize = 352;

const OFF_LEDGER_N: usize = 264;

const OFF_LIN_NSOURCES: usize = 12;
const OFF_LIN_NGRANULES: usize = 16;
const OFF_LIN_SOURCES: usize = 56;
const OFF_LIN_GRANS: usize = 64;
const OFF_LIN_GRAN_ATT_BLOOM: usize = 88;
const SIZEOF_LIN_VIEW: usize = 120;

const OFF_LSRC_SRC_GEN: usize = 0;
const OFF_LSRC_DV_GEN: usize = 8;
const OFF_LSRC_NDEAD: usize = 24;
const SIZEOF_LSRC: usize = 40;

const OFF_LGRAN_SRC_IDX: usize = 0;
const OFF_LGRAN_SRC_GRANULE: usize = 4;
const OFF_LGRAN_FLAGS: usize = 8;
const SIZEOF_LGRAN: usize = 16;

const OFF_RITER_RECORD: usize = 24;
const OFF_RITER_RANGE: usize = 408;
const SIZEOF_RITER: usize = 440;

/// C-ABI mirror of `SiftPreaggDirtyRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggDirtyRange {
    pub part_idx: c_int,
    pub first: u32,
    pub end: u32,
    pub prior_idx: c_int,
}

const _: () = assert!(size_of::<CPreaggDirtyRange>() == 16);

/// C-ABI mirror of `SiftPreaggSplitOut` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggSplitOut {
    pub carried: *mut u8,
    pub ncarried: c_int,
    pub carried_cap: c_int,
    pub _pad0: [u8; 16],
    pub dirty: *mut CPreaggDirtyRange,
    pub ndirty: c_int,
    pub dirty_cap: c_int,
    pub priors: *mut u8,
    pub npriors: c_int,
    pub priors_cap: c_int,
}

const _: () = assert!(size_of::<CPreaggSplitOut>() == 64);

/// C-ABI mirror of `SiftDerivedPayloadRange` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedPayloadRange {
    pub src_gen: u64,
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CDerivedPayloadRange>() == 32);

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::derived_ledger_api::{
    record_range_slice, sift_derived_granule_record, sift_derived_lower, sift_derived_next_record,
    sift_derived_record,
};
use crate::f2c_preagg_derived_ffi::host_try::host_try_unit;
use crate::f2c_preagg_derived_ffi::preagg_api::abi::record_payload_range;

unsafe extern "C" {
    fn sift_part_open_desc(rel: *mut c_void, desc: *const SiftPartDesc, pid: u32) -> *mut c_void;
    fn sift_part_granule_dir(rel: *mut c_void, part: *const c_void) -> *const CGranuleDesc;
    fn sift_compact_lineage_read_for_ledger(
        rel: *mut c_void,
        part: *const c_void,
        previous: *const c_void,
        lin_out: *mut c_void,
    ) -> bool;
    fn sift_dv_read(
        rel: *mut c_void,
        desc: *const SiftPartDesc,
        pid: u32,
        grows: *const u16,
    ) -> *mut c_void;
}

#[repr(C)]
struct DerivedRangeIterC {
    ledger: *const crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLedger,
    src_gen: u64,
    pos: c_int,
    _pad: u32,
    record: SiftDerivedRecord,
    range: CDerivedPayloadRange,
}

#[inline]
unsafe fn sift_r3_derived_payload_range(rec: *const u8) -> CDerivedPayloadRange {
    // SAFETY: `rec` points to `SiftDerivedRecord`.
    unsafe {
        let r = &*rec.cast::<SiftDerivedRecord>();
        let pr = record_payload_range(r);
        CDerivedPayloadRange {
            src_gen: r.link.src_gen,
            payload_id: pr.payload_id,
            logical_start: pr.logical_start,
            physical_start: pr.physical_start,
            len: pr.len,
            _pad: 0,
        }
    }
}

#[inline]
unsafe fn sift_r3_derived_range_slice(
    rec: *mut u8,
    logical_start: u32,
    len: u32,
    prorate_rows: bool,
) -> bool {
    // SAFETY: `rec` points to `SiftDerivedRecord`.
    unsafe {
        record_range_slice(
            &mut *rec.cast::<SiftDerivedRecord>(),
            logical_start,
            len,
            prorate_rows,
        )
    }
}

#[inline]
unsafe fn sift_r3_derived_gran_rec_try(
    previous: *const c_void,
    src_gen: u64,
    g: u32,
    out_rec: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_rec = ptr::null();
        host_try_unit(err, || {
            *out_rec = sift_derived_granule_record(previous.cast(), src_gen, g).cast();
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_rec_try(
    previous: *const c_void,
    src_gen: u64,
    out_rec: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_rec = ptr::null();
        host_try_unit(err, || {
            *out_rec = sift_derived_record(previous.cast(), src_gen).cast();
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_open_part_dir_try(
    base_rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    out_part: *mut *const c_void,
    out_dir: *mut *const CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_part = ptr::null();
        *out_dir = ptr::null();
        host_try_unit(err, || {
            let p = sift_part_open_desc(base_rel, desc, part_id);
            *out_part = p;
            if !p.is_null() {
                *out_dir = sift_part_granule_dir(base_rel, p);
            }
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_read_lineage_try(
    base_rel: *mut c_void,
    part: *const c_void,
    previous: *const c_void,
    lin_out: *mut u8,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            *ok_out =
                sift_compact_lineage_read_for_ledger(base_rel, part, previous, lin_out.cast());
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_dv_read_try(
    base_rel: *mut c_void,
    desc: *const SiftPartDesc,
    part_id: u32,
    dir: *const CGranuleDesc,
    out_dv: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_dv = ptr::null_mut();
        host_try_unit(err, || {
            let ng = (*desc).ngranules as usize;
            let grows = host_alloc_bytes(ng.max(1) * size_of::<u16>(), false).cast::<u16>();
            for g in 0..ng {
                *grows.add(g) = (*dir.add(g)).nrows;
            }
            *out_dv = sift_dv_read(base_rel, desc, part_id, grows);
            sift_host_free(grows.cast());
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_dv_gran_dirty(dv: *const c_void, g: u32) -> bool {
    if dv.is_null() {
        return false;
    }
    // SAFETY: `dv` is a valid `CDv`.
    unsafe {
        let dg = sift_dv_granule(dv.cast(), g);
        !dg.is_null() && (*dg).ndead > 0
    }
}

#[inline]
unsafe fn sift_r3_derived_range_iter_init_try(
    it: *mut u8,
    previous: *const c_void,
    src_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            let iter = it.cast::<DerivedRangeIterC>();
            ptr::write_bytes(iter, 0, 1);
            (*iter).ledger = previous.cast();
            (*iter).src_gen = src_gen;
            (*iter).pos = if !previous.is_null() {
                sift_derived_lower(previous.cast(), src_gen)
            } else {
                0
            };
        })
    }
}

#[inline]
unsafe fn sift_r3_derived_range_iter_next_try(
    it: *mut u8,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *ok_out = false;
        host_try_unit(err, || {
            let iter = it.cast::<DerivedRangeIterC>();
            if (*iter).ledger.is_null()
                || !sift_derived_next_record(
                    (*iter).ledger,
                    (*iter).src_gen,
                    &mut (*iter).pos,
                    &mut (*iter).record,
                )
            {
                return;
            }
            (*iter).range = sift_r3_derived_payload_range((&raw const (*iter).record).cast());
            *ok_out = true;
        })
    }
}

unsafe fn push_bytes(
    arr: &mut *mut u8,
    n: &mut c_int,
    cap: &mut c_int,
    elem_sz: usize,
    src: *const u8,
) -> Result<(), SiftError> {
    if *n == *cap {
        let new_cap = if *cap > 0 { *cap * 2 } else { 16 };
        let raw = pg_alloc_cur((new_cap as usize) * elem_sz, false)?;
        if !arr.is_null() {
            if *n > 0 {
                // SAFETY: `*arr` holds `*n` elements.
                unsafe { ptr::copy_nonoverlapping(*arr, raw, (*n as usize) * elem_sz) };
            }
            // SAFETY: frees old PG array.
            unsafe { sift_host_free((*arr).cast()) };
        }
        *arr = raw;
        *cap = new_cap;
    }
    // SAFETY: `*n < *cap` within `*arr`.
    unsafe { ptr::copy_nonoverlapping(src, arr.add((*n as usize) * elem_sz), elem_sz) };
    *n += 1;
    Ok(())
}

fn push_dirty(out: &mut CPreaggSplitOut, item: CPreaggDirtyRange) -> Result<(), SiftError> {
    let mut ptr_u8 = out.dirty.cast::<u8>();
    // SAFETY: `item` is POD of size `size_of::<CPreaggDirtyRange>()`.
    let res = unsafe {
        push_bytes(
            &mut ptr_u8,
            &mut out.ndirty,
            &mut out.dirty_cap,
            size_of::<CPreaggDirtyRange>(),
            (&raw const item).cast(),
        )
    };
    out.dirty = ptr_u8.cast::<CPreaggDirtyRange>();
    res
}

fn push_carried(out: &mut CPreaggSplitOut, rec: *const u8) -> Result<(), SiftError> {
    // SAFETY: `rec` points to `SIZEOF_DERIVED_REC` readable bytes.
    unsafe {
        push_bytes(
            &mut out.carried,
            &mut out.ncarried,
            &mut out.carried_cap,
            SIZEOF_DERIVED_REC,
            rec,
        )
    }
}

fn push_prior(out: &mut CPreaggSplitOut, rec: *const u8) -> Result<(), SiftError> {
    // SAFETY: `rec` points to `SIZEOF_DERIVED_REC` readable bytes.
    unsafe {
        push_bytes(
            &mut out.priors,
            &mut out.npriors,
            &mut out.priors_cap,
            SIZEOF_DERIVED_REC,
            rec,
        )
    }
}

fn split_lineage_clean_rec(
    lin: &[u8; SIZEOF_LIN_VIEW],
    gr: *const u8,
    g: u32,
    previous: *const c_void,
    att_bloom: u64,
) -> Result<*const u8, SiftError> {
    let bad_flags = SIFT_DERIVED_SRC_PATCHED
        | SIFT_DERIVED_UNSETTLED_DV
        | SIFT_DERIVED_GRANULE_PAYLOAD
        | SIFT_DERIVED_BATCH_CD
        | SIFT_DERIVED_BASE_DICT_REF
        | SIFT_DERIVED_LOOKUP_STAMPS;
    // SAFETY: reads `SiftCompactLineageGran` and `SiftCompactLineageView` fields.
    let (src_idx, src_gran, gflags, nsources, sources_ptr, bloom_ptr) = unsafe {
        let lp = lin.as_ptr();
        (
            gr.add(OFF_LGRAN_SRC_IDX).cast::<u32>().read(),
            gr.add(OFF_LGRAN_SRC_GRANULE).cast::<u32>().read(),
            gr.add(OFF_LGRAN_FLAGS).cast::<u32>().read(),
            lp.add(OFF_LIN_NSOURCES).cast::<u32>().read(),
            lp.add(OFF_LIN_SOURCES).cast::<*const u8>().read(),
            lp.add(OFF_LIN_GRAN_ATT_BLOOM).cast::<*const u64>().read(),
        )
    };
    let col_lin = (gflags & SIFT_CLNG_GRAN_COL_LINEAGE) != 0;
    let folded = (gflags & SIFT_CLNG_GRAN_FOLDED) != 0;
    if (gflags & SIFT_CLNG_GRAN_EXACT) == 0
        || (gflags & SIFT_CLNG_GRAN_DV_EXCISED) != 0
        || src_idx >= nsources
        || src_gran != g
    {
        return Ok(ptr::null());
    }
    if col_lin || folded {
        if att_bloom == 0 || bloom_ptr.is_null() {
            return Ok(ptr::null());
        }
        // SAFETY: `g` within `gran_att_bloom`.
        if (unsafe { *bloom_ptr.add(g as usize) } & att_bloom) != 0 {
            return Ok(ptr::null());
        }
    }
    // SAFETY: `src_idx < nsources`.
    let (src_gen, src_dv_gen, src_ndead) = unsafe {
        let sp = sources_ptr.add((src_idx as usize) * SIZEOF_LSRC);
        (
            sp.add(OFF_LSRC_SRC_GEN).cast::<u64>().read(),
            sp.add(OFF_LSRC_DV_GEN).cast::<u64>().read(),
            sp.add(OFF_LSRC_NDEAD).cast::<u32>().read(),
        )
    };
    let mut rec: *const u8 = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `sift_derived_granule_record` in `SIFT_HOST_TRY`.
        unsafe { sift_r3_derived_gran_rec_try(previous, src_gen, src_gran, &mut rec, eb) }
    })?;
    if rec.is_null() {
        return Ok(ptr::null());
    }
    // SAFETY: `rec` points to a valid `SiftDerivedRecord`.
    let (dgen, rflags, r_dv_gen, r_ndead) = unsafe {
        (
            rec.add(OFF_REC_DERIVED_GEN).cast::<u64>().read(),
            rec.add(OFF_REC_FLAGS).cast::<u32>().read(),
            rec.add(OFF_REC_SRC_DV_GEN).cast::<u64>().read(),
            rec.add(OFF_REC_SRC_NDEAD).cast::<u32>().read(),
        )
    };
    if dgen == 0 || (rflags & bad_flags) != 0 {
        return Ok(ptr::null());
    }
    if col_lin {
        if r_dv_gen != 0 || r_ndead != 0 {
            return Ok(ptr::null());
        }
    } else if r_dv_gen != src_dv_gen || r_ndead != src_ndead {
        return Ok(ptr::null());
    }
    // SAFETY: pure Rust helper.
    let range = unsafe { sift_r3_derived_payload_range(rec) };
    if range.len == 0 || g < range.logical_start || g >= range.logical_start + range.len {
        return Ok(ptr::null());
    }
    Ok(rec)
}

fn split_lineage_dv_dirty(dirty_bits: *const u64, cur_dv: *const c_void, g: u32) -> bool {
    if !dirty_bits.is_null() {
        // SAFETY: pure Rust helper.
        unsafe { sift_derived_range_has_dirty(dirty_bits, g, 1) }
    } else if !cur_dv.is_null() {
        // SAFETY: non-throwing DV granule check.
        unsafe { sift_r3_derived_dv_gran_dirty(cur_dv, g) }
    } else {
        false
    }
}

fn split_lineage_part(
    base_rel: *mut c_void,
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    att_bloom: u64,
    out: &mut CPreaggSplitOut,
) -> Result<bool, SiftError> {
    if previous.is_null() {
        return Ok(false);
    }
    // SAFETY: reads `previous->n` and `pp->source` fields.
    let (prev_n, desc, part_id, patched, dirty_bits) = unsafe {
        let prev_n = previous
            .cast::<u8>()
            .add(OFF_LEDGER_N)
            .cast::<c_int>()
            .read();
        let p = pp.cast::<u8>();
        (
            prev_n,
            *p.cast::<SiftPartDesc>(),
            p.add(OFF_SPART_PART_ID).cast::<u32>().read(),
            p.add(OFF_SPART_PATCHED).cast::<bool>().read(),
            p.add(OFF_PP_DIRTY_BITS).cast::<*const u64>().read(),
        )
    };
    if prev_n == 0 || patched || desc.col_delta_nblocks != 0 {
        return Ok(false);
    }
    let mut part: *const c_void = ptr::null();
    let mut dir: *const CGranuleDesc = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `sift_part_open_desc` + `sift_part_granule_dir` in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_derived_open_part_dir_try(base_rel, &desc, part_id, &mut part, &mut dir, eb)
        }
    })?;
    if part.is_null() {
        return Ok(false);
    }
    let mut lin = [0u8; SIZEOF_LIN_VIEW];
    let mut lin_ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: wraps `sift_compact_lineage_read_for_ledger` in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_derived_read_lineage_try(
                base_rel,
                part,
                previous,
                lin.as_mut_ptr(),
                &mut lin_ok,
                eb,
            )
        }
    })?;
    if !lin_ok {
        return Ok(false);
    }
    // SAFETY: reads `lin.grans` and `lin.hdr.ngranules`.
    let (grans_ptr, lin_ng) = unsafe {
        let lp = lin.as_ptr();
        (
            lp.add(OFF_LIN_GRANS).cast::<*const u8>().read(),
            lp.add(OFF_LIN_NGRANULES).cast::<u32>().read(),
        )
    };
    if grans_ptr.is_null() || lin_ng < desc.ngranules {
        return Ok(false);
    }
    let mut cur_dv: *mut c_void = ptr::null_mut();
    if desc.dv_blk != INVALID_BLOCK_NUMBER && dirty_bits.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `sift_dv_read` in `SIFT_HOST_TRY`.
            unsafe { sift_r3_derived_dv_read_try(base_rel, &desc, part_id, dir, &mut cur_dv, eb) }
        })?;
        if cur_dv.is_null() {
            return Ok(false);
        }
    }
    let mut any_carried = false;
    let mut dirty_start = u32::MAX;
    let saved_carried = out.ncarried;
    let saved_dirty = out.ndirty;
    let mut g = 0u32;
    while g < desc.ngranules {
        // SAFETY: `g < lin_ng` within `grans_ptr`.
        let gr = unsafe { grans_ptr.add((g as usize) * SIZEOF_LGRAN) };
        let rec = if split_lineage_dv_dirty(dirty_bits, cur_dv, g) {
            ptr::null()
        } else {
            split_lineage_clean_rec(&lin, gr, g, previous, att_bloom)?
        };
        let mut span = 1u32;
        let mut carried = false;
        if !rec.is_null() {
            // SAFETY: pure Rust helper.
            let range = unsafe { sift_r3_derived_payload_range(rec) };
            let max_sub = (range.logical_start + range.len - g).min(desc.ngranules - g);
            // SAFETY: reads `gr->src_idx`.
            let gr_src = unsafe { gr.add(OFF_LGRAN_SRC_IDX).cast::<u32>().read() };
            while span < max_sub {
                if split_lineage_dv_dirty(dirty_bits, cur_dv, g + span) {
                    break;
                }
                // SAFETY: `g + span < lin_ng`.
                let gr_next = unsafe { grans_ptr.add(((g + span) as usize) * SIZEOF_LGRAN) };
                // SAFETY: reads `gr_next->src_idx`.
                if unsafe { gr_next.add(OFF_LGRAN_SRC_IDX).cast::<u32>().read() } != gr_src {
                    break;
                }
                if split_lineage_clean_rec(&lin, gr_next, g + span, previous, att_bloom)? != rec {
                    break;
                }
                span += 1;
            }
            let mut kept = [0u8; SIZEOF_DERIVED_REC];
            // SAFETY: `rec` holds `SIZEOF_DERIVED_REC` readable bytes.
            unsafe { ptr::copy_nonoverlapping(rec, kept.as_mut_ptr(), SIZEOF_DERIVED_REC) };
            // SAFETY: updates `kept.link` fields.
            unsafe {
                let kp = kept.as_mut_ptr();
                kp.add(OFF_REC_SRC_GEN).cast::<u64>().write(desc.part_gen);
                kp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().write(0);
                kp.add(OFF_REC_SRC_NDEAD).cast::<u32>().write(0);
                let fp = kp.add(OFF_REC_FLAGS).cast::<u32>();
                fp.write(
                    fp.read()
                        & !(SIFT_DERIVED_RETAINED
                            | SIFT_DERIVED_UNSETTLED_DV
                            | SIFT_DERIVED_BATCH_DV
                            | SIFT_DERIVED_BATCH_CD),
                );
            }
            if g != range.logical_start || span != range.len {
                let mut rows = 0u64;
                for k in g..(g + span) {
                    // SAFETY: `k < desc.ngranules` within `dir`.
                    rows += u64::from(unsafe { (*dir.add(k as usize)).nrows });
                }
                // SAFETY: writes `kept.part.nrows` and slices record.
                unsafe {
                    let part_p = kept.as_mut_ptr().add(OFF_REC_PART).cast::<SiftPartDesc>();
                    (*part_p).nrows = rows;
                    carried = sift_r3_derived_range_slice(kept.as_mut_ptr(), g, span, false);
                }
            } else {
                carried = true;
            }
            if carried {
                if dirty_start != u32::MAX {
                    push_dirty(
                        out,
                        CPreaggDirtyRange {
                            part_idx,
                            first: dirty_start,
                            end: g,
                            prior_idx: -1,
                        },
                    )?;
                    dirty_start = u32::MAX;
                }
                push_carried(out, kept.as_ptr())?;
                any_carried = true;
            }
        }
        if !carried && dirty_start == u32::MAX {
            dirty_start = g;
        }
        g += span;
    }
    if !any_carried {
        out.ncarried = saved_carried;
        out.ndirty = saved_dirty;
        return Ok(false);
    }
    if dirty_start != u32::MAX {
        push_dirty(
            out,
            CPreaggDirtyRange {
                part_idx,
                first: dirty_start,
                end: desc.ngranules,
                prior_idx: -1,
            },
        )?;
    }
    Ok(true)
}

/* ---- SIFT_RS_CALL Entrypoints ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_derived_split_dirty_part`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_split_dirty_part(
    base_rel: *mut c_void,
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    att_bloom: u64,
    out: *mut CPreaggSplitOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` and `out` are valid.
        let (desc, part_id, dirty_bits, out_ref) = unsafe {
            let p = pp.cast::<u8>();
            (
                *p.cast::<SiftPartDesc>(),
                p.add(OFF_SPART_PART_ID).cast::<u32>().read(),
                p.add(OFF_PP_DIRTY_BITS).cast::<*const u64>().read(),
                &mut *out,
            )
        };
        let has_dv = desc.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (desc.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let mut it = [0u8; SIZEOF_RITER];
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `sift_derived_range_iter_init` in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_derived_range_iter_init_try(it.as_mut_ptr(), previous, desc.part_gen, eb)
            }
        })?;
        let mut has_next = false;
        if !previous.is_null() && !dirty_bits.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_derived_range_iter_next` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next, eb) }
            })?;
        }
        if !has_next {
            if split_lineage_part(base_rel, pp, part_idx, previous, att_bloom, out_ref)? {
                return Ok(());
            }
            push_dirty(
                out_ref,
                CPreaggDirtyRange {
                    part_idx,
                    first: 0,
                    end: desc.ngranules,
                    prior_idx: -1,
                },
            )?;
            return Ok(());
        }
        let mut dir: *const CGranuleDesc = ptr::null();
        let mut covered = 0u32;
        loop {
            // SAFETY: reads `it.range` and `it.record`.
            let (pr, rec_ptr, rflags, r_dv_gen) = unsafe {
                let ip = it.as_ptr();
                let rp = ip.add(OFF_RITER_RECORD);
                (
                    ip.add(OFF_RITER_RANGE)
                        .cast::<CDerivedPayloadRange>()
                        .read(),
                    rp,
                    rp.add(OFF_REC_FLAGS).cast::<u32>().read(),
                    rp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().read(),
                )
            };
            let end = pr.logical_start + pr.len;
            let batched = pr.payload_id != 0
                && (rflags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0
                && end <= desc.ngranules;
            if pr.logical_start > covered {
                push_dirty(
                    out_ref,
                    CPreaggDirtyRange {
                        part_idx,
                        first: covered,
                        end: pr.logical_start,
                        prior_idx: -1,
                    },
                )?;
            }
            // SAFETY: pure Rust helper.
            let any_dirty =
                unsafe { sift_derived_range_has_dirty(dirty_bits, pr.logical_start, pr.len) };
            // SAFETY: PG GUC integer.
            let write_ceil = unsafe { sift_format_write_ceiling };
            if batched && !any_dirty {
                let carry_unsettled =
                    unsettled && (r_dv_gen == 0 || (rflags & SIFT_DERIVED_UNSETTLED_DV) != 0);
                let mut kept = [0u8; SIZEOF_DERIVED_REC];
                // SAFETY: copies `it.record`.
                unsafe {
                    ptr::copy_nonoverlapping(rec_ptr, kept.as_mut_ptr(), SIZEOF_DERIVED_REC);
                    let nf = (rflags & !SIFT_DERIVED_UNSETTLED_DV)
                        | if carry_unsettled {
                            SIFT_DERIVED_UNSETTLED_DV
                        } else {
                            0
                        }
                        | SIFT_DERIVED_BATCH_DV;
                    kept.as_mut_ptr().add(OFF_REC_FLAGS).cast::<u32>().write(nf);
                }
                push_carried(out_ref, kept.as_ptr())?;
            } else if batched
                && write_ceil >= 4
                && (rflags & SIFT_DERIVED_BATCH_DV) != 0
                && desc.ngranules <= u32::from(u16::MAX)
            {
                if dir.is_null() {
                    let mut part: *const c_void = ptr::null();
                    crate::guard::host_try(|eb| {
                        // SAFETY: wraps `sift_part_open_desc` + `sift_part_granule_dir` in `SIFT_HOST_TRY`.
                        unsafe {
                            sift_r3_derived_open_part_dir_try(
                                base_rel, &desc, part_id, &mut part, &mut dir, eb,
                            )
                        }
                    })?;
                }
                let prior_idx = out_ref.npriors;
                push_prior(out_ref, rec_ptr)?;
                if !dir.is_null() {
                    let carry_unsettled =
                        unsettled && (r_dv_gen == 0 || (rflags & SIFT_DERIVED_UNSETTLED_DV) != 0);
                    let mut g = pr.logical_start;
                    while g < end {
                        let mut run_end = g;
                        // SAFETY: pure Rust helper.
                        if !unsafe { sift_derived_range_has_dirty(dirty_bits, g, 1) } {
                            let mut rows = 0u64;
                            while run_end < end {
                                // SAFETY: pure Rust helper.
                                if unsafe { sift_derived_range_has_dirty(dirty_bits, run_end, 1) } {
                                    break;
                                }
                                // SAFETY: `run_end < desc.ngranules`.
                                rows += u64::from(unsafe { (*dir.add(run_end as usize)).nrows });
                                run_end += 1;
                            }
                            let mut kept = [0u8; SIZEOF_DERIVED_REC];
                            // SAFETY: copies and slices `it.record`.
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    rec_ptr,
                                    kept.as_mut_ptr(),
                                    SIZEOF_DERIVED_REC,
                                );
                                let part_p =
                                    kept.as_mut_ptr().add(OFF_REC_PART).cast::<SiftPartDesc>();
                                (*part_p).nrows = rows;
                                let nf = (rflags & !SIFT_DERIVED_UNSETTLED_DV)
                                    | if carry_unsettled {
                                        SIFT_DERIVED_UNSETTLED_DV
                                    } else {
                                        0
                                    }
                                    | SIFT_DERIVED_BATCH_DV;
                                kept.as_mut_ptr().add(OFF_REC_FLAGS).cast::<u32>().write(nf);
                                let _ = sift_r3_derived_range_slice(
                                    kept.as_mut_ptr(),
                                    g,
                                    run_end - g,
                                    false,
                                );
                            }
                            push_carried(out_ref, kept.as_ptr())?;
                        } else {
                            while run_end < end {
                                // SAFETY: pure Rust helper.
                                if !unsafe { sift_derived_range_has_dirty(dirty_bits, run_end, 1) }
                                {
                                    break;
                                }
                                run_end += 1;
                            }
                            push_dirty(
                                out_ref,
                                CPreaggDirtyRange {
                                    part_idx,
                                    first: g,
                                    end: run_end,
                                    prior_idx,
                                },
                            )?;
                        }
                        g = run_end;
                    }
                } else {
                    push_dirty(
                        out_ref,
                        CPreaggDirtyRange {
                            part_idx,
                            first: pr.logical_start,
                            end,
                            prior_idx,
                        },
                    )?;
                }
            } else {
                let mut prior_idx = -1;
                if pr.payload_id != 0 && (rflags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0 {
                    prior_idx = out_ref.npriors;
                    push_prior(out_ref, rec_ptr)?;
                }
                push_dirty(
                    out_ref,
                    CPreaggDirtyRange {
                        part_idx,
                        first: pr.logical_start,
                        end,
                        prior_idx,
                    },
                )?;
            }
            covered = end;
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_derived_range_iter_next` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next, eb) }
            })?;
            if !has_next {
                break;
            }
        }
        if covered < desc.ngranules {
            push_dirty(
                out_ref,
                CPreaggDirtyRange {
                    part_idx,
                    first: covered,
                    end: desc.ngranules,
                    prior_idx: -1,
                },
            )?;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_derived_split_add_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_split_add_part(
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    out: *mut CPreaggSplitOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pp` and `out` are valid.
        let (has_old, part_gen, ngranules, out_ref) = unsafe {
            let p = pp.cast::<u8>();
            (
                p.add(OFF_PP_HAS_OLD).cast::<bool>().read(),
                p.cast::<SiftPartDesc>().read().part_gen,
                p.add(OFF_PP_NGRANULES).cast::<u32>().read(),
                &mut *out,
            )
        };
        let mut prior_idx = -1;
        if has_old && !previous.is_null() {
            let mut old_rec: *const u8 = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: wraps `sift_derived_record` in `SIFT_HOST_TRY`.
                unsafe { sift_r3_derived_rec_try(previous, part_gen, &mut old_rec, eb) }
            })?;
            if !old_rec.is_null() {
                // SAFETY: `old_rec` is valid `SiftDerivedRecord`.
                let dgen = unsafe { old_rec.add(OFF_REC_DERIVED_GEN).cast::<u64>().read() };
                if dgen != 0 {
                    prior_idx = out_ref.npriors;
                    push_prior(out_ref, old_rec)?;
                }
            }
        }
        push_dirty(
            out_ref,
            CPreaggDirtyRange {
                part_idx,
                first: 0,
                end: ngranules,
                prior_idx,
            },
        )
    })
}
