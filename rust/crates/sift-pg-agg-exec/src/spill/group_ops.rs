use crate::abi::vec::CSiftSaltedHT;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::spill::group::SetIndex;
use crate::spill::group::group_group_bytes;
use crate::spill::group_abi::*;
use core::ffi::c_void;
use core::ptr;
pub use group_batch_chunk_cap as sift_rs_group_batch_chunk_cap;
pub use group_presize_room as sift_rs_group_presize_room;
pub use group_spill_own as sift_rs_group_spill_own;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub fn group_presize_room(g: &CSiftAggGroup, set: &CAggSet, max_presize: u64) -> u64 {
    let sbytes = SIZEOF_SLOT64 + 1;
    let per_group = sbytes + if set.ht.inline_ext() { 0 } else { g.stride as u64 };
    let avail = g.budget.saturating_sub(g.dist_budget);
    let nsets = (g.nsets() as u64).max(1);
    let cap_bytes = if g.budget == u64::MAX {
        u64::MAX
    } else if states_spill_impl(g) && avail >= 1024 * 1024 {
        (avail * 9 / 16) / nsets
    } else {
        (avail / 4) / nsets
    };
    let fit = if cap_bytes == u64::MAX { max_presize.saturating_mul(2) } else { cap_bytes / per_group };
    let max_cap = if fit <= SIFT_HT_MIN_SLOTS as u64 {
        0
    } else {
        prevpower2_32(fit.min(max_presize.saturating_mul(2)) as u32) as u64
    };
    max_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN
}
pub fn sift_rs_group_mem_begin(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    sift_r3_sp_mem_begin(g, states_spill_impl(g))
}
pub fn sift_rs_group_mem_check(g: &mut CSiftAggGroup, exact: bool) -> Result<(), sift_host::SiftError> {
    if g.dist_put.is_some() {
        return Ok(());
    }
    crate::leaf::spill_stream::sift_r3_sp_mem_check(&mut g.mt, exact)
}
pub fn group_spill_own(g: &mut CSiftAggGroup) {
    unsafe {
        let values = !g.gkeys.is_null() || !g.r#gen.is_null() || (*g.spec).calls.iter().any(is_text_slot);
        if !values || (!g.r#gen.is_null() && !states_spill_impl(g)) {
            return;
        }
        g.own_recs = true;
        for set in g.sets_mut() {
            sift_r3_sp_install_own_cbs(set);
        }
    }
}
pub fn group_batch_chunk_cap(g: &CSiftAggGroup) -> u16 {
    batch_chunk_cap_impl(&*g)
}
fn tlht_eligible(g: &CSiftAggGroup, set: &CAggSet) -> bool {
    unsafe {
        let avail = g.budget.saturating_sub(g.dist_budget);
        let per_slot = SIZEOF_SLOT64 + 1 + if set.shape.inline_ext { 0 } else { g.stride as u64 };
        let min_bytes = SIFT_TWOLEVEL_BUCKETS as u64 * SIFT_HT_MIN_SLOTS as u64 * per_slot + SIZEOF_TLHT;
        g.nsets() == 1
            && set.nk > 0
            && !set.wide
            && set.ht.lock_at() == 0
            && !set.is_compact()
            && !g.own_recs
            && g.ndist() == 0
            && g.r#gen.is_null()
            && !g.frozen
            && g.gkeys.is_null()
            && !g.may_overflow
            && !g.merge_raises
            && (*g.spec).par_strategy == 0
            && set.shape.flush.is_null()
            && g.budget != u64::MAX
            && avail >= min_bytes * 2
    }
}
pub(crate) fn native_group_try_twolevel(g: &mut CSiftAggGroup, index: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        let eligible = {
            let set_r = index.get(g);
            let avail = g.budget.saturating_sub(g.dist_budget);
            if !set_r.tlht.is_null() || !tlht_eligible(g, set_r) {
                false
            } else {
                let ht = &set_r.ht;
                ht.count() >= 4096
                    && ((ht.count() as u64) >= SIFT_TWOLEVEL_THRESHOLD as u64 || (*ht).bytes() >= avail / 3)
            }
        };
        if !eligible {
            return Ok(());
        }
        crate::leaf::spill_stream::sift_r3_sp_tlht_promote(g, &mut *g.set_ptr(index.ordinal() as usize))?;
        g.used_twolevel = true;
        group_note_peak(g);
        Ok(())
    }
}
pub(crate) fn group_spill_twolevel(g: &mut CSiftAggGroup, index: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (target, io_bgt) = (spill_cache_budget(g) / 2, spill_io_budget(g));
        group_note_peak(g);
        let set = &mut *g.set_ptr(index.ordinal() as usize);
        if set.spill.is_null() {
            crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, io_bgt)?;
        }
        crate::leaf::spill_stream::sift_r3_sp_tlht_evict(set, target)?;
        g.spilled = true;
        Ok(())
    }
}
pub(crate) fn release_set_text(g: &mut CSiftAggGroup, ht: &CSiftSaltedHT) -> Result<(), sift_host::SiftError> {
    unsafe {
        let calls = &*(*g.spec).calls;
        let offsets = opt_slice(g.off, calls.len());
        for (call, &offset) in calls.iter().zip(offsets) {
            if !is_text_slot(call) {
                continue;
            }
            let jo = offset as usize;
            for s in ht.groups() {
                let ts = ptr::read_unaligned(ht.state(s)[jo..].as_ptr().cast::<SiftTextSlot>());
                if ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE as i64) == 0 {
                    crate::abi::handles::resize_text(
                        &mut g.tx,
                        core::ptr::with_exposed_provenance_mut(ts.v0 as usize),
                        (ts.pad >> 8) as usize,
                        0,
                    )?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn native_group_spill_set(g: &mut CSiftAggGroup, index: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cap, io_bgt) = (spill_local_cap(g), spill_io_budget(g));
        group_note_peak(g);
        let set = g.set_ptr(index.ordinal() as usize);
        if !(*set).tlht.is_null() {
            if (*(*set).tlht.cast::<crate::abi::vec::CSiftTwoLevelHT>()).count == 0 {
                return Ok(());
            }
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, &mut *set, io_bgt)?;
            }
            crate::leaf::spill_stream::sift_r3_sp_tlht_flush(&*set)?;
            g.spilled = true;
            return Ok(());
        }
        if (*set).nk == 0 || (*set).ht.lock_at() != 0 {
            return Ok(());
        }
        if (*set).ht.count() == 0 {
            if (*set).ht.capacity() > cap {
                return crate::hash::table::shrink_to(&mut (*set).ht, cap);
            }
            return Ok(());
        }
        crate::group::dist_ops::group_dist_enter_spill(g, index)?;
        if !group_dist_groups_in_pairs(&*g, &*set) {
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, &mut *set, io_bgt)?;
            }
            if g.may_overflow && crate::leaf::spill_stream::sift_r3_sp_ht_any_overflow(g, (*set).mask, &(*set).ht)? {
                g.spill_overflow = true;
            }
            crate::leaf::spill_stream::sift_r3_sp_gspill_put_ht(&*set)?;
        }
        let ht = &mut (*set).ht;
        release_set_text(g, ht)?;
        crate::hash::table::sift_ht_clear(&mut *ht);
        crate::hash::table::shrink_to(ht, cap)?;
        g.spilled = true;
        Ok(())
    }
}
pub(crate) fn native_group_spill_sets(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    let nsets = g.nsets();
    if g.fold_owed && !g.fold_off {
        let cap = spill_local_cap(g);
        let fold = g.fold;
        let fold_set = SetIndex::at(fold as u32);
        native_group_spill_set(g, fold_set)?;
        for (s, set) in g.sets_mut().iter_mut().enumerate() {
            if s as i32 == fold {
                continue;
            }
            let ht = &mut set.ht;
            if set.nk > 0 && ht.lock_at() == 0 && ht.count() == 0 && ht.capacity() > cap {
                crate::hash::table::shrink_to(ht, cap)?;
            }
        }
        Ok(())
    } else {
        for s in 0..nsets {
            native_group_spill_set(g, SetIndex::at(s as u32))?;
        }
        Ok(())
    }
}
pub fn sift_rs_group_spill_all(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    native_group_spill_sets(g)?;
    if g.own_recs {
        return crate::spill::group::native_values_reset(g);
    }
    Ok(())
}
fn group_payload(g: &CSiftAggGroup) -> u64 {
    let mut bytes = if g.own_recs { values_held(g) } else { 0 };
    for set in g.sets() {
        if set.nk > 0 {
            bytes += (set.ht.ext_cap() as u64) * (set.ht.ext_stride() as u64) + set.ht.arena_cap();
        }
    }
    bytes
}
fn arena_full(g: &CSiftAggGroup) -> bool {
    let limit = sift_r3_sp_arena_limit();
    limit < MAX_ALLOC_SIZE as u64 / 2 && g.sets().iter().any(|set| set.nk > 0 && set.ht.arena_cap() >= limit)
}
fn in_local_tables(g: &CSiftAggGroup) -> bool {
    unsafe {
        let cap = spill_local_cap(g);
        let chunk = batch_chunk_cap_impl(g) as u32;
        for set in g.sets() {
            if set.nk == 0 {
                continue;
            }
            if !set.tlht.is_null() {
                if sift_tlht_bytes(set.tlht.cast()) > spill_cache_budget(g) {
                    return false;
                }
                continue;
            }
            let ht = &set.ht;
            if ht.capacity() > cap || (ht.capacity() >= cap && ht.count() + chunk > ht.grow_at()) {
                return false;
            }
        }
        group_payload(g) <= spill_cache_budget(g) && !arena_full(g)
    }
}
pub fn sift_rs_group_spill_if_over(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_note_peak(g);
        sift_rs_group_mem_check(g, false)?;
        if g.dist_put.is_some() || g.frozen || group_rows_sorting(g) {
            return Ok(());
        }
        if g.nsets() == 1 {
            let set0 = g.set_ptr(0);
            native_group_try_twolevel(g, SetIndex::at(0))?;
            if !(*set0).tlht.is_null() {
                if sift_tlht_bytes((*set0).tlht.cast()) > spill_cache_budget(g) {
                    return group_spill_twolevel(g, SetIndex::at(0));
                }
                return Ok(());
            }
        }
        if g.spilled {
            if in_local_tables(g) {
                return Ok(());
            }
        } else if !(arena_full(g) || group_group_bytes(g) > spill_avail(g)) {
            return Ok(());
        }
        if !group_can_freeze(g) {
            return Ok(());
        }
        if !g.r#gen.is_null() && !states_spill_impl(g) {
            return crate::spill::group_abi::native_sp_group_freeze(g);
        }
        if g.fold_owed && !g.fold_off {
            let fold_set = SetIndex::at(g.fold as u32);
            native_group_spill_set(g, fold_set)
        } else {
            sift_rs_group_spill_all(g)
        }
    }
}
pub fn sift_rs_group_rows_if_over(g: &mut CSiftAggGroup, arena_cap: u64) -> Result<(), SiftError> {
    let lim = g.budget.wrapping_sub(g.dist_budget);
    if g.dist_put.is_some() {
        return Ok(());
    }
    if g.frozen {
        crate::spill::rows::rows_spill_if_grown(g)?;
        return sift_rs_group_mem_check(g, false);
    }
    if g.nsets() == 1 && !group_rows_sorting(g) {
        native_group_try_twolevel(g, SetIndex::at(0))?;
    }
    group_note_peak(g);
    let bytes = group_group_bytes(g);
    let growth = g.tx.cap - g.tx.cap.min(arena_cap);
    if !group_rows_sorting(g)
        && g.sets()[0].tlht.is_null()
        && bytes.wrapping_sub(growth) > lim
        && bytes <= lim.saturating_add(lim / 2)
        && !arena_full(g)
        && group_rows_cheaper(g)
    {
        native_sp_group_freeze(g)
    } else {
        sift_rs_group_spill_if_over(g)
    }
}
pub fn sift_rs_group_spill_open(g: &mut CSiftAggGroup) -> Result<(), SiftError> {
    group_note_peak(g);
    let iter_budget = g.budget / 4 * 3;
    for set in g.sets_mut() {
        if set.nk > 0 {
            if !set.tlht.is_null() {
                sift_r3_sp_tlht_free(set)?;
            } else {
                sift_r3_sp_ht_destroy(&mut set.ht)?;
            }
            if !set.spill.is_null() {
                sift_r3_sp_gspill_iter_begin(set, iter_budget)?;
            }
        }
    }
    Ok(())
}
fn vec_row_bytes(v: Option<&sift_pg_col::host::types::SiftVec>, r: u16) -> Result<u64, sift_host::SiftError> {
    let Some(v) = v else {
        return Ok(0);
    };
    let ru = usize::from(r);
    unsafe {
        let valid = v.all_valid || ((opt_slice(v.valid, (ru >> 6) + 1)[ru >> 6] >> (ru & 63)) & 1) != 0;
        if !valid {
            return Ok(0);
        }
        let data: *const u8 = v.data.cast();
        if v.vtype == (SVEC_STRVIEW as i32) {
            let b = opt_slice(data, (ru + 1) * 16);
            let len = u32::from_ne_bytes(b[ru * 16..ru * 16 + 4].try_into().unwrap_or([0; 4]));
            return Ok(4 + u64::from(len));
        }
        if v.vtype == (SVEC_DICT32 as i32) {
            let dict = &*v.dict.cast::<crate::abi::vec::CSiftGranuleDict>();
            let b = opt_slice(data, (ru + 1) * 4);
            let c = u32::from_ne_bytes(b[ru * 4..(ru + 1) * 4].try_into().unwrap_or([0; 4])) as usize;
            let offs = opt_slice(dict.off, c + 2);
            return Ok(4 + u64::from(offs[c + 1] - offs[c]));
        }
        if v.vtype == (SVEC_DATUM as i32) && !v.typbyval {
            let b = opt_slice(data, (ru + 1) * 8);
            let d = usize::from_ne_bytes(b[ru * 8..(ru + 1) * 8].try_into().unwrap_or([0; 8]));
            return sift_r3_sp_datum_size(d, v.typlen);
        }
        Ok(8)
    }
}
pub unsafe fn sift_rs_group_wide_row_bytes(
    g: &CSiftAggGroup,
    set: &CAggSet,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    r: u16,
) -> Result<u64, SiftError> {
    unsafe {
        let mut bytes: u64 = 0;
        let spec = &*g.spec;
        if set.wide {
            let kvs = opt_slice(keyvec, spec.keys.len());
            for &k in &set.kidx[..set.nk.max(0) as usize] {
                bytes += vec_row_bytes(kvs[k as usize].cast::<sift_pg_col::host::types::SiftVec>().as_ref(), r)?;
            }
        }
        if g.own_recs {
            let avs = opt_slice(argvec, spec.calls.len());
            for (j, call) in spec.calls.iter().enumerate() {
                if is_text_slot(call) || is_gen_call(call) {
                    bytes += vec_row_bytes(avs[j].cast::<sift_pg_col::host::types::SiftVec>().as_ref(), r)?;
                }
            }
        }
        Ok(bytes)
    }
}
pub fn sift_rs_group_spill_next(set: &mut CAggSet) -> Result<(), sift_host::SiftError> {
    unsafe {
        set.emit_at = 0;
        set.out = if set.it.is_null() {
            ptr::null()
        } else {
            crate::abi::pg_leaves::c_try(|| crate::host::sift_gspill_iter_next(set.it.cast()))?
        };
        Ok(())
    }
}
