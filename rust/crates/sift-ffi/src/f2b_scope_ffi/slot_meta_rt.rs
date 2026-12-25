//! Pure-Rust slot metadata, zone/gdir/DV/col-delta/exclusion caching, and
//! manifest slot loading runtime (replaces part 2 of `src/col/f2/scope/slot.c`).

#![allow(private_interfaces)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftStatus;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PCUBE_KIND, SIFT_ZONE_NONE};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::{sift_f2s_without_absorbed, sift_pg_manifest_read_parts};
use super::cfg_structs::{CF2Store, CPreaggPartPrefix, CScopeCfgFull, sift_pg_preagg_part_open};
use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_mcxt_of};
use super::dims_ent_slot_ffi::{
    sift_rs_f2b_extract_replaced_rows, sift_rs_f2b_match_single_day_meas,
};
use super::dims_slot_ent_ffi::sift_rs_f2b_single_day_time;
use super::ent_rt::sift_f2s_parts_add;
use super::over_core::CSiftMeasMask;
use super::over_rt::sift_f2s_unseen_rows;
use super::pg_leaf::{sift_pg_invariant_fail, sift_pg_mcxt_switch, sift_pg_part_read_sec_bytes};
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts, CScopeSlot};
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_rt::{
    sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put, sift_f2s_slot_leaf_exact,
};
use super::store_structs::{CGenMap, CManifestRead, CSiftPart};
use super::w5a_structs::{
    CPlanSnapshot, CScopeExcl, CScopeSlotFull, CSiftZone, OFF_PARTS_CD, OFF_PARTS_CD_SLOT,
    OFF_PARTS_LIVE_OVERLAY, OFF_PARTS_PX_BUILT, OFF_PARTS_PX_PART, OFF_PARTS_XC, OFF_PARTS_XCACHE,
    OFF_PARTS_XCX, OFF_PARTS_XSCRATCH, ensure_parts_cx, parts_field, sift_pg_phase_visit_w5a,
    sift_pg_w5a_build_col_map, sift_pg_w5a_cdi_changes, sift_pg_w5a_cdi_snapshot_map,
    sift_pg_w5a_col_map_info, sift_pg_w5a_corrupt, sift_pg_w5a_dv_granule,
    sift_pg_w5a_dv_read_stream, sift_pg_w5a_dv_visible_rows, sift_pg_w5a_inc_gdir_loads,
    sift_pg_w5a_note_window, sift_pg_w5a_pag_single_day_check, sift_pg_w5a_part_granule_dir,
    sift_pg_w5a_part_open_desc, sift_pg_w5a_part_read_nonnull_rows, sift_pg_w5a_part_section,
    sift_pg_w5a_seg_corrupt, sift_pg_w5a_xid_cache_init, slot_part_open,
};

const SIFT_F2S_EXCL_SLOTS: usize = 16;
const SIFT_GDESC_PREAGG_SKIP: u16 = 32;
const SIFT_SMETA_L2_ONLY: u32 = 1 << 22;
const SLOT_BATCH_MAX_GRANS: u32 = 64;
const SEC_GRANULE_DIR: u16 = 2;
const SEC_ZONES: u16 = 512;

unsafe extern "C" {
    fn sift_smonth_merge_cube(
        t: *mut c_void,
        shape: SiftScopeShapeC,
        month_id: i32,
        c: *const SiftScopeCubeAccC,
        map: *const c_void,
    );
    fn sift_sday_merge_cube(
        t: *mut c_void,
        shape: SiftScopeShapeC,
        day_id: i32,
        c: *const SiftScopeCubeAccC,
        map: *const c_void,
    );
}

