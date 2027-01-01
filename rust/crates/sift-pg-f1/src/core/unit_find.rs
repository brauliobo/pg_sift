use crate::core::SiftAddrIdxC;
use crate::table::host_helpers::host_alloc;
use core::mem::size_of;
use core::ptr;
use sift_f1_store::unit_find::fill_addr_idx_first;
const SIFT_ADDR_IDX_SPAN: u64 = 8;
pub unsafe extern "C" fn sift_addr_idx_make(keys: *const u64, n: u32) -> *mut SiftAddrIdxC {
    unsafe {
        if n == 0 || keys.is_null() {
            return ptr::null_mut();
        }
        let kslice = crate::guard::opt_slice(keys, n as usize);
        let blk0 = (kslice[0] >> 16) as u32;
        let blk1 = (kslice[kslice.len() - 1] >> 16) as u32;
        let span = u64::from(blk1) - u64::from(blk0) + 1;
        if span > SIFT_ADDR_IDX_SPAN * u64::from(n) {
            return ptr::null_mut();
        }
        let x = host_alloc(ptr::null_mut(), size_of::<SiftAddrIdxC>(), 8, false).cast::<SiftAddrIdxC>();
        if x.is_null() {
            return ptr::null_mut();
        }
        let first_ptr = host_alloc(ptr::null_mut(), ((span as usize) + 1) * size_of::<u32>(), 4, false).cast::<u32>();
        if first_ptr.is_null() {
            return ptr::null_mut();
        }
        let first = crate::guard::opt_slice_mut(first_ptr, (span as usize) + 1);
        fill_addr_idx_first(kslice, blk0, first);
        *x = SiftAddrIdxC { keys, n, blk0, blk1, first: first_ptr };
        x
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use keyed::{find_keyed_inner, sift_rs_cunit_find_addrs};
#[cfg(feature = "host-pg")]
mod keyed {
    use super::SiftAddrIdxC;
    use crate::core::SiftCUnitViewC;
    use crate::core::unit::{keyed_load_inner, keyed_page_offsets_inner, page_offsets_all_inner};
    use sift_f1_store::unit_find::{FIND_ROWS_BISECT, gallop_lower_bound, match_page_hits};
    use sift_host::SiftError;
    const FIND_DENSE_KEYS: u64 = 3;
    const FIND_PAGES_ONE_BY_ONE: u32 = 3;
    pub(crate) unsafe fn find_keyed_inner(
        v: &mut SiftCUnitViewC,
        keys: &[u64],
        rows: &mut [u32],
        at: &mut [u64],
    ) -> Result<u32, SiftError> {
        unsafe {
            keyed_load_inner(v)?;
            let vr = &*v;
            let npages = vr.npages as usize;
            if npages == 0 || keys.is_empty() {
                return Ok(0);
            }
            let (blocks, rowstart) =
                (crate::guard::opt_slice(vr.blocks, npages), crate::guard::opt_slice(vr.rowstart, npages + 1));
            let dense = (keys.len() as u64) >= FIND_DENSE_KEYS * (u64::from(vr.kblk1) - u64::from(vr.kblk0) + 1);
            let (mut p, mut k, mut found, mut decoded) = (0usize, 0usize, 0usize, 0u32);
            loop {
                if k >= keys.len() || p >= npages {
                    break;
                }
                let blk = (keys[k] >> 16) as u32;
                if blocks[p] < blk {
                    p = gallop_lower_bound(blocks, p + 1, blk);
                    continue;
                }
                if blocks[p] > blk {
                    k = gallop_lower_bound(keys, k + 1, u64::from(blocks[p]) << 16);
                    continue;
                }
                decoded += 1;
                if decoded == FIND_PAGES_ONE_BY_ONE {
                    page_offsets_all_inner(v)?;
                }
                let r0 = rowstart[p] as usize;
                let r1 = rowstart[p + 1] as usize;
                let ko = keyed_page_offsets_inner(v, p as u32)?;
                if dense
                    && k + (r1 - r0) * FIND_ROWS_BISECT < keys.len()
                    && ((keys[k + (r1 - r0) * FIND_ROWS_BISECT] >> 16) as u32) == blk
                {
                    let kend = gallop_lower_bound(keys, k + (r1 - r0) * FIND_ROWS_BISECT, (u64::from(blk) + 1) << 16);
                    found = match_page_hits(&keys[k..kend], blk, &ko[..r1 - r0], r0, rows, at, found);
                    k = kend;
                } else {
                    let mut r = r0;
                    for &key in &keys[k..] {
                        if ((key >> 16) as u32) != blk {
                            break;
                        }
                        let off = (key & 0xFFFF) as u16;
                        r += ko[r - r0..r1 - r0].iter().take_while(|&&o| o < off).count();
                        if r < r1 && ko[r - r0] == off {
                            rows[found] = r as u32;
                            at[found] = key;
                            found += 1;
                        }
                        k += 1;
                    }
                }
                p += 1;
            }
            Ok(found as u32)
        }
    }
    pub(crate) unsafe fn sift_rs_cunit_find_addrs(
        vr: &mut SiftCUnitViewC,
        ir: &SiftAddrIdxC,
        rslice: &mut [u32],
        aslice: &mut [u64],
    ) -> Result<u32, SiftError> {
        unsafe {
            if ir.n == 0 || ir.keys.is_null() || ir.first.is_null() {
                return Ok(0);
            }
            keyed_load_inner(vr)?;
            let npages = vr.npages as usize;
            if npages == 0 {
                return Ok(0);
            }
            let (blocks, rowstart, keys) = (
                crate::guard::opt_slice(vr.blocks, npages),
                crate::guard::opt_slice(vr.rowstart, npages + 1),
                crate::guard::opt_slice(ir.keys, ir.n as usize),
            );
            let span = (u64::from(ir.blk1) - u64::from(ir.blk0) + 1) as usize;
            let first = crate::guard::opt_slice(ir.first, span + 1);
            let (mut found, mut decoded) = (0usize, 0u32);
            let p0 = gallop_lower_bound(blocks, 0, ir.blk0);
            for (p, &blk) in blocks[p0..npages]
                .iter()
                .enumerate()
                .map(|(off, b)| (p0 + off, b))
                .take_while(|&(_, &blk)| blk <= ir.blk1)
            {
                let bi = (blk - ir.blk0) as usize;
                let ks = first[bi] as usize;
                let ke = first[bi + 1] as usize;
                if ks != ke {
                    decoded += 1;
                    if decoded == FIND_PAGES_ONE_BY_ONE {
                        page_offsets_all_inner(vr)?;
                    }
                    let ko = keyed_page_offsets_inner(vr, p as u32)?;
                    let r0 = rowstart[p] as usize;
                    let r1 = rowstart[p + 1] as usize;
                    found = match_page_hits(&keys[ks..ke], blk, &ko[..r1 - r0], r0, rslice, aslice, found);
                }
            }
            Ok(found as u32)
        }
    }
}
