use core::ffi::c_int;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_agg_exec::inset::text_union_pick_arms;
use sift_host::SiftError;
/// C-ABI mirror of `SiftPageMatch` (`src/bm25/ffi.h`).
pub use sift_pg_base::abi::shared_types::CSiftPageMatch;
const _: () = {
    assert!(core::mem::size_of::<CSiftPageMatch>() == 208);
};
pub fn sift_rs_text_recheck_page(
    page: &mut CSiftPageMatch,
    mut recheck: impl FnMut(u32, u64) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    if !page.recheck {
        return Ok(());
    }
    for (w, (mask, sure)) in page.offmask.iter_mut().zip(page.sure).enumerate() {
        let mut bits = *mask & !sure;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            if !recheck(page.blk, w as u64 * 64 + u64::from(bit) + 1)? {
                *mask &= !(1u64 << bit);
            }
        }
    }
    Ok(())
}
pub fn sift_rs_text_union_pick(
    has: &[bool],
    pages: &[CSiftPageMatch],
    dst: &mut CSiftPageMatch,
    matched_indices: &mut [c_int],
) -> Option<usize> {
    let n = pages.len();
    let mut blks = [0u32; 32];
    let mut masks = [[0u64; SIFT_OFFMASK_WORDS]; 32];
    let picked = if n <= 32 {
        for (i, pm) in pages.iter().enumerate() {
            blks[i] = pm.blk;
            masks[i] = pm.offmask;
        }
        text_union_pick_arms(has, &blks[..n], &masks[..n], matched_indices)
    } else {
        let bv: Vec<u32> = pages.iter().map(|pm| pm.blk).collect();
        let mv: Vec<[u64; SIFT_OFFMASK_WORDS]> = pages.iter().map(|pm| pm.offmask).collect();
        text_union_pick_arms(has, &bv, &mv, matched_indices)
    };
    let (min_blk, nm, offmask) = picked?;
    dst.blk = min_blk;
    dst.offmask = offmask;
    Some(nm)
}
