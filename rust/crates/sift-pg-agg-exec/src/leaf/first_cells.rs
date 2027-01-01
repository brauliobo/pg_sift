use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::first::exec::CSiftAggFirstKeys;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::spill::group::SetIndex;
use sift_abi::acc::Acc;

use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use crate::win::dict::sift_rs_win_dict_intern_prep;
use crate::win::frame::{CSiftWinDict, CSiftWinVarLoc, sift_rs_win_frame_create};
use crate::win::frame_eval::{sift_rs_win_frame_finish, sift_rs_win_frame_next};
use crate::win::stream_abi::{CSiftWinBatch, CSiftWindowSpec, WinEmitFn, WinNextFn, WinSkipFn};
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{SpillFile, SpillPos};
pub unsafe fn sift_r3_first_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    keys: *const CSiftAggFirstKeys,
) -> Result<*mut u8, sift_host::SiftError> {
    let mut value = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_init(cx.cast(), desc.cast(), keys.cast(), &mut value, eb)
        })?;
        Ok(value.cast())
    }
}
pub unsafe fn sift_r3_first_free_pg(pg_state: *mut u8) {
    unsafe { super::direct::sift_leaf_first_free(pg_state.cast()) };
}
pub unsafe fn sift_r3_first_pass_new_pg(
    parent_cx: *mut HostMemCtx,
    pg_state: *mut u8,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
    make_sort: bool,
) -> Result<(*mut HostMemCtx, *mut u8), sift_host::SiftError> {
    let mut context = core::ptr::null_mut();
    let mut sort_state = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_pass_new(
                parent_cx.cast(),
                pg_state.cast(),
                keys.cast(),
                &mut context,
                &mut sort_state,
                budget,
                u64::from(make_sort),
                eb,
            )
        })?;
        Ok((context.cast(), sort_state.cast()))
    }
}
pub unsafe fn sift_r3_first_pass_free_pg(cx: *mut HostMemCtx, sort: *mut u8) {
    unsafe {
        if !sort.is_null() {
            crate::host::sift_bsort_end(sort.cast());
        }
        sift_pg_base::abi::externs::MemoryContextDelete(cx);
    };
}
pub unsafe fn sift_r3_first_row_hash(
    pg_state: *mut u8,
    keys: *const CSiftAggFirstKeys,
    slot: *mut sift_abi::HostSlot,
    level: i32,
) -> Result<u32, sift_host::SiftError> {
    let mut row_hash = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_row_hash(
                i64::from(level),
                pg_state.cast(),
                keys.cast(),
                slot.cast(),
                &mut row_hash,
                eb,
            )
        })?;
    }
    Ok(row_hash as u32)
}
pub unsafe fn sift_r3_first_same_group_held(
    pg_state: *mut u8,
    keys: *const CSiftAggFirstKeys,
    slot: *mut sift_abi::HostSlot,
    held_tup: *mut sift_pg_base::sys::pg::MinimalTupleData,
) -> Result<bool, sift_host::SiftError> {
    let mut value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_same_held(
                pg_state.cast(),
                keys.cast(),
                slot.cast(),
                held_tup.cast(),
                &mut value,
                eb,
            )
        })?;
        Ok(value != 0)
    }
}
pub unsafe fn sift_r3_first_sorts_before_held(
    pg_state: *mut u8,
    keys: *const CSiftAggFirstKeys,
    slot: *mut sift_abi::HostSlot,
) -> Result<bool, sift_host::SiftError> {
    let mut value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_before_held(pg_state.cast(), keys.cast(), slot.cast(), &mut value, eb)
        })?;
        Ok(value != 0)
    }
}
pub unsafe fn sift_r3_first_copy_min_tup(
    cx: *mut HostMemCtx,
    slot: *mut sift_abi::HostSlot,
) -> Result<*mut sift_pg_base::sys::pg::MinimalTupleData, sift_host::SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let res = unsafe { crate::abi::pg_leaves::c_try(|| crate::abi::pg_leaves::sift_pwt_minimal(slot)) };
    drop(_old_mcxt);
    res
}
pub unsafe fn sift_r3_first_over_budget(
    pass_cx: *mut HostMemCtx,
    slot: *mut sift_abi::HostSlot,
    cap: u32,
    budget: u64,
) -> bool {
    let base = unsafe { super::direct::sift_leaf_first_bytes(pass_cx.cast(), slot.cast()) };
    base + u64::from(cap.max(64)) * 16 > budget
}
pub unsafe fn sift_r3_first_spill_put(
    cx: *mut HostMemCtx,
    part_io: &mut *mut u8,
    slot: *mut sift_abi::HostSlot,
    kb: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let part_io = part_io;
            crate::pg::externs::CurrentMemoryContext = cx;
            if (*part_io).is_null() {
                *part_io =
                    crate::shared::externs::tuplestore_begin_heap(false, false, i64::from(kb) as core::ffi::c_int)
                        .cast();
            }
            crate::shared::externs::tuplestore_puttupleslot((*part_io).cast(), slot.cast());
        })
    }
}
pub unsafe fn sift_r3_first_sort_offer(
    pg_state: *mut u8,
    sort: *mut u8,
    slot: *mut sift_abi::HostSlot,
    seq: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_sort_offer(seq, pg_state.cast(), sort.cast(), slot.cast(), eb)
        })
    }
}
pub unsafe fn sift_r3_first_sort_next(
    pg_state: *mut u8,
    keys: *const CSiftAggFirstKeys,
    pass_cx: *mut HostMemCtx,
    sort: *mut u8,
    first_call: bool,
    last_io: *mut *mut sift_pg_base::sys::pg::MinimalTupleData,
    slot: *mut sift_abi::HostSlot,
) -> Result<bool, sift_host::SiftError> {
    let mut has_row = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_sort_next(
                pg_state.cast(),
                keys.cast(),
                pass_cx.cast(),
                sort.cast(),
                last_io,
                slot.cast(),
                u64::from(first_call),
                &mut has_row,
                eb,
            )
        })?;
    }
    Ok(has_row != 0)
}
pub unsafe fn sift_r3_first_tstore_get(
    pg_state: *mut u8,
    tstore: *mut sift_pg_base::sys::pg::Tuplestorestate,
) -> Result<Option<*mut HostSlot>, sift_host::SiftError> {
    let mut tuple_slot = core::ptr::null_mut();
    let mut has_row = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_first_tstore_get(pg_state.cast(), tstore.cast(), &mut tuple_slot, &mut has_row, eb)
        })?;
    }
    Ok((has_row != 0 && !tuple_slot.is_null()).then_some(tuple_slot.cast()))
}
pub unsafe fn sift_r3_first_tstore_end(tstore: *mut sift_pg_base::sys::pg::Tuplestorestate) {
    unsafe { crate::shared::externs::tuplestore_end(tstore) };
}
pub unsafe fn sift_r3_first_store_tup(tup: *mut sift_pg_base::sys::pg::MinimalTupleData, slot: *mut HostSlot) {
    unsafe { super::direct::sift_leaf_store(tup.cast(), slot) };
}
pub unsafe fn sift_r3_first_row_cx_reset(pg_state: *mut u8) {
    unsafe { super::direct::sift_leaf_reset_row(pg_state.cast()) };
}
pub unsafe fn group_row_takes_c(g: &CSiftAggGroup, a: *const CSiftAggCall, r: u16) -> bool {
    unsafe { super::direct::sift_leaf_takes(core::ptr::from_ref(g).cast(), a.cast(), r) }
}
pub unsafe fn group_filter_take_c(
    g: &CSiftAggGroup,
    a: *const CSiftAggCall,
    bs: *const CSiftBatchSel,
    taken_out: &mut u16,
) -> *const u64 {
    let (mut take, mut count) = (ptr::null(), 0);
    unsafe {
        let _ = super::direct::try_pg(|| {
            take =
                crate::group::filter_derive::group_filter_take(core::ptr::from_ref(g).cast(), a.cast(), bs, &mut count);
        });
        *taken_out = count;
    }
    take
}
pub unsafe fn sift_r3_agg_set_ext(set: &CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe { crate::group::gid_fold::set_slot_ext(set, slot) }
}
pub unsafe fn sift_r3_agg_set_bytes(set: &CAggSet) -> u64 {
    unsafe { super::direct::sift_leaf_bytes(ptr::from_ref(set).cast()) }
}
pub unsafe fn sift_r3_group_set_needs_check(
    g: &CSiftAggGroup,
    set: &CAggSet,
    ht_bytes: u64,
    was_near: bool,
    row_cap: u16,
) -> bool {
    unsafe {
        super::direct::sift_leaf_needs_check(
            core::ptr::from_ref(g).cast(),
            ptr::from_ref(set).cast(),
            ht_bytes,
            was_near,
            row_cap,
        )
    }
}
pub unsafe fn sift_r3_fmasks_rows(fm: *const u8) -> *const u64 {
    unsafe { crate::filter::pivot::sift_fmasks_rows(fm.cast::<crate::filter::pivot::CSiftFilterMasks>().cast_mut()) }
}
pub(crate) unsafe fn sift_r3_cells_table_only_pg(
    g: &mut CSiftAggGroup,
    set: SetIndex,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
        let set = g.set_ptr(set.ordinal() as usize);
        if (*set).tlht.is_null() && (*set).ht.count() == 0 && !g.spilled {
            return crate::leaf::direct::try_pg(|| {
                crate::host::group_presize_set(g, set);
            });
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_cells_enter_pg(
    g: &mut CSiftAggGroup,
    bs: *const CSiftBatchSel,
    keyvec_io: *mut *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    eval_fclause_mask: u64,
    eval_filters: bool,
    old_cx_out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut cells_enter_ptr2 = keyvec_io.cast();
    let mut value = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_cells_enter(
                core::ptr::from_mut(g).cast(),
                bs.cast(),
                &mut cells_enter_ptr2,
                argvec.cast(),
                &mut value,
                eval_fclause_mask,
                u64::from(eval_filters),
                eb,
            )
        })?;
        *old_cx_out = value.cast();
        Ok(())
    }
}
pub unsafe fn sift_r3_cells_leave_pg(
    g: &mut CSiftAggGroup,
    mcxt: sift_pg_base::pg::PgMcxtGuard,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::common::status(sift_rs_group_spill_if_over(g), err);
        drop(mcxt);
        st
    }
}
pub unsafe fn sift_r3_cells_grouped_slots(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    chunk: u16,
    keyvec: *const *mut CSiftVec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let _ = crate::host::group_grouped_slots(g, set, chunk, keyvec.cast());
        })
    }
}
pub unsafe fn sift_r3_cells_merge_acc(
    g: &mut CSiftAggGroup,
    a: *const CSiftAggCall,
    dst: *mut Acc,
    src: *const Acc,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::guard::call_host(|err| sift_rs_group_merge_acc(g, a, dst, src, err)) }
}
pub unsafe fn sift_r3_cells_fold_row(
    g: &mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *mut Acc,
    v: *const CSiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::guard::call_host(|err| sift_rs_group_fold_row(g, a, acc, v, ptr::null(), r, err)) }
}
pub unsafe fn sift_r3_win_frame_create(
    cxt: *mut HostMemCtx,
    spec: *const CSiftWindowSpec,
    max_bytes: u64,
) -> Result<*mut u8, sift_host::SiftError> {
    unsafe { sift_rs_win_frame_create(cxt, spec, max_bytes).map(<*mut _>::cast) }
}
pub unsafe fn sift_r3_win_frame_finish(fb: *mut u8) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_win_frame_finish(fb.cast()) }
}
pub unsafe fn sift_r3_win_frame_next(fb: *mut u8, row: *mut u8) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_rs_win_frame_next(fb.cast(), row) }
}
pub unsafe fn sift_r3_win_call_next(
    next_fn: WinNextFn,
    src: *mut u8,
    batch: *mut CSiftWinBatch,
) -> Result<bool, sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| next_fn(src.cast(), batch)) }
}
pub unsafe fn sift_r3_win_call_skip(
    skip_fn: WinSkipFn,
    src: *mut u8,
    part: *const i64,
    pnull: *const bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            skip_fn(src.cast(), part, pnull);
        })
    }
}
pub unsafe fn sift_r3_win_call_emit(
    emit_fn: WinEmitFn,
    arg: *mut u8,
    row: *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            emit_fn(arg.cast(), row);
        })
    }
}
pub unsafe fn sift_r3_win_f8_add_slow(
    is_avg: bool,
    is_f4: bool,
    va: f64,
    vb: f64,
) -> Result<f64, sift_host::SiftError> {
    let op = 2 * usize::from(is_avg) + usize::from(is_f4);
    crate::host::nan_rule(op)
        .add(va, vb)
        .ok_or_else(|| crate::abi::inline::fold_error(sift_abi::acc::FoldErr::FloatOverflow))
}
pub(crate) unsafe fn create_allocset(
    parent: *mut HostMemCtx,
    kind: i32,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, guard};
    Ok(match kind {
        1 => PgMemCtx::small(unsafe { McxtRef::from_raw(parent) }, c"sift window frame emit")?.into_raw(),
        2 => PgMemCtx::small(unsafe { McxtRef::from_raw(parent) }, c"sift window spill batch")?.into_raw(),
        3 => guard(|| unsafe { crate::host::sift_mem_allocset_create(parent, c"sift window partsort mem".as_ptr()) })?,
        _ => guard(|| unsafe { crate::host::sift_mem_allocset_create(parent, c"sift window frame".as_ptr()) })?,
    })
}
pub unsafe fn sift_r3_get_typlenbyval(typid: u32) -> Result<(i16, bool), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let (mut tl, mut bv) = (0i16, false);
            crate::abi::pg_sys::get_typlenbyval(typid, &raw mut tl, &raw mut bv);
            (tl, bv)
        })
    }
}
pub unsafe fn sift_r3_win_dict_intern(
    d: *mut CSiftWinDict,
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
) -> Result<(u64, u32), sift_host::SiftError> {
    unsafe {
        let (code, inc, found) = sift_rs_win_dict_intern_prep(&mut *d, cx, p, len)?;
        if !found {
            let txt = sift_r3_cstring_to_text_in(cx, p, len)?;
            *(*d).vals.add(code as usize) = core::ptr::with_exposed_provenance_mut(txt as usize);
        }
        Ok((inc, code))
    }
}
pub unsafe fn sift_r3_win_var_write(
    var_spill: &mut Option<SpillFile>,
    var_off: &mut i64,
    is_str: bool,
    typbyval: bool,
    typlen: i16,
    d: u64,
    seek: bool,
) -> Result<CSiftWinVarLoc, sift_host::SiftError> {
    let file = match var_spill {
        Some(file) => file,
        none => none.insert(SpillFile::for_query()?),
    };
    let (buf, len) = super::direct::try_pg(|| unsafe {
        if is_str {
            let p: *mut u8 = core::ptr::with_exposed_provenance_mut(d as usize);
            (p, crate::abi::pg_sys::datumGetSize(d, false, -1))
        } else {
            let (tl, bv) = (i32::from(typlen), typbyval);
            let est = crate::abi::pg_sys::datumEstimateSpace(d, false, bv, tl);
            let b = crate::abi::pg_sys::MemoryContextAlloc(crate::pg::externs::CurrentMemoryContext, est);
            let mut at = b.cast::<core::ffi::c_char>();
            crate::abi::pg_sys::datumSerialize(d, false, bv, tl, &raw mut at);
            (b, at.cast::<u8>().offset_from_unsigned(b))
        }
    })?;
    if seek {
        file.seek(SpillPos::after(*var_off as u64))?;
    }
    file.write(unsafe { crate::guard::opt_slice(buf, len) })?;
    if !is_str {
        super::direct::try_pg(|| unsafe { crate::pg::externs::pfree(buf) })?;
    }
    let off = *var_off;
    *var_off += len as i64;
    Ok(CSiftWinVarLoc { off, len: len as u32 })
}
pub unsafe fn sift_r3_win_var_read(
    var_spill: Option<&SpillFile>,
    loc: &CSiftWinVarLoc,
    is_str: bool,
    tmp_cx: *mut HostMemCtx,
) -> Result<u64, sift_host::SiftError> {
    let file = var_spill.ok_or_else(|| sift_host::SiftError::invariant("spilled frame values have no file"))?;
    let buf = unsafe { crate::common::pg_alloc_bytes(tmp_cx, loc.len as usize, 0, true) }?;
    file.seek(SpillPos::after(loc.off as u64))?;
    file.read(unsafe { crate::guard::opt_slice_mut(buf, loc.len as usize) })?;
    if is_str {
        return Ok(buf as usize as u64);
    }
    super::direct::try_pg(|| unsafe {
        crate::pg::externs::CurrentMemoryContext = tmp_cx;
        let mut p = buf.cast::<core::ffi::c_char>();
        let mut is_null = false;
        let value = crate::abi::pg_sys::datumRestore(&raw mut p, &raw mut is_null);
        crate::pg::externs::pfree(buf);
        value
    })
}
pub unsafe fn sift_r3_cstring_to_text_in(
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            if !cx.is_null() {
                crate::pg::externs::CurrentMemoryContext = cx;
            }
            crate::abi::pg_sys::cstring_to_text_with_len(p.cast(), len as core::ffi::c_int) as usize as u64
        })
    }
}
pub unsafe fn sift_r3_datum_copy_in(
    cx: *mut HostMemCtx,
    d: u64,
    typbyval: bool,
    typlen: i16,
) -> Result<u64, sift_host::SiftError> {
    use sift_pg_base::pg::{McxtOps, McxtRef};
    unsafe { McxtRef::from_raw(cx).switch(|| crate::abi::pg_sys::datum_copy_try(d, typbyval, typlen.into())) }
}
pub unsafe fn sift_r3_datum_size(d: u64, typbyval: bool, typlen: i16) -> Result<usize, sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| crate::abi::pg_sys::datumGetSize(d, typbyval, typlen as core::ffi::c_int)) }
}
