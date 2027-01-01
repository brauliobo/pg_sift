use super::pg;
use super::{sift_fc_host_my_pid, sift_par_host_pfree, sift_shm_host_spin_lock, sift_shm_host_spin_unlock};
use crate::crt::cachebudget::{CCacheKind, CMemContextCallback};
use crate::crt::cachebudget_evict::{
    sift_rs_r3_cache_commit, sift_rs_r3_cache_discard_all, sift_rs_r3_cache_room, sift_rs_r3_cache_total_bytes,
};
use crate::crt::cachebudget_ops::{
    root_context, sift_rs_r3_cache_adopt_in, sift_rs_r3_cache_create_context, sift_rs_r3_cache_free,
    sift_rs_r3_cache_resync_context, sift_rs_r3_cache_retire_context,
};
use crate::crt::host::leaf::op;
use crate::crt::host::leaf::q;
use crate::crt::progress::{CBoundValue, CProgressRow, CProgressShm, CRelStartInfo, SlockT};
use crate::crt::progress_ops::sift_rs_r3_progress_set_waiting;
use crate::crt::vis_dsm;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
/// A string of a static table of C.
#[repr(transparent)]
#[derive(Copy, Clone)]
pub(crate) struct StaticStr(*const c_char);
impl StaticStr {
    pub(crate) fn get(self) -> Option<&'static CStr> {
        // SAFETY: C fills its tables with null or string literals.
        (!self.0.is_null()).then(|| unsafe { CStr::from_ptr(self.0) })
    }
    pub(crate) fn text(self) -> &'static CStr {
        self.get().unwrap_or_default()
    }
    pub(crate) const fn as_ptr(self) -> *const c_char {
        self.0
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftPhase {
    pub id: StaticStr,
    pub budget: c_int,
    pub windows: u64,
    pub operation: StaticStr,
    pub phase: StaticStr,
    pub source: StaticStr,
    pub test_id: StaticStr,
    pub fixture: StaticStr,
    pub entry: StaticStr,
    pub site: StaticStr,
    pub dimensions: StaticStr,
    pub variant: StaticStr,
    pub participants: StaticStr,
    pub lifecycle: StaticStr,
    pub pass: StaticStr,
    pub owners: StaticStr,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftResource {
    pub phase: c_int,
    pub unit: c_int,
    pub kind: c_int,
    pub unit_name: StaticStr,
    pub kind_name: StaticStr,
    pub reduction: c_int,
    pub role: c_int,
    pub id: StaticStr,
    pub expression: StaticStr,
    pub action: StaticStr,
    pub site: StaticStr,
    pub limits: StaticStr,
}
super::host_fns! { unsafe
    pub(crate) fn parent(cx: &HostMemCtx) -> Option<&HostMemCtx> => pg::sift_crt_pg_parent(cx.as_ptr()).as_ref();
    pub(crate) fn first_child(cx: &HostMemCtx) -> Option<&HostMemCtx> => pg::sift_crt_pg_first_child(cx.as_ptr()).as_ref();
    pub(crate) fn next_child(cx: &HostMemCtx) -> Option<&HostMemCtx> => pg::sift_crt_pg_next_child(cx.as_ptr()).as_ref();
    pub(crate) fn set_parent(cx: &HostMemCtx, parent: Option<&HostMemCtx>) => {
        super::pg_syms::MemoryContextSetParent(cx.as_ptr(), parent.map_or(ptr::null_mut(), HostMemCtx::as_ptr))
    };
    pub fn sift_r3_host_mcxt_delete(cx: *mut HostMemCtx) => { super::pg_syms::MemoryContextDelete(cx); };
    pub(crate) fn sift_r3_host_mcxt_register_cb(cx: *mut HostMemCtx, cb: *mut CMemContextCallback) => { super::pg_syms::MemoryContextRegisterResetCallback(cx, cb.cast()); };
    pub(crate) fn sift_r3_host_pfree(ptr: *mut u8) => { sift_par_host_pfree(ptr.cast()); };
    pub(crate) fn sift_r3_host_hash_destroy(hash: *mut u8) => { super::pg_syms::hash_destroy(hash.cast()); };
    pub(crate) fn sift_r3_host_spin_lock(lock: *mut SlockT) => { sift_shm_host_spin_lock(lock.cast()); };
    pub(crate) fn sift_r3_host_spin_unlock(lock: *mut SlockT) => { sift_shm_host_spin_unlock(lock.cast()); };
}
pub(crate) fn sift_r3_host_prog_table_find(out_size: &mut usize) -> *mut CProgressShm {
    // SAFETY: `out_size` is a valid mutable reference.
    unsafe { q::prog_table_find(core::ptr::from_mut(out_size).cast()).cast() }
}
pub(crate) fn sift_r3_host_prog_read_io(out_io13: &mut [u64; 13], out_xlog: &mut u64) {
    // SAFETY: both slices/refs are writable for the call.
    unsafe { pg::sift_crt_pg_read_usage(out_io13.as_mut_ptr().cast(), core::ptr::from_mut(out_xlog).cast()) };
}
pub(crate) fn sift_r3_host_prog_rel_start_info(rel: Option<&HostRel>, out: &mut CRelStartInfo) {
    let rel_p = rel.map_or(ptr::null_mut(), HostRel::as_ptr);
    // SAFETY: `rel_p` is null or an open relation; `out` is writable.
    unsafe { q::prog_rel_start(rel_p.cast(), core::ptr::from_mut(out).cast()) };
}
pub(crate) fn sift_r3_host_prog_rel_name_am(index: &HostRel, out_name: &mut [c_char; 64], out_am: &mut u32) {
    // SAFETY: `index` is open and both outputs are writable.
    unsafe { q::prog_rel_name_am(index.as_ptr().cast(), out_name.as_mut_ptr().cast(), out_am) };
}
pub(crate) fn sift_r3_host_prog_emit_notice(msg: &CStr) {
    // SAFETY: `msg` is a valid NUL-terminated string.
    unsafe { pg_global::result(|| pg::sift_crt_pg_notice(crate::ffi_ptr(msg.as_ptr()))) };
}
super::host_fns! {
    pub(crate) fn sift_r3_host_cache_step_lookup() => { unsafe { pg::sift_crt_pg_track_lookup() }; };
    pub(crate) fn sift_r3_host_cache_guc_kb() -> i32 => unsafe { super::pg_syms::sift_backend_cache_kb };
    pub(crate) fn sift_r3_host_cache_max_conns() -> i32 => unsafe { super::pg_syms::MaxConnections };
    pub(crate) fn sift_r3_host_cache_stress() -> bool => q::cache_stress() != 0;
    pub(crate) fn sift_r3_host_prog_phase_count() -> i32 => unsafe { pg::sift_crt_pg_phase_count() as i32 };
    pub(crate) fn sift_r3_host_prog_resource_count() -> i32 => unsafe { pg::sift_crt_pg_resource_count() as i32 };
    pub(crate) fn sift_r3_host_prog_slots_limit() -> i32 => unsafe { pg::sift_crt_pg_progress_slots() as i32 };
    pub(crate) fn sift_r3_host_prog_table_try() -> *mut CProgressShm => q::prog_table_try().cast();
    pub(crate) fn sift_r3_host_my_pid() -> i32 => unsafe { sift_fc_host_my_pid() };
    pub(crate) fn sift_r3_host_my_db() -> u32 => unsafe { u64::from(super::pg_syms::MyDatabaseId) as u32 };
    pub(crate) fn sift_r3_host_prog_test_off() -> bool => q::prog_test_off() != 0;
    pub(crate) fn sift_r3_host_prog_resource_phase(res_id: i32) -> i32 => q::prog_res_phase(i64::from(res_id)) as i32;
    pub(crate) fn sift_r3_host_prog_mutant1() -> bool => unsafe { pg::sift_crt_pg_progress_mutant() != 0 };
    pub(crate) fn sift_r3_host_prog_notices_enabled() -> bool => unsafe { pg::sift_crt_pg_notices() != 0 };
    pub(crate) fn sift_r3_host_prog_phase_op(phase: i32) -> *const c_char => q::prog_phase_op(i64::from(phase)).cast();
    pub(crate) fn sift_r3_host_prog_am_op(am: u32) -> *const c_char => q::prog_am_op(i64::from(am)).cast();
    pub(crate) fn sift_r3_host_phase_visit(which: i32) => { q::phase_visit(i64::from(which)); };
}
pub(crate) unsafe fn sift_r3_host_cache_create_slab(slot_size: usize) -> Result<(*mut HostMemCtx, usize), SiftError> {
    let (cx, hdr) = unsafe { op::mcxt_create_slab(slot_size as u64)? };
    Ok((cx, hdr as usize))
}
pub(crate) unsafe fn sift_r3_host_cache_create_retired() -> Result<*mut HostMemCtx, SiftError> {
    const NAME: &CStr = c"SiftCacheRetiredContext";
    let top = unsafe { super::pg_syms::TopMemoryContext };
    unsafe { sift_pg_base::pg::mcxt::mcxt_create_small(top, NAME) }
}
pub(crate) use crate::crt::host::leaf::q::prog_reg_hooks as sift_r3_host_prog_register_hooks;
pub(crate) fn sift_r3_host_prog_phase_total_for(index: Option<&HostRel>, phase: Option<&CStr>) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    let idx = index.map_or(ptr::null_mut(), HostRel::as_ptr);
    let ph = phase.map_or(ptr::null(), CStr::as_ptr);
    // SAFETY: `idx` is null or open; `ph` is null or NUL-terminated; `out` is writable.
    unsafe {
        pg_result(idx, || pg::sift_crt_pg_phase_total(idx.cast(), crate::ffi_ptr(ph), (&raw mut out).cast()));
    }
    out
}

pub(crate) unsafe fn sift_r3_host_prog_resource_bound(res_id: i32, inputs: *const u8) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    unsafe {
        pg_global::result(|| {
            crate::crt::host::leaf::op::prog_res_bound(inputs.cast_mut(), (&raw mut out).cast(), i64::from(res_id))
        });
    }
    out
}
pub(crate) unsafe fn sift_r3_host_prog_copy_row(cx: *mut u8, row: &CProgressRow) -> *mut CProgressRow {
    let sz = mem::size_of::<CProgressRow>() as u64;
    unsafe {
        let dst = pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::sift_crt_pg_alloc(cx.cast(), sz)?;
            Ok(())
        });
        sift_pg_base::guard::copy_opt(row, dst.cast::<CProgressRow>(), 1);
        dst.cast()
    }
}
pub(crate) fn sift_r3_host_prog_gate_check_maint(phase_seq: u64) {
    let gate = q::prog_test_gate() as i32;
    let is_bgw = vis_dsm::dsm_host_is_bgworker();
    if gate > 0 && gate == phase_seq as i32 && is_bgw {
        sift_rs_r3_progress_set_waiting(true);
        unsafe { pg_global::result(|| pg::sift_crt_pg_test_wait(12)) };
        sift_rs_r3_progress_set_waiting(false);
    }
}
pub(crate) fn sift_r3_host_prog_gate_check_build(key: i32) {
    let gate = q::prog_test_gate() as i32;
    if gate == 10 {
        sift_rs_r3_progress_set_waiting(true);
        unsafe { pg_global::result(|| pg::sift_crt_pg_test_wait(i64::from(key))) };
        sift_rs_r3_progress_set_waiting(false);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context_in(parent: *mut HostMemCtx, name: *const c_char) -> *mut HostMemCtx {
    unsafe { super::create_context(parent, name, |p, n| pg::sift_crt_pg_create_cache_child(p, n)) }
}
pub unsafe fn sift_cache_root_context() -> *mut HostMemCtx {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = root_context()?.as_ptr();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context(name: *const c_char) -> *mut HostMemCtx {
    unsafe { pg_global::call_out(ptr::null_mut(), |out, eb| sift_rs_r3_cache_create_context(name, out, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { pg_global::call(|eb| sift_rs_r3_cache_adopt_in(cx, parent, eb)) };
}
pub unsafe extern "C" fn sift_cache_adopt(cx: *mut HostMemCtx) {
    unsafe {
        let root = sift_cache_root_context();
        sift_cache_adopt_in(cx, root);
    }
}
pub unsafe fn sift_cache_retire_context(cx: *mut HostMemCtx) {
    unsafe { pg_global::result(|| sift_rs_r3_cache_retire_context(cx)) };
}
pub unsafe extern "C" fn sift_cache_resync_context(cx: *mut HostMemCtx) {
    unsafe { pg_global::call(|eb| sift_rs_r3_cache_resync_context(cx, eb)) };
}
pub unsafe extern "C" fn sift_cache_free(ptr: *mut c_void) {
    unsafe { pg_global::result(|| sift_rs_r3_cache_free(ptr.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_total_bytes() -> usize {
    unsafe { pg_global::call_out(0usize, |out, eb| sift_rs_r3_cache_total_bytes(out, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_room(need: usize) -> bool {
    unsafe { pg_global::call_out(false, |out, eb| sift_rs_r3_cache_room(need, out, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_commit() -> bool {
    unsafe { pg_global::call_out(false, |out, eb| sift_rs_r3_cache_commit(out, eb)) }
}
pub unsafe extern "C" fn sift_cache_discard_all() {
    unsafe { pg_global::call(|eb| sift_rs_r3_cache_discard_all(eb)) };
}
pub(crate) use crate::crt::host::leaf::op_par::init_cache as sift_cache_budget_define_gucs;
pub(crate) fn sift_r3_host_cache_slab_alloc(track_cx: &HostMemCtx, slot_size: usize) -> Result<*mut u8, SiftError> {
    // SAFETY: `track_cx` is a live memory context.
    unsafe { pg::sift_crt_pg_alloc_zero(track_cx.as_ptr(), slot_size as u64) }
}
pub(crate) fn sift_r3_host_cache_create_root() -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: creates the backend cache root context.
    unsafe { pg::sift_crt_pg_create_cache_root() }
}
pub(crate) fn sift_r3_host_cache_call_oldest(kind: &CCacheKind) -> Result<u64, SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    unsafe { pg::sift_crt_pg_cache_oldest(crate::ffi_ptr(kind)) }
}
pub(crate) fn sift_r3_host_cache_call_evict_one(kind: &CCacheKind) -> Result<bool, SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    unsafe { pg::sift_crt_pg_evict_one(crate::ffi_ptr(kind)).map(|v| v != 0) }
}
pub(crate) fn sift_r3_host_cache_call_evict_all(kind: &CCacheKind) -> Result<(), SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    unsafe { pg::sift_crt_pg_evict_all(crate::ffi_ptr(kind)) }
}
