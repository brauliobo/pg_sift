use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::{sift_f2s_without_absorbed, sift_pg_manifest_read_parts};
use super::ent_rt::sift_f2s_parts_add;
use super::pg_leaf::{sift_pg_invariant_fail, sift_pg_part_read_sec_bytes};
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_abi::{
    CPlanSnapshot, CScopeExcl, CScopeSlotFull, CSiftZone, OFF_PARTS_CD, OFF_PARTS_CD_SLOT,
    OFF_PARTS_LIVE_OVERLAY, OFF_PARTS_PX_BUILT, OFF_PARTS_PX_PART, OFF_PARTS_XC, OFF_PARTS_XCACHE,
    OFF_PARTS_XCX, OFF_PARTS_XSCRATCH, ensure_parts_cx, parts_field, sift_pg_w5a_build_col_map,
    sift_pg_w5a_cdi_changes, sift_pg_w5a_cdi_snapshot_map, sift_pg_w5a_col_map_info,
    sift_pg_w5a_corrupt, sift_pg_w5a_dv_granule, sift_pg_w5a_dv_read_stream,
    sift_pg_w5a_dv_visible_rows, sift_pg_w5a_note_window, sift_pg_w5a_pag_single_day_check,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_part_open_desc, sift_pg_w5a_part_read_nonnull_rows,
    sift_pg_w5a_part_section, sift_pg_w5a_seg_corrupt, sift_pg_w5a_xid_cache_init, slot_part_open,
};
use super::slot_rt::{
    sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put, sift_f2s_slot_leaf_exact,
};
use super::structs::{CScopeDvGran, CScopeParts, CScopeSlot};
use crate::c::{sift_host_alloc, sift_host_free};
use crate::f2::consts::{
    SEC_GRANULE_DIR, SEC_ZONES, SIFT_GDESC_PREAGG_SKIP, SIFT_SMETA_L2_ONLY, SLOT_BATCH_MAX_GRANS,
};
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2::scope::common::SIFT_F2S_EXCL_SLOTS;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::{
    CF2Store, CPreaggCubesPrefix, CScopeCfgFull, sift_pg_preagg_part_open,
};
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_mcxt_of};
use crate::scope::store::dims::ent_slot::{
    sift_rs_f2b_extract_replaced_rows, sift_rs_f2b_match_single_day_meas,
};
use crate::scope::store::dims::slot_ent::sift_rs_f2b_single_day_time;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::over::rt::sift_f2s_unseen_rows;
use crate::scope::store::types::{CGenMap, CManifestRead};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PCUBE_KIND, SIFT_ZONE_NONE};
use sift_abi::handles::{SiftScopeDayTable, SiftScopeDictMap, SiftScopeMonthTable};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::pg_rs_call;
#[inline]
unsafe fn sift_smonth_merge_cube(
    t: *mut SiftScopeMonthTable,
    shape: SiftScopeShapeC,
    month_id: i32,
    c: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMap,
) {
    unsafe {
        crate::f2::cube::api_io::sift_smonth_merge_cube(t.cast(), shape, month_id, c, map.cast())
    }
}
#[inline]
unsafe fn sift_sday_merge_cube(
    t: *mut SiftScopeDayTable,
    shape: SiftScopeShapeC,
    day_id: i32,
    c: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMap,
) {
    unsafe { crate::f2::cube::api_io::sift_sday_merge_cube(t.cast(), shape, day_id, c, map.cast()) }
}
use super::common::union_u16;
unsafe fn slot_preagg(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> *const CPreaggPart {
    unsafe {
        let s_full = s_ptr.cast::<CScopeSlotFull>();
        if !(*s_full).preagg_read {
            let part = slot_part_open(p_ptr, s_ptr);
            let mut pp: *const CPreaggCubesPrefix = ptr::null();
            let rel = (*p_ptr).rel;
            let mcxt = sift_pg_mcxt_of(p_ptr);
            crate::pg_result(rel, || {
                let _context = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_preagg_part_open(rel, part, &mut pp)
            });
            (*s_full).preagg = pp.cast();
            (*s_full).preagg_read = true;
        }
        (*s_full).preagg
    }
}
unsafe fn nonnull_rows(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    out: *mut u16,
) -> u32 {
    unsafe {
        if !sift_f2s_slot_excl(p_ptr, s_ptr) {
            return 0;
        }
        let s = &*s_ptr.cast::<CScopeSlotFull>();
        let gd = &*sift_f2s_slot_gdir(p_ptr, s_ptr).add(g as usize);
        let ez = *s.excl_zones.add(g as usize);
        if ez.nnull == u32::from(gd.nrows) {
            return 0;
        }
        if ez.nnull == 0 {
            let out_s = sift_pg_base::guard::opt_slice_mut(out, (u32::from(gd.nrows)) as usize);
            for i in 0..u32::from(gd.nrows) {
                out_s[i as usize] = i as u16;
            }
            return u32::from(gd.nrows);
        }
        let phys = sift_f2s_slot_phys(p_ptr, s_ptr, (*p_ptr).excl_leaf);
        let mut n = 0u16;
        crate::pg_result((*p_ptr).rel, || -> Result<(), sift_host::SiftError> {
            let xcx = ensure_parts_cx(p_ptr, OFF_PARTS_XCX, c"sift scope exclusion")?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(xcx);
            let rs = sift_pg_w5a_part_read_nonnull_rows(
                (*p_ptr).rel,
                s.part,
                gd,
                phys,
                out,
                SIFT_GRANULE_ROWS as u32,
                &mut n,
            );
            drop(_mcxt);
            sift_pg_base::pg::mcxt::pg_mcxt_reset((xcx).cast());
            rs
        });
        u32::from(n)
    }
}
unsafe fn granule_excl_mode(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    rows: &mut *const u16,
    for_summary: bool,
) -> u32 {
    unsafe {
        Phase::GranuleExclMode.visit();
        let (p, s) = (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>());
        let slot = s_ptr.offset_from(p.s) as i32;
        let xcache = parts_field::<CScopeExcl>(p_ptr, OFF_PARTS_XCACHE);
        let idx =
            ((g as usize) + 5 * (slot as usize) + usize::from(for_summary)) % SIFT_F2S_EXCL_SLOTS;
        let x = &mut *xcache.add(idx);
        if x.slot == slot && x.g == g && x.for_summary == for_summary && x.view == p.view {
            *rows = x.rows;
            return x.n;
        }
        let gr = SIFT_GRANULE_ROWS;
        let p_cx = sift_pg_mcxt_of(p_ptr);
        let xscr_slot = parts_field::<*mut u16>(p_ptr, OFF_PARTS_XSCRATCH);
        if (*xscr_slot).is_null() {
            pg_rs_call(p.rel, |eb| {
                let ptr =
                    sift_host_alloc(p_cx, ptr::null_mut(), 3 * gr * 2, 0, false, eb).cast::<u16>();
                if ptr.is_null() {
                    return SiftStatus::ErrOom;
                }
                *xscr_slot = ptr;
                SiftStatus::Ok
            });
        }
        let dead = *xscr_slot;
        let gone = dead.add(gr);
        let out_buf = gone.add(gr);
        let mut nd = 0u32;
        let dg = sift_f2s_slot_dv(p_ptr, s_ptr, g);
        if !dg.is_null() {
            crate::pg_result(p.rel, || {
                sift_pg_w5a_dv_visible_rows(dg, p.snap, dead, gr as u32, &mut nd)
            });
        }
        let nn = if p.excl_leaf >= 0 && (!for_summary || slot >= p.n || p.need_summary_excl) {
            nonnull_rows(p_ptr, s_ptr, g, gone)
        } else {
            0
        };
        let mut xn = union_u16(
            sift_pg_base::guard::opt_slice(dead, nd as usize),
            sift_pg_base::guard::opt_slice(gone, nn as usize),
            sift_pg_base::guard::opt_slice_mut(out_buf, gr),
        );
        if xn > gr as u32 {
            crate::pg_result(p.rel, || {
                sift_pg_invariant_fail(c"scope entity: excluded rows exceed granule".as_ptr())
            });
        }
        xn = sift_f2s_unseen_rows(p_ptr, s_ptr, g, out_buf, xn);
        if s.nreplaced > 0 {
            let nr = sift_rs_f2b_extract_replaced_rows(
                opt_slice(s.replaced, s.nreplaced as usize),
                g,
                opt_slice_mut(dead, (gr as u32) as usize),
            );
            xn = union_u16(
                sift_pg_base::guard::opt_slice(out_buf, xn as usize),
                sift_pg_base::guard::opt_slice(dead, nr as usize),
                sift_pg_base::guard::opt_slice_mut(gone, gr),
            );
            sift_pg_base::guard::copy_opt(gone, out_buf, xn as usize);
        }
        if for_summary {
            xn = sift_f2s_without_absorbed(p_ptr, s_ptr.cast(), g, out_buf, xn);
        }
        x.n = xn;
        if !x.rows.is_null() {
            sift_host_free(x.rows);
        }
        pg_rs_call(p.rel, |eb| {
            let rp = sift_host_alloc(
                p_cx,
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
                sift_pg_base::guard::copy_opt(out_buf, rp, xn as usize);
            }
            x.rows = rp;
            SiftStatus::Ok
        });
        x.slot = slot;
        x.g = g;
        x.for_summary = for_summary;
        x.view = p.view;
        *rows = x.rows;
        x.n
    }
}
pub(crate) unsafe fn sift_f2s_granule_excl(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    rows: &mut *const u16,
) -> u32 {
    unsafe { granule_excl_mode(p, s, g, rows, false) }
}
pub(crate) unsafe fn sift_f2s_granule_gone(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    rows: &mut *const u16,
) -> u32 {
    unsafe { granule_excl_mode(p, s, g, rows, true) }
}
pub(crate) unsafe fn sift_f2s_preagg_single_day(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut c_void,
    days: *mut c_void,
) -> bool {
    unsafe {
        let all_ref = &mut *all;
        let (p, s) = (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>());
        let sc = &*p.sc.cast::<CScopeCfgFull>();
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
        let gdir = sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
        if ((*gdir).flags & SIFT_GDESC_PREAGG_SKIP) != 0 {
            return false;
        }
        let (mut tmin, mut tmax, mut day_id, mut month_id) = (0i64, 0i64, 0i32, 0i32);
        if sc.time_leaf >= 0 {
            let tz = sift_f2s_slot_zone(p_ptr, s_ptr, sc.time_leaf, g);
            if !(sift_rs_f2b_single_day_time(
                tz.flags,
                tz.nnull,
                tz.lo_bits as i64,
                tz.hi_bits as i64,
                sc.time_unit,
                &mut tmin,
                &mut tmax,
                &mut day_id,
                &mut month_id,
            )) {
                return false;
            }
        }
        let pp_ptr = slot_preagg(p_ptr, s_ptr);
        if pp_ptr.is_null() {
            return false;
        }
        let (pp, mut cube) = (&*pp_ptr, -1i32);
        for k in 0..usize::from(pp.hdr.ncubes) {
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
            let ph = sift_f2s_slot_phys(p_ptr, s_ptr, sc.meas_leaf[m]);
            if ph < 0 || !sift_f2s_slot_leaf_exact(p_ptr, s_ptr, ph) {
                return false;
            }
            sphys[m] = ph;
        }
        let cd = &pp.cube[cube as usize];
        if !sift_rs_f2b_match_single_day_meas(
            &sphys[..u32::from(sc.shape.nmeas) as usize],
            &cd.meas_leaf[..u32::from(cd.nmeasures) as usize],
            &mut m_idx[..u32::from(sc.shape.nmeas) as usize],
        ) {
            return false;
        }
        let (mut row_count, mut ok) = (0u64, false);
        crate::pg_result(p.rel, || {
            sift_pg_w5a_pag_single_day_check(
                p.rel,
                pp_ptr,
                cube,
                g,
                m_idx.as_ptr(),
                sc.shape.nmeas as i32,
                &sc.shape,
                &mut row_count,
                all_ref.leaf,
                &mut ok,
            )
        });
        if !ok {
            return false;
        }
        all_ref.row_count = row_count;
        all_ref.has_time = sc.time_leaf >= 0;
        all_ref.time_min = tmin;
        all_ref.time_max = tmax;
        if sc.time_leaf >= 0 {
            sift_smonth_merge_cube(months.cast(), sc.shape, month_id, all, ptr::null());
            sift_sday_merge_cube(days.cast(), sc.shape, day_id, all, ptr::null());
        }
        true
    }
}
pub(crate) unsafe fn sift_f2s_slot_gdir(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
) -> *const CSiftGranuleDesc {
    unsafe {
        let s_full = s_ptr.cast::<CScopeSlotFull>();
        if (*s_full).gdir.is_null() {
            let part = slot_part_open(p_ptr, s_ptr);
            (*s_full).count = (*part).hdr.ngranules;
            let mut gd = ptr::null();
            let rel = (*p_ptr).rel;
            let mcxt = sift_pg_mcxt_of(p_ptr);
            crate::pg_result(rel, || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_part_granule_dir(rel, part, &mut gd)
            });
            (*s_full).gdir = gd.cast_mut();
        }
        (*s_full).gdir
    }
}
pub(crate) unsafe fn sift_f2s_slot_gdesc(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CSiftGranuleDesc {
    Phase::SlotGdesc.visit();
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.scan.is_null() {
        return unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr).add(g as usize) };
    }
    if g < s.first || g >= s.first + s.count {
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let sec = unsafe { sift_pg_w5a_part_section(part, SEC_GRANULE_DIR) };
        let part_ng = unsafe { (*part).hdr.ngranules };
        let gsz = size_of::<CSiftGranuleDesc>() as u64;
        unsafe {
            let p_ptr = &*p_ptr;
            crate::pg_result(p_ptr.rel, || -> Result<(), sift_host::SiftError> {
                if sec.is_null()
                    || part_ng < s.phys_first + s.ng
                    || (*sec).len != u64::from(part_ng) * gsz
                    || g >= s.end
                {
                    return sift_pg_w5a_seg_corrupt(
                        p_ptr.rel,
                        s.part_gen,
                        c"The granule directory does not hold granule.".as_ptr(),
                    );
                }
                if s.count != 0 {
                    sift_pg_w5a_note_window(s.scan.cast());
                }
                sift_pg_base::guard::call_host(|eb| sift_host_pg_mcxt_reset(s.window, eb))?;
                s.zones = ptr::null_mut();
                s.first = g;
                s.count = (s.end - g).min(SLOT_BATCH_MAX_GRANS as u32);
                let bytes = (s.count as usize) * size_of::<CSiftGranuleDesc>();
                let mut buf = ptr::null_mut();
                sift_pg_base::guard::call_host(|eb| {
                    buf = sift_host_alloc(s.window, ptr::null_mut(), bytes, 0, false, eb)
                        .cast::<CSiftGranuleDesc>();
                    if buf.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                })?;
                s.gdir = buf;
                sift_pg_part_read_sec_bytes(
                    p_ptr.rel,
                    part,
                    sec,
                    u64::from(g) * gsz,
                    bytes as u64,
                    buf.cast(),
                )?;
                #[cfg(feature = "testing")]
                {
                    let scan = &mut *s.scan.cast::<crate::scope::store::types::CScopeCursor>();
                    if scan.windows == 0 || g == 0 {
                        crate::scope::store::pg::sift_pg_w5a_inc_gdir_loads();
                    }
                    scan.windows += 1;
                    scan.directory_bytes += bytes as u64;
                    scan.max_window = scan.max_window.max(s.count);
                }
                Ok(())
            });
        }
    }
    unsafe { s.gdir.add((g - s.first) as usize) }
}
pub(crate) unsafe fn sift_f2s_slot_phys(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
) -> i32 {
    unsafe {
        let s_full = s_ptr.cast::<CScopeSlotFull>();
        if !(*s_full).map_read {
            let part = slot_part_open(p_ptr, s_ptr);
            let mut mp = ptr::null_mut();
            let (rel, store, mcxt) = ((*p_ptr).rel, (*p_ptr).store, sift_pg_mcxt_of(p_ptr));
            crate::pg_result(rel, || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_build_col_map(store.cast(), rel, part, &mut mp)
            });
            (*s_full).map = mp;
            (*s_full).map_read = true;
        }
        let mut phys = leaf;
        sift_pg_w5a_col_map_info((*s_full).map, leaf, &mut phys, ptr::null_mut(), ptr::null_mut());
        phys
    }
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
        unsafe { sift_pg_mcxt_of(p_ptr) }
    };
    let part_hdr = unsafe { &(*part).hdr };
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
        let p_ptr = &*p_ptr;
        crate::pg_result(p_ptr.rel, || -> Result<(), sift_host::SiftError> {
            if s.zones.is_null() {
                let mut z = ptr::null_mut();
                sift_pg_base::guard::call_host(|eb| {
                    z = sift_host_alloc(
                        cx,
                        ptr::null_mut(),
                        ncols.max(1) * size_of::<*mut CSiftZone>(),
                        0,
                        true,
                        eb,
                    )
                    .cast::<*mut CSiftZone>();
                    if z.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                })?;
                s.zones = z;
            }
            if (*s.zones.add(phys as usize)).is_null() {
                let sec = sift_pg_w5a_part_section(part, SEC_ZONES);
                let bytes = (part_ng as usize) * zsz;
                if sec.is_null() || (*sec).len != (ncols as u64) * (bytes as u64) {
                    return sift_pg_w5a_corrupt(
                        p_ptr.rel,
                        c"The zones of part are not those of its granules.".as_ptr(),
                    );
                }
                let mut zp = ptr::null_mut();
                sift_pg_base::guard::call_host(|eb| {
                    zp = sift_host_alloc(cx, ptr::null_mut(), len.max(1), 0, false, eb)
                        .cast::<CSiftZone>();
                    if zp.is_null() {
                        SiftStatus::ErrOom
                    } else {
                        SiftStatus::Ok
                    }
                })?;
                #[cfg(feature = "testing")]
                if let Some(scan) = s
                    .scan
                    .cast::<crate::scope::store::types::CScopeCursor>()
                    .as_mut()
                {
                    scan.zone_bytes += len as u64;
                }
                *s.zones.add(phys as usize) = zp;
                let off = (phys as u64) * (bytes as u64) + u64::from(s.first) * (zsz as u64);
                sift_pg_part_read_sec_bytes(p_ptr.rel, part, sec, off, len as u64, zp.cast())?;
            }
            Ok(())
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
    unsafe {
        let s = &*s_ptr.cast::<CScopeSlotFull>();
        let mut mn = false;
        sift_pg_w5a_col_map_info(s.map, leaf, ptr::null_mut(), ptr::null_mut(), &mut mn);
        CSiftZone {
            lo_bits: 0,
            hi_bits: 0,
            nnull: if mn {
                u32::from((*sift_f2s_slot_gdesc(p_ptr, s_ptr, g)).nrows)
            } else {
                0
            },
            flags: SIFT_ZONE_NONE,
        }
    }
}
pub(crate) unsafe fn sift_f2s_slot_zone(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    leaf: i32,
    g: u32,
) -> CSiftZone {
    unsafe {
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        if !sc.mem.is_null() && leaf == sc.member_leaf {
            return CSiftZone {
                lo_bits: 0,
                hi_bits: 0,
                nnull: 0,
                flags: SIFT_ZONE_NONE,
            };
        }
        let phys = sift_f2s_slot_phys(p_ptr, s_ptr, leaf);
        let s = &*s_ptr.cast::<CScopeSlotFull>();
        if !s.scan.is_null() {
            let _ = sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
        }
        if phys < 0 {
            missing_zone(p_ptr, s_ptr, leaf, g)
        } else {
            let first = (*s_ptr.cast::<CScopeSlotFull>()).first;
            *slot_col_zones(p_ptr, s_ptr, phys).add((g - first) as usize)
        }
    }
}
pub(crate) unsafe fn sift_f2s_slot_excl(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> bool {
    unsafe {
        let p = &*p_ptr;
        if p.excl_leaf < 0 {
            return false;
        }
        let s = &mut *s_ptr.cast::<CScopeSlotFull>();
        if s.excl_zones.is_null() {
            let part = slot_part_open(p_ptr, s_ptr);
            let part_ng = (*part).hdr.ngranules;
            let phys = sift_f2s_slot_phys(p_ptr, s_ptr, p.excl_leaf);
            if phys >= 0 {
                s.excl_zones = slot_col_zones(p_ptr, s_ptr, phys);
            } else {
                let p_cx = sift_pg_mcxt_of(p_ptr);
                pg_rs_call(p.rel, |eb| {
                    let ez = sift_host_alloc(
                        p_cx,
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
                let excl_zones_s =
                    sift_pg_base::guard::opt_slice_mut(s.excl_zones, (part_ng) as usize);
                for g in 0..part_ng {
                    excl_zones_s[g as usize] = missing_zone(p_ptr, s_ptr, p.excl_leaf, g);
                }
            }
            let nnull: u64 = (0..part_ng as usize)
                .map(|g| u64::from((*s.excl_zones.add(g)).nnull))
                .sum();
            s.excl_all_null = nnull == s.d.nrows;
        }
        !s.excl_all_null
    }
}
pub(crate) unsafe fn sift_f2s_plan_part_map(plan: &CPlanSnapshot, gm: &mut CGenMap) {
    unsafe {
        sift_f2s_gen_map_init(gm, plan.npartitions.max(0) as u32);
        let partitions_s =
            sift_pg_base::guard::opt_slice(plan.partitions, plan.npartitions.max(0) as usize);
        for k in 0..plan.npartitions.max(0) as usize {
            sift_f2s_gen_map_put(gm, partitions_s[k].part_id + 1, k as u32);
        }
    }
}
pub(crate) unsafe fn sift_f2s_parts_visibility_begin(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
) {
    unsafe {
        let (p, plan) = (&mut *p_ptr, &*plan_ptr);
        p.mr_entries = plan.partitions.cast();
        p.mr_n = plan.npartitions;
        p.mr_version = plan.manifest_version;
        p.tails = plan.tails;
        sift_f2s_plan_part_map(&*plan_ptr, &mut p.part_id_map);
        let np = plan.npartitions.max(1) as usize;
        pg_rs_call(p.rel, |eb| {
            let pp = crate::f2::scope::store::common::host_alloc_cur(
                np * size_of::<*const c_void>(),
                true,
                eb,
            );
            let pb = crate::f2::scope::store::common::host_alloc_cur(np, true, eb);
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
pub(crate) unsafe fn sift_f2s_stored_visibility(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
) {
    unsafe {
        let xmin = sift_pg_vis_snap_xmin((*p_ptr).snap);
        sift_f2s_parts_visibility_begin(p_ptr, plan_ptr);
        let p = &*p_ptr;
        let s_s = sift_pg_base::guard::opt_slice_mut(p.s, (p.n + p.nadd).max(0) as usize);
        for slot in s_s {
            let s = &mut *core::ptr::from_mut(slot).cast::<CScopeSlotFull>();
            let mut k = 0u32;
            if !(sift_f2s_gen_map_find(&p.part_id_map, s.part_id + 1, &mut k)) {
                s.partition = -1;
                continue;
            }
            s.partition = k as i32;
            s.px_lazy = (*p.tails.add(k as usize)).pd_head != INVALID_BLOCK_NUMBER;
            s.px = s.bridge_dead;
            s.unseen = s.px_lazy
                || !s.px.is_null()
                || !(sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin));
        }
    }
}
pub(crate) unsafe fn sift_f2s_slot_gran_map(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const c_void {
    unsafe {
        if *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_OVERLAY) {
            return ptr::null();
        }
        let cd_slot = parts_field::<*mut CScopeSlot>(p_ptr, OFF_PARTS_CD_SLOT);
        let cd_p = parts_field::<*mut c_void>(p_ptr, OFF_PARTS_CD);
        if *cd_slot != s_ptr {
            let (p, s) = (&mut *p_ptr, &*s_ptr.cast::<CScopeSlotFull>());
            crate::pg_result(p.rel, || -> Result<(), sift_host::SiftError> {
                let mut cx = p.cd_cx;
                if cx.is_null() {
                    let parent = sift_pg_mcxt_of(p_ptr);
                    sift_pg_base::guard::call_host(|eb| {
                        super::pg_leaf::sift_pg_mcxt_create(
                            parent,
                            c"sift scope remaps".as_ptr(),
                            false,
                            &mut cx,
                            eb,
                        )
                    })?;
                    p.cd_cx = cx;
                }
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let res: Result<(), sift_host::SiftError> = (|| {
                    sift_pg_base::guard::call_host(|eb| sift_host_pg_mcxt_reset(cx, eb))?;
                    *cd_p = ptr::null_mut();
                    let mut k = 0u32;
                    if !p.part_id_map.gen_arr.is_null()
                        && sift_f2s_gen_map_find(&p.part_id_map, s.part_id + 1, &mut k)
                        && (*p.tails.add(k as usize)).has_col_delta
                    {
                        let part = slot_part_open(p_ptr, s_ptr);
                        let entries = p.mr_entries.cast::<crate::shared::CSiftPartitionEntry>();
                        sift_pg_w5a_cdi_snapshot_map(
                            p.rel,
                            entries.add(k as usize),
                            p.tails.add(k as usize),
                            p.mr_version,
                            part,
                            parts_field::<c_void>(p_ptr, OFF_PARTS_XC),
                            cd_p,
                        )?;
                    }
                    *cd_slot = s_ptr;
                    Ok(())
                })();
                drop(_mcxt);
                res
            });
        }
        sift_pg_w5a_cdi_changes(*cd_p, g)
    }
}
pub(crate) unsafe fn sift_f2s_slot_dv(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CScopeDvGran {
    unsafe {
        let s_full = s_ptr.cast::<CScopeSlotFull>();
        if (*s_full).d.dv_blk == INVALID_BLOCK_NUMBER {
            return ptr::null();
        }
        if !(*s_full).dv_read {
            let dir = sift_f2s_slot_gdir(p_ptr, s_ptr);
            let part = slot_part_open(p_ptr, s_ptr);
            let part_ng = ((*part).hdr.ngranules) as usize;
            let mut dv = ptr::null_mut();
            let (rel, mcxt) = ((*p_ptr).rel, sift_pg_mcxt_of(p_ptr));
            let part_id = (*s_full).part_id as u32;
            let mut dv_stream_len = (*s_full).dv_stream_len;
            crate::pg_result(rel, || {
                let rows: Vec<u16> = (0..part_ng).map(|i| (*dir.add(i)).nrows).collect();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_dv_read_stream(
                    rel,
                    &(*s_full).d,
                    part_id,
                    rows.as_ptr(),
                    &mut dv_stream_len,
                    &mut dv,
                )
            });
            (*s_full).dv_stream_len = dv_stream_len;
            (*s_full).dv = dv;
            (*s_full).dv_read = true;
        }
        sift_pg_w5a_dv_granule((*s_full).dv, g)
    }
}
pub(crate) unsafe fn sift_f2s_parts_in_manifest(mr_ptr: *const CManifestRead) -> i32 {
    unsafe {
        let mr = &*mr_ptr;
        (0..mr.n.max(0) as usize)
            .map(|i| (*mr.entries.add(i)).nparts as i32)
            .sum()
    }
}
pub(crate) unsafe fn sift_f2s_parts_of_manifest(
    p_ptr: *mut CScopeParts,
    mr_ptr: &CManifestRead,
    flags: u32,
) {
    unsafe {
        let (p, mr) = (&*p_ptr, mr_ptr);
        let mut base = 0u32;
        crate::pg_try_fn(p.rel, || {
            for e in opt_slice(mr.entries, mr.n.max(0) as usize) {
                let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
                sift_pg_manifest_read_parts(p.rel, e, &mut parts, &mut np)?;
                for pd in opt_slice(parts, np.max(0) as usize) {
                    let at_wm = (flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                    if !at_wm {
                        continue;
                    }
                    let mut part = ptr::null_mut();
                    sift_pg_w5a_part_open_desc(p.rel, pd, e.part_id as u32, &mut part)?;
                    let ng = (*part).hdr.ngranules;
                    if ng == 0 {
                        continue;
                    }
                    let sl = sift_f2s_parts_add(p_ptr, pd, e.part_id, base, ng);
                    (*sl).part = part;
                    base += ng;
                }
            }
            Ok(())
        });
        let _ = size_of::<CF2Store>();
    }
}
