#[cfg(feature = "host-pg")]
pub mod key_filters;
use crate::guard::opt_slice;
use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SSC_STR, sift_star_dim_flat_map,
};
use crate::plan::consts::SSC_INT;
pub use crate::plan::consts::{
    SAGG_EMPTY_ALL, SAGG_EMPTY_FIRST, SSO_EMPTY, SSO_SCAN_WORD as SSO_SCAN, TAG_CONST,
};
use crate::plan::s1::exec::executor;
use crate::plan::s1::exec::star_lazy;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::host::s1_pg_call;
use crate::plan::star::exec::sift_star_dim_init;
use crate::plan::star::lazy::exec::star_lazy_try;
use crate::plan::star::lazy::{CLazyShared, SiftRsLazySpecPrefix};
use crate::plan::star::lazy_probe::{
    CItemPointerData, CLazyMemoEntry, CLazyProbeView, CLazySharedEnt, SiftRsLazyProbeChunkArgs,
    sift_rs_lazy_extract_slot_keys, sift_rs_lazy_maybe_reset, sift_rs_lazy_probe_chunk,
    sift_rs_lazy_probe_scatter, sift_rs_lazy_range_end, sift_rs_lazy_shared_finish_row,
    sift_rs_lazy_shared_probe, sift_rs_lazy_shared_put_pay, sift_rs_lazy_shared_store,
};
use crate::plan::star::leaves::dim_leaves_reads;
use crate::plan::star::run::{
    CSiftAggStarRun, star_dim_budget_impl, star_filters_fact_impl, star_free_dim,
    star_set_pair_empty, star_shape_emptied_by_dim,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "host-pg")]
