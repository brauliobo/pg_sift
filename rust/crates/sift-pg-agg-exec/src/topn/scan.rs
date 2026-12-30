use crate::abi::pg_leaves::c_try;
use crate::abi::win_topn::CSiftTopNWinRow;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::tourn::{sift_tourn_offer, sift_tourn_theta};
use core::ffi::{c_int, c_void};
use sift_abi::pg::FLOAT8OID;
use sift_agg_exec::topn_scan::{TopnColData, TopnColView, VEC_I32, scan_table_batch};
use sift_host::SiftError;
pub unsafe fn scan_batch(
    n: u32,
    mask: *const u64,
    tags: &[u64],
    nkeys: c_int,
    key_vecs: &[*const CSiftVec],
    key_typids: &[u32],
    desc0: bool,
    nulls_first0: bool,
    allow_tie: bool,
    tournament: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n as usize;
        let nku = nkeys.max(0) as usize;
        if nu == 0 || nku == 0 {
            return Ok(());
        }
        let nwords = nu.div_ceil(64);
        let (mask_s, tag_s, kv_ptrs, ktyps) = (
            (!mask.is_null()).then(|| crate::guard::opt_slice(mask, nwords)),
            tags,
            key_vecs,
            key_typids,
        );
        let mut cols: Vec<TopnColView<'_>> = Vec::with_capacity(nku);
        for k in 0..nku {
            let v = &*kv_ptrs[k];
            let valid = (!v.valid.is_null()).then(|| crate::guard::opt_slice(v.valid, nwords));
            let data = if ktyps[k] == FLOAT8OID {
                TopnColData::F64({
                    let ptr: *const f64 = v.data.cast();
                    crate::guard::opt_slice(ptr, nu)
                })
            } else if v.r#type == VEC_I32 {
                TopnColData::I32({
                    let ptr: *const i32 = v.data.cast();
                    crate::guard::opt_slice(ptr, nu)
                })
            } else {
                TopnColData::I64({
                    let ptr: *const i64 = v.data.cast();
                    crate::guard::opt_slice(ptr, nu)
                })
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
