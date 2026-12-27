//! Rust orchestration replacing the multi-line C loops from
//! `agg_exec_host_grp1.c`, `agg_exec_host_grp2.c`, and `agg_exec_host_grp3.c`:
//! `group_dist_dict_rows`, `group_sets_{settle,unfold}`, `group_compact_*`,
//! `group_gid_fold_slice`, `group_bulk_*`, `sift_agg_group_fold_rec`,
//! `sift_agg_group_absorb`, `group_key_datums`, `group_agg_datum`,
//! `group_raise_overflow`, `group_ht_any`, `group_tlht_next`, and `group_ext_datum`.

use crate::common::ht_next_occupied;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INT8OID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;

use crate::abi::agg::CAggAcc;
use crate::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::abi::vec::{CSiftBatchSel, SVEC_F64};
use crate::common::{alloc_pg_bytes, ht_bytes, vec_int_at, vec_is_valid};
use crate::consts::{SAGG_AVG, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cmp::CSiftCompact;
use crate::group::compact::sift_rs_group_compact_batch;
use crate::group::compact_emit::{
    compact_upsert, group_compact_acc, group_compact_free, sift_rs_compact_next_slot,
    sift_rs_compact_slot_key, sift_rs_compact_slot_text,
};
use crate::group::dist_dict::sift_rs_group_dist_dict_filter;
use crate::group::dist_tiered::sift_ht_ext_ptr;
use crate::group::gid_compact::sift_rs_group_compact_gid_fold;
use crate::group::gid_fold::{
    CCompactFoldFallback, CSliceFoldFallback, sift_rs_group_gid_fold_slice,
};
use crate::group::rec::CSiftAggStrIn;
use crate::group::sets::{
    sift_rs_group_sets_parent, sift_rs_group_sets_plan, sift_rs_group_sets_pos,
};
use crate::group::summary::sift_agg_group_bytes;
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use crate::spill::group::{group_slot_keys, group_slot_of};

use crate::leaf::dist_rows::sift_r3_dist_row_to_dist_pg;
use crate::leaf::first_cells::{group_row_takes_c, sift_r3_agg_set_ext};
use crate::leaf::grp_rec_out::{int_datum, text_datum};
use crate::leaf::spill_stream::sift_r3_sp_arena_limit;

use crate::consts::AGG_KEYS_ALL;

// ---- 1. `group_dist_dict_rows` ----

pub unsafe fn group_dist_dict_rows_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut miss_rows = [0u16; VEC_LEN];
    let mut miss_slots = [ptr::null_mut::<CSiftAggSlot64>(); VEC_LEN];
    let mut n_miss = 0u16;
    crate::try_status!(unsafe {
        sift_rs_group_dist_dict_filter(
            g.cast(),
            set.cast(),
            j,
            argvec,
            n,
            miss_rows.as_mut_ptr(),
            miss_slots.as_mut_ptr(),
            &mut n_miss,
            err,
        )
    });
    for i in 0..n_miss as usize {
        crate::try_status!(unsafe {
            sift_r3_dist_row_to_dist_pg(g, set, j, argvec, miss_rows[i], miss_slots[i], err)
        });
    }
    SiftStatus::Ok
}

// ---- 2. `group_sets_settle` & `group_sets_unfold` ----

pub(crate) unsafe fn sets_fold_spill_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*set).nk == 0 {
            return Ok(());
        }
        crate::spill::group_ops::native_group_spill_set(g.cast(), set.cast())?;
        if !(*set).spill.is_null() {
            return crate::leaf::direct::try_pg(|| {
                crate::host::sift_gspill_flush((*set).spill);
            });
        }
        Ok(())
    }
}

