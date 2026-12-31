use crate::crt::entry::{
    ACT_INSUFFICIENT_RESOURCES, ERRCODE_CONFIG_LIMIT_EXCEEDED, ERRCODE_DISK_FULL_CODE, ERRCODE_OUT_OF_MEM, PG_ERROR,
    PG_LOG, core_ereport, core_limits, sift_vis_page_cache,
};
use crate::csys::shm_dsmreg::SiftDsmInitFn;
use crate::csys::vis::{CSiftVis, SiftTidTestFn, SiftVisNextFn};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::handles::DsmSegment;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::sys::crt_entry::*;
use sift_pg_agg_exec::abi::pg_sys::dsm_find_mapping;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg::{IndexFetchTableData, ReleaseBuffer, dsm_unpin_segment};
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_DSA, DSM_DYN_MAX, DSM_HANDLE_INVALID, DsmDir, DsmDirEnt, DsmDynBytes, cbuf_bytes,
    cbuf_copy,
};
use std::ffi::CString;

#[repr(C)]
#[cfg(feature = "testing")]
struct CSiftDsmDeferred {
    name: [u8; 48],
    n: i64,
}

sift_pg_base::pg_backend_local! {
    static DIR_MADE: Cell<Option<Option<&'static AtomicU32>>> = const { Cell::new(None) };
}
use crate::crt::host::shm::sift_shm_host_dsa_detach;
use crate::pg::externs::{IsInParallelMode, IsTransactionState, read_stream_end, sift_library_build};
unsafe extern "C" {
    pub(crate) fn sift_vis_host_relid(heap: *mut HostRel) -> u32;
    #[link_name = "BufferGetBlockNumber"]
    pub(crate) fn sift_vis_host_buf_block_num(buf: i32) -> u32;
    pub(crate) fn sift_vis_host_buf_contents(buf: i32) -> *const u8;
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_vis_host_nblocks(heap: *mut HostRel, out: *mut u32);
    pub(crate) fn sift_vis_host_vm_nblocks(heap: *mut HostRel, out: *mut u32);
    pub(crate) fn sift_vis_host_read_vm_buf(heap: *mut HostRel, mapblk: u32, out_buf: *mut i32, out_contents: *mut *const u8);
    pub(crate) fn sift_vis_host_begin(heap: *mut HostRel, snapshot: *mut HostSnap, out_use_vm: *mut bool, out_mcxt: *mut *mut HostMemCtx, out_fetch: *mut *mut IndexFetchTableData, out_heap_nblocks: *mut u32, out_vm_nblocks: *mut u32);
    pub(crate) fn sift_vis_host_dir_check(index: *mut HostRel, dirbuf_inout: *mut i32, dir_version: u32, out_moved: *mut bool);
    pub(crate) fn sift_vis_host_stream_begin(v: *mut CSiftVis, out_stream: *mut *mut sift_abi::HostReadStream);
    pub(crate) fn sift_vis_host_stream_next_buf(stream: *mut sift_abi::HostReadStream, out_buf: *mut i32, out_seq: *mut u64);
    pub(crate) fn sift_vis_host_table_filter_page(fetch: *mut IndexFetchTableData, snapshot: *mut HostSnap, blk: u32, offmask: *mut u64, out_left: *mut c_int);
    pub(crate) fn sift_vis_host_heap_filter_page(v: *mut CSiftVis, blk: u32, buf_in: i32, full_scan: bool, out_vis_words: *mut u64, offmask: *mut u64, out_left: *mut c_int);
    pub(crate) fn sift_vis_host_tid_test(blk: u32, off: u16, test: SiftTidTestFn, arg: *mut c_void, out_vis: *mut bool);
    pub(crate) fn sift_vis_host_fetch_tuple(fetch: *mut IndexFetchTableData, tid: *mut sift_abi::ffi::CItemPointerData, snapshot: *mut HostSnap, slot: *mut sift_abi::HostSlot, out_ok: *mut bool);
    pub(crate) fn sift_vis_host_call_next(next: SiftVisNextFn, arg: *mut c_void, out_blk: *mut u32);
    pub(crate) fn sift_vis_host_fetch_reset(fetch: *mut IndexFetchTableData);
    pub(crate) fn sift_vis_host_fetch_end(fetch: *mut IndexFetchTableData);
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
    #[cfg(feature = "testing")]
    static sift_dsm_test_build: [c_char; 16];
    #[cfg(feature = "testing")]
    static mut sift_dsm_deferred: [CSiftDsmDeferred; 8];
    fn dsm_segment_address(seg: *mut DsmSegment) -> *mut c_void;
    fn dsm_segment_handle(seg: *mut DsmSegment) -> u32;
    fn dsm_detach(seg: *mut DsmSegment);
}
use crate::f1::root::am::sift_col_writing;
use crate::pg::externs::sift_shm_first;
/* ---- Visibility host helpers (replaces src/host_pg/core_vis_pg.c) ---- */
pub(crate) fn vis_host_release_buf(buf: i32) {
    unsafe { ReleaseBuffer(buf) };
}
pub(crate) unsafe fn vis_host_fetch_reset(fetch: *mut IndexFetchTableData) {
    unsafe { pg_global::call(|eb| sift_vis_host_fetch_reset(fetch, eb)) };
}
pub(crate) unsafe fn vis_host_fetch_end(fetch: *mut IndexFetchTableData) {
    unsafe { pg_global::call(|eb| sift_vis_host_fetch_end(fetch, eb)) };
}
pub(crate) unsafe fn vis_host_test_pause(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        let mut r = EntryVisibilityGate::default();
        unsafe { r.call(err) }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = err;
        SiftStatus::Ok
    }
}
pub(crate) fn vis_host_page_cache_enabled() -> bool {
    unsafe { sift_vis_page_cache }
}
pub(crate) unsafe fn vis_host_stream_end(stream: *mut sift_abi::HostReadStream) {
    unsafe { read_stream_end(stream.cast()) };
}
/* ---- DSM registry host helpers (replaces src/host_pg/shm_dsmreg_pg.c) ---- */
fn shmem_try_locked(name: &'static CStr, size: usize, found: &mut bool) -> Result<*mut c_void, SiftError> {
    let mut r = EntrySharedStruct { p0: crate::ffi_ptr(name.as_ptr()), u64s_0: size as u64, ..Default::default() };
    match unsafe { r.try_call() } {
        Ok(()) => {
            *found = r.b2;
            Ok(r.p2)
        }
        Err(error) if error.sqlstate().0 == ERRCODE_OUT_OF_MEM => {
            *found = false;
            Ok(ptr::null_mut())
        }
        Err(error) => Err(error),
    }
}
fn with_addin_lock<R>(body: impl FnOnce() -> R) -> R {
    dsm_host_addin_lock(true);
    let out = body();
    dsm_host_addin_unlock();
    out
}
/// The resource owner of a segment that is being made. A segment that could not be made goes with it.
struct SegmentOwner(EntryOwnerState);
impl SegmentOwner {
    fn begin() -> Result<Self, SiftError> {
        let mut owner = EntryOwnerState::default();
        unsafe { owner.try_call() }?;
        Ok(Self(owner))
    }
    fn end(mut self, failed: bool) {
        (self.0.i32s_0, self.0.b0) = (1, failed);
        let _ = unsafe { self.0.call(&mut SiftErrBuf::default()) };
    }
}
/// A new segment, or None with the reason in `why` when there is no room for it.
///
/// # Safety
/// `name` is null or a string.
unsafe fn create_segment(
    name: *const c_char,
    size: usize,
    why: &mut [u8],
) -> Result<Option<*mut DsmSegment>, SiftError> {
    let owner = SegmentOwner::begin()?;
    #[cfg(feature = "testing")]
    if unsafe { crate::csys::shm_dsmreg::sift_rs_dsm_test_fails(name) } {
        owner.end(true);
        let msg = format!(
            "could not resize shared memory segment \"/PostgreSQL.0\" to {size} bytes: No space left on device (test)"
        );
        cbuf_copy(why, msg.as_bytes());
        return Ok(None);
    }
    let _ = name;
    let mut made = EntrySegmentOpen { i32s_0: 1, u64s_0: size as u64, ..Default::default() };
    let mut eb = SiftErrBuf::default();
    let status = unsafe { made.call(&mut eb) };
    owner.end(status != SiftStatus::Ok);
    if status == SiftStatus::Ok {
        return Ok(Some(made.p4));
    }
    let error = sift_pg_base::guard::err_from_buf(status, &eb);
    let sqlcode = error.sqlstate().0;
    if (sqlcode & 0xfff) == ACT_INSUFFICIENT_RESOURCES || sqlcode == ERRCODE_DISK_FULL_CODE {
        cbuf_copy(why, &eb.msg[..(eb.msg_len as usize).min(eb.msg.len())]);
        return Ok(None);
    }
    Err(error)
}
/// The flag in the main shared memory that says whether the directory exists, or None when it has no room.
fn directory_made() -> Result<Option<&'static AtomicU32>, SiftError> {
    if let Some(made) = DIR_MADE.get() {
        return Ok(made);
    }
    let made = with_addin_lock(|| {
        let mut found = false;
        let made = shmem_try_locked(c"pg_sift_dsm_dir_made", 4, &mut found)?;
        // SAFETY: the main shared memory stays mapped for the life of the backend.
        let made = unsafe { made.cast::<AtomicU32>().as_ref() };
        if let (false, Some(made)) = (found, made) {
            made.store(0, Ordering::Relaxed);
        }
        Ok(made)
    });
    DIR_MADE.set(Some(made.as_ref().ok().copied().flatten()));
    made
}
/// The directory of the shared tables, or None with the reason in `why` when there is no room for it.
pub(crate) fn dsm_host_dir_segment(why: &mut [u8]) -> Result<Option<*mut DsmDir>, SiftError> {
    let name = c"pg_sift_dsm_dir";
    let made = directory_made()?;
    if made.is_none_or(|made| made.load(Ordering::Relaxed) == 0) {
        let Some(seg) = (unsafe { create_segment(name.as_ptr(), size_of::<DsmDir>(), why) })? else {
            return Ok(None);
        };
        unsafe { dsm_detach(seg) };
    }
    let mut named = EntryNamedSegment {
        p0: crate::ffi_ptr(name.as_ptr()),
        u64s_0: size_of::<DsmDir>() as u64,
        ..Default::default()
    };
    unsafe { named.try_call() }?;
    if let Some(made) = made {
        made.store(1, Ordering::Relaxed);
    }
    Ok((!named.p2.is_null()).then_some(named.p2.cast()))
}
pub unsafe fn dsm_host_code_id() -> *const c_char {
    #[cfg(feature = "testing")]
    unsafe {
        if sift_dsm_test_build[0] != 0 {
            return sift_dsm_test_build.as_ptr();
        }
    }
    unsafe { sift_library_build() }
}
pub(crate) fn dsm_host_shared_tables_limit() -> usize {
    (unsafe { core_limits()[3] }).max(0) as usize
}
fn init_lock_step(step: i32, exclusive: bool) {
    let mut r = EntryInitLock { i32s_0: step, b0: exclusive, ..Default::default() };
    let _ = unsafe { r.call(&mut SiftErrBuf::default()) };
}
pub(crate) fn dsm_host_addin_lock(exclusive: bool) {
    init_lock_step(0, exclusive);
}
pub(crate) fn dsm_host_addin_unlock() {
    init_lock_step(1, false);
}
pub(crate) fn dsm_host_find_mapping(handle: u32) -> *mut DsmSegment {
    unsafe { dsm_find_mapping(handle) }
}
pub(crate) unsafe fn dsm_host_seg_addr(seg: *mut DsmSegment) -> *mut c_void {
    unsafe { dsm_segment_address(seg) }
}
pub(crate) unsafe fn dsm_host_seg_handle(seg: *mut DsmSegment) -> u32 {
    unsafe { dsm_segment_handle(seg) }
}
pub(crate) unsafe fn dsm_host_detach(seg: *mut DsmSegment) {
    unsafe { dsm_detach(seg) };
}
pub(crate) fn dsm_host_unpin_segment(handle: u32) {
    unsafe { dsm_unpin_segment(handle) };
}
pub(crate) fn dsm_host_map_entry(e: &mut DsmDirEnt) -> Result<*mut DsmSegment, SiftError> {
    let handle = e.handle;
    let existing = dsm_host_find_mapping(handle);
    if !existing.is_null() {
        return Ok(existing);
    }
    let mut open =
        EntrySegmentOpen { b0: true, u32s_0: handle, p0: crate::ffi_ptr(e.name.as_ptr()), ..Default::default() };
    let mut pin = EntrySegmentPin { b0: true, users: &raw mut e.users, ..Default::default() };
    let mapped = unsafe { open.try_call() }.and_then(|()| {
        pin.p4 = open.p4;
        unsafe { pin.try_call() }
    });
    mapped.inspect_err(|_| {
        let partial = dsm_host_find_mapping(handle);
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
    })?;
    Ok(pin.p4)
}
/// A segment for `e` that `init` has set up, or None with the reason in `why` when there is no room for it.
///
/// # Safety
/// `name` is null or a string, and `init` sets up a table of `size` bytes.
pub(crate) unsafe fn dsm_host_create_entry(
    e: &mut DsmDirEnt,
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    why: &mut [u8],
) -> Result<Option<*mut DsmSegment>, SiftError> {
    let Some(seg) = (unsafe { create_segment(name, size, why) })? else { return Ok(None) };
    let mut setup = EntrySegmentPin { b0: true, init: Some(init), p4: seg, ..Default::default() };
    let mut pin = EntrySegmentPin { b0: true, b1: true, users: &raw mut e.users, p4: seg, ..Default::default() };
    // SAFETY: the segment is mapped; a table that could not be set up is not pinned and goes with its mapping.
    unsafe { setup.try_call().and_then(|()| pin.try_call()).inspect_err(|_| dsm_detach(seg)) }?;
    Ok(Some(seg))
}
pub(crate) fn dsm_host_reap_warm(d: &mut DsmDir, indices: &[usize]) -> Result<(), SiftError> {
    let mut areas = [ptr::null_mut::<sift_abi::PgDsaArea>(); DSM_DIR_ENTRIES];
    let reaped = reap_entries(d, indices, &mut areas);
    for area in areas.into_iter().filter(|area| !area.is_null()) {
        unsafe { sift_shm_host_dsa_detach(area) };
    }
    reaped
}
fn reap_entries(
    d: &mut DsmDir,
    indices: &[usize],
    areas: &mut [*mut sift_abi::PgDsaArea; DSM_DIR_ENTRIES],
) -> Result<(), SiftError> {
    for (area, &idx) in areas.iter_mut().zip(indices) {
        let e = &d.ent[idx];
        if e.users.load(Ordering::Relaxed) == DSM_DIR_WARM_DSA {
            let mut attach = EntryAreaAttach { u32s_0: e.handle, ..Default::default() };
            unsafe { attach.try_call() }?;
            *area = attach.p0;
        }
    }
    for (&area, &idx) in areas.iter().zip(indices) {
        let e = &mut d.ent[idx];
        if !area.is_null() {
            unsafe { EntryAreaUnpin { p0: area, ..Default::default() }.try_call() }?;
        }
        dsm_host_unpin_segment(e.handle);
        e.handle = DSM_HANDLE_INVALID;
        e.users.store(0, Ordering::Relaxed);
    }
    Ok(())
}
/// The sizes of the dynamic tables in the main shared memory, null when it has no room.
pub(crate) fn dsm_host_dyn_table() -> *mut DsmDynBytes {
    let size = size_of::<DsmDynBytes>() * DSM_DYN_MAX;
    with_addin_lock(|| {
        let mut found = false;
        let table = shmem_try_locked(c"pg_sift_dsm_dyn_bytes", size, &mut found).unwrap_or(ptr::null_mut());
        if !table.is_null() && !found {
            unsafe { sift_pg_base::zero::zero_slice(table.cast::<u8>(), size) };
        }
        table.cast()
    })
}
pub(crate) fn dsm_host_in_tx_non_parallel() -> bool {
    unsafe { IsTransactionState() && !IsInParallelMode() }
}
pub(crate) fn dsm_host_col_writing() -> bool {
    unsafe { sift_col_writing() }
}
pub(crate) unsafe fn dsm_host_deferred_note(name: *const c_char) {
    #[cfg(feature = "testing")]
    unsafe {
        let nm = sift_pg_base::cstr::cstr_bytes(name);
        let base = (&raw mut sift_dsm_deferred).cast::<CSiftDsmDeferred>();
        for slot in sift_pg_base::guard::opt_slice_mut(base, 8) {
            if slot.n == 0 || cbuf_bytes(&slot.name) == nm {
                cbuf_copy(&mut slot.name, nm);
                slot.n += 1;
                return;
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = name;
    }
}
/// Logs once for each table and reason that a table is not shared.
///
/// # Safety
/// `name` and `what` are strings; `guc` is one too, or null.
pub(crate) unsafe fn dsm_host_log_shortage(
    name: *const c_char,
    what: *const c_char,
    guc: *const c_char,
    msg: &[u8],
    hint: Option<&[u8]>,
) {
    const ROOM: &str = "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).";
    let mut reason = [0u8; 200];
    cbuf_copy(&mut reason, msg);
    let what = unsafe {
        if !sift_shm_first(name, reason.as_ptr().cast()) {
            return;
        }
        sift_pg_base::cstr::cstr_lossy(what)
    };
    let reason = String::from_utf8_lossy(cbuf_bytes(&reason));
    let hint = if let Some(hint) = hint {
        CString::new(hint)
    } else if guc.is_null() {
        CString::new(ROOM)
    } else {
        let room = ROOM.trim_end_matches('.');
        CString::new(format!("{room}, or set {} to 0.", unsafe { sift_pg_base::cstr::cstr_lossy(guc) }))
    }
    .unwrap_or_default();
    let msg = CString::new(format!("sift: {what} are not shared with other backends: {reason}")).unwrap_or_default();
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { crate::crt::entry::core_ereport_err(PG_LOG, 0, &msg, Some(&hint), None, &mut eb) };
}
struct AttachContext {
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    what: *const c_char,
    test_fail: bool,
    result: *mut c_void,
}
unsafe extern "C" fn dsm_attach_subxact_cb(arg: *mut c_void) {
    let r = unsafe { &mut *arg.cast::<AttachContext>() };
    if r.test_fail {
        let what = unsafe { sift_pg_base::cstr::cstr_lossy(r.what) };
        let m = CString::new(format!("sift: test: the table of {what} fails")).unwrap_or_default();
        unsafe { core_ereport(PG_ERROR, ACT_INSUFFICIENT_RESOURCES, &m, None, None) };
    }
    let p = unsafe { crate::csys::dsmreg_entry::sift_dsm_try(r.name, r.size, r.init) };
    r.result = p;
    if p.is_null() {
        let why = unsafe { sift_pg_base::cstr::cstr_lossy(crate::csys::shm_dsmreg::sift_dsm_why()) };
        let hp = crate::csys::shm_dsmreg::sift_rs_dsm_why_hint();
        let m = CString::new(format!("sift: {why}")).unwrap_or_default();
        let h = if !hp.is_null() { Some(unsafe { CStr::from_ptr(hp) }) } else { None };
        unsafe { core_ereport(PG_ERROR, ERRCODE_CONFIG_LIMIT_EXCEEDED, &m, h, None) };
    }
}

/// Attaches a table in a subtransaction. Null when that failed, with its error in `msg` and `hint`.
///
/// # Safety
/// `name` and `what` are strings, and `init` sets up a table of `size` bytes.
pub(crate) unsafe fn dsm_host_run_attach_subxact(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    what: *const c_char,
    test_fail: bool,
    msg: &mut [u8],
    hint: &mut [u8],
) -> Result<*mut c_void, SiftError> {
    (msg[0], hint[0]) = (0, 0);
    let mut ctx = AttachContext { name, size, init, what, test_fail, result: ptr::null_mut() };
    let mut attach = EntrySubtransaction {
        p3: msg.as_mut_ptr().cast(),
        p4: hint.as_mut_ptr().cast(),
        p6: crate::ffi_ptr(dsm_attach_subxact_cb as *const ()),
        p7: (&raw mut ctx).cast(),
        u64s_1: msg.len() as u64,
        u64s_2: hint.len() as u64,
        ..Default::default()
    };
    unsafe { attach.try_call() }?;
    Ok(if attach.b2 { ptr::null_mut() } else { ctx.result })
}
pub(crate) fn dsm_host_is_bgworker() -> bool {
    unsafe { sift_pg_sys::pg::MyBackendType == sift_pg_sys::pg::BackendType::B_BG_WORKER }
}
pub(crate) fn dsm_host_test_fail_spec() -> *const c_char {
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_dsm_fail
    }
    #[cfg(not(feature = "testing"))]
    {
        ptr::null()
    }
}
/// # Safety
/// `msg` and `name` are strings.
pub(crate) unsafe fn dsm_host_raise_invariant(msg: *const c_char, name: *const c_char) -> Result<(), SiftError> {
    let mut r = EntryInitLock { i32s_0: 2, p0: crate::ffi_ptr(msg), p1: crate::ffi_ptr(name), ..Default::default() };
    unsafe { r.try_call() }
}
/* ---- Direct C-ABI exports moved from shm_dsmreg_pg.c ---- */
pub unsafe extern "C" fn sift_dsm_code_id() -> *const c_char {
    unsafe { dsm_host_code_id() }
}
pub unsafe fn core_tranche_new(name: *const c_char) -> c_int {
    let mut r = EntryInitLock { i32s_0: 3, p0: crate::ffi_ptr(name), ..Default::default() };
    unsafe { pg_global::call(|err| r.call(err)) };
    r.i32s_1
}
pub unsafe fn core_tranche_register(tranche: c_int, name: *const c_char) {
    let mut r = EntryInitLock { i32s_0: 4, i32s_1: tranche, p0: crate::ffi_ptr(name), ..Default::default() };
    unsafe { pg_global::call(|err| r.call(err)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tranche_shared(name: *const c_char) -> c_int {
    let key = format!("sift_tranche:{}", unsafe { sift_pg_base::cstr::cstr_lossy(name) });
    if key.len() + 1 > 48 {
        let msg = c"sift: shared tranche name is too long";
        unsafe { pg_global::result(|| dsm_host_raise_invariant(msg.as_ptr(), name)) };
    }
    let key = CString::new(key).unwrap_or_default();
    let tranche = with_addin_lock(|| unsafe {
        let mut shared = EntrySharedStruct {
            p0: crate::ffi_ptr(key.as_ptr()),
            u64s_0: size_of::<c_int>() as u64,
            ..Default::default()
        };
        pg_global::call(|err| shared.call(err));
        let slot = &mut *shared.p2.cast::<c_int>();
        if !shared.b2 {
            *slot = core_tranche_new(name);
        }
        *slot
    });
    unsafe { core_tranche_register(tranche, name) };
    tranche
}