fn union_u16(a: &[u16], b: &[u16], out: &mut [u16]) -> u32 {
    let (mut i, mut j, mut k) = (0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() && k < out.len() {
        let v = if a[i] < b[j] {
            let x = a[i];
            i += 1;
            x
        } else if b[j] < a[i] {
            let x = b[j];
            j += 1;
            x
        } else {
            let x = a[i];
            i += 1;
            j += 1;
            x
        };
        if k == 0 || out[k - 1] != v {
            out[k] = v;
            k += 1;
        }
    }
    for &x in &a[i..] {
        if k >= out.len() {
            break;
        }
        if k == 0 || out[k - 1] != x {
            out[k] = x;
            k += 1;
        }
    }
    for &x in &b[j..] {
        if k >= out.len() {
            break;
        }
        if k == 0 || out[k - 1] != x {
            out[k] = x;
            k += 1;
        }
    }
    k as u32
}

unsafe fn slot_preagg(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> *const CPreaggPart {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if !s.preagg_read {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let mut pp: *const CPreaggPartPrefix = ptr::null();
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_preagg_part_open((*p_ptr).rel, part, &mut pp, eb)
            })
        };
        s.preagg = pp.cast();
        s.preagg_read = true;
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    s.preagg
}

unsafe fn nonnull_rows(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    out: *mut u16,
) -> u32 {
    if !unsafe { sift_f2s_slot_excl(p_ptr, s_ptr) } {
        return 0;
    }
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let gd = unsafe { &*sift_f2s_slot_gdir(p_ptr, s_ptr).add(g as usize) };
    let ez = unsafe { *s.excl_zones.add(g as usize) };
    if ez.nnull == u32::from(gd.nrows) {
        return 0;
    }
    if ez.nnull == 0 {
        for i in 0..u32::from(gd.nrows) {
            unsafe { *out.add(i as usize) = i as u16 };
        }
        return u32::from(gd.nrows);
    }
    let phys = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, (*p_ptr).excl_leaf) };
    let mut n = 0u16;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            let xcx = match ensure_parts_cx(p_ptr, OFF_PARTS_XCX, c"sift scope exclusion", eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            let old = sift_pg_mcxt_switch(xcx);
            let rs = sift_pg_w5a_part_read_nonnull_rows(
                (*p_ptr).rel,
                s.part,
                gd,
                phys,
                out,
                SIFT_GRANULE_ROWS as u32,
                &mut n,
                eb,
            );
            let _ = sift_pg_mcxt_switch(old);
            let _ = sift_host_pg_mcxt_reset(xcx.cast(), eb);
            rs
        });
    }
    u32::from(n)
}

unsafe fn granule_excl_mode(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    rows: *mut *const u16,
    for_summary: bool,
) -> u32 {
    unsafe { sift_pg_phase_visit_w5a(6) };
    let p = unsafe { &*p_ptr };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let slot = unsafe { s_ptr.offset_from(p.s) as i32 };
    let xcache = unsafe { parts_field::<CScopeExcl>(p_ptr, OFF_PARTS_XCACHE) };
    let idx = ((g as usize) + 5 * (slot as usize) + usize::from(for_summary)) % SIFT_F2S_EXCL_SLOTS;
    let x = unsafe { &mut *xcache.add(idx) };
    if x.slot == slot && x.g == g && x.for_summary == for_summary && x.view == p.view {
        unsafe { *rows = x.rows };
        return x.n;
    }
    let gr = SIFT_GRANULE_ROWS;
    let p_cx = unsafe { sift_pg_mcxt_of(p_ptr.cast()) };
    let xscr_slot = unsafe { parts_field::<*mut u16>(p_ptr, OFF_PARTS_XSCRATCH) };
    if unsafe { *xscr_slot }.is_null() {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let ptr = sift_host_alloc(p_cx.cast(), ptr::null_mut(), 3 * gr * 2, 0, false, eb)
                    .cast::<u16>();
                if ptr.is_null() {
                    return SiftStatus::ErrOom;
                }
                *xscr_slot = ptr;
                SiftStatus::Ok
            });
        }
    }
    let dead = unsafe { *xscr_slot };
    let gone = unsafe { dead.add(gr) };
    let out_buf = unsafe { gone.add(gr) };
    let mut nd = 0u32;
    let dg = unsafe { sift_f2s_slot_dv(p_ptr, s_ptr, g) };
    if !dg.is_null() {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_w5a_dv_visible_rows(dg, p.snap, dead, gr as u32, &mut nd, eb)
            });
        }
    }
    let nn = if p.excl_leaf >= 0 && (!for_summary || slot >= p.n || p.need_summary_excl) {
        unsafe { nonnull_rows(p_ptr, s_ptr, g, gone) }
    } else {
        0
    };
    let mut xn = unsafe {
        union_u16(
            core::slice::from_raw_parts(dead, nd as usize),
            core::slice::from_raw_parts(gone, nn as usize),
            core::slice::from_raw_parts_mut(out_buf, gr),
        )
    };
    if xn > gr as u32 {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_invariant_fail(c"scope entity: excluded rows exceed granule".as_ptr(), eb)
            });
        }
    }
    xn = unsafe { sift_f2s_unseen_rows(p_ptr, s_ptr, g, out_buf, xn) };
    if s.nreplaced > 0 {
        let nr = unsafe {
            sift_rs_f2b_extract_replaced_rows(s.replaced, s.nreplaced, g, dead, gr as u32)
        };
        xn = unsafe {
            union_u16(
                core::slice::from_raw_parts(out_buf, xn as usize),
                core::slice::from_raw_parts(dead, nr as usize),
                core::slice::from_raw_parts_mut(gone, gr),
            )
        };
        unsafe { ptr::copy_nonoverlapping(gone, out_buf, xn as usize) };
    }
    if for_summary {
        xn = unsafe { sift_f2s_without_absorbed(p_ptr.cast(), s_ptr.cast(), g, out_buf, xn) };
    }
    x.n = xn;
    unsafe {
        if !x.rows.is_null() {
            sift_host_free(x.rows.cast());
        }
        pg_rs_call(p.rel, |eb| {
            let rp = sift_host_alloc(
                p_cx.cast(),
                ptr::null_mut(),
                (xn.max(1) as usize) * 2,
                0,
                false,
                eb,
            )
            .cast::<u16>();
            if rp.is_null() {
                return SiftStatus::ErrOom;
            }
            if xn > 0 {
                ptr::copy_nonoverlapping(out_buf, rp, xn as usize);
            }
            x.rows = rp;
            SiftStatus::Ok
        });
    }
    x.slot = slot;
    x.g = g;
    x.for_summary = for_summary;
    x.view = p.view;
    unsafe { *rows = x.rows };
    x.n
}

