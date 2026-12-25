//! C-ABI FFI cutover for:
//! - `src/col/f2/scan/survey.c`
//! - `src/col/f2/scan/stride.c`
//! - `src/col/f2/scan/frontier.c`

use crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_cands_next;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_f2_agg::scan::{
    FrontierBound, FrontierGran, FrontierPart, sort_frontier_grans, sort_frontier_parts,
};

use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_derived_compact_ffi::scope::sift_scope_router_sparse;
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi::CVariantExcSummary;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::prune_ffi::sift_f2_time_window_leaf;
use crate::f2e_f2agg_ffi::host_free_ptr;
use crate::flip7_core_root::range::{SiftBound, SiftComp, sift_bound_comp, sift_bound_unpack};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_release;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2as_ffi::pg_leaf::{
    CSiftPlanPartList, OFF_PLAN_MVER, OFF_PLAN_PARTITIONS, OFF_PLAN_PARTLISTS, OFF_PLAN_TAILS,
    rd_off, sift_f2as_pg_f2_rel, sift_f2as_pg_frontier_partition_step,
    sift_f2as_pg_frontier_scan_span, sift_f2as_pg_frontier_unit_call,
    sift_f2as_pg_frontier_walk_begin, sift_f2as_pg_part_key_marks, sift_f2as_pg_pending_head,
    sift_f2as_pg_pin_aux, sift_f2as_pg_pin_exc, sift_f2as_pg_pin_open, sift_f2as_pg_pin_unhold,
    sift_f2as_pg_point_dir_cands, sift_f2as_pg_scan_survey, sift_f2as_pg_stat_add,
    sift_f2as_pg_stride_read_tstride, sift_f2as_pg_stride_sub_count,
    sift_f2as_pg_stride_sub_overlaps, sift_f2as_pg_stride_sub_time, wr_off,
};

use sift_abi::format::{SIFT_KEY_DESC, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
const SIFT_CDLA_DIRTY_TIME0: u16 = 1 << 0;
const SIFT_CDLA_DIRTY_TIME1: u16 = 1 << 1;
const SIFT_KEY_SUBGRAN_ROWS: u32 = 256;
const SIFT_TSTRIDE_ROWS: i32 = 256;
const SEC_GRANULE_TSTRIDE: u16 = 16;
const SIFT_KEY_PLAN_RANGES: u32 = 2;

pub(crate) const OFF_S_BOUND: usize = 48;
pub(crate) const OFF_S_BOUND_SINK_LEAF: usize = 56;
pub(crate) const OFF_S_SINK_LEAVES: usize = 104;
const OFF_S_PREDS: usize = 152;
const OFF_S_NPRED: usize = 168;
const OFF_S_KEYPLAN: usize = 2576;
const OFF_S_ROUTER: usize = 4008;
const OFF_S_GRANS: usize = 5512;
const OFF_GRANS_PRUNED_ZONE: usize = 8;

const OFF_PP_EXC: usize = 32;
const OFF_PP_NEXC: usize = 40;
const OFF_PP_PATCH: usize = 48;
const OFF_PP_NPATCH: usize = 56;
const OFF_PP_STRIDE_LEAF: usize = 60;
const OFF_PP_STRIDE_LO: usize = 64;
const OFF_PP_STRIDE_HI: usize = 72;
const OFF_PP_STRIDE_ZONES: usize = 80;
const OFF_PP_DAYMASK: usize = 88;
const OFF_PP_DM_USE: usize = 96;
const OFF_PP_DM_LO: usize = 104;
const OFF_PP_DM_HI: usize = 112;
const OFF_PP_SUB_KM: usize = 120;
const OFF_PP_SUB_PLAN: usize = 128;
const OFF_PP_SUB_TIME_USE: usize = 136;
const OFF_PP_SUB_TIME_LO: usize = 144;
const OFF_PP_SUB_TIME_HI: usize = 152;
const OFF_KM_NKEY: usize = 12;
const OFF_KM_KEY_BYTES: usize = 13;
const OFF_KM_HAS_SUB: usize = 16;
const OFF_KM_SUB_TIME_COL: usize = 20;
const OFF_DM_COL: usize = 24;

/// C-ABI mirror of `SiftF2Bound` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

impl CSiftF2Bound {
    #[inline]
    pub const fn to_frontier(self) -> FrontierBound {
        FrontierBound {
            active: self.active,
            desc: self.desc,
            nulls_first: self.nulls_first,
            ties: self.ties,
            worst_null: self.worst_null,
            value: self.value,
        }
    }
}

/// Extracted view for `sift_f2_walk_units_frontier`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CFrontierWalkView {
    bound: *const CSiftF2Bound,
    bleaf: c_int,
    lead_key: bool,
    sort_flag0: u32,
    time_slot: c_int,
    npartitions: c_int,
    first: c_int,
    manifest_ver: u64,
    staged_px: *const c_void,
    tails: *const c_void,
    plan_hydrated: *const c_void,
}

