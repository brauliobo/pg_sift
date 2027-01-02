use super::pg;
use super::sift_fc_host_my_pid;
use crate::crt::cachebudget::CCacheKind;
use crate::crt::cachebudget_evict::{
    sift_rs_r3_cache_commit, sift_rs_r3_cache_discard_all, sift_rs_r3_cache_room, sift_rs_r3_cache_total_bytes,
};
use crate::crt::cachebudget_ops::{
    root_context, sift_rs_r3_cache_adopt_in, sift_rs_r3_cache_create_context, sift_rs_r3_cache_free,
    sift_rs_r3_cache_resync_context, sift_rs_r3_cache_retire_context,
};
use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::crt::host::cb_sql::{prog_exit_cb, prog_subxact_cb, prog_xact_cb};
use crate::crt::host::pg_syms::{MyDatabaseId, MyProcPid, sift_catalog, sift_dsm_try};
use crate::crt::host::shm_budget;
use crate::crt::progress::{CBoundValue, CProgressRow, CProgressShm, CRelStartInfo};
use crate::crt::progress_ops::sift_rs_r3_progress_set_waiting;
use crate::crt::vis_dsm;
use crate::csys::dsmreg_entry::sift_dsm_find;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_sys::pg::GetSessionUserId;
use sift_pg_sys::pg::GetUserId;
const PROGRESS_TOTAL: usize = 4096 + 256 * 2048;
const PROGRESS_NAME: &CStr = c"sift_progress_3";
sift_pg_base::pg_backend_local! {
    static PROG_HOOKS_DONE: Cell<bool> = const { Cell::new(false) };
}
unsafe extern "C" fn progress_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: PostgreSQL gives the new segment of `PROGRESS_TOTAL` bytes.
    unsafe {
        sift_pg_base::zero::zero_slice(ptr.cast::<u8>(), PROGRESS_TOTAL);
        ptr.cast::<i64>().write_unaligned(crate::crt::host::sift_r3_host_now_us());
        pg::sift_crt_pg_spin_init(ptr.cast::<u8>().add(8).cast());
        for i in 0..256usize {
            pg::sift_crt_pg_spin_init(ptr.cast::<u8>().add(4096 + i * 2048).cast());
        }
    }
}
/// The declared phases and resources of C.
unsafe fn static_table<T>(ptr: *const T, count: u64) -> &'static [T] {
    // SAFETY: C gives its static table and the number of its rows.
    unsafe { sift_pg_base::guard::opt_slice(ptr, count as usize) }
}
fn phases() -> &'static [CSiftPhase] {
    // SAFETY: C gives its static table and the number of its rows.
    unsafe { static_table(pg::sift_crt_pg_phases().cast(), pg::sift_crt_pg_phase_count()) }
}
fn resources() -> &'static [CSiftResource] {
    // SAFETY: as above.
    unsafe { static_table(pg::sift_crt_pg_resources().cast(), pg::sift_crt_pg_resource_count()) }
}
#[cfg(feature = "testing")]
fn record_phase_visit(which: usize) {
    const CRT_PHASE_NAMES: [&[u8]; 30] = [
        b"release_grant.visits",
        b"tracking_slot.visits",
        b"release_container_slot.visits",
        b"mark_children.visits",
        b"resolve_pending_resets_slow.visits",
        b"register_container.visits",
        b"container_lookup.visits",
        b"container_reserve.visits",
        b"find_any_tracked_entry.visits",
        b"claim.visits",
        b"snapshot.visits",
        b"progress_visit.visits",
        b"publish.visits",
        b"progress_exit.visits",
        b"progress_subxact.visits",
        b"transition.visits",
        b"progress_build_unit.visits",
        b"progress_enter.visits",
        b"record_value.visits",
        b"progress_finish.visits",
        b"limit_defaults.visits",
        b"resource_bounds.visits",
        b"sample_rows.visits",
        b"progress_sum.visits",
        b"report_row.visits",
        b"resource_usage.visits",
        b"progress_explain.visits",
        b"progress_rows.visits",
        b"object_access.visits",
        b"take_bytes.visits",
    ];
    static MAP: std::sync::OnceLock<[usize; CRT_PHASE_NAMES.len()]> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut out = [usize::MAX; CRT_PHASE_NAMES.len()];
        for (i, resource) in resources().iter().enumerate() {
            let Some(id) = resource.id.get() else { continue };
            let found = CRT_PHASE_NAMES.iter().position(|&want| id.to_bytes() == want);
            if let Some(k) = found.filter(|&k| out[k] == usize::MAX) {
                out[k] = i;
            }
        }
        out
    });
    if let Some(&rid) = map.get(which).filter(|&&rid| rid < 4096) {
        // SAFETY: only this backend counts its visits.
        unsafe {
            let visits = &mut crate::crt::host::pg_syms::sift_backend_visits[rid];
            *visits = visits.wrapping_add(1);
        }
    }
}
pub(crate) fn sift_r3_host_phase_visit(which: i32) {
    #[cfg(feature = "testing")]
    record_phase_visit(which as usize);
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
/// A setting that only test builds have, else 0.
macro_rules! test_setting {
    ($name:ident) => {{
        #[cfg(feature = "testing")]
        // SAFETY: a setting of this backend.
        let value = unsafe { super::pg_syms::$name as i32 };
        #[cfg(not(feature = "testing"))]
        let value = 0;
        value
    }};
}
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
super::host_fns! {
    pub(crate) fn parent(cx: &HostMemCtx) -> Option<&HostMemCtx> => unsafe { cx.as_ptr().cast::<u8>().byte_add(sift_pg_base::sys::pg_layout().mcxt_parent).cast::<*const HostMemCtx>().read().as_ref() };
    pub(crate) fn first_child(cx: &HostMemCtx) -> Option<&HostMemCtx> => unsafe { cx.as_ptr().cast::<u8>().byte_add(sift_pg_base::sys::pg_layout().mcxt_firstchild).cast::<*const HostMemCtx>().read().as_ref() };
    pub(crate) fn next_child(cx: &HostMemCtx) -> Option<&HostMemCtx> => unsafe { cx.as_ptr().cast::<u8>().byte_add(sift_pg_base::sys::pg_layout().mcxt_nextchild).cast::<*const HostMemCtx>().read().as_ref() };
    pub(crate) fn set_parent(cx: &HostMemCtx, parent: Option<&HostMemCtx>) => {
        unsafe { super::pg_syms::MemoryContextSetParent(cx.as_ptr(), parent.map_or(ptr::null_mut(), HostMemCtx::as_ptr)) }
    };
}
pub(crate) fn sift_r3_host_prog_table_find(out_size: &mut usize) -> *mut CProgressShm {
    // SAFETY: the name is a string literal, and the size is writable.
    unsafe { sift_dsm_find(PROGRESS_NAME.as_ptr(), core::ptr::from_mut(out_size).cast()).cast() }
}
fn relation_info(rel: Option<&HostRel>) -> [u32; 20] {
    let mut raw = [0u32; 20];
    // SAFETY: the relation is null or open, and the record is writable.
    unsafe {
        pg::sift_crt_pg_relation_info(rel.map_or(ptr::null_mut(), HostRel::as_ptr).cast(), raw.as_mut_ptr().cast())
    };
    raw
}
/// The name that `relation_info` puts after its ids.
fn relation_name(info: &[u32; 20]) -> [c_char; 64] {
    let bytes = info[4..].iter().flat_map(|word| word.to_ne_bytes());
    let mut name = [0; 64];
    for (to, from) in name.iter_mut().zip(bytes) {
        *to = from as c_char;
    }
    name
}
pub(crate) fn sift_r3_host_prog_rel_start_info(rel: Option<&HostRel>, out: &mut CRelStartInfo) {
    let info = relation_info(rel);
    // SAFETY: only this backend writes its identity.
    unsafe {
        out.db = MyDatabaseId;
        out.role = GetUserId();
        out.session = GetSessionUserId();
        out.leader = MyProcPid;
        out.proc_num = sift_pg_sys::pg::MyProcNumber;
        out.leader_start = crate::crt::host::pg_syms::MyStartTimestamp;
    }
    (out.rel, out.heap, out.file, out.am) = (info[0], info[1], info[2], info[3]);
    out.name = relation_name(&info);
}
pub(crate) fn sift_r3_host_prog_rel_name_am(index: &HostRel, out_name: &mut [c_char; 64], out_am: &mut u32) {
    let info = relation_info(Some(index));
    *out_name = relation_name(&info);
    *out_am = info[3];
}
pub(crate) fn sift_r3_host_prog_read_io(out_io13: &mut [u64; 13], out_xlog: &mut u64) {
    // SAFETY: both slices/refs are writable for the call.
    // SAFETY: reads backend-local PostgreSQL buffer/WAL usage counters and sift_xlog_pages_written.
    unsafe {
        unsafe extern "C" {
            static sift_xlog_pages_written: u64;
        }
        let b = &*(&raw const sift_pg_sys::pg::pgBufferUsage);
        let w = &*(&raw const sift_pg_sys::pg::pgWalUsage);
        *out_io13 = [
            b.shared_blks_hit as u64,
            b.shared_blks_read as u64,
            b.shared_blks_dirtied as u64,
            b.shared_blks_written as u64,
            b.local_blks_hit as u64,
            b.local_blks_read as u64,
            b.local_blks_dirtied as u64,
            b.local_blks_written as u64,
            b.temp_blks_read as u64,
            b.temp_blks_written as u64,
            w.wal_records as u64,
            w.wal_fpi as u64,
            w.wal_bytes,
        ];
        *out_xlog = sift_xlog_pages_written;
    }
}
pub(crate) fn sift_r3_host_prog_emit_notice(msg: &CStr) {
    // SAFETY: `msg` is a valid NUL-terminated string.
    unsafe {
        pg_global::result(|| {
            Ok(sift_pg_base::pg::guard(|| {
                if sift_pg_sys::pg::errstart(sift_pg_sys::pg::NOTICE, ptr::null()) {
                    let _ = sift_pg_sys::pg::errmsg_internal(c"%s".as_ptr(), msg.as_ptr());
                    sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
                }
            })?)
        })
    };
}
super::host_fns! { unsafe
    pub fn sift_r3_host_mcxt_delete(cx: *mut HostMemCtx) => { super::pg_syms::MemoryContextDelete(cx); };
}
super::host_fns! {
    pub(crate) fn sift_r3_host_cache_step_lookup() => { pg::sift_crt_pg_track_lookup(); };
    pub(crate) fn sift_r3_host_cache_guc_kb() -> i32 => unsafe { super::pg_syms::sift_backend_cache_kb };
    pub(crate) fn sift_r3_host_cache_max_conns() -> i32 => unsafe { super::pg_syms::MaxConnections };
    pub(crate) fn sift_r3_host_cache_stress() -> bool => test_setting!(sift_cache_stress) != 0;
    pub(crate) fn sift_r3_host_prog_phase_count() -> i32 => pg::sift_crt_pg_phase_count() as i32;
    pub(crate) fn sift_r3_host_prog_resource_count() -> i32 => pg::sift_crt_pg_resource_count() as i32;
    pub(crate) fn sift_r3_host_prog_slots_limit() -> i32 => pg::sift_crt_pg_progress_slots() as i32;
    pub(crate) fn sift_r3_host_prog_table_try() -> *mut CProgressShm => unsafe { sift_dsm_try(PROGRESS_NAME.as_ptr(), PROGRESS_TOTAL, progress_dsm_init).cast() };
    pub(crate) fn sift_r3_host_my_pid() -> i32 => unsafe { sift_fc_host_my_pid() };
    pub(crate) fn sift_r3_host_my_db() -> u32 => unsafe { u64::from(super::pg_syms::MyDatabaseId) as u32 };
    pub(crate) fn sift_r3_host_prog_test_off() -> bool => test_setting!(sift_test_progress_off) != 0;
    pub(crate) fn sift_r3_host_prog_resource_phase(res_id: i32) -> i32 => resources().get(res_id as usize).map_or(-1, |r| r.phase);
    pub(crate) fn sift_r3_host_prog_mutant1() -> bool => pg::sift_crt_pg_progress_mutant() != 0;
    pub(crate) fn sift_r3_host_prog_notices_enabled() -> bool => pg::sift_crt_pg_notices() != 0;
    pub(crate) fn sift_r3_host_prog_phase_op(phase: i32) -> Option<&'static CStr> => phases().get(phase as usize).and_then(|p| p.operation.get());
}
pub(crate) fn sift_r3_host_prog_am_op(am: u32) -> &'static CStr {
    // SAFETY: the catalog of our access methods is null or set up.
    let cat = unsafe { sift_catalog().as_ref() };
    match cat {
        Some(c) if am == c.col_am => c"col",
        Some(c) if am == c.am => c"bm25",
        Some(c) if am == c.tbl_am => c"table",
        _ => c"sift",
    }
}
pub(crate) fn sift_r3_host_cache_create_slab(slot_size: usize) -> Result<(*mut HostMemCtx, usize), SiftError> {
    let mut header = 0u64;
    let cx = unsafe { pg::sift_crt_pg_create_slab(slot_size as u64, &mut header)? };
    Ok((cx, header as usize))
}
pub(crate) fn sift_r3_host_cache_create_retired() -> Result<*mut HostMemCtx, SiftError> {
    const NAME: &CStr = c"SiftCacheRetiredContext";
    unsafe { sift_pg_base::pg::mcxt::mcxt_create_small(super::pg_syms::TopMemoryContext, NAME) }
}
pub(crate) fn sift_r3_host_prog_register_hooks() {
    if !PROG_HOOKS_DONE.replace(true) {
        // SAFETY: the callbacks live as long as the backend.
        unsafe {
            shm_budget::sift_shm_register_before_exit(prog_exit_cb, 0);
            sift_xact_callback(Some(prog_xact_cb), ptr::null_mut());
            sift_subxact_callback(Some(prog_subxact_cb), ptr::null_mut());
        }
    }
}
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

