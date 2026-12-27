use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_f2_preagg::delta_exec::normalize_dim_values;
use sift_f2_preagg::freshness::{
    PackedDv, PartState, RecordSource, check_packed_dv, record_reusable,
};
use sift_f2_preagg::wire::DimKind;
pub fn sift_rs_preagg_record_reusable(
    flags: u32,
    src_dv_gen: u64,
    src_ndead: u32,
    has_dv: bool,
    dv_settled: bool,
    dv_gen: u64,
    ndead: u32,
    patched: bool,
    global: bool,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let rec = RecordSource {
        flags,
        src_gen: 0,
        src_dv_gen,
        src_ndead,
    };
    let part = PartState {
        has_dv,
        dv_settled,
        dv_gen,
        ndead,
        patched,
    };
    *out = record_reusable(rec, part, global);
    Ok(())
}
pub unsafe fn sift_rs_preagg_packed_dv_check(
    flags: u32,
    src_gen: u64,
    src_dv_gen: u64,
    src_ndead: u32,
    is_slice: bool,
    sec: *const u8,
    len: u64,
    ngranules: u32,
    rows: u64,
    verdict: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let rec = RecordSource {
        flags,
        src_gen,
        src_dv_gen,
        src_ndead,
    };
    unsafe {
        let bytes = (!sec.is_null()).then(|| opt_slice(sec, len as usize));
        *verdict = match check_packed_dv(rec, is_slice, bytes, ngranules, rows) {
            PackedDv::Absent => 0,
            PackedDv::Present => 1,
            PackedDv::UnsettledStored => 2,
            PackedDv::InvalidHeader => 3,
        };
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_normalize_dim(
    kind: u8,
    vals: *mut i64,
    nulls: *mut bool,
    n: u32,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vals = opt_slice_mut(vals, n as usize);
        let nulls = opt_slice_mut(nulls, n as usize);
        *ok = DimKind::from_u8(kind).is_none_or(|k| normalize_dim_values(k, vals, nulls));
    }
    Ok(())
}