/// Extracted view for one partition's parts in `sift_f2_walk_units_frontier`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CFrontierPartInfo {
    desc: *const CSiftPartDesc,
    has_col_delta: bool,
    cd_flags: u16,
    wanted: bool,
    in_time: bool,
}

/// Extracted view for `sift_f2_scan_stride_mask`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CStrideMaskView {
    sub_km: *const c_void,
    sub_plan: *const c_void,
    sub_time_use: bool,
    sub_time_col: u16,
    sub_time_lo: i64,
    sub_time_hi: i64,
    key_ok_init: bool,
    sub_key_bytes: u8,
    stride_zones: *const SiftZone,
    stride_leaf: c_int,
    stride_lo: i64,
    stride_hi: i64,
    exc: *const c_void,
    nexc: c_int,
    patch: *const c_void,
    npatch: c_int,
}

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::prune::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};

#[inline]
fn f64_order_i64(mut d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    if d == 0.0 {
        d = 0.0;
    }
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

#[inline]
pub(crate) fn zone_ordered_range(z: &SiftZone) -> Option<(i64, i64)> {
    if (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)) != 0 {
        return None;
    }
    if (z.flags & SIFT_ZONE_FLOAT) != 0 {
        let lo = f64_order_i64(f64::from_bits(z.min_bits));
        let hi = if (z.flags & SIFT_ZONE_HAS_NAN) != 0 {
            i64::MAX
        } else {
            f64_order_i64(f64::from_bits(z.max_bits))
        };
        return Some((lo, hi));
    }
    Some((z.min_bits as i64, z.max_bits as i64))
}

#[inline]
const fn time_meets(tmin: i64, tmax: i64, lo: i64, hi: i64) -> bool {
    tmin <= tmax && lo <= tmax && hi >= tmin
}

#[inline]
unsafe fn col_bits_any(words: *const u64, nbits: u32) -> u64 {
    if words.is_null() {
        return 0;
    }
    let nw = nbits.div_ceil(64) as usize;
    for w in 0..nw {
        // SAFETY: `w < nw` within `words`.
        if unsafe { *words.add(w) } != 0 {
            return 1;
        }
    }
    0
}

#[inline]
fn bound_lead_int(packed: *const u8, flags: u32) -> Option<i64> {
    let mut b: SiftBound = unsafe { core::mem::zeroed() };
    let mut stored = 0i64;
    if !unsafe { sift_bound_unpack(packed, &mut b) } {
        return None;
    }
    if unsafe { sift_bound_comp(&b, 0, &mut stored) } != SiftComp::Value {
        return None;
    }
    Some(if (flags & SIFT_KEY_DESC) != 0 {
        !stored
    } else {
        stored
    })
}

#[inline]
pub(crate) unsafe fn frontier_note_pruned(s: *mut c_void, n: u32) {
    unsafe { sift_f2as_pg_stat_add(0, u64::from(n)) };
    let grans = unsafe { rd_off::<*mut u8>(s, OFF_S_GRANS) };
    if !grans.is_null() {
        unsafe { *grans.add(OFF_GRANS_PRUNED_ZONE).cast::<u64>() += u64::from(n) };
    }
}

