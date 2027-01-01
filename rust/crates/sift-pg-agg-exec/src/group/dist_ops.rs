use crate::abi::vec::{CSiftAggSlot64, SVEC_DICT32};
use crate::c::sift_host_free;
use crate::common::{vec_int_at, vec_is_valid};
use crate::group::abi::{CAggDistBatch, CAggSet, CSiftAggGroup, CSiftBytes, group_dist_tiers};
use crate::group::dist::{
    DictIndex, dist_by_row, dist_valued, flat_add, group_dist_dict_drain, sift_dkey_free, sift_du64_count,
    sift_du64_free, sift_r3_dist_dict_rows, sift_r3_dist_fold_value_pg, sift_r3_dist_gflat_move,
    sift_r3_dist_row_to_dist_pg,
};
use crate::group::dist_dict::group_dist_dict_pairs_free;
use crate::group::dist_fused::sift_rs_group_dist_fused_single;
use crate::group::dist_tiered::{
    DIST_PHASE_FINISHED, DIST_PHASE_SPILLED, DIST_TIER_MOVED, group_dist_fast, group_dist_gflat_free,
    group_dist_note_peak, group_dist_tiered_free_set, group_row_takes, sift_rs_group_dist_gflat_emit,
    sift_rs_group_dist_tiered_finish, sift_rs_group_dist_tiered_rows,
};
use crate::leaf::group_dist_put_slot_prefix;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub(crate) unsafe fn group_dist_gflat_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set_index = SetIndex::of(&*g, set);
        let ds = &(*set).dstate;
        if ds.gflat.is_null() {
            return Ok(());
        }
        let nd = (*g).ndist().max(0) as usize;
        let (gflats, tiers) = (ds.gflat, ds.tier);
        for k in 0..nd {
            if !(*gflats.add(k)).is_null() {
                crate::leaf::dist_rows::dist_gflat_move(&mut *g, set_index, k as u32)?;
            }
            *tiers.add(k) = DIST_TIER_MOVED;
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
pub const fn group_dist_groups_in_pairs(g: &CSiftAggGroup, set: &CAggSet) -> bool {
    g.dist_only && !g.dist_done && g.dist_put.is_none() && !set.is_compact()
}
pub(crate) unsafe fn group_dist_note_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    s: *const CSiftAggSlot64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = &mut *g;
        group_dist_put_slot_prefix(g, &*set, None, &(*s).key)?;
        let key = opt_slice(g.dkey.buf, g.dkey.len as usize);
        let slot = g.ndist() as u32;
        crate::group::dist::group_dist_dist_of(g, SetIndex::of(g, set))?.add_key(slot, key)
    }
}
unsafe fn gflat_of(g: *mut CSiftAggGroup, set: *mut CAggSet, slot: u32) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        if !group_dist_fast(&*set, slot) || ((*g).dist_done && (*set).dstate.dist.is_some()) {
            return Ok(ptr::null_mut());
        }
        let set_r = &mut *set;
        let (cx, nd) = ((*g).cx, (*g).ndist() as usize);
        ensure_dist_slot_pair(cx, &mut set_r.dstate.gflat, &mut set_r.dstate.tier, nd)?;
        let gslot = set_r.dstate.gflat.add(slot as usize);
        if (*gslot).is_null() {
            *gslot = crate::pipe::pg_exec::sift_du64g_create(
                McxtRef::from_raw(cx),
                (*g).dist_budget / ((*g).nsets() as u64 * nd as u64),
            )?
            .as_ptr()
            .cast();
        }
        Ok(*gslot)
    }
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
        let set_index = SetIndex::of(&*g, set);
        let a = (*(*g).spec).calls.as_ptr().add(j as usize);
        let nxcols = (*a).nxcols;
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let slot = *(*g).dslot.add(j as usize) as u32;
                let spec = &*(*g).spec;
                let at = j as usize;
                let width = if spec.calls[at].nxcols > 0 { spec.extra_vec(at + 1) } else { at + 1 };
                let input = crate::leaf::dist::DistinctInput::from_batch(
                    spec,
                    at,
                    crate::guard::opt_slice(argvec.cast(), width),
                    slot,
                )?;
                let v = input.first;
                if nxcols == 0 && v.ty() == SVEC_DICT32 {
                    return sift_r3_dist_dict_rows(&mut *g, set_index, j, input, n);
                }
                let flat = !dist_by_row(&*a);
                if flat && group_dist_tiers(&*g) {
                    return if *(*g).dfused.add(slot as usize) >= 0 {
                        sift_rs_group_dist_fused_single(g, set, j, v, n)
                    } else {
                        sift_rs_group_dist_tiered_rows(g, set, j, input, n)
                    };
                }
                let d = if (*g).dist_put.is_none() && flat { gflat_of(g, set, slot)? } else { ptr::null_mut() };
                if (*g).dbatch.is_null() {
                    (*g).dbatch = crate::common::pg_alloc_bytes((*g).cx, size_of::<CAggDistBatch>(), 8, true)?.cast();
                }
                let dbatch = (*g).dbatch;
                let mut m = 0usize;
                for k in 0..(n as usize) {
                    let r = (*g).sel[k];
                    let sl_k = (*g).slots[k];
                    if !group_row_takes(&*g, &*a, r) || (nxcols == 0 && !vec_is_valid(v, usize::from(r))) {
                        if group_dist_groups_in_pairs(&*g, &*set) {
                            group_dist_note_group(g, set, sl_k)?;
                        }
                        continue;
                    }
                    if d.is_null() {
                        sift_r3_dist_row_to_dist_pg(&mut *g, set_index, input, r, &(*sl_k).key)?;
                        continue;
                    }
                    (*dbatch).gid[m] = (*sl_k).ext_idx;
                    (*dbatch).val[m] = vec_int_at(v, usize::from(r)) as u64;
                    (*dbatch).row[m] = k as u16;
                    m += 1;
                }
                if m == 0 {
                    return Ok(());
                }
                let batch = &*dbatch;
                let done = crate::leaf::direct::try_pg(|| {
                    crate::pipe::pg_exec::sift_du64g_add_batch(&mut *d.cast(), &batch.gid[..m], &batch.val[..m])
                })?;
                if (done as usize) == m {
                    return Ok(());
                }
                sift_r3_dist_gflat_move(&mut *g, set_index, slot)?;
                for i in (done as usize)..m {
                    let k = usize::from((*dbatch).row[i]);
                    sift_r3_dist_row_to_dist_pg(&mut *g, set_index, input, (*g).sel[k], &(*(*g).slots[k]).key)?;
                }
                Ok(())
            })(),
            err,
        )
    }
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set0 = (*g).set_ptr(0);
        if (*set0).nk == 0 && !is_text {
            return flat_add(g, set0, slot, &value, 1);
        }
        if (*set0).nk == 0 {
            DictIndex { set: SetIndex::at(0), slot }.entry(&mut *g)?.mixed = true;
        }
        let nk = (*set0).nk as usize;
        let strings = if (*set0).wide { opt_slice(str_in.cast(), nk) } else { &[] };
        sift_r3_dist_fold_value_pg(
            &mut *g,
            slot,
            opt_slice(key, nk),
            strings,
            nulls,
            value,
            is_text.then(|| opt_slice(text, len as usize)),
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
        let index = SetIndex::of(&*g, set);
        crate::group::dist::group_dist_dist_of(&mut *g, index)?.add_key(slot, opt_slice(key, len as usize))
    }
}
pub(crate) unsafe fn group_dist_add_dkey(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *const CSiftBytes,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let index = SetIndex::of(&*g, set);
        crate::group::dist::group_dist_dist_of(&mut *g, index)?.add_dkey(slot, &*k)
    }
}
unsafe fn dist_state_release(set: &mut CAggSet) {
    unsafe {
        let owner = set.owner;
        let nd = (*owner).ndist() as usize;
        let ds = &set.dstate;
        if !ds.dict.is_null() {
            for ent in opt_slice_mut(ds.dict, nd) {
                if let Some(seen) = ent.seen.take() {
                    seen.release();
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
        group_dist_dict_pairs_free(owner.cast(), ptr::from_mut(set).cast());
    }
}
pub fn alloc_i32_pair(n: usize) -> Result<(*mut i32, *mut i32), sift_host::SiftError> {
    unsafe {
        let a = crate::common::pg_alloc_bytes(ptr::null_mut(), n * 4, 4, false)?.cast::<i32>();
        let b = crate::common::pg_alloc_bytes(ptr::null_mut(), n * 4, 4, false)?.cast::<i32>();
        Ok((a, b))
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
pub fn for_each_mask_bit(
    mask: &[u64],
    n_raw: usize,
    mut on_row: impl FnMut(usize) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let nw = n_raw.div_ceil(64);
    for (w, &raw_word) in mask.iter().enumerate().take(nw) {
        let rest = n_raw - (w << 6);
        let mut bits = if rest >= 64 { raw_word } else { raw_word & ((1u64 << rest) - 1) };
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
fn dist_note_stats(g: &mut CSiftAggGroup, st: &crate::distinct::exact::DistinctFullStats) {
    g.dist_spill_puts += st.spilled_records;
    g.dist_spill_bytes += st.spilled_bytes;
    g.dist_spill_parts += u64::from(st.passes);
    if st.peak_bytes > g.dist_peak_bytes {
        g.dist_peak_bytes = st.peak_bytes;
    }
}
unsafe fn reset_set_dstate(owner: &mut CSiftAggGroup, set: &mut CAggSet, free_dist: bool) {
    unsafe {
        let dist = set.dstate.dist.take().and_then(|mut d| {
            dist_note_stats(owner, d.counter().stats());
            if free_dist {
                d.release();
                None
            } else {
                d.get_mut().rs.reset();
                Some(d)
            }
        });
        dist_state_release(set);
        set.dstate = sift_pg_base::zero::FromZeros::new_zeroed();
        set.dstate.dist = dist;
    }
}
unsafe fn group_dist_free_set(set: &mut CAggSet) {
    unsafe {
        let owner = set.owner;
        group_dist_note_peak(owner.cast());
        reset_set_dstate(&mut *owner, set, true);
        set.dstate.phase = DIST_PHASE_FINISHED;
    }
}
pub unsafe fn group_dist_recycle(g: &mut CSiftAggGroup) {
    unsafe {
        g.dist_done = false;
        let (nsets, sets) = (g.nsets() as usize, g.set_ptr(0));
        for s in 0..nsets {
            let set = &mut *sets.add(s);
            reset_set_dstate(g, set, false);
        }
    }
}
pub(crate) unsafe fn group_dist_count(g: &mut CSiftAggGroup, k: u32) -> Result<u64, sift_host::SiftError> {
    unsafe {
        crate::leaf::dist::dist_finish_d(g, SetIndex::at(0), false)?;
        Ok((*g.set_ptr(0)).dstate.dist.as_ref().map_or(0, |d| d.counter().count_of(k)))
    }
}
pub unsafe fn sift_rs_group_dist_finish(g: *mut CSiftAggGroup, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                group_dist_note_peak(g.cast());
                (*g).dist_done = true;
                let (nsets, nd) = ((*g).nsets() as usize, (*g).ndist() as usize);
                if (*g).dist_put.is_none() {
                    for s in 0..nsets {
                        let set = (*g).set_ptr(s);
                        if (*set).nk != 0 || (*set).dstate.dict.is_null() {
                            continue;
                        }
                        for k in 0..nd {
                            let ent = (*set).dstate.dict.add(k);
                            if (*ent).seen.is_some() && !(*ent).mixed {
                                let index = DictIndex { set: SetIndex::at(s as u32), slot: k as u32 };
                                let (ok, cnt) = index.update(&mut *g, |d| {
                                    let count = d.exact();
                                    (count.is_some(), count.unwrap_or_else(|| d.count()))
                                })?;
                                (*ent).direct = ok && !(*ent).mixed;
                                (*ent).direct_n = cnt;
                            } else {
                                (*ent).direct = false;
                            }
                        }
                    }
                }
                group_dist_dict_drain(g, |i, k, key| crate::leaf::finish_add(&mut *g, i, k, key))?;
                for s in 0..nsets {
                    let set = (*g).set_ptr(s);
                    sift_rs_group_dist_tiered_finish(g, set)?;
                }
                for s in 0..nsets {
                    let set = (*g).set_ptr(s);
                    if !(*set).dstate.gflat.is_null() {
                        let mut by_gid = None;
                        for k in 0..nd {
                            sift_rs_group_dist_gflat_emit(g, set, k as i32, &mut by_gid)?;
                        }
                    }
                    crate::leaf::dist::dist_finish_d(&mut *g, SetIndex::at(s as u32), true)?;
                    if (*set).nk == 0 {
                        let dicts = opt_slice((*set).dstate.dict, nd);
                        let flats = opt_slice((*set).dstate.flat, nd);
                        let daggs = (*g).daggs();
                        for (k, &dagg) in daggs.iter().enumerate() {
                            if dist_valued(&*g, k as u32) {
                                continue;
                            }
                            let acc = &mut *(*set).plain.add(dagg as usize);
                            if !dicts.is_empty() && dicts[k].direct {
                                acc.v0 += dicts[k].direct_n;
                            } else if !flats.is_empty() && !flats[k].is_null() {
                                acc.v0 += sift_du64_count(flats[k].cast());
                            } else if let Some(dist) = &(*set).dstate.dist {
                                acc.v0 += dist.counter().count_of(k as u32);
                            }
                        }
                    }
                    group_dist_free_set(&mut *set);
                }
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn group_dist_free(g: *mut CSiftAggGroup) {
    unsafe {
        let g = &mut *g;
        for set in g.sets_mut() {
            group_dist_free_set(set);
        }
        sift_dkey_free(&raw mut g.dkey);
        sift_dkey_free(&raw mut g.pkey);
    }
}
