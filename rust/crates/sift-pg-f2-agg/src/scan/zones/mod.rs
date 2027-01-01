pub(crate) use crate::leaf::ops::{sift_f2e_pg_pin_range_zone, sift_f2e_pg_pin_zones};
use crate::scan::layout::{PartPin, ScanState};
pub(crate) mod agg_zones;
pub(crate) mod batch;
pub(crate) mod ext_preds;
pub use agg_zones::*;
pub use batch::*;
use core::ffi::c_int;
use core::ptr;
pub(crate) use ext_preds::agg_ext_preds;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NOTNULL,
    SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_INT8, SIFT_COLT_VARLENA,
};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::sorted::set_meets_i64;
use sift_host::SiftError;
use sift_pg_agg_exec::sip::sift_sip_probe_granule;
use sift_pg_base::guard::opt_slice;
pub use sift_pg_f2_storage::host::{CSiftF2KeyRange, CSiftF2KeySetPrefix, CSiftF2KeySetTail};
use sift_pg_f2_storage::storage::abi::base::CVariantExcSummary;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
pub use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftColPrune;
use sift_pg_table::col::api::SiftColSchema;
#[derive(Copy, Clone, Debug)]
pub(crate) struct ZoneSrc<'a> {
    rel: &'a HostRel,
    pin: Option<PartPin>,
    part: Option<&'a sift_pg_col::host::types::CSiftPart>,
    section: bool,
    zone_by_leaf: &'a [Option<core::ptr::NonNull<SiftZone>>],
}
#[inline]
unsafe fn sift_f2_exc_blocks_pred(
    src: &ZoneSrc<'_>,
    def: &SiftColDef,
    p: &SiftColPred,
    exc: &[CVariantExcSummary],
    g: u32,
    leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_f2_storage::storage::part::pin_scan::sift_rs_f2_exc_blocks_pred(
            src.rel,
            src.pin.map(|pin| &mut *pin.as_ptr().cast()),
            src.part,
            Some(&*ptr::from_ref(def).cast()),
            Some(&*ptr::from_ref(p).cast()),
            exc,
            g,
            leaf,
        )
    }
}
use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;
use crate::preagg::dist::zone_has_int_range;
#[inline]
fn def_is_range_lane(cols: &[SiftColDef], col: usize) -> bool {
    let d = &cols[col];
    if d.lane == 0 || d.flags & SIFT_COLD_SHAPE == 0 {
        return false;
    }
    let Some(index) = col.checked_sub(usize::from(d.lane)) else { return false };
    let head = &cols[index];
    head.lane == 0
        && head.col_type == SIFT_COLT_VARLENA
        && head.flags & SIFT_COLD_SHAPE != 0
        && head.flags & SIFT_COLD_NET == 0
        && head.lanes == 3
}
use crate::preagg::elem::def_has_kinds;
fn physical_leaf(phys: &[i16], col: c_int) -> c_int {
    if phys.is_empty() { col } else { i32::from(phys[col as usize]) }
}
unsafe fn table_range_admits(
    src: &ZoneSrc<'_>,
    pin: PartPin,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
    phys: &[i16],
) -> Result<bool, SiftError> {
    unsafe {
        let head = z.range_head - 1;
        let leaf = physical_leaf(phys, head);
        if leaf < 0 {
            return Ok(true);
        }
        let mut nvalues = 0u32;
        let mut rmin = [0i64; 2];
        let mut rmax = [0i64; 2];
        if !sift_f2e_pg_pin_range_zone(
            src.rel.as_ptr(),
            pin.as_ptr().cast(),
            g,
            leaf,
            z.range_type,
            &mut nvalues,
            &mut rmin[..2],
            &mut rmax[..2],
        )? {
            return Ok(true);
        }
        if nvalues == 0 {
            return Ok(false);
        }
        let mut d = SiftColDef::default().with_path_cstr(c"");
        d.parent = -1;
        d.store = SIFT_COLS_INT;
        d.col_type = SIFT_COLT_INT8;
        for k in 0..z.npreds.max(0) as usize {
            let pk = z.preds.add(k);
            let b = ((*pk).col - z.range_head) as usize;
            if b >= 2 {
                continue;
            }
            let zone = SiftZone {
                min_bits: rmin[b] as u64,
                max_bits: rmax[b] as u64,
                nnull: nrows.saturating_sub(nvalues),
                flags: 0,
            };
            let has_exc = sift_f2_exc_blocks_pred(src, &d, &*pk.cast::<SiftColPred>(), exc, g, leaf)?;
            if sift_f2_zone_verdict(&d, pk.cast(), &zone, nrows, has_exc, ptr::null_mut()) == ZoneVerdict::ZNone {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn read_zone(src: &ZoneSrc<'_>, leaf: c_int, g: u32, out: &mut SiftZone) -> Result<bool, SiftError> {
    unsafe {
        if leaf < 0 {
            return Ok(false);
        }
        if let Some(pin) = src.pin {
            let zones = sift_f2e_pg_pin_zones(src.rel.as_ptr(), pin.as_ptr().cast(), leaf)?;
            if zones.is_null() {
                return Ok(false);
            }
            *out = *zones.add(g as usize);
            return Ok(true);
        }
        let Some(part) = src.part.and_then(|part| {
            sift_pg_col::host::types::OpenPart::borrow(part)
                .ok()
                .map(sift_pg_f2_storage::storage::abi::PartViewRef::from)
        }) else {
            return Ok(false);
        };
        if leaf as u32 >= u32::from(part.ncols()) || g >= part.ngranules() {
            return Ok(false);
        }
        if !src.zone_by_leaf.is_empty() {
            let Some(&Some(zl)) = src.zone_by_leaf.get(leaf as usize) else { return Ok(false) };
            *out = *zl.as_ptr().add(g as usize);
            return Ok(true);
        }
        if !src.section {
            return Ok(false);
        }
        let Some(section) = crate::abi_readers::zone_section(part) else { return Ok(false) };
        let Some(zone) = crate::abi_readers::read_zone_at(src.rel, section, leaf, g)? else { return Ok(false) };
        *out = zone;
        Ok(true)
    }
}
unsafe fn zone_admits(
    src: &ZoneSrc<'_>,
    schema: &SiftColSchema,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
    phys: &[i16],
) -> Result<bool, SiftError> {
    unsafe {
        if z.has_safe_guard {
            let leaf = physical_leaf(phys, z.safe_col);
            let mut zv = SiftZone::default();
            if !read_zone(src, leaf, g, &mut zv)? || sift_f2_exc_has(exc.as_ptr(), exc.len() as c_int, g, leaf) {
                return Ok(true);
            }
            if (zv.flags & SIFT_ZONE_NONE) == 0 {
                if !zone_has_int_range(&zv) {
                    return Ok(true);
                }
                if !crate::abi_readers::time_bound_zone_safe(
                    z.safe_type,
                    z.safe_allow_inf,
                    z.safe_lo,
                    z.safe_hi,
                    zv.min_bits as i64,
                    zv.max_bits as i64,
                ) {
                    return Ok(true);
                }
            }
        }
        if !z.sip.is_null() || !z.set.is_null() {
            let leaf = physical_leaf(phys, z.key_col);
            let mut zv = SiftZone::default();
            let got_zone = read_zone(src, leaf, g, &mut zv)?;
            let has_exc = got_zone && sift_f2_exc_has(exc.as_ptr(), exc.len() as c_int, g, leaf);
            if got_zone && !has_exc && zone_has_int_range(&zv) {
                let (zmin, zmax) = (zv.min_bits as i64, zv.max_bits as i64);
                let keep = if !z.sip.is_null() {
                    sift_sip_probe_granule(z.sip.cast(), zmin, zmax, z.sip_stats.cast())
                } else {
                    let sl = sift_pg_base::guard::opt_slice(z.set, z.nset as usize);
                    set_meets_i64(sl, zmin, zmax)
                };
                if !keep {
                    return Ok(false);
                }
            }
        }
        if z.range_head > 0 {
            if let Some(pin) = src.pin {
                if !table_range_admits(src, pin, z, g, nrows, exc, phys)? {
                    return Ok(false);
                }
            }
        } else {
            let cols = schema.cols();
            for k in 0..z.npreds.max(0) as usize {
                let p = z.preds.add(k);
                let pcol = (*p).col;
                let leaf = physical_leaf(phys, pcol);
                let mut zv = SiftZone::default();
                if !read_zone(src, leaf, g, &mut zv)? {
                    continue;
                }
                let def = &cols[pcol as usize];
                let has_exc = sift_f2_exc_blocks_pred(src, def, &*p.cast::<SiftColPred>(), exc, g, leaf)?;
                if def_is_range_lane(cols, pcol as usize) && zv.nnull > 0 {
                    let lane = c_int::from(def.lane);
                    let head = physical_leaf(phys, pcol - lane);
                    let mut hv = SiftZone::default();
                    if !read_zone(src, head, g, &mut hv)? || zv.nnull > hv.nnull {
                        continue;
                    }
                    let hdef = &cols[(pcol - lane) as usize];
                    if sift_f2_exc_blocks_pred(src, hdef, &*p.cast::<SiftColPred>(), exc, g, head)? {
                        continue;
                    }
                }
                if sift_f2_zone_verdict(def, p.cast(), &zv, nrows, has_exc, ptr::null_mut()) == ZoneVerdict::ZNone {
                    return Ok(false);
                }
            }
        }
        for kid in sift_pg_base::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
            if zone_admits(src, schema, kid, g, nrows, exc, phys)? == z.any {
                return Ok(z.any);
            }
        }
        Ok(!z.any || z.nkids == 0)
    }
}
pub unsafe fn sift_f2_zone_admits(
    rel: &HostRel,
    schema: &SiftColSchema,
    pin: &mut CSiftF2PartPin,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
    phys: &[i16],
) -> Result<bool, SiftError> {
    unsafe { zone_admits(&zone_src_pinned(rel, pin), schema, z, g, nrows, exc, phys) }
}
unsafe fn tree_leaves(z: &CSiftColPrune, leaves: &mut [bool]) {
    unsafe {
        if z.has_safe_guard && z.safe_col >= 0 {
            leaves[z.safe_col as usize] = true;
        }
        if (!z.sip.is_null() || !z.set.is_null()) && z.key_col >= 0 {
            leaves[z.key_col as usize] = true;
        }
        if z.range_head > 0 {
            leaves[(z.range_head - 1) as usize] = true;
        } else {
            for pred in crate::guard::opt_slice(z.preds, z.npreds.max(0) as usize) {
                let col = pred.col;
                if col >= 0 {
                    leaves[col as usize] = true;
                }
            }
        }
        for kid in crate::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
            tree_leaves(kid, leaves);
        }
    }
}
pub unsafe fn sift_f2_prune_leaves(zones: &[CSiftColPrune], leaves: &mut [bool]) {
    for zone in zones {
        unsafe { tree_leaves(zone, leaves) };
    }
}
pub unsafe fn sift_f2_zones_leaves(s: &sift_abi::HostF2Scan, leaves: &mut [bool]) {
    unsafe {
        let s = ScanState::of(s);
        sift_f2_prune_leaves(opt_slice(s.zones.get(), s.nzones.get().max(0) as usize), leaves);
    }
}
unsafe fn any_zone_excludes(
    src: &ZoneSrc<'_>,
    schema: &SiftColSchema,
    zones: &[CSiftColPrune],
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
) -> Result<bool, SiftError> {
    unsafe {
        for zone in zones {
            if !zone_admits(src, schema, zone, g, nrows, exc, &[])? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

use sift_pg_f2_storage::storage::abi::structs::CSiftF2PartPin;
pub unsafe fn sift_f2_zones_exclude(
    rel: &HostRel,
    s: &sift_abi::HostF2Scan,
    schema: &SiftColSchema,
    pin: &mut CSiftF2PartPin,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
) -> Result<bool, SiftError> {
    unsafe {
        let s = ScanState::of(s);
        any_zone_excludes(
            &zone_src_pinned(rel, pin),
            schema,
            opt_slice(s.zones.get(), s.nzones.get().max(0) as usize),
            g,
            nrows,
            exc,
        )
    }
}
fn zone_src_pinned<'a>(rel: &'a HostRel, pin: &'a mut CSiftF2PartPin) -> ZoneSrc<'a> {
    ZoneSrc { rel, pin: PartPin::new(ptr::from_mut(pin).cast()), part: None, section: false, zone_by_leaf: &[] }
}