#[inline]
unsafe fn frontier_part_ngranules(plan: *const c_void, pi: c_int, pj: c_int) -> u32 {
    let lists = unsafe { rd_off::<*const CSiftPlanPartList>(plan, OFF_PLAN_PARTLISTS) };
    unsafe { (*(*lists.add(pi as usize)).parts.add(pj as usize)).ngranules }
}

/// Rust worker behind `sift_f2_scan_survey` (`survey.c`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_survey(
    scan: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: u64 = if scan.is_null() {
        0
    } else {
        unsafe { sift_f2as_pg_scan_survey(scan, err) }
    };
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_f2_scan_stride_begin` (`stride.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_stride_begin(
    rel: *mut c_void,
    s: *const c_void,
    pin: *mut c_void,
    pp: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        unsafe {
            wr_off(pp, OFF_PP_STRIDE_ZONES, ptr::null::<SiftZone>());
            wr_off(pp, OFF_PP_DAYMASK, ptr::null::<c_void>());
            wr_off(pp, OFF_PP_DM_USE, false);
            wr_off(pp, OFF_PP_SUB_KM, ptr::null::<c_void>());
            wr_off(pp, OFF_PP_SUB_PLAN, ptr::null::<c_void>());
            wr_off(pp, OFF_PP_SUB_TIME_USE, false);
        }
        let npreds = unsafe { rd_off::<c_int>(s, OFF_S_NPRED) };
        if npreds <= 0 {
            return;
        }
        let preds = unsafe { rd_off::<*const c_void>(s, OFF_S_PREDS) };
        let f = unsafe { sift_f2as_pg_f2_rel(rel, err) };
        if err_failed(err) || f.is_null() {
            return;
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        let dm = unsafe { sift_f2as_pg_pin_aux(rel, pin_p, 4, 0, err) };
        if err_failed(err) {
            return;
        }
        let query_tw = |col: c_int| -> (bool, i64, i64) {
            let (mut use_w, mut lo, mut hi) = (false, 0i64, 0i64);
            let ok = unsafe {
                sift_f2_time_window_leaf(col, preds.cast(), npreds, &mut use_w, &mut lo, &mut hi)
            };
            (ok && use_w, lo, hi)
        };
        unsafe { wr_off(pp, OFF_PP_DAYMASK, dm) };
        if !dm.is_null() {
            let dm_col = c_int::from(unsafe { rd_off::<u16>(dm, OFF_DM_COL) });
            let (dm_use, dm_lo, dm_hi) = query_tw(dm_col);
            unsafe {
                wr_off(pp, OFF_PP_DM_USE, dm_use);
                wr_off(pp, OFF_PP_DM_LO, dm_lo);
                wr_off(pp, OFF_PP_DM_HI, dm_hi);
            }
        }
        let part = unsafe { (*pin_p).part };
        let km = unsafe { sift_f2as_pg_part_key_marks(rel, part, f, err) };
        if err_failed(err) {
            return;
        }
        if !km.is_null() && unsafe { rd_off::<bool>(km, OFF_KM_HAS_SUB) } {
            unsafe { wr_off(pp, OFF_PP_SUB_KM, km) };
            let kp_ptr = unsafe { s.cast::<u8>().add(OFF_S_KEYPLAN) };
            if unsafe { rd_off::<u32>(kp_ptr.cast(), 0) } == SIFT_KEY_PLAN_RANGES {
                unsafe { wr_off(pp, OFF_PP_SUB_PLAN, kp_ptr.cast::<c_void>()) };
            }
            let stc = unsafe { rd_off::<u16>(km, OFF_KM_SUB_TIME_COL) };
            if stc > 0 {
                let (su, slo, shi) = query_tw(c_int::from(stc) - 1);
                unsafe {
                    wr_off(pp, OFF_PP_SUB_TIME_USE, su);
                    wr_off(pp, OFF_PP_SUB_TIME_LO, slo);
                    wr_off(pp, OFF_PP_SUB_TIME_HI, shi);
                }
            }
        }
        if !unsafe { sift_part_section(part.cast(), SEC_GRANULE_TSTRIDE) }.is_null() {
            let sl = c_int::from(unsafe { (*f).spec.time_col }) - 1;
            unsafe { wr_off(pp, OFF_PP_STRIDE_LEAF, sl) };
            if sl >= 0 {
                let (use_s, slo, shi) = query_tw(sl);
                unsafe {
                    wr_off(pp, OFF_PP_STRIDE_LO, slo);
                    wr_off(pp, OFF_PP_STRIDE_HI, shi);
                }
                if use_s {
                    let sz = unsafe { sift_f2as_pg_pin_aux(rel, pin_p, 3, sl as u32, err) };
                    if !err_failed(err) {
                        unsafe { wr_off(pp, OFF_PP_STRIDE_ZONES, sz) };
                    }
                }
            }
        }
    })();
    err_status(err)
}

