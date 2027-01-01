use crate::abi::src::SiftColSourceC;
use crate::common::allocset_create;
use crate::consts::SIFT_COL_DICT_MAX_ENTRY;
use crate::scan::ggroups_gfree::gord_mem_load_impl;
use crate::scan::gmem::{gord_mem_batch, gord_mem_impl, gord_mem_rows_impl};
use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    COLO_TABLE, ColCursorC, GOrdPairC, SIFT_COLO_NOWBUF, SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, SiftCGOrdCutsC,
    SiftCGOrdWantC, bit_test, cbatch_dead, collate_is_c, cseg_gorder_collation, cseg_gorder_group,
    cseg_gorder_grouped_by, cseg_gorder_has, cseg_gorder_slot,
};
use crate::seg::gorder::{core_exports, scan};
use crate::seg::seg_checked;
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use core::ffi::c_int;
use core::ptr::NonNull;
pub(crate) use mem::{ColGOrdMemC, MemKey, ctx_slice};
use mem::{GOrdTextC, MemText, gord_prefix, str_bytes};
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtRef, PgVec};
pub(crate) use source::OrdSource;
use source::slot_of;
/// Orders the buffered rows of a text leaf by its strings, or returns false when a row cannot be ordered.
pub(crate) unsafe fn gord_mem_text_impl(
    src: &mut SiftColSourceC,
    leaf: c_int,
    collid: u32,
    v_idx: usize,
    cx: McxtRef<'static>,
) -> Result<bool, SiftError> {
    // SAFETY: a lookup of the collation.
    let bytes = collate_is_c(collid);
    // SAFETY: the source holds its buffered rows and the dictionaries of their strings.
    unsafe {
        let n = gord_mem_rows_impl(src) as usize;
        let mut ent = PgVec::with_capacity_in(cx, n + 1)?;
        let mut nulls = PgVec::new_in(cx);
        for i in 0..src.nmem + src.ngb {
            let bv = crate::abi::F1BatchView::from_ref(gord_mem_batch(src, i));
            let (b, col_v, dict_leaf) = (
                bv.raw(),
                &bv.cols()[leaf as usize],
                bv.dicts.get(leaf as usize).copied().unwrap_or(core::ptr::null_mut()),
            );
            for (r_idx, &kr) in bv.tids().iter().enumerate() {
                let r = r_idx as u32;
                if cbatch_dead(b, r) {
                    continue;
                }
                if bit_test(col_v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    return Ok(false);
                }
                if bit_test(col_v.nulls, r) {
                    nulls.push(kr)?;
                    continue;
                }
                let mut len = 0u32;
                let code = *col_v.key.add(r_idx) as u32;
                let s = crate::table::col::dict_order::sift_cdict_str(dict_leaf, code, &mut len);
                if len > SIFT_COL_DICT_MAX_ENTRY {
                    return Ok(false);
                }
                ent.push(GOrdTextC { s: NonNull::from(opt_slice(s.cast::<u8>(), len as usize)), tid: kr })?;
            }
        }
        let first = ent.first().map_or(NonNull::from(&[][..]), |e| e.s);
        let mut plen = if bytes { str_bytes(first).len() } else { 0 };
        for e in ent.iter() {
            let shared = str_bytes(e.s).iter().zip(str_bytes(first)).take(plen).take_while(|(a, b)| a == b);
            plen = shared.count();
        }
        let mut pairs = PgVec::with_capacity_in(cx, ent.len())?;
        for (i, e) in ent.iter().enumerate() {
            let key = if bytes { gord_prefix(&str_bytes(e.s)[plen..]) } else { 0 };
            pairs.push(GOrdPairC { key, tid: i as u64 })?;
        }
        nulls.sort_unstable();
        let strs = ctx_slice(cx, ent.len() + 1, first)?;
        let text = MemText { ent: ent.into_slice()?, strs, bytes, plen, pre: first };
        let of = MemKey { leaf, gleaf: -1, gval: 0 };
        let order = ColGOrdMemC::build(cx, of, &pairs, nulls.iter().copied(), Some((text, collid)))?;
        src.gmem[v_idx] = order.into_raw();
        Ok(true)
    }
}
/// The context of the orders of buffered rows.
pub(crate) unsafe fn gorder_cx_impl(src: &mut SiftColSourceC) -> Result<McxtRef<'static>, SiftError> {
    if src.gcx.is_null() {
        src.gcx = allocset_create(unsafe { src.mcxt.as_ref() }, c"sift col global order")?;
    }
    // SAFETY: the context lives until the source closes or rescans, which drops what was made in it.
    Ok(unsafe { sift_pg_base::pg::context(src.gcx) })
}
unsafe fn gorder_view(cur: &mut ColCursorC, col: c_int, want: Option<&SiftCGOrdWantC>) -> Result<bool, SiftError> {
    unsafe {
        let seg = Segment::from_ref(&*cur.seg);
        let ends = seg_checked(seg, |seg| core_exports::gorder_ends(seg, col))?;
        cur.gends = ends.is_some();
        let Some((entries, values, head, vtotal)) = ends else { return Ok(true) };
        let Some(want) = want.filter(|w| w.rows <= head.max(values - head)) else { return Ok(false) };
        let seek = |key, after| seg_checked(seg, |seg| scan::gorder_seek(seg, col, 0..values, key, after, None));
        cur.gcuts = SiftCGOrdCutsC::default();
        if !want.desc {
            let at = if want.has_lo { seek(want.lo, false)? } else { 0 };
            if at == head {
                return Ok(false);
            }
            cur.gwin[0] = if at < head { 0 } else { head };
            cur.gwin[1] = if at < head { head } else { values };
            cur.gcuts.hi_cut = at < head;
        } else {
            let at = if want.has_hi { seek(want.hi, true)? } else { values };
            if at == head {
                return Ok(false);
            }
            cur.gwin[0] = if at < head { 0 } else { head };
            cur.gwin[1] = if at < head { head } else { values };
            cur.gcuts.lo_cut = at > head;
        }
        cur.gcuts.lo = cur.gwin[0];
        cur.gcuts.hi = cur.gwin[1];
        let nulls = seg.entry.ndocs as u32 - vtotal;
        cur.gwin[2] = values;
        let bounded = want.has_lo || want.has_hi;
        cur.gwin[3] = if bounded { values } else { entries };
        cur.gcuts.null_cut = !bounded && (entries - values) < nulls;
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn gorder_all(
    src: &mut SiftColSourceC,
    col: c_int,
    grouped: bool,
    pins: (&[c_int], &[i64]),
    gleaf: &mut c_int,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
    nvals: &mut c_int,
    collid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        *gleaf = -1;
        *nvals = 0;
        let nseg: c_int = src.nseg;
        let segs: *mut ColCursorC = src.seg;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                continue;
            }
            let seg = Segment::from_ref(&*(*c).seg);
            let slot = cseg_gorder_slot(seg, col, grouped);
            if slot < 0 {
                return Ok(false);
            }
            let mut has = seg_checked(seg, |seg| core_exports::gorder_info(seg, slot))?.is_some();
            if !has && !grouped {
                has = seg_checked(seg, |seg| core_exports::gorder_ends(seg, slot))?.is_some();
            }
            if !has || cseg_gorder_collation(seg, slot) != collid {
                return Ok(false);
            }
            let gc = cseg_gorder_group(seg, slot);
            if gc >= 0 {
                if *gleaf >= 0 && *gleaf != gc {
                    return Ok(false);
                }
                if *gleaf < 0 {
                    *gleaf = gc;
                    let mut m = 0usize;
                    for (&leaf, &value) in pins.0.iter().zip(pins.1) {
                        if leaf == gc {
                            vals[m] = value;
                            m += 1;
                        }
                    }
                    vals[..m].sort_unstable();
                    let mut u = 1usize;
                    for k in 1..m {
                        if vals[k] != vals[u - 1] {
                            vals[u] = vals[k];
                            u += 1;
                        }
                    }
                    *nvals = m.min(u) as i32;
                }
                if *nvals == 0 {
                    return Ok(false);
                }
            }
        }
        Ok(!grouped || (nseg > 0 && *gleaf >= 0))
    }
}
unsafe fn gorder_by_group(src: &mut SiftColSourceC, col: c_int) -> Result<c_int, SiftError> {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(src);
        let ncols = sv.schema().map_or(0, |s| s.ncols()) as c_int;
        let segs = sv.segs();
        for a in 0..ncols {
            if a == col {
                continue;
            }
            let mut all = false;
            for cur in segs {
                let seg = Segment::from_ref(&*cur.seg);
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
        let schema: *const SiftColSchema = src.schema;
        if (flags & (COLO_TABLE | SIFT_COLO_NOWBUF)) != 0 || ((*schema).cols()[col as usize]).kind != SIFT_COLK_SCALAR {
            return Ok(None);
        }
        let nseg: c_int = src.nseg;
        let segs: *mut ColCursorC = src.seg;
        let mut nfree = 0;
        for i in 0..nseg as usize {
            let gf = !cseg_gorder_has(Segment::from_ref(&*(*segs.add(i)).seg), col);
            (*segs.add(i)).gfree = gf;
            nfree += c_int::from(gf);
        }
        if nfree == nseg {
            nfree = 0;
            for i in 0..nseg as usize {
                (*segs.add(i)).gfree = false;
            }
        }
        let (mut gleaf, mut nv) = (-1, 0);
        let mut vals = [0i64; SIFT_GORD_PIN_MAX];
        let ok_grp = !pins.0.is_empty() && gorder_all(src, col, true, pins, &mut gleaf, &mut vals, &mut nv, collid)?;
        if !ok_grp && !gorder_all(src, col, false, pins, &mut gleaf, &mut vals, &mut nv, collid)? {
            let a = if pins.0.is_empty() && collid == 0 && want.is_some_and(|w| w.bygroup && !w.has_lo && !w.has_hi) {
                gorder_by_group(src, col)?
            } else {
                -1
            };
            if a < 0 {
                return Ok(None);
            }
            src.galeaf1 = a + 1;
            nv = 0;
            gleaf = -1;
            nfree = 0;
            for i in 0..nseg as usize {
                let gf = !cseg_gorder_has(Segment::from_ref(&*(*segs.add(i)).seg), a);
                (*segs.add(i)).gfree = gf;
                nfree += c_int::from(gf);
            }
        }
        src.gpin_leaf = gleaf;
        let gpin_n = nv.max(1);
        src.gpin_n = gpin_n;
        if nv > 0 {
            sift_pg_base::guard::copy_opt(vals.as_ptr(), src.gpin_vals.as_mut_ptr(), nv.max(0) as usize);
        }
        for i in 0..nseg as usize {
            if !(*segs.add(i)).gfree
                && !gorder_view(&mut *segs.add(i), slot_of(src, Segment::from_ref(&*(*segs.add(i)).seg), col), want)?
            {
                return Ok(None);
            }
        }
        if src.mem_partial {
            return Ok(None);
        }
        if !src.mem_loaded {
            sift_rs_scan_load_wbuf(src)?;
        }
        if nfree == 0 {
            src.ngb = 0;
            src.gfsrc = false;
        } else if !gord_mem_load_impl(src, col, gleaf, u64::from(rows), collid)? {
            return Ok(None);
        }
        let has_mem = gord_mem_rows_impl(src) > 0 || src.nmem > 0;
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