/// Replaces `sift_f2s_granule_excl` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_granule_excl(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    rows: *mut *const u16,
) -> u32 {
    unsafe { granule_excl_mode(p, s, g, rows, false) }
}

/// Replaces `sift_f2s_granule_gone` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_granule_gone(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    rows: *mut *const u16,
) -> u32 {
    unsafe { granule_excl_mode(p, s, g, rows, true) }
}

/// Replaces `sift_f2s_preagg_single_day` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_preagg_single_day(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut c_void,
    days: *mut c_void,
) -> bool {
    let p = unsafe { &*p_ptr };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    if p.excl_leaf >= 0
        || !p.predicate.is_null()
        || sc.shape.ndims != 0
        || sc.shape.nrollups != 0
        || (CSiftMeasMask {
            w: sc.shape.bin_meas.w,
        })
        .any()
        || sc.shape.ndsets != 0
        || !sc.map_meas.is_null()
        || !sc.list_meas.is_null()
        || sc.path_meas.any()
        || (s.d.ext_flags & SIFT_PART_EXT_PREAGG) == 0
    {
        return false;
    }
    let gdir = unsafe { sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
    if (unsafe { (*gdir).flags } & SIFT_GDESC_PREAGG_SKIP) != 0 {
        return false;
    }
    let (mut tmin, mut tmax, mut day_id, mut month_id) = (0i64, 0i64, 0i32, 0i32);
    if sc.time_leaf >= 0 {
        let tz = unsafe { sift_f2s_slot_zone(p_ptr, s_ptr, sc.time_leaf, g) };
        if !unsafe {
            sift_rs_f2b_single_day_time(
                tz.flags,
                tz.nnull,
                tz.min,
                tz.max,
                sc.time_unit,
                &mut tmin,
                &mut tmax,
                &mut day_id,
                &mut month_id,
            )
        } {
            return false;
        }
    }
    let pp_ptr = unsafe { slot_preagg(p_ptr, s_ptr) };
    if pp_ptr.is_null() {
        return false;
    }
    let pp = unsafe { &*pp_ptr };
    let mut cube = -1i32;
    for k in 0..usize::from(pp.ncubes) {
        if (pp.cube[k].flags & SIFT_PCUBE_KIND) == 0 && pp.cube[k].ndims == 0 {
            cube = k as i32;
            break;
        }
    }
    if cube < 0 {
        return false;
    }
    let nm = usize::from(sc.shape.nmeas).min(128);
    let mut sphys = [0i32; 128];
    let mut m_idx = [0i32; 128];
    for m in 0..nm {
        let ph = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, sc.meas_leaf[m]) };
        if ph < 0 || !unsafe { sift_f2s_slot_leaf_exact(p_ptr, s_ptr, ph) } {
            return false;
        }
        sphys[m] = ph;
    }
    let cd = &pp.cube[cube as usize];
    if !unsafe {
        sift_rs_f2b_match_single_day_meas(
            sphys.as_ptr(),
            u32::from(sc.shape.nmeas),
            cd.meas_leaf.as_ptr(),
            u32::from(cd.nmeasures),
            m_idx.as_mut_ptr(),
        )
    } {
        return false;
    }
    let (mut row_count, mut ok) = (0u64, false);
    unsafe {
        pg_rs_call(p.rel, |eb| {
            sift_pg_w5a_pag_single_day_check(
                p.rel,
                pp_ptr,
                cube,
                g,
                m_idx.as_ptr(),
                sc.shape.nmeas as i32,
                &sc.shape,
                &mut row_count,
                (*all).leaf,
                &mut ok,
                eb,
            )
        });
    }
    if !ok {
        return false;
    }
    unsafe {
        (*all).row_count = row_count;
        (*all).has_time = sc.time_leaf >= 0;
        (*all).time_min = tmin;
        (*all).time_max = tmax;
        if sc.time_leaf >= 0 {
            sift_smonth_merge_cube(months.cast(), sc.shape, month_id, all, ptr::null());
            sift_sday_merge_cube(days.cast(), sc.shape, day_id, all, ptr::null());
        }
    }
    true
}

