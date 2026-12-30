use crate::abi::vec::CSiftSaltedHT;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::spill::group::group_group_bytes;
use crate::spill::group_abi::*;
use core::ffi::c_void;
use core::ptr;
pub use group_batch_chunk_cap as sift_rs_group_batch_chunk_cap;
pub use group_presize_room as sift_rs_group_presize_room;
pub use group_spill_own as sift_rs_group_spill_own;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub unsafe fn group_states_spill(g: *const c_void) -> bool {
    unsafe { states_spill_impl(g.cast()) }
}
pub unsafe fn group_presize_room(g: *const c_void, set: *const c_void, max_presize: u64) -> u64 {
    unsafe {
        let (set, g) = (&*set.cast::<CAggSet>(), &*g.cast::<CSiftAggGroup>());
        let sbytes = SIZEOF_SLOT64 + 1;
        let per_group = sbytes
            + if set.ht.inline_ext {
                0
            } else {
                g.stride as u64
            };
        let avail = g.budget.saturating_sub(g.dist_budget);
        let nsets = (g.nsets as u64).max(1);
        let cap_bytes = if g.budget == u64::MAX {
            u64::MAX
        } else if states_spill_impl(g) && avail >= 1024 * 1024 {
            (avail * 9 / 16) / nsets
        } else {
            (avail / 4) / nsets
        };
        let fit = if cap_bytes == u64::MAX {
            max_presize.saturating_mul(2)
        } else {
            cap_bytes / per_group
        };
        let max_cap = if fit <= SIFT_HT_MIN_SLOTS as u64 {
            0
        } else {
            prevpower2_32(fit.min(max_presize.saturating_mul(2)) as u32) as u64
        };
        max_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN
    }
}
pub unsafe fn sift_rs_group_mem_begin(g: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_r3_sp_mem_begin(g.cast(), states_spill_impl(g.cast())) }
}
pub unsafe fn sift_rs_group_mem_check(g: *mut c_void, exact: bool) -> Result<(), SiftError> {
    unsafe { native_group_mem_check(g.cast(), exact) }
}
pub(crate) unsafe fn native_group_mem_check(
    g: *mut CSiftAggGroup,
    exact: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = &mut *g;
        if g.dist_put.is_some() {
            return Ok(());
        }
        crate::leaf::spill_stream::sift_r3_sp_mem_check((&raw mut g.mt).cast(), exact)
    }
}
pub unsafe fn group_spill_own(g: *mut c_void) {
    unsafe {
        let g = &mut *g.cast::<CSiftAggGroup>();
        let values =
            !g.gkeys.is_null() || !g.r#gen.is_null() || calls(&*g.spec).iter().any(is_text_slot);
        if !values || (!g.r#gen.is_null() && !states_spill_impl(g)) {
            return;
        }
        g.own_recs = true;
        for set in opt_slice_mut(g.set, g.nsets.max(0) as usize) {
            sift_r3_sp_install_own_cbs(ptr::from_mut(set).cast());
        }
    }
}
pub unsafe fn group_batch_chunk_cap(g: *const CSiftAggGroup) -> u16 {
    unsafe { batch_chunk_cap_impl(&*g) }
}
unsafe fn tlht_eligible(g: &CSiftAggGroup, set: &CAggSet) -> bool {
    unsafe {
        let avail = g.budget.saturating_sub(g.dist_budget);
        let per_slot = SIZEOF_SLOT64
            + 1
            + if set.shape.inline_ext {
                0
            } else {
                g.stride as u64
            };
        let min_bytes =
            SIFT_TWOLEVEL_BUCKETS as u64 * SIFT_HT_MIN_SLOTS as u64 * per_slot + SIZEOF_TLHT;
        g.nsets == 1
            && set.nk > 0
            && !set.wide
            && set.ht.lock_at == 0
            && set.cmp.is_null()
            && !g.own_recs
            && g.ndist == 0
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
unsafe fn group_try_twolevel(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_try_twolevel(g, set) }
}
pub(crate) unsafe fn native_group_try_twolevel(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let eligible = {
            let (g_r, set_r) = (&*g, &*set);
            let avail = g_r.budget.saturating_sub(g_r.dist_budget);
            if !set_r.tlht.is_null() || !tlht_eligible(g_r, set_r) {
                false
            } else {
                let ht = &set_r.ht;
                ht.count >= 4096
                    && ((ht.count as u64) >= SIFT_TWOLEVEL_THRESHOLD as u64
                        || ht_bytes(ht) >= avail / 3)
            }
        };
        if !eligible {
            return Ok(());
        }
        crate::leaf::spill_stream::sift_r3_sp_tlht_promote(g, set)?;
        (*g).used_twolevel = true;
        group_note_peak(g.cast());
        Ok(())
    }
}
pub(crate) unsafe fn group_spill_twolevel(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (target, io_bgt) = {
            let g_r = &*g;
            (spill_cache_budget(g_r) / 2, spill_io_budget(g_r))
        };
        group_note_peak(g.cast());
        if (*set).spill.is_null() {
            crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, io_bgt)?;
        }
        crate::leaf::spill_stream::sift_r3_sp_tlht_evict(set, target)?;
        (*g).spilled = true;
        Ok(())
    }
}
pub(crate) unsafe fn release_set_text(
    g: *mut CSiftAggGroup,
    ht: *const CSiftSaltedHT,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_r = &mut *g;
        let calls = calls(&*g_r.spec);
        let offsets = opt_slice(g_r.off, calls.len());
        let slots = (*ht).slots;
        let tx = (&raw mut g_r.tx).cast();
        for (call, &offset) in calls.iter().zip(offsets) {
            if !is_text_slot(call) {
                continue;
            }
            let jo = offset as usize;
            for i in crate::common::ht_occupied_iter(&*ht) {
                let s = slots.add(i as usize);
                let ts = ptr::read(ht_ext(ht, s).add(jo).cast::<SiftTextSlot>());
                if ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE as i64) == 0 {
                    crate::leaf::spill_stream::sift_r3_sp_tarena_resize(
                        tx,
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
pub(crate) unsafe fn native_group_spill_set(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cap, io_bgt) = {
            let g_r = &*g;
            (spill_local_cap(g_r), spill_io_budget(g_r))
        };
        group_note_peak(g.cast());
        if !(*set).tlht.is_null() {
            if (*(*set).tlht.cast::<crate::abi::vec::CSiftTwoLevelHT>()).count == 0 {
                return Ok(());
            }
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, io_bgt)?;
            }
            crate::leaf::spill_stream::sift_r3_sp_tlht_flush(set)?;
            (*g).spilled = true;
            return Ok(());
        }
        if (*set).nk == 0 || (*set).ht.lock_at != 0 {
            return Ok(());
        }
        if (*set).ht.count == 0 {
            if (*set).ht.capacity > cap {
                return crate::hash::table::shrink_to(&mut (*set).ht, cap);
            }
            return Ok(());
        }
        crate::group::dist_ops::group_dist_enter_spill(g, set)?;
        let ht: *mut CSiftSaltedHT = &raw mut (*set).ht;
        if !group_dist_groups_in_pairs(g, set) {
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, io_bgt)?;
            }
            if (*g).may_overflow
                && crate::leaf::spill_stream::sift_r3_sp_ht_any_overflow(g, (*set).mask, ht)?
            {
                (*g).spill_overflow = true;
            }
            crate::leaf::spill_stream::sift_r3_sp_gspill_put_ht((*set).spill.cast(), ht)?;
        }
        release_set_text(g, ht)?;
        crate::hash::table::sift_ht_clear(ht);
        crate::hash::table::shrink_to(&mut *ht, cap)?;
        (*g).spilled = true;
        Ok(())
    }
}
pub(crate) unsafe fn native_group_spill_sets(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nsets = (*g).nsets;
        if (*g).fold_owed && !(*g).fold_off {
            let cap = spill_local_cap(&*g);
            let fold = (*g).fold;
            native_group_spill_set(g, set_at_mut(g, fold))?;
            for (s, set) in opt_slice_mut((*g).set, nsets.max(0) as usize)
                .iter_mut()
                .enumerate()
            {
                if s as i32 == fold {
                    continue;
                }
                let ht = &mut set.ht;
                if set.nk > 0 && ht.lock_at == 0 && ht.count == 0 && ht.capacity > cap {
                    crate::hash::table::shrink_to(ht, cap)?;
                }
            }
            Ok(())
        } else {
            for s in 0..nsets {
                native_group_spill_set(g, set_at_mut(g, s))?;
            }
            Ok(())
        }
    }
}
pub unsafe fn sift_rs_group_spill_all(g: *mut c_void) -> Result<(), SiftError> {
    unsafe { native_group_spill_all(g.cast()) }
}
pub(crate) unsafe fn native_group_spill_all(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        native_group_spill_sets(g)?;
        if (*g).own_recs {
            return crate::spill::group::native_values_reset(g);
        }
        Ok(())
    }
}
unsafe fn group_payload(g: &CSiftAggGroup) -> u64 {
    unsafe {
        let mut bytes = if g.own_recs { values_held(g) } else { 0 };
        for set in opt_slice(g.set, g.nsets.max(0) as usize) {
            if set.nk > 0 {
                bytes += (set.ht.ext_cap as u64) * (set.ht.ext_stride as u64) + set.ht.arena_cap;
            }
        }
        bytes
    }
}
unsafe fn arena_full(g: &CSiftAggGroup) -> bool {
    unsafe {
        let limit = sift_r3_sp_arena_limit();
        limit < MAX_ALLOC_SIZE as u64 / 2
            && opt_slice(g.set, g.nsets.max(0) as usize)
                .iter()
                .any(|set| set.nk > 0 && set.ht.arena_cap >= limit)
    }
}
unsafe fn in_local_tables(g: &CSiftAggGroup) -> bool {
    unsafe {
        let cap = spill_local_cap(g);
        let chunk = batch_chunk_cap_impl(g) as u32;
        for set in opt_slice(g.set, g.nsets.max(0) as usize) {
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
            if ht.capacity > cap || (ht.capacity >= cap && ht.count + chunk > ht.grow_at) {
                return false;
            }
        }
        group_payload(g) <= spill_cache_budget(g) && !arena_full(g)
    }
}
pub unsafe fn sift_rs_group_spill_if_over(g: *mut c_void) -> Result<(), SiftError> {
    unsafe { native_group_spill_if_over(g.cast()) }
}
pub(crate) unsafe fn native_group_spill_if_over(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_note_peak(g.cast());
        native_group_mem_check(g, false)?;
        if (*g).dist_put.is_some() || (*g).frozen || group_rows_sorting(g) {
            return Ok(());
        }
        if (*g).nsets == 1 {
            let set0 = set_at_mut(g, 0);
            native_group_try_twolevel(g, set0)?;
            if !(*set0).tlht.is_null() {
                if sift_tlht_bytes((*set0).tlht.cast()) > spill_cache_budget(&*g) {
                    return group_spill_twolevel(g, set0);
                }
                return Ok(());
            }
        }
        if (*g).spilled {
            if in_local_tables(&*g) {
                return Ok(());
            }
        } else if !(arena_full(&*g) || group_group_bytes(g.cast()) > spill_avail(&*g)) {
            return Ok(());
        }
        if !group_can_freeze(g) {
            return Ok(());
        }
        if !(*g).r#gen.is_null() && !states_spill_impl(g) {
            return crate::spill::group_abi::native_sp_group_freeze(g);
        }
        if (*g).fold_owed && !(*g).fold_off {
            native_group_spill_set(g, set_at_mut(g, (*g).fold))
        } else {
            native_group_spill_all(g)
        }
    }
}
pub unsafe fn sift_rs_group_rows_if_over(g: *mut c_void, arena_cap: u64) -> Result<(), SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let lim = (*g).budget.wrapping_sub((*g).dist_budget);
        if (*g).dist_put.is_some() {
            return Ok(());
        }
        if (*g).frozen {
            crate::guard::call_host(|eb| sift_r3_sp_rows_spill_if_grown(g.cast(), eb))?;
            return native_group_mem_check(g, false);
        }
        if (*g).nsets == 1 && !group_rows_sorting(g) {
            group_try_twolevel(g, set_at_mut(g, 0))?;
        }
        group_note_peak(g.cast());
        let bytes = group_group_bytes(g.cast());
        let growth = (*g).tx.cap - (*g).tx.cap.min(arena_cap);
        if !group_rows_sorting(g)
            && (*set_at(g, 0)).tlht.is_null()
            && bytes.wrapping_sub(growth) > lim
            && bytes <= lim.saturating_add(lim / 2)
            && !arena_full(&*g)
            && group_rows_cheaper(g)
        {
            sift_r3_sp_group_freeze(g.cast())
        } else {
            native_group_spill_if_over(g)
        }
    }
}
pub unsafe fn sift_rs_group_spill_open(g: *mut c_void) -> Result<(), SiftError> {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        group_note_peak(g.cast());
        let iter_budget = (*g).budget / 4 * 3;
        for set in opt_slice_mut((*g).set, (*g).nsets.max(0) as usize) {
            if set.nk > 0 {
                if !set.tlht.is_null() {
                    sift_r3_sp_tlht_free(ptr::from_mut(set).cast())?;
                } else {
                    sift_r3_sp_ht_destroy((&raw mut set.ht).cast())?;
                }
                if !set.spill.is_null() {
                    set.it = sift_r3_sp_gspill_iter_begin(set.spill.cast(), iter_budget)?.cast();
                }
            }
        }
        Ok(())
    }
}
unsafe fn vec_row_bytes(
    v: *const crate::spill::rows_abi::SiftVec,
    r: u16,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let Some(v) = v.as_ref() else {
            return Ok(0);
        };
        let valid = v.all_valid || ((*v.valid.add((r >> 6) as usize) >> (r & 63)) & 1) != 0;
        if !valid {
            return Ok(0);
        }
        let data: *const u8 = v.data.cast();
        if v.vtype == (SVEC_STRVIEW as i32) {
            let len: u32 = ptr::read_unaligned(data.add((r as usize) * 16).cast::<u32>());
            return Ok(4 + len as u64);
        }
        if v.vtype == (SVEC_DICT32 as i32) {
            let off: *const u32 = (*v.dict.cast::<crate::abi::vec::CSiftGranuleDict>()).off;
            let c: u32 = ptr::read_unaligned(data.add((r as usize) * 4).cast::<u32>());
            return Ok(4 + (*off.add(c as usize + 1) - *off.add(c as usize)) as u64);
        }
        if v.vtype == (SVEC_DATUM as i32) && !v.typbyval {
            let d: usize = ptr::read_unaligned(data.add((r as usize) * 8).cast::<usize>());
            return sift_r3_sp_datum_size(d, v.typlen);
        }
        Ok(8)
    }
}
pub unsafe fn sift_rs_group_wide_row_bytes(
    g: *const c_void,
    set: *const c_void,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    r: u16,
) -> Result<u64, SiftError> {
    unsafe {
        let (set, g) = (&*set.cast::<CAggSet>(), &*g.cast::<CSiftAggGroup>());
        let mut bytes: u64 = 0;
        if set.wide {
            for &k in &set.kidx[..set.nk.max(0) as usize] {
                bytes += vec_row_bytes((*keyvec.add(k as usize)).cast(), r)?;
            }
        }
        if g.own_recs {
            for (j, call) in calls(&*g.spec).iter().enumerate() {
                if is_text_slot(call) || is_gen_call(call) {
                    bytes += vec_row_bytes((*argvec.add(j)).cast(), r)?;
                }
            }
        }
        Ok(bytes)
    }
}
pub unsafe fn sift_rs_group_spill_next(set: *mut c_void) -> Result<*const c_void, SiftError> {
    unsafe { spill_next(set.cast()).map(|ht| ht.cast()) }
}
pub(crate) unsafe fn spill_next(
    set: *mut CAggSet,
) -> Result<*const CSiftSaltedHT, sift_host::SiftError> {
    unsafe {
        let set = &mut *set;
        set.emit_at = 0;
        set.out = if set.it.is_null() {
            ptr::null()
        } else {
            crate::abi::pg_leaves::c_try(|| crate::host::sift_gspill_iter_next(set.it.cast()))?
        };
        Ok(set.out)
    }
}
