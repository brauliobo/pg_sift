//! `src/col/f1/scan/gorder.c` live Rust implementation.

use crate::r3_f1_ws_ffi::scan::source::src_field;
use crate::r3_f1_ws_ffi::scan::source::src_field_mut;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLK_SCALAR;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip2_f1::{SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCUnitViewC};
use crate::r3_f1_ws_ffi::abi::r3_a_allocset_create as r3_b_allocset_create_try;
use crate::r3_f1_ws_ffi::scan::ggroups_gfree::gord_mem_load_impl;
use crate::r3_f1_ws_ffi::scan::gmem::{gord_mem_batch, gord_mem_impl, gord_mem_rows_impl};
use crate::r3_f1_ws_ffi::scan::unit::{
    col_blocks_allvisible_impl, col_hf_page_clear_impl, col_nwords, segments_current_impl,
};
use crate::r3_f1_ws_ffi::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::r3_f1_ws_ffi::scan::{
    COLO_TABLE, CS_OFF_FLAGS, CS_OFF_GALEAF1, CS_OFF_GCX, CS_OFF_GFMEM, CS_OFF_GFSRC, CS_OFF_GMEM,
    CS_OFF_GPER, CS_OFF_GPIN_LEAF, CS_OFF_GPIN_N, CS_OFF_GPIN_VALS, CS_OFF_GXCX, CS_OFF_HEAP,
    CS_OFF_MCXT, CS_OFF_MEM_LOADED, CS_OFF_MEM_PARTIAL, CS_OFF_NGB, CS_OFF_NMEM, CS_OFF_NSEG,
    CS_OFF_SCHEMA, CS_OFF_SEG, CS_OFF_VISIBILITY, CSEG_OFF_ENTRY, CSEG_OFF_SCHEMA, ColCursorC,
    ColGOrdMemC, GExactC, GORDBUF_OFF_ADDR, GORDBUF_OFF_AFROM, GORDBUF_OFF_AN, GORDBUF_OFF_AT,
    GORDBUF_OFF_CM, GORDBUF_OFF_COMPACT, GORDBUF_OFF_KEY, GORDBUF_OFF_KFROM, GORDBUF_OFF_KN,
    GORDBUF_OFF_ROWS, GORDBUF_OFF_STORED, GOrdPairC, GOrdTextC, SIFT_CGORD_ROWS, SIFT_COLO_NOWBUF,
    SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, SiftCGOrdCutsC, SiftCGOrdWantC, SiftColVisibilityC,
    alloc_in_try as r3_b_alloc_in_try, alloc_zero_in_try as r3_b_alloc_zero_in_try, bit_test,
    check_status, palloc_try as r3_b_palloc_try, pfree_try as r3_b_pfree_try, r3_c_cbatch_dead,
    r3_c_cchunk_decode_try, r3_c_cdict_str, r3_c_collate_is_c, r3_c_cseg_dead_fits,
    r3_c_cseg_dirty_units_try, r3_c_cseg_gorder_before_try, r3_c_cseg_gorder_collation,
    r3_c_cseg_gorder_compact, r3_c_cseg_gorder_ends_try, r3_c_cseg_gorder_fill_try,
    r3_c_cseg_gorder_group, r3_c_cseg_gorder_group_at_try, r3_c_cseg_gorder_grouped_by,
    r3_c_cseg_gorder_has, r3_c_cseg_gorder_info_try, r3_c_cseg_gorder_ngroups,
    r3_c_cseg_gorder_range_try, r3_c_cseg_gorder_seek_try, r3_c_cseg_gorder_slot,
    r3_c_cseg_gorder_str_try, r3_c_cseg_gorder_strrank_try, r3_c_cseg_keyed,
    r3_c_cseg_unit_dead_try, r3_c_cseg_unit_of_sb, r3_c_cseg_unit_sb, r3_c_cseg_unit_view_try,
    r3_c_cunit_chunk_try, r3_c_cunit_find_rows_try, r3_c_jitter, r3_c_rel_nblocks_try,
    r3_c_vis_has_heap, r3_c_vis_sb_mask_try, sb_pages,
};
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;