/// Replaces `sift_f2s_slot_gdir` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_gdir(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
) -> *const CSiftGranuleDesc {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.gdir.is_null() {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        s.count = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules };
        let mut gd: *const CSiftGranuleDesc = ptr::null();
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_part_granule_dir((*p_ptr).rel, part, &mut gd, eb)
            })
        };
        s.gdir = gd.cast_mut();
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    s.gdir
}

/// Replaces `sift_f2s_slot_gdesc` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_gdesc(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CSiftGranuleDesc {
    unsafe { sift_pg_phase_visit_w5a(7) };
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.scan.is_null() {
        return unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr).add(g as usize) };
    }
    if g < s.first || g >= s.first + s.count {
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let sec = unsafe { sift_pg_w5a_part_section(part, SEC_GRANULE_DIR) };
        let part_ng = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules };
        let gsz = size_of::<CSiftGranuleDesc>() as u64;
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                if sec.is_null()
                    || part_ng < s.phys_first + s.ng
                    || (*sec).len != u64::from(part_ng) * gsz
                    || g >= s.end
                {
                    return sift_pg_w5a_seg_corrupt(
                        (*p_ptr).rel,
                        s.part_gen,
                        c"The granule directory does not hold granule.".as_ptr(),
                        eb,
                    );
                }
                if s.count != 0 {
                    sift_pg_w5a_note_window(s.scan);
                }
                let rs = sift_host_pg_mcxt_reset(s.window.cast(), eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                s.zones = ptr::null_mut();
                s.first = g;
                s.count = (s.end - g).min(SLOT_BATCH_MAX_GRANS);
                let bytes = (s.count as usize) * size_of::<CSiftGranuleDesc>();
                let buf = sift_host_alloc(s.window.cast(), ptr::null_mut(), bytes, 0, false, eb)
                    .cast::<CSiftGranuleDesc>();
                if buf.is_null() {
                    return SiftStatus::ErrOom;
                }
                s.gdir = buf;
                let rs = sift_pg_part_read_sec_bytes(
                    (*p_ptr).rel,
                    part,
                    sec,
                    u64::from(g) * gsz,
                    bytes as u64,
                    buf.cast(),
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
                if g == 0 {
                    sift_pg_w5a_inc_gdir_loads();
                }
                SiftStatus::Ok
            });
        }
    }
    unsafe { s.gdir.add((g - s.first) as usize) }
}

