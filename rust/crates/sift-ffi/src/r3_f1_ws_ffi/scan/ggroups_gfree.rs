//! `src/col/f1/scan/ggroups.c` and `src/col/f1/scan/gfree.c` live Rust implementation.

use crate::r3_f1_ws_ffi::scan::source::seg_nsb;
use crate::r3_f1_ws_ffi::scan::source::src_field;
use crate::r3_f1_ws_ffi::scan::source::src_field_mut;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip2_f1::{SiftCChunkC, SiftCUnitViewC, SiftColBatchC};
use crate::r3_f1_ws_ffi::abi::{
    r3_a_allocset_create as r3_b_allocset_create_try, sift_host_current_mcxt as r3_c_current_mcxt,
    sift_r3_mcxt_delete,
};
use crate::r3_f1_ws_ffi::scan::gmem::{
    gkept_find_free_impl, gkept_store_free_impl, gkept_use_impl, gord_mem_make_impl,
    gord_mem_rows_impl,
};
use crate::r3_f1_ws_ffi::scan::gorder::gorder_cx_impl;
use crate::r3_f1_ws_ffi::scan::unit::col_nwords;
use crate::r3_f1_ws_ffi::scan::view_mem::sift_rs_scan_load_wbuf;
use crate::r3_f1_ws_ffi::scan::{
    CS_OFF_GB, CS_OFF_GB_GLEAF, CS_OFF_GB_LEAF, CS_OFF_GF_GLEAF, CS_OFF_GF_LEAF, CS_OFF_GF_N,
    CS_OFF_GF_VALS, CS_OFF_GFMEM, CS_OFF_GFSRC, CS_OFF_GPIN_N, CS_OFF_GPIN_VALS, CS_OFF_MEM,
    CS_OFF_MEM_LOADED, CS_OFF_MEM_PARTIAL, CS_OFF_NGB, CS_OFF_NMEM, CS_OFF_NSEG, CS_OFF_SCHEMA,
    CS_OFF_SEG, CSEG_OFF_ENTRY, CSEG_OFF_SBDIR, CSEG_OFF_SCHEMA, ColCursorC, ColGOrdMemC, ColMemC,
    GFreeTokC, GOrdPairC, SIFT_CPOINT_TID_MAXOFF, SIFT_GORD_PIN_MAX, SiftColSBRefC,
    alloc_in_try as r3_b_alloc_in_try, bit_test, check_status, palloc_try as r3_b_palloc_try,
    pfree_try as r3_b_pfree_try, r3_c_cbatch_dead, r3_c_cchunk_decode_try, r3_c_cgord_free_cap,
    r3_c_cgord_mem_cap, r3_c_collate_is_c, r3_c_cseg_decode_unit_leaves_try,
    r3_c_cseg_gorder_group, r3_c_cseg_gorder_group_at_try, r3_c_cseg_gorder_has,
    r3_c_cseg_gorder_info_try, r3_c_cseg_gorder_ngroups, r3_c_cseg_gorder_slot,
    r3_c_cseg_live_rows_try, r3_c_cseg_live_try, r3_c_cseg_unit_fill_try, r3_c_cseg_unit_view_try,
    r3_c_cunit_chunk_try, r3_c_cunit_keys_try, r3_c_gkept_stat_bump,
    repalloc_try as r3_b_repalloc_try,
};
use crate::r3_f1_ws_ffi::wbuf::{SiftSegEntryC, r3_b_cbatch_create_try};

const SIFT_COL_MAX_COLS: usize = 128;
const SIFT_COL_PAD: usize = 64;
const GFREE_HASH: usize = 64;

unsafe extern "C" {
    fn r3_c_damage_data_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct GroupSegC {
    slot: c_int,
    ngroups: u32,
    at: i64,
    head: i64,
    ok: bool,
}

/// C-ABI mirror of `SiftColGroups`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColGroupsC {
    src: *mut c_void,
    desc: bool,
    single: bool,
    only: i64,
    seg: *mut GroupSegC,
    mem: *mut i64,
    memat: i64,
    nmem: u32,
}

#[derive(Copy, Clone)]
struct GOrdSlot {
    pv: *mut GOrdPairC,
    nv: u32,
    capv: u32,
    pn: *mut GOrdPairC,
    nn: u32,
    capn: u32,
}

