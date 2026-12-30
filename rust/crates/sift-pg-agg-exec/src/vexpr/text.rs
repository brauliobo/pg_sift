use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::inset::{search_key_first, text_bridge_cost, text_union_pick_arms};
/// C-ABI mirror of `SiftPageMatch` (`src/bm25/ffi.h`).
pub use sift_pg_base::abi::shared_types::CSiftPageMatch;
const _: () = {
    assert!(core::mem::size_of::<CSiftPageMatch>() == 208);
};
pub unsafe fn sift_rs_agg_text_cost_calc(
    tuples: f64,
    granule_rows: f64,
    sel: f64,
    dict_cost: f64,
    cpu_op_cost: f64,
    touch_out: *mut f64,
) -> f64 {
    let (cost, touch) = text_bridge_cost(tuples, granule_rows, sel, dict_cost, cpu_op_cost);
    unsafe { sift_pg_base::guard::write_opt(touch_out, touch) };
    cost
}
pub fn sift_rs_agg_search_key_first_cmp(tuples: f64, sel: f64, postings: f64) -> bool {
    search_key_first(tuples, sel, postings)
}
pub unsafe fn sift_rs_text_recheck_page(
    pm: *mut CSiftPageMatch,
    recheck_ctx: *mut c_void,
    recheck_fn: unsafe fn(*mut c_void, u32, c_int, *mut bool, *mut SiftErrBuf) -> SiftStatus,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let page = &mut *pm;
                if !page.recheck {
                    return Ok(());
                }
                let blk = page.blk;
                for w in 0..SIFT_OFFMASK_WORDS {
                    let mut bits = page.offmask[w] & !page.sure[w];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let mut matched = false;
                        crate::guard::call_host(|eb| {
                            recheck_fn(
                                recheck_ctx,
                                blk,
                                (w * 64 + bit + 1) as i32,
                                &mut matched,
                                eb,
                            )
                        })?;
                        if !matched {
                            page.offmask[w] &= !(1u64 << bit);
                        }
                    }
                }
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_text_union_pick(
    narms: c_int,
    has: *const bool,
    pms: *const CSiftPageMatch,
    out_page: *mut CSiftPageMatch,
    matched_indices: &mut [c_int],
    nmatched_out: &mut c_int,
) -> bool {
    let n = narms.max(0) as usize;
    if n == 0 || has.is_null() || pms.is_null() || out_page.is_null() {
        return false;
    }
    let (has_s, pms_s, dst, idx_s, n_out) = unsafe {
        (
            crate::guard::opt_slice(has, n),
            crate::guard::opt_slice(pms, n),
            &mut *out_page,
            matched_indices,
            &mut *nmatched_out,
        )
    };
    let mut blks = [0u32; 32];
    let mut masks = [[0u64; SIFT_OFFMASK_WORDS]; 32];
    let picked = if n <= 32 {
        for (i, pm) in pms_s.iter().enumerate() {
            blks[i] = pm.blk;
            masks[i] = pm.offmask;
        }
        text_union_pick_arms(has_s, &blks[..n], &masks[..n], &mut dst.offmask, idx_s)
    } else {
        let bv: Vec<u32> = pms_s.iter().map(|pm| pm.blk).collect();
        let mv: Vec<[u64; SIFT_OFFMASK_WORDS]> = pms_s.iter().map(|pm| pm.offmask).collect();
        text_union_pick_arms(has_s, &bv, &mv, &mut dst.offmask, idx_s)
    };
    let Some((min_blk, nm)) = picked else {
        return false;
    };
    dst.blk = min_blk;
    *n_out = nm as i32;
    true
}
