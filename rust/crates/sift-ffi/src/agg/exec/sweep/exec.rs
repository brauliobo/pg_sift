//! Live Rust implementation of `SiftAggSweep` orchestration, ordered-distinct
//! sweep (`sift_agg_dist_sweep`), group-band absorption, and EXPLAIN reporting,
//! replacing 370 C LOC previously in `src/host_pg/agg_exec_leaf_ast.c`.

use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::consts::SIFT_XI_KEEP;
use crate::agg::exec::abi::agg::CAggAcc;
use crate::agg::exec::abi::par::{CSiftParPartHdr, CSiftParPlan};
use crate::agg::exec::abi::pg_leaves::{
    c_try, fast, invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0, mcxt_cur,
    mcxt_switch, p_u64, pwt_pg_entry,
};
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec, SVEC_I32, SVEC_I64};
use crate::agg::exec::abi::win_topn::{CSiftAggScanSrc, CSiftStoreParOps};
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup};
use crate::agg::exec::group::cells::sift_rs_group_table_only;
use crate::agg::exec::group::compact_emit::{
    group_compact_acc, sift_rs_compact_next_slot, sift_rs_compact_upsert,
};
use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;
use crate::agg::exec::group::rec::{CSiftAggStrIn, sift_rs_group_rec_state};
use crate::agg::exec::group::summary::sift_agg_group_spill_stats;
use crate::agg::exec::spill::group::{group_slot_keys, sift_rs_group_slot_of};
use crate::agg::exec::spill::group_ops::{sift_rs_group_spill_if_over, sift_rs_group_spill_next};
use crate::agg::exec::sweep::state::{
    CSiftAggSweepLead, sift_agg_sweep_lead_col, sift_rs_sweep_advance_read,
    sift_rs_sweep_band_meta, sift_rs_sweep_dist_agg, sift_rs_sweep_info, sift_rs_sweep_next_unit,
    sift_rs_sweep_plan_drop, sift_rs_sweep_plan_new, sift_rs_sweep_route_batch,
};
use crate::f2e_f2agg_ffi::unit_zones::CSiftUnitZone;
use crate::guard::host_try;
use crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic;
use crate::r3_apv_ffi::core_a::group_node::{
    group_merge_acc, sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new,
    sift_agg_group_new_within, sift_agg_group_update,
};
use crate::r3_apv_ffi::group_order_api::SWEEP_GROUP_BYTES;
use crate::r3_core_ffi::explain_json::{
    CExplainLine, sift_explain_begin, sift_explain_end, sift_explain_int,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_sys::ExplainPropertyBool,
    pg::externs::{MemoryContextMemAllocated, get_hash_memory_limit, pfree},
};
use crate::{
    agg::exec::abi::externs::sift_rs_own, pg::externs::sift_rs_owned_drop,
    sys::crt::host::runtime_ext::sift_mem_allocset_create,
};
use sift_host::SiftError;

const SWEEP_PAIR_BYTES: f64 = 32.0;

#[repr(C)]
struct SiftAggSweep {
    spec: *const CSiftAggSpec,
    band_spec: CSiftAggSpec,
    lead: CSiftAggSweepLead,
    desc: *mut c_void,
    cx: *mut HostMemCtx,
    par: *const CSiftStoreParOps,
    scan: *mut c_void,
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
unsafe fn par_ref_at(plan: &CSiftParPlan, r: u32) -> *const CSiftParPartHdr {
    // SAFETY: `plan.refs` holds `plan.nrefs` elements of stride `plan.ref_bytes`.
    unsafe {
        plan.refs
            .cast::<u8>()
            .add(r as usize * plan.ref_bytes)
            .cast()
    }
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
    // SAFETY: `ht`, `into`, `is`, `from`, `fs` are valid live pointers.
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
                    host_try(|eb| sift_rs_group_table_only(into, (*into).set, eb))?;
                }
                let mut st_ptr: *mut u8 = ptr::null_mut();
                host_try(|eb| {
                    sift_rs_group_rec_state(
                        into.cast(),
                        key.as_ptr(),
                        str_in.as_ptr().cast(),
                        nulls,
                        &raw mut st_ptr,
                        eb,
                    )
                })?;
                st_ptr.cast()
            } else {
                let mut slot_out: *mut c_void = ptr::null_mut();
                host_try(|eb| {
                    sift_rs_group_slot_of(
                        into.cast(),
                        is.cast(),
                        (&raw mut (*is).ht).cast(),
                        key.as_ptr(),
                        str_in.as_ptr().cast(),
                        nulls,
                        &raw mut slot_out,
                        eb,
                    )
                })?;
                sift_ht_ext_ptr(&raw const (*is).ht, slot_out.cast()).cast()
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
    // SAFETY: `into` and `from` are valid `AggSet` pointers.
    unsafe {
        let g = (*into).owner;
        let c = (*from).cmp;
        let naggs = (*(*g).spec).naggs.max(1) as usize;
        let acc = mcxt_alloc(mcxt_cur(), naggs * size_of::<CAggAcc>())?.cast::<CAggAcc>();
        let mut at = 0u64;
        loop {
            let slot = sift_rs_compact_next_slot(c.cast(), &raw mut at);
            if slot.is_null() {
                break;
            }
            let mut out_s: *mut CSiftAggSlot64 = ptr::null_mut();
            host_try(|eb| {
                sift_rs_compact_upsert(g.cast(), into.cast(), c.cast(), slot, &raw mut out_s, eb)
            })?;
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
    // SAFETY: mirrors C `agg_group_absorb_local` semantics verbatim.
    unsafe {
        let is = (*into).set;
        let fs = (*from).set;
        let old = mcxt_switch((*into).cx.cast());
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
                host_try(|eb| sift_rs_group_table_only(into, is, eb))?;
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
                        let mut ht: *const c_void = ptr::null();
                        host_try(|eb| sift_rs_group_spill_next(fs.cast(), &raw mut ht, eb))?;
                        if ht.is_null() {
                            break;
                        }
                        rec_absorb_table(into, is, from, fs, ht.cast())?;
                    }
                } else {
                    rec_absorb_table(into, is, from, fs, &raw const (*fs).ht)?;
                }
            }
            host_try(|eb| sift_rs_group_spill_if_over(into.cast(), eb))?;
            Ok(())
        })();
        mcxt_switch(old);
        res?;
        Ok(!(*into).spilled)
    }
}

