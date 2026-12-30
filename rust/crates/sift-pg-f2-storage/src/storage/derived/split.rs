use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_CLNG_GRAN_EXACT, SIFT_DERIVED_SRC_PATCHED};
pub use crate::f2::storage::abi::CDerivedPayloadRange;
use crate::f2::storage::abi::base::{CGranuleDesc, SIFT_PART_FLAG_DV_SETTLED};
use crate::f2::storage::abi::consts::{
    SIFT_DERIVED_BASE_DICT_REF, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_RETAINED,
};
use crate::f2::storage::abi::{
    INVALID_BLOCK_NUMBER, OFF_LEDGER_N, OFF_REC_FLAGS, OFF_REC_SRC_DV_GEN, OFF_REC_SRC_NDEAD,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_LOOKUP_STAMPS, SIFT_DERIVED_UNSETTLED_DV,
    SIZEOF_DERIVED_REC, SiftPartDesc, sift_part_granule_dir,
};
use crate::f2::storage::common::compact_lineage_read_for_ledger as sift_compact_lineage_read_for_ledger;
use crate::f2::storage::common::dv_read as sift_dv_read;
use crate::f2::storage::common::{part_open_desc, pg_alloc_cur};
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::host::{sift_derived_range_has_dirty, sift_format_write_ceiling};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1 << 1;
const SIFT_CLNG_GRAN_FOLDED: u32 = 1 << 2;
const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1 << 3;
const OFF_REC_SRC_GEN: usize = 0;
const OFF_REC_DERIVED_GEN: usize = 8;
const OFF_REC_PART: usize = 32;
const OFF_SPART_PART_ID: usize = 312;
const OFF_SPART_PATCHED: usize = 316;
const OFF_PP_HAS_OLD: usize = 322;
const OFF_PP_NGRANULES: usize = 328;
const OFF_PP_DIRTY_BITS: usize = 352;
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
#[derive(Copy, Clone, Debug, Default)]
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
use crate::f2::storage::common::host_alloc_bytes;
use crate::host::{
    SiftDerivedRecord, host_try_unit, record_payload_range, record_range_slice,
    sift_derived_granule_record, sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
#[inline]
unsafe fn sift_part_open_desc(
    rel: *mut HostRel,
    desc: *const SiftPartDesc,
    pid: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { part_open_desc(rel, desc, pid) }
}
#[repr(C)]
struct DerivedRangeIterC {
    ledger: *const crate::host::SiftDerivedLedger,
    src_gen: u64,
    pos: c_int,
    _pad: u32,
    record: SiftDerivedRecord,
    range: CDerivedPayloadRange,
}
#[inline]
unsafe fn sift_r3_derived_payload_range(rec: *const u8) -> CDerivedPayloadRange {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_rec = ptr::null();
        host_try_unit(err, || {
            *out_rec = sift_derived_record(previous.cast(), src_gen).cast();
        })
    }
}
#[inline]
unsafe fn sift_r3_derived_open_part_dir_try(
    base_rel: *mut sift_abi::HostRel,
    desc: *const SiftPartDesc,
    part_id: u32,
    out_part: *mut *const sift_pg_col::host::types::CSiftPart,
    out_dir: *mut *const CGranuleDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    base_rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    previous: *const c_void,
    lin_out: *mut u8,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    base_rel: *mut sift_abi::HostRel,
    desc: *const SiftPartDesc,
    part_id: u32,
    dir: *const CGranuleDesc,
    out_dv: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out_dv = ptr::null_mut();
        host_try_unit(err, || {
            let ng = (*desc).ngranules as usize;
            let grows = host_alloc_bytes(ng.max(1) * size_of::<u16>(), false).cast::<u16>();
            for g in 0..ng {
                *grows.add(g) = (*dir.add(g)).nrows;
            }
            *out_dv = sift_dv_read(base_rel, desc, part_id, grows);
            sift_host_free(grows);
        })
    })
}
#[inline]
unsafe fn sift_r3_derived_dv_gran_dirty(dv: *const c_void, g: u32) -> bool {
    if dv.is_null() {
        return false;
    }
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
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_unit(err, || {
            let iter = it.cast::<DerivedRangeIterC>();
            *iter = sift_pg_base::zero::FromZeros::new_zeroed();
            (*iter).ledger = previous.cast();
            (*iter).src_gen = src_gen;
            (*iter).pos = if !previous.is_null() {
                sift_derived_lower(previous.cast(), src_gen)
            } else {
                0
            };
        })
    })
}
#[inline]
unsafe fn sift_r3_derived_range_iter_next_try(
    it: *mut u8,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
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
    })
}
unsafe fn push_bytes(
    arr: &mut *mut u8,
    n: &mut c_int,
    cap: &mut c_int,
    elem_sz: usize,
    src: *const u8,
) -> Result<(), SiftError> {
    unsafe {
        if *n == *cap {
            let new_cap = if *cap > 0 { *cap * 2 } else { 16 };
            let raw = pg_alloc_cur((new_cap as usize) * elem_sz, false)?;
            if !arr.is_null() {
                if *n > 0 {
                    sift_pg_base::guard::copy_opt(*arr, raw, ((*n).max(0) as usize) * elem_sz);
                }
                sift_host_free(*arr);
            }
            *arr = raw;
            *cap = new_cap;
        }
        sift_pg_base::guard::copy_opt(src, arr.add((*n as usize) * elem_sz), elem_sz);
        *n += 1;
        Ok(())
    }
}
fn push_dirty(out: &mut CPreaggSplitOut, item: CPreaggDirtyRange) -> Result<(), SiftError> {
    let mut ptr_u8 = out.dirty.cast::<u8>();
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
    unsafe {
        let bad_flags = SIFT_DERIVED_SRC_PATCHED
            | SIFT_DERIVED_UNSETTLED_DV
            | SIFT_DERIVED_GRANULE_PAYLOAD
            | SIFT_DERIVED_BATCH_CD
            | SIFT_DERIVED_BASE_DICT_REF
            | SIFT_DERIVED_LOOKUP_STAMPS;
        let (src_idx, src_gran, gflags, nsources, sources_ptr, bloom_ptr) = {
            let lp = lin.as_ptr();
            (
                gr.add(OFF_LGRAN_SRC_IDX).cast::<u32>().read_unaligned(),
                gr.add(OFF_LGRAN_SRC_GRANULE).cast::<u32>().read_unaligned(),
                gr.add(OFF_LGRAN_FLAGS).cast::<u32>().read_unaligned(),
                lp.add(OFF_LIN_NSOURCES).cast::<u32>().read_unaligned(),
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
            if ((*bloom_ptr.add(g as usize)) & att_bloom) != 0 {
                return Ok(ptr::null());
            }
        }
        let (src_gen, src_dv_gen, src_ndead) = {
            let sp = sources_ptr.add((src_idx as usize) * SIZEOF_LSRC);
            (
                sp.add(OFF_LSRC_SRC_GEN).cast::<u64>().read_unaligned(),
                sp.add(OFF_LSRC_DV_GEN).cast::<u64>().read_unaligned(),
                sp.add(OFF_LSRC_NDEAD).cast::<u32>().read_unaligned(),
            )
        };
        let rec = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            sift_r3_derived_gran_rec_try(previous, src_gen, src_gran, output, eb)
        })?;
        if rec.is_null() {
            return Ok(ptr::null());
        }
        let (dgen, rflags, r_dv_gen, r_ndead) = (
            rec.add(OFF_REC_DERIVED_GEN).cast::<u64>().read_unaligned(),
            rec.add(OFF_REC_FLAGS).cast::<u32>().read_unaligned(),
            rec.add(OFF_REC_SRC_DV_GEN).cast::<u64>().read_unaligned(),
            rec.add(OFF_REC_SRC_NDEAD).cast::<u32>().read_unaligned(),
        );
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
        let range = sift_r3_derived_payload_range(rec);
        if range.len == 0 || g < range.logical_start || g >= range.logical_start + range.len {
            return Ok(ptr::null());
        }
        Ok(rec)
    }
}
fn split_lineage_dv_dirty(dirty_bits: *const u64, cur_dv: *const c_void, g: u32) -> bool {
    unsafe {
        if !dirty_bits.is_null() {
            sift_derived_range_has_dirty(dirty_bits, g, 1)
        } else if !cur_dv.is_null() {
            sift_r3_derived_dv_gran_dirty(cur_dv, g)
        } else {
            false
        }
    }
}
fn split_lineage_part(
    base_rel: *mut sift_abi::HostRel,
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    att_bloom: u64,
    out: &mut CPreaggSplitOut,
) -> Result<bool, SiftError> {
    unsafe {
        if previous.is_null() {
            return Ok(false);
        }
        let (prev_n, desc, part_id, patched, dirty_bits) = {
            let prev_n = previous.byte_add(OFF_LEDGER_N).cast::<c_int>().read();
            let p = pp.cast::<u8>();
            (
                prev_n,
                *p.cast::<SiftPartDesc>(),
                p.add(OFF_SPART_PART_ID).cast::<u32>().read_unaligned(),
                p.add(OFF_SPART_PATCHED).cast::<bool>().read(),
                p.add(OFF_PP_DIRTY_BITS).cast::<*const u64>().read(),
            )
        };
        if prev_n == 0 || patched || desc.col_delta_nblocks != 0 {
            return Ok(false);
        }
        let mut part = ptr::null();
        let dir = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            sift_r3_derived_open_part_dir_try(base_rel, &desc, part_id, &mut part, output, eb)
        })?;
        if part.is_null() {
            return Ok(false);
        }
        let mut lin = [0u8; SIZEOF_LIN_VIEW];
        let lin_ok = sift_pg_base::guard::host_out(false, |output, eb| {
            sift_r3_derived_read_lineage_try(base_rel, part, previous, lin.as_mut_ptr(), output, eb)
        })?;
        if !lin_ok {
            return Ok(false);
        }
        let (grans_ptr, lin_ng) = {
            let lp = lin.as_ptr();
            (
                lp.add(OFF_LIN_GRANS).cast::<*const u8>().read(),
                lp.add(OFF_LIN_NGRANULES).cast::<u32>().read_unaligned(),
            )
        };
        if grans_ptr.is_null() || lin_ng < desc.ngranules {
            return Ok(false);
        }
        let mut cur_dv = ptr::null_mut();
        if desc.dv_blk != INVALID_BLOCK_NUMBER && dirty_bits.is_null() {
            sift_r3_derived_dv_read_try(base_rel, &desc, part_id, dir, &mut cur_dv)?;
            if cur_dv.is_null() {
                return Ok(false);
            }
        }
        let mut any_carried = false;
        let mut dirty_start = u32::MAX;
        let (saved_carried, saved_dirty, mut g) = (out.ncarried, out.ndirty, 0u32);
        while g < desc.ngranules {
            let gr = grans_ptr.add((g as usize) * SIZEOF_LGRAN);
            let rec = if split_lineage_dv_dirty(dirty_bits, cur_dv, g) {
                ptr::null()
            } else {
                split_lineage_clean_rec(&lin, gr, g, previous, att_bloom)?
            };
            let (mut span, mut carried) = (1u32, false);
            if !rec.is_null() {
                let range = sift_r3_derived_payload_range(rec);
                let max_sub = (range.logical_start + range.len - g).min(desc.ngranules - g);
                let gr_src = gr.add(OFF_LGRAN_SRC_IDX).cast::<u32>().read_unaligned();
                while span < max_sub {
                    if split_lineage_dv_dirty(dirty_bits, cur_dv, g + span) {
                        break;
                    }
                    let gr_next = grans_ptr.add(((g + span) as usize) * SIZEOF_LGRAN);
                    if gr_next
                        .add(OFF_LGRAN_SRC_IDX)
                        .cast::<u32>()
                        .read_unaligned()
                        != gr_src
                    {
                        break;
                    }
                    if split_lineage_clean_rec(&lin, gr_next, g + span, previous, att_bloom)? != rec
                    {
                        break;
                    }
                    span += 1;
                }
                let mut kept = [0u8; SIZEOF_DERIVED_REC];
                sift_pg_base::guard::copy_opt(rec, kept.as_mut_ptr(), SIZEOF_DERIVED_REC);
                let kp = kept.as_mut_ptr();
                kp.add(OFF_REC_SRC_GEN)
                    .cast::<u64>()
                    .write_unaligned(desc.part_gen);
                kp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().write_unaligned(0);
                kp.add(OFF_REC_SRC_NDEAD).cast::<u32>().write_unaligned(0);
                let fp = kp.add(OFF_REC_FLAGS).cast::<u32>();
                fp.write(
                    fp.read()
                        & !(SIFT_DERIVED_RETAINED
                            | SIFT_DERIVED_UNSETTLED_DV
                            | SIFT_DERIVED_BATCH_DV
                            | SIFT_DERIVED_BATCH_CD),
                );
                if g != range.logical_start || span != range.len {
                    let mut rows = 0u64;
                    for k in g..(g + span) {
                        rows += u64::from((*dir.add(k as usize)).nrows);
                    }
                    let part_p = kept.as_mut_ptr().add(OFF_REC_PART).cast::<SiftPartDesc>();
                    (*part_p).nrows = rows;
                    carried = sift_r3_derived_range_slice(kept.as_mut_ptr(), g, span, false);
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
}
/* ---- SIFT_RS_CALL Entrypoints ---- */
pub unsafe fn sift_rs_derived_split_dirty_part(
    base_rel: *mut sift_abi::HostRel,
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    att_bloom: u64,
    start_gran: u32,
    out: &mut CPreaggSplitOut,
) -> Result<bool, SiftError> {
    unsafe {
        let (desc, part_id, dirty_bits, out_ref) = {
            let p = pp.cast::<u8>();
            (
                *p.cast::<SiftPartDesc>(),
                p.add(OFF_SPART_PART_ID).cast::<u32>().read_unaligned(),
                p.add(OFF_PP_DIRTY_BITS).cast::<*const u64>().read(),
                &mut *out,
            )
        };
        let has_dv = desc.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (desc.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let mut it = [0u8; SIZEOF_RITER];
        sift_r3_derived_range_iter_init_try(it.as_mut_ptr(), previous, desc.part_gen)?;
        let mut has_next = false;
        let start = if start_gran < desc.ngranules {
            start_gran
        } else {
            0
        };
        if start > 0 {
            if previous.is_null() {
                return Ok(false);
            }
            let saved_carried = out_ref.ncarried;
            let mut prefix_cov = 0u32;
            sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next)?;
            while prefix_cov < start && has_next {
                let (pr, rec_ptr) = {
                    let ip = it.as_ptr();
                    (
                        ip.add(OFF_RITER_RANGE)
                            .cast::<CDerivedPayloadRange>()
                            .read(),
                        ip.add(OFF_RITER_RECORD),
                    )
                };
                let end = pr.logical_start + pr.len;
                if pr.logical_start != prefix_cov || pr.len == 0 {
                    out_ref.ncarried = saved_carried;
                    return Ok(false);
                }
                let mut kept = [0u8; SIZEOF_DERIVED_REC];
                sift_pg_base::guard::copy_opt(rec_ptr, kept.as_mut_ptr(), SIZEOF_DERIVED_REC);
                if end > start
                    && !sift_r3_derived_range_slice(
                        kept.as_mut_ptr(),
                        prefix_cov,
                        start - prefix_cov,
                        true,
                    )
                {
                    out_ref.ncarried = saved_carried;
                    return Ok(false);
                }
                push_carried(out_ref, kept.as_ptr())?;
                prefix_cov = end.min(start);
                if end <= start {
                    sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next)?;
                }
            }
            if prefix_cov != start {
                out_ref.ncarried = saved_carried;
                return Ok(false);
            }
            if dirty_bits.is_null() || !has_next {
                push_dirty(
                    out_ref,
                    CPreaggDirtyRange {
                        part_idx,
                        first: start,
                        end: desc.ngranules,
                        prior_idx: -1,
                    },
                )?;
                return Ok(true);
            }
        } else {
            if !previous.is_null() && !dirty_bits.is_null() {
                sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next)?;
            }
            if !has_next {
                if split_lineage_part(base_rel, pp, part_idx, previous, att_bloom, out_ref)? {
                    return Ok(true);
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
                return Ok(true);
            }
        }
        let mut dir: *const CGranuleDesc = ptr::null();
        let mut covered = start;
        loop {
            let (pr, rec_ptr, rflags, r_dv_gen) = {
                let ip = it.as_ptr();
                let rp = ip.add(OFF_RITER_RECORD);
                (
                    ip.add(OFF_RITER_RANGE)
                        .cast::<CDerivedPayloadRange>()
                        .read(),
                    rp,
                    rp.add(OFF_REC_FLAGS).cast::<u32>().read_unaligned(),
                    rp.add(OFF_REC_SRC_DV_GEN).cast::<u64>().read_unaligned(),
                )
            };
            let end = pr.logical_start + pr.len;
            let seg_start = pr.logical_start.max(start);
            let seg_len = end.saturating_sub(seg_start);
            let batched = pr.payload_id != 0
                && (rflags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0
                && end <= desc.ngranules;
            if seg_start > covered {
                push_dirty(
                    out_ref,
                    CPreaggDirtyRange {
                        part_idx,
                        first: covered,
                        end: seg_start,
                        prior_idx: -1,
                    },
                )?;
            }
            let any_dirty = sift_derived_range_has_dirty(dirty_bits, seg_start, seg_len);
            let write_ceil = sift_format_write_ceiling;
            if batched && !any_dirty {
                let carry_unsettled =
                    unsettled && (r_dv_gen == 0 || (rflags & SIFT_DERIVED_UNSETTLED_DV) != 0);
                let mut kept = [0u8; SIZEOF_DERIVED_REC];
                sift_pg_base::guard::copy_opt(rec_ptr, kept.as_mut_ptr(), SIZEOF_DERIVED_REC);
                let nf = (rflags & !SIFT_DERIVED_UNSETTLED_DV)
                    | if carry_unsettled {
                        SIFT_DERIVED_UNSETTLED_DV
                    } else {
                        0
                    }
                    | SIFT_DERIVED_BATCH_DV;
                kept.as_mut_ptr()
                    .add(OFF_REC_FLAGS)
                    .cast::<u32>()
                    .write_unaligned(nf);
                if seg_start == pr.logical_start
                    || sift_r3_derived_range_slice(kept.as_mut_ptr(), seg_start, seg_len, true)
                {
                    push_carried(out_ref, kept.as_ptr())?;
                } else {
                    let prior_idx = out_ref.npriors;
                    push_prior(out_ref, rec_ptr)?;
                    push_dirty(
                        out_ref,
                        CPreaggDirtyRange {
                            part_idx,
                            first: seg_start,
                            end,
                            prior_idx,
                        },
                    )?;
                }
            } else if batched
                && write_ceil >= 4
                && (rflags & SIFT_DERIVED_BATCH_DV) != 0
                && desc.ngranules <= u32::from(u16::MAX)
            {
                if dir.is_null() {
                    let _ = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                        sift_r3_derived_open_part_dir_try(
                            base_rel, &desc, part_id, output, &mut dir, eb,
                        )
                    })?;
                }
                let prior_idx = out_ref.npriors;
                push_prior(out_ref, rec_ptr)?;
                if !dir.is_null() {
                    let carry_unsettled =
                        unsettled && (r_dv_gen == 0 || (rflags & SIFT_DERIVED_UNSETTLED_DV) != 0);
                    let mut g = seg_start;
                    while g < end {
                        let mut run_end = g;
                        if !sift_derived_range_has_dirty(dirty_bits, g, 1) {
                            let mut rows = 0u64;
                            while run_end < end {
                                if sift_derived_range_has_dirty(dirty_bits, run_end, 1) {
                                    break;
                                }
                                rows += u64::from((*dir.add(run_end as usize)).nrows);
                                run_end += 1;
                            }
                            let mut kept = [0u8; SIZEOF_DERIVED_REC];
                            {
                                sift_pg_base::guard::copy_opt(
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
                                kept.as_mut_ptr()
                                    .add(OFF_REC_FLAGS)
                                    .cast::<u32>()
                                    .write_unaligned(nf);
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
                                if !sift_derived_range_has_dirty(dirty_bits, run_end, 1) {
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
                            first: seg_start,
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
                        first: seg_start,
                        end,
                        prior_idx,
                    },
                )?;
            }
            covered = end;
            sift_r3_derived_range_iter_next_try(it.as_mut_ptr(), &mut has_next)?;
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
        Ok(true)
    }
}
pub unsafe fn sift_rs_derived_split_add_part(
    pp: *const c_void,
    part_idx: c_int,
    previous: *const c_void,
    out: &mut CPreaggSplitOut,
) -> Result<(), SiftError> {
    unsafe {
        let (has_old, part_gen, ngranules, out_ref) = {
            let p = pp.cast::<u8>();
            (
                p.add(OFF_PP_HAS_OLD).cast::<bool>().read(),
                p.cast::<SiftPartDesc>().read().part_gen,
                p.add(OFF_PP_NGRANULES).cast::<u32>().read_unaligned(),
                &mut *out,
            )
        };
        let mut prior_idx = -1;
        if has_old && !previous.is_null() {
            let old_rec = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                sift_r3_derived_rec_try(previous, part_gen, output, eb)
            })?;
            if !old_rec.is_null() {
                let dgen = old_rec
                    .add(OFF_REC_DERIVED_GEN)
                    .cast::<u64>()
                    .read_unaligned();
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
    }
}
sift_pg_base::from_zeros!(DerivedRangeIterC);
