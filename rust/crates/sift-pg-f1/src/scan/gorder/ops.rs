use crate::abi::src::SiftColSourceC;
use crate::consts::SIFT_COL_PAD;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCUnitViewC};
use crate::scan::source::seg_nsb;
use crate::scan::unit::{col_blocks_allvisible_impl, col_hf_page_clear_impl, segments_current_impl};
use crate::scan::{
    COLO_TABLE, ColCursorC, GExactC, cseg_dead_fits, cseg_dirty_any_try, cseg_dirty_units_try, cseg_keyed,
    cseg_unit_sb, cseg_unit_view_try, jitter, sb_pages, vis_has_heap, vis_sb_mask_try,
};
use crate::seg::segment::Segment;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
/// The context of the exact rows of units.
unsafe fn gexact_cx_impl(src: &mut SiftColSourceC) -> Result<McxtRef<'static>, SiftError> {
    if src.gxcx.is_null() {
        src.gxcx = crate::common::allocset_create(unsafe { src.mcxt.as_ref() }, c"sift col unit exactness")?;
    }
    // SAFETY: the context lives as long as the source.
    Ok(unsafe { sift_pg_base::pg::context(src.gxcx) })
}
unsafe fn gorder_clean_impl(src: &mut SiftColSourceC, c: &ColCursorC) -> Result<bool, SiftError> {
    unsafe {
        let seg = Segment::from_ref(&*c.seg);
        let nsb = seg_nsb(&seg);
        if cseg_keyed(&seg) || nsb == 0 || !segments_current_impl(src)? {
            return Ok(false);
        }
        jitter();
        let dirty = cseg_dirty_any_try(seg, 0, nsb)?;
        if dirty {
            return Ok(false);
        }
        let mut clean = true;
        let nblocks = src.heap().blocks()?;
        let vis = &src.visibility;
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        let sp = sb_pages() as u64;
        for u in 0..nsb {
            if !clean {
                break;
            }
            let sb = cseg_unit_sb(seg, u);
            let first = sb as u64 * sp;
            if first >= nblocks as u64 {
                return Ok(false);
            }
            let pages = sp.min(nblocks as u64 - first);
            vis_sb_mask_try(vis, sb, &mut av)?;
            for p in (0..pages).step_by(64) {
                let rem = pages - p;
                let need = if rem >= 64 { u64::MAX } else { (1u64 << rem) - 1 };
                if (av[(p / 64) as usize] & need) != need {
                    clean = false;
                }
            }
        }
        Ok(clean)
    }
}
/// Whether every row of source `i` is visible and exact.
pub(crate) unsafe fn sift_rs_col_gorder_clean(src: &mut SiftColSourceC, i: c_int) -> Result<bool, SiftError> {
    unsafe {
        if i >= src.nseg || (src.flags & COLO_TABLE) != 0 {
            return Ok(false);
        }
        let c = src.seg.add(i as usize);
        if (*c).gclean == 0 {
            (*c).gclean = if gorder_clean_impl(src, &*c)? { 1 } else { 2 };
        }
        Ok((*c).gclean == 1)
    }
}
/// Whether the row `tid` of source `i` is visible and exact: 1 yes, 0 not known, -1 dead, -2 not known at all.
pub(crate) unsafe fn sift_rs_col_gorder_exact(
    src: &mut SiftColSourceC,
    i: c_int,
    tid: u64,
) -> Result<c_int, SiftError> {
    unsafe {
        if i >= src.nseg || (src.flags & COLO_TABLE) != 0 {
            return Ok(-2);
        }
        let c = src.seg.add(i as usize);
        if (*c).gclean == 0 {
            (*c).gclean = if gorder_clean_impl(src, &*c)? { 1 } else { 2 };
        }
        if (*c).gclean == 1 {
            return Ok(1);
        }
        let seg = Segment::from_ref(&*(*c).seg);
        let nsb = seg_nsb(&seg);
        let keyed = cseg_keyed(&seg);
        let blk = (tid >> 16) as u32;
        let sb = blk / sb_pages();
        let u = if !keyed {
            let mut guess = if nsb > 0 { sb.wrapping_sub(cseg_unit_sb(seg, 0)) } else { 0 };
            if guess >= nsb || cseg_unit_sb(seg, guess) != sb {
                guess = crate::seg::core::unit_of_sb(seg, sb);
            }
            if guess >= nsb {
                return Ok(-2);
            }
            guess
        } else {
            0
        };
        if (*c).gexact.is_null() {
            let gxcx = gexact_cx_impl(src)?;
            (*c).gexact = sift_pg_base::pg::mem::alloc_typed_in::<GExactC>(
                gxcx.as_ptr(),
                if keyed { 1 } else { nsb as usize },
                true,
            )?;
        }
        let x = (*c).gexact.add(u as usize);
        if (*x).state == 0 {
            let mut ok = true;
            (*x).state = 2;
            if !keyed {
                let vis = &src.visibility;
                vis_sb_mask_try(vis, sb, &mut (*x).av)?;
            }
            if segments_current_impl(src)? {
                jitter();
                let gxcx = gexact_cx_impl(src)?;
                let mut rows = crate::seg::dead::SegmentDeadRows::new(gxcx);
                if !keyed {
                    ok = crate::seg::seg_checked(seg, |seg| rows.add_unit(seg, u))?;
                } else if !cseg_dead_fits(seg) {
                    ok = false;
                } else {
                    let mut dirty = vec![0u64; (nsb as usize).div_ceil(64)];
                    cseg_dirty_units_try(seg, &mut dirty)?;
                    for k in 0..nsb {
                        if !ok {
                            break;
                        }
                        if sift_abi::bits::bit_test(&dirty, k as usize) {
                            ok = crate::seg::seg_checked(seg, |seg| rows.add_unit(seg, k))?;
                        }
                    }
                }
                let dead = rows.finish();
                if keyed {
                    dead.sort_unstable();
                }
                (*x).ndead = dead.len() as u32;
                (*x).dead = if dead.is_empty() { ptr::null_mut() } else { dead.as_mut_ptr() };
                if ok {
                    (*x).state = 1;
                }
            }
        }
        if (*x).state != 1 {
            return Ok(-2);
        }
        if (*x).ndead > 0 && crate::guard::opt_slice((*x).dead, (*x).ndead as usize).binary_search(&tid).is_ok() {
            return Ok(-1);
        }
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        let pg = if keyed {
            if !vis_has_heap(src) {
                return Ok(-2);
            }
            col_blocks_allvisible_impl(src, Some(seg), core::slice::from_ref(&blk), &mut av[..1])?;
            0u32
        } else {
            av = (*x).av;
            let p = blk - sb * sb_pages();
            if ((av[(p / 64) as usize] >> (p % 64)) & 1) == 0 && col_hf_page_clear_impl(src, Some(seg), blk)? {
                return Ok(1);
            }
            p
        };
        Ok(if ((av[(pg / 64) as usize] >> (pg % 64)) & 1) != 0 { 1 } else { 0 })
    }
}
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct ValPair {
    seg: c_int,
    tid: u64,
    at: u32,
}
unsafe fn unit_values(
    seg: Segment<'_>,
    u: u32,
    col: c_int,
    keys: &[u64],
    val: &mut [i64],
    state: &mut [u8],
) -> Result<bool, SiftError> {
    unsafe {
        if (seg.schema().cols()[col as usize]).store != SIFT_COLS_INT {
            return Ok(false);
        }
        let mut v = <SiftCUnitViewC as FromZeros>::new_zeroed();
        if !cseg_unit_view_try(seg, u, &mut v)? || v.keyed {
            return Ok(false);
        }
        let m = keys.len();
        let mut rows = vec![0u32; m.max(1)];
        let sb = ((keys[0] >> 16) as u32) / sb_pages();
        if crate::core::unit_read::sift_cunit_find_rows(&v, sb, keys, m as u32, &mut rows[..m]) != m as u32 {
            return Ok(false);
        }
        super::super::ggroups_gfree::fill_unit_chunk_if_present(seg, u, &v, col)?;
        if let Some(c) = crate::core::unit_read::unit_chunk(&v, col as usize)? {
            if c.n != v.nrows {
                return Ok(false);
            }
            c.keys_at(&crate::c::CAbiHost, &rows[..m], &mut val[..m])?;
            for (state, &r) in state.iter_mut().zip(&rows[..m]) {
                *state = if c.ovf.get(r) {
                    0
                } else if c.nulls.get(r) {
                    2
                } else {
                    1
                };
            }
        }
        Ok(true)
    }
}
/// Reads the values of `col` of rows named by their source and address into `val`; `state` is 1 where it was read, 2
/// for NULL and 0 where the scan has to read the row itself.
pub(crate) unsafe fn sift_rs_col_gorder_values(
    src: &mut SiftColSourceC,
    col: c_int,
    seg_of: &[c_int],
    tid: &[u64],
    val: &mut [i64],
    state: &mut [u8],
) -> Result<(), SiftError> {
    unsafe {
        let n = seg_of.len();
        state[..n].fill(0);
        let mut pairs: Vec<ValPair> =
            seg_of.iter().zip(tid).enumerate().map(|(at, (&seg, &tid))| ValPair { seg, tid, at: at as u32 }).collect();
        sift_host::sort::sort_unstable(&mut pairs);
        let (mut uv, mut us) = (vec![0i64; n + SIFT_COL_PAD / 8], vec![0u8; n]);
        let is_table = (src.flags & COLO_TABLE) != 0;
        let sb_of = |p: &ValPair| ((p.tid >> 16) as u32) / sb_pages();
        for run in pairs.chunk_by(|a, b| a.seg == b.seg && sb_of(a) == sb_of(b)) {
            let j = run[0].seg % src.gper;
            if j >= src.nseg || is_table {
                continue;
            }
            let seg = Segment::from_ref(&*(*src.seg.add(j as usize)).seg);
            if cseg_keyed(&seg) {
                continue;
            }
            let u = crate::seg::core::unit_of_sb(seg, sb_of(&run[0]));
            let keys: Vec<u64> = run.iter().map(|p| p.tid).collect();
            if u < seg_nsb(&seg) && unit_values(seg, u, col, &keys, &mut uv, &mut us)? {
                for (k, p) in run.iter().enumerate() {
                    val[p.at as usize] = uv[k];
                    state[p.at as usize] = us[k];
                }
            }
        }
        Ok(())
    }
}