pub use key_filters as ext;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_planner::star_run_plan::StarPassDim;
use sift_vec::VEC_LEN;
pub const BT_EQ_STRAT: u64 = 3;
pub const BT_GE_STRAT: u64 = 4;
pub const BT_LE_STRAT: u64 = 2;
pub use crate::plan::consts::SKEY_BYTES;
#[repr(C)]
#[derive(Debug)]
pub struct S1StarRunParView {
    pub ndims: c_int,
    pub dim: *mut CSiftStarDim,
    pub found: *mut *mut c_void,
}
pub use crate::plan::star::host::key_filters::*;
pub fn fill_probe_view(
    lz: *mut sift_abi::PgNode,
    dim_cx: *mut sift_abi::HostMemCtx,
    v: &mut CLazyProbeView,
) -> Result<(), SiftError> {
    unsafe {
        let m1 = star_lazy::starlazy_spec_fields(lz)?;
        let m8 = star_lazy::starlazy_col_to_key_fields(lz)?;
        let f1 = star_lazy::starlazy_memo_cap_fields(lz)?;
        let f2 = star_lazy::starlazy_shared_fields(lz)?;
        let spec = &*m1.1.cast::<SiftRsLazySpecPrefix>();
        let npay = (m8.0 & 0xffff_ffff) as i32;
        *v = core::mem::zeroed();
        v.lz_raw = lz.cast();
        v.cx = m1.0.cast();
        v.dim_cx = dim_cx;
        v.nkeys = spec.nkeys;
        v.npay = npay;
        v.can_range = (f2.0 & 1) != 0;
        let c2k = opt_slice(m8.1 as usize as *const u8, spec.nkeys as usize);
        let spm = opt_slice(m8.2 as usize as *const i8, npay as usize);
        for k in 0..(spec.nkeys as usize) {
            let ki = star_lazy::cell_flags(lz, k as u64)?;
            v.key_cls[k] = ki as u8;
            v.col_to_key[k] = c2k[k];
        }
        for p in 0..(npay as usize) {
            let pi = star_lazy::cell_flags(lz, p as u64)?;
            v.pay_cls[p] = ((pi >> 16) & 0xff) as u8;
            v.shared_pay_map[p] = spm[p];
        }
        v.memo = m8.3 as usize as *mut *mut CLazyMemoEntry;
        v.memo_cap = f1[1].cast();
        v.memo_used = f1[2].cast();
        v.memo_arena = f1[3].cast();
        v.memo_arena_used = f1[0].cast();
        v.memo_arena_cap = f2.1 as usize as *mut u64;
        v.orig_budget = f2.3;
        v.shared_pay_mask = (f2.0 >> 32) as u32;
        if f2.2 != 0 {
            let sh = &mut *(f2.2 as usize as *mut CLazyShared);
            v.sh_present = true;
            v.sh_cx = sh.cx.cast();
            v.sh_ht = (&raw mut sh.ht).cast();
            v.sh_cap = &raw mut sh.cap;
            v.sh_used = &raw mut sh.used;
            v.sh_arena = (&raw mut sh.arena).cast();
            v.sh_arena_used = &raw mut sh.arena_used;
            v.sh_arena_cap = &raw mut sh.arena_cap;
            v.sh_budget = sh.budget;
        }
        Ok(())
    }
}
pub fn add_star_row(
    dim_cx: *mut sift_abi::PgNode,
    d: *mut CSiftStarDim,
    row: &CSiftStarRow,
) -> Result<u32, SiftError> {
    unsafe {
        let old = crate::plan::host::pg::switch(dim_cx);
        let ok1 =
            star_leaves::star_dim_add(d.cast(), (row as *const CSiftStarRow).cast_mut().cast())?
                != 0;
        if !ok1 {
            (*d).shape.budget = ((*d).shape.budget * 2).max((*d).bytes + 65536);
            let ok2 = star_leaves::star_dim_add(
                d.cast(),
                (row as *const CSiftStarRow).cast_mut().cast(),
            )? != 0;
            if !ok2 {
                let _ = crate::plan::host::pg::switch(old);
                return Err(SiftError::oom(
                    "sift lazy lookup row exceeds memory limit",
                    "",
                ));
            }
        }
        let _ = crate::plan::host::pg::switch(old);
        Ok((*d).nrows)
    }
}
pub fn slot_better(
    lz: *mut sift_abi::PgNode,
    spec: &SiftRsLazySpecPrefix,
    cand: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    for i in 0..(spec.ntb as usize) {
        let att = spec.tb_attnum[i] as u64;
        let a = executor::slot_value(cand, (att) as i64)?;
        let b = executor::slot_value(best, (att) as i64)?;
        let cmp = star_lazy::compare_sort_key(lz, a.0, a.1, b.0, b.1, i as u64)? as i64;
        if cmp != 0 {
            return Ok(cmp < 0);
        }
    }
    Ok(false)
}
#[derive(Debug)]
pub struct FinishWinnerArgs<'a0, 'a1, 'a2, 'a3> {
    pub v: &'a0 CLazyProbeView,
    pub lz: *mut sift_abi::PgNode,
    pub pay_att: &'a1 [i16],
    pub d: *mut CSiftStarDim,
    pub hash: u64,
    pub ivals: &'a2 [i64; SIFT_STAR_MAX_KEYS],
    pub svals: &'a3 [CSiftStrView; SIFT_STAR_MAX_KEYS],
    pub winner: *mut sift_abi::PgNode,
}
pub unsafe fn finish_winner(
    FinishWinnerArgs {
        v,
        lz,
        pay_att,
        d,
        hash,
        ivals,
        svals,
        winner,
    }: FinishWinnerArgs<'_, '_, '_, '_>,
) -> Result<u32, SiftError> {
    unsafe {
        let mut row: CSiftStarRow = core::mem::zeroed();
        let mut row_id = 0u32;
        let mut tid = CItemPointerData {
            bi_hi: 0,
            bi_lo: 0,
            ip_posid: 0,
        };
        if !winner.is_null() {
            for k in 0..(v.nkeys as usize) {
                if u32::from(v.key_cls[k]) == SSC_STR {
                    let bs = svals[k].as_bytes();
                    row.key_p[k] = bs.as_ptr().cast::<c_char>();
                    row.key_len[k] = bs.len() as u32;
                } else {
                    row.key_i[k] = ivals[k];
                }
            }
            for p in 0..(v.npay as usize) {
                let _ = star_lazy::write_payload(
                    lz,
                    winner,
                    pay_att[p] as u64,
                    (&raw mut row).cast(),
                    p as u64,
                )?;
            }
            let _ = star_lazy::copy_tid(winner, (&raw mut tid).cast())?;
            row_id = add_star_row((v.dim_cx).cast(), d, &row)?;
        }
        sift_rs_lazy_shared_store(
            v,
            hash,
            ivals.as_ptr(),
            svals.as_ptr(),
            !winner.is_null(),
            &row,
            if !winner.is_null() { &tid } else { ptr::null() },
        );
        Ok(row_id)
    }
}
#[derive(Debug)]
pub struct SharedLookupHostArgs<'a0, 'a1, 'a2, 'a3> {
    pub v: &'a0 CLazyProbeView,
    pub lz: *mut sift_abi::PgNode,
    pub probe_cx: *mut sift_abi::PgNode,
    pub lz_slot: *mut sift_abi::PgNode,
    pub pay_att: &'a1 [i16],
    pub d: *mut CSiftStarDim,
    pub hash: u64,
    pub ivals: &'a2 [i64; SIFT_STAR_MAX_KEYS],
    pub svals: &'a3 [CSiftStrView; SIFT_STAR_MAX_KEYS],
}
pub unsafe fn shared_lookup_host(
    SharedLookupHostArgs {
        v,
        lz,
        probe_cx,
        lz_slot,
        pay_att,
        d,
        hash,
        ivals,
        svals,
    }: SharedLookupHostArgs<'_, '_, '_, '_>,
) -> Result<Option<u32>, SiftError> {
    unsafe {
        let mut ent = ptr::null_mut();
        let mut row: CSiftStarRow = core::mem::zeroed();
        let rc =
            sift_rs_lazy_shared_probe(v, hash, ivals.as_ptr(), svals.as_ptr(), &mut ent, &mut row);
        if rc == 0 {
            return Ok(None);
        }
        if rc == 1 {
            return Ok(Some(0));
        }
        if rc == 2 {
            return Ok(Some(add_star_row((v.dim_cx).cast(), d, &row)?));
        }
        let ent_ref = &mut *ent;
        let can_cache = v.sh_present
            && *v.sh_arena_cap + u64::from(*v.sh_cap) * (size_of::<CLazySharedEnt>() as u64)
                < v.sh_budget;
        let _ = crate::plan::host::pg::reset_context(probe_cx)?;
        let old = crate::plan::host::pg::switch(probe_cx);
        let fetched =
            star_lazy::fetch_row_version(lz, (&raw const ent_ref.tid).cast_mut().cast())? != 0;
        if !fetched {
            let _ = crate::plan::host::pg::switch(old);
            return Ok(None);
        }
        let mut filled = 0u32;
        for p in 0..(v.npay as usize) {
            if ((ent_ref.pay_valid >> v.shared_pay_map[p]) & 1) != 0 {
                continue;
            }
            let _ = star_lazy::write_payload(
                lz,
                lz_slot,
                pay_att[p] as u64,
                (&raw mut row).cast(),
                p as u64,
            )?;
            filled |= 1u32 << p;
        }
        let _ = crate::plan::host::pg::switch(old);
        if can_cache {
            for p in 0..(v.npay as usize) {
                if ((filled >> p) & 1) != 0 {
                    sift_rs_lazy_shared_put_pay(v, &mut *ent, p as c_int, &row);
                }
            }
        }
        sift_rs_lazy_shared_finish_row(v, &*ent, ivals.as_ptr(), svals.as_ptr(), filled, &mut row);
        Ok(Some(add_star_row((v.dim_cx).cast(), d, &row)?))
    }
}
#[inline]
pub fn zero_svals() -> [CSiftStrView; SIFT_STAR_MAX_KEYS] {
    unsafe { core::mem::zeroed() }
}
pub fn lazy_probe(
    d: *mut CSiftStarDim,
    p: *const CSiftStarProbe,
    match_out: *mut u32,
) -> Result<u32, SiftError> {
    unsafe {
        let (lz, pn) = ((*d).lazy, u32::from((*p).n));
        let m1 = star_lazy::starlazy_spec_fields(lz.cast())?;
        let arrs = star_lazy::starlazy_idx_col_fields(lz.cast())?;
        let m10 = star_lazy::lazy_probe_state(lz.cast())?;
        let f4 = star_lazy::lazy_slot_state(lz.cast())?;
        let (probe_cx, econtext, lz_slot, best_slot, qual) = (m10[0], f4[0], f4[1], f4[2], f4[3]);
        let spec = &*m1.1.cast::<SiftRsLazySpecPrefix>();
        let idx_col = opt_slice(arrs[1].cast::<i16>(), spec.nkeys as usize);
        let eq_proc = opt_slice(arrs[2].cast::<u32>(), spec.nkeys as usize);
        let const_skey = arrs[3].cast::<u8>();
        let dim_cx = *lz.cast::<*mut sift_abi::PgNode>().add(1);
        let mut view: CLazyProbeView = core::mem::zeroed();
        fill_probe_view(lz.cast(), dim_cx.cast(), &mut view)?;
        let pay_att = opt_slice(arrs[0].cast::<i16>(), view.npay as usize);
        sift_rs_lazy_maybe_reset(&view, d);
        let mut hits = 0u32;
        let mut pending_row = [0u32; VEC_LEN];
        let mut pending_slot = [0u32; VEC_LEN];
        let mut unique_slots = [0u32; VEC_LEN];
        let mut uncached = [0u32; VEC_LEN];
        let mut skeys = [0u8; (2 * SIFT_STAR_MAX_KEYS + 1) * SKEY_BYTES];
        let mut base = 0u32;
        while base < pn {
            let chunk = (pn - base).min(VEC_LEN as u32);
            let (mut npending, mut nunique, mut nuncached) = (0u32, 0u32, 0u32);
            hits += sift_rs_lazy_probe_chunk(SiftRsLazyProbeChunkArgs {
                view: &view,
                d,
                p: &*p,
                base,
                chunk,
                match_out,
                pending_row: pending_row.as_mut_ptr(),
                pending_slot: pending_slot.as_mut_ptr(),
                npending_out: &mut npending,
                unique_slots: unique_slots.as_mut_ptr(),
                nunique_out: &mut nunique,
            });
            for &slot in &unique_slots[..(nunique as usize)] {
                let mut ivals = [0i64; SIFT_STAR_MAX_KEYS];
                let mut svals = zero_svals();
                let hash = {
                    sift_rs_lazy_extract_slot_keys(
                        &view,
                        slot,
                        ivals.as_mut_ptr(),
                        svals.as_mut_ptr(),
                    );
                    (*(*view.memo).add(slot as usize)).hash
                };
                if let Some(rid) = shared_lookup_host(SharedLookupHostArgs {
                    v: &view,
                    lz: lz.cast(),
                    probe_cx,
                    lz_slot,
                    pay_att,
                    d,
                    hash,
                    ivals: &ivals,
                    svals: &svals,
                })? {
                    (*(*view.memo).add(slot as usize)).row = rid;
                } else {
                    uncached[nuncached as usize] = slot;
                    nuncached += 1;
                }
            }
            let mut u = 0u32;
            while u < nuncached {
                let end_excl = sift_rs_lazy_range_end(&view, uncached.as_ptr(), nuncached, u);
                let _ = crate::plan::host::pg::reset_context(probe_cx)?;
                let old = crate::plan::host::pg::switch(probe_cx);
                if spec.nconst > 0 {
                    ptr::copy_nonoverlapping(
                        const_skey,
                        skeys.as_mut_ptr(),
                        (spec.nconst as usize) * SKEY_BYTES,
                    );
                }
                if end_excl > u + 1 {
                    let slots = &uncached[(u as usize)..(end_excl as usize)];
                    let lc = (spec.nkeys - 1) as usize;
                    let lic = (spec.nconst as usize) + lc;
                    let lk = view.col_to_key[lc] as usize;
                    let mut iv_lo = [0i64; SIFT_STAR_MAX_KEYS];
                    let mut sv_lo = zero_svals();
                    let hi_key = {
                        sift_rs_lazy_extract_slot_keys(
                            &view,
                            slots[0],
                            iv_lo.as_mut_ptr(),
                            sv_lo.as_mut_ptr(),
                        );
                        (*(*view.memo).add(slots[slots.len() - 1] as usize))
                            .key
                            .ival[lk]
                    };
                    for c in 0..lc {
                        let k = view.col_to_key[c] as usize;
                        let ic = (spec.nconst as usize) + c;
                        set_key(
                            [
                                skeys.as_mut_ptr() as usize as u64 + (ic * SKEY_BYTES) as u64,
                                (ic + 1) as u64,
                                BT_EQ_STRAT | (u64::from(eq_proc[k]) << 16),
                                u64::from(spec.key_typid[k]),
                                iv_lo[k] as u64,
                                ((&raw const sv_lo[k]).cast_mut().cast::<c_void>()) as usize as u64,
                            ],
                            spec.key_coll[k],
                        )?;
                    }
                    let ix_rel = m10[2];
                    let ge = star_lazy::btree_strategy_function(
                        ix_rel,
                        lic as u64,
                        u64::from(spec.key_typid[lk]),
                        BT_GE_STRAT,
                    )?;
                    let le = star_lazy::btree_strategy_function(
                        ix_rel,
                        lic as u64,
                        u64::from(spec.key_typid[lk]),
                        BT_LE_STRAT,
                    )?;
                    let zsv: CSiftStrView = core::mem::zeroed();
                    for (off, strat, proc_o, val) in [
                        (lic, BT_GE_STRAT, ge, iv_lo[lk]),
                        (lic + 1, BT_LE_STRAT, le, hi_key),
                    ] {
                        set_key(
                            [
                                skeys.as_mut_ptr() as usize as u64 + (off * SKEY_BYTES) as u64,
                                (lic + 1) as u64,
                                strat | (proc_o << 16),
                                u64::from(spec.key_typid[lk]),
                                val as u64,
                                ((&raw const zsv).cast_mut().cast::<c_void>()) as usize as u64,
                            ],
                            spec.key_coll[lk],
                        )?;
                    }
                    let _ = star_lazy::rescan(
                        lz.cast(),
                        skeys.as_ptr().cast_mut().cast(),
                        (spec.nconst + spec.nkeys + 1) as u64,
                        1,
                    )?;
                    let finish_slot = |slot, winner| -> Result<(), SiftError> {
                        let (mut ivc, mut svc) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                        let h = {
                            sift_rs_lazy_extract_slot_keys(
                                &view,
                                slot,
                                ivc.as_mut_ptr(),
                                svc.as_mut_ptr(),
                            );
                            (*(*view.memo).add(slot as usize)).hash
                        };
                        let rid = finish_winner(FinishWinnerArgs {
                            v: &view,
                            lz: lz.cast(),
                            pay_att,
                            d,
                            hash: h,
                            ivals: &ivc,
                            svals: &svc,
                            winner,
                        })?;
                        (*(*view.memo).add(slot as usize)).row = rid;
                        Ok(())
                    };
                    let (mut cur, mut cur_has_winner) = (0usize, false);
                    let forward = 1;
                    while cur < slots.len() {
                        if star_lazy::next_slot(lz.cast(), 1, forward)? == 0 {
                            break;
                        }
                        let kd =
                            executor::slot_value(lz_slot, (spec.key_attnum[lk] as u64) as i64)?;
                        if kd.1 != 0 {
                            continue;
                        }
                        let kv = star_lazy::int_key(u64::from(spec.key_typid[lk]), kd.0)? as i64;
                        while cur < slots.len() {
                            let ck = (*(*view.memo).add(slots[cur] as usize)).key.ival[lk];
                            if ck >= kv {
                                break;
                            }
                            finish_slot(
                                slots[cur],
                                if cur_has_winner {
                                    best_slot
                                } else {
                                    ptr::null_mut::<sift_abi::PgNode>().cast()
                                },
                            )?;
                            cur += 1;
                            cur_has_winner = false;
                            if !best_slot.is_null() {
                                let _ = crate::plan::host::pg::clear_tuple(best_slot)?;
                            }
                        }
                        if cur >= slots.len() {
                            break;
                        }
                        let ck = (*(*view.memo).add(slots[cur] as usize)).key.ival[lk];
                        if ck > kv {
                            continue;
                        }
                        if !qual.is_null() {
                            let _ = executor::reset_expression_context(econtext)?;
                            if crate::plan::host::pg::exec_qual(qual, econtext, ptr::null_mut())?
                                == 0
                            {
                                continue;
                            }
                        }
                        if spec.ntb == 0 {
                            finish_slot(slots[cur], lz_slot)?;
                            cur += 1;
                        } else if !cur_has_winner
                            || slot_better(lz.cast(), spec, lz_slot, best_slot)?
                        {
                            let _ = crate::plan::host::pg::copy_slot(best_slot, lz_slot)?;
                            let _ = star_lazy::save_tid(lz.cast())?;
                            cur_has_winner = true;
                        }
                    }
                    while cur < slots.len() {
                        finish_slot(
                            slots[cur],
                            if cur_has_winner {
                                best_slot
                            } else {
                                ptr::null_mut::<sift_abi::PgNode>().cast()
                            },
                        )?;
                        cur += 1;
                        cur_has_winner = false;
                    }
                    let _ = crate::plan::host::pg::switch(old);
                    u = end_excl;
                } else {
                    let slot = uncached[u as usize];
                    let (mut ivals, mut svals) = ([0i64; SIFT_STAR_MAX_KEYS], zero_svals());
                    let hash = {
                        sift_rs_lazy_extract_slot_keys(
                            &view,
                            slot,
                            ivals.as_mut_ptr(),
                            svals.as_mut_ptr(),
                        );
                        (*(*view.memo).add(slot as usize)).hash
                    };
                    for k in 0..(spec.nkeys as usize) {
                        let pos = (idx_col[k] - 1) as usize;
                        set_key(
                            [
                                skeys.as_mut_ptr() as usize as u64 + (pos * SKEY_BYTES) as u64,
                                idx_col[k] as u64,
                                BT_EQ_STRAT | (u64::from(eq_proc[k]) << 16),
                                u64::from(spec.key_typid[k]),
                                ivals[k] as u64,
                                ((&raw const svals[k]).cast_mut().cast::<c_void>()) as usize as u64,
                            ],
                            spec.key_coll[k],
                        )?;
                    }
                    let _ = star_lazy::rescan(
                        lz.cast(),
                        skeys.as_ptr().cast_mut().cast(),
                        (spec.nconst + spec.nkeys) as u64,
                        0,
                    )?;
                    let mut winner = ptr::null_mut::<sift_abi::PgNode>();
                    while star_lazy::next_slot(lz.cast(), 0, spec.dir as u32 as u64)? != 0 {
                        if !qual.is_null() {
                            let _ = executor::reset_expression_context(econtext)?;
                            if crate::plan::host::pg::exec_qual(qual, econtext, ptr::null_mut())?
                                == 0
                            {
                                continue;
                            }
                        }
                        if spec.ntb == 0 {
                            winner = lz_slot.cast();
                            break;
                        }
                        if winner.is_null() || slot_better(lz.cast(), spec, lz_slot, best_slot)? {
                            let _ = crate::plan::host::pg::copy_slot(best_slot, lz_slot)?;
                            let _ = star_lazy::save_tid(lz.cast())?;
                            winner = best_slot.cast();
                        }
                    }
                    let rid = finish_winner(FinishWinnerArgs {
                        v: &view,
                        lz: lz.cast(),
                        pay_att,
                        d,
                        hash,
                        ivals: &ivals,
                        svals: &svals,
                        winner: winner.cast(),
                    })?;
                    let _ = crate::plan::host::pg::switch(old);
                    (*(*view.memo).add(slot as usize)).row = rid;
                    u += 1;
                }
            }
            hits += sift_rs_lazy_probe_scatter(
                &view,
                pending_row.as_ptr(),
                pending_slot.as_ptr(),
                npending,
                match_out,
            );
            base += VEC_LEN as u32;
        }
        Ok(hits)
    }
}
pub fn first_row_open(
    x_u64: *mut sift_abi::PgNode,
    f_u64: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let x = &*x_u64.cast::<CSiftAggExt>();
        if x.empty_reads == SAGG_EMPTY_ALL {
            return Ok(SSO_SCAN);
        }
        if x.empty_reads == SAGG_EMPTY_FIRST {
            let init = star_leaves::first_row(f_u64, x.first_quals.cast())?;
            let (ec, slot, row, scan) = (init.0, init.1, init.2, init.3);
            let _ = executor::set_scan_tuple(ec, row);
            let fq = *f_u64.cast::<u64>().add(2);
            while star_leaves::scan_next_row(scan, slot)? != 0 {
                let _ = crate::plan::host::pg::ast_check_stack()?;
                let _ = executor::reset_expression_context(ec)?;
                let _ = crate::plan::host::pg::copy_slot(row, slot)?;
                if crate::plan::host::pg::exec_qual(
                    fq as usize as *mut sift_abi::PgNode,
                    ec,
                    ptr::null_mut(),
                )? != 0
                {
                    break;
                }
            }
            let _ = star_leaves::scan_end(f_u64, scan)?;
            let _ = crate::plan::host::pg::drop_slot(row)?;
            let _ = crate::plan::host::pg::drop_slot(slot)?;
            let _ = executor::free_expression_context(ec)?;
        }
        Ok(SSO_EMPTY)
    }
}
pub unsafe extern "C" fn sift_star_lazy_probe(
    d: *mut CSiftStarDim,
    p: *const CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    unsafe { s1_pg_call(0u32, || lazy_probe(d, p, match_out)) }
}
pub unsafe fn sift_star_host_run_view(r: *const CSiftAggStarRun, out: *mut S1StarRunParView) {
    unsafe {
        (*out).ndims = (*(*r).x).ndims;
        (*out).dim = (*r).dim.as_ptr().cast_mut();
        (*out).found = (*r).found.as_ptr().cast_mut();
    }
}
pub unsafe fn sift_agg_star_map(r: *mut sift_abi::handles::SiftAggStarRun, src: *const c_char) {
    let r: *mut sift_abi::PgNode = r.cast();
    unsafe {
        s1_pg_call((), || {
            star_map_impl(r, (src.cast_mut().cast::<c_void>()) as usize as u64)
        })
    };
}
pub unsafe fn sift_agg_star_passes(r: *const CSiftAggStarRun) -> u32 {
    unsafe { (*r).passes }
}
fn set_key(a: [u64; 6], coll: u32) -> Result<(), SiftError> {
    star_lazy::init_scan_key(
        a[0] as usize as *mut sift_abi::PgNode,
        a[1],
        a[2],
        a[3],
        a[4],
        a[5] as usize as *mut sift_abi::PgNode,
        i64::from(coll),
    )?;
    Ok(())
}
