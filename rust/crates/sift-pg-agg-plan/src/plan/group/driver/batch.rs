use super::fold::{plain_batch_inner, vec_valid_at};
use super::{CGrpArgs, SIFT_PACK_MAX_KEYS};
use crate::hooks::{
    SiftRsGroupRowsSplitArgs, aggk, group_dist_tiers, group_filter_use,
    sift_rs_group_dist_fused_group, sift_rs_group_dist_group_rows, sift_rs_group_rows_split,
    sift_tlht_bytes, vec_int_at,
};
use crate::hooks::{
    group_batch_chunk_cap as sift_rs_group_batch_chunk_cap,
    group_presize_room as sift_rs_group_presize_room, sift_rs_group_rows_if_over,
    sift_rs_group_wide_row_bytes,
};
use crate::hooks::{sift_lock_compact, sift_lock_set_build, sift_lock_set_rows};
use crate::hooks::{sift_pack_batch, sift_pack_plan};
use crate::plan::group::node::{
    host_code_grow, host_code_upsert_slot, host_compact_batch, host_gen_reset_tmp,
    host_genkeys_apply, host_gid_fold_slice, host_ht_presize, host_ht_reserve_batch,
    host_ht_upsert_batch, host_str_batch_upsert, host_wide_upsert,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_agg_vexpr::agg_root::group_pack_oid_width;
use sift_agg_vexpr::group::{plan_code_epoch, plan_wide_chunk, presize_target, wide_slice_cap};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_group_fast::CSiftInlineKey16;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::group::{CAggCodeSlot, CAggSet, CSiftAggGroup};
use sift_pg_agg_abi::vector::{CSiftAggSlot64, CSiftTwoLevelHT};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::host_result;
use sift_simd::agg::hash1;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn set_ht_bytes(set: &CAggSet) -> u64 {
    if !set.tlht.is_null() {
        unsafe { sift_tlht_bytes(set.tlht.cast::<CSiftTwoLevelHT>()) }
    } else {
        u64::from(set.ht.capacity) * (size_of::<CSiftAggSlot64>() as u64 + 1)
            + u64::from(set.ht.ext_cap) * u64::from(set.ht.ext_stride)
            + set.ht.arena_cap
    }
}
#[inline]
fn set_needs_check(
    g: &CSiftAggGroup,
    set: &CAggSet,
    ht_bytes: u64,
    was_near: bool,
    chunk_cap: u16,
) -> bool {
    let near = !set.frozen
        && !set_locked(set)
        && u64::from(set.ht.count) + u64::from(chunk_cap) > u64::from(set.ht.grow_at);
    set_ht_bytes(set) != ht_bytes || (!was_near && near) || (g.spilled && near)
}
unsafe fn code_slots_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    kv: &CSiftVec,
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        let d = &*kv.dict.cast::<CSiftGranuleDict>();
        let ncodes = d.n + 1;
        let mut ra = CGrpArgs {
            g,
            set,
            u32_a: u32::from(n).min(ncodes),
            ..CGrpArgs::default()
        };
        host_ht_reserve_batch(&mut ra)?;
        let grp = &*g;
        let (new_cap, need_grow, new_epoch, zero_all) =
            plan_code_epoch(ncodes, grp.code_cap, grp.code_epoch_cur);
        if need_grow || zero_all {
            let mut ga = CGrpArgs {
                g,
                u32_a: new_cap,
                flag_a: need_grow,
                flag_b: zero_all,
                ..CGrpArgs::default()
            };
            host_code_grow(&mut ga)?;
        }
        let grp = &mut *g;
        grp.code_epoch_cur = new_epoch;
        let codes = kv.data.cast::<u32>();
        let epochs = grp.code_epoch;
        let slots = grp.code_slots;
        for k in 0..n as usize {
            let row = (&*g).sel[k] as usize;
            let c = if vec_valid_at(kv, row) {
                core::ptr::read_unaligned(codes.add(row))
            } else {
                d.n
            };
            let ci = c as usize;
            if sift_pg_base::guard::opt_slice(epochs, ncodes as usize)[ci] != new_epoch {
                let mut ua = CGrpArgs {
                    g,
                    set,
                    ptr_a: kv.dict.cast_mut(),
                    u32_a: c,
                    ..CGrpArgs::default()
                };
                host_code_upsert_slot(&mut ua)?;
                sift_pg_base::guard::opt_slice_mut(slots, ncodes as usize)[ci] = CAggCodeSlot {
                    slot: ua.ptr_b.cast::<CSiftAggSlot64>(),
                    hash: ua.u64_a,
                };
                sift_pg_base::guard::opt_slice_mut(epochs, ncodes as usize)[ci] = new_epoch;
            }
            let cs = &sift_pg_base::guard::opt_slice(slots, ncodes as usize)[ci];
            let grp = &mut *g;
            grp.slots[k] = cs.slot;
            grp.hash[k] = cs.hash;
        }
        Ok(())
    }
}
pub unsafe fn grouped_slots_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *mut CSiftVec,
) -> Result<*const u64, SiftError> {
    unsafe {
        let (grp, st) = (&mut *g, &mut *set);
        let keys = sift_pg_base::guard::opt_slice(keyvec, (&*grp.spec).nkeys as usize);
        let k0_ptr = keys[st.kidx[0] as usize];
        let k0 = &*k0_ptr;
        if st.wide && st.nk == 1 && k0.r#type == SVEC_DICT32 {
            code_slots_inner(g, set, k0, n)?;
            return Ok(grp.hash.as_ptr());
        }
        if st.packed {
            let mut kvs = [ptr::null_mut::<CSiftVec>(); SIFT_PACK_MAX_KEYS];
            let nk = (st.nk as usize).min(SIFT_PACK_MAX_KEYS);
            for (i, slot) in kvs.iter_mut().enumerate().take(nk) {
                *slot = keys[st.kidx[i] as usize];
            }
            sift_pack_batch(
                (&raw const st.pack),
                kvs.as_ptr(),
                grp.sel.as_ptr(),
                n,
                grp.hash.as_mut_ptr(),
                grp.ikey.as_mut_ptr(),
            );
            let mut ua = CGrpArgs {
                g,
                set,
                u32_a: u32::from(n),
                ..CGrpArgs::default()
            };
            host_ht_upsert_batch(&mut ua)?;
            return Ok(grp.hash.as_ptr());
        }
        if st.wide && st.nk == 1 && k0.r#type == SVEC_STRVIEW {
            let mut ua = CGrpArgs {
                g,
                set,
                ptr_a: k0_ptr.cast(),
                u32_a: u32::from(n),
                ..CGrpArgs::default()
            };
            host_str_batch_upsert(&mut ua)?;
            return Ok(grp.hash.as_ptr());
        }
        if st.wide {
            let mut ua = CGrpArgs {
                g,
                set,
                ptr_a: keyvec as *mut _,
                u32_a: u32::from(n),
                ..CGrpArgs::default()
            };
            host_wide_upsert(&mut ua)?;
            return Ok(ua.ptr_b.cast::<u64>());
        }
        for k in 0..(n as usize) {
            let r = grp.sel[k] as usize;
            let valid = vec_valid_at(k0, r);
            let x = if valid { vec_int_at(k0, r) } else { 0 };
            grp.ikey[k] = CSiftInlineKey16 {
                u64s: [x as u64, u64::from(!valid)],
            };
            grp.hash[k] = hash1(x as u64);
        }
        let mut ua = CGrpArgs {
            g,
            set,
            u32_a: u32::from(n),
            ..CGrpArgs::default()
        };
        host_ht_upsert_batch(&mut ua)?;
        Ok(grp.hash.as_ptr())
    }
}
unsafe fn grouped_slice_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    mut n: u16,
    keyvec: *const *mut CSiftVec,
    raw_keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let (grp, st) = (&mut *g, &mut *set);
        let hash = if st.frozen && st.ht.count == 0 {
            for slot in grp.slots.iter_mut().take(n as usize) {
                *slot = ptr::null_mut();
            }
            ptr::null()
        } else {
            grouped_slots_inner(g, set, n, keyvec)?
        };
        if st.frozen {
            let kept = sift_pg_base::guard::host_out(0u16, |output, eb| {
                sift_rs_group_rows_split(SiftRsGroupRowsSplitArgs {
                    g: g.cast(),
                    set: set.cast(),
                    keyvec: raw_keyvec.cast(),
                    argvec: argvec.cast(),
                    hash,
                    n,
                    out_kept: output,
                    err: eb,
                })
            })?;
            n = kept;
        } else if set_locked(st) {
            n = sift_lock_compact(grp.sel.as_mut_ptr(), grp.slots.as_mut_ptr(), n);
        }
        let tiers = group_dist_tiers(grp);
        for d in 0..(grp.ndist.max(0) as usize) {
            if !tiers || sift_pg_base::guard::opt_slice(grp.dfused, grp.ndist as usize)[d] < 0 {
                let agg_j = sift_pg_base::guard::opt_slice(grp.dagg, grp.ndist as usize)[d];
                host_result!(sift_rs_group_dist_group_rows(g, set, agg_j, argvec, n))?;
            }
        }
        if tiers {
            for f in 0..grp.nfused {
                host_result!(sift_rs_group_dist_fused_group(g, set, f, argvec, n))?;
            }
        }
        let mut ga = CGrpArgs {
            g,
            set,
            ptr_a: argvec as *mut _,
            u32_a: u32::from(n),
            ..CGrpArgs::default()
        };
        host_gid_fold_slice(&mut ga)
    }
}
unsafe fn batch_rows_inner(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
) -> u16 {
    unsafe {
        let k0_ptr =
            sift_pg_base::guard::opt_slice(keyvec, (&*g.spec).nkeys as usize)[set.kidx[0] as usize];
        let k0 = &*k0_ptr;
        if !set_locked(set) {
            return (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), bs.mask.as_ptr(), bs.n_raw);
        }
        if !set.lock.built {
            sift_lock_set_build(
                &mut set.lock,
                (&raw const set.ht),
                set.packed,
                &set.pack,
                k0.r#type == SVEC_I64,
            );
        }
        if !set.lock.usable || k0.r#type != SVEC_I64 {
            return (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), bs.mask.as_ptr(), bs.n_raw);
        }
        let mut hit = [0u64; VEC_WORDS];
        sift_lock_set_rows(
            &set.lock,
            k0_ptr,
            bs.mask.as_ptr(),
            bs.n_raw,
            hit.as_mut_ptr(),
        );
        (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), hit.as_ptr(), bs.n_raw)
    }
}
unsafe fn grouped_batch_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    raw_keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let (grp, st, bsel) = (&mut *g, &mut *set, &*bs);
        let row_cap = if !st.frozen && !set_locked(st) {
            sift_rs_group_batch_chunk_cap(g.cast())
        } else {
            VEC_LEN as u16
        };
        let mut cmp_a = CGrpArgs {
            g,
            set,
            ptr_a: bs as *mut _,
            ptr_b: keyvec as *mut _,
            ptr_c: argvec as *mut _,
            ..CGrpArgs::default()
        };
        host_compact_batch(&mut cmp_a)?;
        if cmp_a.flag_a {
            return Ok(());
        }
        let n = batch_rows_inner(grp, st, bsel, keyvec);
        if n == 0 {
            return Ok(());
        }
        grp.filters_active = grp.nfilters > 0;
        let mut cap = 0u64;
        let mut wide_over = false;
        let mut row_bytes = [0u64; VEC_LEN];
        if (st.wide || grp.own_recs) && n > 1 {
            cap = wide_slice_cap(grp.budget, grp.dist_budget, PG_MAX_ALLOC_SIZE as u64);
            let mut total = 0u64;
            for k in 0..(n as usize) {
                let rb = wide_row_bytes_at(g, set, keyvec, argvec, grp.sel[k])?;
                row_bytes[k] = rb;
                total = total.saturating_add(rb);
                if total > cap {
                    wide_over = true;
                    for (m, rb_slot) in row_bytes
                        .iter_mut()
                        .enumerate()
                        .take(n as usize)
                        .skip(k + 1)
                    {
                        *rb_slot = wide_row_bytes_at(g, set, keyvec, argvec, grp.sel[m])?;
                    }
                    break;
                }
            }
        }
        if !wide_over && row_cap >= n {
            return grouped_slice_inner(g, set, n, keyvec, raw_keyvec, argvec);
        }
        let mut saved = [0u16; VEC_LEN];
        let n_u = n as usize;
        saved[..n_u].copy_from_slice(&grp.sel[..n_u]);
        let mut rem = n_u;
        while rem > 0 {
            let off = n_u - rem;
            let arena_cap = grp.tx.cap;
            let ht_bytes = set_ht_bytes(st);
            let unfrozen = !st.frozen && !set_locked(st);
            let lim = if unfrozen {
                (row_cap as usize).min(rem)
            } else {
                rem
            };
            let was_near =
                unfrozen && u64::from(st.ht.count) + u64::from(row_cap) > u64::from(st.ht.grow_at);
            let chunk = if wide_over {
                plan_wide_chunk(&row_bytes[off..off + lim], cap)
            } else {
                lim
            };
            if grp.spilled
                && unfrozen
                && u64::from(st.ht.count) + (chunk as u64) > u64::from(st.ht.grow_at)
            {
                sift_rs_group_rows_if_over(g.cast(), arena_cap)?;
            }
            grp.sel[..chunk].copy_from_slice(&saved[off..off + chunk]);
            grouped_slice_inner(g, set, chunk as u16, keyvec, raw_keyvec, argvec)?;
            rem -= chunk;
            if rem > 0
                && (wide_over
                    || grp.tx.cap != arena_cap
                    || set_needs_check(grp, st, ht_bytes, was_near, row_cap))
            {
                sift_rs_group_rows_if_over(g.cast(), arena_cap)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn update_slice_inner(
    g: *mut CSiftAggGroup,
    mut only: c_int,
    bs: *const CSiftBatchSel,
    mut keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let grp = &mut *g;
        let arena_cap = grp.tx.cap;
        let chunk_cap = sift_rs_group_batch_chunk_cap(g.cast());
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(grp.cx);
        let res = (|| -> Result<(), SiftError> {
            let raw_keyvec = keyvec;
            group_filter_use(g.cast(), bs, argvec);
            if !grp.gkeys.is_null() {
                let mut ka = CGrpArgs {
                    g,
                    ptr_a: bs as *mut _,
                    ptr_b: keyvec as *mut _,
                    ..CGrpArgs::default()
                };
                host_genkeys_apply(&mut ka)?;
                keyvec = ka.ptr_c.cast();
            }
            grp.codes_in_flight = !grp.gkeys.is_null();
            if only < 0 && grp.fold >= 0 && !grp.fold_off {
                only = grp.fold;
                grp.fold_owed = true;
            }
            let nsets = grp.nsets;
            let const_groups = (&*grp.spec).constant_groups;
            for s in 0..nsets {
                if only >= 0 && s != only {
                    continue;
                }
                let set_ptr = grp.set.add(s as usize);
                let st = &mut *set_ptr;
                if st.nk == 0 {
                    st.plain_row |= const_groups;
                    plain_batch_inner(g, set_ptr, bs, argvec)?;
                } else {
                    let ht_bytes = set_ht_bytes(st);
                    let was_near = !st.frozen
                        && !set_locked(st)
                        && u64::from(st.ht.count) + u64::from(chunk_cap) > u64::from(st.ht.grow_at);
                    let tx_before = grp.tx.cap;
                    grouped_batch_inner(g, set_ptr, bs, keyvec, raw_keyvec, argvec)?;
                    if only < 0
                        && nsets > 1
                        && s + 1 < nsets
                        && (grp.tx.cap != tx_before
                            || set_needs_check(grp, st, ht_bytes, was_near, chunk_cap))
                    {
                        sift_rs_group_rows_if_over(g.cast(), arena_cap)?;
                    }
                }
            }
            if !grp.r#gen.is_null() {
                let mut ra = CGrpArgs {
                    g,
                    ..CGrpArgs::default()
                };
                host_gen_reset_tmp(&mut ra)?;
            }
            grp.codes_in_flight = false;
            sift_rs_group_rows_if_over(g.cast(), arena_cap)
        })();
        drop(_old_cx_mcxt);
        res
    }
}
pub fn pack_plan_set(spec: &CSiftAggSpec, set: &mut CAggSet) -> bool {
    unsafe {
        let nk = set.nk.max(0) as usize;
        if nk > SIFT_PACK_MAX_KEYS {
            return false;
        }
        let mut width = [0u8; SIFT_AGG_MAX_KEYS];
        let mut sign = [false; SIFT_AGG_MAX_KEYS];
        for i in 0..nk {
            let typid = sift_pg_base::guard::opt_slice(spec.key, spec.nkeys as usize)
                [set.kidx[i] as usize]
                .typid;
            let (w, s) = group_pack_oid_width(typid);
            width[i] = w;
            sign[i] = s;
        }
        sift_pack_plan(width.as_ptr(), sign.as_ptr(), set.nk, (&raw mut set.pack))
    }
}
pub unsafe fn presize_set_inner(g: *mut CSiftAggGroup, set: *mut CAggSet) -> Result<(), SiftError> {
    unsafe {
        let (grp, st) = (&*g, &mut *set);
        let spec = &*grp.spec;
        let filtered =
            !spec.indexqual.is_null() || !spec.vqual.is_null() || !spec.jsonqual.is_null();
        let max_presize = if filtered {
            sift_agg_vexpr::group::SET_FILTERED_PRESIZE_MAX
        } else {
            sift_agg_vexpr::group::SET_PRESIZE_MAX
        };
        let room = sift_rs_group_presize_room(g.cast(), set.cast(), max_presize);
        let target = presize_target(spec.groups_est, grp.nsets, filtered, room, st.nk);
        if target > 0 {
            let mut pa = CGrpArgs {
                g,
                set,
                u32_a: target,
                ..CGrpArgs::default()
            };
            host_ht_presize(&mut pa)?;
        }
        Ok(())
    }
}
fn set_locked(set: &CAggSet) -> bool {
    set.ht.lock_at != 0 && !set.frozen && set.ht.count >= set.ht.lock_at
}
fn wide_row_bytes_at(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    row: u16,
) -> Result<u64, SiftError> {
    unsafe { sift_rs_group_wide_row_bytes(g.cast(), set.cast(), keyvec.cast(), argvec.cast(), row) }
}
