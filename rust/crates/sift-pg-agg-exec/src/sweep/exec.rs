use crate::abi::par::{CSiftParPartHdr, CSiftParPlan};
use crate::abi::pg_leaves::{
    c_try, invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, mcxt_cur, pwt_pg_entry,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftBatchSel, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS, SVEC_I32, SVEC_I64};
use crate::abi::win_topn::{CSiftAggScanSrc, CSiftStoreParOps};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::compact_emit::{compact_states, compact_upsert};
use crate::group::rec::{CSiftAggStrIn, group_rec_state};
use crate::group::summary::sift_agg_group_spill_stats;
use crate::host::{
    group_merge_acc, sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new, sift_agg_group_new_within,
    sift_agg_group_update, sift_agg_key_generic, sift_mem_allocset_create,
};
use crate::leaf::dist::GroupOwned;
use crate::pg::externs::{MemoryContextMemAllocated, pfree};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::f2::scan_unit_zones::CSiftUnitZone;
use crate::shared::plan::group_order::SWEEP_GROUP_BYTES;
use crate::spill::group::{group_slot_keys, group_slot_of};
use crate::spill::group_ops::sift_rs_group_spill_next;
use crate::sweep::state::{
    CSiftAggSweepLead, RsSweepPlan, route_batch, sift_agg_sweep_lead_col, sift_rs_sweep_dist_agg,
    sift_rs_sweep_plan_new,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::{HostMemCtx, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::explain::{Explain, ExplainLine, Show};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::get_hash_memory_limit;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SWEEP_PAIR_BYTES: f64 = 32.0;
#[repr(C)]
pub(crate) struct SiftAggSweep {
    groups_est: u32,
    band_spec: CSiftAggSpec,
    lead: CSiftAggSweepLead,
    desc: *mut sift_abi::PgTupleDesc,
    cx: *mut HostMemCtx,
    par: *const CSiftStoreParOps,
    scan: *mut sift_abi::handles::SiftAggScan,
    plan: CSiftParPlan,
    rs: Option<GroupOwned<RsSweepPlan>>,
    n: u32,
    emit: u32,
    band: *mut *mut CSiftAggGroup,
    bcx: *mut *mut HostMemCtx,
    out: i64,
    spills: u64,
    hash_budget: u64,
    cx_base: u64,
    bands_buf: [u32; VEC_LEN],
    counts_buf: [u16; VEC_LEN],
    masks_buf: *mut u64,
    sub: CSiftBatchSel,
}
impl SiftAggSweep {
    fn missing_plan() -> SiftError {
        SiftError::invariant("missing aggregate sweep plan")
    }

    fn routing(&self) -> Result<&RsSweepPlan, SiftError> {
        self.rs.as_ref().map(GroupOwned::get).ok_or_else(Self::missing_plan)
    }

    fn bands(&self) -> &[*mut CSiftAggGroup] {
        unsafe { opt_slice(self.band, self.n as usize) }
    }

    fn band_slots(&mut self) -> (&mut [*mut CSiftAggGroup], &mut [*mut HostMemCtx]) {
        let n = self.n as usize;
        unsafe { (opt_slice_mut(self.band, n), opt_slice_mut(self.bcx, n)) }
    }
}
#[inline]
fn par_ref_at(plan: &CSiftParPlan, r: u32) -> *const CSiftParPartHdr {
    unsafe { plan.refs.byte_add(r as usize * plan.ref_bytes).cast() }
}
fn merge_accumulators(group: &mut CSiftAggGroup, dst: &mut [Acc], src: &[Acc]) -> Result<(), SiftError> {
    let calls = unsafe { &(&*group.spec).calls[..] };
    for ((call, d), s) in calls.iter().zip(dst).zip(src) {
        c_try(|| group_merge_acc(group, call, d, s))?;
    }
    Ok(())
}
fn rec_absorb_table(
    into: &mut CSiftAggGroup,
    from: &CSiftAggGroup,
    fs: &CAggSet,
    ht: &CSiftSaltedHT,
) -> Result<(), SiftError> {
    let mut key = [0i64; SIFT_AGG_MAX_KEYS];
    let mut str_in = [CSiftAggStrIn { p: ptr::null(), len: 0 }; SIFT_AGG_MAX_KEYS];
    let mut nulls = 0u64;
    unsafe {
        let target = into.set_ptr(0);
        for s in ht.groups() {
            group_slot_keys(from, fs, &s.key, key.as_mut_ptr(), str_in.as_mut_ptr().cast(), &raw mut nulls);
            let acc_ptr = ht.state_ptr(s).cast::<Acc>();
            let dst_ptr: *mut Acc = if !(*target).tlht.is_null() {
                if (*target).nk > 0 {
                    crate::group::cells::sift_rs_group_table_only(into, crate::spill::group::SetIndex::at(0))?;
                }
                group_rec_state(into, key.as_ptr(), str_in.as_ptr(), nulls)?.cast()
            } else {
                let (layout, ht) = crate::spill::group::SetKeys::split(&mut *target);
                let slot = group_slot_of(into, layout, ht, key.as_ptr(), str_in.as_ptr().cast(), nulls)?;
                ht.state_ptr(slot).cast()
            };
            let naggs = (&*into.spec).calls.len();
            merge_accumulators(into, opt_slice_mut(dst_ptr, naggs), opt_slice(acc_ptr, naggs))?;
        }
    }
    Ok(())
}
fn compact_absorb_local(into_r: &mut CAggSet, from_r: &CAggSet) -> Result<(), SiftError> {
    unsafe {
        let (g, Some(c)) = (into_r.owner, from_r.compact()) else { return Ok(()) };
        let naggs = (&*(*g).spec).calls.len();
        let aggs = &(&*(*g).spec).calls[..naggs];
        let mut acc = vec![Acc::default(); naggs];
        for slot in c.table.groups() {
            let out_s = compact_upsert(&mut *g, into_r, c, slot)?;
            let dst = into_r.ht.state_ptr(out_s).cast::<Acc>();
            compact_states(c, aggs, slot, &mut acc);
            merge_accumulators(&mut *g, opt_slice_mut(dst, naggs), &acc)?;
        }
    }
    Ok(())
}
fn agg_group_absorb_local(into: &mut CSiftAggGroup, from: &mut CSiftAggGroup) -> Result<bool, SiftError> {
    unsafe {
        let is_ptr = into.set_ptr(0);
        let fs_ptr = from.set_ptr(0);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(into.cx);
        into.dist_done = true;
        let res = (|| -> Result<(), SiftError> {
            if (*fs_ptr).nk == 0 {
                let naggs = (&*into.spec).calls.len();
                merge_accumulators(into, opt_slice_mut((*is_ptr).plain, naggs), opt_slice((*fs_ptr).plain, naggs))?;
                (*is_ptr).plain_row |= (*fs_ptr).plain_row;
            } else {
                crate::group::cells::sift_rs_group_table_only(into, crate::spill::group::SetIndex::at(0))?;
                if (*fs_ptr).is_compact() {
                    compact_absorb_local(&mut *is_ptr, &*fs_ptr)?;
                } else if !(*fs_ptr).tlht.is_null() {
                    let tl = &*(*fs_ptr).tlht.cast::<CSiftTwoLevelHT>();
                    for b in 0..SIFT_TWOLEVEL_BUCKETS {
                        if tl.bucket_init[b] {
                            rec_absorb_table(into, from, &*fs_ptr, &tl.buckets[b])?;
                        }
                    }
                } else if !(*fs_ptr).it.is_null() {
                    loop {
                        sift_rs_group_spill_next(&mut *fs_ptr)?;
                        let Some(ht) = (*fs_ptr).out.as_ref() else { break };
                        rec_absorb_table(into, from, &*fs_ptr, ht)?;
                    }
                } else {
                    rec_absorb_table(into, from, &*fs_ptr, &(*fs_ptr).ht)?;
                }
            }
            crate::spill::group_ops::sift_rs_group_spill_if_over(into)?;
            Ok(())
        })();
        drop(_old_mcxt);
        res?;
        Ok(!into.spilled)
    }
}
fn sweep_band_group(w: &mut SiftAggSweep, b: u32) -> Result<(&mut CSiftAggGroup, &CSiftBatchSel), SiftError> {
    unsafe {
        if w.bands()[b as usize].is_null() {
            let cur = MemoryContextMemAllocated(w.cx, true) as u64;
            let used = cur.saturating_sub(w.cx_base);
            let avail = w.hash_budget.saturating_sub(used);
            let floor = w.hash_budget.min(64 * 1024);
            let (est_open, groups_est) = w.routing()?.band_meta(b, w.emit, w.groups_est);
            w.band_spec.groups_est = groups_est;
            let bcx = c_try(|| sift_mem_allocset_create(w.cx, c"sift agg sweep band".as_ptr()))?;
            let bgt = floor.max(avail / est_open.max(1) as u64);
            let grp = c_try(|| sift_agg_group_new_within(&raw const w.band_spec, bcx.cast(), w.desc.cast(), bgt))?;
            let (bands, bcxs) = w.band_slots();
            bcxs[b as usize] = bcx.cast();
            bands[b as usize] = grp;
        }
        Ok((&mut *w.bands()[b as usize], &w.sub))
    }
}
unsafe extern "C" fn sweep_route(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) {
    unsafe {
        pwt_pg_entry(|| {
            let (w, bs_r) = (&mut *arg.cast::<SiftAggSweep>(), &*bs);
            let v = &*if w.lead.key >= 0 { *keyvec.add(w.lead.key as usize) } else { *argvec.add(w.lead.agg as usize) };
            invariant_check(v.ty() == SVEC_I32 || v.ty() == SVEC_I64, "the lead of a sweep is a vector of integers")?;
            let plan = w.rs.as_mut().ok_or_else(SiftAggSweep::missing_plan)?;
            let n_seen = route_batch(
                plan.get_mut(),
                bs_r,
                v,
                &mut w.bands_buf,
                opt_slice_mut(w.masks_buf, VEC_LEN * VEC_WORDS),
                &mut w.counts_buf,
            );
            for i in 0..(n_seen as usize) {
                w.sub.n_raw = bs_r.n_raw;
                w.sub.n_active = w.counts_buf[i];
                w.sub.all_active = false;
                w.sub.has_sel = false;
                let masks = opt_slice(w.masks_buf, VEC_LEN * VEC_WORDS);
                w.sub.mask.copy_from_slice(&masks[i * VEC_WORDS..(i + 1) * VEC_WORDS]);
                let (g, sub) = sweep_band_group(w, w.bands_buf[i])?;
                c_try(|| sift_agg_group_update(g, sub, keyvec.cast(), argvec.cast()))?;
            }
            Ok(())
        });
    }
}
fn sweep_band_free(w: &mut SiftAggSweep, b: u32) -> Result<(), SiftError> {
    unsafe {
        let (bands, bcxs) = w.band_slots();
        let (g, bcx) = (bands[b as usize], bcxs[b as usize]);
        let (mut puts, mut bytes) = (0u64, 0u64);
        sift_agg_group_spill_stats(&*g.cast(), &mut puts, &mut bytes);
        w.spills += puts;
        c_try(|| {
            sift_agg_group_free(g);
            MemoryContextDelete(bcx);
        })?;
        w.band_slots().0[b as usize] = ptr::null_mut();
    }
    Ok(())
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_begin(
    spec: *const CSiftAggSpec,
    src: *const CSiftAggScanSrc,
    snap: *mut HostSnap,
    stats: *mut CSiftAggScanStats,
    desc: *mut sift_abi::PgTupleDesc,
    lead: *const CSiftAggSweepLead,
) -> *mut SiftAggSweep {
    unsafe {
        pwt_pg_entry(|| {
            let src_r = &*src;
            let par = (*src_r.ops).par;
            if par.is_null() || (*par).zones.is_none() {
                return Ok(ptr::null_mut());
            }
            let par_r = &*par;
            let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), c"sift agg sweep".as_ptr()))?;
            let mut _mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
            let w_ptr = mcxt_alloc_aligned(&*cx.cast(), size_of::<SiftAggSweep>(), 64, true)?.cast::<SiftAggSweep>();
            (*w_ptr).groups_est = (*spec).groups_est;
            (*w_ptr).lead = *lead;
            (*w_ptr).desc = desc.cast();
            (*w_ptr).cx = cx.cast();
            (*w_ptr).par = par;
            (*w_ptr).out = -1;
            let (Some(begin_fn), Some(plan_fn), Some(zones_fn), Some(mb_fn), Some(end_fn)) =
                (par_r.begin, par_r.plan, par_r.zones, par_r.morsel_begin, par_r.end)
            else {
                _mcxt = None;
                c_try(|| MemoryContextDelete(cx.cast()))?;
                return Ok(ptr::null_mut());
            };
            (*w_ptr).scan = c_try(|| {
                begin_fn(
                    spec,
                    src_r.heap,
                    src_r.index,
                    src_r.keys,
                    src_r.nkeys,
                    src_r.quals,
                    snap,
                    stats,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    Some(sweep_route),
                    w_ptr.cast(),
                )
            })?;
            c_try(|| plan_fn((*w_ptr).scan, ptr::null(), &raw mut (*w_ptr).plan))?;
            let mut n = 0u32;
            for r in 0..(*w_ptr).plan.nrefs {
                n += (*par_ref_at(&(*w_ptr).plan, r)).ngranules;
            }
            let cnt = (n as usize).max(1);
            let zones = mcxt_alloc0(&*cx.cast(), cnt * size_of::<CSiftUnitZone>())?.cast::<CSiftUnitZone>();
            let refs = mcxt_alloc(&*cx.cast(), cnt * size_of::<u32>())?.cast::<u32>();
            let gs = mcxt_alloc(&*cx.cast(), cnt * size_of::<u32>())?.cast::<u32>();
            let (refs_s, gs_s) = (opt_slice_mut(refs, cnt), opt_slice_mut(gs, cnt));
            let mut idx = 0usize;
            for r in 0..(*w_ptr).plan.nrefs {
                let ng = (*par_ref_at(&(*w_ptr).plan, r)).ngranules;
                for g in 0..ng {
                    refs_s[idx] = r;
                    gs_s[idx] = g;
                    idx += 1;
                }
            }
            (*w_ptr).hash_budget = get_hash_memory_limit() as u64;
            let zok = n >= 2
                && c_try(|| zones_fn((*w_ptr).scan, &raw const (*w_ptr).plan, (*w_ptr).lead.attno, zones.cast()))?;
            let plan = if zok {
                sift_rs_sweep_plan_new(
                    &*spec,
                    &*lead,
                    opt_slice(zones.cast(), n as usize),
                    refs_s,
                    gs_s,
                    (*w_ptr).hash_budget,
                )
            } else {
                None
            };
            let Some(plan) = plan else {
                c_try(|| end_fn((*w_ptr).scan))?;
                _mcxt = None;
                c_try(|| MemoryContextDelete(cx.cast()))?;
                return Ok(ptr::null_mut());
            };
            (*w_ptr).rs = Some(GroupOwned::new(McxtRef::from_raw(cx.cast()), plan)?);
            pfree(zones.cast());
            pfree(refs.cast());
            pfree(gs.cast());
            (*w_ptr).n = n;
            (*w_ptr).band_spec = *spec;
            (*w_ptr).band_spec.groups_est = 0;
            (*w_ptr).band = mcxt_alloc0(&*cx.cast(), n as usize * size_of::<*mut CSiftAggGroup>())?.cast();
            (*w_ptr).bcx = mcxt_alloc0(&*cx.cast(), n as usize * size_of::<*mut HostMemCtx>())?.cast();
            (*w_ptr).masks_buf = mcxt_alloc(&*cx.cast(), VEC_LEN * VEC_WORDS * size_of::<u64>())?.cast();
            c_try(|| mb_fn((*w_ptr).scan, (*w_ptr).plan.staged_dead, (*w_ptr).plan.nstaged))?;
            (*w_ptr).cx_base = MemoryContextMemAllocated(cx.cast(), true) as u64;
            drop(_mcxt);
            Ok(w_ptr)
        })
    }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_next(w_raw: *mut SiftAggSweep) -> *mut CSiftAggGroup {
    unsafe {
        pwt_pg_entry(|| {
            invariant_check((*w_raw).out < 0, "the band of a sweep is handed back before the next")?;
            let Some(morsel_fn) = (*(*w_raw).par).morsel else {
                return Ok(ptr::null_mut());
            };
            loop {
                let read_cnt = (*w_raw).routing()?.read as u32;
                while (*w_raw).emit < read_cnt {
                    let b = (*w_raw).emit;
                    (*w_raw).emit += 1;
                    let g = (*w_raw).bands()[b as usize];
                    if g.is_null() {
                        continue;
                    }
                    (*w_raw).out = i64::from(b);
                    c_try(|| sift_agg_group_finish(g))?;
                    return Ok(g);
                }
                let Some((ref_idx, g)) = (*w_raw).routing()?.next_unit() else {
                    return Ok(ptr::null_mut());
                };
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*w_raw).cx);
                let pref = par_ref_at(&(*w_raw).plan, ref_idx);
                let scan = (*w_raw).scan;
                let mr = c_try(|| morsel_fn(scan, ptr::null_mut(), pref, g, 1));
                drop(_old_mcxt);
                mr?;
                (*w_raw).rs.as_mut().ok_or_else(SiftAggSweep::missing_plan)?.get_mut().advance_read();
            }
        })
    }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_done(w_raw: *mut SiftAggSweep, g: *mut CSiftAggGroup) {
    unsafe {
        pwt_pg_entry(|| {
            let w = &mut *w_raw;
            invariant_check(
                w.out >= 0 && w.bands()[w.out as usize] == g,
                "the band handed back is the one the sweep gave",
            )?;
            sweep_band_free(w, w.out as u32)?;
            w.out = -1;
            Ok(())
        });
    }
}
pub(crate) extern "C" fn sift_agg_sweep_spills(sweep: &SiftAggSweep) -> u64 {
    sweep.spills
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_end(w_raw: *mut SiftAggSweep) {
    unsafe {
        pwt_pg_entry(|| {
            let w = &mut *w_raw;
            for b in 0..w.n {
                if !w.bands()[b as usize].is_null() {
                    sweep_band_free(w, b)?;
                }
            }
            let (end_fn, scan, plan, cx) = ((*w.par).end, w.scan, w.rs.take(), w.cx);
            c_try(|| {
                if let Some(end_fn) = end_fn {
                    end_fn(scan);
                }
                if let Some(plan) = plan {
                    plan.release();
                }
                MemoryContextDelete(cx);
            })
        });
    }
}
pub unsafe fn sift_agg_dist_sweep(
    g_io: *mut *mut CSiftAggGroup,
    gcx: *mut HostMemCtx,
    spec: &CSiftAggSpec,
    src: *const CSiftAggScanSrc,
    nsources: i32,
    snap: *mut HostSnap,
    stats: *mut CSiftAggScanStats,
    desc: *mut sift_abi::PgTupleDesc,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            if nsources != 1 || (*src).index.is_null() {
                return Ok(false);
            }
            let any_gen = spec.keys.iter().any(|k| sift_agg_key_generic(spec, k));
            let j = sift_rs_sweep_dist_agg(spec, any_gen);
            let lim = get_hash_memory_limit() as f64;
            if j < 0 || f64::from(spec.groups_est) * SWEEP_GROUP_BYTES > lim {
                return Ok(false);
            }
            let Some(mut lead) = sift_agg_sweep_lead_col(spec, &spec.calls[j as usize].arg, -1) else {
                return Ok(false);
            };
            lead.agg = j;
            let w = sift_agg_sweep_begin(spec, src, snap, stats, desc.cast(), &raw const lead);
            if w.is_null() {
                return Ok(false);
            }
            let rows = (*w).routing()?.total_rows;
            if rows * SWEEP_PAIR_BYTES <= lim / 2.0 {
                sift_agg_sweep_end(w);
                return Ok(false);
            }
            let mut done = true;
            loop {
                let band = sift_agg_sweep_next(w);
                if band.is_null() {
                    break;
                }
                let kept = agg_group_absorb_local(&mut **g_io, &mut *band)?;
                sift_agg_sweep_done(w, band);
                if !kept {
                    done = false;
                    break;
                }
            }
            (*stats).dist_stream_units = (*w).routing()?.read as u32;
            sift_agg_sweep_end(w);
            if done {
                return Ok(true);
            }
            (*stats).dist_stream_given_up = true;
            c_try(|| {
                sift_agg_group_free(*g_io);
                *g_io = sift_agg_group_new(spec, gcx, desc.cast());
            })?;
            Ok(false)
        })
    }
}
pub unsafe extern "C" fn sift_agg_explain_dist_sweep(
    stats: *const CSiftAggScanStats,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        pwt_pg_entry(|| {
            let (st, es) = (&*stats, &*es);
            if st.dist_stream_units == 0 || !es.analyze() {
                return Ok(());
            }
            let mut line = ExplainLine::new(es, c"Ordered Distinct");
            let units = i64::from(st.dist_stream_units);
            line.integer(c"Superblocks Read In Key Order", "distinct stream superblocks", units, Show::Always)?;
            line.show()?;
            if st.dist_stream_given_up {
                es.boolean(c"Ordered Distinct Abandoned", true)?;
            }
            Ok(())
        });
    }
}
