use crate::abi::pg_leaves::void_ptr;
use crate::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel, CSiftSaltedHT, SVEC_F64};
use crate::common::{vec_int_at, vec_is_valid};
use crate::consts::{AGG_KEYS_ALL, SAGG_AVG, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::compact::{CompactGroups, sift_rs_group_compact_batch};
use crate::group::compact_emit::{compact_key, compact_states, compact_text, compact_upsert, group_compact_free};
use crate::group::dist_dict::sift_rs_group_dist_dict_filter;
use crate::group::gid_compact::sift_rs_group_compact_gid_fold;
use crate::group::gid_fold::{CCompactFoldFallback, CSliceFoldFallback, sift_rs_group_gid_fold_slice};
use crate::group::rec::CSiftAggStrIn;
use crate::group::sets::{sift_rs_group_sets_parent, sift_rs_group_sets_plan, sift_rs_group_sets_pos};
use crate::group::summary::sift_agg_group_bytes;
use crate::group::table_mem::TableBuf;
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::leaf::dist_rows::sift_r3_dist_row_to_dist_pg;
use crate::leaf::first_cells::{group_row_takes_c, sift_r3_agg_set_ext};
use crate::leaf::grp_rec_out::{int_datum, text_datum};
use crate::leaf::spill_stream::sift_r3_sp_arena_limit;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;
use crate::spill::group::{group_slot_keys, group_slot_of};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::pg::INT8OID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_LEN;
pub unsafe fn group_dist_dict_rows_rs(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut miss_rows = [0u16; VEC_LEN];
        let mut miss_slots = [ptr::null_mut::<CSiftAggSlot64>(); VEC_LEN];
        let n_miss = sift_rs_group_dist_dict_filter(
            core::ptr::from_mut(g).cast(),
            g.set_ptr(set.ordinal() as usize).cast(),
            j,
            argvec,
            n,
            miss_rows.as_mut_ptr(),
            miss_slots.as_mut_ptr(),
        )?;
        for i in 0..n_miss as usize {
            (sift_r3_dist_row_to_dist_pg(g, set, j, argvec, miss_rows[i], miss_slots[i]))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sets_fold_spill_rs(g: &mut CSiftAggGroup, set: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        if set.get(g).nk == 0 {
            return Ok(());
        }
        crate::spill::group_ops::native_group_spill_set(g, set)?;
        let spill = set.get(g).spill;
        if !spill.is_null() {
            return crate::leaf::direct::try_pg(|| {
                crate::host::sift_gspill_flush(spill.cast());
            });
        }
        Ok(())
    }
}
pub(crate) unsafe fn sets_fold_into_rs(
    g: &mut CSiftAggGroup,
    from: &CAggSet,
    ht: *const CSiftSaltedHT,
    target: SetIndex,
    limit: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let to = g.set_ptr(target.ordinal() as usize);
        let arena_mark = g.tx.cap;
        let naggs = (&*g.spec).calls.len();
        let aggs = &(&*g.spec).calls[..naggs];
        if from.nk == 0 {
            let (dsts, srcs) = (opt_slice_mut((*to).plain, naggs), opt_slice(from.plain, naggs));
            for j in 0..naggs {
                host_result!(sift_rs_group_merge_acc(g, &aggs[j], &mut dsts[j], &srcs[j]))?;
            }
            return Ok(());
        }
        let mut pos = [0i32; SIFT_AGG_MAX_KEYS];
        sift_rs_group_sets_pos(from, &*to, &mut pos[..(*to).nk.max(0) as usize]);
        let h = &*ht;
        let to_nk = (*to).nk;
        let mut n = 0u32;
        for s in h.groups() {
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn { p: ptr::null(), len: 0 }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            group_slot_keys(g, from, s, key.as_mut_ptr(), str_in.as_mut_ptr().cast(), &mut nulls);
            let mut to_nulls = 0u64;
            for (k, &pk) in pos[..to_nk as usize].iter().enumerate() {
                to_nulls |= ((nulls >> (pk as u32)) & 1) << k;
            }
            let src_ptr: *const Acc = (*ht).state_ptr(s).cast();
            let srcs = opt_slice(src_ptr, naggs);
            let dst_ptr = if to_nk == 0 {
                (*to).plain
            } else {
                let (layout, ht) = crate::spill::group::SetKeys::split(&mut *to);
                let slot = group_slot_of(g, layout, ht, key.as_ptr(), str_in.as_ptr().cast(), to_nulls)?;
                (*to).ht.state_ptr(slot).cast::<Acc>()
            };
            let dsts = opt_slice_mut(dst_ptr, naggs);
            for j in 0..naggs {
                sift_pg_base::host_result!(sift_rs_group_merge_acc(g, &aggs[j], &mut dsts[j], &srcs[j]))?;
            }
            n = n.wrapping_add(1);
            if (n & 31) == 0 {
                crate::abi::pg_leaves::check_interrupts()?;
                if to_nk > 0 && (*to).ht.bytes() + (g.tx.cap - g.tx.cap.min(arena_mark)) > limit {
                    sets_fold_spill_rs(g, target)?;
                }
            }
        }
        Ok(())
    }
}
fn in_group_context(
    cx: *mut sift_abi::HostMemCtx,
    run: impl FnOnce() -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let result = run();
        drop(_old_mcxt);
        result
    }
}
pub(crate) unsafe fn group_sets_settle_rs(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    use super::direct::try_pg;
    unsafe {
        if !g.fold_owed {
            return Ok(());
        }
        g.fold_owed = false;
        in_group_context(g.cx, || {
            let fold = g.fold as usize;
            let fine = g.set_ptr(fold);
            let nsets = g.nsets() as usize;
            let mut limit = u64::MAX;
            if !sift_rs_group_sets_plan(g, &mut limit) {
                let mut done = vec![false; nsets];
                done[fold] = true;
                for nk in (0..=(*fine).nk).rev() {
                    for t in 0..nsets {
                        if done[t] || g.sets()[t].nk != nk {
                            continue;
                        }
                        let parent = sift_rs_group_sets_parent(g, t as i32, &done[..nsets]);
                        if parent < 0 {
                            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                                msg: "grouping set has no summed parent set".into(),
                            }));
                        }
                        let from = g.set_ptr(parent as usize);
                        sets_fold_into_rs(g, &*from, &raw const (*from).ht, SetIndex::at(t as u32), u64::MAX)?;
                        done[t] = true;
                    }
                }
                return Ok(());
            }
            crate::spill::group_ops::native_group_spill_set(g, SetIndex::at(fold as u32))?;
            let budget = (g.budget - g.dist_budget) / 4 * 3;
            let it = try_pg(|| crate::host::sift_gspill_iter_begin((*fine).spill.cast(), budget, false))?;
            let result = (|| {
                loop {
                    let ht = try_pg(|| crate::host::sift_gspill_iter_next(it))?;
                    if ht.is_null() {
                        return Ok(());
                    }
                    for t in 0..nsets {
                        if t == fold {
                            continue;
                        }
                        host_result!(crate::c::sift_host_check_interrupts())?;
                        sets_fold_into_rs(g, &*fine, ht, SetIndex::at(t as u32), limit)?;
                        if g.own_recs {
                            sets_fold_spill_rs(g, SetIndex::at(t as u32))?;
                        }
                    }
                }
            })();
            result.and(try_pg(|| crate::host::sift_gspill_iter_end(it)))
        })
    }
}
pub(crate) unsafe fn group_sets_unfold_rs(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_sets_settle_rs(g)?;
        g.fold_off = true;
    }
    Ok(())
}
pub unsafe fn group_compact_flush_rs(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    spill: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_compact_flush(g, set, spill) }
}
pub(crate) unsafe fn native_group_compact_flush(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    spill: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = g.set_ptr(set.ordinal() as usize);
        if !(*set).is_compact() {
            return Ok(());
        }
        let spill_at = ((g.budget - g.dist_budget) / 4).min(sift_r3_sp_arena_limit());
        in_group_context(g.cx, || {
            let Some(c) = (*set).compact() else { return Ok(()) };
            let cap = if spill {
                let denom = u64::from(g.stride) + size_of::<CSiftAggSlot64>() as u64 + 1;
                (c.table.len() as u64).min((spill_at / denom).max(1024)) as u32
            } else {
                (c.table.len() as u64).min(u64::from(u32::MAX)) as u32
            };
            crate::hash::table::reserve(&mut (*set).ht, cap)?;
            let calls = &*(*g.spec).calls;
            for slot in c.table.groups() {
                let ht_slot = compact_upsert(g, set, c, slot)?;
                compact_states(c, calls, slot, opt_slice_mut((*set).ht.state_ptr(ht_slot).cast(), calls.len()));
                if spill && sift_agg_group_bytes(g) >= spill_at {
                    crate::spill::group_ops::native_group_spill_sets(g)?;
                }
            }
            let st = crate::spill::group_ops::sift_rs_group_mem_check(g, true);
            group_compact_free(set.cast());
            (*set).cmp_off = true;
            st
        })
    }
}
unsafe fn compact_state_fold_rs(
    g: &mut CSiftAggGroup,
    a: *const CSiftAggCall,
    state: *mut u64,
    v: *const CSiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (a_r, v_r) = (&*a, &*v);
        if v_r.ty() == SVEC_F64 && (a_r.kind == SAGG_SUM || a_r.kind == SAGG_AVG) {
            return host_result!(sift_rs_group_fold_row(g, a, state.cast(), v, ptr::null(), r));
        }
        if vec_is_valid(v_r, usize::from(r)) {
            if a_r.kind == SAGG_SUM || a_r.kind == SAGG_AVG {
                let x = vec_int_at(v_r, usize::from(r));
                if a_r.arg.typid == INT8OID {
                    let s = ((i128::from(*state.add(2) as i64)) << 64) | i128::from(*state.add(1));
                    let sum = s.wrapping_add(i128::from(x));
                    *state.add(1) = sum as u64;
                    *state.add(2) = (sum >> 64) as u64;
                } else {
                    *state.add(1) = (*state.add(1)).wrapping_add(x as u64);
                }
            } else if a_r.kind == SAGG_MIN || a_r.kind == SAGG_MAX {
                return fold_two_word_acc(g, a, state, v, r);
            }
            *state = (*state).wrapping_add(1);
        }
        Ok(())
    }
}
unsafe fn fold_two_word_acc(
    g: &mut CSiftAggGroup,
    a: *const CSiftAggCall,
    st_p: *mut u64,
    v: *const CSiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut acc = Acc { n: *st_p as i64, v0: *st_p.add(1), v1: 0, aux: 0 };
        host_result!(sift_rs_group_fold_row(g, a, &raw mut acc, v, ptr::null(), r))?;
        *st_p = acc.n as u64;
        *st_p.add(1) = acc.v0;
        Ok(())
    }
}
unsafe fn compact_gid_fold_rs(
    c: &mut CompactGroups,
    g: &mut CSiftAggGroup,
    slots: &[usize],
    argvec: *const *mut CSiftVec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut gid_by_row = [0u32; VEC_LEN];
        let mut uniq = [0; VEC_LEN];
        let n = slots.len();
        let naggs = (&*g.spec).calls.len().max(1);
        let mut fb = vec![CCompactFoldFallback { agg_idx: 0, wo: 0, is_f64_sum: false, all_valid: false }; naggs];
        let n_fb = sift_rs_group_compact_gid_fold(c, g, slots, argvec, &mut gid_by_row, &mut uniq, &mut fb)?;
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*g.spec).calls.as_ptr().add(j);
            let v = *argvec.add(j);
            for k in 0..n {
                let r = g.sel[k];
                if !item.all_valid && !vec_is_valid(&*v, usize::from(r)) {
                    continue;
                }
                let st_p = (&raw mut (&mut c.table.words_mut())
                    [uniq[gid_by_row[usize::from(r)] as usize] + item.wo as usize])
                    .cast::<u64>();
                if item.is_f64_sum {
                    crate::guard::call_host(|__eb| sift_rs_group_fold_row(g, a, st_p.cast(), v, ptr::null(), r, __eb))?;
                } else {
                    fold_two_word_acc(g, a, st_p, v, r)?;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn group_compact_key_datums_rs(
    g: &CSiftAggGroup,
    set: &CAggSet,
    slot: usize,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set_r = set;
        let Some(c) = set_r.compact() else { return Ok(()) };
        let keys = &*(*g.spec).keys;
        for (i, &ki) in set_r.kidx[..set_r.nk as usize].iter().enumerate() {
            let k = ki as usize;
            if ((want >> k) & 1) == 0 {
                continue;
            }
            let key = compact_key(c, slot, i);
            *isnull.add(k) = key.is_none();
            *values.add(k) = match key {
                None => 0,
                Some(id) if c.text_key == Some(i) => {
                    let text = compact_text(c, slot, id);
                    text_datum(text.as_ptr(), text.len() as u32)?
                }
                Some(value) => int_datum(keys[k].typid, value)?,
            };
        }
        crate::leaf::resolve_genkeys_if_any(g.gkeys, values, isnull, want)
    }
}
pub(crate) unsafe fn sift_rs_group_compact_flush(
    g: &mut CSiftAggGroup,
    set: SetIndex,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_compact_flush(g, set, false) }
}
pub unsafe fn sift_rs_group_compact_batch_run(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let index = set;
        let set = g.set_ptr(index.ordinal() as usize);
        let mut slots = [0; VEC_LEN];
        let (n, action) = sift_rs_group_compact_batch(g, set, bs, keyvec, &mut slots)?;
        match action {
            0 => Ok(false),
            1 => Ok(true),
            2 | 3 => {
                group_compact_flush_rs(g, index, action == 3)?;
                Ok(false)
            }
            4 => {
                let Some(c) = (*set).compact_mut() else { return Ok(false) };
                compact_gid_fold_rs(c, g, &slots[..usize::from(n)], argvec)?;
                Ok(true)
            }
            _ => {
                let Some(c) = (*set).compact_mut() else { return Ok(false) };
                for (k, &slot) in slots[..usize::from(n)].iter().enumerate() {
                    let r = g.sel[k];
                    for (j, &at) in c.state_at.iter().enumerate() {
                        let Ok(at) = usize::try_from(at) else { continue };
                        let state = &raw mut c.table.words_mut()[slot + at];
                        compact_state_fold_rs(g, (*g.spec).calls.as_ptr().add(j), state, *argvec.add(j), r)?;
                    }
                }
                Ok(true)
            }
        }
    }
}
pub unsafe fn sift_rs_group_gid_fold_slice_run(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let naggs = (&*g.spec).calls.len().max(1);
        let mut fb = vec![CSliceFoldFallback { agg_idx: 0, kind: 0, fc: 0, vbits: ptr::null() }; naggs];
        let n_fb = sift_rs_group_gid_fold_slice(g, set, n, argvec, &mut fb)?;
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*g.spec).calls.as_ptr().add(j);
            let v = *argvec.add(j);
            let off = *g.off.add(j) as usize;
            if item.kind == 1 {
                for k in 0..n as usize {
                    let r = g.sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_r3_agg_set_ext(set, g.slots[k]).add(off);
                        super::direct::try_pg(|| {
                            crate::generic::exports::agg_gen_fold(
                                g.r#gen,
                                (j as i64) as core::ffi::c_int,
                                acc.cast::<c_void>(),
                                argvec.cast(),
                                u64::from(r) as u16,
                            );
                        })?;
                    }
                }
            } else {
                let v2 = *argvec.add((&*g.spec).calls.len() + j);
                for k in 0..n as usize {
                    let r = g.sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_r3_agg_set_ext(set, g.slots[k]).add(off);
                        crate::guard::call_host(|__eb| sift_rs_group_fold_row(g, a, acc.cast(), v, v2, r, __eb))?;
                    }
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_group_compact_any(
    g: &CSiftAggGroup,
    set: &CAggSet,
    fn_cb: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (c, calls) = ((*set).compact(), &*(*g.spec).calls);
        let mut acc = vec![Acc::default(); calls.len().max(1)];
        let mut found = false;
        for (c, slot) in c.iter().flat_map(|c| c.table.groups().map(move |slot| (*c, slot))) {
            compact_states(c, calls, slot, &mut acc);
            let mut result_u2 = 0u64;
            super::direct::try_pg(|| {
                let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr(fn_cb.cast_const().cast());
                result_u2 = u64::from(f(void_ptr(g), u64::from((*set).mask) as u32, acc.as_mut_ptr().cast::<c_void>()));
            })?;
            found = result_u2 != 0;
            if found {
                break;
            }
        }
        *found_out = found;
        Ok(())
    }
}
pub unsafe fn sift_rs_group_compact_next(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    values: *mut u64,
    isnull: *mut bool,
    acc_out: *mut *const Acc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                *acc_out = ptr::null();
                let emit_at = set.emit_at as usize;
                let Some(c) = set.compact_mut() else { return Ok(()) };
                let Some(slot) = c.table.next_group(emit_at) else {
                    return Ok(());
                };
                let next = (slot + c.table.layout.sw) as u64;
                let calls = &*(*g.spec).calls;
                if c.emitted.is_empty() && !c.emitted.reset(calls.len().max(1), Acc::default()) {
                    return Err(sift_host::SiftError::oom("out of memory for the states of a group", ""));
                }
                let mut emitted = core::mem::replace(&mut c.emitted, TableBuf::new_zeroed());
                compact_states(c, calls, slot, &mut emitted);
                c.emitted = emitted;
                *acc_out = c.emitted.as_ptr();
                set.emit_at = next;
                group_compact_key_datums_rs(g, set, slot, values, isnull, AGG_KEYS_ALL)?;
                Ok(())
            })(),
            err,
        )
    }
}
