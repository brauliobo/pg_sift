#[cfg(feature = "host-pg")]
pub mod key_filters;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::NodeOpt;
use crate::plan::abi::star::{CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SSC_STR, sift_star_dim_flat_map};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SSC_INT;
pub use crate::plan::consts::{SAGG_EMPTY_ALL, SAGG_EMPTY_FIRST, SSO_EMPTY, SSO_SCAN_WORD as SSO_SCAN, TAG_CONST};
use crate::plan::s1::exec::{executor, star_lazy, star_leaves};
use crate::plan::star::exec::sift_star_dim_init;
use crate::plan::star::lazy::exec::star_lazy_try;
use crate::plan::star::lazy::{CLazyShared, SiftRsLazySpecPrefix};
use crate::plan::star::lazy_probe::{
    CItemPointerData, CLazyMemoEntry, CLazyProbeView, CLazySharedEnt, LazyChunk, LazyKeys, LazyShared,
    sift_rs_lazy_extract_slot_keys, sift_rs_lazy_maybe_reset, sift_rs_lazy_probe_chunk, sift_rs_lazy_probe_scatter,
    sift_rs_lazy_range_end, sift_rs_lazy_shared_finish_row, sift_rs_lazy_shared_probe, sift_rs_lazy_shared_put_pay,
    sift_rs_lazy_shared_store,
};
use crate::plan::star::leaves::dim_leaves_reads;
use crate::plan::star::run::{
    CSiftAggStarRun, star_dim_budget_impl, star_filters_fact_impl, star_free_dim, star_set_pair_empty,
    star_shape_emptied_by_dim,
};
use core::ffi::{c_char, c_int};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
#[cfg(feature = "host-pg")]
pub use key_filters as ext;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_STAR_MAX_DIMS;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_planner::star_run_plan::StarPassDim;
use sift_vec::VEC_LEN;
pub const BT_EQ_STRAT: u64 = 3;
pub const BT_GE_STRAT: u64 = 4;
pub const BT_LE_STRAT: u64 = 2;
pub use crate::plan::star::host::key_filters::*;
use sift_pg_sys::pg::ScanKeyData;
pub fn fill_probe_view(lz: NodeOpt<'_>, v: &mut CLazyProbeView) -> Result<(), SiftError> {
    unsafe {
        let m1 = star_lazy::starlazy_spec_fields(lz)?;
        let m8 = star_lazy::starlazy_col_to_key_fields(lz)?;
        let f1 = star_lazy::starlazy_memo_cap_fields(lz)?;
        let f2 = star_lazy::starlazy_shared_fields(lz)?;
        let spec = &*m1.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
        let npay = (m8.0 & 0xffff_ffff) as i32;
        *v = FromZeros::new_zeroed();
        v.lz_raw = lz.as_ptr().cast();
        v.cx = m1.0.as_ptr().cast();
        v.dim_cx = (*lz.as_ptr().cast::<crate::plan::host::exec::leaf::lazy::LazyScan>()).dim_cx.cast();
        v.nkeys = spec.nkeys;
        v.npay = npay;
        v.can_range = (f2.0 & 1) != 0;
        let c2k = opt_slice(crate::pg::u64_const::<u8>(m8.1), spec.nkeys.max(0) as usize);
        let spm = opt_slice(crate::pg::u64_const::<i8>(m8.2), npay.max(0) as usize);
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
        v.memo = crate::pg::u64_ptr::<*mut CLazyMemoEntry>(m8.3);
        v.memo_cap = f1[1].as_ptr().cast();
        v.memo_used = f1[2].as_ptr().cast();
        v.memo_arena = f1[3].as_ptr().cast();
        v.memo_arena_used = f1[0].as_ptr().cast();
        v.memo_arena_cap = crate::pg::u64_ptr::<u64>(f2.1);
        v.orig_budget = f2.3;
        v.shared_pay_mask = (f2.0 >> 32) as u32;
        if f2.2 != 0 {
            let sh = &mut *crate::pg::u64_ptr::<CLazyShared>(f2.2);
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
    dim_cx: sift_pg_base::pg::McxtRef<'_>,
    d: &mut CSiftStarDim,
    row: &CSiftStarRow,
) -> Result<u32, SiftError> {
    dim_cx.switch(|| {
        if !star_leaves::add_dimension_row(d, row)? {
            d.shape.budget = (d.shape.budget * 2).max(d.bytes + 65536);
            if !star_leaves::add_dimension_row(d, row)? {
                return Err(SiftError::oom("sift lazy lookup row exceeds memory limit", ""));
            }
        }
        Ok(d.nrows)
    })
}
pub fn slot_better(
    lz: NodeOpt<'_>,
    spec: &SiftRsLazySpecPrefix,
    cand: NodeOpt<'_>,
    best: NodeOpt<'_>,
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
pub fn finish_winner(
    v: &CLazyProbeView,
    lz: NodeOpt<'_>,
    pay_att: &[i16],
    d: &mut CSiftStarDim,
    hash: u64,
    keys: &LazyKeys,
    winner: NodeOpt<'_>,
) -> Result<u32, SiftError> {
    unsafe {
        let mut row: CSiftStarRow = FromZeros::new_zeroed();
        let mut row_id = 0u32;
        let mut tid = CItemPointerData::INVALID;
        if winner.is_some() {
            for k in 0..(v.nkeys as usize) {
                if u32::from(v.key_cls[k]) == SSC_STR {
                    let bs = keys.strs[k].as_bytes();
                    row.key_p[k] = bs.as_ptr().cast::<c_char>();
                    row.key_len[k] = bs.len() as u32;
                } else {
                    row.key_i[k] = keys.ints[k];
                }
            }
            for p in 0..(v.npay as usize) {
                let _ = star_lazy::write_payload(
                    lz,
                    winner,
                    pay_att[p] as u64,
                    PgRef::from_raw((&raw mut row).cast()),
                    p as u64,
                )?;
            }
            let _ = star_lazy::copy_tid(winner, PgRef::from_raw((&raw mut tid).cast()))?;
            row_id = add_star_row(sift_pg_base::pg::McxtRef::from_raw(v.dim_cx), d, &row)?;
        }
        sift_rs_lazy_shared_store(v, hash, keys, (winner.is_some()).then_some((&row, tid)));
        Ok(row_id)
    }
}
pub fn shared_lookup_host(
    v: &CLazyProbeView,
    lz: NodeOpt<'_>,
    probe_cx: NodeOpt<'_>,
    lz_slot: NodeOpt<'_>,
    pay_att: &[i16],
    d: &mut CSiftStarDim,
    hash: u64,
    keys: &LazyKeys,
) -> Result<Option<u32>, SiftError> {
    unsafe {
        let mut row: CSiftStarRow = FromZeros::new_zeroed();
        let ent = match sift_rs_lazy_shared_probe(v, hash, keys, &mut row) {
            LazyShared::Miss => return Ok(None),
            LazyShared::NoRow => return Ok(Some(0)),
            LazyShared::Row => {
                return Ok(Some(add_star_row(sift_pg_base::pg::McxtRef::from_raw(v.dim_cx), d, &row)?));
            }
            LazyShared::Partial(ent) => ent,
        };
        let ent_ref = &mut *ent;
        let can_cache =
            v.sh_present && *v.sh_arena_cap + u64::from(*v.sh_cap) * (size_of::<CLazySharedEnt>() as u64) < v.sh_budget;
        let _ = crate::plan::host::pg::reset_context(probe_cx.as_ptr())?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(probe_cx.as_ptr().cast());
        let fetched = star_lazy::fetch_row_version(lz, PgRef::from_raw((&raw const ent_ref.tid) as *mut PgNode))? != 0;
        if !fetched {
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
                PgRef::from_raw((&raw mut row).cast()),
                p as u64,
            )?;
            filled |= 1u32 << p;
        }
        drop(_mcxt);
        if can_cache {
            for p in 0..(v.npay as usize) {
                if ((filled >> p) & 1) != 0 {
                    sift_rs_lazy_shared_put_pay(v, &mut *ent, p as c_int, &row);
                }
            }
        }
        sift_rs_lazy_shared_finish_row(v, &*ent, keys, filled, &mut row);
        Ok(Some(add_star_row(sift_pg_base::pg::McxtRef::from_raw(v.dim_cx), d, &row)?))
    }
}
pub fn lazy_probe(
    d: &mut CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: &mut [MaybeUninit<u32>],
) -> Result<u32, SiftError> {
    unsafe {
        let (lz, pn) = (d.lazy, u32::from(p.n));
        let m1 = star_lazy::starlazy_spec_fields(PgRef::from_raw(lz.cast()))?;
        let arrs = star_lazy::starlazy_idx_col_fields(PgRef::from_raw(lz.cast()))?;
        let m10 = star_lazy::lazy_probe_state(PgRef::from_raw(lz.cast()))?;
        let f4 = star_lazy::lazy_slot_state(PgRef::from_raw(lz.cast()))?;
        let (probe_cx, econtext, lz_slot, best_slot, qual) = (m10[0], f4[0], f4[1], f4[2], f4[3]);
        let lazy = PgRef::from_raw(lz.cast());
        let spec = &*m1.1.as_ptr().cast::<SiftRsLazySpecPrefix>();
        let keep_winner = |empty: bool| -> Result<bool, SiftError> {
            if !empty && !slot_better(lazy, spec, lz_slot, best_slot)? {
                return Ok(false);
            }
            crate::plan::host::pg::copy_slot(best_slot.as_ptr(), lz_slot.as_ptr())?;
            star_lazy::save_tid(lazy)?;
            Ok(true)
        };
        let idx_col = {
            let ptr: *const i16 = arrs[1].as_ptr().cast();
            opt_slice(ptr, spec.nkeys.max(0) as usize)
        };
        let eq_proc = {
            let ptr: *const u32 = arrs[2].as_ptr().cast();
            opt_slice(ptr, spec.nkeys.max(0) as usize)
        };
        let const_skey = arrs[3].as_ptr().cast::<MaybeUninit<ScanKeyData>>();
        let mut view: CLazyProbeView = FromZeros::new_zeroed();
        fill_probe_view(lazy, &mut view)?;
        let pay_att = {
            let ptr: *const i16 = arrs[0].as_ptr().cast();
            opt_slice(ptr, view.npay.max(0) as usize)
        };
        sift_rs_lazy_maybe_reset(&view, d);
        let mut hits = 0u32;
        let mut pending = LazyChunk::default();
        let mut uncached = [0u32; VEC_LEN];
        let mut skeys = [const { MaybeUninit::<ScanKeyData>::zeroed() }; 2 * SIFT_STAR_MAX_KEYS + 1];
        let equality_key = |key: &mut MaybeUninit<ScanKeyData>, position: usize, k: usize, values: &LazyKeys| {
            star_lazy::init_scan_key(
                PgRef::from_raw(key.as_mut_ptr().cast()),
                (position + 1) as u64,
                BT_EQ_STRAT | (u64::from(eq_proc[k]) << 16),
                u64::from(spec.key_typid[k]),
                values.ints[k] as u64,
                PgRef::from_raw(ptr::from_ref(&values.strs[k]).cast()),
                i64::from(spec.key_coll[k]),
            )
        };
        for base in (0..pn).step_by(VEC_LEN) {
            let chunk = (pn - base).min(VEC_LEN as u32) as usize;
            let mut nuncached = 0u32;
            let out = &mut match_out[base as usize..][..chunk];
            hits += sift_rs_lazy_probe_chunk(&view, d, p, base, out, &mut pending);
            for &slot in &pending.unique_slots[..pending.nunique] {
                let (hash, keys) = sift_rs_lazy_extract_slot_keys(&view, slot);
                if let Some(rid) = shared_lookup_host(&view, lazy, probe_cx, lz_slot, pay_att, d, hash, &keys)? {
                    opt_slice_mut(*view.memo, *view.memo_cap as usize)[slot as usize].row = rid;
                } else {
                    uncached[nuncached as usize] = slot;
                    nuncached += 1;
                }
            }
            let mut u = 0u32;
            while let Some(&slot) = uncached[..(nuncached as usize)].get(u as usize) {
                let end_excl = sift_rs_lazy_range_end(&view, &uncached[..nuncached as usize], u);
                let _ = crate::plan::host::pg::reset_context(probe_cx.as_ptr())?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(probe_cx.as_ptr().cast());
                if spec.nconst > 0 {
                    sift_pg_base::guard::copy_opt(const_skey, skeys.as_mut_ptr(), spec.nconst as usize);
                }
                if end_excl > u + 1 {
                    let slots = &uncached[(u as usize)..(end_excl as usize)];
                    let lc = (spec.nkeys - 1) as usize;
                    let lic = (spec.nconst as usize) + lc;
                    let lk = view.col_to_key[lc] as usize;
                    let lo = sift_rs_lazy_extract_slot_keys(&view, slots[0]).1;
                    let hi_key =
                        opt_slice(*view.memo, *view.memo_cap as usize)[slots[slots.len() - 1] as usize].key.ival[lk];
                    for c in 0..lc {
                        let k = view.col_to_key[c] as usize;
                        let ic = (spec.nconst as usize) + c;
                        equality_key(&mut skeys[ic], ic, k, &lo)?;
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
                    let zsv: CSiftStrView = FromZeros::new_zeroed();
                    for (off, strat, proc_o, val) in
                        [(lic, BT_GE_STRAT, ge, lo.ints[lk]), (lic + 1, BT_LE_STRAT, le, hi_key)]
                    {
                        star_lazy::init_scan_key(
                            PgRef::from_raw(skeys[off].as_mut_ptr().cast()),
                            (lic + 1) as u64,
                            strat | (proc_o << 16),
                            u64::from(spec.key_typid[lk]),
                            val as u64,
                            PgRef::from_raw(ptr::from_ref(&zsv).cast()),
                            i64::from(spec.key_coll[lk]),
                        )?;
                    }
                    let _ = star_lazy::rescan(
                        lazy,
                        PgRef::from_raw(skeys.as_mut_ptr().cast()),
                        (spec.nconst + spec.nkeys + 1) as u64,
                        1,
                    )?;
                    let mut finish_slot = |slot, winner| -> Result<(), SiftError> {
                        let (hash, keys) = sift_rs_lazy_extract_slot_keys(&view, slot);
                        let rid = finish_winner(&view, lazy, pay_att, d, hash, &keys, PgRef::from_raw(winner))?;
                        opt_slice_mut(*view.memo, *view.memo_cap as usize)[slot as usize].row = rid;
                        Ok(())
                    };
                    let (mut rem, mut cur_has_winner) = (slots, false);
                    let forward = 1;
                    while !rem.is_empty() {
                        if star_lazy::next_slot(lazy, 1, forward)? == 0 {
                            break;
                        }
                        let kd = executor::slot_value(lz_slot, (spec.key_attnum[lk] as u64) as i64)?;
                        if kd.1 != 0 {
                            continue;
                        }
                        let kv = star_lazy::int_key(u64::from(spec.key_typid[lk]), kd.0)? as i64;
                        while let Some((&s, rest)) = rem.split_first() {
                            let ck = opt_slice(*view.memo, *view.memo_cap as usize)[s as usize].key.ival[lk];
                            if ck >= kv {
                                break;
                            }
                            finish_slot(s, if cur_has_winner { best_slot.as_ptr() } else { ptr::null_mut() })?;
                            rem = rest;
                            cur_has_winner = false;
                            if !best_slot.is_none() {
                                let _ = crate::plan::host::pg::clear_tuple(best_slot.as_ptr())?;
                            }
                        }
                        let Some((&cur_slot, rest)) = rem.split_first() else {
                            break;
                        };
                        let ck = opt_slice(*view.memo, *view.memo_cap as usize)[cur_slot as usize].key.ival[lk];
                        if ck > kv {
                            continue;
                        }
                        if !qual.is_none() {
                            let _ = executor::reset_expression_context(econtext.as_ptr())?;
                            if crate::plan::host::pg::exec_qual(qual.as_ptr(), econtext.as_ptr(), ptr::null_mut())? == 0
                            {
                                continue;
                            }
                        }
                        if spec.ntb == 0 {
                            finish_slot(cur_slot, lz_slot.as_ptr())?;
                            rem = rest;
                        } else if keep_winner(!cur_has_winner)? {
                            cur_has_winner = true;
                        }
                    }
                    for &s in rem {
                        finish_slot(s, if cur_has_winner { best_slot.as_ptr() } else { ptr::null_mut() })?;
                        cur_has_winner = false;
                    }
                    u = end_excl;
                } else {
                    let (hash, keys) = sift_rs_lazy_extract_slot_keys(&view, slot);
                    for k in 0..(spec.nkeys as usize) {
                        let pos = (idx_col[k] - 1) as usize;
                        equality_key(&mut skeys[pos], pos, k, &keys)?;
                    }
                    let _ = star_lazy::rescan(
                        lazy,
                        PgRef::from_raw(skeys.as_mut_ptr().cast()),
                        (spec.nconst + spec.nkeys) as u64,
                        0,
                    )?;
                    let mut winner = ptr::null_mut::<PgNode>();
                    while star_lazy::next_slot(lazy, 0, spec.dir as u32 as u64)? != 0 {
                        if !qual.is_none() {
                            let _ = executor::reset_expression_context(econtext.as_ptr())?;
                            if crate::plan::host::pg::exec_qual(qual.as_ptr(), econtext.as_ptr(), ptr::null_mut())? == 0
                            {
                                continue;
                            }
                        }
                        if spec.ntb == 0 {
                            winner = lz_slot.as_ptr().cast();
                            break;
                        }
                        if keep_winner(winner.is_null())? {
                            winner = best_slot.as_ptr().cast();
                        }
                    }
                    let rid = finish_winner(&view, lazy, pay_att, d, hash, &keys, PgRef::from_raw(winner.cast()))?;
                    opt_slice_mut(*view.memo, *view.memo_cap as usize)[slot as usize].row = rid;
                    u += 1;
                }
            }
            hits += sift_rs_lazy_probe_scatter(&view, &pending, match_out);
        }
        Ok(hits)
    }
}
pub fn first_row_open(r: &CSiftAggStarRun) -> Result<u64, SiftError> {
    let x = r.ext();
    if x.empty_reads == SAGG_EMPTY_ALL {
        return Ok(SSO_SCAN);
    }
    if x.empty_reads == SAGG_EMPTY_FIRST {
        let f_u64 = r.first().cast();
        let (f_node, init, fq) = unsafe {
            let f_node = PgRef::from_raw(f_u64);
            let init = star_leaves::first_row(f_node, PgRef::from_raw(x.first_quals.cast()))?;
            (f_node, init, opt_slice(f_u64.cast::<u64>(), 3)[2])
        };
        let (ec, slot, row, scan) = (init.0, init.1, init.2, init.3);
        let _ = executor::set_scan_tuple(ec, row);
        while star_leaves::scan_next_row(scan, slot)? != 0 {
            let _ = crate::plan::host::pg::ast_check_stack()?;
            let _ = executor::reset_expression_context(ec.as_ptr())?;
            let _ = crate::plan::host::pg::copy_slot(row.as_ptr(), slot.as_ptr())?;
            if crate::plan::host::pg::exec_qual(crate::pg::node_ptr(fq), ec.as_ptr(), ptr::null_mut())? != 0 {
                break;
            }
        }
        let _ = star_leaves::scan_end(f_node, scan)?;
        let _ = crate::plan::host::pg::drop_slot(row.as_ptr())?;
        let _ = crate::plan::host::pg::drop_slot(slot.as_ptr())?;
        let _ = executor::free_expression_context(ec)?;
    }
    Ok(SSO_EMPTY)
}
pub fn sift_star_lazy_probe(d: &mut CSiftStarDim, p: &CSiftStarProbe, match_out: &mut [MaybeUninit<u32>]) -> u32 {
    pg_call_ret(0u32, || lazy_probe(d, p, match_out))
}
pub fn sift_agg_star_map(r: &mut CSiftAggStarRun, src: &[core::mem::MaybeUninit<u8>]) {
    pg_call_ret((), || star_map_impl(r, src));
}
pub fn sift_agg_star_passes(r: &CSiftAggStarRun) -> u32 {
    r.passes
}
