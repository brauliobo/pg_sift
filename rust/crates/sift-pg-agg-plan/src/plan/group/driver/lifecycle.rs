use super::batch::{pack_plan_set, presize_set_inner};
use super::exact_float;
use crate::c::sift_host_free;
use crate::guard::opt_slice;
use crate::hooks::{
    agg_gen_finish, agg_gen_free, agg_gen_new, group_bulk_free, group_call_may_overflow, group_compact_eligible,
    group_compact_free, group_dist_free, group_filter_free, group_filter_init, group_note_peak, group_sets_settle,
    group_spill_own as sift_rs_group_spill_own, sift_agg_spec_fold_set, sift_hbytes_init, sift_mem_end,
    sift_rs_group_dist_finish, sift_rs_group_mem_begin, sift_rs_group_mem_check, sift_rs_group_rows_drain,
    sift_rs_group_rows_free, sift_rs_group_rows_held_next, sift_rs_group_rows_hold, sift_rs_group_rows_replay,
    sift_rs_group_spill_all, sift_rs_group_spill_if_over, sift_rs_group_spill_next, sift_rs_group_spill_open,
    sift_tlht_destroy, sift_wide_batch_free,
};
use crate::pg::NodeOpt;
use crate::plan::consts::{SIFT_AMEM_DIST_ID, SIFT_AMEM_GROUP_ID};
use crate::plan::group::genkeys::{genkeys_free_res, genkeys_new_res, genkeys_presize_res, sift_agg_genkeys_spec};
use crate::plan::node::{ca, direct, pg_alloc_cx, pg_gucs};
use crate::plan::spill::ht::{gspill_iter_begin_res, gspill_iter_next_res, sift_gspill_free, sift_gspill_iter_end};
use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_agg_vexpr::group::{all_keys_mask, is_text_oid, merge_may_raise};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::sift_r3_mcxt_delete;
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_agg_abi::vector::{CSiftSaltedHT, CSiftTwoLevelHT};
use sift_pg_agg_exec::abi::vec::SIFT_HT_NO_EXT;
use sift_pg_agg_exec::common::budget_update;
use sift_pg_agg_exec::group::dist::sift_rs_group_dist_init;
use sift_pg_agg_exec::leaf::grp_compact::sift_rs_group_compact_next;
use sift_pg_agg_exec::leaf::grp_rec_out::{
    agg_datum, group_key_datums_rs, sift_rs_group_bulk_next, sift_rs_group_bulk_settle, sift_rs_group_tlht_next,
};
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{McxtRef, borrow::PgRef};
pub unsafe fn group_new_run<'pg>(
    spec: &'pg CSiftAggSpec,
    memory: McxtRef<'pg>,
    desc: NodeOpt<'_>,
    mut budget: u64,
    use_default_budget: bool,
) -> Result<PgRef<'pg, CSiftAggGroup>, SiftError> {
    unsafe {
        let cx = memory.as_ptr();
        if use_default_budget {
            budget = pg_gucs()?.value2;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let g = pg_alloc_cx(memory, size_of::<CSiftAggGroup>(), align_of::<CSiftAggGroup>(), true)?
            .into_raw()
            .cast::<CSiftAggGroup>();
        let gk = genkeys_new_res(memory, spec, false)?.as_ptr();
        let grp = &mut *g;
        grp.gkeys = gk.cast();
        grp.spec = if gk.is_null() { spec } else { sift_agg_genkeys_spec(&*gk) };
        grp.cx = cx;
        grp.desc = desc.as_ptr().cast();
        grp.budget = budget;
        direct::budget_reset(&mut grp.local_budget, budget);
        grp.exec_budget = &raw mut grp.local_budget;
        grp.tx.cx = cx;
        grp.dist_off = SIFT_HT_NO_EXT;
        sift_rs_group_dist_init(grp)?;
        c_try(|| {
            group_filter_init(grp);
            grp.kbuf = sift_hbytes_init(&*cx);
        })?;
        let original = &*spec;
        let grp = &mut *g;
        let bytes = original.calls.len().max(1) * size_of::<u32>();
        grp.off = pg_alloc_cx(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), bytes, 4, false)?.into_raw().cast();
        let nsets = original.sets.count().max(1);
        let bytes = nsets as usize * size_of::<CAggSet>();
        grp.own_sets(
            pg_alloc_cx(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), bytes, align_of::<CAggSet>(), true)?
                .into_raw()
                .cast(),
            nsets,
        );
        let sp = &*grp.spec;
        let naggs = sp.calls.len();
        for (j, off) in sift_pg_base::guard::opt_slice_mut(grp.off, naggs).iter_mut().enumerate() {
            *off = (j * size_of::<Acc>()) as u32;
        }
        grp.stride = (naggs.max(1) * size_of::<Acc>()) as u32;
        grp.fold = sift_agg_spec_fold_set(sp);
        for (j, call) in sp.calls[..naggs].iter().enumerate() {
            grp.may_overflow |= group_call_may_overflow(sp.calls.as_ptr().add(j).cast());
            grp.merge_raises |= merge_may_raise(call.kind, call.arg.typid, exact_float());
        }
        let all = all_keys_mask(sp.keys.count());
        for s in 0..(grp.nsets().max(0) as usize) {
            let set_ptr = grp.set_ptr(s);
            let st = &mut *set_ptr;
            let mask = if sp.sets.count() == 0 { all } else { sp.sets[s] };
            st.owner = g;
            st.mask = mask;
            for i in 0..sp.keys.len() {
                if ((mask >> i) & 1) != 0 {
                    st.kidx[st.nk as usize] = i as i32;
                    st.nk += 1;
                }
            }
            st.packed = pack_plan_set(sp, st);
            st.wide = !st.packed && (st.nk > 1 || (st.nk == 1 && is_text_oid(sp.keys[st.kidx[0] as usize].typid)));
            st.plain_row = !sp.constant_groups;
            ca::shape(&*g.cast(), &*set_ptr.cast())?;
            let st = &mut *set_ptr;
            if sp.sets.count() == 0 && grp.ndist() == 0 && st.nk > 0 {
                st.ht.set_lock_at(sp.lock_k);
            }
        }
        if original.calls.iter().any(|call| matches!(call.kind, 16 | 17)) {
            (*g).r#gen = agg_gen_new(original, &*cx, (*g).budget)?;
        }
        if !gk.is_null() {
            let rem = budget.saturating_sub((*g).dist_budget);
            genkeys_presize_res(&mut *gk, u64::from(sp.groups_est), rem);
        }
        sift_rs_group_spill_own(&mut *g);
        sift_rs_group_mem_begin(&mut *g)?;
        let grp = &*g;
        for s in 0..(grp.nsets().max(0) as usize) {
            let set_ptr = grp.set_ptr(s);
            if !group_compact_eligible(grp, &*set_ptr) {
                presize_set_inner(grp, &mut *set_ptr)?;
            }
        }
        sift_pg_base::pg::planner::live(g)
    }
}
pub unsafe fn group_finish_run(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*g).cx);
        sift_rs_group_rows_drain(&mut *g)?;
        host_result!(sift_rs_group_dist_finish(&mut *g))?;
        host_result!(sift_rs_group_bulk_settle(&mut *g))?;
        c_try(|| group_sets_settle(&mut *g))?;
        sift_rs_group_spill_if_over(&mut *g)?;
        sift_rs_group_mem_check(&mut *g, true)?;
        if !(*g).r#gen.is_null() {
            agg_gen_finish(&mut *(*g).r#gen, &mut *g)?;
            sift_rs_group_mem_check(&mut *g, true)?;
        }
        let grp = &mut *g;
        grp.cur = 0;
        for st in grp.sets_mut() {
            st.emit_at = 0;
            st.tlht_bucket = 0;
            st.emitted = false;
        }
        if grp.spilled {
            sift_rs_group_spill_all(&mut *g)?;
        }
        let grp = &*g;
        if grp.may_overflow {
            let _ = held_any(grp, true)?;
        }
        if grp.spill_overflow || grp.merge_raises {
            for s in 0..(grp.nsets().max(0) as usize) {
                let sp = grp.sets()[s].spill;
                if sp.is_null() {
                    continue;
                }
                let mut it = gspill_iter_begin_res(&mut *sp.cast(), grp.budget / 4 * 3, false)?;
                while let Some(ht) = gspill_iter_next_res(it.as_mut())? {
                    ca::overflow(true, false, &*ptr::from_ref(grp).cast(), Some(&*grp.set_ptr(s).cast()), Some(ht))?;
                }
                sift_gspill_iter_end(it.as_ptr().cast());
            }
        }
        group_note_peak(&mut *g);
        if (*g).spilled {
            sift_rs_group_spill_open(&mut *g)?;
        }
        Ok(())
    }
}
pub fn group_may_overflow_run(g: Option<&CSiftAggGroup>) -> Result<bool, SiftError> {
    let Some(grp) = g else {
        return Ok(false);
    };
    if grp.merge_raises {
        return Ok(true);
    }
    if !grp.may_overflow {
        return Ok(false);
    }
    if grp.spill_overflow {
        return Ok(true);
    }
    held_any(grp, false)
}
fn held_any(gr: &CSiftAggGroup, raise: bool) -> Result<bool, SiftError> {
    let g = unsafe { &*ptr::from_ref(gr).cast() };
    for s in 0..(gr.nsets().max(0) as usize) {
        if ca::overflow(raise, false, g, Some(unsafe { &*gr.set_ptr(s).cast() }), None)? {
            return Ok(true);
        }
    }
    ca::overflow(raise, true, g, None, None)
}
#[inline]
pub(crate) unsafe fn tables_next_inner(
    g: &mut CSiftAggGroup,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        let grp = &mut *g;
        let spec = &*grp.spec;
        let nkeys = spec.keys.len();
        let naggs = spec.calls.len();
        loop {
            while grp.cur < grp.nsets() {
                let set_ptr = grp.set_ptr(grp.cur as usize);
                let st = &mut *set_ptr;
                let nulls = &mut isnull[..nkeys];
                let keys = &mut values[..nkeys];
                nulls.fill(true);
                keys.fill(0);
                let mask = st.mask;
                let states = if st.is_compact() {
                    sift_rs_group_compact_next(grp, st, keys, nulls)?
                } else if !st.tlht.is_null() {
                    sift_rs_group_tlht_next(grp, st, keys, nulls)?
                } else if st.nk == 0 {
                    if st.emitted || !st.plain_row {
                        None
                    } else {
                        st.emitted = true;
                        Some(opt_slice(st.plain, naggs))
                    }
                } else {
                    let mut ht_ptr: *const CSiftSaltedHT = if !st.it.is_null() { st.out } else { &st.ht };
                    loop {
                        if !ht_ptr.is_null() {
                            st.emit_at = u64::from((*ht_ptr).next_occupied(st.emit_at as u32));
                            if st.emit_at < u64::from((*ht_ptr).capacity()) {
                                break;
                            }
                        }
                        if st.it.is_null() {
                            ht_ptr = ptr::null();
                            break;
                        }
                        sift_rs_group_spill_next(st)?;
                        ht_ptr = st.out;
                        if ht_ptr.is_null() {
                            break;
                        }
                    }
                    let Some((ht, slot)) = ht_ptr.as_ref().and_then(|ht| Some((ht, ht.slot(st.emit_at as u32)?)))
                    else {
                        grp.cur += 1;
                        continue;
                    };
                    {
                        st.emit_at += 1;
                        group_key_datums_rs(grp, st, slot, keys, nulls, u32::MAX)?;
                        let states: *const Acc = ht.state(slot).as_ptr().cast();
                        Some(opt_slice(states, naggs))
                    }
                };
                let Some(states) = states else {
                    grp.cur += 1;
                    continue;
                };
                for (j, (call, state)) in spec.calls.iter().zip(states).enumerate() {
                    let (datum, null) = agg_datum(grp, call, state, mask)?;
                    values[nkeys + j] = datum as u64;
                    isnull[nkeys + j] = null;
                }
                return Ok(true);
            }
            if !sift_rs_group_rows_replay(grp)? {
                return Ok(false);
            }
        }
    }
}
pub unsafe fn group_next_run(
    g: &mut CSiftAggGroup,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        if !g.bulk.is_null() {
            const {
                assert!(size_of::<usize>() == size_of::<u64>() && align_of::<usize>() == align_of::<u64>());
            }
            let (_, datums, _) = values.align_to_mut::<usize>();
            return sift_rs_group_bulk_next(g, datums, isnull);
        }
        if sift_rs_group_rows_hold(g, values.as_mut_ptr().cast(), isnull.as_mut_ptr())? {
            sift_rs_group_rows_held_next(g, values.as_mut_ptr().cast(), isnull.as_mut_ptr())
        } else {
            tables_next_inner(g, values, isnull)
        }
    }
}
pub unsafe fn group_free_run(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        sift_rs_group_rows_free(&mut *g)?;
        let grp = &*g;
        for s in 0..(grp.nsets().max(0) as usize) {
            group_compact_free(&mut *grp.set_ptr(s));
        }
        let grp = &mut *g;
        group_dist_free(grp);
        group_filter_free(grp);
        group_bulk_free(grp);
        if !grp.wb.buf.is_null() {
            sift_wide_batch_free(&mut grp.wb);
        }
        for st in grp.sets_mut() {
            if !st.tlht.is_null() {
                sift_tlht_destroy(st.tlht.cast::<CSiftTwoLevelHT>());
                sift_host_free(st.tlht);
                st.tlht = ptr::null_mut();
            }
        }
        if !grp.tx.chunks.is_null() {
            sift_r3_mcxt_delete(grp.tx.chunks);
        }
        if !grp.r#gen.is_null() {
            agg_gen_free(&mut *grp.r#gen)?;
        }
        let grp = &mut *g;
        for set in grp.sets() {
            if !set.spill.is_null() {
                if !set.it.is_null() {
                    sift_gspill_iter_end(set.it.cast());
                }
                sift_gspill_free(set.spill.cast());
            }
        }
        if !grp.gkeys.is_null() {
            genkeys_free_res(&mut *grp.gkeys.cast());
        }
        budget_update(grp.exec_budget.cast(), SIFT_AMEM_GROUP_ID as usize, &mut grp.tracked_group, 0);
        budget_update(grp.exec_budget.cast(), SIFT_AMEM_DIST_ID as usize, &mut grp.tracked_dist, 0);
        sift_mem_end((&raw mut grp.mt).cast());
        Ok(())
    }
}
