use super::layout::{PartPin, ScanState};
use crate::common::host_free_ptr;
use crate::leaf::pg::{
    sift_f2as_pg_f2_rel, sift_f2as_pg_part_key_marks, sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux,
    sift_f2as_pg_pin_exc, sift_f2as_pg_pin_open, sift_f2as_pg_pin_unhold, sift_f2as_pg_point_dir_cands,
    sift_f2as_pg_stat_add, sift_f2as_pg_stride_read_tstride,
};
use crate::proj::ord_frontier::{sift_f2as_pg_frontier_partition_step, sift_f2as_pg_frontier_walk_begin};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_KEY_DESC, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
use sift_f2_agg::scan::{FrontierBound, FrontierPart, sort_frontier_parts};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_base::abi::consts_shared::SIFT_KEY_PLAN_RANGES;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::root::range::{SiftBound, SiftComp, sift_bound_unpack};
use sift_pg_f2_storage::consts::{SIFT_KEY_SUBGRAN_ROWS, SIFT_TSTRIDE_ROWS};
use sift_pg_f2_storage::storage::abi::base::CVariantExcSummary;
use sift_pg_f2_storage::storage::abi::consts::{SEC_GRANULE_TSTRIDE, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartTailView;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use sift_pg_f2_storage::storage::build::scan::types::CSiftPointCands;
use sift_pg_f2_storage::storage::build::scan::types::{CF2Unit, CPartPreds};
use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_sparse;
use sift_pg_f2_storage::storage::l0::del::pend::stamp::sift_pdel_idx_release;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::meta::daymask::SiftDaymaskC;
use sift_pg_f2_storage::storage::meta::key_marks::HeldKeyMarks;
use sift_pg_f2_storage::storage::meta::key_plan_probe::sift_key_plan_overlaps;
use sift_pg_f2_storage::storage::part::base::api::sift_part_section;
use sift_pg_f2_storage::storage::part::prune::sift_f2_time_window_leaf;
crate::scan::pg_safe_fns! {
    pub(crate) frontier_bound(state: &ScanState) -> (Option<ptr::NonNull<CSiftF2Bound>>, c_int) => {
    {
        let leaf = if state.sink_leaves.get().is_null() {
            -1
        } else {
            opt_slice(state.sink_leaves.get(), (state.bound_sink_leaf.get() as usize) + 1).last().copied().unwrap_or(-1)
        };
        (ptr::NonNull::new(state.bound.get().cast_mut()), leaf)
    }
    };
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
#[derive(Copy, Clone, Debug)]
struct CStrideMaskView {
    sub_plan: *const c_void,
    sub_time_use: bool,
    sub_time_col: u16,
    sub_time_lo: i64,
    sub_time_hi: i64,
    key_ok_init: bool,
    stride_zones: *const SiftZone,
    stride_leaf: c_int,
    stride_lo: i64,
    stride_hi: i64,
    exc: *const c_void,
    nexc: c_int,
    patch: *const c_void,
    npatch: c_int,
}
use crate::common::{call_eb, closed};
use sift_abi::HostRel;
use sift_f2_part::prune::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};
use sift_host::SiftError;
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::store::op_dispatch::f64_order_i64;
#[inline]
pub(crate) fn zone_ordered_range(z: &SiftZone, nulls_first: bool) -> Option<(i64, i64)> {
    if (nulls_first && z.nnull > 0) || (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)) != 0 {
        return None;
    }
    if (z.flags & SIFT_ZONE_FLOAT) != 0 {
        let lo = f64_order_i64(f64::from_bits(z.min_bits));
        let hi = if (z.flags & SIFT_ZONE_HAS_NAN) != 0 { i64::MAX } else { f64_order_i64(f64::from_bits(z.max_bits)) };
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
crate::scan::pg_safe_fns! {
    bound_lead_int(packed: &[u8], flags: u32) -> Option<i64> => {
    let mut b: SiftBound = sift_pg_base::zero::FromZeros::new_zeroed();
    // SAFETY: `packed` holds a serialized `SiftBound` key.
    if !{ sift_bound_unpack(packed.as_ptr(), &mut b) } {
        return None;
    }
    let (SiftComp::Value, stored) = b.comp(0) else {
        return None;
    };
    Some(if (flags & SIFT_KEY_DESC) != 0 { !stored } else { stored })
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) frontier_note_pruned(state: &ScanState, n: u32) => {
    {
        sift_f2as_pg_stat_add(0, u64::from(n));
        if let Some(grans) = state.grans.get().as_mut() {
            grans.pruned_zone += u64::from(n);
        }
    }
    };
}
pub fn note_pruned_parts(
    parts: impl Iterator<Item = Result<Option<sift_pg_base::abi::sift_types::CSiftPartDesc>, sift_host::SiftError>>,
    mut note: impl FnMut(u32),
) -> Result<(), sift_host::SiftError> {
    for part in parts {
        note(part?.map_or(0, |d| d.ngranules));
    }
    Ok(())
}
pub fn scan_stride_begin(
    rel: &HostRel,
    scan: &sift_abi::HostF2Scan,
    pin: &mut CSiftF2PartPin,
    pp: &mut CPartPreds,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let state = ScanState::of(scan);
        let pin = PartPin::from(pin);
        let part_preds = pp;
        part_preds.stride_zones = ptr::null::<SiftZone>();
        part_preds.daymask = ptr::null();
        part_preds.dm_use = false;
        part_preds.sub_km = ptr::null();
        part_preds.sub_plan = ptr::null();
        part_preds.sub_time_use = false;

        let npreds = state.npred.get();
        if npreds <= 0 {
            return Ok(());
        }
        let preds = state.preds.get();
        let f = crate::common::call_eb(|eb| sift_f2as_pg_f2_rel(rel.as_ptr(), eb))?;
        if f.is_null() {
            return Ok(());
        }
        let dm = crate::common::call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 4, 0, eb))?;
        let query_tw = |col: c_int| -> (bool, i64, i64) {
            let (mut use_w, mut lo, mut hi) = (false, 0i64, 0i64);
            let ok = sift_f2_time_window_leaf(col, preds.cast(), npreds, &mut use_w, &mut lo, &mut hi);
            (ok && use_w, lo, hi)
        };
        part_preds.daymask = dm;
        if let Some(dmr) = dm.cast::<SiftDaymaskC>().as_ref() {
            let (dm_use, dm_lo, dm_hi) = query_tw(c_int::from(dmr.col));
            part_preds.dm_use = dm_use;
            part_preds.dm_lo = dm_lo;
            part_preds.dm_hi = dm_hi;
        }
        let part = pin.as_ref().part_ptr();
        let km = crate::common::call_eb(|eb| sift_f2as_pg_part_key_marks(rel.as_ptr(), part, f, eb))?;
        if let Some(kmr) = km.cast::<HeldKeyMarks>().as_ref().and_then(HeldKeyMarks::get)
            && kmr.has_sub()
        {
            part_preds.sub_km = km;
            let kp_ptr = state.keyplan.as_ptr().cast_const().cast::<u8>();
            if (*state.keyplan.as_ptr()).state as u32 == SIFT_KEY_PLAN_RANGES as u32 {
                part_preds.sub_plan = kp_ptr.cast();
            }
            if kmr.sub_time_col() > 0 {
                let (su, slo, shi) = query_tw(c_int::from(kmr.sub_time_col()) - 1);
                part_preds.sub_time_use = su;
                part_preds.sub_time_lo = slo;
                part_preds.sub_time_hi = shi;
            }
        }
        if !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null() {
            let sl = c_int::from((&*f).spec.time_col) - 1;
            part_preds.stride_leaf = sl;
            if sl >= 0 {
                let (use_s, slo, shi) = query_tw(sl);
                part_preds.stride_lo = slo;
                part_preds.stride_hi = shi;
                if use_s {
                    let sz = crate::common::call_eb(|eb| {
                        sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 3, sl as u32, eb)
                    })?;
                    part_preds.stride_zones = sz.cast();
                }
            }
        }
        Ok(())
    }
}
pub fn scan_stride_mask(
    rel: &HostRel,
    part: &sift_pg_f2_storage::storage::abi::structs::CSiftPart,
    pp: &CPartPreds,
    g: u32,
    nrows: c_int,
    active: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let part_preds = pp;
        let active = &mut *active;
        let marks = part_preds
            .sub_km
            .cast::<HeldKeyMarks>()
            .as_ref()
            .and_then(HeldKeyMarks::get)
            .filter(|marks| marks.has_sub());
        let (sub_plan, exc, nexc, patch, npatch) = (
            part_preds.sub_plan,
            part_preds.exc.cast::<u8>(),
            part_preds.nexc,
            part_preds.patch.cast::<u8>(),
            part_preds.npatch,
        );
        let mut key_ok_init = marks.is_some() && !sub_plan.is_null();
        if key_ok_init {
            let f = call_eb(|eb| sift_f2as_pg_f2_rel(rel.as_ptr(), eb))?;
            if f.is_null() {
                return Ok(());
            }
            let fr = &*f;
            let km_nkey = marks.map_or(0, |marks| c_int::from(marks.nkey()));
            let lim = fr.nkey().min(km_nkey as usize);
            for &key_col in &fr.key_cols()[..lim] {
                let kc = c_int::from(key_col);
                if sift_f2_exc_has(patch.cast(), npatch, g, kc) || sift_f2_exc_has(exc.cast(), nexc, g, kc) {
                    key_ok_init = false;
                    break;
                }
            }
        }
        let mv = CStrideMaskView {
            sub_plan,
            sub_time_use: part_preds.sub_time_use,
            sub_time_col: marks.map_or(0, |marks| marks.sub_time_col()),
            sub_time_lo: part_preds.sub_time_lo,
            sub_time_hi: part_preds.sub_time_hi,
            key_ok_init,
            stride_zones: part_preds.stride_zones,
            stride_leaf: part_preds.stride_leaf,
            stride_lo: part_preds.stride_lo,
            stride_hi: part_preds.stride_hi,
            exc: exc.cast(),
            nexc,
            patch: patch.cast(),
            npatch,
        };
        if let Some(marks) = marks.filter(|_| !mv.sub_plan.is_null() || mv.sub_time_use) {
            let key_ok = mv.key_ok_init;
            let time_ok = mv.sub_time_use && mv.sub_time_col > 0 && {
                let tc = i32::from(mv.sub_time_col) - 1;
                !sift_f2_exc_has(mv.patch.cast(), mv.npatch, g, tc) && !sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, tc)
            };
            let nf = marks.sub_count(g);
            let expected_nf = (nrows.max(0) as u32).div_ceil(SIFT_KEY_SUBGRAN_ROWS);
            if (key_ok || time_ok) && nf == expected_nf {
                for (i, words) in active.chunks_mut(SIFT_KEY_SUBGRAN_ROWS as usize / 64).enumerate() {
                    let i = i as u32;
                    let mut keep = true;
                    if key_ok {
                        keep = sift_key_plan_overlaps(&*mv.sub_plan.cast(), marks.sub_lo(g, i), marks.sub_hi(g, i));
                    }
                    if time_ok && let Some((tmin, tmax)) = marks.sub_time_bounds(g, i) {
                        keep &= tmin <= tmax && time_meets(tmin, tmax, mv.sub_time_lo, mv.sub_time_hi);
                    }
                    if !keep {
                        sift_f2as_pg_stat_add(1, clear_active(words));
                    }
                }
            }
        }
        let stride_exc = sift_f2_exc_has(mv.exc.cast(), mv.nexc, g, mv.stride_leaf);
        let Some(z) = (!stride_exc).then(|| opt_slice(mv.stride_zones, (g as usize) + 1).last()).flatten() else {
            return Ok(());
        };
        if (z.min_bits as i64) >= mv.stride_lo && (z.max_bits as i64) <= mv.stride_hi {
            return Ok(());
        }
        let mut n = 0i32;
        let strides = call_eb(|eb| {
            sift_f2as_pg_stride_read_tstride(rel.as_ptr(), ptr::from_ref(part).cast(), g, nrows, &mut n, eb)
        })?;
        if strides.is_null() {
            return Ok(());
        }
        for (st, words) in
            opt_slice(strides, n.max(0) as usize).iter().zip(active.chunks_mut(SIFT_TSTRIDE_ROWS as usize / 64))
        {
            if !time_meets(st.time_min, st.time_max, mv.stride_lo, mv.stride_hi) {
                sift_f2as_pg_stat_add(1, clear_active(words));
            }
        }
        host_free_ptr(strides);
        Ok(())
    }
}
pub fn scan_point(
    rel: &HostRel,
    scan: &sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    patched: bool,
    cands: &mut CSiftPointCands,
) -> Result<bool, SiftError> {
    unsafe {
        let state = ScanState::of(scan);
        let pin = PartPin::from(pin);
        let npreds = state.npred.get();
        if npreds <= 0 || patched {
            return Ok(false);
        }
        let (router, part) = (state.router.get(), pin.as_ref().part_ptr());
        if !router.is_null()
            && sift_scope_router_sparse(
                router.cast::<sift_pg_f2_storage::storage::cube::scope::SiftScopeRouter>().as_ref(),
                pin.as_ref().desc.get().part_gen,
                (&*part).hdr().ngranules,
            )
        {
            return Ok(false);
        }
        let pd = call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin.as_ptr(), 5, 0, eb))?;
        if pd.is_null() {
            return Ok(false);
        }
        call_eb(|eb| {
            sift_f2as_pg_point_dir_cands(
                rel.as_ptr(),
                part,
                pd,
                ptr::from_ref(schema).cast(),
                state.preds.get().cast(),
                npreds,
                ptr::from_mut(cands).cast(),
                eb,
            )
        })
    }
}
fn part_desc_bound(
    lead_key: bool,
    sort_flag0: u32,
    time_slot: i32,
    d: &CSiftPartDesc,
    tv: &CSiftPartTailView,
    b: FrontierBound,
) -> Option<i64> {
    if lead_key {
        if let (Some(lo), Some(hi)) = (bound_lead_int(&d.key_lo, sort_flag0), bound_lead_int(&d.key_hi, sort_flag0)) {
            let mn = lo.min(hi);
            let mx = lo.max(hi);
            return Some(if b.desc { mx } else { mn });
        }
    }
    if time_slot >= 0 && !b.nulls_first {
        let dirty = if time_slot == 0 { SIFT_CDLA_DIRTY_TIME0 } else { SIFT_CDLA_DIRTY_TIME1 };
        let has = if time_slot == 0 { SIFT_PART_FLAG_HAS_TIME0 as u16 } else { SIFT_PART_FLAG_HAS_TIME1 as u16 };
        let ts = time_slot as usize;
        if (!tv.has_col_delta || (tv.col_delta.flags & dirty) == 0)
            && (d.flags & has) != 0
            && d.time_min[ts] <= d.time_max[ts]
        {
            return Some(if b.desc { d.time_max[ts] } else { d.time_min[ts] });
        }
    }
    None
}
pub fn walk_units_frontier(
    rel: &HostRel,
    scan: &sift_abi::HostF2Scan,
    plan: &sift_pg_table::types::CPlanSnapshot,
    snap: Option<&sift_abi::HostSnap>,
    staged: &[u64],
    emit: &mut dyn FnMut(&CF2Unit) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let state = ScanState::of(scan);
        let snap_opt = snap;
        let snap = snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr);
        let (wv, total_parts) = sift_f2as_pg_frontier_walk_begin(rel, state, plan, staged)?;
        if wv.bound.is_null() {
            return Ok(());
        }
        let read_bound = || (&*wv.bound).to_frontier();
        let tails = sift_pg_base::guard::opt_slice(wv.tails.cast(), wv.npartitions.max(0) as usize);
        let mut cands: Vec<FrontierPart> = Vec::with_capacity(total_parts);
        for pi in wv.first..wv.npartitions {
            pg_try(|eb| sift_host_check_interrupts(eb))?;
            if !sift_f2as_pg_frontier_partition_step(
                rel,
                state,
                &*wv.plan_hydrated.cast(),
                tails,
                snap_opt,
                wv.staged_px.as_ref(),
                pi,
                emit,
                |pj, desc, tv| {
                    let b = read_bound();
                    let bound_val = part_desc_bound(wv.lead_key, wv.sort_flag0, wv.time_slot, desc, tv, b);
                    if let Some(best_val) = bound_val {
                        if b.excludes_val(best_val) {
                            frontier_note_pruned(state, desc.ngranules);
                            return;
                        }
                        cands.push(FrontierPart { pi, pj, known: true, best_val, rank: b.rank_for(best_val) });
                    } else {
                        cands.push(FrontierPart { pi, pj, known: false, best_val: 0, rank: i64::MIN });
                    }
                },
            )? {
                break;
            }
        }
        if cands.len() > 1 {
            for cand in &mut cands {
                if !cand.known {
                    let best = (|| -> Result<Option<i64>, SiftError> {
                        let Some(plan) = crate::views::PlanView::from_optional(
                            wv.plan_hydrated.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
                        ) else {
                            return Ok(None);
                        };
                        let pi = cand.pi as usize;
                        let (Some(e_ref), Some(tv_ref)) = (plan.partition(pi), plan.tail(pi)) else {
                            return Ok(None);
                        };
                        let Some(mut d_val) = plan.part_at(&*rel, pi, cand.pj as usize)? else {
                            return Ok(None);
                        };
                        let e = core::ptr::from_ref(e_ref);
                        let tv = core::ptr::from_ref(tv_ref);
                        let d = &raw mut d_val;
                        if tv_ref.has_col_delta {
                            if wv.bleaf < 0 || snap.is_null() {
                                return Ok(None);
                            }
                            let att_bit = 1u64 << (((wv.bleaf + 1) as u32) & 63);
                            let mut vis: sift_pg_table::types::CSiftTblVis =
                                sift_pg_base::zero::FromZeros::new_zeroed();
                            pg_try(|eb| {
                                crate::leaf::pg_req::scan::sift_pg_f2scan_tbl_f2_vis_begin(
                                    (&raw mut vis).cast(),
                                    rel.as_ptr(),
                                    snap.cast(),
                                    eb,
                                )
                            })?;
                            let mut bloom = att_bit;
                            pg_try(|eb| {
                                crate::leaf::pg_req::scan::sift_pg_f2scan_col_delta_part_att_bloom(
                                    rel.as_ptr(),
                                    crate::common::host_arg(e),
                                    crate::common::host_arg(tv),
                                    d.cast(),
                                    (&raw mut vis).cast(),
                                    false,
                                    wv.manifest_ver,
                                    &raw mut bloom,
                                    eb,
                                )
                            })?;
                            if (bloom & att_bit) != 0 {
                                return Ok(None);
                            }
                        }
                        let pin =
                            call_eb(|eb| sift_f2as_pg_pin_open(rel.as_ptr(), d, e_ref.part_id as u32, true, true, eb))?;
                        if pin.is_null() {
                            return Ok(None);
                        }
                        let best = (|| -> Result<Option<i64>, SiftError> {
                            let zones = call_eb(|eb| sift_f2as_pg_pin_aux(rel.as_ptr(), pin, 3, wv.bleaf as u32, eb))?
                                .cast::<SiftZone>();
                            let mut nexc = 0;
                            let exc = call_eb(|eb| sift_f2as_pg_pin_exc(rel.as_ptr(), pin, &mut nexc, eb))?;
                            let ng = (&*pin).granules().len() as u32;
                            let b_ref = &*wv.bound;
                            if zones.is_null() || ng == 0 {
                                return Ok(None);
                            }
                            let mut best = if b_ref.desc { i64::MIN } else { i64::MAX };
                            for (g, zg) in opt_slice(zones, ng as usize).iter().enumerate() {
                                if sift_f2_exc_has(exc.cast::<CVariantExcSummary>(), nexc, g as u32, wv.bleaf) {
                                    return Ok(None);
                                }
                                if let Some((zlo, zhi)) = zone_ordered_range(zg, b_ref.nulls_first) {
                                    best = if b_ref.desc { best.max(zhi) } else { best.min(zlo) };
                                } else {
                                    return Ok(None);
                                }
                            }
                            Ok(Some(best))
                        })();
                        closed(best, call_eb(|eb| sift_f2as_pg_pin_unhold(pin, eb)))
                    })()?;
                    if let Some(best_val) = best {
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
            pg_try(|eb| sift_host_check_interrupts(eb))?;
            let b = read_bound();
            if cands[k].known && b.excludes_val(cands[k].best_val) {
                let plan = &*wv.plan_hydrated.cast::<sift_pg_table::types::CPlanSnapshot>();
                let parts = cands[k..].iter().map(|p| plan.part_at(rel, p.pi as usize, p.pj as usize));
                return note_pruned_parts(parts, |n| frontier_note_pruned(state, n));
            }
            let Some(plan) = crate::views::PlanView::from_optional(
                wv.plan_hydrated.cast::<crate::preagg::core::abi::CSiftPlanSnapshot>().as_ref(),
            ) else {
                continue;
            };
            let pi = cands[k].pi as usize;
            let Some(e_ref) = plan.partition(pi) else {
                continue;
            };
            let Some(d_val) = plan.part_at(&*rel, pi, cands[k].pj as usize)? else {
                return Ok(());
            };
            let e = core::ptr::from_ref(e_ref);
            let tv_ref = &sift_pg_base::guard::opt_slice(wv.tails.cast::<CSiftPartTailView>(), pi + 1)[pi];
            let tv = core::ptr::from_ref(tv_ref);
            let d = &raw const d_val;
            let mver = plan.manifest_version();
            let px = call_eb(|eb| {
                sift_f2as_pg_pending_head(rel.as_ptr(), e_ref.part_id, tv_ref.pd_head, snap, wv.staged_px, eb)
            })?;
            let result = emit(&CF2Unit { e, d: d.cast(), px: px.cast(), tv, manifest_ver: mver });
            if !px.is_null() {
                sift_pdel_idx_release(
                    core::ptr::NonNull::new(px.cast()),
                    core::ptr::NonNull::new(wv.staged_px.cast_mut().cast()),
                );
            }
            result?;
        }
        Ok(())
    }
}
