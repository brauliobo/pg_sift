pub use crate::gran::write_stream::*;
use crate::host::types::CZone;
use crate::leaves::granules;
use crate::pg_prim::sift_cpg_pfree;
use crate::{
    host::f2_part::part_flags, host::f2_part::part_remote, host::types::part::SIFT_IOS_FULL_SEQ,
};
use crate::{host::f2_part::sift_part_slice_ranges, host::f2_part::sift_r3_part_read_ranges};
use crate::{host::types::CAuxBudget, host::types::CCcPolicy, host::types::CColPromo};
use crate::{host::types::CBlockReq, host::types::CCopySlice};
use crate::{host::types::CColIn, host::types::CPartBuf};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::handles::{SiftColStatsBuilder, SiftDictEnc};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SIFT_PAGE_PAYLOAD;
/* ---- granule_part_ffi::mod wrappers ---- */
#[inline]
pub unsafe fn sift_r3_gp_chunk_context(ptr: *const u8) -> *mut c_void {
    let c_res = unsafe { granules::sift_cm_col_rel_rowcxt(ptr.cast_mut().cast()) };
    c_res
}
#[inline]
pub fn sift_r3_gp_phase_visit(which: c_int) {
    // SAFETY: `sift_cm_gp_phase_visit` takes a plain integer flag.
    unsafe { granules::sift_cm_gp_phase_visit(i64::from(which != 0)) };
}
#[inline]
pub unsafe fn sift_r3_gp_fsst_read_table(
    cx: *mut sift_abi::HostMemCtx,
    src: *const u8,
    len: u32,
    out_fsst: &mut *mut c_void,
    out_nsym: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut tmp = core::mem::MaybeUninit::<sift_pg_core::codec::SiftFsst>::uninit();
            *out_fsst = ptr::null_mut();
            if sift_pg_core::codec::sift_fsst_read_table(tmp.as_mut_ptr(), src, len) == 0 {
                return Ok(());
            }
            let p = sift_pg_base::guard::host_out(ptr::null_mut(), |o, eb| {
                crate::pg_prim::sift_cpg_palloc(
                    cx,
                    core::mem::size_of::<sift_pg_core::codec::SiftFsst>(),
                    false,
                    o,
                    eb,
                )
            })?;
            sift_pg_base::guard::copy_opt(
                tmp.as_ptr(),
                p.cast::<sift_pg_core::codec::SiftFsst>(),
                1,
            );
            *out_fsst = p;
            *out_nsym = (*p.cast::<sift_pg_core::codec::SiftFsst>()).nsym;
            Ok(())
        })
    }
}
#[inline]
pub unsafe fn sift_r3_gp_visit_tids_cb_try(
    visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
    arg: *mut c_void,
    g: u32,
    tids: *const u64,
    nrows: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        granules::sift_cm_gp_visit_tids_cb(
            (visit as *mut u8).cast(),
            arg,
            u64::from(g),
            tids.cast_mut().cast(),
            u64::from(nrows),
            err,
        )
    }
}
pub unsafe fn sift_r3_gp_visit_read_ranges_try(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n <= 0 {
            return SiftStatus::Ok;
        }
        if mode != SIFT_IOS_FULL_SEQ
            || (part_flags(part.cast()) & SIFT_PART_FLAG_INLINE_STREAM) != 0
            || !part_remote(part.cast()).is_null()
            || n == 1
        {
            return sift_r3_part_read_ranges(rel, part.cast(), ranges, n, dst_base, mode, eb);
        }
        let mut sorted = sift_pg_base::guard::opt_slice(ranges, n.max(0) as usize).to_vec();
        sift_host::sort::sort_unstable_by_key(&mut sorted[..], |r| r.off);
        let (page_pay, mut cap) = (SIFT_PAGE_PAYLOAD as u64, 0u64);
        for r in &sorted {
            if r.len > 0 {
                cap = cap.saturating_add(
                    (r.off + u64::from(r.len) - 1) / page_pay - r.off / page_pay + 1,
                );
            }
        }
        if cap == 0 {
            return SiftStatus::Ok;
        }
        let cap_n = cap as usize;
        let mut reqs = vec![
            CBlockReq {
                blkno: 0,
                logical_page: 0,
                slice_first: 0,
                slice_count: 0,
            };
            cap_n
        ];
        let mut slices = vec![
            CCopySlice {
                dst_off: 0,
                page_off: 0,
                len: 0,
            };
            cap_n
        ];
        let nreqs = sift_part_slice_ranges(
            part.cast(),
            sorted.as_ptr(),
            n,
            reqs.as_mut_ptr(),
            slices.as_mut_ptr(),
        );
        if nreqs <= 1 {
            return sift_r3_part_read_ranges(rel, part.cast(), ranges, n, dst_base, mode, eb);
        }
        granules::sift_cm_gp_visit_read_ranges(
            rel.cast(),
            part.cast_mut().cast(),
            reqs.as_mut_ptr().cast(),
            u64::from(nreqs),
            slices.as_mut_ptr().cast(),
            dst_base.cast(),
            eb,
        )
    }
}
/* ---- granule_part_ffi::write_abi::externs wrappers ---- */
#[inline]
pub unsafe fn sift_r3_gpw_xid_to_fxid(xid: u32) -> u64 {
    let c_res = unsafe { granules::sift_cm_gran_xid_to_fxid(true, u64::from(xid)) };
    c_res
}
#[inline]
pub unsafe fn sift_r3_gpw_fsst_nsym(fsst: *const sift_pg_core::codec::SiftFsst) -> u32 {
    unsafe { (*fsst).nsym }
}
#[inline]
pub unsafe fn sift_r3_gpw_phase_visit(which: c_int) {
    unsafe { granules::sift_cm_gpw_phase_visit(i64::from(which != 0)) };
}
#[inline]
pub unsafe fn sift_r3_gpw_join_fill_fn() -> unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)
{
    unsafe {
        let c_res = granules::sift_cm_gpw_join_fill_fn();
        *(&raw const c_res).cast()
    }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_append_try(
    b: *mut CPartBuf,
    data: *const u8,
    len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granules::sift_cm_part_buf_append(b.cast(), data.cast_mut().cast(), len, err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_pad8_try(b: *mut CPartBuf, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { granules::sift_cm_gran_part_buf_pad8(b.cast(), err) }
}
#[inline]
pub unsafe fn sift_r3_gpw_buf_zero_try(
    b: *mut CPartBuf,
    len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { granules::sift_cm_gran_part_buf_zero(b.cast(), len, err) }
}
#[inline]
pub fn sift_r3_gpw_buf_reset(b: &mut CPartBuf) {
    b.len = 0;
}
pub unsafe fn sift_r3_gpw_put_str_dict_chunk_try(
    sec: *mut CPartBuf,
    d: *const crate::host::types::CR3DictEnc,
    from: u32,
    cnt: u32,
    pol: *const CCcPolicy,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            let de = &*d;
            let n = cnt as usize;
            let mut off = Vec::with_capacity(n + 1);
            let mut bytes = Vec::<u8>::new();
            off.push(0u32);
            for i in 0..n {
                let idx = (from as usize) + i;
                let slen = *de.len.add(idx) as usize;
                if slen > 0 {
                    let sp = (*de.p.add(idx)).cast::<u8>();
                    bytes.extend_from_slice(sift_pg_base::guard::opt_slice(sp, slen));
                }
                off.push(bytes.len() as u32);
            }
            let mut blob = crate::common::init_strinfo()?;
            let res = (|| -> Result<(), sift_host::SiftError> {
                sift_pg_base::host_result!(granules::sift_cm_gpw_put_str_dict_chunk(
                    (&raw mut blob).cast(),
                    off.as_ptr().cast_mut().cast(),
                    bytes.as_ptr().cast_mut().cast(),
                    u64::from(cnt),
                    pol.cast_mut().cast(),
                ))?;
                let ch = [blob.len as u32, cnt];
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(sec, ch.as_ptr().cast(), 8))?;
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(
                    sec,
                    blob.data.cast(),
                    blob.len as u64,
                ))?;
                sift_pg_base::host_result!(sift_r3_gpw_buf_pad8_try(sec))
            })();
            sift_cpg_pfree(blob.data.cast());
            res
        })
    }
}
#[inline]
pub unsafe fn sift_r3_gpw_col_stats_finish_try(
    cs: *mut c_void,
    nc: c_int,
    dicts: *const *mut c_void,
    ng: c_int,
    len_out: &mut u64,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let c_i0: i64;
    let c_i1: i64;
    let c_p0: *mut c_void;
    let c_p1: *mut c_void;
    let (mut c_p2, mut c_u0) = (ptr::null_mut(), 0u64);
    (c_p0, c_p1, c_i0, c_i1) = (cs, dicts.cast_mut().cast(), i64::from(nc), i64::from(ng));
    let st = unsafe {
        granules::sift_cm_gpw_col_stats_finish(c_p0, c_i0, c_p1, c_i1, &mut c_p2, &mut c_u0, err)
    };
    if st == SiftStatus::Ok {
        (*len_out, *out) = (c_u0, c_p2);
    }
    st
}
unsafe extern "C" {
    pub fn sift_r3_gp_count_gdir_load();
    pub fn sift_r3_gp_cache_stats_dict(hit: bool);
}
sift_pg_base::pg_status! {
    pub fn sift_r3_gp_zstd_create_ddict_try(cx: *mut sift_abi::HostMemCtx, bytes: *const c_char, len: u64, out: *mut *mut sift_abi::handles::ZstdDDict);
    pub fn sift_r3_gpw_buf_reserve_try(b: *mut CPartBuf, cap: u64);
    pub fn sift_r3_gpw_promo_infer_try(col: *const CColIn, nrows: c_int, dict: *const SiftDictEnc, out: *mut CColPromo, matched: *mut bool);
    pub fn sift_r3_gpw_promo_zone_try(promo: *const CColPromo, col: *const CColIn, cnt: c_int, z: *mut CZone);
    pub fn sift_r3_gpw_col_stats_begin_try(nc: u16, out: *mut *mut SiftColStatsBuilder);
    pub fn sift_r3_gpw_col_stats_granule_try(cs: *mut SiftColStatsBuilder, col_idx: c_int, col: *const CColIn, nv: c_int, nnull: u32, cref: *const sift_pg_base::abi::SiftChunkRef, dict: *const SiftDictEnc);
}
sift_pg_base::pg_extern! {
    pub fn sift_r3_gpw_f2_granule_rows() -> c_int;
    pub fn sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32;
    pub fn sift_r3_gpw_part_zones_time_bounds(zones: *const CZone, ng: c_int, stride: c_int, step: c_int, time_cols: *const c_int, tmin: *mut i64, tmax: *mut i64) -> u32;
    pub fn sift_r3_gpw_aux_kll_explicit_k(aux: *const CAuxBudget, k: u16) -> u16;
    pub fn sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char;
    pub fn sift_r3_gpw_indexed_table(rel: *mut sift_abi::HostRel, ncol_ids: c_int) -> bool;
}
