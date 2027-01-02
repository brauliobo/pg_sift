use super::INVALID_BLOCK_NUMBER;
use super::absorb::sift_f2s_without_absorbed;
use super::absorb_rt::sift_pg_manifest_read_parts;
use super::pg_leaf::{sift_pg_invariant_fail, sift_pg_part_read_sec_bytes};
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_abi::{
    CPlanSnapshot, CSiftZone, sift_pg_w5a_build_col_map, sift_pg_w5a_corrupt, sift_pg_w5a_dv_granule,
    sift_pg_w5a_dv_read_stream, sift_pg_w5a_dv_visible_rows, sift_pg_w5a_note_window, sift_pg_w5a_pag_single_day_check,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_part_read_nonnull_rows, sift_pg_w5a_part_section,
    sift_pg_w5a_seg_corrupt, sift_pg_w5a_xid_cache_init, slot_part_open,
};
use super::structs::{CScopeDvGran, CScopeExcl, CScopeParts, CScopeSlot};
use crate::c::{sift_host_alloc, sift_host_free};
use crate::f2::consts::{SEC_GRANULE_DIR, SEC_ZONES, SIFT_GDESC_PREAGG_SKIP, SIFT_SMETA_L2_ONLY, SLOT_BATCH_MAX_GRANS};
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeMonthTableC};
use crate::f2::scope::common::SIFT_F2S_EXCL_SLOTS;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::{CF2Store, CPreaggCubesPrefix, sift_pg_preagg_part_open};
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::over::rt::sift_f2s_unseen_rows;
use crate::scope::store::types::{CGenMap, CManifestRead};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_PREAGG, SIFT_PCUBE_KIND, SIFT_ZONE_NONE};
use sift_f2_scope_store::ent_slot_alg::{extract_replaced_granule_rows, match_single_day_measures};
use sift_pg_base::pg::alloc_typed_in;

