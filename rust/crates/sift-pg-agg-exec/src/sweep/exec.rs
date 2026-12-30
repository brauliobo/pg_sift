use crate::abi::agg::CAggAcc;
use crate::abi::externs::sift_rs_own;
use crate::abi::par::{CSiftParPartHdr, CSiftParPlan};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    c_try, fast_flags, invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, mcxt_cur,
    mcxt_switch, pwt_pg_entry,
};
use crate::abi::pg_sys::ExplainPropertyBool;
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{
    CSiftBatchSel, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS, SVEC_I32, SVEC_I64,
};
use crate::abi::win_topn::{CSiftAggScanSrc, CSiftStoreParOps};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::compact_emit::{compact_upsert, group_compact_acc, sift_rs_compact_next_slot};
use crate::group::dist_tiered::sift_ht_ext_ptr;
use crate::group::rec::{CSiftAggStrIn, group_rec_state};
use crate::group::summary::sift_agg_group_spill_stats;
use crate::host::{
    group_merge_acc, sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new,
    sift_agg_group_new_within, sift_agg_group_update, sift_agg_key_generic, sift_explain_begin,
    sift_explain_end, sift_explain_int, sift_mem_allocset_create,
};
use crate::pg::externs::{
    MemoryContextMemAllocated, get_hash_memory_limit, pfree, sift_rs_owned_drop,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::f2::scan_unit_zones::CSiftUnitZone;
use crate::shared::plan::group_order::SWEEP_GROUP_BYTES;
use crate::spill::group::{group_slot_keys, group_slot_of};
use crate::spill::group_ops::spill_next;
use crate::sweep::state::{
    CSiftAggSweepLead, sift_agg_sweep_lead_col, sift_rs_sweep_advance_read,
    sift_rs_sweep_band_meta, sift_rs_sweep_dist_agg, sift_rs_sweep_info, sift_rs_sweep_next_unit,
    sift_rs_sweep_plan_drop, sift_rs_sweep_plan_new, sift_rs_sweep_route_batch,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_XI_KEEP;
use sift_pg_base::abi::engine::CExplainLine;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
use sift_vec::{VEC_LEN, VEC_WORDS};
const SWEEP_PAIR_BYTES: f64 = 32.0;
#[repr(C)]
pub(crate) struct SiftAggSweep {
    spec: *const CSiftAggSpec,
    band_spec: CSiftAggSpec,
    lead: CSiftAggSweepLead,
    desc: *mut sift_abi::PgTupleDesc,
    cx: *mut HostMemCtx,
    par: *const CSiftStoreParOps,
    scan: *mut sift_abi::handles::SiftAggScan,
    plan: CSiftParPlan,
    own: *mut c_void,
    rs: *mut c_void,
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
#[inline]
fn par_ref_at(plan: &CSiftParPlan, r: u32) -> *const CSiftParPartHdr {
    unsafe { plan.refs.byte_add(r as usize * plan.ref_bytes).cast() }
}
unsafe fn rec_absorb_table(
    into: *mut CSiftAggGroup,
    is: *mut CAggSet,
    from: *const CSiftAggGroup,
    fs: *const CAggSet,
    ht: *const CSiftSaltedHT,
) -> Result<(), SiftError> {
    let mut key = [0i64; SIFT_AGG_MAX_KEYS];
    let mut str_in = [CSiftAggStrIn {
        p: ptr::null(),
        len: 0,
    }; SIFT_AGG_MAX_KEYS];
    let mut nulls = 0u64;
    unsafe {
        let cap = (*ht).capacity as usize;
        let naggs = (*(*into).spec).naggs as usize;
        for i in 0..cap {
            if (*(*ht).ctrl.add(i) & 0x80) == 0 {
                continue;
            }
            let s = (*ht).slots.add(i);
            group_slot_keys(
                from.cast(),
                fs.cast(),
                ht.cast(),
                s.cast(),
                key.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &raw mut nulls,
            );
            let acc = sift_ht_ext_ptr(ht, s).cast::<CAggAcc>();
            let dst: *mut CAggAcc = if !(*is).tlht.is_null() {
                if (*(*into).set).nk > 0 {
                    crate::group::cells::native_group_table_only(into, (*into).set)?;
                }
                group_rec_state(into, key.as_ptr(), str_in.as_ptr(), nulls)?.cast()
            } else {
                let slot = group_slot_of(
                    into,
                    is,
                    &raw mut (*is).ht,
                    key.as_ptr(),
                    str_in.as_ptr().cast(),
                    nulls,
                )?;
                sift_ht_ext_ptr(&raw const (*is).ht, slot).cast()
            };
            for j in 0..naggs {
                c_try(|| {
                    group_merge_acc(into, (*(*into).spec).agg.add(j), dst.add(j), acc.add(j));
                })?;
            }
        }
    }
    Ok(())
}
unsafe fn compact_absorb_local(into: *mut CAggSet, from: *const CAggSet) -> Result<(), SiftError> {
    unsafe {
        let (g, c) = ((*into).owner, (*from).cmp);
        let naggs = (*(*g).spec).naggs.max(1) as usize;
        let acc = mcxt_alloc(mcxt_cur(), naggs * size_of::<CAggAcc>())?.cast::<CAggAcc>();
        let mut at = 0u64;
        loop {
            let slot = sift_rs_compact_next_slot(&*c, &raw mut at);
            if slot.is_null() {
                break;
            }
            let out_s = compact_upsert(g, into, &*c, slot)?;
            let dst = sift_ht_ext_ptr(&raw const (*into).ht, out_s).cast::<CAggAcc>();
            group_compact_acc((*from).owner.cast(), from.cast(), slot, acc);
            for j in 0..((*(*g).spec).naggs as usize) {
                c_try(|| group_merge_acc(g, (*(*g).spec).agg.add(j), dst.add(j), acc.add(j)))?;
            }
        }
        pfree(acc.cast());
    }
    Ok(())
}
unsafe fn agg_group_absorb_local(
    into: *mut CSiftAggGroup,
    from: *mut CSiftAggGroup,
) -> Result<bool, SiftError> {
    unsafe {
        let (is, fs) = ((*into).set, (*from).set);
        let old = mcxt_switch((*into).cx);
        (*into).dist_done = true;
        let res = (|| -> Result<(), SiftError> {
            if (*fs).nk == 0 {
                for j in 0..((*(*into).spec).naggs as usize) {
                    c_try(|| {
                        group_merge_acc(
                            into,
                            (*(*into).spec).agg.add(j),
                            (*is).plain.add(j),
                            (*fs).plain.add(j),
                        );
                    })?;
                }
                (*is).plain_row |= (*fs).plain_row;
            } else {
                crate::group::cells::native_group_table_only(into, is)?;
                if !(*fs).cmp.is_null() {
                    compact_absorb_local(is, fs)?;
                } else if !(*fs).tlht.is_null() {
                    let tl = &*(*fs).tlht.cast::<CSiftTwoLevelHT>();
                    for b in 0..SIFT_TWOLEVEL_BUCKETS {
                        if tl.bucket_init[b] {
                            rec_absorb_table(into, is, from, fs, &raw const tl.buckets[b])?;
                        }
                    }
                } else if !(*fs).it.is_null() {
                    loop {
                        let ht = spill_next(fs)?;
                        if ht.is_null() {
                            break;
                        }
                        rec_absorb_table(into, is, from, fs, ht)?;
                    }
                } else {
                    rec_absorb_table(into, is, from, fs, &raw const (*fs).ht)?;
                }
            }
            crate::spill::group_ops::native_group_spill_if_over(into)?;
            Ok(())
        })();
        mcxt_switch(old);
        res?;
        Ok(!(*into).spilled)
    }
}
unsafe fn sweep_band_group(w: *mut SiftAggSweep, b: u32) -> Result<*mut CSiftAggGroup, SiftError> {
    unsafe {
        let slot = (*w).band.add(b as usize);
        if (*slot).is_null() {
            let cur = MemoryContextMemAllocated((*w).cx, true) as u64;
            let used = cur.saturating_sub((*w).cx_base);
            let avail = (*w).hash_budget.saturating_sub(used);
            let floor = (*w).hash_budget.min(64 * 1024);
            let mut est_open = 1u32;
            let mut groups_est = 0u32;
            sift_rs_sweep_band_meta(
                (*w).rs.cast(),
                b,
                (*w).emit,
                (*(*w).spec).groups_est,
                &raw mut est_open,
                &raw mut groups_est,
            );
            (*w).band_spec.groups_est = groups_est;
            let bcx = c_try(|| sift_mem_allocset_create((*w).cx, c"sift agg sweep band".as_ptr()))?;
            *(*w).bcx.add(b as usize) = bcx.cast();
            let bgt = floor.max(avail / est_open.max(1) as u64);
            *slot = c_try(|| {
                sift_agg_group_new_within(
                    &raw const (*w).band_spec,
                    bcx.cast(),
                    (*w).desc.cast(),
                    bgt,
                )
            })?;
        }
        Ok(*slot)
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
            let w = arg.cast::<SiftAggSweep>();
            let v = if (*w).lead.key >= 0 {
                *keyvec.add((*w).lead.key as usize)
            } else {
                *argvec.add((*w).lead.agg as usize)
            };
            invariant_check(
                (*v).r#type == SVEC_I32 || (*v).r#type == SVEC_I64,
                "the lead of a sweep is a vector of integers",
            )?;
            let n_seen = sift_rs_sweep_route_batch(
                (*w).rs.cast(),
                bs,
                &*v,
                (*w).bands_buf.as_mut_ptr(),
                (*w).masks_buf,
                (*w).counts_buf.as_mut_ptr(),
            );
            for i in 0..(n_seen as usize) {
                (*w).sub.n_raw = (*bs).n_raw;
                (*w).sub.n_active = (*w).counts_buf[i];
                (*w).sub.all_active = false;
                (*w).sub.has_sel = false;
                sift_pg_base::guard::copy_opt(
                    (*w).masks_buf.add(i * VEC_WORDS),
                    (*w).sub.mask.as_mut_ptr(),
                    VEC_WORDS,
                );
                let g = sweep_band_group(w, (*w).bands_buf[i])?;
                c_try(|| {
                    sift_agg_group_update(g, &raw const (*w).sub, keyvec.cast(), argvec.cast())
                })?;
            }
            Ok(())
        });
    }
}
fn sweep_band_free(w: &mut SiftAggSweep, b: u32) -> Result<(), SiftError> {
    unsafe {
        let g = *w.band.add(b as usize);
        let (mut puts, mut bytes) = (0u64, 0u64);
        sift_agg_group_spill_stats(g.cast(), &raw mut puts, &raw mut bytes);
        w.spills += puts;
        c_try(|| {
            sift_agg_group_free(g);
            MemoryContextDelete(*w.bcx.add(b as usize));
        })?;
        *w.band.add(b as usize) = ptr::null_mut();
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
            let par = (*(*src).ops).par;
            if par.is_null() || (*par).zones.is_none() {
                return Ok(ptr::null_mut());
            }
            let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), c"sift agg sweep".as_ptr()))?;
            let old = mcxt_switch(cx.cast());
            let res = (|| -> Result<*mut SiftAggSweep, SiftError> {
                let w = mcxt_alloc_aligned(cx.cast(), size_of::<SiftAggSweep>(), 64, true)?
                    .cast::<SiftAggSweep>();
                (*w).spec = spec;
                (*w).lead = *lead;
                (*w).desc = desc.cast();
                (*w).cx = cx.cast();
                (*w).par = par;
                (*w).out = -1;
                let (Some(begin_fn), Some(plan_fn), Some(zones_fn), Some(mb_fn), Some(end_fn)) = (
                    (*par).begin,
                    (*par).plan,
                    (*par).zones,
                    (*par).morsel_begin,
                    (*par).end,
                ) else {
                    mcxt_switch(old);
                    c_try(|| MemoryContextDelete(cx.cast()))?;
                    return Ok(ptr::null_mut());
                };
                (*w).scan = c_try(|| {
                    begin_fn(
                        spec,
                        (*src).heap,
                        (*src).index,
                        (*src).keys,
                        (*src).nkeys,
                        (*src).quals,
                        snap,
                        stats,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        Some(sweep_route),
                        w.cast(),
                    )
                })?;
                c_try(|| plan_fn((*w).scan, ptr::null(), &raw mut (*w).plan))?;
                let mut n = 0u32;
                for r in 0..(*w).plan.nrefs {
                    n += (*par_ref_at(&(*w).plan, r)).ngranules;
                }
                let cnt = (n as usize).max(1);
                let zones = mcxt_alloc0(cx.cast(), cnt * size_of::<CSiftUnitZone>())?
                    .cast::<CSiftUnitZone>();
                let refs = mcxt_alloc(cx.cast(), cnt * size_of::<u32>())?.cast::<u32>();
                let gs = mcxt_alloc(cx.cast(), cnt * size_of::<u32>())?.cast::<u32>();
                let mut idx = 0usize;
                for r in 0..(*w).plan.nrefs {
                    let ng = (*par_ref_at(&(*w).plan, r)).ngranules;
                    for g in 0..ng {
                        *refs.add(idx) = r;
                        *gs.add(idx) = g;
                        idx += 1;
                    }
                }
                (*w).hash_budget = get_hash_memory_limit() as u64;
                let zok = n >= 2
                    && c_try(|| {
                        zones_fn((*w).scan, &raw const (*w).plan, (*lead).attno, zones.cast())
                    })?;
                if zok {
                    (*w).rs = sift_rs_sweep_plan_new(
                        spec.cast(),
                        lead,
                        opt_slice(zones.cast(), n as usize),
                        refs,
                        gs,
                        n,
                        (*w).hash_budget,
                    );
                }
                if (*w).rs.is_null() {
                    c_try(|| end_fn((*w).scan))?;
                    mcxt_switch(old);
                    c_try(|| MemoryContextDelete(cx.cast()))?;
                    return Ok(ptr::null_mut());
                }
                (*w).own = c_try(|| sift_rs_own(cx.cast(), (*w).rs, sift_rs_sweep_plan_drop))?;
                pfree(zones.cast());
                pfree(refs.cast());
                pfree(gs.cast());
                (*w).n = n;
                (*w).band_spec = *spec;
                (*w).band_spec.groups_est = 0;
                (*w).band =
                    mcxt_alloc0(cx.cast(), n as usize * size_of::<*mut CSiftAggGroup>())?.cast();
                (*w).bcx =
                    mcxt_alloc0(cx.cast(), n as usize * size_of::<*mut HostMemCtx>())?.cast();
                (*w).masks_buf =
                    mcxt_alloc(cx.cast(), VEC_LEN * VEC_WORDS * size_of::<u64>())?.cast();
                c_try(|| mb_fn((*w).scan, (*w).plan.staged_dead, (*w).plan.nstaged))?;
                (*w).cx_base = MemoryContextMemAllocated(cx.cast(), true) as u64;
                mcxt_switch(old);
                Ok(w)
            })();
            if res.is_err() {
                mcxt_switch(old);
            }
            res
        })
    }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_next(
    w_raw: *mut SiftAggSweep,
) -> *mut CSiftAggGroup {
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw;
            invariant_check(
                (*w).out < 0,
                "the band of a sweep is handed back before the next",
            )?;
            let Some(morsel_fn) = (*(*w).par).morsel else {
                return Ok(ptr::null_mut());
            };
            loop {
                let mut read_cnt = 0u32;
                sift_rs_sweep_info(
                    (*w).rs.cast(),
                    ptr::null_mut(),
                    &raw mut read_cnt,
                    ptr::null_mut(),
                );
                while (*w).emit < read_cnt {
                    let b = (*w).emit;
                    (*w).emit += 1;
                    let g = *(*w).band.add(b as usize);
                    if g.is_null() {
                        continue;
                    }
                    (*w).out = i64::from(b);
                    c_try(|| sift_agg_group_finish(g))?;
                    return Ok(g);
                }
                let mut ref_idx = 0u32;
                let mut g = 0u32;
                if !sift_rs_sweep_next_unit((*w).rs.cast(), &raw mut ref_idx, &raw mut g) {
                    return Ok(ptr::null_mut());
                }
                let old = mcxt_switch((*w).cx);
                let pref = par_ref_at(&(*w).plan, ref_idx);
                let mr = c_try(|| morsel_fn((*w).scan, ptr::null_mut(), pref, g, 1));
                mcxt_switch(old);
                mr?;
                sift_rs_sweep_advance_read((*w).rs.cast());
            }
        })
    }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_done(
    w_raw: *mut SiftAggSweep,
    g: *mut CSiftAggGroup,
) {
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw;
            invariant_check(
                (*w).out >= 0 && *(*w).band.add((*w).out as usize) == g,
                "the band handed back is the one the sweep gave",
            )?;
            sweep_band_free(&mut *(w), (*w).out as u32)?;
            (*w).out = -1;
            Ok(())
        });
    }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_spills(w_raw: *const SiftAggSweep) -> u64 {
    unsafe { (*w_raw).spills }
}
pub(crate) unsafe extern "C" fn sift_agg_sweep_end(w_raw: *mut SiftAggSweep) {
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw;
            for b in 0..(*w).n {
                if !(*(*w).band.add(b as usize)).is_null() {
                    sweep_band_free(&mut *(w), b)?;
                }
            }
            let end_fn = (*(*w).par).end;
            let scan = (*w).scan;
            let own = (*w).own;
            let cx = (*w).cx;
            c_try(|| {
                if let Some(end_fn) = end_fn {
                    end_fn(scan);
                }
                sift_rs_owned_drop(own.cast());
                MemoryContextDelete(cx);
            })
        });
    }
}
pub unsafe fn sift_agg_dist_sweep(
    g_io: *mut *mut CSiftAggGroup,
    gcx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    src: *const CSiftAggScanSrc,
    nsources: i32,
    snap: *mut HostSnap,
    stats: *mut CSiftAggScanStats,
    desc: *mut sift_abi::PgTupleDesc,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let mut any_gen = false;
            for i in 0..((*spec).nkeys as usize) {
                if sift_agg_key_generic(spec, (*spec).key.add(i)) {
                    any_gen = true;
                }
            }
            let j = if nsources == 1 && !(*src).index.is_null() {
                sift_rs_sweep_dist_agg(
                    spec.cast(),
                    !(*spec).ext.is_null(),
                    (*spec).par_strategy,
                    any_gen,
                )
            } else {
                -1
            };
            let mut lead = <CSiftAggSweepLead as sift_pg_base::zero::FromZeros>::new_zeroed();
            let lim = get_hash_memory_limit() as f64;
            if j < 0
                || f64::from((*spec).groups_est) * SWEEP_GROUP_BYTES > lim
                || !sift_agg_sweep_lead_col(
                    spec.cast(),
                    (&raw const (*(*spec).agg.add(j as usize)).arg).cast(),
                    -1,
                    &raw mut lead,
                )
            {
                return Ok(false);
            }
            lead.agg = j;
            let w = sift_agg_sweep_begin(spec, src, snap, stats, desc.cast(), &raw const lead);
            if w.is_null() {
                return Ok(false);
            }
            let mut rows = 0.0f64;
            sift_rs_sweep_info(
                (*w.cast::<SiftAggSweep>()).rs.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut rows,
            );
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
                let kept = agg_group_absorb_local(*g_io, band)?;
                sift_agg_sweep_done(w, band);
                if !kept {
                    done = false;
                    break;
                }
            }
            let mut units = 0u32;
            sift_rs_sweep_info(
                (*w.cast::<SiftAggSweep>()).rs.cast(),
                ptr::null_mut(),
                &raw mut units,
                ptr::null_mut(),
            );
            (*stats).dist_stream_units = units;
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
            if (*stats).dist_stream_units == 0 || (fast_flags(opaque(es)) & 2) == 0 {
                return Ok(());
            }
            let mut ln = <CExplainLine as sift_pg_base::zero::FromZeros>::new_zeroed();
            c_try(|| {
                sift_explain_begin(&raw mut ln, es, c"Ordered Distinct".as_ptr());
                sift_explain_int(
                    &raw mut ln,
                    c"Superblocks Read In Key Order".as_ptr(),
                    ptr::null(),
                    c"distinct stream superblocks".as_ptr(),
                    i64::from((*stats).dist_stream_units),
                    SIFT_XI_KEEP,
                );
                sift_explain_end(&raw mut ln);
                if (*stats).dist_stream_given_up {
                    ExplainPropertyBool(c"Ordered Distinct Abandoned".as_ptr(), true, es);
                }
            })
        });
    }
}