pub(crate) unsafe fn sets_fold_into_rs(
    g: *mut CSiftAggGroup,
    from: *const CAggSet,
    ht: *const CSiftSaltedHT,
    to: *mut CAggSet,
    limit: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let arena_mark = (*g).tx.cap;
        let naggs = (*(*g).spec).naggs as usize;
        if (*from).nk == 0 {
            for j in 0..naggs {
                crate::guard::host_try(|err| {
                    sift_rs_group_merge_acc(
                        g,
                        (*(*g).spec).agg.add(j),
                        (*to).plain.add(j),
                        (*from).plain.add(j),
                        err,
                    )
                })?;
            }
            return Ok(());
        }
        let mut pos = [0i32; SIFT_AGG_MAX_KEYS];
        sift_rs_group_sets_pos(from.cast(), to.cast(), pos.as_mut_ptr());
        let h = &*ht;
        let mut i = ht_next_occupied(h, 0);
        let mut n = 0u32;
        while i < h.capacity {
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn {
                p: ptr::null(),
                len: 0,
            }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            let s = h.slots.add(i as usize);
            group_slot_keys(
                g.cast(),
                from.cast(),
                ht.cast(),
                s.cast(),
                key.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &mut nulls,
            );
            let mut to_nulls = 0u64;
            for k in 0..(*to).nk as usize {
                to_nulls |= ((nulls >> (pos[k] as u32)) & 1) << k;
            }
            let src = sift_ht_ext_ptr(ht, s).cast::<CAggAcc>();
            let dst = if (*to).nk == 0 {
                (*to).plain
            } else {
                let slot = group_slot_of(
                    g,
                    to,
                    &raw mut (*to).ht,
                    key.as_ptr(),
                    str_in.as_ptr().cast(),
                    to_nulls,
                )?;
                sift_ht_ext_ptr(&(*to).ht, slot).cast::<CAggAcc>()
            };
            for j in 0..naggs {
                crate::guard::host_try(|err| {
                    sift_rs_group_merge_acc(g, (*(*g).spec).agg.add(j), dst.add(j), src.add(j), err)
                })?;
            }
            n = n.wrapping_add(1);
            if (n & 31) == 0 {
                crate::abi::pg_leaves::check_interrupts()?;
                if (*to).nk > 0
                    && ht_bytes(&(*to).ht) + ((*g).tx.cap - (*g).tx.cap.min(arena_mark)) > limit
                {
                    sets_fold_spill_rs(g, to)?;
                }
            }
            i = ht_next_occupied(h, i + 1);
        }
        Ok(())
    }
}

unsafe fn in_group_context(
    g: *mut CSiftAggGroup,
    run: impl FnOnce() -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let old = sift_r3_mcxt_switch((*g).cx);
        let result = run();
        sift_r3_mcxt_switch(old);
        result
    }
}

pub(crate) unsafe fn group_sets_settle_rs(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    use super::direct::try_pg;
    unsafe {
        if !(*g).fold_owed {
            return Ok(());
        }
        (*g).fold_owed = false;
        in_group_context(g, || {
            let fine = (*g).set.add((*g).fold as usize);
            let nsets = (*g).nsets as usize;
            let mut limit = u64::MAX;
            if !sift_rs_group_sets_plan(g.cast(), &mut limit) {
                let mut done = vec![false; nsets];
                done[(*g).fold as usize] = true;
                for nk in (0..=(*fine).nk).rev() {
                    for t in 0..nsets {
                        let to = (*g).set.add(t);
                        if done[t] || (*to).nk != nk {
                            continue;
                        }
                        let parent = sift_rs_group_sets_parent(g.cast(), t as i32, done.as_ptr());
                        if parent < 0 {
                            return Err(sift_host::SiftError::Invariant {
                                msg: "grouping set has no summed parent set".into(),
                            });
                        }
                        let from = (*g).set.add(parent as usize);
                        sets_fold_into_rs(g, from, &(*from).ht, to, u64::MAX)?;
                        done[t] = true;
                    }
                }
                return Ok(());
            }
            crate::spill::group_ops::native_group_spill_set(g.cast(), fine.cast())?;
            let budget = ((*g).budget - (*g).dist_budget) / 4 * 3;
            let it = try_pg(|| crate::host::sift_gspill_iter_begin((*fine).spill, budget, false))?;
            let result = (|| {
                loop {
                    let ht = try_pg(|| crate::host::sift_gspill_iter_next(it))?;
                    if ht.is_null() {
                        return Ok(());
                    }
                    for t in 0..nsets {
                        let target = (*g).set.add(t);
                        if target == fine {
                            continue;
                        }
                        crate::guard::host_try(|err| {
                            crate::c_host::sift_host_check_interrupts(err)
                        })?;
                        sets_fold_into_rs(g, fine, ht.cast(), target, limit)?;
                        if (*g).own_recs {
                            sets_fold_spill_rs(g, target)?;
                        }
                    }
                }
            })();
            result.and(try_pg(|| crate::host::sift_gspill_iter_end(it)))
        })
    }
}

