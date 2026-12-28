use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_f2_preagg::delta_exec::normalize_dim_values;
use sift_f2_preagg::freshness::{
    PackedDv, PartState, RecordSource, check_packed_dv, record_reusable,
};
use sift_f2_preagg::wire::DimKind;
#[derive(Debug)]
pub struct SiftRsPreaggRecordReusableArgs<'a0> {
    pub flags: u32,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub dv_gen: u64,
    pub ndead: u32,
    pub patched: bool,
    pub global: bool,
    pub out: &'a0 mut bool,
}
pub fn sift_rs_preagg_record_reusable(
    SiftRsPreaggRecordReusableArgs {
        flags,
        src_dv_gen,
        src_ndead,
        has_dv,
        dv_settled,
        dv_gen,
        ndead,
        patched,
        global,
        out,
    }: SiftRsPreaggRecordReusableArgs<'_>,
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
#[derive(Debug)]
pub struct SiftRsPreaggPackedDvCheckArgs<'a0> {
    pub flags: u32,
    pub src_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub is_slice: bool,
    pub sec: *const u8,
    pub len: u64,
    pub ngranules: u32,
    pub rows: u64,
    pub verdict: &'a0 mut c_int,
}
pub unsafe fn sift_rs_preagg_packed_dv_check(
    SiftRsPreaggPackedDvCheckArgs {
        flags,
        src_gen,
        src_dv_gen,
        src_ndead,
        is_slice,
        sec,
        len,
        ngranules,
        rows,
        verdict,
    }: SiftRsPreaggPackedDvCheckArgs<'_>,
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
