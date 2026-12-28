pub(crate) use crate::leaf::ops::{
    SiftF2ePgPinRangeZoneArgs, sift_f2e_pg_f2scan_zones, sift_f2e_pg_pin_range_zone,
    sift_f2e_pg_pin_zones, sift_f2e_pg_scan_set_dyn_preds, sift_f2e_pg_scan_set_zones,
};
pub(crate) mod agg_zones;
pub(crate) mod batch;
pub(crate) mod ext_preds;
use crate::source::pred::set_meets_i64;
pub use agg_zones::*;
pub use batch::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
pub use ext_preds::*;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NOTNULL, SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_INT8, SIFT_COLT_VARLENA,
};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_agg_exec::sip::sift_sip_probe_granule;
pub use sift_pg_f2_storage::host::{CSiftF2KeyRange, CSiftF2KeySetPrefix, CSiftF2KeySetTail};
use sift_pg_f2_storage::manifest::core::sift_manifest_overlaps;
use sift_pg_f2_storage::storage::abi::consts::SIFT_F2_MAX_RANGES;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::part::prune::{sift_f2_entry_overlaps, sift_f2_part_overlaps};
pub use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftColPrune;
use sift_pg_table::col::api::SiftColSchema;
#[derive(Copy, Clone, Debug)]
pub(crate) struct ZoneSrc {
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
}
struct ZonesExcBlocksPredArgs {
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const c_void,
    def: *const SiftColDef,
    p: *const SiftColPred,
    exc: *const c_void,
    nexc: c_int,
    g: u32,
    leaf: c_int,
}
#[inline]
unsafe fn sift_f2_exc_blocks_pred(
    ZonesExcBlocksPredArgs {
        rel,
        pin,
        part,
        def,
        p,
        exc,
        nexc,
        g,
        leaf,
    }: ZonesExcBlocksPredArgs,
) -> bool {
    unsafe {
        sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_blocks_pred(
            sift_pg_f2_storage::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                rel,
                pin: pin.cast(),
                part: part.cast(),
                def: def.cast(),
                pred: p.cast(),
                ex: exc.cast(),
                nex: nexc,
                g,
                col: leaf,
            },
        )
    }
}
use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;
use crate::preagg::dist::zone_has_int_range;
#[inline]
unsafe fn def_is_range_lane(d: *const SiftColDef) -> bool {
    unsafe {
        let dr = &*d;
        if dr.lane == 0 || (dr.flags & SIFT_COLD_SHAPE) == 0 {
            return false;
        }
        let head = &*d.sub(usize::from(dr.lane));
        head.lane == 0
            && head.col_type == SIFT_COLT_VARLENA
            && (head.flags & SIFT_COLD_SHAPE) != 0
            && (head.flags & SIFT_COLD_NET) == 0
            && head.lanes == 3
    }
}
use crate::preagg::elem::def_has_kinds;
pub(crate) unsafe fn scan_set_zones_impl(
    scan: *mut sift_abi::HostIndexScan,
    zones: *const CSiftColPrune,
    nzones: c_int,
) {
    unsafe { sift_f2e_pg_scan_set_zones(scan, zones, nzones) };
}
pub unsafe fn sift_f2_scan_set_dyn_preds(
    scan: *mut sift_abi::HostIndexScan,
    preds: *const c_void,
    npreds: c_int,
) {
    unsafe { sift_f2e_pg_scan_set_dyn_preds(scan, preds, npreds) };
}
struct TableRangeAdmitsArgs<'a0> {
    rel: *mut HostRel,
    pin: *mut c_void,
    z: &'a0 CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
    phys: *const i16,
}
unsafe fn table_range_admits(
    TableRangeAdmitsArgs {
        rel,
        pin,
        z,
        g,
        nrows,
        exc,
        nexc,
        phys,
    }: TableRangeAdmitsArgs<'_>,
) -> bool {
    unsafe {
        let head = z.range_head - 1;
        let leaf = if phys.is_null() {
            head
        } else {
            i32::from(*phys.add(head as usize))
        };
        if leaf < 0 {
            return true;
        }
        let mut nvalues = 0u32;
        let mut rmin = [0i64; 2];
        let mut rmax = [0i64; 2];
        if !sift_f2e_pg_pin_range_zone(SiftF2ePgPinRangeZoneArgs {
            rel,
            pin,
            g,
            leaf,
            range_type: z.range_type,
            nvalues_out: &mut nvalues,
            min_out: rmin.as_mut_ptr(),
            max_out: rmax.as_mut_ptr(),
            err: SiftErrBuf::uninit_header().as_mut_ptr(),
        }) {
            return true;
        }
        if nvalues == 0 {
            return false;
        }
        let empty_cstr = c"".as_ptr();
        let d = SiftColDef {
            id: 0,
            parent: -1,
            kind: 0,
            store: SIFT_COLS_INT,
            flags: 0,
            attno: 0,
            col_type: SIFT_COLT_INT8,
            path: empty_cstr,
            scale: 0,
            lanes: 0,
            lane: 0,
            name: ptr::null(),
        };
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
            let has_exc = sift_f2_exc_blocks_pred(ZonesExcBlocksPredArgs {
                rel,
                pin: pin.cast(),
                part: ptr::null(),
                def: core::ptr::from_ref(&d).cast(),
                p: pk.cast(),
                exc: exc.cast(),
                nexc,
                g,
                leaf,
            });
            if sift_f2_zone_verdict(&d, pk.cast(), &zone, nrows, has_exc, ptr::null_mut())
                == ZoneVerdict::ZNone
            {
                return false;
            }
        }
        true
    }
}
fn read_zone(src: &ZoneSrc, leaf: c_int, g: u32, out: &mut SiftZone) -> bool {
    unsafe {
        if leaf < 0 {
            return false;
        }
        if !src.pin.is_null() {
            let zones = sift_f2e_pg_pin_zones(
                src.rel,
                src.pin,
                leaf,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            );
            if zones.is_null() {
                return false;
            }
            *out = *zones.add(g as usize);
            return true;
        }
        let mut ncols = 0u32;
        let mut ng = 0u32;
        if !src.part.is_null() {
            let (_nc, _ng) = crate::abi_readers::part_hdr_dims(src.part.cast());
            ncols = _nc;
            ng = _ng;
        }
        if !src.zone_by_leaf.is_null() {
            if (leaf as u32) >= ncols {
                return false;
            }
            let zl = *src.zone_by_leaf.add(leaf as usize);
            if zl.is_null() {
                return false;
            }
            *out = *zl.add(g as usize);
            return true;
        }
        if src.zs.is_null() || (leaf as u32) >= ncols {
            return false;
        }
        let expect_len = (u64::from(ncols)) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
        if crate::abi_readers::sec_len(src.zs.cast()) != expect_len {
            return false;
        }
        let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * (size_of::<SiftZone>() as u64);
        sift_f2e_pg_part_read_sec(
            src.rel,
            src.part.cast(),
            src.zs.cast(),
            off,
            size_of::<SiftZone>() as u64,
            ptr::from_mut(out).cast(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}
pub(crate) struct ZoneAdmitsArgs<'a0, 'a1> {
    pub(crate) src: &'a0 ZoneSrc,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) z: &'a1 CSiftColPrune,
    pub(crate) g: u32,
    pub(crate) nrows: u32,
    pub(crate) exc: *const c_void,
    pub(crate) nexc: c_int,
    pub(crate) phys: *const i16,
}
unsafe fn zone_admits(
    ZoneAdmitsArgs {
        src,
        schema,
        z,
        g,
        nrows,
        exc,
        nexc,
        phys,
    }: ZoneAdmitsArgs<'_, '_>,
) -> bool {
    unsafe {
        if z.has_safe_guard {
            let leaf = if phys.is_null() {
                z.safe_col
            } else {
                i32::from(*phys.add(z.safe_col as usize))
            };
            let mut zv = SiftZone::default();
            if !read_zone(src, leaf, g, &mut zv) || sift_f2_exc_has(exc.cast(), nexc, g, leaf) {
                return true;
            }
            if (zv.flags & SIFT_ZONE_NONE) == 0 {
                if !zone_has_int_range(&zv) {
                    return true;
                }
                if !crate::abi_readers::time_bound_zone_safe(
                    z.safe_type,
                    z.safe_allow_inf,
                    z.safe_lo,
                    z.safe_hi,
                    zv.min_bits as i64,
                    zv.max_bits as i64,
                ) {
                    return true;
                }
            }
        }
        if !z.sip.is_null() || !z.set.is_null() {
            let leaf = if phys.is_null() {
                z.key_col
            } else {
                i32::from(*phys.add(z.key_col as usize))
            };
            let mut zv = SiftZone::default();
            let got_zone = read_zone(src, leaf, g, &mut zv);
            let has_exc = got_zone && sift_f2_exc_has(exc.cast(), nexc, g, leaf);
            if got_zone && !has_exc && zone_has_int_range(&zv) {
                let (zmin, zmax) = (zv.min_bits as i64, zv.max_bits as i64);
                let keep = if !z.sip.is_null() {
                    sift_sip_probe_granule(z.sip.cast(), zmin, zmax, z.sip_stats.cast())
                } else {
                    let sl = slice::from_raw_parts(z.set, z.nset as usize);
                    set_meets_i64(sl, zmin, zmax)
                };
                if !keep {
                    return false;
                }
            }
        }
        if z.range_head > 0 {
            if !src.pin.is_null() {
                if !table_range_admits(TableRangeAdmitsArgs {
                    rel: src.rel,
                    pin: src.pin,
                    z,
                    g,
                    nrows,
                    exc,
                    nexc,
                    phys,
                }) {
                    return false;
                }
            }
        } else if !schema.is_null() {
            let cols = (*schema).cols;
            for k in 0..z.npreds.max(0) as usize {
                let p = z.preds.add(k);
                let pcol = (*p).col;
                let leaf = if phys.is_null() {
                    pcol
                } else {
                    i32::from(*phys.add(pcol as usize))
                };
                let mut zv = SiftZone::default();
                if !read_zone(src, leaf, g, &mut zv) {
                    continue;
                }
                let def = cols.add(pcol as usize);
                let has_exc = sift_f2_exc_blocks_pred(ZonesExcBlocksPredArgs {
                    rel: src.rel,
                    pin: src.pin.cast(),
                    part: src.part.cast(),
                    def: def.cast_const().cast(),
                    p: p.cast(),
                    exc: exc.cast(),
                    nexc,
                    g,
                    leaf,
                });
                if def_is_range_lane(def) && zv.nnull > 0 {
                    let lane = c_int::from((*def).lane);
                    let head = if phys.is_null() {
                        leaf - lane
                    } else {
                        i32::from(*phys.add((pcol - lane) as usize))
                    };
                    let mut hv = SiftZone::default();
                    if !read_zone(src, head, g, &mut hv) || zv.nnull > hv.nnull {
                        continue;
                    }
                    let hdef = cols.add((pcol - lane) as usize);
                    if sift_f2_exc_blocks_pred(ZonesExcBlocksPredArgs {
                        rel: src.rel,
                        pin: src.pin.cast(),
                        part: src.part.cast(),
                        def: hdef.cast_const().cast(),
                        p: p.cast(),
                        exc: exc.cast(),
                        nexc,
                        g,
                        leaf: head,
                    }) {
                        continue;
                    }
                }
                if sift_f2_zone_verdict(def, p.cast(), &zv, nrows, has_exc, ptr::null_mut())
                    == ZoneVerdict::ZNone
                {
                    return false;
                }
            }
        }
        for kid in sift_pg_base::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
            if zone_admits(ZoneAdmitsArgs {
                src,
                schema,
                z: kid,
                g,
                nrows,
                exc,
                nexc,
                phys,
            }) == z.any
            {
                return z.any;
            }
        }
        !z.any || z.nkids == 0
    }
}
#[derive(Debug)]
pub struct SiftF2ZoneAdmitsArgs {
    pub rel: *mut HostRel,
    pub schema: *const SiftColSchema,
    pub pin: *mut sift_abi::handles::SiftF2PartPin,
    pub z: *const CSiftColPrune,
    pub g: u32,
    pub nrows: u32,
    pub exc: *const c_void,
    pub nexc: c_int,
    pub phys: *const i16,
}
pub unsafe fn sift_f2_zone_admits(
    SiftF2ZoneAdmitsArgs {
        rel,
        schema,
        pin,
        z,
        g,
        nrows,
        exc,
        nexc,
        phys,
    }: SiftF2ZoneAdmitsArgs,
) -> bool {
    if z.is_null() {
        return true;
    }
    let src = zone_src_pinned(rel, pin);
    unsafe {
        zone_admits(ZoneAdmitsArgs {
            src: &src,
            schema,
            z: &*z,
            g,
            nrows,
            exc,
            nexc,
            phys,
        })
    }
}
unsafe fn tree_leaves(z: &CSiftColPrune, leaves: *mut bool) {
    unsafe {
        if z.has_safe_guard && z.safe_col >= 0 {
            *leaves.add(z.safe_col as usize) = true;
        }
        if (!z.sip.is_null() || !z.set.is_null()) && z.key_col >= 0 {
            *leaves.add(z.key_col as usize) = true;
        }
        if z.range_head > 0 {
            *leaves.add((z.range_head - 1) as usize) = true;
        } else {
            for k in 0..z.npreds.max(0) as usize {
                let col = (*z.preds.add(k)).col;
                if col >= 0 {
                    *leaves.add(col as usize) = true;
                }
            }
        }
        for i in 0..z.nkids.max(0) as usize {
            tree_leaves(&*z.kids.add(i), leaves);
        }
    }
}
pub unsafe fn sift_f2_prune_leaves(zones: *const CSiftColPrune, nzones: c_int, leaves: *mut bool) {
    if zones.is_null() || leaves.is_null() || nzones <= 0 {
        return;
    }
    for i in 0..nzones as usize {
        unsafe { tree_leaves(&*zones.add(i), leaves) };
    }
}
pub unsafe fn sift_f2_zones_leaves(s: *const sift_abi::HostF2Scan, leaves: *mut bool) {
    if s.is_null() {
        return;
    }
    let (mut zones, mut nzones) = (ptr::null(), 0i32);
    unsafe {
        sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones);
        sift_f2_prune_leaves(zones, nzones, leaves);
    }
}
pub(crate) struct AnyZoneExcludesArgs<'a0> {
    pub(crate) src: &'a0 ZoneSrc,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) zones: *const CSiftColPrune,
    pub(crate) nzones: c_int,
    pub(crate) g: u32,
    pub(crate) nrows: u32,
    pub(crate) exc: *const c_void,
    pub(crate) nexc: c_int,
}
unsafe fn any_zone_excludes(
    AnyZoneExcludesArgs {
        src,
        schema,
        zones,
        nzones,
        g,
        nrows,
        exc,
        nexc,
    }: AnyZoneExcludesArgs<'_>,
) -> bool {
    for i in 0..nzones.max(0) as usize {
        if !unsafe {
            zone_admits(ZoneAdmitsArgs {
                src,
                schema,
                z: &*zones.add(i),
                g,
                nrows,
                exc,
                nexc,
                phys: ptr::null(),
            })
        } {
            return true;
        }
    }
    false
}
#[derive(Debug)]
pub struct SiftF2ZonesExcludeArgs {
    pub rel: *mut HostRel,
    pub s: *const sift_abi::HostF2Scan,
    pub schema: *const SiftColSchema,
    pub pin: *mut sift_abi::handles::SiftF2PartPin,
    pub g: u32,
    pub nrows: u32,
    pub exc: *const c_void,
    pub nexc: c_int,
}
pub unsafe fn sift_f2_zones_exclude(
    SiftF2ZonesExcludeArgs {
        rel,
        s,
        schema,
        pin,
        g,
        nrows,
        exc,
        nexc,
    }: SiftF2ZonesExcludeArgs,
) -> bool {
    if s.is_null() {
        return false;
    }
    let mut zones = ptr::null();
    let mut nzones = 0i32;
    unsafe { sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones) };
    let src = zone_src_pinned(rel, pin);
    unsafe {
        any_zone_excludes(AnyZoneExcludesArgs {
            src: &src,
            schema,
            zones,
            nzones,
            g,
            nrows,
            exc,
            nexc,
        })
    }
}
fn zone_src_pinned<T>(rel: *mut HostRel, pin: *mut T) -> ZoneSrc {
    ZoneSrc {
        rel,
        pin: pin.cast(),
        part: ptr::null(),
        zs: ptr::null(),
        zone_by_leaf: ptr::null(),
    }
}