use super::common::union_u16;
use crate::cube::api_io::{sift_sday_merge_cube, sift_smonth_merge_cube};
use sift_f2_scope_store::dims_slot_ent_exec::check_single_day_time_zone;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::col_delta::srv_scan::part_deltas;
use sift_pg_f2_storage::storage::col_delta::view::{GranuleDeltas, PartDeltas};
crate::scope::store::pg::pg_safe_fns! {
    slot_preagg(p_ptr: &CScopeParts, s: &CScopeSlot) -> *const CPreaggPart => { if !s.preagg_read.get() { let part = slot_part_open(p_ptr, s); let mut pp: *const CPreaggCubesPrefix = ptr::null(); let rel = p_ptr.relation().as_ptr(); let mcxt = p_ptr.cx; crate::pg_result(rel, || { let _context = sift_pg_base::pg::PgMcxtGuard::switch(mcxt); sift_pg_preagg_part_open(sift_pg_base::pg::held(rel), &mut *part, &mut pp) }); s.preagg.set(pp.cast()); s.preagg_read.set(true); } s.preagg.get() };
}
crate::scope::store::pg::pg_safe_fns! {
    nonnull_rows(p_ptr: &CScopeParts, s: &CScopeSlot, g: u32, out: &mut [u16]) -> u32 => {
        if !sift_f2s_slot_excl(p_ptr, s) {
            return 0;
        }
        let gd = &opt_slice(sift_f2s_slot_gdir(p_ptr, s), g as usize + 1)[g as usize];
        let ez = opt_slice(s.excl_zones.get(), g as usize + 1)[g as usize];
        if ez.nnull == u32::from(gd.nrows) {
            return 0;
        }
        if ez.nnull == 0 {
            for i in 0..u32::from(gd.nrows) {
                out[i as usize] = i as u16;
            }
            return u32::from(gd.nrows);
        }
        let phys = sift_f2s_slot_phys(p_ptr, s, p_ptr.excl_leaf);
        let mut n = 0u16;
        crate::pg_result(p_ptr.relation().as_ptr(), || -> Result<(), sift_host::SiftError> {
            let xcx = p_ptr.xcx.get(p_ptr, c"sift scope exclusion")?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(xcx);
            let rs = sift_pg_w5a_part_read_nonnull_rows(p_ptr.relation(), &mut *s.part.get(), &*gd, phys, out, &mut n);
            drop(_mcxt);
            sift_pg_base::pg::mcxt::pg_mcxt_reset((xcx).cast());
            rs
        });
        u32::from(n)
    };
}
fn granule_excl_mode<'a>(p: &'a CScopeParts, s: &CScopeSlot, g: u32, for_summary: bool) -> &'a [u16] {
    unsafe {
        Phase::GranuleExclMode.visit();
        let slot = p.slot_index(s);
        let idx = ((g as usize) + 5 * (slot as usize) + usize::from(for_summary)) % SIFT_F2S_EXCL_SLOTS;
        let held = &p.xcache[idx];
        let x = held.get();
        if x.slot == slot && x.g == g && x.for_summary == for_summary && x.view == p.view.get() {
            return opt_slice(x.rows, x.n as usize);
        }
        let gr = SIFT_GRANULE_ROWS;
        if p.xscratch.get().is_null() {
            p.xscratch.set(crate::pg_result_val(p.base_relation(), || alloc_typed_in(p.cx, 3 * gr, true)));
        }
        let (dead, rest) = opt_slice_mut(p.xscratch.get(), 3 * gr).split_at_mut(gr);
        let (gone, out_buf) = rest.split_at_mut(gr);
        let mut nd = 0u32;
        let dg = sift_f2s_slot_dv(p, s, g);
        if !dg.is_null() {
            crate::pg_result(p.relation().as_ptr(), || {
                sift_pg_w5a_dv_visible_rows(dg, p.snap, dead.as_mut_ptr(), gr as u32, &mut nd)
            });
        }
        let nn = if p.excl_leaf >= 0 && (!for_summary || slot >= p.n.get() || p.need_summary_excl) {
            nonnull_rows(p, s, g, gone)
        } else {
            0
        };
        let mut xn = union_u16(&dead[..nd as usize], &gone[..nn as usize], out_buf);
        if xn > gr as u32 {
            crate::pg_result(p.relation().as_ptr(), || {
                sift_pg_invariant_fail(c"scope entity: excluded rows exceed granule".as_ptr())
            });
        }
        xn = sift_f2s_unseen_rows(p, s, g, out_buf, xn);
        if s.nreplaced.get() > 0 {
            let nr = extract_replaced_granule_rows(opt_slice(s.replaced.get(), s.nreplaced.get() as usize), g, dead);
            xn = union_u16(&out_buf[..xn as usize], &dead[..nr], gone);
            out_buf[..xn as usize].copy_from_slice(&gone[..xn as usize]);
        }
        if for_summary {
            xn = sift_f2s_without_absorbed(p, s, g, &mut out_buf[..xn as usize]);
        }
        let kept = crate::pg_result_val(p.base_relation(), || alloc_typed_in::<u16>(p.cx, xn.max(1) as usize, false));
        let rows = opt_slice_mut(kept, xn as usize);
        rows.copy_from_slice(&out_buf[..xn as usize]);
        let old = held.replace(CScopeExcl { slot, g, for_summary, view: p.view.get(), n: xn, rows: kept });
        if !old.rows.is_null() {
            sift_host_free(old.rows);
        }
        rows
    }
}
/// # Safety
/// Finish reading before a lookup can evict this granule from the parts cache.
pub(crate) fn sift_f2s_granule_excl<'a>(p: &'a CScopeParts, s: &CScopeSlot, g: u32) -> &'a [u16] {
    granule_excl_mode(p, s, g, false)
}
pub(crate) fn sift_f2s_granule_gone<'a>(p: &'a CScopeParts, s: &CScopeSlot, g: u32) -> &'a [u16] {
    granule_excl_mode(p, s, g, true)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_preagg_single_day(
    p: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    all: &mut SiftScopeCubeAccC,
    months: &mut SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
) -> bool => {
        let sc = p.cfg();
        if p.excl_leaf >= 0
            || !p.predicate.is_null()
            || sc.shape.ndims != 0
            || sc.shape.nrollups != 0
            || (CSiftMeasMask { w: sc.shape.bin_meas.w }).any()
            || sc.shape.ndsets != 0
            || !sc.map_meas.is_null()
            || !sc.list_meas.is_null()
            || sc.path_meas.any()
            || (s.d.ext_flags & SIFT_PART_EXT_PREAGG) == 0
        {
            return false;
        }
        let gdir = sift_f2s_slot_gdesc(p, s, g);
        if (gdir.flags & SIFT_GDESC_PREAGG_SKIP) != 0 {
            return false;
        }
        let (mut tmin, mut tmax, mut day_id, mut month_id) = (0i64, 0i64, 0i32, 0i32);
        if sc.time_leaf >= 0 {
            let tz = sift_f2s_slot_zone(p, s, sc.time_leaf, g);
            let bounds = (tz.lo_bits as i64, tz.hi_bits as i64);
            let day = check_single_day_time_zone(tz.flags, tz.nnull, bounds.0, bounds.1, sc.time_unit);
            let Some(day) = day else {
                return false;
            };
            (tmin, tmax, day_id, month_id) = day;
        }
        let pp_ptr = slot_preagg(p, s);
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
            let ph = sift_f2s_slot_phys(p, s, sc.meas_leaf[m]);
            if !crate::pg_result_val(Some(p.relation()), || s.leaf_exact(p, ph)) {
                return false;
            }
            sphys[m] = ph;
        }
        let cd = &pp.cube[cube as usize];
        if !match_single_day_measures(
            &sphys[..u32::from(sc.shape.nmeas) as usize],
            &cd.meas_leaf[..u32::from(cd.nmeasures) as usize],
            &mut m_idx[..u32::from(sc.shape.nmeas) as usize],
        ) {
            return false;
        }
        let (mut row_count, mut ok) = (0u64, false);
        crate::pg_result(p.relation().as_ptr(), || {
            let leaves_s = sift_pg_base::guard::opt_slice_mut(all.leaf, usize::from(sc.shape.nmeas));
            sift_pg_w5a_pag_single_day_check(
                p.relation(),
                &*pp_ptr,
                cube,
                g,
                &m_idx[..usize::from(sc.shape.nmeas)],
                &sc.shape,
                &mut row_count,
                leaves_s,
                &mut ok,
            )
        });
        if !ok {
            return false;
        }
        all.row_count = row_count;
        all.has_time = sc.time_leaf >= 0;
        all.time_min = tmin;
        all.time_max = tmax;
        if sc.time_leaf >= 0 {
            sift_smonth_merge_cube(&mut *months, sc.shape, month_id, all);
            sift_sday_merge_cube(&mut *days, sc.shape, day_id, all);
        }
        true
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_slot_gdir(p_ptr: &CScopeParts, s: &CScopeSlot) -> *const CSiftGranuleDesc => { if s.gdir.get().is_null() { let part = slot_part_open(p_ptr, s); s.count.set((*part).hdr().ngranules); let mut gd = ptr::null(); let rel = p_ptr.relation().as_ptr(); let mcxt = p_ptr.cx; crate::pg_result(rel, || { let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt); sift_pg_w5a_part_granule_dir(sift_pg_base::pg::held(rel), &mut *part, &mut gd) }); s.gdir.set(gd.cast_mut()); } s.gdir.get() };
}
pub(crate) fn sift_f2s_slot_gdesc(p_ptr: &CScopeParts, s: &CScopeSlot, g: u32) -> CSiftGranuleDesc {
    granule_window(p_ptr, s, g)[0]
}
/// The window is valid until the next directory load for this slot.
pub(crate) fn granule_window<'a>(p_ptr: &CScopeParts, s: &'a CScopeSlot, g: u32) -> &'a [CSiftGranuleDesc] {
    unsafe {
        Phase::SlotGdesc.visit();
        if s.scan.is_null() {
            return &opt_slice(sift_f2s_slot_gdir(p_ptr, s), (s.phys_first + s.ng) as usize)[g as usize..];
        }
        if g < s.first.get() || g >= s.first.get() + s.count.get() {
            let part = { slot_part_open(p_ptr, s) };
            let sec = { sift_pg_w5a_part_section(&*part, SEC_GRANULE_DIR) };
            let part_ng = { (*part).hdr().ngranules };
            let gsz = size_of::<CSiftGranuleDesc>() as u64;
            {
                let p_ptr = p_ptr;
                crate::pg_result(p_ptr.relation().as_ptr(), || -> Result<(), sift_host::SiftError> {
                    if sec.is_null()
                        || part_ng < s.phys_first + s.ng
                        || (*sec).len != u64::from(part_ng) * gsz
                        || g >= s.end.get()
                    {
                        return sift_pg_w5a_seg_corrupt(
                            p_ptr.relation().as_ptr(),
                            s.part_gen,
                            c"The granule directory does not hold granule.".as_ptr(),
                        );
                    }
                    if s.count.get() != 0 {
                        sift_pg_w5a_note_window(s.scan.as_mut());
                    }
                    host_mcxt_reset(s.window)?;
                    s.zones.set(ptr::null_mut());
                    s.first.set(g);
                    s.count.set((s.end.get() - g).min(SLOT_BATCH_MAX_GRANS as u32));
                    let bytes = (s.count.get() as usize) * size_of::<CSiftGranuleDesc>();
                    let buf = alloc_typed_in::<CSiftGranuleDesc>(s.window, s.count.get() as usize, false)?;
                    s.gdir.set(buf);
                    sift_pg_part_read_sec_bytes(
                        p_ptr.base_relation(),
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
                        scan.max_window = scan.max_window.max(s.count.get());
                    }
                    Ok(())
                });
            }
        }
        &opt_slice(s.gdir.get(), s.count.get() as usize)[(g - s.first.get()) as usize..]
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_slot_phys(p: &CScopeParts, s: &CScopeSlot, leaf: i32) -> i32 => { crate::pg_result_val(Some(p.relation()), || s.column(p, leaf)).physical };
}
pub(crate) struct MappedScopeLeaf {
    pub(crate) physical: i32,
    pub(crate) direct: bool,
    pub(crate) missing_null: bool,
}
impl MappedScopeLeaf {
    pub(crate) fn direct_leaf(&self) -> i32 {
        if self.direct { self.physical } else { -1 }
    }
}
impl CScopeSlot {
    crate::scope::store::pg::pg_safe_methods! {
        pub(crate) column(&self, p: &CScopeParts, leaf: i32) -> Result<MappedScopeLeaf, sift_host::SiftError> => {
            if !self.map_read.get() {
                {
                    let part = self.open_part(p)?;
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
                    self.map.set(sift_pg_w5a_build_col_map(p.store(), p.relation(), part.as_ref())?);
                }
                self.map_read.set(true);
            }
            let Some(map) = self.map.get() else {
                return Ok(MappedScopeLeaf { physical: leaf, direct: true, missing_null: false });
            };
            // SAFETY: the map and its three cur_ncols arrays live in the parts context.
            {
                let map = map.as_ref();
                let i = leaf as usize;
                let n = usize::from(map.cur_ncols);
                if i >= n {
                    return Err(sift_host::SiftError::invariant("scope: column outside part map"));
                }
                Ok(MappedScopeLeaf {
                    physical: i32::from(opt_slice(map.phys_col, n)[i]),
                    direct: opt_slice(map.mode, n)[i] == crate::f2::scope::common::SIFT_CMAP_DIRECT as i32,
                    missing_null: opt_slice(map.missing_null, n)[i],
                })
            }
        };
    }
}
crate::scope::store::pg::pg_safe_fns! {
    slot_col_zones(p_ptr: &CScopeParts, s: &CScopeSlot, phys: i32) -> *mut CSiftZone => {
        let part = { slot_part_open(p_ptr, s) };
        let cx = if !s.window.is_null() { s.window } else { p_ptr.cx };
        let part_hdr = { &(*part).hdr() };
        let part_ng = part_hdr.ngranules;
        let ncols = part_hdr.ncols as usize;
        let zsz = size_of::<CSiftZone>();
        let len = (if !s.window.is_null() { s.count.get() } else { part_ng } as usize) * zsz;
        {
            let p_ptr = p_ptr;
            crate::pg_result(p_ptr.relation().as_ptr(), || -> Result<(), sift_host::SiftError> {
                if s.zones.get().is_null() {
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
                        if z.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                    })?;
                    s.zones.set(z);
                }
                let zones = opt_slice_mut(s.zones.get(), ncols as usize);
                if zones[phys as usize].is_null() {
                    let sec = sift_pg_w5a_part_section(&*part, SEC_ZONES);
                    let bytes = (part_ng as usize) * zsz;
                    if sec.is_null() || (*sec).len != (ncols as u64) * (bytes as u64) {
                        return sift_pg_w5a_corrupt(
                            p_ptr.relation().as_ptr(),
                            c"The zones of part are not those of its granules.".as_ptr(),
                        );
                    }
                    let mut zp = ptr::null_mut();
                    sift_pg_base::guard::call_host(|eb| {
                        zp = sift_host_alloc(cx, ptr::null_mut(), len.max(1), 0, false, eb).cast::<CSiftZone>();
                        if zp.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                    })?;
                    #[cfg(feature = "testing")]
                    if let Some(scan) = s.scan.cast::<crate::scope::store::types::CScopeCursor>().as_mut() {
                        scan.zone_bytes += len as u64;
                    }
                    zones[phys as usize] = zp;
                    let off = (phys as u64) * (bytes as u64) + u64::from(s.first.get()) * (zsz as u64);
                    sift_pg_part_read_sec_bytes(p_ptr.base_relation(), part, sec, off, len as u64, zp.cast())?;
                }
                Ok(())
            });
            opt_slice(s.zones.get(), ncols as usize)[phys as usize]
        }
    };
}
fn missing_zone(p_ptr: &CScopeParts, s: &CScopeSlot, mn: bool, g: u32) -> CSiftZone {
    {
        CSiftZone {
            lo_bits: 0,
            hi_bits: 0,
            nnull: if mn { u32::from(sift_f2s_slot_gdesc(p_ptr, s, g).nrows) } else { 0 },
            flags: SIFT_ZONE_NONE,
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_slot_zone(p_ptr: &CScopeParts, s: &CScopeSlot, leaf: i32, g: u32) -> CSiftZone => { let sc = p_ptr.cfg(); if !sc.mem.is_null() && leaf == sc.member_leaf { return CSiftZone { lo_bits: 0, hi_bits: 0, nnull: 0, flags: SIFT_ZONE_NONE }; } let col = crate::pg_result_val(Some(p_ptr.relation()), || s.column(p_ptr, leaf)); let phys = col.physical; if !s.scan.is_null() { let _ = sift_f2s_slot_gdesc(p_ptr, s, g); } if phys < 0 { missing_zone(p_ptr, s, col.missing_null, g) } else { let idx = (g - s.first.get()) as usize; opt_slice(slot_col_zones(p_ptr, s, phys), idx + 1)[idx] } };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_slot_excl(p: &CScopeParts, s: &CScopeSlot) -> bool => {
        if p.excl_leaf < 0 {
            return false;
        }
        if s.excl_zones.get().is_null() {
            let part = slot_part_open(p, s);
            let part_ng = (*part).hdr().ngranules;
            let col = crate::pg_result_val(Some(p.relation()), || s.column(p, p.excl_leaf));
            let phys = col.physical;
            if phys >= 0 {
                s.excl_zones.set(slot_col_zones(p, s, phys));
            } else {
                let p_cx = p.cx;
                pg_rs_call(p.relation().as_ptr(), |eb| {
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
                    s.excl_zones.set(ez);
                    SiftStatus::Ok
                });
                let excl_zones_s = sift_pg_base::guard::opt_slice_mut(s.excl_zones.get(), (part_ng) as usize);
                for g in 0..part_ng {
                    excl_zones_s[g as usize] = missing_zone(p, s, col.missing_null, g);
                }
            }
            let nnull: u64 = opt_slice(s.excl_zones.get(), part_ng as usize).iter().map(|z| u64::from(z.nnull)).sum();
            s.excl_all_null.set(nnull == s.d.nrows);
        }
        !s.excl_all_null.get()
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_parts_visibility_begin(p_ptr: &mut CScopeParts, plan_ptr: &CPlanSnapshot) => {
        let plan = &*plan_ptr;
        (*p_ptr).mr = CManifestRead {
            entries: plan.raw_partitions(),
            n: plan.npartitions() as i32,
            version: plan.manifest_version,
            ..CManifestRead::new_zeroed()
        };
        (*p_ptr).tails = plan.tails().as_ptr();
        p_ptr.part_id_map = crate::pg_result_val(p_ptr.base_relation(), || CGenMap::from_manifest(&p_ptr.mr));
        let np = plan.npartitions().max(1);
        pg_rs_call(p_ptr.base_relation().map_or(core::ptr::null_mut(), sift_abi::HostRel::as_ptr), |eb| {
            let pp = crate::f2::scope::store::common::host_alloc_cur(np * size_of::<*const c_void>(), true, eb);
            let pb = crate::f2::scope::store::common::host_alloc_cur(np, true, eb);
            if pp.is_null() || pb.is_null() {
                return SiftStatus::ErrOom;
            }
            (*p_ptr).px_part = pp.cast();
            (*p_ptr).px_built = pb.cast();
            SiftStatus::Ok
        });
        sift_pg_w5a_xid_cache_init((*p_ptr).xc.as_ptr().cast(), (*p_ptr).snap);
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_stored_visibility(p: &mut CScopeParts, plan_ptr: &CPlanSnapshot) => { let xmin = sift_pg_vis_snap_xmin((*p).snap); sift_f2s_parts_visibility_begin(p, plan_ptr); let tails = opt_slice(p.tails, p.mr.n.max(0) as usize); for s in (*p).slots() { let Some(k) = (*p).part_id_map.find(s.part_id + 1) else { s.partition.set(-1); continue; }; s.partition.set(k as i32); s.px_lazy.set(tails[k as usize].pd_head != INVALID_BLOCK_NUMBER); s.px.set(s.bridge_dead); s.unseen.set(s.px_lazy.get() || !s.px.get().is_null() || !(sift_pg_vis_part_inserts_settled(&s.d, xmin))); } };
}
pub(crate) fn sift_f2s_slot_gran_map<'a>(p: &CScopeParts, s: &CScopeSlot, g: u32) -> Option<GranuleDeltas<'a>> {
    unsafe {
        if p.live_overlay.get() {
            return None;
        }
        let cd_p = p.cd.as_ptr();
        if !ptr::eq(p.cd_slot.get(), s) {
            crate::pg_result(p.relation().as_ptr(), || -> Result<(), sift_host::SiftError> {
                let cx = p.cd_cx.reset(p, c"sift scope column delta")?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let res: Result<(), sift_host::SiftError> = (|| {
                    *cd_p = ptr::null_mut();
                    let tails = opt_slice(p.tails, p.mr.n.max(0) as usize);
                    if let Some(k) = p.part_id_map.find(s.part_id + 1)
                        && tails[k as usize].has_col_delta
                    {
                        let part = slot_part_open(p, s);
                        *cd_p = part_deltas(
                            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(
                                sift_pg_base::pg::xact::current_context(),
                            ),
                            p.relation(),
                            &p.mr.entries()[k as usize],
                            tails.get(k as usize),
                            p.mr.version,
                            &*part,
                            &mut *p.xc.as_ptr().cast(),
                            |_| Ok(()),
                        )?
                        .map_or(core::ptr::null_mut(), |m| m.into_raw());
                    }
                    p.cd_slot.set(s);
                    Ok(())
                })();
                drop(_mcxt);
                res
            });
        }
        PartDeltas::new((*cd_p).as_ref()?).granule(g)
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_slot_dv(p_ptr: &CScopeParts, s: &CScopeSlot, g: u32) -> *const CScopeDvGran => {
        if s.d.dv_blk == INVALID_BLOCK_NUMBER {
            return ptr::null();
        }
        if !s.dv_read.get() {
            let dir = sift_f2s_slot_gdir(p_ptr, s);
            let part = slot_part_open(p_ptr, s);
            let part_ng = ((*part).hdr().ngranules) as usize;
            let mut dv = ptr::null_mut();
            let (rel, mcxt) = (p_ptr.relation().as_ptr(), p_ptr.cx);
            let part_id = s.part_id as u32;
            let mut dv_stream_len = s.dv_stream_len.get();
            crate::pg_result(rel, || {
                let rows: Vec<u16> = opt_slice(dir, part_ng).iter().map(|d| d.nrows).collect();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_dv_read_stream(rel, &s.d, part_id, rows.as_ptr(), &mut dv_stream_len, &mut dv)
            });
            s.dv_stream_len.set(dv_stream_len);
            s.dv.set(dv);
            s.dv_read.set(true);
        }
        sift_pg_w5a_dv_granule(&*s.dv.get(), g)
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_parts_of_manifest(p: &CScopeParts, mr_ptr: &CManifestRead, flags: u32) => {
        let mr = mr_ptr;
        let mut base = 0u32;
        crate::pg_try_fn(p.relation().as_ptr(), || {
            for e in mr.entries() {
                let parts = sift_pg_manifest_read_parts(p.base_relation(), e)?;
                for pd in parts.as_deref().unwrap_or_default() {
                    let at_wm = (flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                    if !at_wm {
                        continue;
                    }
                    let part =
                        super::pg_leaf::sift_pg_part_open_desc(Some(p.relation()), pd, e.part_id as u32)?.as_ptr();
                    let ng = (*part).hdr().ngranules;
                    if ng == 0 {
                        continue;
                    }
                    p.add_slot(CScopeSlot::new(pd, e.part_id, base, ng, 0))?.part.set(part);
                    base += ng;
                }
            }
            Ok(())
        });
        let _ = size_of::<CF2Store>();
    };
}