pub(crate) unsafe fn group_sets_unfold_rs(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_sets_settle_rs(g)?;
        (*g).fold_off = true;
    }
    Ok(())
}

pub unsafe fn group_compact_flush_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    spill: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(native_group_compact_flush(g, set, spill), err) }
}

pub(crate) unsafe fn native_group_compact_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    spill: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*set).cmp.is_null() {
            return Ok(());
        }
        let spill_at = (((*g).budget - (*g).dist_budget) / 4).min(sift_r3_sp_arena_limit());
        in_group_context(g, || {
            let c = (*set).cmp.cast::<CSiftCompact>();
            let cap = if spill {
                let denom = u64::from((*g).stride) + size_of::<CSiftAggSlot64>() as u64 + 1;
                (*c).count.min((spill_at / denom).max(1024)) as u32
            } else {
                (*c).count.min(u64::from(u32::MAX)) as u32
            };
            crate::hash::table::reserve(&mut (*set).ht, cap)?;
            let mut at = 0u64;
            loop {
                let slot = sift_rs_compact_next_slot(c, &mut at);
                if slot.is_null() {
                    break;
                }
                let ht_slot = compact_upsert(g, set, &*c, slot)?;
                group_compact_acc(
                    g.cast(),
                    set.cast(),
                    slot,
                    sift_ht_ext_ptr(&(*set).ht, ht_slot).cast(),
                );
                if spill && sift_agg_group_bytes(g.cast()) >= spill_at {
                    crate::spill::group_ops::native_group_spill_sets(g.cast())?;
                }
            }
            let st = crate::spill::group_ops::native_group_mem_check(g.cast(), true);
            group_compact_free(set.cast());
            (*set).cmp_off = true;
            st
        })
    }
}

unsafe fn compact_state_fold_rs(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    state: *mut u64,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*v).r#type == SVEC_F64 && ((*a).kind == SAGG_SUM || (*a).kind == SAGG_AVG) {
            return sift_rs_group_fold_row(g, a, state.cast(), v, ptr::null(), r, err);
        }
        if vec_is_valid(&*v, usize::from(r)) {
            if (*a).kind == SAGG_SUM || (*a).kind == SAGG_AVG {
                let x = vec_int_at(&*v, usize::from(r));
                if (*a).arg.typid == INT8OID {
                    let s = ((i128::from(*state.add(2) as i64)) << 64) | i128::from(*state.add(1));
                    let sum = s.wrapping_add(i128::from(x));
                    *state.add(1) = sum as u64;
                    *state.add(2) = (sum >> 64) as u64;
                } else {
                    *state.add(1) = (*state.add(1)).wrapping_add(x as u64);
                }
            } else if (*a).kind == SAGG_MIN || (*a).kind == SAGG_MAX {
                crate::try_status!(fold_two_word_acc(g, a, state, v, r, err));
                return SiftStatus::Ok;
            }
            *state = (*state).wrapping_add(1);
        }
        SiftStatus::Ok
    }
}

