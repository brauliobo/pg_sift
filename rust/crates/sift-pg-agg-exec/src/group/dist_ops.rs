use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT, SVEC_DICT32};
use crate::c::sift_host_free;
use crate::common::{alloc_pg_bytes, vec_int_at, vec_is_valid};
use crate::group::abi::{CAggDistBatch, CAggSet, CSiftAggGroup, CSiftBytes, group_dist_tiers};
use crate::group::dist::{
    dict_slot_of, dist_by_row, dist_set_budget, dist_valued, flat_add, sift_dictseen_free,
    sift_distinct_count, sift_distinct_free, sift_distinct_reset, sift_distinct_set_budget,
    sift_distinct_stats, sift_dkey_free, sift_du64_count, sift_du64_free, sift_r3_dist_dict_exact,
    sift_r3_dist_dict_rows, sift_r3_dist_finish_add_fn, sift_r3_dist_finish_d,
    sift_r3_dist_fold_value_pg, sift_r3_dist_gflat_add_batch, sift_r3_dist_gflat_create,
    sift_r3_dist_gflat_move, sift_r3_dist_row_to_dist_pg, sift_rs_group_dist_dict_drain,
};
use crate::group::dist_dict::group_dist_dict_pairs_free;
use crate::group::dist_fused::sift_rs_group_dist_fused_single;
use crate::group::dist_tiered::{
    DIST_PHASE_FINISHED, DIST_PHASE_SPILLED, DIST_TIER_MOVED, group_dist_fast,
    group_dist_gflat_free, group_dist_note_peak, group_dist_tiered_free_set, group_row_takes_c,
    sift_rs_group_dist_gflat_emit, sift_rs_group_dist_tiered_finish,
    sift_rs_group_dist_tiered_rows,
};
use crate::leaf::group_dist_put_slot_prefix;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub(crate) unsafe fn group_dist_slots_by_gid(
    ht: &CSiftSaltedHT,
    out: &mut *mut *const CSiftAggSlot64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ht_ref = &*ht;
        let n = ht_ref.ext_used.max(1) as usize;
        let by_gid = crate::abi::vec::allocate(
            ptr::null_mut(),
            n * size_of::<*const CSiftAggSlot64>(),
            8,
            false,
        )?
        .cast::<*const CSiftAggSlot64>();
        for pos in 0..(ht_ref.capacity as usize) {
            if (*ht_ref.ctrl.add(pos) & 0x80) != 0 {
                let s = ht_ref.slots.add(pos);
                *by_gid.add((*s).ext_idx as usize) = s;
            }
        }
        *out = by_gid;
    }
    Ok(())
}
pub(crate) unsafe fn group_dist_gflat_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gflat = (*set).dstate.gflat;
        if gflat.is_null() {
            return Ok(());
        }
        let (tier, nd) = ((*set).dstate.tier, (*g).ndist as usize);
        for k in 0..nd {
            if !(*gflat.add(k)).is_null() {
                crate::leaf::dist_rows::dist_gflat_move(g, set, k as u32)?;
            }
            *tier.add(k) = DIST_TIER_MOVED;
        }
    }
    Ok(())
}
pub(crate) unsafe fn group_dist_enter_spill(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::group::dist_tiered::group_dist_flush_set(g, set)?;
        group_dist_gflat_flush(g, set)?;
        (*set).dstate.phase = DIST_PHASE_SPILLED;
    }
    Ok(())
}
pub unsafe fn group_dist_groups_in_pairs(g: *const CSiftAggGroup, set: *const CAggSet) -> bool {
    unsafe {
        let g = &*g;
        g.dist_only && !g.dist_done && g.dist_put.is_none() && (*set).cmp.is_null()
    }
}
pub unsafe fn sift_rs_group_dist_note_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    s: *const CSiftAggSlot64,
) -> Result<(), sift_host::SiftError> {
    unsafe { group_dist_note_group(g, set, s) }
}
pub(crate) unsafe fn group_dist_note_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    s: *const CSiftAggSlot64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dkey: *mut CSiftBytes = &raw mut (*g).dkey;
        group_dist_put_slot_prefix(g, set, dkey, s)?;
        let mut d = ptr::null_mut();
        crate::group::dist::group_dist_dist_of(g, set, &mut d)?;
        crate::leaf::dist::dist_add_dkey(d.cast(), (*g).ndist as u32, dkey)
    }
}
unsafe fn gflat_of(
    g: &mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !group_dist_fast(set, slot) || (g.dist_done && !(*set).dstate.dist.is_null()) {
            *out = ptr::null_mut();
            return Ok(());
        }
        let (cx, nd) = (g.cx, g.ndist as usize);
        let ds = &mut (*set).dstate;
        ensure_dist_slot_pair(cx, &mut ds.gflat, &mut ds.tier, nd)?;
        let gslot = (*set).dstate.gflat.add(slot as usize);
        if (*gslot).is_null() {
            let (db, nsets) = (g.dist_budget, g.nsets as u64);
            (sift_r3_dist_gflat_create(cx, db / (nsets * (nd as u64)), gslot))?;
        }
        *out = *gslot;
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_group_rows(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let a = (*(*g).spec).agg.add(j as usize);
        let nxcols = (*a).nxcols;
        let v = &**argvec.add(j as usize);
        if nxcols == 0 && v.r#type == SVEC_DICT32 {
            return crate::common::status(sift_r3_dist_dict_rows(g, set, j, argvec, n), err);
        }
        let flat = !dist_by_row(&*a);
        let slot = *(*g).dslot.add(j as usize) as u32;
        if flat && group_dist_tiers(&*g) {
            if *(*g).dfused.add(slot as usize) >= 0 {
                return crate::common::status(
                    sift_rs_group_dist_fused_single(g, set, j, argvec, n),
                    err,
                );
            }
            return crate::common::status(
                sift_rs_group_dist_tiered_rows(g, set, j, argvec, n),
                err,
            );
        }
        let has_put = (*g).dist_put.is_some();
        let mut d = ptr::null_mut();
        if !has_put && flat {
            crate::try_status!(crate::common::status(
                gflat_of(&mut *(g), set, slot, &mut d),
                err
            ));
        }
        if (*g).dbatch.is_null() {
            let dbatch = alloc_pg_bytes((*g).cx, size_of::<CAggDistBatch>(), 8, true, err)
                .cast::<CAggDistBatch>();
            if dbatch.is_null() {
                return SiftStatus::ErrOom;
            }
            (*g).dbatch = dbatch;
        }
        let (dbatch, mut m) = ((*g).dbatch, 0usize);
        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            if !group_row_takes_c(g, a, r) || (nxcols == 0 && !vec_is_valid(v, usize::from(r))) {
                if group_dist_groups_in_pairs(g, set) {
                    crate::try_status!(crate::common::status(
                        sift_rs_group_dist_note_group(g, set, (*g).slots[k]),
                        err
                    ));
                }
                continue;
            }
            if d.is_null() {
                crate::try_status!(crate::common::status(
                    sift_r3_dist_row_to_dist_pg(g, set, j, argvec, r, (*g).slots[k]),
                    err
                ));
                continue;
            }
            (*dbatch).gid[m] = (*(*g).slots[k]).ext_idx;
            (*dbatch).val[m] = vec_int_at(v, usize::from(r)) as u64;
            (*dbatch).row[m] = k as u16;
            m += 1;
        }
        if m == 0 {
            return SiftStatus::Ok;
        }
        let mut done = 0u32;
        let st = crate::common::status(
            sift_r3_dist_gflat_add_batch(
                d,
                (*dbatch).gid.as_ptr(),
                (*dbatch).val.as_ptr(),
                m as u32,
                &mut done,
            ),
            err,
        );
        if !st.is_ok() || (done as usize) == m {
            return st;
        }
        crate::try_status!(crate::common::status(
            sift_r3_dist_gflat_move(g, set, slot),
            err
        ));
        for i in (done as usize)..m {
            let k = usize::from((*dbatch).row[i]);
            crate::try_status!(crate::common::status(
                sift_r3_dist_row_to_dist_pg(g, set, j, argvec, (*g).sel[k], (*g).slots[k]),
                err
            ));
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_group_dist_fold_value(
    g: *mut CSiftAggGroup,
    slot: u32,
    key: *const i64,
    str_in: *const c_void,
    nulls: u64,
    value: u64,
    text: *const u8,
    len: u32,
    is_text: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let set0 = (*g).set;
        let nk0 = (*set0).nk;
        if nk0 == 0 && !is_text {
            return crate::common::status(flat_add(g, set0, slot, &value, 1), err);
        }
        if nk0 == 0 {
            let mut ds = ptr::null_mut();
            crate::try_status!(dict_slot_of(g, set0, slot, &mut ds, err));
            (*ds).mixed = true;
        }
        sift_r3_dist_fold_value_pg(
            g,
            slot,
            key,
            str_in.cast(),
            nulls,
            value,
            text,
            len,
            is_text,
            err,
        )
    }
}
pub(crate) unsafe fn group_dist_add(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    key: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut d = ptr::null_mut();
        crate::group::dist::group_dist_dist_of(g, set, &mut d)?;
        crate::leaf::dist::dist_add_raw(d.cast(), slot, key.cast(), len)
    }
}
pub(crate) unsafe fn group_dist_add_dkey(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *const CSiftBytes,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut d = ptr::null_mut();
        crate::group::dist::group_dist_dist_of(g, set, &mut d)?;
        crate::leaf::dist::dist_add_dkey(d.cast(), slot, k)
    }
}
unsafe fn dist_state_release(set: *mut CAggSet) {
    unsafe {
        let owner = (*set).owner;
        let nd = (*owner).ndist as usize;
        let ds = &(*set).dstate;
        if !ds.dict.is_null() {
            for k in 0..nd {
                let seen = (*ds.dict.add(k)).seen;
                if !seen.is_null() {
                    sift_dictseen_free(seen.cast());
                }
            }
            sift_host_free(ds.dict);
        }
        if !ds.flat.is_null() {
            free_ptr_table(ds.flat, nd, |p| sift_du64_free(p.cast()));
            if !ds.flat_moved.is_null() {
                sift_host_free(ds.flat_moved);
            }
        }
        group_dist_tiered_free_set(set);
        group_dist_gflat_free(set);
        group_dist_dict_pairs_free(owner.cast(), set.cast());
    }
}
pub unsafe fn alloc_i32_pair(n: usize, err: &mut SiftErrBuf) -> Option<(*mut i32, *mut i32)> {
    unsafe {
        let a = alloc_pg_bytes(ptr::null_mut(), n * 4, 4, false, err).cast::<i32>();
        let b = alloc_pg_bytes(ptr::null_mut(), n * 4, 4, false, err).cast::<i32>();
        if a.is_null() || b.is_null() {
            None
        } else {
            Some((a, b))
        }
    }
}
pub unsafe fn ensure_dist_slot_pair<T>(
    cx: *mut HostMemCtx,
    ptr_field: &mut *mut *mut c_void,
    aux_field: &mut *mut T,
    nd: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ptr_field.is_null() {
            let p1 = crate::common::pg_alloc_bytes(cx, nd * size_of::<*mut c_void>(), 8, true)?;
            let p2 = crate::common::pg_alloc_bytes(cx, nd * size_of::<T>(), align_of::<T>(), true)?;
            *ptr_field = p1.cast();
            *aux_field = p2.cast();
        }
    }
    Ok(())
}
pub unsafe fn for_each_mask_bit(
    mask: *const u64,
    n_raw: usize,
    mut on_row: impl FnMut(usize) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let nw = n_raw.div_ceil(64);
    for w in 0..nw {
        let rest = n_raw - (w << 6);
        let raw_word = unsafe { *mask.add(w) };
        let mut bits = if rest >= 64 {
            raw_word
        } else {
            raw_word & ((1u64 << rest) - 1)
        };
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            on_row(r)?;
        }
    }
    Ok(())
}
pub unsafe fn free_ptr_table(table: *mut *mut c_void, n: usize, free_elem: unsafe fn(*mut c_void)) {
    if table.is_null() {
        return;
    }
    unsafe {
        for &p in sift_pg_base::guard::opt_slice(table, n) {
            if !p.is_null() {
                free_elem(p);
            }
        }
        sift_host_free(table);
    }
}
pub unsafe fn sum_ptr_table_bytes(
    table: *const *const c_void,
    n: usize,
    bytes_of: unsafe fn(*const c_void) -> u64,
) -> u64 {
    if table.is_null() {
        return 0;
    }
    let mut bytes = 0u64;
    unsafe {
        for &p in sift_pg_base::guard::opt_slice(table, n) {
            if !p.is_null() {
                bytes += bytes_of(p);
            }
        }
    }
    bytes
}
unsafe fn dist_note_stats(g: &mut CSiftAggGroup, d: *const c_void) {
    let st = unsafe { &*sift_distinct_stats(d.cast()) };
    g.dist_spill_puts += st.spilled_records;
    g.dist_spill_bytes += st.spilled_bytes;
    g.dist_spill_parts += u64::from(st.passes);
    if st.peak_bytes > g.dist_peak_bytes {
        g.dist_peak_bytes = st.peak_bytes;
    }
}
unsafe fn reset_set_dstate(
    owner: *mut CSiftAggGroup,
    set: *mut CAggSet,
    free_dist: bool,
) -> *mut c_void {
    unsafe {
        let dist = (*set).dstate.dist;
        if !dist.is_null() {
            dist_note_stats(&mut *owner, dist);
            if free_dist {
                sift_distinct_free(dist.cast());
            } else {
                sift_distinct_reset(dist.cast());
            }
        }
        dist_state_release(set);
        (*set).dstate = sift_pg_base::zero::FromZeros::new_zeroed();
        dist
    }
}
unsafe fn group_dist_free_set(set: *mut CAggSet) {
    unsafe {
        let owner = (*set).owner;
        group_dist_note_peak(owner.cast());
        let _ = reset_set_dstate(owner, set, true);
        (*set).dstate.phase = DIST_PHASE_FINISHED;
    }
}
pub unsafe fn group_dist_recycle(g: *mut CSiftAggGroup) {
    unsafe {
        (*g).dist_done = false;
        let (nsets, sets) = ((*g).nsets as usize, (*g).set);
        for s in 0..nsets {
            let set = sets.add(s);
            let dist = reset_set_dstate(g, set, false);
            (*set).dstate.dist = dist;
        }
    }
}
pub(crate) unsafe fn group_dist_count(
    g: *const CSiftAggGroup,
    k: u32,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let dist = (*(*g).set).dstate.dist;
        if dist.is_null() {
            return Ok(0);
        }
        crate::leaf::dist::dist_finish_d(dist.cast())?;
        Ok(sift_distinct_count(dist.cast_const().cast(), k))
    }
}
pub unsafe fn sift_rs_group_dist_finish(g: *mut CSiftAggGroup, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        group_dist_note_peak(g.cast());
        (*g).dist_done = true;
        let (nsets, nd, sets) = ((*g).nsets as usize, (*g).ndist as usize, (*g).set);
        if (*g).dist_put.is_none() {
            for s in 0..nsets {
                let set = sets.add(s);
                if (*set).nk != 0 {
                    continue;
                }
                let dict = (*set).dstate.dict;
                if dict.is_null() {
                    continue;
                }
                for k in 0..nd {
                    let ent = dict.add(k);
                    if !(*ent).seen.is_null() && !(*ent).mixed {
                        let (mut ok, mut cnt) = (false, 0u64);
                        crate::try_status!(crate::common::status(
                            sift_r3_dist_dict_exact(ent, &mut ok, &mut cnt),
                            err
                        ));
                        (*ent).direct = ok && !(*ent).mixed;
                        (*ent).direct_n = cnt;
                    } else {
                        (*ent).direct = false;
                    }
                }
            }
        }
        crate::try_status!(crate::common::status(
            sift_rs_group_dist_dict_drain(g, sift_r3_dist_finish_add_fn(), g.cast()),
            err
        ));
        for s in 0..nsets {
            crate::try_status!(crate::common::status(
                sift_rs_group_dist_tiered_finish(g, sets.add(s)),
                err
            ));
        }
        let dagg = (*g).dagg;
        for s in 0..nsets {
            let set = sets.add(s);
            let mut by_gid: *mut *const CSiftAggSlot64 = ptr::null_mut();
            if !(*set).dstate.gflat.is_null() {
                for k in 0..nd {
                    let st = crate::common::status(
                        sift_rs_group_dist_gflat_emit(g, set, k as i32, &mut by_gid),
                        err,
                    );
                    if !st.is_ok() {
                        sift_pg_base::guard::free_opt(by_gid);
                        return st;
                    }
                }
            }
            sift_pg_base::guard::free_opt(by_gid);
            let dist = (*set).dstate.dist;
            if !dist.is_null() {
                sift_distinct_set_budget(dist.cast(), dist_set_budget(g, set));
                crate::try_status!(crate::common::status(sift_r3_dist_finish_d(dist), err));
            }
            if (*set).nk == 0 {
                let (plain, dict, flat) = ((*set).plain, (*set).dstate.dict, (*set).dstate.flat);
                for k in 0..nd {
                    if dist_valued(&*g, k as u32) {
                        continue;
                    }
                    let acc = plain.add(*dagg.add(k) as usize);
                    if !dict.is_null() && (*dict.add(k)).direct {
                        (*acc).v0 += (*dict.add(k)).direct_n;
                    } else if !flat.is_null() && !(*flat.add(k)).is_null() {
                        (*acc).v0 += sift_du64_count(*flat.add(k).cast_const().cast());
                    } else if !dist.is_null() {
                        (*acc).v0 += sift_distinct_count(dist.cast_const().cast(), k as u32);
                    }
                }
            }
            group_dist_free_set(set);
        }
    }
    SiftStatus::Ok
}
pub unsafe fn group_dist_free(g: *mut CSiftAggGroup) {
    unsafe {
        let (nsets, sets) = ((*g).nsets as usize, (*g).set);
        for s in 0..nsets {
            group_dist_free_set(sets.add(s));
        }
        sift_dkey_free((&raw mut (*g).dkey));
        sift_dkey_free((&raw mut (*g).pkey));
    }
}