/// Rust worker behind `sift_f2_scan_stride_mask` (`stride.c`).
///
/// # Safety
/// Pointers must be valid; `active` covers `nrows` bits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_stride_mask(
    rel: *mut c_void,
    part: *const c_void,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        let km = unsafe { rd_off::<*const c_void>(pp, OFF_PP_SUB_KM) };
        let has_sub = !km.is_null() && unsafe { rd_off::<bool>(km, OFF_KM_HAS_SUB) };
        let sub_plan = unsafe { rd_off::<*const c_void>(pp, OFF_PP_SUB_PLAN) };
        let exc = unsafe { rd_off::<*const c_void>(pp, OFF_PP_EXC) };
        let nexc = unsafe { rd_off::<c_int>(pp, OFF_PP_NEXC) };
        let patch = unsafe { rd_off::<*const c_void>(pp, OFF_PP_PATCH) };
        let npatch = unsafe { rd_off::<c_int>(pp, OFF_PP_NPATCH) };
        let mut key_ok_init = has_sub && !sub_plan.is_null();
        if key_ok_init {
            let f = unsafe { sift_f2as_pg_f2_rel(rel, err) };
            if err_failed(err) || f.is_null() {
                break 'body;
            }
            let km_nkey = c_int::from(unsafe { rd_off::<u8>(km, OFF_KM_NKEY) });
            let lim = unsafe { (*f).nkey }.min(km_nkey).max(0) as usize;
            for k in 0..lim {
                let kc = c_int::from(unsafe { (*f).key_cols[k] });
                if unsafe {
                    sift_f2_exc_has(patch.cast(), npatch, g, kc)
                        || sift_f2_exc_has(exc.cast(), nexc, g, kc)
                } {
                    key_ok_init = false;
                    break;
                }
            }
        }
        let mv = CStrideMaskView {
            sub_km: if has_sub { km } else { ptr::null() },
            sub_plan,
            sub_time_use: unsafe { rd_off(pp, OFF_PP_SUB_TIME_USE) },
            sub_time_col: if !km.is_null() {
                unsafe { rd_off(km, OFF_KM_SUB_TIME_COL) }
            } else {
                0
            },
            sub_time_lo: unsafe { rd_off(pp, OFF_PP_SUB_TIME_LO) },
            sub_time_hi: unsafe { rd_off(pp, OFF_PP_SUB_TIME_HI) },
            key_ok_init,
            sub_key_bytes: if !km.is_null() {
                unsafe { rd_off(km, OFF_KM_KEY_BYTES) }
            } else {
                0
            },
            stride_zones: unsafe { rd_off(pp, OFF_PP_STRIDE_ZONES) },
            stride_leaf: unsafe { rd_off(pp, OFF_PP_STRIDE_LEAF) },
            stride_lo: unsafe { rd_off(pp, OFF_PP_STRIDE_LO) },
            stride_hi: unsafe { rd_off(pp, OFF_PP_STRIDE_HI) },
            exc,
            nexc,
            patch,
            npatch,
        };

        if !mv.sub_km.is_null() && (!mv.sub_plan.is_null() || mv.sub_time_use) {
            let key_ok = mv.key_ok_init;
            let time_ok = mv.sub_time_use && mv.sub_time_col > 0 && {
                let tc = i32::from(mv.sub_time_col) - 1;
                unsafe {
                    !sift_f2_exc_has(mv.patch.cast(), mv.npatch, g, tc)
                        && !sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, tc)
                }
            };
            let nf = unsafe { sift_f2as_pg_stride_sub_count(mv.sub_km, g) };
            let expected_nf = (nrows.max(0) as u32).div_ceil(SIFT_KEY_SUBGRAN_ROWS);
            if (key_ok || time_ok) && nf == expected_nf {
                for i in 0..nf {
                    let mut keep = true;
                    if key_ok {
                        // SAFETY: pure key-plan subgranule overlap check.
                        keep = unsafe {
                            sift_f2as_pg_stride_sub_overlaps(
                                mv.sub_plan,
                                mv.sub_km,
                                g,
                                i,
                                mv.sub_key_bytes,
                            )
                        };
                    }
                    if keep && time_ok {
                        let mut tmin = 0i64;
                        let mut tmax = 0i64;
                        // SAFETY: reads subgranule time bounds.
                        let has_t = unsafe {
                            sift_f2as_pg_stride_sub_time(mv.sub_km, g, i, &mut tmin, &mut tmax)
                        };
                        let meets = time_meets(tmin, tmax, mv.sub_time_lo, mv.sub_time_hi);
                        if has_t && (tmin > tmax || !meets) {
                            keep = false;
                        }
                    }
                    if !keep {
                        // SAFETY: `i < nf`, each subgranule is 2 u64 words (128 bits).
                        let words = unsafe {
                            active.add((i as usize) * (SIFT_KEY_SUBGRAN_ROWS as usize / 64))
                        };
                        // SAFETY: counts pruned bits and zeroes subgranule bitmap.
                        unsafe {
                            let bits = col_bits_any(words, SIFT_KEY_SUBGRAN_ROWS);
                            sift_f2as_pg_stat_add(1, bits);
                            ptr::write_bytes(
                                words.cast::<u8>(),
                                0,
                                (SIFT_KEY_SUBGRAN_ROWS / 8) as usize,
                            );
                        }
                    }
                }
            }
        }

        // SAFETY: checks exception summary for `stride_leaf`.
        let stride_exc = unsafe { sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, mv.stride_leaf) };
        if mv.stride_zones.is_null() || stride_exc {
            break 'body;
        }
        // SAFETY: `g` indexes `mv.stride_zones`.
        let z = unsafe { &*mv.stride_zones.add(g as usize) };
        if (z.min_bits as i64) >= mv.stride_lo && (z.max_bits as i64) <= mv.stride_hi {
            break 'body;
        }
        let mut n = 0i32;
        // SAFETY: guarded `sift_part_read_tstride` + corruption check hook.
        let strides = unsafe { sift_f2as_pg_stride_read_tstride(rel, part, g, nrows, &mut n, err) };
        if err_failed(err) || strides.is_null() {
            break 'body;
        }
        for i in 0..n.max(0) as usize {
            // SAFETY: `i < n`.
            let st = unsafe { &*strides.add(i) };
            if !time_meets(st.time_min, st.time_max, mv.stride_lo, mv.stride_hi) {
                // SAFETY: each stride is 4 u64 words (256 bits).
                let words = unsafe { active.add(i * (SIFT_TSTRIDE_ROWS as usize / 64)) };
                // SAFETY: counts pruned bits and zeroes stride bitmap.
                unsafe {
                    let bits = col_bits_any(words, SIFT_TSTRIDE_ROWS as u32);
                    sift_f2as_pg_stat_add(1, bits);
                    ptr::write_bytes(words.cast::<u8>(), 0, (SIFT_TSTRIDE_ROWS / 8) as usize);
                }
            }
        }
        // SAFETY: frees host-allocated `strides`.
        unsafe { host_free_ptr(strides.cast::<c_void>()) };
    };
    err_status(err)
}