unsafe fn fold_two_word_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    st_p: *mut u64,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut acc = CAggAcc {
            n: *st_p as i64,
            v0: *st_p.add(1),
            v1: 0,
            aux: 0,
        };
        let st = sift_rs_group_fold_row(g, a, &raw mut acc, v, ptr::null(), r, err);
        if st.is_ok() {
            *st_p = acc.n as u64;
            *st_p.add(1) = acc.v0;
        }
        st
    }
}

unsafe fn compact_gid_fold_rs(
    c: *mut CSiftCompact,
    g: *mut CSiftAggGroup,
    cslots: *const *mut u64,
    n: u16,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut gid_by_row = [0u32; VEC_LEN];
        let mut uniq = [ptr::null_mut::<u64>(); VEC_LEN];
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut fb = vec![
            CCompactFoldFallback {
                agg_idx: 0,
                wo: 0,
                is_f64_sum: false,
                all_valid: false,
            };
            naggs
        ];
        let n_fb = sift_rs_group_compact_gid_fold(
            c,
            g.cast(),
            cslots,
            n,
            argvec,
            gid_by_row.as_mut_ptr(),
            uniq.as_mut_ptr(),
            fb.as_mut_ptr(),
            naggs,
        );
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*(*g).spec).agg.add(j);
            let v = *argvec.add(j);
            for k in 0..n as usize {
                let r = (*g).sel[k];
                if !item.all_valid && !vec_is_valid(&*v, usize::from(r)) {
                    continue;
                }
                let st_p = uniq[gid_by_row[usize::from(r)] as usize].add(item.wo as usize);
                if item.is_f64_sum {
                    crate::try_status!(sift_rs_group_fold_row(
                        g,
                        a,
                        st_p.cast(),
                        v,
                        ptr::null(),
                        r,
                        err
                    ));
                } else {
                    crate::try_status!(fold_two_word_acc(g, a, st_p, v, r, err));
                }
            }
        }
        SiftStatus::Ok
    }
}

pub unsafe fn group_compact_key_datums_rs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const u64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let c = (*set).cmp.cast::<CSiftCompact>();
        for i in 0..(*set).nk as usize {
            let k = (*set).kidx[i] as usize;
            if ((want >> k) & 1) == 0 {
                continue;
            }
            let mut x = 0i64;
            let valid = sift_rs_compact_slot_key(c, slot, i as i32, &mut x);
            *isnull.add(k) = !valid;
            if !valid {
                *values.add(k) = 0;
            } else if i as i32 == (*c).strk {
                let mut p: *const c_char = ptr::null();
                let mut len = 0u32;
                sift_rs_compact_slot_text(c, slot, x, &mut p, &mut len);
                *values.add(k) = text_datum(p.cast(), len)?;
            } else {
                let typid = (*(*(*g).spec).key.add(k)).typid;
                *values.add(k) = int_datum(typid, x)?;
            }
        }
        crate::leaf::resolve_genkeys_if_any((*g).gkeys, values, isnull, want)
    }
}

// ---- Exported C-API entrypoints for `agg_exec_leaf_api.c` ----

pub(crate) unsafe fn sift_rs_group_compact_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_compact_flush(g, set, false) }
}

pub unsafe fn sift_rs_group_compact_batch_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cslots = [ptr::null_mut::<u64>(); VEC_LEN];
        let mut n = 0u16;
        let mut action = 0u8;
        crate::try_status!(sift_rs_group_compact_batch(
            g.cast(),
            set.cast(),
            bs,
            keyvec,
            cslots.as_mut_ptr(),
            &mut n,
            &mut action,
            err,
        ));
        match action {
            0 => {
                *handled_out = false;
                SiftStatus::Ok
            }
            1 => {
                *handled_out = true;
                SiftStatus::Ok
            }
            2 | 3 => {
                let st = group_compact_flush_rs(g, set, action == 3, err);
                *handled_out = false;
                st
            }
            4 => {
                let st = compact_gid_fold_rs((*set).cmp.cast(), g, cslots.as_ptr(), n, argvec, err);
                *handled_out = true;
                st
            }
            _ => {
                let c = &*(*set).cmp.cast::<CSiftCompact>();
                let naggs = (*(*g).spec).naggs as usize;
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    for (j, &wo) in sift_pg_base::guard::opt_slice(c.word, naggs)
                        .iter()
                        .enumerate()
                    {
                        if wo >= 0 {
                            crate::try_status!(compact_state_fold_rs(
                                g,
                                (*(*g).spec).agg.add(j),
                                cslots[k].add(wo as usize),
                                *argvec.add(j),
                                r,
                                err,
                            ));
                        }
                    }
                }
                *handled_out = true;
                SiftStatus::Ok
            }
        }
    }
}

