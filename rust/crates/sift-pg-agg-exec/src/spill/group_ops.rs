use crate::abi::vec::CSiftSaltedHT;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::spill::group::group_group_bytes;
use crate::spill::group_abi::*;
use core::ffi::c_void;
use core::ptr;
pub use group_batch_chunk_cap as sift_rs_group_batch_chunk_cap;
pub use group_presize_room as sift_rs_group_presize_room;
pub use group_spill_own as sift_rs_group_spill_own;
use sift_abi::{SiftErrBuf, SiftStatus};
pub unsafe fn group_states_spill(g: *const c_void) -> bool {
    unsafe { states_spill_impl(g.cast()) }
}
pub unsafe fn group_presize_room(g: *const c_void, set: *const c_void, max_presize: u64) -> u64 {
    let set = set.cast::<CAggSet>();
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let sbytes = SIZEOF_SLOT64 + 1;
        let (inline_ext, stride) = ((*set).ht.inline_ext, (*g).stride);
        let per_group = sbytes + if inline_ext { 0 } else { stride as u64 };
        let (budget, dist_budget) = ((*g).budget, (*g).dist_budget);
        let avail = budget.saturating_sub(dist_budget);
        let nsets = ((*g).nsets as u64).max(1);
        let cap_bytes = if budget == u64::MAX {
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
pub unsafe fn sift_rs_group_mem_begin(g: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::common::status(
            sift_r3_sp_mem_begin(g.cast(), states_spill_impl(g.cast())),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_mem_check(
    g: *mut c_void,
    exact: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(native_group_mem_check(g.cast(), exact), err) }
}
pub(crate) unsafe fn native_group_mem_check(
    g: *mut CSiftAggGroup,
    exact: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*g).dist_put.is_some() {
            return Ok(());
        }
        crate::leaf::spill_stream::sift_r3_sp_mem_check((&raw mut (*g).mt).cast(), exact)
    }
}
pub unsafe fn group_spill_own(g: *mut c_void) {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        let (spec, gkeys) = ((*g).spec, (*g).gkeys);
        let agen = (*g).r#gen;
        let values = !gkeys.is_null() || !agen.is_null() || calls(&*spec).iter().any(is_text_slot);
        if !values || (!agen.is_null() && !states_spill_impl(g)) {
            return;
        }
        (*g).own_recs = true;
        let nsets = (*g).nsets;
        for s in 0..nsets {
            sift_r3_sp_install_own_cbs(set_at_mut(g, s).cast());
        }
    }
}
pub unsafe fn group_batch_chunk_cap(g: *const c_void) -> u16 {
    unsafe { batch_chunk_cap_impl(&*g.cast::<CSiftAggGroup>()) }
}
unsafe fn tlht_eligible(g: &CSiftAggGroup, set: &CAggSet) -> bool {
    unsafe {
        let (budget, dist_budget) = (g.budget, g.dist_budget);
        let avail = budget.saturating_sub(dist_budget);
        let (inline_ext, stride) = (set.shape.inline_ext, g.stride);
        let per_slot = SIZEOF_SLOT64 + 1 + if inline_ext { 0 } else { stride as u64 };
        let min_bytes =
            SIFT_TWOLEVEL_BUCKETS as u64 * SIFT_HT_MIN_SLOTS as u64 * per_slot + SIZEOF_TLHT;
        let spec = g.spec;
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
            && (*spec).par_strategy == 0
            && set.shape.flush.is_null()
            && budget != u64::MAX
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
        let (budget, dist_budget) = ((*g).budget, (*g).dist_budget);
        let avail = budget.saturating_sub(dist_budget);
        if !(*set).tlht.is_null() || !tlht_eligible(&*g, &*set) {
            return Ok(());
        }
        let ht = &raw const (*set).ht;
        let count = (*ht).count;
        if count < 4096 {
            return Ok(());
        }
        if (count as u64) < SIFT_TWOLEVEL_THRESHOLD as u64 && ht_bytes(&*ht) < avail / 3 {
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
        let target = spill_cache_budget(&*g) / 2;
        group_note_peak(g.cast());
        if (*set).spill.is_null() {
            crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, spill_io_budget(&*g))?;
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
        let spec = (*g).spec;
        let calls = calls(&*spec);
        let offsets = sift_pg_base::guard::opt_slice((*g).off, calls.len());
        let cap = (*ht).capacity;
        let slots = (*ht).slots;
        let tx = (&raw mut (*g).tx).cast();
        for (call, &offset) in calls.iter().zip(offsets) {
            if !is_text_slot(call) {
                continue;
            }
            let jo = offset as usize;
            let mut i = ht_next_occupied(&*ht, 0);
            while i < cap {
                let s: *mut u8 = slots.add(i as usize).cast();
                let ts = ptr::read(ht_ext(ht, s.cast()).add(jo).cast::<SiftTextSlot>());
                if ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE as i64) == 0 {
                    crate::leaf::spill_stream::sift_r3_sp_tarena_resize(
                        tx,
                        core::ptr::with_exposed_provenance_mut(ts.v0 as usize),
                        (ts.pad >> 8) as usize,
                        0,
                    )?;
                }
                i = ht_next_occupied(&*ht, i + 1);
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
        let cap = spill_local_cap(&*g);
        group_note_peak(g.cast());
        let tlht = (*set).tlht;
        if !tlht.is_null() {
            if (*tlht.cast::<crate::abi::vec::CSiftTwoLevelHT>()).count == 0 {
                return Ok(());
            }
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, spill_io_budget(&*g))?;
            }
            crate::leaf::spill_stream::sift_r3_sp_tlht_flush(set)?;
            (*g).spilled = true;
            return Ok(());
        }
        let ht = &raw mut (*set).ht;
        if (*set).nk == 0 || (*ht).lock_at != 0 {
            return Ok(());
        }
        if (*ht).count == 0 {
            if (*ht).capacity > cap {
                return crate::hash::table::shrink_to(&mut *ht, cap);
            }
            return Ok(());
        }
        crate::group::dist_ops::group_dist_enter_spill(g, set)?;
        if !group_dist_groups_in_pairs(g, set) {
            if (*set).spill.is_null() {
                crate::leaf::spill_stream::sift_r3_sp_gspill_ensure(g, set, spill_io_budget(&*g))?;
            }
            if (*g).may_overflow {
                let mut any = false;
                crate::leaf::spill_stream::sift_r3_sp_ht_any_overflow(
                    g,
                    (*set).mask,
                    ht,
                    &mut any,
                )?;
                if any {
                    (*g).spill_overflow = true;
                }
            }
            let spill = (*set).spill;
            crate::leaf::spill_stream::sift_r3_sp_gspill_put_ht(spill.cast(), ht)?;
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
        let (fold_owed, fold_off, nsets) = ((*g).fold_owed, (*g).fold_off, (*g).nsets);
        if fold_owed && !fold_off {
            let cap = spill_local_cap(&*g);
            let fold = (*g).fold;
            native_group_spill_set(g, set_at_mut(g, fold))?;
            for s in 0..nsets {
                if s == fold {
                    continue;
                }
                let set = set_at_mut(g, s);
                let ht = &raw mut (*set).ht;
                if (*set).nk > 0 && (*ht).lock_at == 0 && (*ht).count == 0 && (*ht).capacity > cap {
                    crate::hash::table::shrink_to(&mut *ht, cap)?;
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
pub unsafe fn sift_rs_group_spill_all(g: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::common::status(native_group_spill_all(g.cast()), err) }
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
unsafe fn group_payload(g: *const CSiftAggGroup) -> u64 {
    unsafe {
        let mut bytes = if (*g).own_recs { values_held(g) } else { 0 };
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at(g, s);
            if (*set).nk > 0 {
                let ht = &raw const (*set).ht;
                let (ext_cap, ext_stride) = ((*ht).ext_cap, (*ht).ext_stride);
                let arena_cap = (*ht).arena_cap;
                bytes += (ext_cap as u64) * (ext_stride as u64) + arena_cap;
            }
        }
        bytes
    }
}
unsafe fn arena_full(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let limit = sift_r3_sp_arena_limit();
        if limit < MAX_ALLOC_SIZE as u64 / 2 {
            let nsets = (*g).nsets;
            for s in 0..nsets {
                let set = set_at(g, s);
                if (*set).nk > 0 && (*set).ht.arena_cap >= limit {
                    return true;
                }
            }
        }
        false
    }
}
unsafe fn in_local_tables(g: *const CSiftAggGroup) -> bool {
    unsafe {
        let cap = spill_local_cap(&*g);
        let chunk = batch_chunk_cap_impl(&*g) as u32;
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at(g, s);
            if (*set).nk == 0 {
                continue;
            }
            let tlht = (*set).tlht;
            if !tlht.is_null() {
                if sift_tlht_bytes(tlht.cast()) > spill_cache_budget(&*g) {
                    return false;
                }
                continue;
            }
            let ht = &raw const (*set).ht;
            let (hcap, hcnt, grow) = ((*ht).capacity, (*ht).count, (*ht).grow_at);
            if hcap > cap || (hcap >= cap && hcnt + chunk > grow) {
                return false;
            }
        }
        group_payload(g) <= spill_cache_budget(&*g) && !arena_full(g)
    }
}
pub unsafe fn sift_rs_group_spill_if_over(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::common::status(native_group_spill_if_over(g.cast()), err) }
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
        let nsets = (*g).nsets;
        if nsets == 1 {
            native_group_try_twolevel(g, set_at_mut(g, 0))?;
        }
        if nsets == 1 {
            let set0 = set_at_mut(g, 0);
            let tlht = (*set0).tlht;
            if !tlht.is_null() {
                if sift_tlht_bytes(tlht.cast()) > spill_cache_budget(&*g) {
                    return group_spill_twolevel(g, set0);
                }
                return Ok(());
            }
        }
        if (*g).spilled {
            if in_local_tables(g) {
                return Ok(());
            }
        } else if !(arena_full(g) || group_group_bytes(g.cast()) > spill_avail(&*g)) {
            return Ok(());
        }
        if !group_can_freeze(g) {
            return Ok(());
        }
        if !(*g).r#gen.is_null() && !states_spill_impl(g) {
            return crate::spill::group_abi::native_sp_group_freeze(g);
        }
        if (*g).fold_owed && !(*g).fold_off {
            let fold = (*g).fold;
            native_group_spill_set(g, set_at_mut(g, fold))
        } else {
            native_group_spill_all(g)
        }
    }
}
pub unsafe fn sift_rs_group_rows_if_over(
    g: *mut c_void,
    arena_cap: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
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
                let tx_cap = (*g).tx.cap;
                let growth = tx_cap - tx_cap.min(arena_cap);
                let set0 = set_at(g, 0);
                if !group_rows_sorting(g)
                    && (*set0).tlht.is_null()
                    && bytes.wrapping_sub(growth) > lim
                    && bytes <= lim.saturating_add(lim / 2)
                    && !arena_full(g)
                    && group_rows_cheaper(g)
                {
                    sift_r3_sp_group_freeze(g.cast())
                } else {
                    native_group_spill_if_over(g)
                }
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_spill_open(g: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                group_note_peak(g.cast());
                let (nsets, iter_budget) = ((*g).nsets, (*g).budget / 4 * 3);
                for s in 0..nsets {
                    let set = set_at_mut(g, s);
                    if (*set).nk > 0 {
                        if !(*set).tlht.is_null() {
                            sift_r3_sp_tlht_free(set.cast())?;
                        } else {
                            sift_r3_sp_ht_destroy((&raw mut (*set).ht).cast())?;
                        }
                        let spill = (*set).spill;
                        if !spill.is_null() {
                            let mut it = ptr::null_mut();
                            sift_r3_sp_gspill_iter_begin(spill.cast(), iter_budget, &mut it)?;
                            (*set).it = it.cast();
                        }
                    }
                }
                Ok(())
            })(),
            err,
        )
    }
}
unsafe fn vec_row_bytes(
    v: *const crate::spill::rows_abi::SiftVec,
    r: u16,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if v.is_null() {
            *out = 0;
            return Ok(());
        }
        let all_valid: bool = (*v).all_valid;
        let valid = if all_valid {
            true
        } else {
            let vp: *const u64 = (*v).valid;
            ((*vp.add((r >> 6) as usize) >> (r & 63)) & 1) != 0
        };
        if !valid {
            *out = 0;
            return Ok(());
        }
        let vtype: i32 = (*v).vtype;
        let data: *const u8 = (*v).data.cast();
        if vtype == (SVEC_STRVIEW as i32) {
            let len: u32 = ptr::read(data.add((r as usize) * 16).cast::<u32>());
            *out = 4 + len as u64;
            return Ok(());
        }
        if vtype == (SVEC_DICT32 as i32) {
            let dict = (*v).dict;
            let off: *const u32 = (*dict.cast::<crate::abi::vec::CSiftGranuleDict>()).off;
            let c: u32 = ptr::read(data.add((r as usize) * 4).cast::<u32>());
            *out = 4 + (*off.add(c as usize + 1) - *off.add(c as usize)) as u64;
            return Ok(());
        }
        if vtype == (SVEC_DATUM as i32) && !(*v).typbyval {
            let d: usize = ptr::read(data.add((r as usize) * 8).cast::<usize>());
            let typlen: i16 = (*v).typlen;
            return sift_r3_sp_datum_size(d, typlen, out);
        }
        *out = 8;
        Ok(())
    }
}
pub unsafe fn sift_rs_group_wide_row_bytes(
    g: *const c_void,
    set: *const c_void,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    r: u16,
    out_bytes: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let set = set.cast::<CAggSet>();
    let g = g.cast::<CSiftAggGroup>();
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let mut bytes: u64 = 0;
                if (*set).wide {
                    let kidx = (*set).kidx.as_ptr();
                    for i in 0..(*set).nk {
                        let mut b = 0u64;
                        vec_row_bytes(
                            (*keyvec.add(*kidx.add(i as usize) as usize)).cast(),
                            r,
                            &mut b,
                        )?;
                        bytes += b;
                    }
                }
                if (*g).own_recs {
                    for (j, call) in calls(&*(*g).spec).iter().enumerate() {
                        if is_text_slot(call) || is_gen_call(call) {
                            let mut b = 0u64;
                            vec_row_bytes((*argvec.add(j)).cast(), r, &mut b)?;
                            bytes += b;
                        }
                    }
                }
                *out_bytes = bytes;
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_spill_next(
    set: *mut c_void,
    out_ht: *mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(spill_next(set.cast()).map(|ht| *out_ht = ht.cast()), err) }
}
pub(crate) unsafe fn spill_next(
    set: *mut CAggSet,
) -> Result<*const CSiftSaltedHT, sift_host::SiftError> {
    unsafe {
        (*set).emit_at = 0;
        let it = (*set).it;
        (*set).out = if it.is_null() {
            ptr::null()
        } else {
            crate::abi::pg_leaves::c_try(|| crate::host::sift_gspill_iter_next(it.cast()))?
        };
        Ok((*set).out)
    }
}
