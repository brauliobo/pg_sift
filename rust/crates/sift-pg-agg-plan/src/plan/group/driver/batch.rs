use super::SIFT_PACK_MAX_KEYS;
use super::fold::{plain_batch_inner, vec_valid_at};
use crate::hooks::{
    GroupHashes, agg_hash_bytes, group_batch_chunk_cap as sift_rs_group_batch_chunk_cap, group_dist_tiers,
    group_filter_use, group_presize_room as sift_rs_group_presize_room, sift_ht_presize, sift_ht_reserve_batch,
    sift_ht_upsert_batch, sift_ht_upsert_wide_lazy, sift_lock_compact, sift_lock_set_build, sift_lock_set_rows,
    sift_pack_batch, sift_rs_group_dist_fused_group, sift_rs_group_dist_group_rows, sift_rs_group_rows_if_over,
    sift_rs_group_rows_split, sift_rs_group_wide_row_bytes, sift_str_batch_upsert, sift_tlht_bytes,
    sift_tlht_upsert_batch, sift_wide_batch_init, vec_int_at,
};
use crate::plan::bridge::support::{initialized_slot, output_slots};
use crate::plan::group::genkeys::genkeys_apply_res;
use crate::plan::node::{ca, pg_alloc_cx, reset_expr};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_agg_vexpr::agg_root::group_pack_oid_width;
use sift_agg_vexpr::group::{plan_code_epoch, plan_wide_chunk, presize_target, wide_slice_cap};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_group_fast::CSiftInlineKey16;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::group::{CAggCodeSlot, CAggSet, CSiftAggGroup};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftTwoLevelHT, CSiftVec};
use sift_pg_agg_exec::abi::vec::CSiftPackSpec;
use sift_pg_agg_exec::group::fast::{sift_rs_wide_batch_upsert, wide_batch_build, wide_dict_upsert};
use sift_pg_agg_exec::leaf::grp_compact::{sift_rs_group_compact_batch_run, sift_rs_group_gid_fold_slice_run};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::PgRef;
use sift_simd::agg::hash1;
use sift_simd::bits::mask_to_sel16;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn set_ht_bytes(set: &CAggSet) -> u64 {
    if !set.tlht.is_null() { unsafe { sift_tlht_bytes(set.tlht.cast::<CSiftTwoLevelHT>()) } } else { set.ht.bytes() }
}
#[inline]
fn set_needs_check(g: &CSiftAggGroup, set: &CAggSet, ht_bytes: u64, was_near: bool, chunk_cap: u16) -> bool {
    let near = !set.frozen
        && !set_locked(set)
        && u64::from(set.ht.count()) + u64::from(chunk_cap) > u64::from(set.ht.grow_at());
    set_ht_bytes(set) != ht_bytes || (!was_near && near) || (g.spilled && near)
}
unsafe fn code_slots_inner(grp: &mut CSiftAggGroup, set: &mut CAggSet, kv: &CSiftVec, n: u16) -> Result<(), SiftError> {
    unsafe {
        let d = &*kv.dict_ptr().cast::<CSiftGranuleDict>();
        let ncodes = d.n + 1;
        c_try(|| sift_ht_reserve_batch(&mut set.ht, u32::from(n).min(ncodes)))?;

        let (new_cap, need_grow, new_epoch, zero_all) = plan_code_epoch(ncodes, grp.code_cap, grp.code_epoch_cur);
        if need_grow {
            let n = new_cap as usize;
            let sbytes = n * size_of::<CAggCodeSlot>();
            let ebytes = n * size_of::<u32>();
            grp.code_slots = if grp.code_slots.is_null() {
                pg_alloc_cx(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), sbytes, 8, false)?.into_raw().cast()
            } else {
                sift_pg_base::pg::repalloc_checked(grp.code_slots.cast(), sbytes)?.cast()
            };
            grp.code_epoch = if grp.code_epoch.is_null() {
                pg_alloc_cx(sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()), ebytes, 4, false)?.into_raw().cast()
            } else {
                sift_pg_base::pg::repalloc_checked(grp.code_epoch.cast(), ebytes)?.cast()
            };
            let old_cap = grp.code_cap as usize;
            if n > old_cap {
                grp.code_epoch.add(old_cap).write_bytes(0, n - old_cap);
            }
            grp.code_cap = new_cap;
        }
        if zero_all && !grp.code_epoch.is_null() {
            sift_pg_base::guard::opt_slice_mut(grp.code_epoch, grp.code_cap as usize).fill(0);
        }
        grp.code_epoch_cur = new_epoch;
        let codes = kv.data_mut_ptr().cast::<u32>();
        let epochs = sift_pg_base::guard::opt_slice_mut(grp.code_epoch, ncodes as usize);
        let slots = grp.code_slots;
        for k in 0..n as usize {
            let row = grp.sel[k] as usize;
            let c = if vec_valid_at(kv, row) { core::ptr::read_unaligned(codes.add(row)) } else { d.n };
            let ci = c as usize;
            if epochs[ci] != new_epoch {
                let null = c == d.n;
                let buf = &mut grp.kbuf;
                buf.len = 0;
                if !null {
                    let key = sift_pg_agg_exec::views::DictView::new(d).entry(ci);
                    let len = (key.len() as u32).to_ne_bytes();
                    for bytes in [len.as_slice(), key] {
                        c_try(|| crate::hooks::sift_hbytes_put(buf, bytes))?;
                    }
                }
                let bytes = crate::guard::opt_slice(buf.buf, buf.len as usize);
                let hash = hash1(agg_hash_bytes(bytes) ^ u64::from(null));
                let slot = c_try(|| {
                    sift_ht_upsert_wide_lazy(
                        &mut set.ht,
                        hash,
                        if bytes.is_empty() { ptr::null() } else { bytes.as_ptr() },
                        bytes.len() as u32,
                        u64::from(null),
                        &mut false,
                    )
                })?;
                output_slots(slots, ncodes as usize)[ci].write(CAggCodeSlot { slot, hash });
                epochs[ci] = new_epoch;
            }
            // An epoch is published only after the slot is initialized.
            let cs = initialized_slot(slots, ci);
            grp.slots[k] = cs.slot;
            grp.hash[k] = cs.hash;
        }
        Ok(())
    }
}
pub unsafe fn grouped_slots_inner(
    grp: &mut CSiftAggGroup,
    st: &mut CAggSet,
    n: u16,
    keys: &[Option<&CSiftVec>],
) -> Result<GroupHashes, SiftError> {
    unsafe {
        let k0 = keys[st.kidx[0] as usize].ok_or_else(|| SiftError::invalid("missing first grouping key"))?;
        let keys = crate::guard::opt_slice(keys.as_ptr().cast(), keys.len());
        if st.wide && st.nk == 1 && k0.ty() == SVEC_DICT32 {
            code_slots_inner(grp, st, k0, n)?;
            return Ok(GroupHashes::Inline);
        }
        if st.packed {
            let sel = &grp.sel[..usize::from(n)];
            let rows = sel.iter().copied().max().map_or(0, |r| usize::from(r) + 1);
            let columns = sift_pg_agg_exec::views::BatchColumns::new(keys, rows);
            let packed = columns.keys(&st.kidx[..st.nk as usize])?;
            sift_pack_batch(&st.pack, packed.columns(), sel, &mut grp.hash, &mut grp.ikey);
        } else if st.wide && st.nk == 1 && k0.ty() == SVEC_STRVIEW {
            c_try(|| {
                sift_str_batch_upsert(
                    &raw mut st.ht,
                    k0,
                    grp.sel.as_ptr(),
                    n,
                    grp.hash.as_mut_ptr(),
                    grp.slots.as_mut_ptr(),
                )
            })?;
            return Ok(GroupHashes::Inline);
        } else if st.wide {
            if grp.wb.buf.is_null() {
                c_try(|| sift_wide_batch_init(&raw mut grp.wb, grp.cx, n.max(64)))?;
            }
            if wide_dict_upsert(
                &raw mut grp.wb,
                grp.cx,
                &raw mut st.ht,
                st.kidx.as_ptr(),
                st.nk,
                keys,
                grp.sel.as_ptr(),
                n,
                grp.hash.as_mut_ptr(),
                grp.slots.as_mut_ptr(),
            )? {
                return Ok(GroupHashes::Inline);
            }
            wide_batch_build(&mut grp.wb, st.kidx.as_ptr(), st.nk, keys, grp.sel.as_ptr(), n)?;
            host_result!(sift_rs_wide_batch_upsert(&raw mut st.ht, &raw mut grp.wb, n, grp.slots.as_mut_ptr()))?;
            return Ok(GroupHashes::Wide);
        } else {
            for k in 0..(n as usize) {
                let r = grp.sel[k] as usize;
                let valid = vec_valid_at(k0, r);
                let x = if valid { vec_int_at(k0, r) } else { 0 };
                grp.ikey[k] = CSiftInlineKey16 { u64s: [x as u64, u64::from(!valid)] };
                grp.hash[k] = hash1(x as u64);
            }
        }
        let hashes = grp.hash.as_ptr();
        let keys = grp.ikey.as_ptr();
        let slots = grp.slots.as_mut_ptr();
        c_try(|| {
            if st.tlht.is_null() {
                sift_ht_upsert_batch(&mut st.ht, hashes, keys.cast(), u32::from(n), slots);
            } else {
                sift_tlht_upsert_batch(st.tlht.cast(), hashes, keys.cast(), u32::from(n), slots);
            }
        })?;
        Ok(GroupHashes::Inline)
    }
}
unsafe fn grouped_slice_inner(
    grp: &mut CSiftAggGroup,
    st: &mut CAggSet,
    mut n: u16,
    keyvec: &[Option<&CSiftVec>],
    raw_keyvec: &[Option<&CSiftVec>],
    argvec: &[Option<&CSiftVec>],
) -> Result<(), SiftError> {
    unsafe {
        let hashes = if st.frozen && st.ht.count() == 0 {
            for slot in grp.slots.iter_mut().take(n as usize) {
                *slot = ptr::null_mut();
            }
            None
        } else {
            let keys = keyvec;
            Some(grouped_slots_inner(grp, st, n, keys)?)
        };
        if st.frozen {
            n = sift_rs_group_rows_split(grp, st, raw_keyvec.as_ptr().cast(), argvec.as_ptr().cast(), hashes, n)?;
        } else if set_locked(st) {
            n = sift_lock_compact(grp.sel.as_mut_ptr(), grp.slots.as_mut_ptr(), n);
        }
        let index = sift_pg_agg_exec::spill::group::SetIndex::of(grp, st);
        let tiers = group_dist_tiers(grp);
        for d in 0..(grp.ndist().max(0) as usize) {
            if !tiers || sift_pg_base::guard::opt_slice(grp.dfused, grp.ndist() as usize)[d] < 0 {
                let agg_j = grp.daggs()[d];
                sift_rs_group_dist_group_rows(grp, index, agg_j, argvec.as_ptr().cast(), n)?;
            }
        }
        if tiers {
            for f in 0..grp.nfused() {
                host_result!(sift_rs_group_dist_fused_group(grp, index, f, argvec.as_ptr().cast(), n))?;
            }
        }
        let args = argvec;
        sift_rs_group_gid_fold_slice_run(grp, st, n, args)
    }
}
unsafe fn batch_rows_inner(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: &[Option<&CSiftVec>],
) -> Result<u16, SiftError> {
    unsafe {
        let k0 = keyvec[set.kidx[0] as usize].ok_or_else(|| SiftError::invalid("missing first grouping key"))?;
        if !set_locked(set) {
            return Ok(mask_to_sel16(&mut g.sel, &bs.mask, bs.n_raw));
        }
        if !set.lock.built {
            sift_lock_set_build(&mut set.lock, &set.ht, set.packed.then_some(&set.pack), k0.ty() == SVEC_I64);
        }
        if !set.lock.usable || k0.ty() != SVEC_I64 {
            return Ok(mask_to_sel16(&mut g.sel, &bs.mask, bs.n_raw));
        }
        let mut hit = [0u64; VEC_WORDS];
        sift_lock_set_rows(&set.lock, k0, bs.mask.as_ptr(), bs.n_raw, hit.as_mut_ptr());
        Ok(mask_to_sel16(&mut g.sel, &hit, bs.n_raw))
    }
}
unsafe fn grouped_batch_inner(
    grp: &mut CSiftAggGroup,
    st: &mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: &[Option<&CSiftVec>],
    raw_keyvec: &[Option<&CSiftVec>],
    argvec: &[Option<&CSiftVec>],
) -> Result<(), SiftError> {
    unsafe {
        let bsel = bs;
        let row_cap = if !st.frozen && !set_locked(st) { sift_rs_group_batch_chunk_cap(grp) } else { VEC_LEN as u16 };
        let index = sift_pg_agg_exec::spill::group::SetIndex::of(grp, st);
        let columns = |items: &[Option<&CSiftVec>]| {
            sift_pg_agg_exec::views::BatchColumns::new(
                crate::guard::opt_slice(items.as_ptr().cast(), items.len()),
                usize::from(bs.n_raw),
            )
        };
        if sift_rs_group_compact_batch_run(grp, index, bs, columns(keyvec), columns(argvec))? {
            return Ok(());
        }
        let n = batch_rows_inner(grp, st, bsel, keyvec)?;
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
                let rb =
                    sift_rs_group_wide_row_bytes(grp, st, keyvec.as_ptr().cast(), argvec.as_ptr().cast(), grp.sel[k])?;
                row_bytes[k] = rb;
                total = total.saturating_add(rb);
                if total > cap {
                    wide_over = true;
                    for (m, rb_slot) in row_bytes.iter_mut().enumerate().take(n as usize).skip(k + 1) {
                        *rb_slot = sift_rs_group_wide_row_bytes(
                            grp,
                            st,
                            keyvec.as_ptr().cast(),
                            argvec.as_ptr().cast(),
                            grp.sel[m],
                        )?;
                    }
                    break;
                }
            }
        }
        if !wide_over && row_cap >= n {
            return grouped_slice_inner(grp, st, n, keyvec, raw_keyvec, argvec);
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
            let lim = if unfrozen { (row_cap as usize).min(rem) } else { rem };
            let was_near = unfrozen && u64::from(st.ht.count()) + u64::from(row_cap) > u64::from(st.ht.grow_at());
            let chunk = if wide_over { plan_wide_chunk(&row_bytes[off..off + lim], cap) } else { lim };
            if grp.spilled && unfrozen && u64::from(st.ht.count()) + (chunk as u64) > u64::from(st.ht.grow_at()) {
                sift_rs_group_rows_if_over(grp, arena_cap)?;
            }
            grp.sel[..chunk].copy_from_slice(&saved[off..off + chunk]);
            grouped_slice_inner(grp, st, chunk as u16, keyvec, raw_keyvec, argvec)?;
            rem -= chunk;
            if rem > 0
                && (wide_over || grp.tx.cap != arena_cap || set_needs_check(grp, st, ht_bytes, was_near, row_cap))
            {
                sift_rs_group_rows_if_over(grp, arena_cap)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn update_slice_inner(
    grp: &mut CSiftAggGroup,
    mut only: c_int,
    bs: &CSiftBatchSel,
    keyvec: &[Option<&CSiftVec>],
    argvec: &[Option<&CSiftVec>],
) -> Result<(), SiftError> {
    unsafe {
        let arena_cap = grp.tx.cap;
        let chunk_cap = sift_rs_group_batch_chunk_cap(grp);
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(grp.cx);
        let res = (|| -> Result<(), SiftError> {
            let raw_keyvec = keyvec;
            group_filter_use(ptr::from_mut(grp).cast(), bs, argvec.as_ptr().cast());
            let keyvec = if let Some(keys) = grp.gkeys.cast::<crate::plan::group::genkeys::RsAggGenKeys>().as_mut() {
                genkeys_apply_res(keys, bs, keyvec, !grp.frozen)?
            } else {
                keyvec
            };
            grp.codes_in_flight = !grp.gkeys.is_null();
            if only < 0 && grp.fold >= 0 && !grp.fold_off {
                only = grp.fold;
                grp.fold_owed = true;
            }
            let nsets = grp.nsets();
            let const_groups = (&*grp.spec).constant_groups;
            for s in 0..nsets {
                if only >= 0 && s != only {
                    continue;
                }
                let set_ptr = grp.set_ptr(s as usize);
                let st = &mut *set_ptr;
                if st.nk == 0 {
                    st.plain_row |= const_groups;
                    plain_batch_inner(grp, st, bs, argvec)?;
                } else {
                    let ht_bytes = set_ht_bytes(st);
                    let was_near = !st.frozen
                        && !set_locked(st)
                        && u64::from(st.ht.count()) + u64::from(chunk_cap) > u64::from(st.ht.grow_at());
                    let tx_before = grp.tx.cap;
                    grouped_batch_inner(grp, st, bs, keyvec, raw_keyvec, argvec)?;
                    if only < 0
                        && nsets > 1
                        && s + 1 < nsets
                        && (grp.tx.cap != tx_before || set_needs_check(grp, st, ht_bytes, was_near, chunk_cap))
                    {
                        sift_rs_group_rows_if_over(grp, arena_cap)?;
                    }
                }
            }
            if !grp.r#gen.is_null() {
                let info = ca::gen_info(ca::GenInfoOp::Gen(&*grp.r#gen.cast()))?;
                reset_expr(PgRef::from_raw(info.arg2))?;
            }
            grp.codes_in_flight = false;
            sift_rs_group_rows_if_over(grp, arena_cap)
        })();
        drop(_old_cx_mcxt);
        res
    }
}
pub fn pack_plan_set(spec: &CSiftAggSpec, set: &mut CAggSet) -> bool {
    let nk = set.nk as usize;
    if nk > SIFT_PACK_MAX_KEYS {
        return false;
    }
    let mut width = [0u8; SIFT_PACK_MAX_KEYS];
    let mut sign = [false; SIFT_PACK_MAX_KEYS];
    for (i, &index) in set.kidx[..nk].iter().enumerate() {
        (width[i], sign[i]) = group_pack_oid_width(spec.keys[index as usize].typid);
    }
    let Some(pack) = CSiftPackSpec::plan(&width[..nk], &sign[..nk]) else { return false };
    set.pack = pack;
    true
}
pub unsafe fn presize_set_inner(grp: &CSiftAggGroup, st: &mut CAggSet) -> Result<(), SiftError> {
    unsafe {
        let spec = &*grp.spec;
        let filtered = !spec.indexqual.is_null() || !spec.vqual.is_null() || !spec.jsonqual.is_null();
        let max_presize = if filtered {
            sift_agg_vexpr::group::SET_FILTERED_PRESIZE_MAX
        } else {
            sift_agg_vexpr::group::SET_PRESIZE_MAX
        };
        let room = sift_rs_group_presize_room(grp, st, max_presize);
        let target = presize_target(spec.groups_est, grp.nsets(), filtered, room, st.nk);
        if target > 0 {
            c_try(|| sift_ht_presize(&raw mut st.ht, target))?;
        }
        Ok(())
    }
}
fn set_locked(set: &CAggSet) -> bool {
    set.ht.lock_at() != 0 && !set.frozen && set.ht.count() >= set.ht.lock_at()
}