const SIFT_COL_DICT_MAX_ENTRY: u32 = 255;
const SIFT_COL_PAD: usize = 64;

unsafe extern "C" {
    fn r3_c_cgord_str_order_try(
        a: *const c_char,
        alen: u32,
        b: *const c_char,
        blen: u32,
        collid: u32,
        out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
unsafe fn seg_entry(seg: *const c_void) -> *const SiftSegEntryC {
    // SAFETY: `seg` is valid.
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}

#[inline]
unsafe fn seg_schema(seg: *const c_void) -> *const SiftColSchema {
    // SAFETY: `seg` is valid.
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

unsafe fn gmem_sort(g: *mut ColGOrdMemC, b: u32, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid and `b < (*g).nb`.
    unsafe {
        if *(*g).bdone.add(b as usize) {
            return Ok(());
        }
        let from = *(*g).bstart.add(b as usize) as usize;
        let to = *(*g).bstart.add(b as usize + 1) as usize;
        if (*g).ent.is_null() {
            core::slice::from_raw_parts_mut((*g).raw.add(from), to - from).sort_unstable();
            for i in from..to {
                let p = *(*g).raw.add(i);
                *(*g).key.add(i) = p.key;
                *(*g).tid.add(i) = p.tid;
            }
        } else {
            let ent = (*g).ent;
            let collid = (*g).collid;
            let mut failed: Option<SiftStatus> = None;
            core::slice::from_raw_parts_mut((*g).raw.add(from), to - from).sort_by(|x, y| {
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
                    r3_c_cgord_str_order_try(a.s, a.len, b_ent.s, b_ent.len, collid, &mut cmp, err);
                if st != SiftStatus::Ok {
                    failed = Some(st);
                    return Ordering::Equal;
                }
                if cmp != 0 {
                    cmp.cmp(&0)
                } else {
                    a.tid.cmp(&b_ent.tid)
                }
            });
            if let Some(st) = failed {
                return Err(st);
            }
            let mut run = from as i64;
            for i in from..to {
                let e = &*ent.add((*(*g).raw.add(i)).tid as usize);
                if i > from {
                    let prev_len = *(*g).len.add(i - 1);
                    let prev_s = *(*g).str_arr.add(i - 1);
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
                *(*g).key.add(i) = run;
                *(*g).tid.add(i) = e.tid;
                *(*g).str_arr.add(i) = e.s;
                *(*g).len.add(i) = e.len;
            }
        }
        *(*g).bdone.add(b as usize) = true;
        Ok(())
    }
}

unsafe fn gmem_sort_range(
    g: *mut ColGOrdMemC,
    from: u32,
    to: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        if from >= to || (*g).nb == 0 {
            return Ok(());
        }
        let bstart = core::slice::from_raw_parts((*g).bstart, (*g).nb as usize + 1);
        let mut l = 0u32;
        let mut h = (*g).nb;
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
            gmem_sort(g, b, err)?;
            b += 1;
        }
        Ok(())
    }
}

unsafe fn gmem_rank(
    g: *mut ColGOrdMemC,
    key: i64,
    after: bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        if key < (*g).kmin {
            return Ok(0);
        }
        let d = ((key as u64).wrapping_sub((*g).kmin as u64)) >> (*g).shift;
        if (*g).nb == 0 || d >= (*g).nb as u64 {
            return Ok((*g).nvals);
        }
        let b = d as u32;
        gmem_sort(g, b, err)?;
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
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` and `pv` are valid.
    unsafe {
        let mut kmin = if nv > 0 { (*pv).key } else { 0 };
        let mut kmax = kmin;
        for i in 1..nv as usize {
            let k = (*pv.add(i)).key;
            if k < kmin {
                kmin = k;
            }
            if k > kmax {
                kmax = k;
            }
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
        (*g).bstart = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<u32>(mcxt, nb + 2, err)?;
        (*g).bdone = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<bool>(mcxt, nb + 1, err)?;
        (*g).raw = crate::r3_f1_ws_ffi::alloc_in_typed::<GOrdPairC>(mcxt, nv as usize + 1, err)?;
        let cnt = (*g).bstart.add(1);
        for i in 0..nv as usize {
            let d = (((*pv.add(i)).key as u64).wrapping_sub(kmin as u64) >> (*g).shift) as usize;
            *cnt.add(d) += 1;
        }
        for b in 0..nb {
            *cnt.add(b) += *(*g).bstart.add(b);
        }
        for i in 0..nv as usize {
            let p = *pv.add(i);
            let d = (((p.key as u64).wrapping_sub(kmin as u64)) >> (*g).shift) as usize;
            let dst = *(*g).bstart.add(d) as usize;
            *(*g).bstart.add(d) += 1;
            *(*g).raw.add(dst) = p;
        }
        for b in (1..=nb).rev() {
            *(*g).bstart.add(b) = *(*g).bstart.add(b - 1);
        }
        *(*g).bstart = 0;
        for b in 0..nb as u32 {
            if *(*g).bstart.add(b as usize + 1) - *(*g).bstart.add(b as usize) <= 1 {
                gmem_sort(g, b, err)?;
            }
        }
        let _ = r3_b_pfree_try(pv as *mut c_void, err);
        Ok(())
    }
}

pub(crate) unsafe fn gord_mem_text_impl(
    src: *mut c_void,
    leaf: c_int,
    collid: u32,
    v_idx: usize,
    mc: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `mc` are valid.
    unsafe {
        let bytes = r3_c_collate_is_c(collid);
        let n = gord_mem_rows_impl(src) as usize;
        let mut entp = ptr::null_mut();
        let mut pvp = ptr::null_mut();
        let mut pnp = ptr::null_mut();
        check_status(r3_b_alloc_in_try(
            mc,
            (n + 1) * size_of::<GOrdTextC>(),
            &mut entp,
            err,
        ))?;
        check_status(r3_b_palloc_try(
            (n + 1) * size_of::<GOrdPairC>(),
            &mut pvp,
            err,
        ))?;
        check_status(r3_b_palloc_try((n + 1) * size_of::<u64>(), &mut pnp, err))?;
        let ent = entp as *mut GOrdTextC;
        let pv = pvp as *mut GOrdPairC;
        let pn = pnp as *mut u64;
        let mut nv = 0u32;
        let mut nn = 0u32;
        let total = src_field::<c_int>(src, CS_OFF_NMEM) + src_field::<c_int>(src, CS_OFF_NGB);
        for i in 0..total {
            let b = &*gord_mem_batch(src, i);
            let col_v = &*b.col.add(leaf as usize);
            for r in 0..b.nrows {
                if r3_c_cbatch_dead(b, r) {
                    continue;
                }
                let kr = *b.keys.add(r as usize);
                if bit_test(col_v.ovf, r) || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    let _ = r3_b_pfree_try(pvp, err);
                    let _ = r3_b_pfree_try(pnp, err);
                    return Ok(false);
                }
                if bit_test(col_v.nulls, r) {
                    *pn.add(nn as usize) = kr;
                    nn += 1;
                } else {
                    let mut slen = 0u32;
                    let s = r3_c_cdict_str(
                        *b.dict.add(leaf as usize),
                        *col_v.key.add(r as usize) as u32,
                        &mut slen,
                    );
                    if slen > SIFT_COL_DICT_MAX_ENTRY {
                        let _ = r3_b_pfree_try(pvp, err);
                        let _ = r3_b_pfree_try(pnp, err);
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
        for i in 0..nv as usize {
            let ei = &*ent.add(i);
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
        core::slice::from_raw_parts_mut(pn, nn as usize).sort_unstable();
        let g = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<ColGOrdMemC>(mc, 1, err)?;
        (*g).leaf = leaf;
        (*g).gleaf = -1;
        (*g).plen = plen;
        (*g).pre = if nv > 0 { (*ent).s } else { ptr::null() };
        (*g).n = nv + nn;
        (*g).nvals = nv;
        (*g).key = crate::r3_f1_ws_ffi::alloc_in_typed::<i64>(mc, (*g).n as usize + 1, err)?;
        (*g).tid = crate::r3_f1_ws_ffi::alloc_in_typed::<u64>(mc, (*g).n as usize + 1, err)?;
        (*g).str_arr =
            crate::r3_f1_ws_ffi::alloc_in_typed::<*const c_char>(mc, nv as usize + 1, err)?;
        (*g).len = crate::r3_f1_ws_ffi::alloc_in_typed::<u32>(mc, nv as usize + 1, err)?;
        (*g).ent = ent;
        (*g).bytes = bytes;
        (*g).collid = collid;
        gmem_ranges_impl(g, mc, pv, nv, err)?;
        for i in 0..nn as usize {
            *(*g).key.add(nv as usize + i) = 0;
            *(*g).tid.add(nv as usize + i) = *pn.add(i);
        }
        *src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GMEM).add(v_idx) = g;
        let _ = r3_b_pfree_try(pnp, err);
        Ok(true)
    }
}

#[inline]
unsafe fn gorder_src(src: *const c_void, i: c_int) -> (c_int, c_int) {
    // SAFETY: `src` is valid and `gper > 0`.
    unsafe {
        let gper: c_int = src_field(src, CS_OFF_GPER);
        (i % gper, i / gper)
    }
}

#[inline]
unsafe fn gorder_mem(src: *const c_void, j: c_int, v: c_int) -> *mut ColGOrdMemC {
    // SAFETY: `src` is valid.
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
unsafe fn gorder_slot(src: *mut c_void, j: c_int, col: c_int) -> c_int {
    // SAFETY: `src` is valid.
    unsafe {
        let seg = (*src_field::<*mut ColCursorC>(src, CS_OFF_SEG).add(j as usize)).seg;
        let galeaf1: c_int = src_field(src, CS_OFF_GALEAF1);
        if galeaf1 > 0 {
            return r3_c_cseg_gorder_slot(seg, galeaf1 - 1, true);
        }
        if src_field::<c_int>(src, CS_OFF_GPIN_LEAF) >= 0 {
            r3_c_cseg_gorder_slot(seg, col, true)
        } else {
            col
        }
    }
}

unsafe fn ensure_src_cx(
    src: *mut c_void,
    off: usize,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let cx_p = src_field_mut::<*mut HostMemCtx>(src, off);
        if (*cx_p).is_null() {
            check_status(r3_b_allocset_create_try(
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
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe { ensure_src_cx(src, CS_OFF_GCX, c"sift col global order", err) }
}

unsafe fn gexact_cx_impl(
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe { ensure_src_cx(src, CS_OFF_GXCX, c"sift col unit exactness", err) }
}

unsafe fn gorder_view(
    cur: *mut ColCursorC,
    col: c_int,
    want: *const SiftCGOrdWantC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cur` is valid.
    unsafe {
        let seg = (*cur).seg;
        let mut entries = 0u32;
        let mut values = 0u32;
        let mut head = 0u32;
        let mut vtotal = 0u32;
        let mut gends = false;
        check_status(r3_c_cseg_gorder_ends_try(
            seg,
            col,
            &mut entries,
            &mut values,
            &mut head,
            &mut vtotal,
            &mut gends,
            err,
        ))?;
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
                check_status(r3_c_cseg_gorder_seek_try(
                    seg,
                    col,
                    0,
                    values,
                    (*want).lo,
                    false,
                    ptr::null_mut(),
                    &mut a,
                    err,
                ))?;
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
                check_status(r3_c_cseg_gorder_seek_try(
                    seg,
                    col,
                    0,
                    values,
                    (*want).hi,
                    true,
                    ptr::null_mut(),
                    &mut a,
                    err,
                ))?;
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

#[allow(clippy::too_many_arguments)]
unsafe fn gorder_all(
    src: *mut c_void,
    col: c_int,
    grouped: bool,
    npin: c_int,
    pinleaf: *const c_int,
    pinval: *const i64,
    gleaf: &mut c_int,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
    nvals: &mut c_int,
    collid: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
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
            let slot = r3_c_cseg_gorder_slot(seg, col, grouped);
            if slot < 0 {
                return Ok(false);
            }
            let mut entries = 0u32;
            let mut values = 0u32;
            let mut has = false;
            check_status(r3_c_cseg_gorder_info_try(
                seg,
                slot,
                &mut entries,
                &mut values,
                &mut has,
                err,
            ))?;
            if !has && !grouped {
                let mut head = 0u32;
                let mut vtotal = 0u32;
                check_status(r3_c_cseg_gorder_ends_try(
                    seg,
                    slot,
                    &mut entries,
                    &mut values,
                    &mut head,
                    &mut vtotal,
                    &mut has,
                    err,
                ))?;
            }
            if !has || r3_c_cseg_gorder_collation(seg, slot) != collid {
                return Ok(false);
            }
            let gc = r3_c_cseg_gorder_group(seg, slot);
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
                    *nvals = m.min(u) as c_int;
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
    src: *mut c_void,
    col: c_int,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: `src` is valid.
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
                if !r3_c_cseg_gorder_has(seg, a) {
                    continue;
                }
                all = super::ggroups_gfree::seg_gorder_covers_all(
                    seg,
                    a,
                    |_| r3_c_cseg_gorder_grouped_by(seg, a, col),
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

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_gorder_open(
    src: *mut c_void,
    col: c_int,
    rows: c_int,
    npin: c_int,
    pinleaf: *const c_int,
    pinval: *const i64,
    grouped: *mut c_int,
    collid: u32,
    want: *const SiftCGOrdWantC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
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
                let gf = !r3_c_cseg_gorder_has((*segs.add(i)).seg, col);
                (*segs.add(i)).gfree = gf;
                nfree += c_int::from(gf);
            }
            if nfree == nseg {
                nfree = 0;
                for i in 0..nseg as usize {
                    (*segs.add(i)).gfree = false;
                }
            }
            let mut gleaf = -1;
            let mut nv = 0;
            let mut vals = [0i64; SIFT_GORD_PIN_MAX];
            let ok_grp = npin > 0
                && gorder_all(
                    src, col, true, npin, pinleaf, pinval, &mut gleaf, &mut vals, &mut nv, collid,
                    err,
                )?;
            if !ok_grp
                && !gorder_all(
                    src, col, false, npin, pinleaf, pinval, &mut gleaf, &mut vals, &mut nv, collid,
                    err,
                )?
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
                    let gf = !r3_c_cseg_gorder_has((*segs.add(i)).seg, a);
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
                    && !gorder_view(segs.add(i), gorder_slot(src, i as c_int, col), want, err)?
                {
                    return Ok(-1);
                }
            }
            if src_field::<bool>(src, CS_OFF_MEM_PARTIAL) {
                return Ok(-1);
            }
            if !src_field::<bool>(src, CS_OFF_MEM_LOADED) {
                check_status(sift_rs_scan_load_wbuf(src, err))?;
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
                    if !gord_mem_impl(
                        src,
                        col,
                        rows as u64,
                        gleaf,
                        *gpin_vals.add(v as usize),
                        v,
                        collid,
                        err,
                    )? {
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