pub(crate) fn sift_r3_host_prog_resource_bound(
    res_id: i32,
    inputs: &sift_abi::handles::SiftPhaseInputs,
) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    // SAFETY: nothing above holds what the jump of an error would leak.
    unsafe {
        pg_global::result(|| crate::crt::host::leaf::op::prog_res_bound(inputs, &mut out, i64::from(res_id)));
    }
    out
}
pub(crate) fn sift_r3_host_prog_copy_row(cx: &HostMemCtx, row: &CProgressRow) -> *mut CProgressRow {
    let sz = mem::size_of::<CProgressRow>() as u64;
    unsafe {
        let dst = pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::sift_crt_pg_alloc(cx.as_ptr().cast(), sz)?;
            Ok(())
        });
        sift_pg_base::guard::copy_opt(row, dst.cast::<CProgressRow>(), 1);
        dst.cast()
    }
}
pub(crate) fn sift_r3_host_prog_gate_check_maint(phase_seq: u64) {
    let gate = test_setting!(sift_test_progress_gate);
    let is_bgw = vis_dsm::dsm_host_is_bgworker();
    if gate > 0 && gate == phase_seq as i32 && is_bgw {
        sift_rs_r3_progress_set_waiting(true);
        unsafe { pg_global::result(|| pg::sift_crt_pg_test_wait(12)) };
        sift_rs_r3_progress_set_waiting(false);
    }
}
pub(crate) fn sift_r3_host_prog_gate_check_build(key: i32) {
    let gate = test_setting!(sift_test_progress_gate);
    if gate == 10 {
        sift_rs_r3_progress_set_waiting(true);
        unsafe { pg_global::result(|| pg::sift_crt_pg_test_wait(i64::from(key))) };
        sift_rs_r3_progress_set_waiting(false);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context_in(parent: *mut HostMemCtx, name: *const c_char) -> *mut HostMemCtx {
    super::create_context(unsafe { parent.as_ref() }, unsafe { crate::csys::sql_api::opt_cstr(name) }, |p, n| unsafe {
        pg::sift_crt_pg_create_cache_child(p, n)
    })
}
pub fn sift_cache_root_context() -> *mut HostMemCtx {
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
    unsafe { pg_global::result(|| sift_rs_r3_cache_retire_context(cx.as_ref())) };
}
pub unsafe extern "C" fn sift_cache_resync_context(cx: *mut HostMemCtx) {
    unsafe { pg_global::call(|eb| sift_rs_r3_cache_resync_context(cx, eb)) };
}
pub unsafe extern "C" fn sift_cache_free(ptr: *mut c_void) {
    if let Some(p) = core::ptr::NonNull::new(ptr.cast()) {
        unsafe { pg_global::result(|| sift_rs_r3_cache_free(p)) };
    }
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
    // SAFETY: creates the backend cache root context under TopMemoryContext.
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let parent = sift_pg_sys::pg::TopMemoryContext;
        sift_pg_sys::pg::AllocSetContextCreateInternal(parent, c"SiftBackendCacheContext".as_ptr(), 0, 1024, 65536)
            .cast()
    })?)
}
pub(crate) fn sift_r3_host_cache_call_oldest(kind: &CCacheKind) -> Result<u64, SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    Ok(sift_pg_base::pg::guard(|| unsafe { kind.oldest.map_or(0, |f| f(kind.ctx)) })?)
}
pub(crate) fn sift_r3_host_cache_call_evict_one(kind: &CCacheKind) -> Result<bool, SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    Ok(sift_pg_base::pg::guard(|| unsafe { kind.evict_one.is_some_and(|f| f(kind.ctx)) })?)
}
pub(crate) fn sift_r3_host_cache_call_evict_all(kind: &CCacheKind) -> Result<(), SiftError> {
    // SAFETY: `kind` is a registered cache kind descriptor.
    // SAFETY: `kind` is a registered cache kind descriptor.
    Ok(sift_pg_base::pg::guard(|| unsafe {
        if let Some(f) = kind.evict_all {
            f(kind.ctx);
        } else if let Some(f) = kind.evict_one {
            while f(kind.ctx) {}
        }
    })?)
}