/// Replaces `sift_f2s_slot_phys` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_phys(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
) -> i32 {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if !s.map_read {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let mut mp: *mut c_void = ptr::null_mut();
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_build_col_map((*p_ptr).store.cast(), (*p_ptr).rel, part, &mut mp, eb)
            });
        }
        s.map = mp;
        s.map_read = true;
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    let mut phys = leaf;
    unsafe { sift_pg_w5a_col_map_info(s.map, leaf, &mut phys, ptr::null_mut(), ptr::null_mut()) };
    phys
}

unsafe fn slot_col_zones(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    phys: i32,
) -> *mut CSiftZone {
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    let cx = if !s.window.is_null() {
        s.window
    } else {
        unsafe { sift_pg_mcxt_of(p_ptr.cast()) }
    };
    let part_hdr = unsafe { &(*part.cast::<CSiftPart>()).hdr };
    let part_ng = part_hdr.ngranules;
    let ncols = part_hdr.ncols as usize;
    let zsz = size_of::<CSiftZone>();
    let len = (if !s.window.is_null() {
        s.count
    } else {
        part_ng
    } as usize)
        * zsz;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            if s.zones.is_null() {
                let z = sift_host_alloc(
                    cx.cast(),
                    ptr::null_mut(),
                    ncols.max(1) * size_of::<*mut CSiftZone>(),
                    0,
                    true,
                    eb,
                )
                .cast::<*mut CSiftZone>();
                if z.is_null() {
                    return SiftStatus::ErrOom;
                }
                s.zones = z;
            }
            if (*s.zones.add(phys as usize)).is_null() {
                let sec = sift_pg_w5a_part_section(part, SEC_ZONES);
                let bytes = (part_ng as usize) * zsz;
                if sec.is_null() || (*sec).len != (ncols as u64) * (bytes as u64) {
                    return sift_pg_w5a_corrupt(
                        (*p_ptr).rel,
                        c"The zones of part are not those of its granules.".as_ptr(),
                        eb,
                    );
                }
                let zp = sift_host_alloc(cx.cast(), ptr::null_mut(), len.max(1), 0, false, eb)
                    .cast::<CSiftZone>();
                if zp.is_null() {
                    return SiftStatus::ErrOom;
                }
                *s.zones.add(phys as usize) = zp;
                let off = (phys as u64) * (bytes as u64) + u64::from(s.first) * (zsz as u64);
                let rs = sift_pg_part_read_sec_bytes(
                    (*p_ptr).rel,
                    part,
                    sec,
                    off,
                    len as u64,
                    zp.cast(),
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
            SiftStatus::Ok
        });
        *s.zones.add(phys as usize)
    }
}

unsafe fn missing_zone(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
    g: u32,
) -> CSiftZone {
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    let mut mn = false;
    unsafe { sift_pg_w5a_col_map_info(s.map, leaf, ptr::null_mut(), ptr::null_mut(), &mut mn) };
    CSiftZone {
        min: 0,
        max: 0,
        nnull: if mn {
            u32::from(unsafe { (*sift_f2s_slot_gdesc(p_ptr, s_ptr, g)).nrows })
        } else {
            0
        },
        flags: SIFT_ZONE_NONE,
    }
}

/// Replaces `sift_f2s_slot_zone` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_zone(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
    g: u32,
) -> CSiftZone {
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    if !sc.mem.is_null() && leaf == sc.member_leaf {
        return CSiftZone {
            min: 0,
            max: 0,
            nnull: 0,
            flags: SIFT_ZONE_NONE,
        };
    }
    let phys = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, leaf) };
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    if !s.scan.is_null() {
        let _ = unsafe { sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
    }
    if phys < 0 {
        unsafe { missing_zone(p_ptr, s_ptr, leaf, g) }
    } else {
        let first = unsafe { (*s_ptr.cast::<CScopeSlotFull>()).first };
        unsafe { *slot_col_zones(p_ptr, s_ptr, phys).add((g - first) as usize) }
    }
}

