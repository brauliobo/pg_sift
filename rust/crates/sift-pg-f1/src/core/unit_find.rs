#[cfg(feature = "host-pg")]
pub(crate) struct AddrIndex<'a> {
    keys: &'a [u64],
    blk0: u32,
    blk1: u32,
    first: &'a [u32],
}
#[cfg(feature = "host-pg")]
impl<'a> AddrIndex<'a> {
    pub(crate) fn build(
        keys: &'a [u64],
        cx: sift_pg_base::pg::McxtRef<'a>,
    ) -> Result<Option<Self>, sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        let Some((&lo, &hi)) = keys.first().zip(keys.last()) else { return Ok(None) };
        let blk0 = (lo >> 16) as u32;
        let blk1 = (hi >> 16) as u32;
        let span = u64::from(blk1) - u64::from(blk0) + 1;
        if span > 8 * keys.len() as u64 {
            return Ok(None);
        }
        let first = cx.alloc_zeroed_slice(span as usize + 1)?;
        sift_f1_store::unit_find::fill_addr_idx_first(keys, blk0, first);
        Ok(Some(Self { keys, blk0, blk1, first }))
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use keyed::{find_keyed_inner, sift_rs_cunit_find_addrs};
#[cfg(feature = "host-pg")]
mod keyed {
    use super::AddrIndex;
    use crate::core::SiftCUnitViewC;
    use crate::core::unit::{keyed_load_inner, keyed_page_offsets_inner, page_offsets_all_inner};
    use crate::core::unit_view::UnitView;
    use sift_f1_store::unit_find::{FIND_ROWS_BISECT, gallop_lower_bound, match_page_hits};
    use sift_host::SiftError;
    const FIND_DENSE_KEYS: u64 = 3;
    const FIND_PAGES_ONE_BY_ONE: u32 = 3;
    pub(crate) fn find_keyed_inner(
        view: &mut UnitView<'_>,
        keys: &[u64],
        rows: &mut [u32],
        at: &mut [u64],
    ) -> Result<u32, SiftError> {
        unsafe {
            keyed_load_inner(&mut view.raw)?;
            let vr = &view.raw;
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
                    page_offsets_all_inner(view)?;
                }
                let r0 = rowstart[p] as usize;
                let r1 = rowstart[p + 1] as usize;
                let ko = keyed_page_offsets_inner(view, p as u32)?;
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
        ir: &AddrIndex<'_>,
        rslice: &mut [u32],
        aslice: &mut [u64],
    ) -> Result<u32, SiftError> {
        unsafe {
            keyed_load_inner(vr)?;
            let npages = vr.npages as usize;
            if npages == 0 {
                return Ok(0);
            }
            let (blocks, rowstart, keys) =
                (crate::guard::opt_slice(vr.blocks, npages), crate::guard::opt_slice(vr.rowstart, npages + 1), ir.keys);
            let first = ir.first;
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
                    let view = UnitView::from_raw(vr);
                    decoded += 1;
                    if decoded == FIND_PAGES_ONE_BY_ONE {
                        page_offsets_all_inner(view)?;
                    }
                    let ko = keyed_page_offsets_inner(view, p as u32)?;
                    let r0 = rowstart[p] as usize;
                    let r1 = rowstart[p + 1] as usize;
                    found = match_page_hits(&keys[ks..ke], blk, &ko[..r1 - r0], r0, rslice, aslice, found);
                }
            }
            Ok(found as u32)
        }
    }
}
