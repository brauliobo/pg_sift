//! What the superunit block of a segment says about its units and leaves.
use crate::core::wide::SiftW128C;
use crate::core::{SIFT_COLZ_CONST, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::pagg::types::{SIFT_CAGG_SUMSQ_OVF, SIFT_SUPER_LEAF_OK, SiftCAggC, SiftCSuperLeafC};
use crate::seg::pagg_super::{
    SiftCSbSpanC, page_mask, seg_keyed, super_header, super_leaf_ok, super_pm_off, super_start,
};
use crate::seg::segment::Segment;
use crate::seg::{SuperUnits, seg_corrupt};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use core::ffi::c_int;
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
/// The superblocks that the units have rows of, in ascending order.
pub(crate) fn sb_spans(seg: Segment<'_>) -> Result<&[SiftCSbSpanC], SiftError> {
    if let Some(spans) = seg.state().spans.get() {
        return Ok(spans);
    }
    let keyed = seg_keyed(&seg);
    let mut r = Vec::with_capacity(seg.units().len());
    let sb_pages = SIFT_SB_PAGES as u32;
    for (u, unit) in seg.units().iter().enumerate() {
        r.push(if !keyed {
            SiftCSbSpanC { lo: unit.id, hi: unit.id }
        } else if let Some(mask) = page_mask(seg, u as u32)? {
            SiftCSbSpanC { lo: (mask[0] as u32) / sb_pages, hi: ((mask[0] >> 32) as u32) / sb_pages }
        } else {
            SiftCSbSpanC { lo: 0, hi: u32::MAX }
        });
    }
    if keyed {
        sift_host::sort::sort_unstable_by_key(&mut r[..], |x| x.lo);
    }
    let mut merged: Vec<SiftCSbSpanC> = Vec::with_capacity(r.len());
    for sp in r {
        if let Some(last) = merged.last_mut()
            && u64::from(sp.lo) <= u64::from(last.hi) + 1
        {
            if sp.hi > last.hi {
                last.hi = sp.hi;
            }
        } else {
            merged.push(sp);
        }
    }
    let spans = &*seg.memory().alloc_slice(&merged)?;
    seg.state().spans.set(Some(spans));
    Ok(spans)
}
fn leaf_damaged(def: &SiftColDef, l: &SiftCSuperLeafC) -> bool {
    (l.flags & !(SIFT_CAGG_SUMSQ_OVF | SIFT_SUPER_LEAF_OK)) != 0
        || (l.zflags & !SIFT_COLZ_CONST) != 0
        || if (l.flags & SIFT_SUPER_LEAF_OK) != 0 {
            l.nnull > l.nvals
                || (l.nnull < l.nvals && l.min > l.max)
                || ((l.flags & SIFT_CAGG_SUMSQ_OVF) != 0 && (l.sumsq_lo != 0 || l.sumsq_hi != 0))
                || (def.store == SIFT_COLS_STR
                    && (l.sum_lo != 0
                        || l.sum_hi != 0
                        || l.sumsq_lo != 0
                        || l.sumsq_hi != 0
                        || l.flags != SIFT_SUPER_LEAF_OK))
        } else {
            l.flags != 0 || l.zflags != 0 || l.nvals != 0 || l.nnull != 0 || l.sum_lo != 0 || l.sum_hi != 0
        }
}
/// The summaries of leaf `col` over the groups.
fn leaf_supers<'s>(seg: Segment<'s>, units: &SuperUnits<'_>, col: c_int) -> Result<&'s [SiftCSuperLeafC], SiftError> {
    let c = col as usize;
    if let Some(supers) = seg.state().leaf(c).supers {
        return Ok(supers);
    }
    let columns = seg.columns();
    let slot = columns[..c].iter().filter(|d| super_leaf_ok(d)).count() as u64;
    let supers = seg.memory().alloc_slice(&vec![SiftCSuperLeafC::default(); units.header.nsu as usize])?;
    let masks = u64::from(seg.nsb) * (SIFT_PAGEMASK_WORDS as u64) * 8;
    let off = super_pm_off(&units.header) + masks + slot * size_of_val(supers) as u64;
    seg.read(super_start(seg)? + off, supers)?;
    if let Some(i) = supers.iter().position(|l| leaf_damaged(&columns[c], l)) {
        return Err(seg_corrupt(format!("The summary of leaf {col} in superunit {i} is malformed.")));
    }
    let supers = &*supers;
    seg.state().change_leaf(c, |leaf| leaf.supers = Some(supers));
    Ok(supers)
}
/// The aggregates of leaf `col` over group `k`. None: they are not kept.
pub(crate) fn super_agg(seg: Segment<'_>, col: c_int, k: u32) -> Result<Option<SiftCAggC>, SiftError> {
    let def = &seg.columns()[col as usize];
    let Some(units) = super_header(seg)?.filter(|units| k < units.header.nsu && super_leaf_ok(def)) else {
        return Ok(None);
    };
    let r = &leaf_supers(seg, units, col)?[k as usize];
    if (r.flags & SIFT_SUPER_LEAF_OK) == 0 {
        return Ok(None);
    }
    Ok(Some(SiftCAggC {
        nvals: r.nvals,
        nnull: r.nnull,
        min: r.min,
        max: r.max,
        sum_f: 0.0,
        sum: SiftW128C { lo: r.sum_lo, hi: r.sum_hi as i64 },
        sumsq: SiftW128C { lo: r.sumsq_lo, hi: r.sumsq_hi as i64 },
        zflags: r.zflags,
        flags: r.flags & SIFT_CAGG_SUMSQ_OVF,
        has_sums: def.store == SIFT_COLS_INT,
    }))
}