unsafe fn sweep_band_group(w: *mut SiftAggSweep, b: u32) -> Result<*mut CSiftAggGroup, SiftError> {
    // SAFETY: `w` is a valid `SiftAggSweep` and `b < w.n`.
    unsafe {
        let slot = (*w).band.add(b as usize);
        if (*slot).is_null() {
            let cur = MemoryContextMemAllocated(((*w).cx).cast(), true) as u64;
            let used = cur.saturating_sub((*w).cx_base);
            let avail = (*w).hash_budget.saturating_sub(used);
            let floor = (*w).hash_budget.min(64 * 1024);
            let mut est_open = 1u32;
            let mut groups_est = 0u32;
            sift_rs_sweep_band_meta(
                (*w).rs,
                b,
                (*w).emit,
                (*(*w).spec).groups_est,
                &raw mut est_open,
                &raw mut groups_est,
            );
            (*w).band_spec.groups_est = groups_est;
            let bcx = c_try(|| {
                sift_mem_allocset_create(((*w).cx).cast(), c"sift agg sweep band".as_ptr())
            })?;
            *(*w).bcx.add(b as usize) = bcx.cast();
            let bgt = floor.max(avail / est_open.max(1) as u64);
            *slot = c_try(|| {
                sift_agg_group_new_within(&raw const (*w).band_spec, bcx.cast(), (*w).desc, bgt)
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
    // SAFETY: runs inside `pwt_pg_entry` so PG errors raise cleanly.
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
                (*w).rs,
                bs,
                v,
                (*w).bands_buf.as_mut_ptr(),
                (*w).masks_buf,
                (*w).counts_buf.as_mut_ptr(),
            );
            for i in 0..(n_seen as usize) {
                (*w).sub.n_raw = (*bs).n_raw;
                (*w).sub.n_active = (*w).counts_buf[i];
                (*w).sub.all_active = false;
                (*w).sub.has_sel = false;
                ptr::copy_nonoverlapping(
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

unsafe fn sweep_band_free(w: *mut SiftAggSweep, b: u32) -> Result<(), SiftError> {
    // SAFETY: `w` is valid and `w.band[b]` is non-null.
    unsafe {
        let g = *(*w).band.add(b as usize);
        let mut puts = 0u64;
        let mut bytes = 0u64;
        sift_agg_group_spill_stats(g.cast(), &raw mut puts, &raw mut bytes);
        (*w).spills += puts;
        c_try(|| {
            sift_agg_group_free(g);
            MemoryContextDelete((*(*w).bcx.add(b as usize)).cast());
        })?;
        *(*w).band.add(b as usize) = ptr::null_mut();
    }
    Ok(())
}

/// Begins a zone-ordered sweep (`sift_agg_sweep_begin`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_begin(
    spec: *const CSiftAggSpec,
    src: *const CSiftAggScanSrc,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    desc: *mut c_void,
    lead: *const CSiftAggSweepLead,
) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry` with zero live Drop across PG raises.
    unsafe {
        pwt_pg_entry(|| {
            let par = (*(*src).ops).par;
            if par.is_null() || (*par).zones.is_none() {
                return Ok(ptr::null_mut());
            }
            let cx =
                c_try(|| sift_mem_allocset_create(mcxt_cur().cast(), c"sift agg sweep".as_ptr()))?;
            let old = mcxt_switch(cx.cast());
            let res = (|| -> Result<*mut c_void, SiftError> {
                let w = mcxt_alloc_aligned(cx.cast(), size_of::<SiftAggSweep>(), 64, true)?
                    .cast::<SiftAggSweep>();
                (*w).spec = spec;
                (*w).lead = *lead;
                (*w).desc = desc;
                (*w).cx = cx.cast();
                (*w).par = par;
                (*w).out = -1;
                let begin_fn = (*par).begin.unwrap();
                let plan_fn = (*par).plan.unwrap();
                let zones_fn = (*par).zones.unwrap();
                let mb_fn = (*par).morsel_begin.unwrap();
                let end_fn = (*par).end.unwrap();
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
                        zones.cast(),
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
                Ok(w.cast())
            })();
            if res.is_err() {
                mcxt_switch(old);
            }
            res
        })
    }
}

/// Returns the next completed band group (`sift_agg_sweep_next`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_next(w_raw: *mut c_void) -> *mut CSiftAggGroup {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw.cast::<SiftAggSweep>();
            invariant_check(
                (*w).out < 0,
                "the band of a sweep is handed back before the next",
            )?;
            let morsel_fn = (*(*w).par).morsel.unwrap();
            loop {
                let mut read_cnt = 0u32;
                sift_rs_sweep_info((*w).rs, ptr::null_mut(), &raw mut read_cnt, ptr::null_mut());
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
                if !sift_rs_sweep_next_unit((*w).rs, &raw mut ref_idx, &raw mut g) {
                    return Ok(ptr::null_mut());
                }
                let old = mcxt_switch((*w).cx);
                let pref = par_ref_at(&(*w).plan, ref_idx);
                let mr = c_try(|| morsel_fn((*w).scan, ptr::null_mut(), pref, g, 1));
                mcxt_switch(old);
                mr?;
                sift_rs_sweep_advance_read((*w).rs);
            }
        })
    }
}

/// Hands back the active band group (`sift_agg_sweep_done`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_done(w_raw: *mut c_void, g: *mut CSiftAggGroup) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw.cast::<SiftAggSweep>();
            invariant_check(
                (*w).out >= 0 && *(*w).band.add((*w).out as usize) == g,
                "the band handed back is the one the sweep gave",
            )?;
            sweep_band_free(w, (*w).out as u32)?;
            (*w).out = -1;
            Ok(())
        });
    }
}

/// Returns total band spills (`sift_agg_sweep_spills`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_spills(w_raw: *const c_void) -> u64 {
    // SAFETY: `w_raw` is a valid `SiftAggSweep`.
    unsafe { (*w_raw.cast::<SiftAggSweep>()).spills }
}

/// Releases all remaining sweep resources (`sift_agg_sweep_end`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sweep_end(w_raw: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let w = w_raw.cast::<SiftAggSweep>();
            for b in 0..(*w).n {
                if !(*(*w).band.add(b as usize)).is_null() {
                    sweep_band_free(w, b)?;
                }
            }
            let end_fn = (*(*w).par).end.unwrap();
            let scan = (*w).scan;
            let own = (*w).own;
            let cx = (*w).cx;
            c_try(|| {
                end_fn(scan);
                sift_rs_owned_drop(own);
                MemoryContextDelete(cx.cast());
            })
        });
    }
}

/// Runs ordered-distinct sweep when eligible (`sift_agg_dist_sweep`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dist_sweep(
    g_io: *mut *mut CSiftAggGroup,
    gcx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    src: *const CSiftAggScanSrc,
    nsources: i32,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    desc: *mut c_void,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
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
                    (*spec).par_strategy as i32,
                    any_gen,
                )
            } else {
                -1
            };
            let mut lead = core::mem::zeroed::<CSiftAggSweepLead>();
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
            let w = sift_agg_sweep_begin(spec, src, snap, stats, desc, &raw const lead);
            if w.is_null() {
                return Ok(false);
            }
            let mut rows = 0.0f64;
            sift_rs_sweep_info(
                (*w.cast::<SiftAggSweep>()).rs,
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
                (*w.cast::<SiftAggSweep>()).rs,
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
                *g_io = sift_agg_group_new(spec, gcx.cast(), desc);
            })?;
            Ok(false)
        })
    }
}

/// EXPLAIN output for ordered-distinct sweep (`sift_agg_explain_dist_sweep`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_dist_sweep(
    stats: *const CSiftAggScanStats,
    es: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if (*stats).dist_stream_units == 0 || (fast(19, p_u64(es), 0, 0) & 2) == 0 {
                return Ok(());
            }
            let mut ln = core::mem::zeroed::<CExplainLine>();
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
