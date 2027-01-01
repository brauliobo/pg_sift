use crate::abi::src::SiftColSourceC;
use crate::common::allocset_create;
use crate::consts::SIFT_COL_DICT_MAX_ENTRY;
use crate::scan::ggroups_gfree::gord_mem_load_impl;
use crate::scan::gmem::{gord_mem_impl, gord_mem_rows_impl, order_batches};
use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    COLO_TABLE, ColCursor, GOrdPairC, SIFT_COLO_NOWBUF, SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, SiftCGOrdCutsC,
    SiftCGOrdWantC, collate_is_c, cseg_gorder_collation, cseg_gorder_group, cseg_gorder_grouped_by, cseg_gorder_has,
    cseg_gorder_slot,
};
use crate::seg::gorder::{core_exports, scan};
use crate::seg::seg_checked;
use core::ffi::c_int;
pub(crate) use mem::{ColGOrdMemC, MemKey, ctx_slice};
use mem::{GOrdTextC, MemText, Str, gord_prefix};
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgVec};
pub(crate) use source::OrdSource;
use source::slot_of;
/// Orders the buffered rows of a text leaf by its strings, or returns None when a row cannot be ordered.
pub(super) unsafe fn gord_mem_text_impl(
    src: &SiftColSourceC,
    leaf: c_int,
    collid: u32,
    cx: McxtRef<'static>,
) -> Result<Option<super::gmem::BuiltOrder>, SiftError> {
    // SAFETY: a lookup of the collation.
    let bytes = collate_is_c(collid);
    // SAFETY: the source holds its buffered rows and the dictionaries of their strings.
    unsafe {
        let n = gord_mem_rows_impl(src) as usize;
        let mut ent = PgVec::with_capacity_in(cx, n + 1)?;
        let mut nulls = PgVec::new_in(cx);
        for bv in order_batches(src) {
            let col_v = &bv.cols()[leaf as usize];
            let dict =
                bv.dicts.get(leaf as usize).and_then(|p| p.as_ref()).map(|d| crate::seg::dict::parsed_dictionary(d));
            for (r_idx, &kr) in bv.tids().iter().enumerate() {
                let r = r_idx as u32;
                if bv.dead(r) {
                    continue;
                }
                if col_v.ovf.get(r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    return Ok(None);
                }
                if col_v.nulls.get(r) {
                    nulls.push(kr)?;
                    continue;
                }
                let code = bv.column_keys(leaf as usize)[r_idx] as u32;
                let s = dict
                    .as_ref()
                    .ok_or_else(|| SiftError::invariant("text order without a dictionary"))?
                    .entry(code)?;
                if s.len() > SIFT_COL_DICT_MAX_ENTRY as usize {
                    return Ok(None);
                }
                ent.push(GOrdTextC { s: Str::from_dictionary(s), tid: kr })?;
            }
        }
        let first = ent.first().map_or(Str::from_dictionary(&[]), |e| e.s);
        let mut plen = if bytes { first.bytes().len() } else { 0 };
        for e in ent.iter() {
            let shared = e.s.bytes().iter().zip(first.bytes()).take(plen).take_while(|(a, b)| a == b);
            plen = shared.count();
        }
        let mut pairs = PgVec::with_capacity_in(cx, ent.len())?;
        for (i, e) in ent.iter().enumerate() {
            let key = if bytes { gord_prefix(&e.s.bytes()[plen..]) } else { 0 };
            pairs.push(GOrdPairC { key, tid: i as u64 })?;
        }
        nulls.sort_unstable();
        let strs = ctx_slice(cx, ent.len() + 1, first)?;
        let text = MemText { ent: ent.into_slice()?, strs, bytes, plen, pre: first };
        let of = MemKey { leaf, gleaf: -1, gval: 0 };
        ColGOrdMemC::build(cx, of, &pairs, nulls.iter().copied(), Some((text, collid))).map(Some)
    }
}
/// The context of the orders of buffered rows.
pub(crate) unsafe fn gorder_cx_impl(src: &mut SiftColSourceC) -> Result<McxtRef<'static>, SiftError> {
    if src.gcx.is_null() {
        src.gcx = allocset_create(unsafe { src.mcxt.as_ref() }, c"sift col global order")?.into_raw();
    }
    // SAFETY: the context lives until the source closes or rescans, which drops what was made in it.
    Ok(unsafe { sift_pg_base::pg::context(src.gcx) })
}
fn gorder_view(cur: &mut ColCursor, col: c_int, want: Option<&SiftCGOrdWantC>) -> Result<bool, SiftError> {
    let ends = seg_checked(cur.segment(), |seg| core_exports::gorder_ends(seg, col))?;
    cur.gends = ends.is_some();
    let Some((entries, values, head, vtotal)) = ends else { return Ok(true) };
    let Some(want) = want.filter(|w| w.rows <= head.max(values - head)) else { return Ok(false) };
    let seg = cur.segment();
    let seek = |key, after| seg_checked(seg, |seg| scan::gorder_seek(seg, col, 0..values, key, after, None));
    let at = match (want.desc, want.has_lo, want.has_hi) {
        (true, _, true) => seek(want.hi, true)?,
        (true, _, false) => values,
        (false, true, _) => seek(want.lo, false)?,
        (false, false, _) => 0,
    };
    if at == head {
        return Ok(false);
    }
    let (lo, hi) = if at < head { (0, head) } else { (head, values) };
    let bounded = want.has_lo || want.has_hi;
    let nulls = seg.entry.ndocs as u32 - vtotal;
    cur.gwin = [lo, hi, values, if bounded { values } else { entries }];
    cur.gcuts = SiftCGOrdCutsC {
        lo,
        hi,
        lo_cut: want.desc && at > head,
        hi_cut: !want.desc && at < head,
        null_cut: !bounded && entries - values < nulls,
    };
    Ok(true)
}
fn mark_unordered(cursors: &mut [ColCursor], col: c_int) -> c_int {
    let mut count = 0;
    for cursor in cursors {
        cursor.gfree = !cseg_gorder_has(cursor.segment(), col);
        count += c_int::from(cursor.gfree);
    }
    count
}
fn gorder_all(
    src: &SiftColSourceC,
    col: c_int,
    grouped: bool,
    pins: (&[c_int], &[i64]),
    collid: u32,
) -> Result<Option<(c_int, Vec<i64>)>, SiftError> {
    let mut gleaf = -1;
    let mut vals = Vec::new();
    for c in src.cursors.iter().filter(|c| !c.gfree) {
        let seg = c.segment();
        let slot = cseg_gorder_slot(seg, col, grouped);
        if slot < 0 {
            return Ok(None);
        }
        let mut has = seg_checked(seg, |seg| core_exports::gorder_info(seg, slot))?.is_some();
        if !has && !grouped {
            has = seg_checked(seg, |seg| core_exports::gorder_ends(seg, slot))?.is_some();
        }
        if !has || cseg_gorder_collation(seg, slot) != collid {
            return Ok(None);
        }
        let gc = cseg_gorder_group(seg, slot);
        if gc >= 0 {
            if gleaf >= 0 && gleaf != gc {
                return Ok(None);
            }
            if gleaf < 0 {
                gleaf = gc;
                vals.extend(pins.0.iter().zip(pins.1).filter_map(|(&leaf, &v)| (leaf == gc).then_some(v)));
                vals.sort_unstable();
                vals.dedup();
                if vals.is_empty() || vals.len() > SIFT_GORD_PIN_MAX {
                    return Ok(None);
                }
            }
        }
    }
    Ok((!grouped || gleaf >= 0).then_some((gleaf, vals)))
}
fn gorder_by_group(src: &SiftColSourceC, col: c_int) -> Result<c_int, SiftError> {
    let ncols = src.schema().ncols_raw();
    let segs = &src.cursors;
    for a in 0..ncols {
        if a == col {
            continue;
        }
        let mut all = false;
        for cur in segs {
            let seg = cur.segment();
            if !cseg_gorder_has(seg, a) {
                continue;
            }
            all = super::ggroups_gfree::seg_gorder_covers_all(seg, a, |_| cseg_gorder_grouped_by(seg, a, col))?;
            if !all {
                break;
            }
        }
        if all {
            return Ok(a);
        }
    }
    Ok(-1)
}
/// Opens the global order of `col`: the number of its sources and the leaf the order is grouped by, or `None` when
/// the scan cannot have it.
pub(crate) unsafe fn sift_rs_col_gorder_open(
    src: &mut SiftColSourceC,
    col: c_int,
    rows: u32,
    pins: (&[c_int], &[i64]),
    collid: u32,
    want: Option<&SiftCGOrdWantC>,
) -> Result<Option<(c_int, c_int)>, SiftError> {
    unsafe {
        src.galeaf1 = 0;
        let flags: u32 = src.flags;
        if (flags & (COLO_TABLE | SIFT_COLO_NOWBUF)) != 0 || src.schema().cols()[col as usize].kind != SIFT_COLK_SCALAR
        {
            return Ok(None);
        }
        let nseg: c_int = src.cursors.len() as c_int;
        let mut nfree = mark_unordered(&mut src.cursors, col);
        if nfree == nseg {
            nfree = 0;
            for cursor in &mut src.cursors {
                cursor.gfree = false;
            }
        }
        let mut order = if pins.0.is_empty() { None } else { gorder_all(src, col, true, pins, collid)? };
        if order.is_none() {
            order = gorder_all(src, col, false, pins, collid)?;
        }
        let (gleaf, vals) = if let Some(order) = order {
            order
        } else {
            let a = if pins.0.is_empty() && collid == 0 && want.is_some_and(|w| w.bygroup && !w.has_lo && !w.has_hi) {
                gorder_by_group(src, col)?
            } else {
                -1
            };
            if a < 0 {
                return Ok(None);
            }
            src.galeaf1 = a + 1;
            nfree = mark_unordered(&mut src.cursors, a);
            (-1, Vec::new())
        };
        src.gpin_leaf = gleaf;
        let gpin_n = vals.len().max(1) as c_int;
        src.gpin_n = gpin_n;
        src.gpin_vals[..vals.len()].copy_from_slice(&vals);
        for i in 0..src.cursors.len() {
            let cursor = &src.cursors[i];
            if !cursor.gfree {
                let slot = slot_of(src, cursor.segment(), col);
                if !gorder_view(&mut src.cursors[i], slot, want)? {
                    return Ok(None);
                }
            }
        }
        if src.mem_partial {
            return Ok(None);
        }
        if !src.mem_loaded {
            sift_rs_scan_load_wbuf(src)?;
        }
        if nfree == 0 {
            src.gb.clear();
            src.gfsrc = false;
        } else if !gord_mem_load_impl(src, col, gleaf, u64::from(rows), collid)? {
            return Ok(None);
        }
        let has_mem = gord_mem_rows_impl(src) > 0 || !src.mem.is_empty();
        let gper = nseg + c_int::from(src.gfsrc) + c_int::from(has_mem);
        src.gper = gper;
        if has_mem {
            for v in 0..gpin_n {
                let of = MemKey { leaf: col, gleaf, gval: src.gpin_vals[v as usize] };
                if !gord_mem_impl(src, of, u64::from(rows), v, collid)? {
                    return Ok(None);
                }
            }
        }
        Ok(Some((gper * gpin_n, gleaf)))
    }
}
mod mem;
mod ops;
mod source;
pub(crate) use ops::*;