/// Replaces `sift_f2s_slot_excl` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_excl(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
) -> bool {
    let p = unsafe { &*p_ptr };
    if p.excl_leaf < 0 {
        return false;
    }
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.excl_zones.is_null() {
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let part_ng = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules };
        let phys = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, p.excl_leaf) };
        if phys >= 0 {
            s.excl_zones = unsafe { slot_col_zones(p_ptr, s_ptr, phys) };
        } else {
            let p_cx = unsafe { sift_pg_mcxt_of(p_ptr.cast()) };
            unsafe {
                pg_rs_call(p.rel, |eb| {
                    let ez = sift_host_alloc(
                        p_cx.cast(),
                        ptr::null_mut(),
                        (part_ng.max(1) as usize) * size_of::<CSiftZone>(),
                        0,
                        false,
                        eb,
                    )
                    .cast::<CSiftZone>();
                    if ez.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    s.excl_zones = ez;
                    SiftStatus::Ok
                });
            }
            for g in 0..part_ng {
                unsafe {
                    *s.excl_zones.add(g as usize) = missing_zone(p_ptr, s_ptr, p.excl_leaf, g)
                };
            }
        }
        let nnull: u64 = (0..part_ng as usize)
            .map(|g| u64::from(unsafe { (*s.excl_zones.add(g)).nnull }))
            .sum();
        s.excl_all_null = nnull == s.d.nrows;
    }
    !s.excl_all_null
}

/// Replaces `sift_f2s_plan_part_map` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_plan_part_map(plan_ptr: *const CPlanSnapshot, gm: *mut CGenMap) {
    let plan = unsafe { &*plan_ptr };
    unsafe { sift_f2s_gen_map_init(gm, plan.npartitions.max(0) as u32) };
    for k in 0..plan.npartitions.max(0) as usize {
        unsafe { sift_f2s_gen_map_put(gm, (*plan.partitions.add(k)).part_id + 1, k as u32) };
    }
}

/// Replaces `sift_f2s_parts_visibility_begin` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_visibility_begin(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
) {
    let p = unsafe { &mut *p_ptr };
    let plan = unsafe { &*plan_ptr };
    p.mr_entries = plan.partitions.cast();
    p.mr_n = plan.npartitions;
    p.mr_version = plan.manifest_version;
    p.tails = plan.tails;
    unsafe { sift_f2s_plan_part_map(plan_ptr, &mut p.part_id_map) };
    let np = plan.npartitions.max(1) as usize;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let pp = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                np * size_of::<*const c_void>(),
                0,
                true,
                eb,
            );
            let pb = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), np, 0, true, eb);
            if pp.is_null() || pb.is_null() {
                return SiftStatus::ErrOom;
            }
            *parts_field::<*mut *const c_void>(p_ptr, OFF_PARTS_PX_PART) = pp.cast();
            *parts_field::<*mut bool>(p_ptr, OFF_PARTS_PX_BUILT) = pb.cast();
            SiftStatus::Ok
        });
        sift_pg_w5a_xid_cache_init(parts_field::<c_void>(p_ptr, OFF_PARTS_XC), p.snap);
    }
}

/// Replaces `sift_f2s_stored_visibility` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_stored_visibility(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
) {
    let xmin = unsafe { sift_pg_vis_snap_xmin((*p_ptr).snap) };
    unsafe { sift_f2s_parts_visibility_begin(p_ptr, plan_ptr) };
    let p = unsafe { &*p_ptr };
    for i in 0..(p.n + p.nadd).max(0) as usize {
        let s = unsafe { &mut *p.s.add(i).cast::<CScopeSlotFull>() };
        let mut k = 0u32;
        if !unsafe { sift_f2s_gen_map_find(&p.part_id_map, s.part_id + 1, &mut k) } {
            s.partition = -1;
            continue;
        }
        s.partition = k as i32;
        s.px_lazy = unsafe { (*p.tails.add(k as usize)).pd_head } != INVALID_BLOCK_NUMBER;
        s.px = s.bridge_dead;
        s.unseen = s.px_lazy
            || !s.px.is_null()
            || !unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin) };
    }
}

