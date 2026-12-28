use crate::abi::ws::allocset_create;
use crate::consts::{SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_PAD};
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCUnitViewC};
use crate::leaf::scan_visibility::cgord_str_order_try;
use crate::scan::ggroups_gfree::gord_mem_load_impl;
use crate::scan::gmem::{GordMemImplArgs, gord_mem_batch, gord_mem_impl, gord_mem_rows_impl};
use crate::scan::source::{src_field, src_field_mut};
use crate::scan::unit::{
    col_blocks_allvisible_impl, col_hf_page_clear_impl, col_nwords, segments_current_impl,
};
use crate::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::scan::{
    COLO_TABLE, CS_OFF_FLAGS, CS_OFF_GALEAF1, CS_OFF_GCX, CS_OFF_GFMEM, CS_OFF_GFSRC, CS_OFF_GMEM,
    CS_OFF_GPER, CS_OFF_GPIN_LEAF, CS_OFF_GPIN_N, CS_OFF_GPIN_VALS, CS_OFF_GXCX, CS_OFF_HEAP,
    CS_OFF_MCXT, CS_OFF_MEM_LOADED, CS_OFF_MEM_PARTIAL, CS_OFF_NGB, CS_OFF_NMEM, CS_OFF_NSEG,
    CS_OFF_SCHEMA, CS_OFF_SEG, CS_OFF_VISIBILITY, CSEG_OFF_ENTRY, CSEG_OFF_SCHEMA, ColCursorC,
    ColGOrdMemC, CsegGorderBeforeTryArgs, CsegGorderEndsTryArgs, CsegGorderGroupAtTryArgs,
    CsegGorderRangeTryArgs, CsegGorderSeekTryArgs, CsegUnitDeadTryArgs, GExactC, GORDBUF_OFF_ADDR,
    GORDBUF_OFF_AFROM, GORDBUF_OFF_AN, GORDBUF_OFF_AT, GORDBUF_OFF_CM, GORDBUF_OFF_COMPACT,
    GORDBUF_OFF_KEY, GORDBUF_OFF_KFROM, GORDBUF_OFF_KN, GORDBUF_OFF_ROWS, GORDBUF_OFF_STORED,
    GOrdPairC, GOrdTextC, SIFT_CGORD_ROWS, SIFT_COLO_NOWBUF, SIFT_CPOINT_TID_MAXOFF,
    SIFT_GORD_PIN_MAX, SiftCGOrdCutsC, SiftCGOrdWantC, SiftColVisibilityC, alloc_in_try,
    alloc_zero_in_try, bit_test, cbatch_dead, cchunk_decode_try, check_status, collate_is_c,
    cseg_dead_fits, cseg_dirty_units_try, cseg_gorder_before_try, cseg_gorder_collation,
    cseg_gorder_compact, cseg_gorder_ends_try, cseg_gorder_fill_try, cseg_gorder_group,
    cseg_gorder_group_at_try, cseg_gorder_grouped_by, cseg_gorder_has, cseg_gorder_info_try,
    cseg_gorder_ngroups, cseg_gorder_range_try, cseg_gorder_seek_try, cseg_gorder_slot,
    cseg_gorder_str_try, cseg_gorder_strrank_try, cseg_keyed, cseg_unit_dead_try, cseg_unit_sb,
    cseg_unit_view_try, jitter, palloc_try, pfree_try, sb_pages, sift_cpg_rel_nblocks,
    vis_has_heap, vis_sb_mask_try,
};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::SiftSegEntryC;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[inline]
unsafe fn seg_entry(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> *const SiftSegEntryC {
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}
#[inline]
unsafe fn seg_schema(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
) -> *const SiftColSchema {
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SCHEMA) as *const *const SiftColSchema) }
}
#[inline]
fn gord_prefix(s: &[u8]) -> i64 {
    let mut p = 0u64;
    if s.len() >= 8 {
        p = u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
    } else {
        for (i, &b) in s.iter().enumerate() {
            p |= (b as u64) << (56 - 8 * i);
        }
    }
    (p ^ 0x8000_0000_0000_0000u64) as i64
}
unsafe fn gmem_sort(g: &mut ColGOrdMemC, b: u32, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        if *g.bdone.add(b as usize) {
            return Ok(());
        }
        let from = *g.bstart.add(b as usize) as usize;
        let to = *g.bstart.add(b as usize + 1) as usize;
        if g.ent.is_null() {
            sift_host::sort::sort_unstable(core::slice::from_raw_parts_mut(
                g.raw.add(from),
                to - from,
            ));
            for i in from..to {
                let p = *g.raw.add(i);
                *g.key.add(i) = p.key;
                *g.tid.add(i) = p.tid;
            }
        } else {
            let (ent, collid) = (g.ent, g.collid);
            let mut failed: Option<SiftStatus> = None;
            sift_host::sort::sort_by(
                core::slice::from_raw_parts_mut(g.raw.add(from), to - from),
                &mut |x, y| {
                    if failed.is_some() {
                        return Ordering::Equal;
                    }
                    if x.key != y.key {
                        return x.key.cmp(&y.key);
                    }
                    let a = &*ent.add(x.tid as usize);
                    let b_ent = &*ent.add(y.tid as usize);
                    let mut cmp = 0;
                    let st =
                        cgord_str_order_try(a.s, a.len, b_ent.s, b_ent.len, collid, &mut cmp, err);
                    if st != SiftStatus::Ok {
                        failed = Some(st);
                        return Ordering::Equal;
                    }
                    if cmp != 0 {
                        cmp.cmp(&0)
                    } else {
                        a.tid.cmp(&b_ent.tid)
                    }
                },
            );
            if let Some(st) = failed {
                return Err(st);
            }
            let mut run = from as i64;
            for i in from..to {
                let e = &*ent.add((*g.raw.add(i)).tid as usize);
                if i > from {
                    let prev_len = *g.len.add(i - 1);
                    let prev_s = *g.str_arr.add(i - 1);
                    let diff = e.len != prev_len
                        || (e.len > 0
                            && core::slice::from_raw_parts(e.s as *const u8, e.len as usize)
                                != core::slice::from_raw_parts(
                                    prev_s as *const u8,
                                    e.len as usize,
                                ));
                    if diff {
                        run = i as i64;
                    }
                }
                *g.key.add(i) = run;
                *g.tid.add(i) = e.tid;
                *g.str_arr.add(i) = e.s;
                *g.len.add(i) = e.len;
            }
        }
        *g.bdone.add(b as usize) = true;
        Ok(())
    }
}
unsafe fn gmem_sort_range(
    g: *mut ColGOrdMemC,
    from: u32,
    to: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if from >= to || (*g).nb == 0 {
            return Ok(());
        }
        let bstart = core::slice::from_raw_parts((*g).bstart, (*g).nb as usize + 1);
        let (mut l, mut h) = (0u32, (*g).nb);
        while l < h {
            let mid = l + (h - l) / 2;
            if bstart[mid as usize + 1] <= from {
                l = mid + 1;
            } else {
                h = mid;
            }
        }
        let mut b = l;
        while b < (*g).nb && bstart[b as usize] < to {
            gmem_sort(&mut *(g), b, err)?;
            b += 1;
        }
        Ok(())
    }
}
unsafe fn gmem_rank(
    g: *mut ColGOrdMemC,
    key: i64,
    after: bool,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        if key < (*g).kmin {
            return Ok(0);
        }
        let d = ((key as u64).wrapping_sub((*g).kmin as u64)) >> (*g).shift;
        if (*g).nb == 0 || d >= (*g).nb as u64 {
            return Ok((*g).nvals);
        }
        let b = d as u32;
        gmem_sort(&mut *(g), b, err)?;
        let mut lo = *(*g).bstart.add(b as usize);
        let mut hi = *(*g).bstart.add(b as usize + 1);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mk = *(*g).key.add(mid as usize);
            if if after { mk <= key } else { mk < key } {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}
pub(crate) unsafe fn gmem_ranges_impl(
    g: *mut ColGOrdMemC,
    mcxt: *mut HostMemCtx,
    pv: *mut GOrdPairC,
    nv: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let pairs = sift_pg_base::guard::opt_slice(pv, nv as usize);
        let mut kmin = pairs.first().map_or(0, |p| p.key);
        let mut kmax = kmin;
        for p in pairs.iter().skip(1) {
            kmin = kmin.min(p.key);
            kmax = kmax.max(p.key);
        }
        (*g).kmin = kmin;
        let range = (kmax as u64).wrapping_sub(kmin as u64);
        let mut bits = 0i32;
        while bits < 64 && (range >> bits) != 0 {
            bits += 1;
        }
        let mut lg = 0i32;
        while lg < 12 && (nv >> (lg + 6)) != 0 {
            lg += 1;
        }
        (*g).shift = (if bits > lg { bits - lg } else { 0 }).min(63);
        (*g).nb = if nv == 0 {
            0
        } else {
            ((range >> (*g).shift) as u32) + 1
        };
        let nb = (*g).nb as usize;
        (*g).bstart = crate::common::alloc_zero_in_typed::<u32>(mcxt, nb + 2, err)?;
        (*g).bdone = crate::common::alloc_zero_in_typed::<bool>(mcxt, nb + 1, err)?;
        (*g).raw = crate::common::alloc_in_typed::<GOrdPairC>(mcxt, nv as usize + 1, err)?;
        let bucket = |key: i64| ((key as u64).wrapping_sub(kmin as u64) >> (*g).shift) as usize;
        let cnt = (*g).bstart.add(1);
        for p in pairs {
            *cnt.add(bucket(p.key)) += 1;
        }
        let counts = core::slice::from_raw_parts_mut(cnt, nb);
        let mut sum = 0;
        for count in counts {
            sum += *count;
            *count = sum;
        }
        for &p in pairs {
            let d = bucket(p.key);
            let dst = *(*g).bstart.add(d) as usize;
            *(*g).bstart.add(d) += 1;
            *(*g).raw.add(dst) = p;
        }
        let starts = core::slice::from_raw_parts_mut((*g).bstart, nb + 1);
        starts.rotate_right(1);
        *(*g).bstart = 0;
        for b in 0..nb as u32 {
            if *(*g).bstart.add(b as usize + 1) - *(*g).bstart.add(b as usize) <= 1 {
                gmem_sort(&mut *(g), b, err)?;
            }
        }
        let _ = pfree_try((pv as *mut u8).cast(), err);
        Ok(())
    }
}
pub(crate) unsafe fn gord_mem_text_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    leaf: c_int,
    collid: u32,
    v_idx: usize,
    mc: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let bytes = collate_is_c(collid);
        let n = gord_mem_rows_impl(src) as usize;
        let (mut entp, mut pvp, mut pnp) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        check_status(alloc_in_try(
            mc,
            (n + 1) * size_of::<GOrdTextC>(),
            &mut entp,
            err,
        ))?;
        check_status(palloc_try((n + 1) * size_of::<GOrdPairC>(), &mut pvp, err))?;
        check_status(palloc_try((n + 1) * size_of::<u64>(), &mut pnp, err))?;
        let (ent, pv, pn) = (
            entp as *mut GOrdTextC,
            pvp as *mut GOrdPairC,
            pnp as *mut u64,
        );
        let (mut nv, mut nn) = (0u32, 0u32);
        let total = src_field::<c_int>(src, CS_OFF_NMEM) + src_field::<c_int>(src, CS_OFF_NGB);
        for i in 0..total {
            let b = &*gord_mem_batch(src, i);
            let col_v = &*b.col.add(leaf as usize);
            for r in 0..b.nrows {
                if cbatch_dead(b, r) {
                    continue;
                }
                let kr = *b.keys.add(r as usize);
                if bit_test(col_v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    let _ = pfree_try(pvp, err);
                    let _ = pfree_try(pnp, err);
                    return Ok(false);
                }
                if bit_test(col_v.nulls, r) {
                    *pn.add(nn as usize) = kr;
                    nn += 1;
                } else {
                    let mut slen = 0u32;
                    let s = crate::table::col::dict_order::sift_cdict_str(
                        *b.dict.add(leaf as usize),
                        *col_v.key.add(r as usize) as u32,
                        &mut slen,
                    );
                    if slen > SIFT_COL_DICT_MAX_ENTRY {
                        let _ = pfree_try(pvp, err);
                        let _ = pfree_try(pnp, err);
                        return Ok(false);
                    }
                    *ent.add(nv as usize) = GOrdTextC {
                        s,
                        len: slen,
                        tid: kr,
                    };
                    nv += 1;
                }
            }
        }
        let mut plen = 0u32;
        if bytes && nv > 0 {
            plen = (*ent).len;
            let s0 = core::slice::from_raw_parts((*ent).s as *const u8, (*ent).len as usize);
            for i in 1..nv as usize {
                if plen == 0 {
                    break;
                }
                let ei = &*ent.add(i);
                let si = core::slice::from_raw_parts(ei.s as *const u8, ei.len as usize);
                let lim = (plen as usize).min(si.len());
                let mut k = 0;
                while k < lim && si[k] == s0[k] {
                    k += 1;
                }
                plen = k as u32;
            }
        }
        for (i, ei) in sift_pg_base::guard::opt_slice(ent, nv as usize)
            .iter()
            .enumerate()
        {
            let k = if bytes {
                let s = core::slice::from_raw_parts(
                    (ei.s as *const u8).add(plen as usize),
                    (ei.len - plen) as usize,
                );
                gord_prefix(s)
            } else {
                0
            };
            *pv.add(i) = GOrdPairC {
                key: k,
                tid: i as u64,
            };
        }
        sift_host::sort::sort_unstable(core::slice::from_raw_parts_mut(pn, nn as usize));
        let g = crate::common::alloc_zero_in_typed::<ColGOrdMemC>(mc, 1, err)?;
        (*g).leaf = leaf;
        (*g).gleaf = -1;
        (*g).plen = plen;
        (*g).pre = if nv > 0 { (*ent).s } else { ptr::null() };
        (*g).n = nv + nn;
        (*g).nvals = nv;
        (*g).key = crate::common::alloc_in_typed::<i64>(mc, (*g).n as usize + 1, err)?;
        (*g).tid = crate::common::alloc_in_typed::<u64>(mc, (*g).n as usize + 1, err)?;
        (*g).str_arr = crate::common::alloc_in_typed::<*const c_char>(mc, nv as usize + 1, err)?;
        (*g).len = crate::common::alloc_in_typed::<u32>(mc, nv as usize + 1, err)?;
        (*g).ent = ent;
        (*g).bytes = bytes;
        (*g).collid = collid;
        gmem_ranges_impl(g, mc, pv, nv, err)?;
        for i in 0..nn as usize {
            *(*g).key.add(nv as usize + i) = 0;
            *(*g).tid.add(nv as usize + i) = *pn.add(i);
        }
        *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v_idx) = g;
        let _ = pfree_try(pnp, err);
        Ok(true)
    }
}
#[inline]
unsafe fn gorder_src(src: *const crate::abi::src::SiftColSourceC, i: c_int) -> (c_int, c_int) {
    unsafe {
        let gper: c_int = src_field(src, CS_OFF_GPER);
        (i % gper, i / gper)
    }
}
#[inline]
unsafe fn gorder_mem(
    src: *const crate::abi::src::SiftColSourceC,
    j: c_int,
    v: c_int,
) -> *mut ColGOrdMemC {
    unsafe {
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let gfsrc: bool = src_field(src, CS_OFF_GFSRC);
        let arr = if gfsrc && j == nseg {
            (src as *const u8).add(CS_OFF_GFMEM) as *const *mut ColGOrdMemC
        } else {
            (src as *const u8).add(CS_OFF_GMEM) as *const *mut ColGOrdMemC
        };
        *arr.add(v as usize)
    }
}
#[inline]
unsafe fn gorder_slot(src: *mut crate::abi::src::SiftColSourceC, j: c_int, col: c_int) -> c_int {
    unsafe {
        let seg = (*src_field::<*mut ColCursorC>(src, CS_OFF_SEG).add(j as usize)).seg;
        let galeaf1: c_int = src_field(src, CS_OFF_GALEAF1);
        if galeaf1 > 0 {
            return cseg_gorder_slot(seg, galeaf1 - 1, true);
        }
        if src_field::<c_int>(src, CS_OFF_GPIN_LEAF) >= 0 {
            cseg_gorder_slot(seg, col, true)
        } else {
            col
        }
    }
}
unsafe fn ensure_src_cx(
    src: *mut crate::abi::src::SiftColSourceC,
    off: usize,
    name: &'static core::ffi::CStr,
    err: &mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    unsafe {
        let cx_p = src_field_mut::<*mut HostMemCtx>(src, off);
        if (*cx_p).is_null() {
            check_status(allocset_create(
                src_field(src, CS_OFF_MCXT),
                name.as_ptr(),
                cx_p,
                err,
            ))?;
        }
        Ok(*cx_p)
    }
}
pub(crate) unsafe fn gorder_cx_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    err: &mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    unsafe { ensure_src_cx(src, CS_OFF_GCX, c"sift col global order", err) }
}
unsafe fn gexact_cx_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    err: &mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    unsafe { ensure_src_cx(src, CS_OFF_GXCX, c"sift col unit exactness", err) }
}
unsafe fn gorder_view(
    cur: *mut ColCursorC,
    col: c_int,
    want: *const SiftCGOrdWantC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let seg = (*cur).seg;
        let (mut entries, mut values, mut head, mut vtotal) = (0u32, 0u32, 0u32, 0u32);
        let mut gends = false;
        check_status(cseg_gorder_ends_try(CsegGorderEndsTryArgs {
            seg,
            slot: col,
            entries: &mut entries,
            values: &mut values,
            head: &mut head,
            vtotal: &mut vtotal,
            out: &mut gends,
            err,
        }))?;
        (*cur).gends = gends;
        if !gends {
            return Ok(true);
        }
        if want.is_null() || (*want).rows > head.max(values - head) {
            return Ok(false);
        }
        (*cur).gcuts = SiftCGOrdCutsC::default();
        if !(*want).desc {
            let at = if (*want).has_lo {
                let mut a = 0u32;
                check_status(cseg_gorder_seek_try(CsegGorderSeekTryArgs {
                    seg,
                    slot: col,
                    vs: 0,
                    ve: values,
                    key: (*want).lo,
                    after: false,
                    keep: ptr::null_mut(),
                    out: &mut a,
                    err,
                }))?;
                a
            } else {
                0
            };
            if at == head {
                return Ok(false);
            }
            (*cur).gwin[0] = if at < head { 0 } else { head };
            (*cur).gwin[1] = if at < head { head } else { values };
            (*cur).gcuts.hi_cut = at < head;
        } else {
            let at = if (*want).has_hi {
                let mut a = 0u32;
                check_status(cseg_gorder_seek_try(CsegGorderSeekTryArgs {
                    seg,
                    slot: col,
                    vs: 0,
                    ve: values,
                    key: (*want).hi,
                    after: true,
                    keep: ptr::null_mut(),
                    out: &mut a,
                    err,
                }))?;
                a
            } else {
                values
            };
            if at == head {
                return Ok(false);
            }
            (*cur).gwin[0] = if at < head { 0 } else { head };
            (*cur).gwin[1] = if at < head { head } else { values };
            (*cur).gcuts.lo_cut = at > head;
        }
        (*cur).gcuts.lo = (*cur).gwin[0];
        (*cur).gcuts.hi = (*cur).gwin[1];
        let nulls = (*seg_entry(seg)).ndocs as u32 - vtotal;
        (*cur).gwin[2] = values;
        let bounded = (*want).has_lo || (*want).has_hi;
        (*cur).gwin[3] = if bounded { values } else { entries };
        (*cur).gcuts.null_cut = !bounded && (entries - values) < nulls;
        Ok(true)
    }
}
struct GorderAllArgs<'a0, 'a1, 'a2, 'a3> {
    src: *mut crate::abi::src::SiftColSourceC,
    col: c_int,
    grouped: bool,
    npin: c_int,
    pinleaf: *const c_int,
    pinval: *const i64,
    gleaf: &'a0 mut c_int,
    vals: &'a1 mut [i64; SIFT_GORD_PIN_MAX],
    nvals: &'a2 mut c_int,
    collid: u32,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn gorder_all(
    GorderAllArgs {
        src,
        col,
        grouped,
        npin,
        pinleaf,
        pinval,
        gleaf,
        vals,
        nvals,
        collid,
        err,
    }: GorderAllArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        *gleaf = -1;
        *nvals = 0;
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                continue;
            }
            let seg = (*c).seg;
            let slot = cseg_gorder_slot(seg, col, grouped);
            if slot < 0 {
                return Ok(false);
            }
            let (mut entries, mut values, mut has) = (0u32, 0u32, false);
            check_status(cseg_gorder_info_try(
                seg,
                slot,
                &mut entries,
                &mut values,
                &mut has,
                err,
            ))?;
            if !has && !grouped {
                let (mut head, mut vtotal) = (0u32, 0u32);
                check_status(cseg_gorder_ends_try(CsegGorderEndsTryArgs {
                    seg,
                    slot,
                    entries: &mut entries,
                    values: &mut values,
                    head: &mut head,
                    vtotal: &mut vtotal,
                    out: &mut has,
                    err,
                }))?;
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
                    for k in 0..npin as usize {
                        if *pinleaf.add(k) == gc {
                            vals[m] = *pinval.add(k);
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
unsafe fn gorder_by_group(
    src: *mut crate::abi::src::SiftColSourceC,
    col: c_int,
    err: &mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    unsafe {
        let ncols = (*src_field::<*const SiftColSchema>(src, CS_OFF_SCHEMA)).ncols;
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        for a in 0..ncols {
            if a == col {
                continue;
            }
            let mut all = false;
            for i in 0..nseg as usize {
                let seg = (*segs.add(i)).seg;
                if !cseg_gorder_has(seg, a) {
                    continue;
                }
                all = super::ggroups_gfree::seg_gorder_covers_all(
                    seg,
                    a,
                    |_| cseg_gorder_grouped_by(seg, a, col),
                    err,
                )?;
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
#[derive(Debug)]
pub struct SiftRsColGorderOpenArgs<'a0, 'a1, 'a2> {
    pub src: *mut crate::abi::src::SiftColSourceC,
    pub col: c_int,
    pub rows: c_int,
    pub npin: c_int,
    pub pinleaf: *const c_int,
    pub pinval: *const i64,
    pub grouped: &'a0 mut c_int,
    pub collid: u32,
    pub want: *const SiftCGOrdWantC,
    pub out: &'a1 mut c_int,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_rs_col_gorder_open(
    SiftRsColGorderOpenArgs {
        src,
        col,
        rows,
        npin,
        pinleaf,
        pinval,
        grouped,
        collid,
        want,
        out,
        err,
    }: SiftRsColGorderOpenArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<c_int, SiftStatus> {
            *src_field_mut::<c_int>(src, CS_OFF_GALEAF1) = 0;
            let flags: u32 = src_field(src, CS_OFF_FLAGS);
            let schema: *const SiftColSchema = src_field(src, CS_OFF_SCHEMA);
            if (flags & (COLO_TABLE | SIFT_COLO_NOWBUF)) != 0
                || (*(*schema).cols.add(col as usize)).kind != SIFT_COLK_SCALAR
            {
                return Ok(-1);
            }
            let nseg: c_int = src_field(src, CS_OFF_NSEG);
            let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
            let mut nfree = 0;
            for i in 0..nseg as usize {
                let gf = !cseg_gorder_has((*segs.add(i)).seg, col);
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
            let ok_grp = npin > 0
                && gorder_all(GorderAllArgs {
                    src,
                    col,
                    grouped: true,
                    npin,
                    pinleaf,
                    pinval,
                    gleaf: &mut gleaf,
                    vals: &mut vals,
                    nvals: &mut nv,
                    collid,
                    err,
                })?;
            if !ok_grp
                && !gorder_all(GorderAllArgs {
                    src,
                    col,
                    grouped: false,
                    npin,
                    pinleaf,
                    pinval,
                    gleaf: &mut gleaf,
                    vals: &mut vals,
                    nvals: &mut nv,
                    collid,
                    err,
                })?
            {
                let a = if npin == 0
                    && collid == 0
                    && !want.is_null()
                    && (*want).bygroup
                    && !((*want).has_lo || (*want).has_hi)
                {
                    gorder_by_group(src, col, err)?
                } else {
                    -1
                };
                if a < 0 {
                    return Ok(-1);
                }
                *src_field_mut::<c_int>(src, CS_OFF_GALEAF1) = a + 1;
                nv = 0;
                gleaf = -1;
                nfree = 0;
                for i in 0..nseg as usize {
                    let gf = !cseg_gorder_has((*segs.add(i)).seg, a);
                    (*segs.add(i)).gfree = gf;
                    nfree += c_int::from(gf);
                }
            }
            *src_field_mut::<c_int>(src, CS_OFF_GPIN_LEAF) = gleaf;
            let gpin_n = nv.max(1);
            *src_field_mut::<c_int>(src, CS_OFF_GPIN_N) = gpin_n;
            if nv > 0 {
                ptr::copy_nonoverlapping(
                    vals.as_ptr(),
                    src_field_mut::<i64>(src, CS_OFF_GPIN_VALS),
                    nv as usize,
                );
            }
            *grouped = gleaf;
            for i in 0..nseg as usize {
                if !(*segs.add(i)).gfree
                    && !gorder_view(segs.add(i), gorder_slot(src, i as i32, col), want, err)?
                {
                    return Ok(-1);
                }
            }
            if src_field::<bool>(src, CS_OFF_MEM_PARTIAL) {
                return Ok(-1);
            }
            if !src_field::<bool>(src, CS_OFF_MEM_LOADED) {
                check_status(crate::guard::run_ffi(err, || sift_rs_scan_load_wbuf(src)))?;
            }
            if nfree == 0 {
                *src_field_mut::<c_int>(src, CS_OFF_NGB) = 0;
                *src_field_mut::<bool>(src, CS_OFF_GFSRC) = false;
            } else if !gord_mem_load_impl(src, col, gleaf, rows as u64, collid, err)? {
                return Ok(-1);
            }
            let has_mem = gord_mem_rows_impl(src) > 0 || src_field::<c_int>(src, CS_OFF_NMEM) > 0;
            let gper =
                nseg + c_int::from(src_field::<bool>(src, CS_OFF_GFSRC)) + c_int::from(has_mem);
            *src_field_mut::<c_int>(src, CS_OFF_GPER) = gper;
            if has_mem {
                let gpin_vals = (src as *const u8).add(CS_OFF_GPIN_VALS) as *const i64;
                for v in 0..gpin_n {
                    if !gord_mem_impl(GordMemImplArgs {
                        src,
                        leaf: col,
                        rows: rows as u64,
                        gleaf,
                        gval: *gpin_vals.add(v as usize),
                        v,
                        collid,
                        err,
                    })? {
                        return Ok(-1);
                    }
                }
            }
            Ok(gper * gpin_n)
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}
mod ops;
pub use ops::*;
