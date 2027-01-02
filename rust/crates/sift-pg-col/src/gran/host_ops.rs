pub use crate::gran::write_stream::*;
use crate::host::types::CZone;
use crate::host::types::OpenPart;
use crate::host::types::{CSiftPart, part::SIFT_IOS_FULL_SEQ};
use crate::leaves::granules;
use crate::{host::f2_part::sift_part_slice_ranges, host::f2_part::sift_r3_part_read_ranges};
use crate::{host::types::CAuxBudget, host::types::CCcPolicy, host::types::CColPromo};
use crate::{host::types::CColIn, host::types::CPartBuf};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::format::SIFT_PART_FLAG_INLINE_STREAM;
use sift_abi::handles::{SiftColStatsBuilder, SiftDictEnc};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::codec::SiftFsst;
use sift_pg_sys::pg::pfree;
/* ---- granule_part_ffi::mod wrappers ---- */
#[inline]
pub fn sift_r3_gp_phase_visit(which: c_int) {
    crate::leaves::safe::gp_phase_visit(which != 0);
}
#[inline]
pub fn sift_r3_gp_fsst_read_table<'a>(
    cx: McxtRef<'a>,
    src: &[u8],
) -> Result<Option<&'a mut SiftFsst>, sift_host::SiftError> {
    let Ok(len) = u32::try_from(src.len()) else { return Ok(None) };
    let mut decoded = None;
    // SAFETY: the error frame owns its buffer and the codec receives exactly the available bytes.
    crate::guard::call_host(|err| unsafe {
        crate::guard::run_ffi(err, || {
            let mut table = SiftFsst::default();
            if sift_pg_core::codec::sift_fsst_read_table(&mut table, src.as_ptr(), len) != 0 {
                decoded = Some(cx.alloc(table)?);
            }
            Ok(())
        })
    })?;
    Ok(decoded)
}
fn ranges_fit(ranges: &[CByteRange], capacity: usize) -> bool {
    ranges.iter().all(|r| {
        u64::from(r.dst_off) + u64::from(r.len) <= capacity as u64 && r.off.checked_add(u64::from(r.len)).is_some()
    })
}
pub fn sift_r3_gp_visit_read_ranges_try(
    rel: &HostRel,
    part: &sift_abi::handles::SiftPart,
    ranges: &[CByteRange],
    dst: &mut [u8],
    mode: c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if ranges.is_empty() {
            return SiftStatus::Ok;
        }
        let Ok(n) = c_int::try_from(ranges.len()) else {
            return crate::guard::write_to(eb, &sift_host::SiftError::invariant("too many granule ranges"));
        };
        if !ranges_fit(ranges, dst.len()) {
            return crate::guard::write_to(eb, &sift_host::SiftError::invariant("invalid granule range"));
        }
        let part = part.as_ptr();
        let opened = match OpenPart::borrow(part.cast()) {
            Ok(opened) => opened,
            Err(error) => return crate::guard::write_to(eb, &error),
        };
        let shape = &*part.cast::<CSiftPart>();
        let dst_base = dst.as_mut_ptr().cast::<c_char>();
        if mode != SIFT_IOS_FULL_SEQ
            || (shape.hdr().flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
            || !shape.remote.is_null()
            || n == 1
        {
            return crate::guard::run_ffi(eb, || sift_r3_part_read_ranges(rel, opened, ranges, dst, mode));
        }
        let mut sorted = ranges.to_vec();
        sift_host::sort::sort_unstable_by_key(&mut sorted[..], |r| r.off);
        let (mut reqs, mut slices) = sift_part_slice_ranges(opened, &sorted);
        if reqs.is_empty() {
            return SiftStatus::Ok;
        }
        if reqs.len() == 1 {
            return crate::guard::run_ffi(eb, || sift_r3_part_read_ranges(rel, opened, ranges, dst, mode));
        }
        granules::sift_cm_gp_visit_read_ranges(
            rel.as_ptr().cast(),
            part.cast(),
            reqs.as_mut_ptr().cast(),
            reqs.len() as u64,
            slices.as_mut_ptr().cast(),
            dst_base.cast(),
            eb,
        )
    }
}
#[inline]
pub fn sift_r3_gpw_xid_to_fxid(xid: u32) -> u64 {
    crate::leaves::safe::gran_xid_to_fxid_opt(true, xid)
}
#[inline]
pub fn sift_r3_gpw_fsst_nsym(fsst: &SiftFsst) -> u32 {
    fsst.nsym
}
#[inline]
pub fn sift_r3_gpw_phase_visit(which: c_int) {
    crate::leaves::safe::gpw_phase_visit(which != 0);
}
#[inline]
pub fn sift_r3_gpw_join_fill_fn() -> unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char) {
    unsafe {
        let c_res = granules::sift_cm_gpw_join_fill_fn();
        *(&raw const c_res).cast()
    }
}
pub use super::host::{
    sift_f2d_gran_part_buf_pad8 as sift_r3_gpw_buf_pad8_try, sift_f2d_gran_part_buf_zero as sift_r3_gpw_buf_zero_try,
    sift_r3_part_buf_append as sift_r3_gpw_buf_append_try,
};
#[inline]
pub fn sift_r3_gpw_buf_reset(b: &mut CPartBuf) {
    b.len = 0;
}
pub fn sift_r3_gpw_put_str_dict_chunk_try(
    sec: &mut CPartBuf,
    de: &crate::host::types::CR3DictEnc,
    from: u32,
    cnt: u32,
    pol: Option<&CCcPolicy>,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            if from > de.n || cnt > de.n - from {
                return Err(sift_host::SiftError::invariant("dictionary chunk out of range"));
            }
            let n = cnt as usize;
            let from_u = from as usize;
            let lens = &sift_pg_base::view::slice_i32(de.len, de.n as i32)[from_u..from_u + n];
            let ptrs = &sift_pg_base::view::slice_i32(de.p, de.n as i32)[from_u..from_u + n];
            let total_bytes: usize = lens.iter().map(|&l| l as usize).sum();
            let mut off = Vec::with_capacity(n + 1);
            let mut bytes = Vec::<u8>::with_capacity(total_bytes);
            off.push(0u32);
            for (&slen, &sp) in lens.iter().zip(ptrs) {
                let slen = slen as usize;
                if slen > 0 {
                    bytes.extend_from_slice(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), slen));
                }
                off.push(bytes.len() as u32);
            }
            let mut blob = crate::common::init_strinfo()?;
            let res = (|| -> Result<(), sift_host::SiftError> {
                sift_pg_base::host_result!(granules::sift_cm_gpw_put_str_dict_chunk(
                    (&raw mut blob).cast(),
                    off.as_mut_ptr().cast(),
                    bytes.as_mut_ptr().cast(),
                    u64::from(cnt),
                    pol.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast()),
                ))?;
                let ch = [blob.len as u32, cnt];
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(sec, &ch))?;
                sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(
                    sec,
                    crate::guard::opt_slice(blob.data, blob.len as usize)
                ))?;
                sift_pg_base::host_result!(sift_r3_gpw_buf_pad8_try(sec))
            })();
            pfree(blob.data.cast());
            res
        })
    }
}
#[inline]
pub fn sift_r3_gpw_col_stats_finish_try<'cx>(
    builder: Option<sift_pg_base::pg::PgBox<'cx, SiftColStatsBuilder>>,
    dicts: &[Option<&SiftDictEnc>],
    ng: c_int,
) -> Result<Option<sift_pg_base::pg::PgSlice<'cx, u8>>, sift_host::SiftError> {
    let mut data = ptr::null_mut();
    let mut len = 0;
    unsafe {
        sift_pg_base::host_result!(granules::sift_cm_gpw_col_stats_finish(
            builder.map_or(ptr::null_mut(), |b| b.into_raw().cast()),
            dicts.len() as i64,
            dicts.as_ptr().cast(),
            i64::from(ng),
            &mut data,
            &mut len
        ))?;
        Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast(), len as usize)))
    }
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
sift_pg_base::pg_plain_fns! {
    pub sift_r3_gpw_indexed_table(rel: *mut sift_abi::HostRel, ncol_ids: c_int) -> bool => {
        let r = &*(*rel.cast::<sift_pg_sys::pg::RelationData>()).rd_rel;
        ncol_ids > 0 && r.relkind != b'i' as c_char && r.relhasindex
    };
}
sift_pg_base::pg_extern! {
    pub fn sift_r3_gpw_f2_granule_rows() -> c_int;
    pub fn sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32;
    pub fn sift_r3_gpw_part_zones_time_bounds(zones: *const CZone, ng: c_int, stride: c_int, step: c_int, time_cols: *const c_int, tmin: *mut i64, tmax: *mut i64) -> u32;
    pub fn sift_r3_gpw_aux_kll_explicit_k(aux: *const CAuxBudget, k: u16) -> u16;
    pub fn sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char;
}

#[test]
fn ranges_require_room_for_each_copy() {
    let mut ranges = [CByteRange { off: 500, dst_off: 8, len: 4 }, CByteRange { off: 20, dst_off: 0, len: 5 }];
    assert!(ranges_fit(&ranges, 12));
    assert!(!ranges_fit(&ranges, 11));
    ranges[1].off = u64::MAX;
    assert!(!ranges_fit(&ranges, 12));
    ranges[1].off = 0;
    ranges[1].dst_off = u32::MAX;
    assert!(!ranges_fit(&ranges, 12));
}