/// Replaces `sift_f2s_slot_gran_map` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_gran_map(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const c_void {
    if unsafe { *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_OVERLAY) } {
        return ptr::null();
    }
    let cd_slot = unsafe { parts_field::<*mut CScopeSlot>(p_ptr, OFF_PARTS_CD_SLOT) };
    let cd_p = unsafe { parts_field::<*mut c_void>(p_ptr, OFF_PARTS_CD) };
    if unsafe { *cd_slot } != s_ptr {
        let p = unsafe { &mut *p_ptr };
        let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let mut cx = p.cd_cx;
                if cx.is_null() {
                    let parent = sift_pg_mcxt_of(p_ptr.cast());
                    let rs = super::pg_leaf::sift_pg_mcxt_create(
                        parent,
                        c"sift scope remaps".as_ptr(),
                        false,
                        &mut cx,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    p.cd_cx = cx;
                }
                let old = sift_pg_mcxt_switch(cx);
                let rs = sift_host_pg_mcxt_reset(cx.cast(), eb);
                if rs != SiftStatus::Ok {
                    let _ = sift_pg_mcxt_switch(old);
                    return rs;
                }
                *cd_p = ptr::null_mut();
                let mut k = 0u32;
                let mut st = SiftStatus::Ok;
                if !p.part_id_map.gen_arr.is_null()
                    && sift_f2s_gen_map_find(&p.part_id_map, s.part_id + 1, &mut k)
                    && (*p.tails.add(k as usize)).has_col_delta
                {
                    let part = slot_part_open(p_ptr, s_ptr);
                    let entries =
                        p.mr_entries
                            .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>();
                    st = sift_pg_w5a_cdi_snapshot_map(
                        p.rel,
                        entries.add(k as usize),
                        p.tails.add(k as usize),
                        p.mr_version,
                        part,
                        parts_field::<c_void>(p_ptr, OFF_PARTS_XC),
                        cd_p,
                        eb,
                    );
                }
                *cd_slot = s_ptr;
                let _ = sift_pg_mcxt_switch(old);
                st
            });
        }
    }
    unsafe { sift_pg_w5a_cdi_changes(*cd_p, g) }
}

/// Replaces `sift_f2s_slot_dv` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_slot_dv(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CScopeDvGran {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.d.dv_blk == INVALID_BLOCK_NUMBER {
        return ptr::null();
    }
    if !s.dv_read {
        let dir = unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr) };
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let part_ng = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules } as usize;
        let rows: Vec<u16> = (0..part_ng)
            .map(|i| unsafe { (*dir.add(i)).nrows })
            .collect();
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let mut dv: *mut CScopeDv = ptr::null_mut();
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_dv_read_stream(
                    (*p_ptr).rel,
                    &s.d,
                    s.part_id as u32,
                    rows.as_ptr(),
                    &mut s.dv_stream_len,
                    &mut dv,
                    eb,
                )
            });
        }
        s.dv = dv;
        s.dv_read = true;
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    unsafe { sift_pg_w5a_dv_granule(s.dv, g) }
}

/// Replaces `sift_f2s_parts_in_manifest` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_in_manifest(mr_ptr: *const CManifestRead) -> i32 {
    let mr = unsafe { &*mr_ptr };
    (0..mr.n.max(0) as usize)
        .map(|i| unsafe { (*mr.entries.add(i)).nparts as i32 })
        .sum()
}

/// Replaces `sift_f2s_parts_of_manifest` (`src/col/f2/scope/slot.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_parts_of_manifest(
    p_ptr: *mut CScopeParts,
    mr_ptr: *const CManifestRead,
    flags: u32,
) {
    let p = unsafe { &*p_ptr };
    let mr = unsafe { &*mr_ptr };
    let mut base = 0u32;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            for i in 0..mr.n.max(0) as usize {
                let e = &*mr.entries.add(i);
                let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
                let rs = sift_pg_manifest_read_parts(p.rel, e, &mut parts, &mut np, eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                for k in 0..np.max(0) as usize {
                    let pd = &*parts.add(k);
                    let at_wm = (flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                    if !at_wm {
                        continue;
                    }
                    let mut part: *mut c_void = ptr::null_mut();
                    let rs = sift_pg_w5a_part_open_desc(p.rel, pd, e.part_id as u32, &mut part, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let ng = (*part.cast::<CSiftPart>()).hdr.ngranules;
                    if ng == 0 {
                        continue;
                    }
                    let sl = sift_f2s_parts_add(p_ptr, pd, e.part_id, base, ng);
                    (*sl).part = part;
                    base += ng;
                }
            }
            SiftStatus::Ok
        });
    }
    let _ = size_of::<CF2Store>();
}