struct GOrdFree {
    leaf: c_int,
    gleaf: c_int,
    vals: [i64; SIFT_GORD_PIN_MAX],
    hash: [u8; GFREE_HASH],
    slot: [GOrdSlot; SIFT_GORD_PIN_MAX],
}

#[inline]
unsafe fn seg_entry(seg: *const c_void) -> *const SiftSegEntryC {
    // SAFETY: `seg` is valid.
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}

#[inline]
unsafe fn seg_sbdir(seg: *const c_void) -> *const SiftColSBRefC {
    // SAFETY: `seg` is valid.
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SBDIR) as *const *const SiftColSBRefC) }
}

#[inline]
unsafe fn seg_schema(seg: *const c_void) -> *const SiftColSchema {
    // SAFETY: `seg` is valid.
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SCHEMA) as *const *const SiftColSchema) }
}

#[inline]
fn gfree_home(g: i64) -> usize {
    (((g as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64)) >> 58) as usize
}

unsafe fn unit_leaf(
    v: *const SiftCUnitViewC,
    col: c_int,
    c: *mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> Result<*mut i64, SiftStatus> {
    // SAFETY: `v` and `c` are valid.
    unsafe {
        if *(*v).chunk_len.add(col as usize) == 0 {
            return Ok(ptr::null_mut());
        }
        let mut ok = false;
        check_status(r3_c_cunit_chunk_try(v, col, c, &mut ok, err))?;
        if !ok {
            return Ok(ptr::null_mut());
        }
        let mut vp = ptr::null_mut();
        check_status(r3_b_palloc_try(
            ((*c).n as usize + SIFT_COL_PAD / size_of::<i64>()) * size_of::<i64>(),
            &mut vp,
            err,
        ))?;
        check_status(r3_c_cchunk_decode_try(
            c,
            ptr::null(),
            (*c).n,
            vp as *mut i64,
            err,
        ))?;
        Ok(vp as *mut i64)
    }
}

unsafe fn slot_grow(
    a: &mut *mut GOrdPairC,
    cap: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `*a` was allocated with `palloc`/`MemoryContextAlloc`.
    unsafe {
        *cap = (*cap * 2).max(256);
        let mut np = ptr::null_mut();
        check_status(r3_b_repalloc_try(
            *a as *mut c_void,
            *cap as usize * size_of::<GOrdPairC>(),
            &mut np,
            err,
        ))?;
        *a = np as *mut GOrdPairC;
        Ok(())
    }
}

fn gfree_slot(f: &GOrdFree, g: i64) -> c_int {
    let mut h = gfree_home(g);
    while f.hash[h] != 0 {
        let idx = (f.hash[h] - 1) as usize;
        if f.vals[idx] == g {
            return idx as c_int;
        }
        h = (h + 1) % GFREE_HASH;
    }
    -1
}

pub(crate) unsafe fn open_unit_view(
    seg: *mut c_void,
    u: u32,
    err: *mut SiftErrBuf,
) -> Result<SiftCUnitViewC, SiftStatus> {
    // SAFETY: `seg` is valid.
    unsafe {
        let mut view = core::mem::zeroed::<SiftCUnitViewC>();
        let mut ok_view = false;
        check_status(r3_c_cseg_unit_view_try(
            seg,
            u,
            &mut view,
            &mut ok_view,
            err,
        ))?;
        if !ok_view {
            return Err(r3_c_damage_data_try(
                c"invalid column unit: unit does not parse".as_ptr(),
                err,
            ));
        }
        Ok(view)
    }
}

pub(crate) unsafe fn fill_unit_chunk_if_present(
    seg: *mut c_void,
    u: u32,
    view: &SiftCUnitViewC,
    col: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg` and `view` are valid for `col`.
    unsafe {
        let len = *view.chunk_len.add(col as usize);
        if len > 0 {
            check_status(r3_c_cseg_unit_fill_try(
                seg,
                u,
                *view.chunk_off.add(col as usize),
                len,
                err,
            ))?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn seg_gorder_covers_all(
    seg: *mut c_void,
    col: c_int,
    check_group: impl FnOnce(c_int) -> bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `seg` is valid.
    unsafe {
        let slot = r3_c_cseg_gorder_slot(seg, col, true);
        if slot < 0 || !check_group(slot) {
            return Ok(false);
        }
        let (mut entries, mut values, mut has) = (0u32, 0u32, false);
        check_status(r3_c_cseg_gorder_info_try(
            seg,
            slot,
            &mut entries,
            &mut values,
            &mut has,
            err,
        ))?;
        Ok(has && entries == (*seg_entry(seg)).ndocs as u32)
    }
}

unsafe fn gord_load_unit(
    seg: *mut c_void,
    u: u32,
    f: &mut GOrdFree,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `seg` is valid.
    unsafe {
        let ref_u = &*seg_sbdir(seg).add(u as usize);
        let view = open_unit_view(seg, u, err)?;
        let ncols = (*seg_schema(seg)).ncols;
        for col in 0..ncols {
            if col == f.leaf || col == f.gleaf {
                fill_unit_chunk_if_present(seg, u, &view, col, err)?;
            }
        }
        let mut c = core::mem::zeroed::<SiftCChunkC>();
        let mut gc = core::mem::zeroed::<SiftCChunkC>();
        let mut kp = ptr::null_mut();
        let mut lp = ptr::null_mut();
        check_status(r3_b_palloc_try(
            ref_u.nrows.max(1) as usize * size_of::<u64>(),
            &mut kp,
            err,
        ))?;
        check_status(r3_b_palloc_try(
            col_nwords(ref_u.nrows).max(1) * size_of::<u64>(),
            &mut lp,
            err,
        ))?;
        let keys = kp as *mut u64;
        let live = lp as *mut u64;
        let mut val = ptr::null_mut();
        let mut gvals = ptr::null_mut();
        let body = (|| -> Result<bool, SiftStatus> {
            val = unit_leaf(&view, f.leaf, &mut c, err)?;
            if f.gleaf >= 0 {
                gvals = unit_leaf(&view, f.gleaf, &mut gc, err)?;
            }
            check_status(r3_c_cunit_keys_try(&view, ref_u.id, keys, err))?;
            check_status(r3_c_cseg_live_try(seg, u, live, err))?;
            for r in 0..ref_u.nrows {
                if !bit_test(live, r) {
                    continue;
                }
                let kr = *keys.add(r as usize);
                if bit_test(c.ovf, r)
                    || (kr & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF
                    || bit_test(gc.ovf, r)
                {
                    return Ok(false);
                }
                let si = if f.gleaf >= 0 {
                    if gvals.is_null() || bit_test(gc.nulls, r) {
                        continue;
                    }
                    let at = gfree_slot(f, *gvals.add(r as usize));
                    if at < 0 {
                        continue;
                    }
                    at as usize
                } else {
                    0
                };
                let sl = &mut f.slot[si];
                let p = GOrdPairC {
                    key: if !val.is_null() {
                        *val.add(r as usize)
                    } else {
                        0
                    },
                    tid: kr,
                };
                if val.is_null() || bit_test(c.nulls, r) {
                    if sl.nn == sl.capn {
                        slot_grow(&mut sl.pn, &mut sl.capn, err)?;
                    }
                    *sl.pn.add(sl.nn as usize) = p;
                    sl.nn += 1;
                } else {
                    if sl.nv == sl.capv {
                        slot_grow(&mut sl.pv, &mut sl.capv, err)?;
                    }
                    *sl.pv.add(sl.nv as usize) = p;
                    sl.nv += 1;
                }
            }
            Ok(true)
        })();
        let _ = r3_b_pfree_try(kp, err);
        let _ = r3_b_pfree_try(lp, err);
        if !val.is_null() {
            let _ = r3_b_pfree_try(val as *mut c_void, err);
        }
        if !gvals.is_null() {
            let _ = r3_b_pfree_try(gvals as *mut c_void, err);
        }
        body
    }
}

pub(crate) unsafe fn gord_free_group_values_impl(
    seg: *mut c_void,
    gcol: c_int,
    vals: *mut i64,
    n: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `seg`, `vals`, `n` are valid.
    unsafe {
        let nsb = seg_nsb(seg);
        for u in 0..nsb {
            let ref_u = &*seg_sbdir(seg).add(u as usize);
            let view = open_unit_view(seg, u, err)?;
            fill_unit_chunk_if_present(seg, u, &view, gcol, err)?;
            let mut c = core::mem::zeroed::<SiftCChunkC>();
            let mut lp = ptr::null_mut();
            check_status(r3_b_palloc_try(
                col_nwords(ref_u.nrows).max(1) * size_of::<u64>(),
                &mut lp,
                err,
            ))?;
            let live = lp as *mut u64;
            let mut val = ptr::null_mut();
            let body = (|| -> Result<bool, SiftStatus> {
                val = unit_leaf(&view, gcol, &mut c, err)?;
                check_status(r3_c_cseg_live_try(seg, u, live, err))?;
                for r in 0..ref_u.nrows {
                    if bit_test(live, r) {
                        if val.is_null() || bit_test(c.nulls, r) || bit_test(c.ovf, r) {
                            return Ok(false);
                        }
                        *vals.add(*n as usize) = *val.add(r as usize);
                        *n += 1;
                    }
                }
                Ok(true)
            })();
            let _ = r3_b_pfree_try(lp, err);
            if !val.is_null() {
                let _ = r3_b_pfree_try(val as *mut c_void, err);
            }
            if !body? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

unsafe fn gfree_loaded(src: *const c_void, leaf: c_int, gleaf: c_int) -> bool {
    // SAFETY: `src` is valid.
    unsafe {
        if !src_field::<bool>(src, CS_OFF_GFSRC)
            || src_field::<c_int>(src, CS_OFF_GF_LEAF) != leaf
            || src_field::<c_int>(src, CS_OFF_GF_GLEAF) != gleaf
        {
            return false;
        }
        if gleaf < 0 {
            return true;
        }
        let gfn: c_int = src_field(src, CS_OFF_GF_N);
        if gfn != src_field::<c_int>(src, CS_OFF_GPIN_N) {
            return false;
        }
        let a = core::slice::from_raw_parts(
            (src as *const u8).add(CS_OFF_GF_VALS) as *const i64,
            gfn as usize,
        );
        let b = core::slice::from_raw_parts(
            (src as *const u8).add(CS_OFF_GPIN_VALS) as *const i64,
            gfn as usize,
        );
        a == b
    }
}

unsafe fn gfree_open(
    src: *mut c_void,
    leaf: c_int,
    gleaf: c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        let tok = crate::r3_f1_ws_ffi::palloc_typed::<GFreeTokC>(nseg.max(1) as usize, err)?;
        let _tp = tok.cast::<c_void>();
        let mut n = 0;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                let mut live = 0u64;
                check_status(r3_c_cseg_live_rows_try((*c).seg, &mut live, err))?;
                *tok.add(n as usize) = GFreeTokC {
                    seg_gen: (*seg_entry((*c).seg)).seg_gen,
                    live,
                };
                n += 1;
            }
        }
        let gpin_n: c_int = src_field(src, CS_OFF_GPIN_N);
        let gpin_vals = (src as *const u8).add(CS_OFF_GPIN_VALS) as *const i64;
        let gfmem = src_field_mut::<*mut ColGOrdMemC>(src, CS_OFF_GFMEM);
        let mut hit = [false; SIFT_GORD_PIN_MAX];
        let mut all = true;
        for (v, hit_v) in hit.iter_mut().enumerate().take(gpin_n as usize) {
            let gval = if gleaf >= 0 { *gpin_vals.add(v) } else { 0 };
            let k = gkept_find_free_impl(src, leaf, gleaf, gval, tok, n);
            if !k.is_null() {
                *hit_v = true;
                r3_c_gkept_stat_bump(0);
                *gfmem.add(v) = gkept_use_impl(src, k, err)?;
            } else {
                all = false;
            }
        }
        let mut tmp: *mut HostMemCtx = ptr::null_mut();
        let mut f = GOrdFree {
            leaf,
            gleaf,
            vals: [0; SIFT_GORD_PIN_MAX],
            hash: [0; GFREE_HASH],
            slot: [GOrdSlot {
                pv: ptr::null_mut(),
                nv: 0,
                capv: 0,
                pn: ptr::null_mut(),
                nn: 0,
                capn: 0,
            }; SIFT_GORD_PIN_MAX],
        };
        if !all {
            check_status(r3_b_allocset_create_try(
                r3_c_current_mcxt(),
                c"sift cache unordered segment rows".as_ptr(),
                &mut tmp,
                err,
            ))?;
            for i in 0..gpin_n as usize {
                let pv_val = *gpin_vals.add(i);
                f.vals[i] = pv_val;
                let mut h = gfree_home(pv_val);
                while f.hash[h] != 0 {
                    h = (h + 1) % GFREE_HASH;
                }
                f.hash[h] = (i + 1) as u8;
                let mut p1 = ptr::null_mut();
                let mut p2 = ptr::null_mut();
                check_status(r3_b_alloc_in_try(tmp, size_of::<GOrdPairC>(), &mut p1, err))?;
                check_status(r3_b_alloc_in_try(tmp, size_of::<GOrdPairC>(), &mut p2, err))?;
                f.slot[i].pv = p1 as *mut GOrdPairC;
                f.slot[i].pn = p2 as *mut GOrdPairC;
                f.slot[i].capv = 1;
                f.slot[i].capn = 1;
            }
            for i in 0..nseg as usize {
                let c = segs.add(i);
                if !(*c).gfree {
                    continue;
                }
                let nsb = seg_nsb((*c).seg);
                for u in 0..nsb {
                    if !gord_load_unit((*c).seg, u, &mut f, err)? {
                        sift_r3_mcxt_delete(tmp);
                        return Ok(false);
                    }
                }
            }
        }
        for (v, &was_hit) in hit.iter().enumerate().take(gpin_n as usize) {
            if !was_hit {
                let gcx = gorder_cx_impl(src, err)?;
                let mut cx = ptr::null_mut();
                check_status(r3_b_allocset_create_try(
                    gcx,
                    c"sift cache unordered segment order".as_ptr(),
                    &mut cx,
                    err,
                ))?;
                let sl = &f.slot[v];
                let gval = if gleaf >= 0 { *gpin_vals.add(v) } else { 0 };
                let g = gord_mem_make_impl(leaf, gleaf, gval, cx, sl.pv, sl.nv, sl.pn, sl.nn, err)?;
                r3_c_gkept_stat_bump(2);
                gkept_store_free_impl(src, cx, g, leaf, gleaf, gval, tok, n, v as c_int, err)?;
            }
        }
        if !tmp.is_null() {
            sift_r3_mcxt_delete(tmp);
        }
        *src_field_mut::<bool>(src, CS_OFF_GFSRC) = true;
        *src_field_mut::<c_int>(src, CS_OFF_GF_LEAF) = leaf;
        *src_field_mut::<c_int>(src, CS_OFF_GF_GLEAF) = gleaf;
        *src_field_mut::<c_int>(src, CS_OFF_GF_N) = gpin_n;
        ptr::copy_nonoverlapping(
            gpin_vals,
            src_field_mut::<i64>(src, CS_OFF_GF_VALS),
            gpin_n as usize,
        );
        Ok(true)
    }
}

pub(crate) unsafe fn gord_mem_load_impl(
    src: *mut c_void,
    leaf: c_int,
    gleaf: c_int,
    rows: u64,
    collid: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let cx = gorder_cx_impl(src, err)?;
        let schema: *const SiftColSchema = src_field(src, CS_OFF_SCHEMA);
        let direct = (*(*schema).cols.add(leaf as usize)).store == SIFT_COLS_INT
            && (gleaf < 0 || (*(*schema).cols.add(gleaf as usize)).store == SIFT_COLS_INT);
        if direct {
            if gfree_loaded(src, leaf, gleaf) {
                return Ok(true);
            }
        } else if src_field::<c_int>(src, CS_OFF_NGB) > 0
            && src_field::<c_int>(src, CS_OFF_GB_LEAF) == leaf
            && src_field::<c_int>(src, CS_OFF_GB_GLEAF) == gleaf
        {
            return Ok(true);
        }
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        let mut free_rows = 0u64;
        let mut units = 0u32;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).gfree {
                free_rows += (*seg_entry((*c).seg)).ndocs;
                units += seg_nsb((*c).seg);
            }
        }
        let is_str = (*(*schema).cols.add(leaf as usize)).store != SIFT_COLS_INT;
        let non_c = collid != 0 && !r3_c_collate_is_c(collid);
        if free_rows > r3_c_cgord_free_cap(is_str)
            || free_rows + gord_mem_rows_impl(src) > r3_c_cgord_mem_cap(non_c, rows)
        {
            return Ok(false);
        }
        if direct {
            return gfree_open(src, leaf, gleaf, err);
        }
        *src_field_mut::<c_int>(src, CS_OFF_GB_LEAF) = leaf;
        *src_field_mut::<c_int>(src, CS_OFF_GB_GLEAF) = gleaf;
        *src_field_mut::<c_int>(src, CS_OFF_NGB) = 0;
        *src_field_mut::<bool>(src, CS_OFF_GFSRC) = false;
        let mut want = [false; SIFT_COL_MAX_COLS];
        want[leaf as usize] = true;
        if gleaf >= 0 {
            want[gleaf as usize] = true;
        }
        let mut gbp = ptr::null_mut();
        check_status(r3_b_alloc_in_try(
            cx,
            (units as usize + 1) * size_of::<*mut SiftColBatchC>(),
            &mut gbp,
            err,
        ))?;
        let gb = gbp as *mut *mut SiftColBatchC;
        *src_field_mut::<*mut *mut SiftColBatchC>(src, CS_OFF_GB) = gb;
        let mut ngb = 0usize;
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if !(*c).gfree {
                continue;
            }
            let nsb = seg_nsb((*c).seg);
            for u in 0..nsb {
                let mut b = ptr::null_mut();
                check_status(r3_b_cbatch_create_try(
                    cx,
                    seg_schema((*c).seg),
                    &mut b,
                    err,
                ))?;
                check_status(r3_c_cseg_decode_unit_leaves_try(
                    (*c).seg,
                    u,
                    want.as_ptr(),
                    b,
                    err,
                ))?;
                *gb.add(ngb) = b;
                ngb += 1;
            }
        }
        *src_field_mut::<c_int>(src, CS_OFF_NGB) = ngb as c_int;
        Ok(true)
    }
}

unsafe fn seg_head(
    c: *mut SiftColGroupsC,
    s: *mut GroupSegC,
    j: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `c` and `s` are valid.
    unsafe {
        (*s).ok = (*s).at >= 0 && (*s).at < (*s).ngroups as i64;
        if (*s).ok {
            let segs: *mut ColCursorC = src_field((*c).src, CS_OFF_SEG);
            let mut vs = 0u32;
            let mut ve = 0u32;
            let mut ns = 0u32;
            let mut ne = 0u32;
            check_status(r3_c_cseg_gorder_group_at_try(
                (*segs.add(j)).seg,
                (*s).slot,
                (*s).at as u32,
                &mut (*s).head,
                &mut vs,
                &mut ve,
                &mut ns,
                &mut ne,
                err,
            ))?;
        }
        Ok(())
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_gorder_groups_open(
    src: *mut c_void,
    gcol: c_int,
    kcol: c_int,
    only: *const i64,
    desc: bool,
    cxt: *mut HostMemCtx,
    out: *mut *mut SiftColGroupsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let res = (|| -> Result<*mut SiftColGroupsC, SiftStatus> {
            let nseg: c_int = src_field(src, CS_OFF_NSEG);
            let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
            let mut freerows = 0u64;
            let mut nfree = 0;
            for j in 0..nseg as usize {
                let seg = (*segs.add(j)).seg;
                if !r3_c_cseg_gorder_has(seg, kcol) {
                    nfree += 1;
                    freerows += (*seg_entry(seg)).ndocs;
                    continue;
                }
                if !seg_gorder_covers_all(
                    seg,
                    kcol,
                    |slot| r3_c_cseg_gorder_group(seg, slot) == gcol,
                    err,
                )? {
                    return Ok(ptr::null_mut());
                }
            }
            if nfree == nseg
                || freerows > r3_c_cgord_free_cap(false)
                || src_field::<bool>(src, CS_OFF_MEM_PARTIAL)
            {
                return Ok(ptr::null_mut());
            }
            if !src_field::<bool>(src, CS_OFF_MEM_LOADED) {
                check_status(sift_rs_scan_load_wbuf(src, err))?;
            }
            let mut memrows = freerows;
            let nmem: c_int = src_field(src, CS_OFF_NMEM);
            let mem: *const ColMemC = src_field(src, CS_OFF_MEM);
            for i in 0..nmem as usize {
                let b = &*(*mem.add(i)).b;
                let gv = &*b.col.add(gcol as usize);
                for r in 0..b.nrows {
                    if !r3_c_cbatch_dead(b, r) && (bit_test(gv.ovf, r) || bit_test(gv.nulls, r)) {
                        return Ok(ptr::null_mut());
                    }
                }
                memrows += b.nrows as u64;
            }
            let c = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<SiftColGroupsC>(cxt, 1, err)?;
            (*c).src = src;
            (*c).desc = desc;
            if !only.is_null() {
                (*c).single = true;
                (*c).only = *only;
                return Ok(c);
            }
            let sp = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<GroupSegC>(
                cxt,
                nseg.max(1) as usize,
                err,
            )?
            .cast::<c_void>();
            (*c).seg = sp as *mut GroupSegC;
            for j in 0..nseg as usize {
                let seg = (*segs.add(j)).seg;
                if !r3_c_cseg_gorder_has(seg, kcol) {
                    continue;
                }
                let s = (*c).seg.add(j);
                (*s).slot = r3_c_cseg_gorder_slot(seg, kcol, true);
                (*s).ngroups = r3_c_cseg_gorder_ngroups(seg, (*s).slot);
                (*s).at = if desc { (*s).ngroups as i64 - 1 } else { 0 };
                seg_head(c, s, j, err)?;
            }
            if memrows > 0 {
                let mp = crate::flip5_agg_exec::sift_host_alloc_huge(
                    cxt,
                    memrows as usize * size_of::<i64>(),
                    0,
                    false,
                    err,
                );
                if mp.is_null() {
                    return Err(SiftStatus::ErrOom);
                }
                let mb = mp as *mut i64;
                (*c).mem = mb;
                let mut m = 0u64;
                for i in 0..nmem as usize {
                    let b = &*(*mem.add(i)).b;
                    let gv = &*b.col.add(gcol as usize);
                    for r in 0..b.nrows {
                        if !r3_c_cbatch_dead(b, r) {
                            *mb.add(m as usize) = *gv.key.add(r as usize);
                            m += 1;
                        }
                    }
                }
                for j in 0..nseg as usize {
                    let seg = (*segs.add(j)).seg;
                    if !r3_c_cseg_gorder_has(seg, kcol)
                        && !gord_free_group_values_impl(seg, gcol, mb, &mut m, err)?
                    {
                        return Ok(ptr::null_mut());
                    }
                }
                core::slice::from_raw_parts_mut(mb, m as usize).sort_unstable();
                let mut uniq = 0u32;
                for i in 0..m as usize {
                    let v = *mb.add(i);
                    if uniq == 0 || *mb.add(uniq as usize - 1) != v {
                        *mb.add(uniq as usize) = v;
                        uniq += 1;
                    }
                }
                (*c).nmem = uniq;
                (*c).memat = if desc { uniq as i64 - 1 } else { 0 };
            }
            Ok(c)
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

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_gorder_groups_next(
    c: *mut SiftColGroupsC,
    group: *mut i64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        if (*c).single {
            *group = (*c).only;
            (*c).single = false;
            *out = true;
            return SiftStatus::Ok;
        }
        if (*c).seg.is_null() {
            *out = false;
            return SiftStatus::Ok;
        }
        let nseg: c_int = src_field((*c).src, CS_OFF_NSEG);
        let desc = (*c).desc;
        let step = if desc { -1i64 } else { 1i64 };
        let mut have = false;
        let mut best = 0i64;
        for j in 0..nseg as usize {
            let s = &*(*c).seg.add(j);
            if s.ok && (!have || if desc { s.head > best } else { s.head < best }) {
                best = s.head;
                have = true;
            }
        }
        if (*c).memat >= 0 && (*c).memat < (*c).nmem as i64 {
            let mv = *(*c).mem.add((*c).memat as usize);
            if !have || if desc { mv > best } else { mv < best } {
                best = mv;
                have = true;
            }
        }
        if !have {
            *out = false;
            return SiftStatus::Ok;
        }
        for j in 0..nseg as usize {
            let s = (*c).seg.add(j);
            if (*s).ok && (*s).head == best {
                (*s).at += step;
                if let Err(st) = seg_head(c, s, j, err) {
                    return st;
                }
            }
        }
        if (*c).memat >= 0
            && (*c).memat < (*c).nmem as i64
            && *(*c).mem.add((*c).memat as usize) == best
        {
            (*c).memat += step;
        }
        *group = best;
        *out = true;
        SiftStatus::Ok
    }
}
