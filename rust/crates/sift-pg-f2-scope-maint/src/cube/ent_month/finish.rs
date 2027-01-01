use super::run_writer::em_close_runs;
use super::spill::{EmSink, em_merge, em_write_run};
use super::*;
use crate::cube::out::ScopeOut;
pub unsafe fn sift_rs_f2a_em_get(
    ar: &mut SiftEntityMonthAccC,
    mut k: EmKeyC,
    part_ok: bool,
) -> Result<Option<u32>, sift_host::SiftError> {
    unsafe {
        if ar.sparse {
            return Ok(None);
        }
        if ar.drop_part_id {
            k.part_id = 0;
        }
        if ar.last_valid
            && ar.last_idx < ar.n
            && ar.last_key.entity_id == k.entity_id
            && ar.last_key.month_id == k.month_id
            && ar.last_key.is_excl == k.is_excl
            && ar.last_key.part_id == k.part_id
        {
            sift_f2a_em_test_note_slot_cache_hit();
            return Ok(Some(ar.last_idx));
        }
        if ar.ht_cap == 0 {
            sift_rs_f2a_em_rehash(ar, 256)?;
        }
        let h64 = em_hash64(&k);
        let mut at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
        loop {
            let entry = sift_pg_base::guard::opt_slice_mut(ar.ht, ar.ht_cap as usize)[at as usize];
            if entry == 0 {
                break;
            }
            let idx = entry - 1;
            let slot = em_slot_at(ar, idx);
            let hk = (*slot.cast::<EmSlotHdrC>()).k;
            if hk.entity_id == k.entity_id
                && hk.month_id == k.month_id
                && hk.is_excl == k.is_excl
                && hk.part_id == k.part_id
            {
                ar.last_key = k;
                ar.last_idx = idx;
                ar.last_valid = true;
                return Ok(Some(idx));
            }
            at = (at + 1) & (ar.ht_cap - 1);
        }
        if ar.n == ar.max_entries {
            if sift_rs_f2a_em_collapse_parts(ar)? {
                k.part_id = 0;
                return sift_rs_f2a_em_get(ar, k, part_ok);
            }
            sift_em_drop(Some(ar));
            return Ok(None);
        }
        em_hll_add(&mut ar.hll, h64);
        if !ar.drop_part_id {
            let gk =
                EmKeyC { entity_id: k.entity_id, part_id: 0, month_id: k.month_id, is_excl: k.is_excl, pad: [0; 3] };
            em_hll_add(&mut ar.global_hll, em_hash64(&gk));
        }
        ar.hll_adds = ar.hll_adds.wrapping_add(1);
        if (ar.hll_adds & (EM_CHECK_STRIDE as u32 - 1)) == 0 {
            em_hll_union(ar);
            if em_too_sparse(ar) {
                if sift_rs_f2a_em_collapse_parts(ar)? {
                    k.part_id = 0;
                    return sift_rs_f2a_em_get(ar, k, part_ok);
                }
                sift_em_drop(Some(ar));
                return Ok(None);
            }
        }
        if part_ok && ar.n > 0 && em_mem_used(ar) + em_slot_width(ar) > ar.budget {
            if sift_rs_f2a_em_part_open(ar)? {
                return Ok(None);
            }
        }
        let mut cap = ar.cap;
        if ar.n == ar.cap || (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) {
            let width = em_slot_width(ar);
            let next_ht = if (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) { ar.ht_cap * 2 } else { ar.ht_cap };
            let overhead = (next_ht as usize) * size_of::<u32>() + ar.dim_bytes + (ar.nparts as usize) * EM_PART_MEM;
            let slot_budget = if ar.ndim_all > 0 || ar.nparts > 0 { ar.budget / 2 } else { ar.budget };
            if ar.n == ar.cap {
                let grown = if ar.cap == 0 { 64u64 } else { u64::from(ar.cap) * 2 };
                cap = grown.min(u64::from(ar.max_entries)) as u32;
            }
            let ov_nodim = overhead - ar.dim_bytes;
            let max_by_b = (slot_budget.saturating_sub(ov_nodim)) / width;
            cap = (cap as usize).min(max_by_b).max((ar.cap as usize).max(1)) as u32;
            if ar.n > 0 && (cap == ar.n || (cap as usize) * width + overhead > ar.budget) {
                if part_ok && sift_rs_f2a_em_part_open(ar)? {
                    return Ok(None);
                }
                sift_rs_f2a_em_spill(ar)?;
                if ar.sparse {
                    return Ok(None);
                }
                if ar.n > 0 || (ar.drop_part_id && k.part_id != 0) {
                    return sift_rs_f2a_em_get(ar, k, part_ok);
                }
                at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
                cap = ar.cap;
            }
        }
        if cap > ar.cap {
            let sz = (cap as usize) * ar.slot_size;
            ar.cap = cap;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ar.mcxt);
            ar.slots = (if ar.slots.is_null() { palloc_huge(sz, false) } else { repalloc_huge(ar.slots.cast(), sz) })
                .cast::<c_char>();
            if ar.ndim_all > 0 {
                let dsz = (ar.cap as usize) * (ar.ndim_all as usize) * size_of::<SiftScopeDimC>();
                ar.slot_dims = (if ar.slot_dims.is_null() {
                    palloc_huge(dsz, false)
                } else {
                    repalloc_huge(ar.slot_dims.cast(), dsz)
                })
                .cast::<SiftScopeDimC>();
            }
            drop(_mcxt);
        }
        let idx = ar.n;
        let slot = em_slot_at(ar, idx);
        sift_pg_base::guard::opt_slice_mut(slot, ar.slot_size).fill(0);
        let h = &mut *slot.cast::<EmSlotHdrC>();
        h.k = k;
        set_slot_dim_slot(h, idx);
        if !ar.slot_dims.is_null() {
            let ds = em_slot_dims(ar, idx);
            sift_pg_base::zero::zero_slice(ds, ar.ndim_all as usize);
            sift_scube_dim_init_arr(&ar.shape, ds);
        }
        ar.n += 1;
        if u64::from(ar.n) * 2 > u64::from(ar.ht_cap) {
            sift_rs_f2a_em_rehash(ar, ar.ht_cap * 2)?;
        } else {
            ar.ht.add(at as usize).write(ar.n);
        }
        ar.last_key = k;
        ar.last_idx = idx;
        ar.last_valid = true;
        Ok(Some(idx))
    }
}
pub(crate) unsafe fn sift_rs_f2a_em_add_cube_map(
    ar: Option<&mut SiftEntityMonthAccC>,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(ar) = ar else {
            return Ok(());
        };
        if src.row_count == 0 || !em_accept_entity(ar, entity_id)? {
            return Ok(());
        }
        if ar.n > 0 && em_mem_used(ar) > ar.budget {
            sift_rs_f2a_em_spill(ar)?;
        }
        let k = EmKeyC { entity_id, part_id: ar.cur_part_id, month_id, is_excl, pad: [0; 3] };
        let Some(slot_idx) = sift_rs_f2a_em_get(ar, k, false)? else {
            return Ok(());
        };
        em_slot_add_cube(ar, em_slot_at(ar, slot_idx), src, true)
    }
}
unsafe fn em_accept_entity(ar: &mut SiftEntityMonthAccC, entity_id: i64) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if ar.sparse {
            return Ok(false);
        }
        if ar.shard_n > 1 && ((entity_id as u64) % u64::from(ar.shard_n)) != u64::from(ar.shard_id) {
            return Ok(false);
        }
        ar.calls = ar.calls.wrapping_add(1);
        if (ar.calls & (EM_CHECK_STRIDE as u32 - 1)) == 0 && sift_rs_f2a_em_aborted(ar)? {
            return Ok(false);
        }
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_em_add_cube(
    a: Option<&mut SiftEntityMonthAccC>,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_em_add_cube_map(a, entity_id, month_id, is_excl, src) }
}
pub(crate) unsafe fn sift_rs_f2a_em_add_row_map(
    ar: Option<&mut SiftEntityMonthAccC>,
    entity_id: i64,
    r: &SiftScopeRowsC,
    row: u32,
    is_excl: u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(ar) = ar else {
            return Ok(());
        };
        if !em_accept_entity(ar, entity_id)? {
            return Ok(());
        }
        let ri = row as usize;
        let month_id = if !r.time.is_null()
            && (r.time_null.is_null() || { sift_pg_base::guard::opt_slice(r.time_null, r.n as usize)[ri] == 0 })
        {
            scope_month_of(sift_pg_base::guard::opt_slice(r.time, r.n as usize)[ri])
        } else {
            SIFT_SCOPE_NO_MONTH
        };
        let k = EmKeyC { entity_id, part_id: ar.cur_part_id, month_id, is_excl, pad: [0; 3] };
        sift_rs_f2a_em_add_row_key(ar, &k, r, row)
    }
}
unsafe fn fold_rows(
    a: &mut SiftEntityMonthAccC,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    entity_id: i64,
    is_excl: u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !src.has_rows() {
            return Ok(false);
        }
        let mut rows = SiftScopeRowsFullC::default();
        src.rows(gidx, &mut rows)?;
        let rb = rows.as_rows();
        for r in 0..rb.n {
            sift_rs_f2a_em_add_row_map(Some(a), entity_id, rb, r, is_excl)?;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f2a_em_fold_granule(
    a: Option<&mut SiftEntityMonthAccC>,
    src: Option<&crate::cube::abi::SiftScopeGranSourceC>,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    gc: Option<&SiftScopeGranCubeC>,
    by_month: bool,
    is_excl: u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(a) = a else {
            return Ok(false);
        };
        if !sift_em_live(Some(a)) {
            return Ok(false);
        }
        let src = src.ok_or_else(|| sift_host::SiftError::invariant("entity_month: missing granule source"))?;
        let entity_id = h.member.min;
        if by_month && h.time.nnull > 0 && h.time.nnull < h.nrows && fold_rows(a, src, gidx, entity_id, is_excl)? {
            return Ok(true);
        }
        let own;
        let gcr = match gc {
            Some(gc) => gc,
            None => {
                own = src.cube(gidx)?;
                &own
            }
        };
        if by_month && !gcr.months.is_null() {
            let mt = &*gcr.months;
            if mt.n > 0 {
                for me in sift_pg_base::guard::opt_slice(mt.e, mt.n.max(0) as usize) {
                    sift_rs_f2a_em_add_cube_map(Some(a), entity_id, me.month_id, is_excl, &me.cube)?;
                }
                return Ok(false);
            }
        }
        if by_month && h.time.nnull == 0 && h.nrows > 0 && fold_rows(a, src, gidx, entity_id, is_excl)? {
            return Ok(true);
        }
        if !gcr.all.is_null() && (*gcr.all).row_count > 0 {
            sift_rs_f2a_em_add_cube_map(Some(a), entity_id, SIFT_SCOPE_NO_MONTH, is_excl, &*gcr.all)?;
        }
        Ok(false)
    }
}
pub unsafe fn sift_rs_f2a_em_finish(
    ar: &mut SiftEntityMonthAccC,
    out: &mut dyn ScopeOut,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_em(2);
        if ar.sparse || sift_rs_f2a_em_aborted(ar)? {
            return Ok(false);
        }
        em_hll_union(ar);
        if em_too_sparse(ar) && !sift_rs_f2a_em_collapse_parts(ar)? {
            sift_em_drop(Some(ar));
            return Ok(false);
        }
        sift_rs_f2a_em_drain_parts(ar)?;
        if ar.sparse {
            return Ok(false);
        }
        if ar.n == 0 && ar.nruns == 0 {
            return Ok(true);
        }
        if !ar.drop_part_id && ar.nparts_seen >= 2 && ar.max_entries != u32::MAX {
            let raw_entries = u64::from(ar.n) + (0..(ar.nruns as usize)).map(|r| ar.runs[r].n).sum::<u64>();
            if raw_entries > u64::from(ar.max_entries)
                || sift_em_hll_estimate(&ar.hll[..EM_HLL_M]) > f64::from(ar.max_entries) * 0.85
            {
                let _collapsed = sift_rs_f2a_em_collapse_parts(ar)?;
            }
        }
        while ar.nruns + u32::from(ar.n != 0) > ar.fan_in {
            let total = ar.nruns + u32::from(ar.n != 0);
            let take = 2 + (total - 2) % (ar.fan_in - 1);
            let first = ar.nruns - take + u32::from(ar.n != 0);
            em_write_run(ar, first)?;
            em_release_dims(ar, false);
            ar.n = 0;
        }
        let mut eo = EmOut::new(out, 0, ptr::null_mut())?;
        let (max_entries, abort_flag) = (ar.max_entries, ar.abort_flag);
        let res = em_merge(ar, 0, &mut EmSink::Finish(&mut eo, max_entries, abort_flag));
        em_release_dims(ar, true);
        ar.n = 0;
        ar.last_valid = false;
        em_close_runs(ar);
        let ok = res?;
        if ok {
            eo.finish()?;
        }
        Ok(ok)
    }
}
