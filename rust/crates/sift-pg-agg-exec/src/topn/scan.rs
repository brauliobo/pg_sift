use crate::abi::pg_leaves::c_try;
use crate::abi::win_topn::CSiftTopNWinRow;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::tourn::{sift_tourn_offer, sift_tourn_theta};
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::pg::FLOAT8OID;
use sift_agg_exec::topn_scan::{TopnColData, TopnColView, VEC_I32, scan_table_batch};
use sift_host::SiftError;
#[derive(Debug)]
pub struct ScanBatchArgs<'a0, 'a1, 'a2> {
    pub n: u32,
    pub mask: *const u64,
    pub tags: &'a0 [u64],
    pub nkeys: c_int,
    pub key_vecs: &'a1 [*const CSiftVec],
    pub key_typids: &'a2 [u32],
    pub desc0: bool,
    pub nulls_first0: bool,
    pub allow_tie: bool,
    pub tournament: *mut c_void,
}
pub unsafe fn scan_batch(
    ScanBatchArgs {
        n,
        mask,
        tags,
        nkeys,
        key_vecs,
        key_typids,
        desc0,
        nulls_first0,
        allow_tie,
        tournament,
    }: ScanBatchArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n as usize;
        let nku = nkeys.max(0) as usize;
        if nu == 0 || nku == 0 {
            return Ok(());
        }
        let nwords = nu.div_ceil(64);
        let (mask_s, tag_s, kv_ptrs, ktyps) = (
            (!mask.is_null()).then(|| slice::from_raw_parts(mask, nwords)),
            tags,
            key_vecs,
            key_typids,
        );
        let mut cols: Vec<TopnColView<'_>> = Vec::with_capacity(nku);
        for k in 0..nku {
            let v = &*kv_ptrs[k];
            let valid = (!v.valid.is_null()).then(|| slice::from_raw_parts(v.valid, nwords));
            let data = if ktyps[k] == FLOAT8OID {
                TopnColData::F64(slice::from_raw_parts(v.data.cast::<f64>(), nu))
            } else if v.r#type == VEC_I32 {
                TopnColData::I32(slice::from_raw_parts(v.data.cast::<i32>(), nu))
            } else {
                TopnColData::I64(slice::from_raw_parts(v.data.cast::<i64>(), nu))
            };
            cols.push(TopnColView {
                all_valid: v.all_valid,
                valid,
                data,
            });
        }
        let theta = || {
            let (mut value, mut null) = (0, false);
            let available = sift_tourn_theta(tournament.cast(), &mut value, &mut null);
            (available, value, null)
        };
        let (has_th, th_val, th_null) = theta();
        scan_table_batch(
            nu,
            mask_s,
            tag_s,
            &cols,
            desc0,
            nulls_first0,
            allow_tie,
            has_th,
            th_val,
            th_null,
            |tid, keys, nulls| {
                let mut row = CSiftTopNWinRow {
                    tid,
                    nulls,
                    ..Default::default()
                };
                row.key[..nku].copy_from_slice(&keys[..nku]);
                c_try(|| sift_tourn_offer(tournament.cast(), (&raw const row).cast()))
            },
            theta,
        )
    }
}