/// Rust worker behind `sift_f2_scan_point` (`stride.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_scan_point(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    patched: bool,
    cands: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *mut c_void = (|| -> *mut c_void {
        let npreds = unsafe { rd_off::<c_int>(s, OFF_S_NPRED) };
        if npreds <= 0 || patched {
            return ptr::null_mut();
        }
        let pin_p = pin.cast::<CSiftF2PartPin>();
        let router = unsafe { rd_off::<*const c_void>(s, OFF_S_ROUTER) };
        let part = unsafe { (*pin_p).part };
        if !router.is_null()
            && unsafe {
                sift_scope_router_sparse(
                    router.cast(),
                    (*pin_p).desc.part_gen,
                    (*part).hdr.ngranules,
                )
            }
        {
            return ptr::null_mut();
        }
        let pd = unsafe { sift_f2as_pg_pin_aux(rel, pin_p, 5, 0, err) };
        if err_failed(err) || pd.is_null() {
            return ptr::null_mut();
        }
        let preds = unsafe { rd_off::<*const c_void>(s, OFF_S_PREDS) };
        if unsafe {
            sift_f2as_pg_point_dir_cands(rel, part, pd, schema.cast(), preds, npreds, cands, err)
        } {
            cands
        } else {
            ptr::null_mut()
        }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

unsafe fn part_desc_bound(
    lead_key: bool,
    sort_flag0: u32,
    time_slot: i32,
    info: &CFrontierPartInfo,
    b: FrontierBound,
) -> Option<i64> {
    // SAFETY: `info.desc` is valid.
    let d = unsafe { &*info.desc };
    if lead_key && !info.has_col_delta {
        if let (Some(lo), Some(hi)) = (
            bound_lead_int(d.key_lo.as_ptr(), sort_flag0),
            bound_lead_int(d.key_hi.as_ptr(), sort_flag0),
        ) {
            let mn = lo.min(hi);
            let mx = lo.max(hi);
            return Some(if b.desc { mx } else { mn });
        }
    }
    if time_slot >= 0 && !b.nulls_first {
        let dirty = if time_slot == 0 {
            SIFT_CDLA_DIRTY_TIME0
        } else {
            SIFT_CDLA_DIRTY_TIME1
        };
        let has = if time_slot == 0 {
            SIFT_PART_FLAG_HAS_TIME0 as u16
        } else {
            SIFT_PART_FLAG_HAS_TIME1 as u16
        };
        let ts = time_slot as usize;
        if (!info.has_col_delta || (info.cd_flags & dirty) == 0)
            && (d.flags & has) != 0
            && d.time_min[ts] <= d.time_max[ts]
        {
            return Some(if b.desc {
                d.time_max[ts]
            } else {
                d.time_min[ts]
            });
        }
    }
    None
}

/// Rust worker behind `sift_f2_walk_units_frontier` (`frontier.c`).
///
/// # Safety
/// Pointers must be valid for the call duration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_walk_units_frontier(
    rel: *mut c_void,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut c_void,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    'body: {
        let mut wv = CFrontierWalkView {
            bound: ptr::null(),
            bleaf: -1,
            lead_key: false,
            sort_flag0: 0,
            time_slot: -1,
            npartitions: 0,
            first: 0,
            manifest_ver: 0,
            staged_px: ptr::null(),
            tails: ptr::null(),
            plan_hydrated: plan,
        };
        // SAFETY: guarded walk setup (hydrates tails and counts total parts).
        let total_parts = unsafe {
            sift_f2as_pg_frontier_walk_begin(
                rel,
                s,
                plan,
                staged,
                nstaged,
                ptr::from_mut(&mut wv).cast(),
                err,
            )
        };
        if err_failed(err) || wv.bound.is_null() {
            break 'body;
        }
        // SAFETY: `wv.bound` is live across the scan.
        let read_bound = || unsafe { (*wv.bound).to_frontier() };
        let mut cands: Vec<FrontierPart> = Vec::with_capacity(total_parts.max(0) as usize);

        for pi in wv.first..wv.npartitions {
            // SAFETY: interrupt check.
            unsafe { sift_host_check_interrupts(err) };
            if err_failed(err) {
                break 'body;
            }
            let mut nparts = 0i32;
            let mut pinfo: *mut CFrontierPartInfo = ptr::null_mut();
            // SAFETY: evaluates partition overlap, runs L0 slab if wanted, returns part metadata.
            let status = unsafe {
                sift_f2as_pg_frontier_partition_step(
                    rel,
                    s,
                    wv.plan_hydrated,
                    wv.tails,
                    snap,
                    wv.staged_px,
                    pi,
                    fn_cb,
                    arg,
                    &mut nparts,
                    ptr::from_mut(&mut pinfo).cast(),
                    err,
                )
            };
            if err_failed(err) || status < 0 {
                if !pinfo.is_null() {
                    // SAFETY: frees temporary array.
                    unsafe { host_free_ptr(pinfo.cast::<c_void>()) };
                }
                if err_failed(err) {
                    break 'body;
                }
                break;
            }
            if status == 0 {
                continue;
            }
            for pj in 0..nparts.max(0) {
                // SAFETY: `pj < nparts`.
                let info = unsafe { &*pinfo.add(pj as usize) };
                if !info.wanted || !info.in_time {
                    continue;
                }
                let b = read_bound();
                // SAFETY: `info.desc` is valid.
                let desc = unsafe { &*info.desc };
                // SAFETY: computes conservative descriptor bound for part `pj`.
                let bound_val =
                    unsafe { part_desc_bound(wv.lead_key, wv.sort_flag0, wv.time_slot, info, b) };
                if let Some(best_val) = bound_val {
                    if b.excludes_val(best_val) {
                        // SAFETY: updates zone-pruned stats.
                        unsafe { frontier_note_pruned(s, desc.ngranules) };
                        continue;
                    }
                    cands.push(FrontierPart {
                        pi,
                        pj,
                        known: true,
                        best_val,
                        rank: b.rank_for(best_val),
                    });
                } else {
                    cands.push(FrontierPart {
                        pi,
                        pj,
                        known: false,
                        best_val: 0,
                        rank: i64::MIN,
                    });
                }
            }
            if !pinfo.is_null() {
                // SAFETY: frees temporary partition part info array.
                unsafe { host_free_ptr(pinfo.cast::<c_void>()) };
            }
        }

        if cands.len() > 1 {
            for cand in &mut cands {
                if !cand.known {
                    let mut best_val = 0i64;
                    // SAFETY: guarded zone-bound lookup for parts without descriptor bounds.
                    let ok = (|| -> bool {
                        let pl = wv.plan_hydrated;
                        let tv_arr =
                            unsafe { rd_off::<*const CSiftPartTailView>(pl, OFF_PLAN_TAILS) };
                        if unsafe { (*tv_arr.add(cand.pi as usize)).has_col_delta } {
                            return false;
                        }
                        let e_arr = unsafe {
                            rd_off::<*const CSiftPartitionEntry>(pl, OFF_PLAN_PARTITIONS)
                        };
                        let l_arr =
                            unsafe { rd_off::<*const CSiftPlanPartList>(pl, OFF_PLAN_PARTLISTS) };
                        let e = unsafe { e_arr.add(cand.pi as usize) };
                        let d =
                            unsafe { (*l_arr.add(cand.pi as usize)).parts.add(cand.pj as usize) };
                        let pin = unsafe {
                            sift_f2as_pg_pin_open(rel, d, (*e).part_id as u32, true, true, err)
                        };
                        if err_failed(err) || pin.is_null() {
                            return false;
                        }
                        let zones =
                            unsafe { sift_f2as_pg_pin_aux(rel, pin, 3, wv.bleaf as u32, err) }
                                .cast::<SiftZone>();
                        let mut nexc = 0i32;
                        let exc = if !err_failed(err) {
                            unsafe { sift_f2as_pg_pin_exc(rel, pin, &mut nexc, err) }
                        } else {
                            ptr::null()
                        };
                        let ng = unsafe { (*(*pin).part).hdr.ngranules };
                        let b_ref = unsafe { &*wv.bound };
                        let mut good = !err_failed(err) && !zones.is_null() && ng > 0;
                        let mut best = if b_ref.desc { i64::MIN } else { i64::MAX };
                        for g in 0..ng {
                            if !good {
                                break;
                            }
                            let zg = unsafe { &*zones.add(g as usize) };
                            if unsafe {
                                sift_f2_exc_has(exc.cast::<CVariantExcSummary>(), nexc, g, wv.bleaf)
                            } || (b_ref.nulls_first && zg.nnull > 0)
                            {
                                good = false;
                                break;
                            }
                            if let Some((zlo, zhi)) = zone_ordered_range(zg) {
                                best = if b_ref.desc {
                                    best.max(zhi)
                                } else {
                                    best.min(zlo)
                                };
                            } else {
                                good = false;
                                break;
                            }
                        }
                        unsafe { sift_f2as_pg_pin_unhold(pin, err) };
                        if !err_failed(err) && good {
                            best_val = best;
                            true
                        } else {
                            false
                        }
                    })();
                    if err_failed(err) {
                        break 'body;
                    }
                    if ok {
                        let b = read_bound();
                        cand.known = true;
                        cand.best_val = best_val;
                        cand.rank = b.rank_for(best_val);
                    }
                }
            }
            sort_frontier_parts(&mut cands);
        }

        for k in 0..cands.len() {
            // SAFETY: interrupt check.
            unsafe { sift_host_check_interrupts(err) };
            if err_failed(err) {
                break 'body;
            }
            let b = read_bound();
            if cands[k].known && b.excludes_val(cands[k].best_val) {
                for rest in &cands[k..] {
                    // SAFETY: reads remaining pruned granule counts.
                    let ng = unsafe { frontier_part_ngranules(wv.plan_hydrated, rest.pi, rest.pj) };
                    unsafe { frontier_note_pruned(s, ng) };
                }
                break;
            }
            let pl = wv.plan_hydrated;
            let e_arr = unsafe { rd_off::<*const CSiftPartitionEntry>(pl, OFF_PLAN_PARTITIONS) };
            let l_arr = unsafe { rd_off::<*const CSiftPlanPartList>(pl, OFF_PLAN_PARTLISTS) };
            let e = unsafe { e_arr.add(cands[k].pi as usize) };
            let tv = unsafe {
                wv.tails
                    .cast::<CSiftPartTailView>()
                    .add(cands[k].pi as usize)
            };
            let d = unsafe {
                (*l_arr.add(cands[k].pi as usize))
                    .parts
                    .add(cands[k].pj as usize)
            };
            let mver = unsafe { rd_off::<u64>(pl, OFF_PLAN_MVER) };
            let px = unsafe {
                sift_f2as_pg_pending_head(rel, (*e).part_id, (*tv).pd_head, snap, wv.staged_px, err)
            };
            if err_failed(err) {
                break 'body;
            }
            unsafe {
                sift_f2as_pg_frontier_unit_call(fn_cb, s, rel, e, d, px, tv, mver, arg, err);
                if !px.is_null() {
                    sift_pdel_idx_release(px.cast(), wv.staged_px.cast());
                }
            }
            if err_failed(err) {
                break 'body;
            }
        }
    };
    err_status(err)
}
