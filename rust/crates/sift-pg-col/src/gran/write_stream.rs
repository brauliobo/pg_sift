use crate::host::types::{CGranuleIn, CR3DictEnc, SiftMStatsBuilder};
use crate::leaves::granules;
use core::ffi::c_int;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

/// The current writer context must outlive the returned statistics section.
pub fn sift_r3_gpw_mstats_finish_try<'cx>(
    mut ms: Box<SiftMStatsBuilder>,
    dicts: &[Option<&CR3DictEnc>],
    ng: u32,
    nrows: u64,
) -> Result<Option<sift_pg_base::pg::PgSlice<'cx, u8>>, sift_host::SiftError> {
    unsafe {
        for (col, dict) in dicts.iter().enumerate() {
            if let Some(dict) = dict {
                crate::host::f2_store::sift_mstats_set_ndv_exact(&mut *ms, col as i32, dict.n);
            }
        }
        let (mut data, mut len) = (core::ptr::null_mut(), 0u64);
        // The host consumes the builder even if finishing the section fails.
        sift_pg_base::host_result!(granules::sift_cm_gpw_mstats_finish(
            Box::into_raw(ms).cast(),
            u64::from(ng),
            nrows,
            &mut data,
            &mut len
        ))?;
        Ok(sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(data.cast(), len as usize)))
    }
}
/// The input columns and dictionaries must match the builder's plan for this granule.
pub fn sift_r3_gpw_preagg_add_try(
    pa: &sift_abi::handles::SiftPreaggBuild,
    g: c_int,
    input: &CGranuleIn,
    gran_len: u64,
) -> Result<bool, sift_host::SiftError> {
    sift_pg_base::guard::host_out(false, |ok, err| unsafe {
        granules::sift_cm_gpw_preagg_add(
            pa.as_ptr().cast(),
            i64::from(g),
            input.cols.cast_mut().cast(),
            i64::from(input.nrows),
            input.dicts.cast_mut().cast(),
            gran_len,
            ok,
            err,
        )
    })
}
#[inline]
pub fn sift_r3_gpw_meta_minor_try(rel: &HostRel, out: &mut u16, err: &mut SiftErrBuf) -> SiftStatus {
    super::pg_port::meta_minor_try(rel, out, err)
}
#[inline]
/// Without a relation the answer is that of a new index.
pub fn sift_r3_gpw_allow_compact_vers_try(rel: Option<&HostRel>, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    super::pg_port::allow_compact_vers_try(rel, out, err)
}
pub use super::pg_port::{
    sift_r3_gpw_agg_totals_add_try, sift_r3_gpw_agg_totals_begin_try, sift_r3_gpw_agg_totals_finish_try,
    sift_r3_gpw_daymask_add_try, sift_r3_gpw_daymask_begin_try, sift_r3_gpw_derived_add_try,
    sift_r3_gpw_derived_begin_try, sift_r3_gpw_derived_finish_try, sift_r3_gpw_key_marks_add_try,
    sift_r3_gpw_key_marks_begin_try, sift_r3_gpw_key_marks_finish_try, sift_r3_gpw_kll_build_sec_try,
    sift_r3_gpw_mstats_begin_try, sift_r3_gpw_mstats_granule_try, sift_r3_gpw_preagg_begin_for_rows_try,
    sift_r3_gpw_preagg_finish_try, sift_r3_gpw_range_zone_types_try, sift_r3_gpw_skip_join_try,
    sift_r3_gpw_tid_hash_add_try, sift_r3_gpw_tid_hash_begin_try, sift_r3_gpw_tid_hash_build_try,
    sift_r3_gpw_tid_hash_end_try, sift_r3_gpw_vers_maybe_compact_try,
};
