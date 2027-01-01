use crate::abi::src::SiftColSourceC;
use crate::core::SIFT_PAGEMASK_WORDS;
use crate::core::unit_view::UnitView;

use crate::scan::unit::{col_blocks_allvisible_impl, col_hf_page_clear_impl, segments_current_impl};
use crate::scan::{
    COLO_TABLE, GExact, cseg_dead_fits, cseg_dirty_any_try, cseg_dirty_units_try, cseg_keyed, cseg_unit_sb, jitter,
    sb_pages, vis_has_heap,
};
use crate::seg::segment::Segment;
use core::ffi::c_int;

use sift_abi::col::SIFT_COLS_INT;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::RelFields;

/// The context of the exact rows of units.
unsafe fn gexact_cx_impl(src: &mut SiftColSourceC) -> Result<McxtRef<'_>, SiftError> {
    if src.gxcx.is_null() {
        src.gxcx = crate::common::allocset_create(unsafe { src.mcxt.as_ref() }, c"sift col unit exactness")?.into_raw();
    }
    // SAFETY: the context lives as long as the source.
    Ok(unsafe { sift_pg_base::pg::context(src.gxcx) })
}
unsafe fn gorder_clean_impl(src: &mut SiftColSourceC, seg: Segment<'_>) -> Result<bool, SiftError> {
    unsafe {
        let nsb = seg.nsb;
        if cseg_keyed(&seg) || nsb == 0 || !segments_current_impl(src)? {
            return Ok(false);
        }
        jitter();
        if cseg_dirty_any_try(seg, 0, nsb)? {
            return Ok(false);
        }
        let nblocks = u64::from(src.heap().blocks()?);
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        let sp = u64::from(sb_pages());
        for u in 0..nsb {
            let sb = cseg_unit_sb(seg, u);
            let first = u64::from(sb) * sp;
            if first >= nblocks {
                return Ok(false);
            }
            let pages = sp.min(nblocks - first);
            src.visible_mask(sb, &mut av)?;
            for p in (0..pages).step_by(64) {
                let need = u64::MAX >> (64 - (pages - p).min(64));
                if av[(p / 64) as usize] & need != need {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
/// Whether every row of source `i` is visible and exact.
pub(crate) unsafe fn sift_rs_col_gorder_clean(src: &mut SiftColSourceC, i: c_int) -> Result<bool, SiftError> {
    unsafe {
        if i >= src.cursors.len() as c_int || (src.flags & COLO_TABLE) != 0 {
            return Ok(false);
        }
        let i = i as usize;
        if let Some(clean) = src.cursors[i].gclean {
            return Ok(clean);
        }
        let seg = Segment::from_ref(src.cursors[i].segment.as_ref());
        let clean = gorder_clean_impl(src, seg)?;
        src.cursors[i].gclean = Some(clean);
        Ok(clean)
    }
}
/// Whether the row `tid` of source `i` is visible and exact: 1 yes, 0 not known, -1 dead, -2 not known at all.
pub(crate) unsafe fn sift_rs_col_gorder_exact(
    src: &mut SiftColSourceC,
    i: c_int,
    tid: u64,
) -> Result<c_int, SiftError> {
    unsafe {
        if i >= src.cursors.len() as c_int || (src.flags & COLO_TABLE) != 0 {
            return Ok(-2);
        }
        if sift_rs_col_gorder_clean(src, i)? {
            return Ok(1);
        }
        let i = i as usize;
        let seg = Segment::from_ref(src.cursors[i].segment.as_ref());
        let nsb = seg.nsb;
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
        let uidx = u as usize;
        if src.cursors[i].gexact.is_empty() {
            src.cursors[i].gexact.resize(if keyed { 1 } else { nsb as usize }, GExact::default());
        }
        if matches!(src.cursors[i].gexact[uidx], GExact::Unchecked) {
            let mut ok = true;
            let mut exact = GExact::Unknown;
            let mut av = [0; SIFT_PAGEMASK_WORDS];
            if !keyed {
                src.visible_mask(sb, &mut av)?;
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
                if ok {
                    exact = GExact::Known { dead: core::ptr::NonNull::from(dead), av };
                }
            }
            src.cursors[i].gexact[uidx] = exact;
        }
        let GExact::Known { dead, mut av } = src.cursors[i].gexact[uidx] else { return Ok(-2) };
        if dead.as_ref().binary_search(&tid).is_ok() {
            return Ok(-1);
        }
        let pg = if keyed {
            if !vis_has_heap(src) {
                return Ok(-2);
            }
            col_blocks_allvisible_impl(src, Some(seg), core::slice::from_ref(&blk), &mut av[..1])?;
            0u32
        } else {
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
fn unit_values(
    seg: Segment<'_>,
    u: u32,
    col: c_int,
    keys: &[u64],
    val: &mut [i64],
    state: &mut [u8],
) -> Result<bool, SiftError> {
    if (seg.schema().cols()[col as usize]).store != SIFT_COLS_INT {
        return Ok(false);
    }
    let Some(v) = UnitView::open_segment(seg, u)? else { return Ok(false) };
    if v.keyed() {
        return Ok(false);
    }
    let m = keys.len();
    let mut rows = vec![0u32; m];
    let sb = ((keys[0] >> 16) as u32) / sb_pages();
    if v.find_rows(sb, keys, &mut rows) != m as u32 {
        return Ok(false);
    }
    v.fill(seg, u, col as usize)?;
    sift_f1_store::gorder::unit_values(&crate::c::CAbiHost, v.chunk(col as usize)?, v.nrows(), &rows, val, state)
}
/// Reads the values of `col` of rows named by their source and address into `val`; `state` is 1 where it was read, 2
/// for NULL and 0 where the scan has to read the row itself.
pub(crate) fn sift_rs_col_gorder_values(
    src: &SiftColSourceC,
    col: c_int,
    seg_of: &[c_int],
    tid: &[u64],
    val: &mut [i64],
    state: &mut [u8],
) -> Result<(), SiftError> {
    let n = seg_of.len();
    state[..n].fill(0);
    let mut pairs: Vec<ValPair> =
        seg_of.iter().zip(tid).enumerate().map(|(at, (&seg, &tid))| ValPair { seg, tid, at: at as u32 }).collect();
    sift_host::sort::sort_unstable(&mut pairs);
    let (mut uv, mut us) = (vec![0i64; n], vec![0u8; n]);
    let is_table = (src.flags & COLO_TABLE) != 0;
    let sb_of = |p: &ValPair| ((p.tid >> 16) as u32) / sb_pages();
    for run in pairs.chunk_by(|a, b| a.seg == b.seg && sb_of(a) == sb_of(b)) {
        let j = run[0].seg % src.gper;
        if j >= src.cursors.len() as c_int || is_table {
            continue;
        }
        let seg = src.cursors[j as usize].segment();
        if cseg_keyed(&seg) {
            continue;
        }
        let u = crate::seg::core::unit_of_sb(seg, sb_of(&run[0]));
        let keys: Vec<u64> = run.iter().map(|p| p.tid).collect();
        if u < seg.nsb && unit_values(seg, u, col, &keys, &mut uv, &mut us)? {
            for (k, p) in run.iter().enumerate() {
                val[p.at as usize] = uv[k];
                state[p.at as usize] = us[k];
            }
        }
    }
    Ok(())
}
