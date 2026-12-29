use super::layout::ScanState;
use crate::common::host_free_ptr;
use crate::leaf::pg::{
    CSiftPlanPartList, sift_f2as_pg_f2_rel, sift_f2as_pg_frontier_unit_call,
    sift_f2as_pg_part_key_marks, sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_exc, sift_f2as_pg_pin_open, sift_f2as_pg_pin_unhold,
    sift_f2as_pg_point_dir_cands, sift_f2as_pg_scan_survey, sift_f2as_pg_stat_add,
    sift_f2as_pg_stride_read_tstride, sift_f2as_pg_stride_sub_count,
    sift_f2as_pg_stride_sub_overlaps, sift_f2as_pg_stride_sub_time,
};
use crate::proj::ord_frontier::{
    sift_f2as_pg_frontier_partition_step, sift_f2as_pg_frontier_walk_begin,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
use sift_f2_agg::scan::{FrontierBound, FrontierPart, sort_frontier_parts};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::abi::consts_shared::SIFT_KEY_PLAN_RANGES;
use sift_pg_core::sys::root::range::{SiftBound, SiftComp, sift_bound_comp, sift_bound_unpack};
use sift_pg_f2_storage::consts::{SIFT_KEY_SUBGRAN_ROWS, SIFT_TSTRIDE_ROWS};
use sift_pg_f2_storage::storage::abi::base::CVariantExcSummary;
use sift_pg_f2_storage::storage::abi::consts::{
    SEC_GRANULE_TSTRIDE, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1,
};
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2PartPin, CSiftPartTailView};
use sift_pg_f2_storage::storage::build::scan::types::CPartPreds;
use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_sparse;
use sift_pg_f2_storage::storage::l0::del::pend::stamp::sift_pdel_idx_release;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::meta::daymask::SiftDaymaskC;
use sift_pg_f2_storage::storage::meta::key_marks::SiftKeyMarksC;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
use sift_pg_f2_storage::storage::part::prune::sift_f2_time_window_leaf;
use sift_pg_table::col::api::SiftColSchema;
pub(crate) unsafe fn frontier_bound(s: *mut c_void) -> (*const CSiftF2Bound, c_int) {
    let state = s.cast::<ScanState>();
    unsafe {
        let bound = (*state).bound;
        let leaves = (*state).sink_leaves;
        let slot = (*state).bound_sink_leaf;
        let leaf = if leaves.is_null() {
            -1
        } else {
            *leaves.add(slot as usize)
        };
        (bound, leaf)
    }
}
pub use sift_pg_table::types::CSiftF2F2Bound as CSiftF2Bound;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CFrontierWalkView {
    pub(crate) bound: *const CSiftF2Bound,
    pub(crate) bleaf: c_int,
    pub(crate) lead_key: bool,
    pub(crate) sort_flag0: u32,
    pub(crate) time_slot: c_int,
    pub(crate) npartitions: c_int,
    pub(crate) first: c_int,
    pub(crate) manifest_ver: u64,
    pub(crate) staged_px: *const c_void,
    pub(crate) tails: *const c_void,
    pub(crate) plan_hydrated: *const c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CFrontierPartInfo {
    pub(crate) desc: *const CSiftPartDesc,
    pub(crate) has_col_delta: bool,
    pub(crate) cd_flags: u16,
    pub(crate) wanted: bool,
    pub(crate) in_time: bool,
}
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
use crate::common::{err_failed, err_status, finish_out};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::prune::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::store::op_dispatch::f64_order_i64;
#[inline]
pub(crate) fn zone_ordered_range(z: &SiftZone, nulls_first: bool) -> Option<(i64, i64)> {
    if (nulls_first && z.nnull > 0) || (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)) != 0 {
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
fn clear_active(words: &mut [u64]) -> u64 {
    let any = words.iter().any(|&word| word != 0);
    words.fill(0);
    u64::from(any)
}
#[inline]
fn bound_lead_int(packed: *const u8, flags: u32) -> Option<i64> {
    unsafe {
        let mut b: SiftBound = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut stored = 0i64;
        if !(sift_bound_unpack(packed, &mut b)) {
            return None;
        }
        if sift_bound_comp(&b, 0, &mut stored) != SiftComp::Value {
            return None;
        }
        Some(if (flags & SIFT_KEY_DESC) != 0 {
            !stored
        } else {
            stored
        })
    }
}
#[inline]
pub(crate) unsafe fn frontier_note_pruned(s: *mut c_void, n: u32) {
    unsafe {
        let state = s.cast::<ScanState>();
        sift_f2as_pg_stat_add(0, u64::from(n));
        let grans = (*state).grans;
        if !grans.is_null() {
            (*grans).pruned_zone += u64::from(n);
        }
    }
}
#[inline]
unsafe fn frontier_part_ngranules(
    plan: *const sift_abi::handles::Plan,
    pi: c_int,
    pj: c_int,
) -> u32 {
    unsafe {
        let lists = (*plan.cast::<sift_pg_table::types::CPlanSnapshot>())
            .partlists
            .cast::<CSiftPlanPartList>();
        (*(*lists.add(pi as usize)).parts.add(pj as usize)).ngranules
    }
}
pub(crate) unsafe fn sift_r3_rs_scan_survey(
    scan: *mut sift_abi::HostF2Scan,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: u64 = if scan.is_null() {
            0
        } else {
            sift_f2as_pg_scan_survey(scan, err)
        };
        finish_out(out, err, _res)
    }
}
pub(crate) unsafe fn sift_r3_rs_scan_stride_begin(
    rel: *mut HostRel,
    s: *const sift_abi::HostF2Scan,
    pin: *mut c_void,
    pp: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let part_preds = pp.cast::<CPartPreds>();
        let state = s.cast::<ScanState>();
        (|| {
            (*part_preds).stride_zones = ptr::null::<SiftZone>();
            (*part_preds).daymask = ptr::null();
            (*part_preds).dm_use = false;
            (*part_preds).sub_km = ptr::null();
            (*part_preds).sub_plan = ptr::null();
            (*part_preds).sub_time_use = false;

            let npreds = (*state).npred;
            if npreds <= 0 {
                return;
            }
            let preds = (*state).preds;
            let f = sift_f2as_pg_f2_rel(rel, err);
            if err_failed(err) || f.is_null() {
                return;
            }
            let pin_p = pin.cast::<CSiftF2PartPin>();
            let dm = sift_f2as_pg_pin_aux(rel, pin_p, 4, 0, err);
            return_on_error!(err);
            let query_tw = |col: c_int| -> (bool, i64, i64) {
                let (mut use_w, mut lo, mut hi) = (false, 0i64, 0i64);
                let ok = sift_f2_time_window_leaf(
                    col,
                    preds.cast(),
                    npreds,
                    &mut use_w,
                    &mut lo,
                    &mut hi,
                );
                (ok && use_w, lo, hi)
            };
            (*part_preds).daymask = dm;
            if !dm.is_null() {
                let dm_col = c_int::from((*dm.cast::<SiftDaymaskC>()).col);
                let (dm_use, dm_lo, dm_hi) = query_tw(dm_col);

                (*part_preds).dm_use = dm_use;
                (*part_preds).dm_lo = dm_lo;
                (*part_preds).dm_hi = dm_hi;
            }
            let part = (*pin_p).part;
            let km = sift_f2as_pg_part_key_marks(rel, part, f, &mut *err);
            return_on_error!(err);
            if !km.is_null() && (*km.cast::<SiftKeyMarksC>()).has_sub {
                (*part_preds).sub_km = km;
                let kp_ptr = (&raw const (*state).keyplan).cast::<u8>();
                if (*state).keyplan.state as u32 == SIFT_KEY_PLAN_RANGES as u32 {
                    (*part_preds).sub_plan = kp_ptr.cast();
                }
                let stc = (*km.cast::<SiftKeyMarksC>()).sub_time_col;
                if stc > 0 {
                    let (su, slo, shi) = query_tw(c_int::from(stc) - 1);

                    (*part_preds).sub_time_use = su;
                    (*part_preds).sub_time_lo = slo;
                    (*part_preds).sub_time_hi = shi;
                }
            }
            if !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null() {
                let sl = c_int::from((*f).spec.time_col) - 1;
                (*part_preds).stride_leaf = sl;
                if sl >= 0 {
                    let (use_s, slo, shi) = query_tw(sl);

                    (*part_preds).stride_lo = slo;
                    (*part_preds).stride_hi = shi;

                    if use_s {
                        let sz = sift_f2as_pg_pin_aux(rel, pin_p, 3, sl as u32, err);
                        if !err_failed(err) {
                            (*part_preds).stride_zones = sz.cast();
                        }
                    }
                }
            }
        })();
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_scan_stride_mask(
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let part_preds = pp.cast::<CPartPreds>();
    unsafe {
        let active =
            sift_pg_base::guard::opt_slice_mut(active, (nrows.max(0) as usize).div_ceil(64));
        let km = (*part_preds).sub_km;
        let has_sub = !km.is_null() && (*km.cast::<SiftKeyMarksC>()).has_sub;
        let (sub_plan, exc, nexc, patch) = (
            (*part_preds).sub_plan,
            (*part_preds).exc.cast::<u8>(),
            (*part_preds).nexc,
            (*part_preds).patch.cast::<u8>(),
        );
        let npatch = (*part_preds).npatch;
        let mut key_ok_init = has_sub && !sub_plan.is_null();
        if key_ok_init {
            let f = sift_f2as_pg_f2_rel(rel, err);
            if err_failed(err) || f.is_null() {
                return err_status(err);
            }
            let km_nkey = c_int::from((*km.cast::<SiftKeyMarksC>()).nkey);
            let lim = (*f).nkey.min(km_nkey).max(0) as usize;
            for k in 0..lim {
                let kc = c_int::from((*f).key_cols[k]);
                if sift_f2_exc_has(patch.cast(), npatch, g, kc)
                    || sift_f2_exc_has(exc.cast(), nexc, g, kc)
                {
                    key_ok_init = false;
                    break;
                }
            }
        }
        let mv = CStrideMaskView {
            sub_km: if has_sub { km } else { ptr::null() },
            sub_plan,
            sub_time_use: (*part_preds).sub_time_use,
            sub_time_col: if !km.is_null() {
                (*km.cast::<SiftKeyMarksC>()).sub_time_col
            } else {
                0
            },
            sub_time_lo: (*part_preds).sub_time_lo,
            sub_time_hi: (*part_preds).sub_time_hi,
            key_ok_init,
            sub_key_bytes: if !km.is_null() {
                (*km.cast::<SiftKeyMarksC>()).key_bytes
            } else {
                0
            },
            stride_zones: (*part_preds).stride_zones,
            stride_leaf: (*part_preds).stride_leaf,
            stride_lo: (*part_preds).stride_lo,
            stride_hi: (*part_preds).stride_hi,
            exc: exc.cast(),
            nexc,
            patch: patch.cast(),
            npatch,
        };
        if !mv.sub_km.is_null() && (!mv.sub_plan.is_null() || mv.sub_time_use) {
            let key_ok = mv.key_ok_init;
            let time_ok = mv.sub_time_use && mv.sub_time_col > 0 && {
                let tc = i32::from(mv.sub_time_col) - 1;
                !sift_f2_exc_has(mv.patch.cast(), mv.npatch, g, tc)
                    && !sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, tc)
            };
            let marks = &*mv.sub_km.cast::<SiftKeyMarksC>();
            let nf = sift_f2as_pg_stride_sub_count(marks, g);
            let expected_nf = (nrows.max(0) as u32).div_ceil(SIFT_KEY_SUBGRAN_ROWS);
            if (key_ok || time_ok) && nf == expected_nf {
                for (i, words) in active
                    .chunks_mut(SIFT_KEY_SUBGRAN_ROWS as usize / 64)
                    .enumerate()
                {
                    let i = i as u32;
                    let mut keep = true;
                    if key_ok {
                        keep = sift_f2as_pg_stride_sub_overlaps(
                            mv.sub_plan.cast(),
                            marks,
                            g,
                            i,
                            mv.sub_key_bytes,
                        );
                    }
                    if keep && time_ok {
                        let mut tmin = 0i64;
                        let mut tmax = 0i64;
                        let has_t = sift_f2as_pg_stride_sub_time(marks, g, i, &mut tmin, &mut tmax);
                        let meets = time_meets(tmin, tmax, mv.sub_time_lo, mv.sub_time_hi);
                        if has_t && (tmin > tmax || !meets) {
                            keep = false;
                        }
                    }
                    if !keep {
                        sift_f2as_pg_stat_add(1, clear_active(words));
                    }
                }
            }
        }
        let stride_exc = sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, mv.stride_leaf);
        if mv.stride_zones.is_null() || stride_exc {
            return err_status(err);
        }
        let z = &*mv.stride_zones.add(g as usize);
        if (z.min_bits as i64) >= mv.stride_lo && (z.max_bits as i64) <= mv.stride_hi {
            return err_status(err);
        }
        let mut n = 0i32;
        let strides = sift_f2as_pg_stride_read_tstride(rel, part, g, nrows, &mut n, err);
        if err_failed(err) || strides.is_null() {
            return err_status(err);
        }
        for (st, words) in sift_pg_base::guard::opt_slice(strides, n.max(0) as usize)
            .iter()
            .zip(active.chunks_mut(SIFT_TSTRIDE_ROWS as usize / 64))
        {
            if !time_meets(st.time_min, st.time_max, mv.stride_lo, mv.stride_hi) {
                sift_f2as_pg_stat_add(1, clear_active(words));
            }
        }
        host_free_ptr(strides);
        err_status(err)
    }
}
pub(crate) unsafe fn sift_r3_rs_scan_point(
    rel: *mut HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    patched: bool,
    cands: *mut c_void,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let state = s.cast::<ScanState>();
    unsafe {
        let _res = (|| -> *mut c_void {
            let npreds = (*state).npred;
            if npreds <= 0 || patched {
                return ptr::null_mut();
            }
            let pin_p = pin.cast::<CSiftF2PartPin>();
            let (router, part) = ((*state).router, (*pin_p).part);
            if !router.is_null()
                && sift_scope_router_sparse(
                    router.cast(),
                    (*pin_p).desc.part_gen,
                    (*part).hdr.ngranules,
                )
            {
                return ptr::null_mut();
            }
            let pd = sift_f2as_pg_pin_aux(rel, pin_p, 5, 0, err);
            if err_failed(err) || pd.is_null() {
                return ptr::null_mut();
            }
            let preds = (*state).preds;
            if sift_f2as_pg_point_dir_cands(
                rel,
                part,
                pd,
                schema.cast(),
                preds.cast(),
                npreds,
                cands,
                err,
            ) {
                cands
            } else {
                ptr::null_mut()
            }
        })();
        finish_out(out, err, _res)
    }
}
fn part_desc_bound(
    lead_key: bool,
    sort_flag0: u32,
    time_slot: i32,
    info: &CFrontierPartInfo,
    b: FrontierBound,
) -> Option<i64> {
    let d = unsafe { &*info.desc };
    if lead_key {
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
pub(crate) unsafe fn sift_r3_rs_walk_units_frontier(
    rel: *mut HostRel,
    s: *mut c_void,
    plan: *const sift_abi::handles::Plan,
    snap: *mut sift_abi::HostSnap,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
            plan_hydrated: plan.cast(),
        };
        let total_parts =
            sift_f2as_pg_frontier_walk_begin(rel, s, plan, staged, nstaged, &mut wv, err);
        if err_failed(err) || wv.bound.is_null() {
            return err_status(err);
        }
        let read_bound = || (*wv.bound).to_frontier();
        let mut cands: Vec<FrontierPart> = Vec::with_capacity(total_parts.max(0) as usize);
        for pi in wv.first..wv.npartitions {
            sift_host_check_interrupts(err);
            if err_failed(err) {
                return err_status(err);
            }
            let mut nparts = 0i32;
            let mut pinfo: *mut CFrontierPartInfo = ptr::null_mut();
            let status = sift_f2as_pg_frontier_partition_step(
                rel,
                s,
                wv.plan_hydrated.cast(),
                wv.tails.cast(),
                snap,
                wv.staged_px,
                pi,
                fn_cb,
                arg,
                &mut nparts,
                &mut pinfo,
                err,
            );
            if err_failed(err) || status < 0 {
                if !pinfo.is_null() {
                    host_free_ptr(pinfo);
                }
                if err_failed(err) {
                    return err_status(err);
                }
                break;
            }
            if status == 0 {
                continue;
            }
            let parts = sift_pg_base::guard::opt_slice(pinfo, nparts as usize);
            for (pj, info) in parts.iter().enumerate() {
                let pj = pj as c_int;
                if !info.wanted || !info.in_time {
                    continue;
                }
                let b = read_bound();
                let desc = &*info.desc;
                let bound_val = part_desc_bound(wv.lead_key, wv.sort_flag0, wv.time_slot, info, b);
                if let Some(best_val) = bound_val {
                    if b.excludes_val(best_val) {
                        frontier_note_pruned(s, desc.ngranules);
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
                host_free_ptr(pinfo);
            }
        }
        if cands.len() > 1 {
            for cand in &mut cands {
                if !cand.known {
                    let mut best_val = 0i64;
                    let ok = (|| -> bool {
                        let Some(pl) = wv
                            .plan_hydrated
                            .cast::<sift_pg_table::types::CPlanSnapshot>()
                            .as_ref()
                        else {
                            return false;
                        };
                        let nparts = pl.npartitions.max(0) as usize;
                        let (Some(e_ref), Some(tv_ref), Some(plist)) = (
                            sift_pg_base::guard::opt_slice(pl.partitions, nparts)
                                .get(cand.pi as usize),
                            sift_pg_base::guard::opt_slice(pl.tails, nparts).get(cand.pi as usize),
                            sift_pg_base::guard::opt_slice(
                                pl.partlists.cast::<CSiftPlanPartList>(),
                                nparts,
                            )
                            .get(cand.pi as usize),
                        ) else {
                            return false;
                        };
                        let Some(d_ref) = sift_pg_base::guard::opt_slice(
                            plist.parts,
                            plist.nparts.max(0) as usize,
                        )
                        .get(cand.pj as usize) else {
                            return false;
                        };
                        let e = core::ptr::from_ref(e_ref);
                        let tv = core::ptr::from_ref(tv_ref);
                        let d = core::ptr::from_ref(d_ref).cast_mut();
                        if (*tv).has_col_delta {
                            if wv.bleaf < 0 || snap.is_null() {
                                return false;
                            }
                            let att_bit = 1u64 << (((wv.bleaf + 1) as u32) & 63);
                            let mut vis: sift_pg_table::types::CSiftTblVis =
                                sift_pg_base::zero::FromZeros::new_zeroed();
                            if crate::leaf::pg_req::scan::sift_pg_f2scan_tbl_f2_vis_begin(
                                (&raw mut vis).cast(),
                                rel,
                                snap.cast(),
                                err,
                            ) != SiftStatus::Ok
                            {
                                return false;
                            }
                            let mut bloom = att_bit;
                            if crate::leaf::pg_req::scan::sift_pg_f2scan_col_delta_part_att_bloom(
                                rel,
                                e.cast_mut().cast(),
                                tv.cast_mut().cast(),
                                d.cast(),
                                (&raw mut vis).cast(),
                                false,
                                wv.manifest_ver,
                                &raw mut bloom,
                                err,
                            ) != SiftStatus::Ok
                            {
                                return false;
                            }
                            if (bloom & att_bit) != 0 {
                                return false;
                            }
                        }
                        let pin =
                            sift_f2as_pg_pin_open(rel, d, (*e).part_id as u32, true, true, err);
                        if err_failed(err) || pin.is_null() {
                            return false;
                        }
                        let zones = sift_f2as_pg_pin_aux(rel, pin, 3, wv.bleaf as u32, err)
                            .cast::<SiftZone>();
                        let mut nexc = 0i32;
                        let exc = if !err_failed(err) {
                            sift_f2as_pg_pin_exc(rel, pin, &mut nexc, err)
                        } else {
                            ptr::null()
                        };
                        let (ng, b_ref) = ((*(*pin).part).hdr.ngranules, &*wv.bound);
                        let mut good = !err_failed(err) && !zones.is_null() && ng > 0;
                        let mut best = if b_ref.desc { i64::MIN } else { i64::MAX };
                        for g in 0..ng {
                            if !good {
                                break;
                            }
                            let zg = &*zones.add(g as usize);
                            if sift_f2_exc_has(exc.cast::<CVariantExcSummary>(), nexc, g, wv.bleaf)
                            {
                                good = false;
                                break;
                            }
                            if let Some((zlo, zhi)) = zone_ordered_range(zg, b_ref.nulls_first) {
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
                        sift_f2as_pg_pin_unhold(pin, err);
                        if !err_failed(err) && good {
                            best_val = best;
                            true
                        } else {
                            false
                        }
                    })();
                    if err_failed(err) {
                        return err_status(err);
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
            sift_host_check_interrupts(err);
            if err_failed(err) {
                return err_status(err);
            }
            let b = read_bound();
            if cands[k].known && b.excludes_val(cands[k].best_val) {
                for rest in &cands[k..] {
                    let ng = frontier_part_ngranules(wv.plan_hydrated.cast(), rest.pi, rest.pj);
                    frontier_note_pruned(s, ng);
                }
                break;
            }
            let pl = wv
                .plan_hydrated
                .cast::<sift_pg_table::types::CPlanSnapshot>();
            let e_arr = (*pl).partitions;
            let l_arr = (*pl).partlists.cast::<CSiftPlanPartList>();
            let e = e_arr.add(cands[k].pi as usize);
            let tv = wv
                .tails
                .cast::<CSiftPartTailView>()
                .add(cands[k].pi as usize);
            let d = (*l_arr.add(cands[k].pi as usize))
                .parts
                .add(cands[k].pj as usize);
            let mver = (*pl).manifest_version;
            let px = sift_f2as_pg_pending_head(
                rel,
                (*e).part_id,
                (*tv).pd_head,
                snap,
                wv.staged_px,
                err,
            );
            if err_failed(err) {
                return err_status(err);
            }
            sift_f2as_pg_frontier_unit_call(fn_cb, s, rel, e, d, px, tv, mver, arg, err);
            if !px.is_null() {
                sift_pdel_idx_release(px.cast(), wv.staged_px.cast());
            }
            if err_failed(err) {
                return err_status(err);
            }
        }
        err_status(err)
    }
}
