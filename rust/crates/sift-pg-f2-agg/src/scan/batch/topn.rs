use super::bridge::{
    CF2AggGran, F2ScanQuals, eval_entry_meets_keys, eval_new_impl, eval_part_meets_keys, eval_slab_wanted,
};
pub(super) use super::topn_abi::{
    CSiftAggTopNDevice, CSiftGpuCand, CSiftTopNSchedTok, CSiftTournOps, SIFT_TOURN_MAX_KEYS, TopSrc,
};
pub use super::topn_abi::{CSiftAggTopNSource, CSiftAggTopNSpec};
use super::topn_scan::{top_close_cb, top_expand_cb, top_fetch_cb, top_frontier_next_cb, top_scan_cb};
use crate::common::{call_eb, result_to_status};
use crate::scan::fill::pg_scan::{mcxt_allocated, pg_estate_info, sift_f2agg_mcxt_create, sift_pg_topn_phase_and_cap};
use crate::source::store_prune::sift_store_gen_skipped;
use crate::source::table_arms::{
    sift_r3_rs_f2agg_begin, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time, sift_r3_rs_f2agg_granule,
    sift_r3_rs_f2agg_part_close, sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open,
    sift_r3_rs_f2agg_pending, sift_r3_rs_f2agg_time_window, sift_r3_rs_f2agg_zones,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_abi::format::{
    SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_FLOAT,
    SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE,
};
use sift_f2_agg::agg_topn::{
    TopNDevPart, TopNPartOrd, find_dev_part, part_ord_key, sort_dev_parts, sort_dev_row_order, sort_part_ord,
    topn_frontier_pages,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_core_b_ffi::pg_tourn::SiftTournBound;
use sift_pg_agg_exec::compat::agg_core_b_ffi::pg_tourn::{self, CSiftTournament, SiftTopNWinRow, SiftTournStats};
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_exec::f2_proj_pred::sift_f2_agg_lead_range;
use sift_pg_agg_plan::plan::expr::lower::{CSiftAggInput, sift_agg_input_attno};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::pg_try_call;

use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartTailView, CSiftPartitionEntry};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf;
const SIFT_SOURCE_PAGE_PARTS: u32 = 16;
pub(super) const TOPN_L0_SLAB: c_int = 0;
pub(super) const STOK_PARTITION: c_int = 1;
const STOK_PART: c_int = 2;
pub(super) const STOK_GRANULE: c_int = 3;
pub(super) const STOK_KEY_FRONTIER: c_int = 4;
pub(super) const SF2_ORDER_NONE: u32 = 0;
const SF2_ORDER_EXACT: u32 = 1;
pub(super) const SF2_ORDER_REVERSE: u32 = 2;
pub(super) static TOP_OPS: CSiftTournOps =
    CSiftTournOps { expand: Some(top_expand_cb), frontier_next: Some(top_frontier_next_cb), scan: Some(top_scan_cb) };
const UNKNOWN_BOUND: SiftTournBound = SiftTournBound { known: false, has_null: false, all_null: false, min: 0, max: 0 };
#[inline]
const fn range_bound(min: i64, max: i64, has_null: bool, all_null: bool) -> SiftTournBound {
    SiftTournBound { known: true, has_null: has_null || all_null, all_null, min, max }
}
#[inline]
pub(super) fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let d = if d == 0.0 { 0.0 } else { d };
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}
#[inline]
fn zone_bound(z: Option<&SiftZone>, nrows: u32) -> SiftTournBound {
    let Some(zr) = z else {
        return UNKNOWN_BOUND;
    };
    if (zr.flags & SIFT_ZONE_NONE) != 0 {
        return UNKNOWN_BOUND;
    }
    let (lo, hi) = if (zr.flags & SIFT_ZONE_FLOAT) != 0 {
        if (zr.flags & SIFT_ZONE_HAS_NAN) != 0 {
            return UNKNOWN_BOUND;
        }
        (f64_order_i64(f64::from_bits(zr.min_bits)), f64_order_i64(f64::from_bits(zr.max_bits)))
    } else {
        (zr.min_bits as i64, zr.max_bits as i64)
    };
    range_bound(lo, hi, zr.nnull > 0, zr.nnull >= nrows)
}
#[inline]
const fn order_match(p_desc: bool, p_nf: bool, w_desc: bool, w_nf: bool) -> u32 {
    if p_desc == w_desc && p_nf == w_nf {
        SF2_ORDER_EXACT
    } else if p_desc != w_desc && p_nf != w_nf {
        SF2_ORDER_REVERSE
    } else {
        SF2_ORDER_NONE
    }
}
crate::scan::pg_safe_fns! {
    time_flags(s: &TopSrc, e: &CSiftPartitionEntry) -> Result<u32, SiftError> => {
    let both = sift_pg_table::types::CF2TimeWin { ruse: [true, true], _pad: [0; 6], lo: [0; 2], hi: [0; 2] };
    let clean = { sift_r3_rs_f2agg_time_window(&*s.c, e, &both)? };
    Ok((if clean.ruse[0] { SIFT_PART_FLAG_HAS_TIME0 } else { 0 })
        | (if clean.ruse[1] { SIFT_PART_FLAG_HAS_TIME1 } else { 0 }))
    };
}
#[inline]
fn time_bound(s: &TopSrc, key: usize, flags: u32, tmin: &[i64; 2], tmax: &[i64; 2]) -> SiftTournBound {
    let slot = s.time_slot[key];
    let has = if slot == 0 { SIFT_PART_FLAG_HAS_TIME0 } else { SIFT_PART_FLAG_HAS_TIME1 };
    if slot < 0 || (flags & has) == 0 {
        return UNKNOWN_BOUND;
    }
    let su = slot as usize;
    range_bound(tmin[su], tmax[su], !s.time_not_null[key], tmin[su] > tmax[su])
}
crate::scan::pg_safe_fns! {
    lead_bound(s: &TopSrc, key: usize, lo: &[u8; 40], hi: &[u8; 40]) -> SiftTournBound => {
    if key != 0 || !s.lead_key {
        return UNKNOWN_BOUND;
    }
    let (mut min, mut max) = (0i64, 0i64);
    if { sift_f2_agg_lead_range(lo.as_ptr(), hi.as_ptr(), s.lead_flags, &mut min, &mut max) } {
        range_bound(min, max, false, false)
    } else {
        UNKNOWN_BOUND
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) pending(s: &TopSrc, pi: usize) -> Result<Option<ptr::NonNull<sift_abi::HostPendingIndex>>, SiftError> => {
    {
        let c = &*s.c;
        let Some(plan) = crate::views::PlanView::from_optional(c.plan.as_ref()) else {
            return Ok(None);
        };
        let Some(part_entry) = plan.partition(pi) else {
            return Ok(None);
        };
        let pd_head = plan.tail(pi).map_or(sift_abi::pg::INVALID_BLOCK_NUMBER, |t| t.pd_head);
        let px = sift_r3_rs_f2agg_pending(&*s.c, part_entry.part_id, pd_head)?;
        Ok(ptr::NonNull::new(px.cast_mut()))
    }
    };
}
pub(super) fn part_of(s: &mut TopSrc, pi: u32, pj: u32) -> Result<(), SiftError> {
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(1);
        let c = &*s.c;
        let Some(plan) = crate::views::PlanView::from_optional(c.plan.as_ref()) else {
            return Err(SiftError::invariant("scheduled top-N part requires a plan"));
        };
        let Some(part_e) = plan.partition(pi as usize) else {
            return Err(SiftError::invariant("scheduled top-N partition is missing"));
        };
        let Some(part_d) = plan.part_at(&*c.index, pi as usize, pj as usize)? else {
            return Err(SiftError::invariant("scheduled top-N part is missing"));
        };
        let _old_mcxt = PgMcxtGuard::switch(s.pcx);
        s.current.desc = part_d;
        let opened =
            sift_r3_rs_f2agg_part_open(&mut *s.c, ptr::from_ref(part_e), &raw const s.current.desc, s.px.as_ref())?;
        s.current.part = opened.as_ptr();
        for k in 0..(s.spec.nkeys.min(2).max(0) as usize) {
            let zout = sift_r3_rs_f2agg_zones(&*s.c, opened.as_ref(), s.key_leaf[k])?;
            s.current.keyz[k] = zout.cast();
        }
        let ev = &*s.ev;
        for (b, &leaf) in ev.bound_leaf[..ev.quals.nbounds.max(0) as usize].iter().enumerate() {
            let zout = sift_r3_rs_f2agg_zones(&*s.c, opened.as_ref(), leaf)?;
            s.current.boundz[b] = zout.cast();
        }
        let ctx = &*s.c;
        let f = &*ctx.f;
        s.current.r#match = if f.nkey() > 0 && c_int::from(f.key_cols()[0]) == s.key_leaf[0] {
            let sf = u32::from(f.spec.sort_flags[0]);
            order_match(
                (sf & SIFT_KEY_DESC) != 0,
                (sf & SIFT_KEY_NULLS_FIRST) != 0,
                s.spec.order[0].desc,
                s.spec.order[0].nulls_first,
            )
        } else {
            SF2_ORDER_NONE
        };
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(super) part_close(s: &mut TopSrc, stats: &mut SiftTournStats) -> Result<(), SiftError> => {
    {
        let pcx_sz = mcxt_allocated(&*s.pcx);
        let cx_sz = mcxt_allocated(&*s.cx);
        let st = &mut *stats;
        st.source_bytes = st.source_bytes.max(s.metadata + pcx_sz);
        st.source_live = st.source_live.max(cx_sz);
        let res = sift_r3_rs_f2agg_part_close(s.current.part.as_mut());
        s.current.part = ptr::null_mut();
        res
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) tourn_run(t: &CSiftTournament, src: &mut TopSrc) -> Result<(), SiftError> => {
    { pg_try_call(|| pg_tourn::sift_tourn_run(t, &TOP_OPS, ptr::from_mut(src).cast())) }
    };
}
crate::scan::pg_safe_fns! {
    tourn_push(t: &CSiftTournament, kind: c_int, slot: u32, g: u32, idx: u32, k0: Option<&SiftTournBound>, k1: Option<&SiftTournBound>,) -> Result<bool, SiftError> => {
    { pg_try_call(|| pg_tourn::sift_tourn_push(t, kind as u32, slot, g, idx, k0, k1)) }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) push_granule(s: &TopSrc, t: &CSiftTournament, kind: c_int, pi: u32, pj: u32, g: u32,) -> Result<(), SiftError> => {
    {
        let p = &s.current;
        let gu = g as usize;
        let nrows = opt_slice((&*p.part).dir, gu + 1).last().map_or(0, |d| d.nrows as u32);
        let k0 = zone_bound(opt_slice(p.keyz[0], gu + 1).last(), nrows);
        let k1 = if s.spec.nkeys > 1 { zone_bound(opt_slice(p.keyz[1], gu + 1).last(), nrows) } else { UNKNOWN_BOUND };
        let quals = &(*s.ev).quals;
        if super::source_ruled_out_rust(
            &quals.bound[..quals.nbounds.max(0) as usize],
            p.boundz.iter().map(|&z| opt_slice(z, gu + 1).last()),
            nrows,
        ) {
            (&mut *s.ev).skips.granules += 1;
            return Ok(());
        }
        let k1p = (s.spec.nkeys > 1).then_some(&k1);
        let _ = tourn_push(t, kind, pi, g, pj, Some(&k0), k1p)?;
        Ok(())
    }
    };
}
fn offer_device(s: &mut TopSrc, t: &CSiftTournament) -> Result<(), SiftError> {
    unsafe {
        let ncand = s.dev.ncand as usize;
        if ncand == 0 {
            return Ok(());
        }
        let Some(plan) = crate::views::PlanView::from_optional((&*s.c).plan.as_ref()) else {
            return Ok(());
        };
        let mut parts = Vec::with_capacity(s.dev.nskip.max(1) as usize);
        for i in 0..plan.npartitions() {
            let mut j = 0u32;
            let _ = plan.visit_parts(&*(&*s.c).index, i, |desc| {
                if sift_store_gen_skipped(s.dev.skip, s.dev.nskip, desc.part_gen) {
                    parts.push(TopNDevPart { gen_id: desc.part_gen, slot: i as u32, idx: j });
                }
                j += 1;
                core::ops::ControlFlow::Continue::<()>(())
            })?;
        }
        sort_dev_parts(&mut parts);
        let cands = opt_slice(s.dev.cand, ncand);
        let mut gens = Vec::with_capacity(ncand);
        let mut grans = Vec::with_capacity(ncand);
        for c in cands {
            gens.push(c.part_gen);
            grans.push(c.granule);
        }
        let mut order = vec![0u32; ncand];
        sort_dev_row_order(&gens, &grans, &mut order);
        drop((gens, grans));
        let mut at: Option<&CSiftGpuCand> = None;
        let mut g = CF2AggGran::default();
        let mut cur_slot = 0u32;
        for &oi in &order {
            let Some(cr) = cands.get(oi as usize) else {
                continue;
            };
            if at.is_none_or(|a| a.part_gen != cr.part_gen || a.granule != cr.granule) {
                let Some(pidx) = find_dev_part(&parts, cr.part_gen) else {
                    return Err(SiftError::invariant("device read part missing from plan"));
                };
                let part = parts[pidx];
                cur_slot = part.slot;
                host_mcxt_reset(s.gcx)?;
                let _old_mcxt = PgMcxtGuard::switch(s.gcx);
                if at.is_none_or(|a| a.part_gen != cr.part_gen) {
                    host_mcxt_reset(s.pcx)?;
                    let _pcx_mcxt = PgMcxtGuard::switch(s.pcx);
                    s.px = pending(s, part.slot as usize)?.map_or(ptr::null(), |px| px.as_ptr());
                    part_of(s, part.slot, part.idx)?;
                }
                g = sift_r3_rs_f2agg_granule(&mut *s.c, &*s.current.part, cr.granule, &[])?;
                at = Some(cr);
            }
            let row = SiftTopNWinRow {
                pad: [0; 7],
                key: [if cr.isnull { 0 } else { cr.key }, 0, 0, 0],
                tid: opt_slice(g.tid, (cr.row as usize) + 1).last().copied().unwrap_or(0),
                part_slot: cur_slot,
                local_g: cr.granule as u16,
                row_ord: cr.row as u16,
                nulls: u8::from(cr.isnull),
            };
            pg_try_call(|| pg_tourn::sift_tourn_offer(t, &row))?;
        }
        host_mcxt_reset(s.pcx)?;
        s.current.part = ptr::null_mut();
        Ok(())
    }
}
unsafe extern "C" fn top_device_cb(src: *mut c_void, dev: *const CSiftAggTopNDevice) {
    unsafe {
        let s = &mut *src.cast::<TopSrc>();
        s.dev = *dev;
        (*s.c).plan = s.dev.plan.cast();
    }
}
unsafe extern "C" fn top_seed_cb(src: *mut c_void, t: *mut c_void) {
    unsafe {
        let t = &*t.cast::<CSiftTournament>();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let s = &mut *src.cast::<TopSrc>();
                let c_ctx = &*s.c;
                let Some(plan) = crate::views::PlanView::from_optional(c_ctx.plan.as_ref()) else {
                    return Ok(());
                };
                let c_index = c_ctx.index;
                let cap = sift_pg_topn_phase_and_cap(0);
                pg_try_call(|| pg_tourn::sift_tourn_page_frontier(t, cap))?;
                let (pp, ptp, gr) = topn_frontier_pages(cap, SIFT_SOURCE_PAGE_PARTS);
                (s.part_page, s.partition_page, s.granules) = (pp, ptp, gr);
                offer_device(s, t)?;
                let nparts = plan.npartitions();
                for (i, part_e) in plan.partitions().iter().enumerate() {
                    let mut tv_local: CSiftPartTailView = FromZeros::new_zeroed();
                    let tvp = if let Some(tv) = plan.tail(i) {
                        ptr::from_ref(tv)
                    } else {
                        sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_f2_storage::manifest::mf::rt_tail::sift_part_tail_read(
                                c_index.cast(),
                                ptr::from_ref(part_e).cast(),
                                (&raw mut tv_local).cast(),
                            )
                        })?;
                        ptr::addr_of!(tv_local)
                    };
                    if eval_slab_wanted(&*s.ev, &*tvp) && eval_entry_meets_keys(&*s.ev, part_e) {
                        let _ = tourn_push(t, TOPN_L0_SLAB, i as u32, 0, 0, None, None)?;
                    }
                    if (i + 1) % (s.partition_page as usize) == 0 {
                        tourn_run(t, s)?;
                    }
                }
                tourn_run(t, s)?;
                for i in 0..nparts {
                    let Some(part_e) = plan.partition(i) else {
                        continue;
                    };
                    let e = ptr::from_ref(part_e);
                    let mut flags = time_flags(s, &*e)?;
                    if i > 0 && i % (s.partition_page as usize) == 0 {
                        tourn_run(t, s)?;
                    }

                    let ev_win = ptr::from_ref(&(&*s.ev).win);
                    let meets_t = sift_r3_rs_f2agg_entry_meets_time(&*s.c, &*e, &*ev_win.cast())?;
                    if !eval_entry_meets_keys(&*s.ev, &*e) || !meets_t {
                        (&mut *s.ev).skips.partitions += 1;
                        continue;
                    }
                    if plan.partition_nparts(i) == 0 {
                        flags = 0;
                    } else if s.time_slot[0] >= 0 || (s.spec.nkeys > 1 && s.time_slot[1] >= 0) {
                        let _ = plan.visit_parts(&*(&*s.c).index, i, |d| {
                            flags &= u32::from(d.flags);
                            core::ops::ControlFlow::Continue::<()>(())
                        })?;
                    }
                    let mut k0 = lead_bound(s, 0, &part_e.key_lo, &part_e.key_hi);
                    if !k0.known {
                        k0 = time_bound(s, 0, flags, &part_e.time_min, &part_e.time_max);
                    }
                    let k1 = if s.spec.nkeys > 1 {
                        time_bound(s, 1, flags, &part_e.time_min, &part_e.time_max)
                    } else {
                        UNKNOWN_BOUND
                    };
                    let k1p = (s.spec.nkeys > 1).then_some(&k1);
                    let _ = tourn_push(t, STOK_PARTITION, i as u32, 0, 0, Some(&k0), k1p)?;
                }
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
}
#[inline]
fn part_k0(s: &TopSrc, d: &CSiftPartDesc, clean: u32) -> SiftTournBound {
    let mut k0 = lead_bound(s, 0, &d.key_lo, &d.key_hi);
    if !k0.known {
        k0 = time_bound(s, 0, clean & u32::from(d.flags), &d.time_min, &d.time_max);
    }
    k0
}
pub(super) fn expand_partition(s: &mut TopSrc, t: &CSiftTournament, pi: u32) -> Result<(), SiftError> {
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(2);
        let Some(plan) = crate::views::PlanView::from_optional((&*s.c).plan.as_ref()) else {
            return Ok(());
        };
        let Some(part_e) = plan.partition(pi as usize) else {
            return Ok(());
        };
        let e = ptr::from_ref(part_e);
        let clean = time_flags(s, &*e)?;
        let nparts = plan.partition_nparts(pi as usize) as u32;
        let order_parts = nparts > s.part_page && (s.lead_key || s.time_slot[0] >= 0);
        let mut ord = Vec::with_capacity(nparts as usize);
        let o0 = s.spec.order[0];
        {
            let _old_mcxt = PgMcxtGuard::switch(s.pcx);
            s.px = pending(s, pi as usize)?.map_or(ptr::null(), |px| px.as_ptr());
        }
        let parts = plan.parts_vec(&*(&*s.c).index, pi as usize)?;
        let ev_win = ptr::from_ref(&(&*s.ev).win);
        for (ju, d) in parts.iter().enumerate() {
            let j = ju as u32;
            let mut meets_t = false;
            if !sift_store_gen_skipped(s.dev.skip, s.dev.nskip, d.part_gen) {
                meets_t = sift_r3_rs_f2agg_part_meets_time(&*s.c, &*e, &d, &*ev_win.cast())?;
            }
            if !meets_t || !eval_part_meets_keys(&*s.ev, d) {
                (&mut *s.ev).skips.parts += 1;
                continue;
            }
            let (best_val, null_prio) = if order_parts {
                let k0 = part_k0(s, d, clean);
                part_ord_key(k0.known, k0.all_null, k0.has_null, k0.min, k0.max, o0.desc, o0.nulls_first)
            } else {
                (0, 0)
            };
            ord.push(TopNPartOrd { best_val, idx: j, null_prio });
        }
        if order_parts && ord.len() > 1 {
            sort_part_ord(&mut ord, o0.desc);
        }
        let page = s.part_page.max(1) as usize;
        for chunk in ord.chunks(page) {
            let mut pushed = false;
            for item in chunk {
                let Some(d) = parts.get(item.idx as usize) else {
                    continue;
                };
                let k0 = part_k0(s, d, clean);
                let k1 = if s.spec.nkeys > 1 {
                    time_bound(s, 1, clean & u32::from(d.flags), &d.time_min, &d.time_max)
                } else {
                    UNKNOWN_BOUND
                };
                let k1p = (s.spec.nkeys > 1).then_some(&k1);
                pushed |= tourn_push(t, STOK_PART, pi, 0, item.idx, Some(&k0), k1p)?;
            }
            if pushed {
                tourn_run(t, s)?;
            }
        }
        host_mcxt_reset(s.pcx)
    }
}
pub extern "C" fn sift_f2_agg_topn_open(
    estate: Option<&mut sift_abi::PgExecutorState>,
    spec: Option<&CSiftAggTopNSpec>,
    in_p: Option<&CSiftAggInput>,
    quals: Option<&F2ScanQuals>,
    _clauses: Option<&mut sift_abi::PgList>,
    dst: Option<&mut CSiftAggTopNSource>,
) -> bool {
    let (Some(estate), Some(spec), Some(in_p), Some(dst)) = (estate, spec, in_p, dst) else { return false };
    let (estate, spec, in_p, quals, dst) = (
        ptr::from_mut(estate),
        ptr::from_ref(spec),
        ptr::from_ref(in_p),
        quals.map_or(ptr::null(), ptr::from_ref),
        ptr::from_mut(dst),
    );
    let mut opened = false;
    unsafe {
        let _ = sift_pg_topn_phase_and_cap(3);
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let spec_r = &*spec;
                let (qcx, snap) = pg_estate_info(&*estate)?;
                let cx = call_eb(|e| sift_f2agg_mcxt_create(qcx.as_ptr(), c"sift f2 agg topn".as_ptr(), e))?;
                let s_ptr = {
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    let s_ptr = alloc_typed_in::<TopSrc>(cx, 1, true)?;
                    let s = &mut *s_ptr;
                    s.cx = cx;
                    s.spec = *spec_r;
                    s.c = sift_r3_rs_f2agg_begin(cx.as_ref(), snap, spec_r.indexoid)?;
                    s.metadata = mcxt_allocated(&*cx);
                    s.gcx = call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift f2 agg topn granule".as_ptr(), e))?;
                    s.pcx = call_eb(|e| sift_f2agg_mcxt_create(cx, c"sift f2 agg topn partition".as_ptr(), e))?;
                    s.ev = eval_new_impl(&*cx, &mut *s.c, &*in_p, quals.as_ref(), false)?;
                    let c = &*s.c;
                    let rel = &*c.rel;
                    let schema = &*rel.schema;
                    let defs = schema.cols();
                    let ev = &*s.ev;
                    let n = ev.nleaves.max(0) as usize;
                    s.n_eval_leaves = ev.nleaves;
                    s.nleaves = ev.nleaves;
                    s.leaves[..n].copy_from_slice(&ev.leaves[..n]);
                    let f = &*c.f;
                    for k in 0..(spec_r.nkeys.max(0) as usize) {
                        let lf = opt_slice(rel.first, (spec_r.key[k].attno as usize) + 1).last().copied().unwrap_or(0);
                        let Some(d) = defs.get(lf as usize) else {
                            continue;
                        };
                        if d.lanes > 1
                            || (d.store != SIFT_COLS_INT && d.store != SIFT_COLS_F4 && d.store != SIFT_COLS_F8)
                        {
                            sift_r3_rs_f2agg_end(&mut *s.c.cast())?;
                            drop(_old_mcxt);
                            return host_mcxt_delete(cx);
                        }
                        let did = c_int::from(d.id);
                        s.key_leaf[k] = did;
                        let nl = s.nleaves as usize;
                        s.leaves[nl] = did;
                        s.nleaves += 1;
                        s.time_slot[k] = if c_int::from(f.spec.time_cols[0]) == did + 1 {
                            0
                        } else if c_int::from(f.spec.time_cols[1]) == did + 1 {
                            1
                        } else {
                            -1
                        };
                        if s.time_slot[k] >= 0 && spec_r.order[k].nulls_first {
                            let hatt = sift_agg_input_attno(in_p, spec_r.key[k].attno);
                            let mut req = leaf::primitives::TupleDescAttr421::new(c.heap, c.snap, hatt);
                            sift_pg_base::pg::error::pg_try(|e| req.call(&mut *e))?;
                            s.time_not_null[k] = req.flag0;
                        }
                    }
                    s.lead_key = f.nkey() > 0
                        && s.key_leaf[0] == c_int::from(f.key_cols()[0])
                        && defs.get(s.key_leaf[0] as usize).is_some_and(|d| d.store == SIFT_COLS_INT);
                    s.lead_flags = u32::from(f.spec.sort_flags[0]);
                    s_ptr
                };
                let sr = &*s_ptr;
                let ev = &mut *sr.ev;
                *dst = CSiftAggTopNSource {
                    ops: TOP_OPS,
                    src: s_ptr.cast(),
                    device: Some(top_device_cb),
                    seed: Some(top_seed_cb),
                    fetch: Some(top_fetch_cb),
                    close: Some(top_close_cb),
                    fetches: None,
                    skips: &raw mut ev.skips,
                    skipped: 0,
                    unsorted_f2: !sr.lead_key,
                    global_order: false,
                    _pad: [0; 6],
                };
                opened = true;
                Ok(())
            })();
            result_to_status(eb, res)
        });
    }
    opened
}
