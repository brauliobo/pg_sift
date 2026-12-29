use super::run_writer::em_close_runs;
use super::spill::{EmSink, em_merge, em_write_run};
use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_em_get(
    a: *mut SiftEntityMonthAccC,
    mut k: EmKeyC,
    part_ok: bool,
    slot_out: &mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = {
            *slot_out = ptr::null_mut();
            &mut *a
        };
        if ar.sparse {
            return Ok(());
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
            *slot_out = em_slot_at(ar, ar.last_idx);
            return Ok(());
        }
        if ar.ht_cap == 0 {
            sift_rs_f2a_em_rehash(a, 256)?;
        }
        let h64 = em_hash64(&k);
        let mut at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
        loop {
            let entry = *ar.ht.add(at as usize);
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
                *slot_out = slot;
                return Ok(());
            }
            at = (at + 1) & (ar.ht_cap - 1);
        }
        if ar.n == ar.max_entries {
            let mut collapsed = false;
            sift_rs_f2a_em_collapse_parts(a, &mut collapsed)?;
            if collapsed {
                k.part_id = 0;
                return sift_rs_f2a_em_get(a, k, part_ok, slot_out);
            }
            sift_em_drop(a);
            return Ok(());
        }
        em_hll_add(&mut ar.hll, h64);
        if !ar.drop_part_id {
            let gk = EmKeyC {
                entity_id: k.entity_id,
                part_id: 0,
                month_id: k.month_id,
                is_excl: k.is_excl,
                pad: [0; 3],
            };
            em_hll_add(&mut ar.global_hll, em_hash64(&gk));
        }
        ar.hll_adds = ar.hll_adds.wrapping_add(1);
        if (ar.hll_adds & (EM_CHECK_STRIDE as u32 - 1)) == 0 {
            em_hll_union(ar);
            if em_too_sparse(ar) {
                let mut collapsed = false;
                sift_rs_f2a_em_collapse_parts(a, &mut collapsed)?;
                if collapsed {
                    k.part_id = 0;
                    return sift_rs_f2a_em_get(a, k, part_ok, slot_out);
                }
                sift_em_drop(a);
                return Ok(());
            }
        }
        if part_ok && ar.n > 0 && em_mem_used(ar) + em_slot_width(ar) > ar.budget {
            let mut opened = false;
            sift_rs_f2a_em_part_open(a, &mut opened)?;
            if opened {
                return Ok(());
            }
        }
        let mut cap = ar.cap;
        if ar.n == ar.cap || (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) {
            let width = em_slot_width(ar);
            let next_ht = if (u64::from(ar.n) + 1) * 2 > u64::from(ar.ht_cap) {
                ar.ht_cap * 2
            } else {
                ar.ht_cap
            };
            let overhead = (next_ht as usize) * size_of::<u32>()
                + ar.dim_bytes
                + (ar.nparts as usize) * EM_PART_MEM;
            let slot_budget = if ar.ndim_all > 0 || ar.nparts > 0 {
                ar.budget / 2
            } else {
                ar.budget
            };
            if ar.n == ar.cap {
                let grown = if ar.cap == 0 {
                    64u64
                } else {
                    u64::from(ar.cap) * 2
                };
                cap = grown.min(u64::from(ar.max_entries)) as u32;
            }
            let ov_nodim = overhead - ar.dim_bytes;
            let max_by_b = (slot_budget.saturating_sub(ov_nodim)) / width;
            cap = (cap as usize).min(max_by_b).max((ar.cap as usize).max(1)) as u32;
            if ar.n > 0 && (cap == ar.n || (cap as usize) * width + overhead > ar.budget) {
                if part_ok {
                    let mut opened = false;
                    sift_rs_f2a_em_part_open(a, &mut opened)?;
                    if opened {
                        return Ok(());
                    }
                }
                sift_rs_f2a_em_spill(a)?;
                if ar.sparse {
                    return Ok(());
                }
                if ar.n > 0 || (ar.drop_part_id && k.part_id != 0) {
                    return sift_rs_f2a_em_get(a, k, part_ok, slot_out);
                }
                at = ((h64 ^ (h64 >> 32)) as u32) & (ar.ht_cap - 1);
                cap = ar.cap;
            }
        }
        if cap > ar.cap {
            let sz = (cap as usize) * ar.slot_size;
            ar.cap = cap;
            let old = sift_f2a_mcxt_switch(ar.mcxt);
            ar.slots = (if ar.slots.is_null() {
                palloc_huge(sz, false)
            } else {
                repalloc_huge(ar.slots.cast(), sz)
            })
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
            sift_f2a_mcxt_switch(old);
        }
        let slot = em_slot_at(ar, ar.n);
        ptr::write_bytes(slot, 0, ar.slot_size);
        let h = &mut *slot.cast::<EmSlotHdrC>();
        h.k = k;
        set_slot_dim_slot(h, ar.n);
        if !ar.slot_dims.is_null() {
            let ds = em_slot_dims(ar, ar.n);
            ptr::write_bytes(ds, 0, ar.ndim_all as usize);
            sift_scube_dim_init_arr(&ar.shape, ds);
        }
        ar.n += 1;
        if u64::from(ar.n) * 2 > u64::from(ar.ht_cap) {
            sift_rs_f2a_em_rehash(a, ar.ht_cap * 2)?;
        } else {
            *ar.ht.add(at as usize) = ar.n;
        }
        ar.last_key = k;
        ar.last_idx = ar.n - 1;
        ar.last_valid = true;
        *slot_out = slot;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_em_add_cube_map(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if a.is_null() {
            return SiftStatus::Ok;
        }
        let (ar, sr) = (&mut *a, &*src);
        if sr.row_count == 0 {
            return SiftStatus::Ok;
        }
        match em_accept_entity(a, entity_id, err) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        if ar.n > 0 && em_mem_used(ar) > ar.budget {
            crate::try_status!(crate::status_of(err, sift_rs_f2a_em_spill(a)));
        }
        let k = EmKeyC {
            entity_id,
            part_id: ar.cur_part_id,
            month_id,
            is_excl,
            pad: [0; 3],
        };
        let mut slot = ptr::null_mut();
        let st = crate::status_of(err, sift_rs_f2a_em_get(a, k, false, &mut slot));
        if !st.is_ok() || slot.is_null() {
            return st;
        }
        crate::status_of(err, em_slot_add_cube(ar, slot, sr, map, true))
    })
}
unsafe fn em_accept_entity(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let ar = &mut *a;
        if ar.sparse {
            return Ok(false);
        }
        if ar.shard_n > 1 && ((entity_id as u64) % u64::from(ar.shard_n)) != u64::from(ar.shard_id)
        {
            return Ok(false);
        }
        ar.calls = ar.calls.wrapping_add(1);
        if (ar.calls & (EM_CHECK_STRIDE as u32 - 1)) == 0 {
            let mut ab = false;
            crate::check_status(crate::status_of(err, sift_rs_f2a_em_aborted(a, &mut ab)))?;
            if ab {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn try_fold_rows_used(
    a: *mut SiftEntityMonthAccC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    entity_id: i64,
    is_excl: u8,
    used_rows_out: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut folded = false;
    crate::check_status(unsafe { fold_rows(a, src, gidx, entity_id, is_excl, &mut folded, err) })?;
    if folded {
        *used_rows_out = true;
    }
    Ok(folded)
}
pub unsafe fn sift_rs_f2a_em_add_cube(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    month_id: i32,
    is_excl: u8,
    src: *const SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_em_add_cube_map(a, entity_id, month_id, is_excl, src, ptr::null()) }
}
pub(crate) unsafe fn sift_rs_f2a_em_add_row_map(
    a: *mut SiftEntityMonthAccC,
    entity_id: i64,
    r: *const SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    is_excl: u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if a.is_null() {
            return SiftStatus::Ok;
        }
        let (ar, rr) = (&mut *a, &*r);
        match em_accept_entity(a, entity_id, err) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        let ri = row as usize;
        let month_id =
            if !rr.time.is_null() && (rr.time_null.is_null() || { *rr.time_null.add(ri) == 0 }) {
                scope_month_of(*rr.time.add(ri))
            } else {
                SIFT_SCOPE_NO_MONTH
            };
        let k = EmKeyC {
            entity_id,
            part_id: ar.cur_part_id,
            month_id,
            is_excl,
            pad: [0; 3],
        };
        crate::status_of(err, sift_rs_f2a_em_add_row_key(a, &k, r, row, map))
    })
}
unsafe fn fold_rows(
    a: *mut SiftEntityMonthAccC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    entity_id: i64,
    is_excl: u8,
    folded_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *folded_out = false;
        let (mut has_rows, mut has_cube) = (false, false);
        sift_f2a_gran_source_caps(src, &mut has_rows, &mut has_cube);
        if !has_rows {
            return SiftStatus::Ok;
        }
        let mut rows = SiftScopeRowsFullC::default();
        let mut map = ptr::null();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_gran_source_rows_direct(src, gidx, &raw mut rows, &mut map)
        ));
        let rb = (&rows).as_rows();
        for r in 0..rb.n {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_em_add_row_map(a, entity_id, rb, r, map, is_excl)
            ));
        }
        *folded_out = true;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_f2a_em_fold_granule(
    a: *mut SiftEntityMonthAccC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    h: *const SiftScopeGranHeadC,
    mut gc: *const SiftScopeGranCubeC,
    by_month: bool,
    is_excl: u8,
    used_rows_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *used_rows_out = false;
        if !sift_em_live(a) {
            return SiftStatus::Ok;
        }
        let hr = &*h;
        let entity_id = hr.member.min;
        if by_month && hr.time.nnull > 0 && hr.time.nnull < hr.nrows {
            match try_fold_rows_used(a, src, gidx, entity_id, is_excl, &mut *(used_rows_out), err) {
                Ok(true) => return SiftStatus::Ok,
                Ok(false) => {}
                Err(st) => return st,
            }
        }
        let mut own: SiftScopeGranCubeC = FromZeros::new_zeroed();
        if gc.is_null() {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_gran_source_cube_direct(src, gidx, &raw mut own)
            ));
            gc = &raw const own;
        }
        let gcr = &*gc;
        if by_month && !gcr.months.is_null() {
            let mt = &*gcr.months;
            if mt.n > 0 {
                for me in sift_pg_base::guard::opt_slice(mt.e, mt.n.max(0) as usize) {
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_em_add_cube_map(
                            a,
                            entity_id,
                            me.month_id,
                            is_excl,
                            &me.cube,
                            gcr.map
                        )
                    ));
                }
                return SiftStatus::Ok;
            }
        }
        if by_month && hr.time.nnull == 0 && hr.nrows > 0 {
            match try_fold_rows_used(a, src, gidx, entity_id, is_excl, &mut *(used_rows_out), err) {
                Ok(true) => return SiftStatus::Ok,
                Ok(false) => {}
                Err(st) => return st,
            }
        }
        if !gcr.all.is_null() {
            if (*gcr.all).row_count > 0 {
                return crate::status_of(
                    err,
                    sift_rs_f2a_em_add_cube_map(
                        a,
                        entity_id,
                        SIFT_SCOPE_NO_MONTH,
                        is_excl,
                        gcr.all,
                        gcr.map,
                    ),
                );
            }
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_em_finish(
    a: *mut SiftEntityMonthAccC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let ar = {
            sift_f2a_phase_visit_em(2);
            *ok_out = false;
            &mut *a
        };
        if ar.sparse {
            return SiftStatus::Ok;
        }
        let mut aborted = false;
        let st = crate::status_of(err, sift_rs_f2a_em_aborted(a, &mut aborted));
        if !st.is_ok() || aborted {
            return st;
        }
        em_hll_union(ar);
        if em_too_sparse(ar) {
            let mut collapsed = false;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_em_collapse_parts(a, &mut collapsed)
            ));
            if !collapsed {
                sift_em_drop(a);
                return SiftStatus::Ok;
            }
        }
        crate::try_status!(crate::status_of(err, sift_rs_f2a_em_drain_parts(a)));
        if ar.sparse {
            return SiftStatus::Ok;
        }
        if ar.n == 0 && ar.nruns == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        while ar.nruns + u32::from(ar.n != 0) > ar.fan_in {
            let total = ar.nruns + u32::from(ar.n != 0);
            let take = 2 + (total - 2) % (ar.fan_in - 1);
            let first = ar.nruns - take + u32::from(ar.n != 0);
            crate::try_status!(crate::status_of(err, em_write_run(a, first)));
            em_release_dims(ar, false);
            ar.n = 0;
        }
        let mut eo: EmOutC = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_em_out_init(&raw mut eo, out)
        ));
        let eo = &mut eo;
        let (max_entries, abort_flag, mut ok) = (ar.max_entries, ar.abort_flag, true);
        let mut status = crate::status_of(
            err,
            em_merge(
                a,
                0,
                &mut EmSink::Finish(eo, max_entries, abort_flag),
                &mut ok,
            ),
        );
        em_release_dims(ar, true);
        ar.n = 0;
        ar.last_valid = false;
        em_close_runs(ar, false);
        if status.is_ok() && ok {
            status = crate::status_of(err, sift_rs_f2a_em_out_finish(eo));
        }
        let mut eb_f = SiftErrBuf::default();
        let st_f = crate::status_of(
            if status.is_ok() { err } else { &mut eb_f },
            sift_rs_f2a_em_out_free(eo),
        );
        let _ = sift_host_current_mcxt;
        crate::try_status!(status);
        crate::try_status!(st_f);
        *ok_out = ok;
        SiftStatus::Ok
    })
}