pub unsafe fn sift_rs_group_gid_fold_slice_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut fb = vec![
            CSliceFoldFallback {
                agg_idx: 0,
                kind: 0,
                fc: 0,
                vbits: ptr::null(),
            };
            naggs
        ];
        let n_fb =
            sift_rs_group_gid_fold_slice(g.cast(), set.cast(), n, argvec, fb.as_mut_ptr(), naggs);
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*(*g).spec).agg.add(j);
            let v = *argvec.add(j);
            let off = *(*g).off.add(j) as usize;
            if item.kind == 1 {
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_r3_agg_set_ext(set, (*g).slots[k]).add(off);

                        crate::try_status!(super::direct::try_pg_err(err, || {
                            crate::generic::exports::agg_gen_fold(
                                (*g).r#gen,
                                (j as i64) as core::ffi::c_int,
                                acc.cast::<c_void>(),
                                argvec.cast_mut().cast(),
                                u64::from(r) as u16,
                            );
                        }));
                    }
                }
            } else {
                let v2 = *argvec.add((*(*g).spec).naggs as usize + j);
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_r3_agg_set_ext(set, (*g).slots[k]).add(off);
                        crate::try_status!(sift_rs_group_fold_row(g, a, acc.cast(), v, v2, r, err));
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_rs_group_compact_any(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut acc = vec![
            CAggAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: 0
            };
            naggs
        ];
        let mut at = 0u64;
        let mut found = false;
        while !found {
            let slot = sift_rs_compact_next_slot((*set).cmp.cast(), &mut at);
            if slot.is_null() {
                break;
            }
            group_compact_acc(g.cast(), set.cast(), slot, acc.as_mut_ptr());
            let mut result_u2: u64 = 0;

            crate::try_status!(super::direct::try_pg_err(err, || {
                let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr(fn_cb);
                result_u2 = u64::from(f(
                    g.cast_mut().cast::<c_void>(),
                    u64::from((*set).mask) as u32,
                    acc.as_mut_ptr().cast::<c_void>(),
                ));
            }));
            found = result_u2 != 0;
        }
        *found_out = found;
        SiftStatus::Ok
    }
}

pub unsafe fn sift_rs_group_compact_next(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    values: *mut u64,
    isnull: *mut bool,
    acc_out: *mut *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = (*set).cmp.cast::<CSiftCompact>();
        let slot = sift_rs_compact_next_slot(c, &raw mut (*set).emit_at);
        if slot.is_null() {
            *acc_out = ptr::null();
            return SiftStatus::Ok;
        }
        if (*c).emit_acc.is_null() {
            let bytes = ((*(*g).spec).naggs as usize).max(1) * size_of::<CAggAcc>();
            let mem = alloc_pg_bytes((*g).cx, bytes, 8, false, err);
            if mem.is_null() {
                return SiftStatus::ErrOom;
            }
            (*c).emit_acc = mem.cast();
        }
        crate::try_status!(crate::common::status(
            group_compact_key_datums_rs(g, set, slot, values, isnull, AGG_KEYS_ALL),
            err
        ));
        group_compact_acc(g.cast(), set.cast(), slot, (*c).emit_acc.cast());
        *acc_out = (*c).emit_acc.cast();
        SiftStatus::Ok
    }
}
