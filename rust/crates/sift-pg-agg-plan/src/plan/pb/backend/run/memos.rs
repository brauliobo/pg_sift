//! The memos that keep parsed scope specs, and the legs of a scope index, from one statement to the next.
use crate::hooks::{
    cache_adopt, cache_prog_sift_cache_adopt_in as sift_cache_adopt_in,
    cache_prog_sift_cache_commit as sift_cache_commit, cache_prog_sift_cache_room as sift_cache_room,
    cachebudget_evict_sift_cache_limit_bytes as sift_cache_limit_bytes,
    cachebudget_evict_sift_cache_tick as sift_cache_tick,
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, sift_cache_create_context_in,
};
use crate::pg::NodeOpt;
use crate::plan::abi::scope::CSiftScopeLeg;
use crate::plan::host::client::{fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::scope::run::sift_scope_legs_find;
use crate::plan::host::{invoke, pg, snapshot};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::MemoryContextMemAllocated;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, pg_try_call};

unsafe extern "C" {
    safe fn sift_ap_specs_memo() -> *mut c_void;
    safe fn sift_ap_specs_memo_register();
    safe fn sift_ap_specs_memo_next(slot: &mut c_int, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_ap_legs_memo() -> *mut c_void;
    safe fn sift_ap_legs_memo_begin(generation: &mut u64, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_ap_legs_memo_valid(generation: u64, valid: &mut bool, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_ap_legs_memo_next(slot: &mut c_int, err: &mut SiftErrBuf) -> SiftStatus;
}

#[repr(C)]
#[derive(Debug)]
struct SpecsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    text: *mut c_void,
    specs: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
struct LegsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    scope: c_int,
    gen_id: u64,
    n: c_int,
    legs: [CSiftScopeLeg; 2],
}

/// Gives the memo `slot` the memory `context`, unless the cache has no room for it.
pub(crate) fn memo_publish(slot: NodeOpt<'_>, context: McxtRef<'_>) -> Result<bool, SiftError> {
    let top_tx = snapshot::planner_settings().transaction_context;
    let (slot, owned) = (slot.as_ptr(), context.as_ptr());
    // SAFETY: the candidate and old slot contexts remain live until adoption and deletion, respectively.
    let fits = unsafe {
        pg_try_call(|| {
            sift_cache_limit_bytes() != 0 && sift_cache_room(MemoryContextMemAllocated(owned.cast(), true) as usize)
        })
    }?;
    if fits {
        // SAFETY: as above.
        unsafe { cache_adopt(owned.cast()) }?;
    } else {
        // SAFETY: as above.
        unsafe { pg_try_call(|| sift_cache_adopt_in(owned.cast(), top_tx.cast())) }?;
    }
    let prev = fd_ptr(slot, FD_SIFTSCOPEMEMOSLOT_CX);
    // SAFETY: the cache owns the previous context and the slot is writable for this publication.
    unsafe {
        pg_try_call(|| {
            if !prev.is_null() {
                sift_cache_delete_context(prev.cast());
            }
            if fits {
                let tick = sift_cache_tick();
                fd_set_ptr(slot, FD_SIFTSCOPEMEMOSLOT_CX, owned);
                fd_set(slot, FD_SIFTSCOPEMEMOSLOT_USED, tick as u64);
                if sift_cache_commit() {
                    return true;
                }
                sift_cache_adopt_in(owned.cast(), top_tx.cast());
            }
            fd_set_ptr(slot, FD_SIFTSCOPEMEMOSLOT_CX, ptr::null_mut::<PgNode>());
            false
        })
    }
}

fn tick() -> Result<u64, SiftError> {
    // SAFETY: the tick has no preconditions.
    unsafe { pg_try_call(|| sift_cache_tick() as u64) }
}

fn cache_context(name: &core::ffi::CStr) -> Result<*mut PgNode, SiftError> {
    let parent = snapshot::planner_settings().current_context;
    // SAFETY: the current context is live, and the name is static.
    unsafe { pg_try_call(|| sift_cache_create_context_in(parent.cast(), name.as_ptr().cast_mut()).cast()) }
}

/// The kept specs of the relation `rel` with the option `text`, or null.
pub(crate) fn cached_specs(rel: u32, text: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let slots = sift_ap_specs_memo().cast::<SpecsMemoSlot>();
    // SAFETY: the option is a string, and the memo has eight slots whose texts live in their memory.
    unsafe {
        let target = sift_pg_base::cstr::cstr_bytes(text.as_ptr().cast());
        for i in 0..8 {
            let s = &mut *slots.add(i);
            if !s.cx.is_null()
                && s.index == rel
                && !s.text.is_null()
                && sift_pg_base::cstr::cstr_bytes(s.text.cast()) == target
            {
                s.used = tick()?;
                return Ok(s.specs.cast());
            }
        }
    }
    Ok(ptr::null_mut())
}

/// The memory for specs that `publish_specs` will keep.
pub(crate) fn specs_context() -> Result<*mut PgNode, SiftError> {
    sift_ap_specs_memo_register();
    cache_context(c"sift cache scope specs")
}

pub(crate) fn publish_specs(
    rel: u32,
    context: McxtRef<'_>,
    text: *mut PgNode,
    specs: *mut PgNode,
) -> Result<(), SiftError> {
    let mut slot = 0 as c_int;
    call_host(|err| sift_ap_specs_memo_next(&mut slot, err))?;
    // SAFETY: C gives the number of one of its slots.
    let (s, memo) = unsafe {
        let s = &mut *sift_ap_specs_memo().cast::<SpecsMemoSlot>().add(slot as usize);
        let memo = PgRef::from_raw(ptr::from_mut(s).cast());
        (s, memo)
    };
    if memo_publish(memo, context)? {
        (s.index, s.text, s.specs) = (rel, text.cast(), specs.cast());
    } else {
        (s.index, s.text, s.specs) = (0, ptr::null_mut(), ptr::null_mut());
    }
    Ok(())
}

/// The number of legs kept for `scope` of `rel`, copied to `legs`, and the generation to keep them under.
pub(crate) fn cached_legs(
    rel: u32,
    scope: i32,
    legs: &mut [CSiftScopeLeg; 2],
) -> Result<(Option<i32>, u64), SiftError> {
    let mut generation = 0u64;
    call_host(|err| sift_ap_legs_memo_begin(&mut generation, err))?;
    let slots = sift_ap_legs_memo().cast::<LegsMemoSlot>();
    for i in 0..4 {
        // SAFETY: the memo has four slots.
        let s = unsafe { &mut *slots.add(i) };
        if !s.cx.is_null() && s.gen_id == generation && s.index == rel && s.scope == scope {
            s.used = tick()?;
            *legs = s.legs;
            return Ok((Some(s.n), generation));
        }
    }
    Ok((None, generation))
}

/// Reads the legs of `scope` from the index into `legs`, and whether the generation still holds.
pub(crate) fn find_legs(
    index: &HostRel,
    scope: i32,
    generation: u64,
    legs: &mut [CSiftScopeLeg; 2],
) -> Result<(i32, bool), SiftError> {
    *legs = Default::default();
    let found = invoke::int_ptr_int_ptr(
        sift_scope_legs_find as *mut PgNode,
        index.as_ptr().cast(),
        scope as u64,
        legs.as_mut_ptr().cast(),
    )?;
    let mut valid = false;
    call_host(|err| sift_ap_legs_memo_valid(generation, &mut valid, err))?;
    Ok((found as i64 as i32, valid))
}

pub(crate) fn publish_legs(
    rel: u32,
    generation: u64,
    scope: i32,
    count: i32,
    legs: &[CSiftScopeLeg; 2],
) -> Result<(), SiftError> {
    let mut slot = 0 as c_int;
    call_host(|err| sift_ap_legs_memo_next(&mut slot, err))?;
    // SAFETY: C gives the number of one of its slots.
    let slot = sift_ap_legs_memo().cast::<LegsMemoSlot>().wrapping_add(slot as usize);
    let context = cache_context(c"sift cache scope legs")?;
    // SAFETY: the context was just made.
    let switched = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
    let mut copies = *legs;
    for leg in copies.iter_mut().take(count.max(0) as usize) {
        leg.pred = pg::ast_copy(leg.pred.cast())?.cast();
        leg.via_pred = pg::ast_copy(leg.via_pred.cast())?.cast();
    }
    drop(switched);
    // SAFETY: the slot is static, and the context was just made.
    let published = unsafe { memo_publish(PgRef::from_raw(slot.cast()), McxtRef::from_raw(context.cast()))? };
    // SAFETY: the ring selected this slot and publication has finished.
    let s = unsafe { &mut *slot };
    if published {
        (s.index, s.scope, s.gen_id, s.n, s.legs) = (rel, scope, generation, count, copies);
    } else {
        s.legs = Default::default();
        (s.index, s.n) = (0, 0);
    }
    Ok(())
}
