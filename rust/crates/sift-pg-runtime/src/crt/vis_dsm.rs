use crate::crt::entry::{
    ACT_INSUFFICIENT_RESOURCES, ERRCODE_DISK_FULL_CODE, ERRCODE_OUT_OF_MEM, PG_ERROR, PG_LOG, core_ereport,
    core_limits, sift_vis_page_cache,
};
use crate::csys::dsmreg_entry::{c_str, raised};
use crate::csys::shm_dsmreg::{HINT_SHORTAGE, NoRoom, SiftDsmInitFn};
use crate::csys::vis::{CSiftVis, SiftTidTestFn, SiftVisNextFn};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::handles::DsmSegment;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::sys::crt_entry::*;
use sift_pg_agg_exec::abi::pg_sys::dsm_find_mapping;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg::{IndexFetchTableData, ReleaseBuffer, dsm_unpin_segment};
#[cfg(feature = "testing")]
use sift_shm::dsmreg::test_dsm_fail_matches;
use sift_shm::dsmreg::{DSM_DIR_WARM_DSA, DSM_DYN_MAX, DsmDir, DsmDirEnt, DsmDynBytes};
use std::ffi::CString;

#[repr(C)]
#[cfg(feature = "testing")]
struct CSiftDsmDeferred {
    name: [u8; 48],
    n: i64,
}

sift_pg_base::pg_backend_local! {
    /// `None` before the first use.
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
/* ---- What the registry of shared tables needs from the server ---- */
/// A result, or the message of PostgreSQL when the server has no shared memory left for it.
pub(crate) type Room<T> = Result<T, CString>;

/// `AddinShmemInitLock` while this process holds it.
#[derive(Debug)]
pub(crate) struct AddinLock(PhantomData<*mut ()>);

impl AddinLock {
    pub(crate) fn shared() -> Self {
        Self::take(false)
    }

    pub(crate) fn exclusive() -> Self {
        Self::take(true)
    }

    fn take(exclusive: bool) -> Self {
        let mut r = EntryInitLock { b0: exclusive, ..Default::default() };
        // SAFETY: takes a lock of the server on the backend thread.
        let _ = unsafe { r.call(&mut SiftErrBuf::default()) };
        Self(PhantomData)
    }
}

impl Drop for AddinLock {
    fn drop(&mut self) {
        let mut r = EntryInitLock { i32s_0: 1, ..Default::default() };
        // SAFETY: `take` took the lock.
        let _ = unsafe { r.call(&mut SiftErrBuf::default()) };
    }
}

/// Fixed shared memory `name`, and whether another process has made it before. `None` when it has no room.
fn fixed_memory(_held: &AddinLock, name: &CStr, size: usize) -> Result<Option<(NonNull<c_void>, bool)>, SiftError> {
    let mut r = EntrySharedStruct { p0: crate::ffi_ptr(name.as_ptr()), u64s_0: size as u64, ..Default::default() };
    // SAFETY: the name is a C string and this process holds the lock.
    match unsafe { r.try_call() } {
        Ok(()) => Ok(NonNull::new(r.p2).map(|at| (at, r.b2))),
        Err(error) if error.sqlstate().0 == ERRCODE_OUT_OF_MEM => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether the directory exists, for all processes. `None` when that cannot be noted.
fn directory_made() -> Result<Option<&'static AtomicU32>, SiftError> {
    if let Some(made) = DIR_MADE.with(Cell::get) {
        return Ok(made);
    }
    DIR_MADE.with(|made| made.set(Some(None)));
    let held = AddinLock::exclusive();
    let made = fixed_memory(&held, c"pg_sift_dsm_dir_made", size_of::<AtomicU32>())?.map(|(at, found)| {
        // SAFETY: the memory has this size and stays mapped.
        let made = unsafe { &*at.as_ptr().cast::<AtomicU32>() };
        if !found {
            made.store(0, Ordering::Relaxed);
        }
        made
    });
    DIR_MADE.with(|cell| cell.set(Some(made)));
    Ok(made)
}

fn create_segment(name: &CStr, size: usize) -> Result<Room<NonNull<DsmSegment>>, SiftError> {
    let mut own = EntryOwnerState::default();
    // SAFETY: opens a resource owner on the backend thread; `close` below ends it.
    unsafe { own.try_call()? };
    let close = |failed: bool| {
        let mut own = EntryOwnerState { i32s_0: 1, b0: failed, ..own };
        // SAFETY: the owner was opened above and is closed once.
        let _ = unsafe { own.call(&mut SiftErrBuf::default()) };
    };
    #[cfg(feature = "testing")]
    if test_fails(name) {
        close(true);
        let message = format!(
            "could not resize shared memory segment \"/PostgreSQL.0\" to {size} bytes: No space left on device (test)"
        );
        return Ok(Err(cstring_lossy(message)));
    }
    let _ = name;
    let mut open = EntrySegmentOpen { i32s_0: 1, u64s_0: size as u64, ..Default::default() };
    let mut eb = SiftErrBuf::default();
    // SAFETY: creates a segment on the backend thread.
    let st = unsafe { open.call(&mut eb) };
    close(st != SiftStatus::Ok);
    if st == SiftStatus::Ok {
        return NonNull::new(open.p4).map(Ok).ok_or_else(|| SiftError::invariant("a new segment has no address"));
    }
    let error = sift_pg_base::guard::err_from_buf(st, &eb);
    let sqlstate = error.sqlstate().0;
    if (sqlstate & 0xfff) == ACT_INSUFFICIENT_RESOURCES || sqlstate == ERRCODE_DISK_FULL_CODE {
        let length = (eb.msg_len as usize).min(eb.msg.len());
        return Ok(Err(cstring_lossy(&eb.msg[..length])));
    }
    Err(error)
}

pub(crate) fn directory_segment() -> Result<Room<&'static DsmDir>, SiftError> {
    const NAME: &CStr = c"pg_sift_dsm_dir";
    let made = directory_made()?;
    if made.is_none_or(|made| made.load(Ordering::Relaxed) == 0) {
        match create_segment(NAME, size_of::<DsmDir>())? {
            // SAFETY: the segment only proves that there is room, and nobody uses it.
            Ok(segment) => unsafe { dsm_detach(segment.as_ptr()) },
            Err(why) => return Ok(Err(why)),
        }
    }
    let mut r = EntryNamedSegment {
        p0: crate::ffi_ptr(NAME.as_ptr()),
        u64s_0: size_of::<DsmDir>() as u64,
        ..Default::default()
    };
    // SAFETY: the segment gets the size of a directory.
    unsafe { r.try_call()? };
    if let Some(made) = made {
        made.store(1, Ordering::Relaxed);
    }
    // SAFETY: the segment stays mapped, every field of the directory is atomic, and all bytes are valid.
    let directory = unsafe { r.p2.cast::<DsmDir>().as_ref() };
    directory.map(Ok).ok_or_else(|| SiftError::invariant("the directory of the shared tables has no address"))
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

/// The build of this library.
pub fn code_id() -> CString {
    // SAFETY: the build is a C string of the library.
    cstring_lossy(unsafe { sift_pg_base::cstr::cstr_bytes(dsm_host_code_id()) })
}

pub(crate) fn shared_tables_limit() -> usize {
    (unsafe { core_limits()[3] }).max(0) as usize
}

/// Whether this process has the segment mapped.
pub(crate) fn is_mapped(handle: u32) -> bool {
    // SAFETY: only searches the list of this process.
    unsafe { !dsm_find_mapping(handle).is_null() }
}

/// Unmaps the segment. False when this process has it not mapped.
///
/// # Safety
/// Nothing in this process may use the segment any more.
pub(crate) unsafe fn detach_mapping(handle: u32) -> bool {
    // SAFETY: as the caller promises.
    unsafe {
        let segment = dsm_find_mapping(handle);
        if !segment.is_null() {
            dsm_detach(segment);
        }
        !segment.is_null()
    }
}

/// Lets the segment go with its last user.
pub(crate) fn unpin_segment(handle: u32) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL raises an error when the segment is not pinned.
    Ok(guard(|| unsafe { dsm_unpin_segment(handle) })?)
}

/// The address of the table of `entry`, which this process maps and counts itself for if it had not before.
pub(crate) fn map_entry(entry: &DsmDirEnt) -> Result<*mut c_void, SiftError> {
    let handle = entry.handle.load(Ordering::Relaxed);
    // SAFETY: the segment is mapped when it is found, and `pin` gets the one that `open` has mapped.
    unsafe {
        let mapped = dsm_find_mapping(handle);
        if !mapped.is_null() {
            return Ok(dsm_segment_address(mapped));
        }
        let name = crate::ffi_ptr(entry.name.as_ptr().cast::<c_char>());
        let mut open = EntrySegmentOpen { b0: true, u32s_0: handle, p0: name, ..Default::default() };
        let pinned = open.try_call().and_then(|()| pin_segment(entry, open.p4, false));
        if pinned.is_err() {
            detach_mapping(handle);
        }
        pinned.map(|()| dsm_segment_address(open.p4))
    }
}

/// Keeps the segment mapped and counts this process as a user of `entry`.
///
/// # Safety
/// `segment` must be mapped.
unsafe fn pin_segment(entry: &DsmDirEnt, segment: *mut DsmSegment, is_new: bool) -> Result<(), SiftError> {
    let users = (&raw const entry.users).cast_mut();
    // SAFETY: as the caller promises; the directory stays mapped.
    unsafe { EntrySegmentPin { b0: true, b1: is_new, users, p4: segment, ..Default::default() }.try_call() }
}

/// Makes a segment for `entry` with a table that `init` sets up. Returns its handle and address.
///
/// # Safety
/// `init` must make a valid table from `size` zeroed bytes.
pub(crate) unsafe fn create_entry(
    entry: &DsmDirEnt,
    name: &CStr,
    size: usize,
    init: SiftDsmInitFn,
) -> Result<Room<(u32, *mut c_void)>, SiftError> {
    let segment = match create_segment(name, size)? {
        Ok(segment) => segment.as_ptr(),
        Err(why) => return Ok(Err(why)),
    };
    let mut setup = EntrySegmentPin { b0: true, init: Some(init), p4: segment, ..Default::default() };
    // SAFETY: the segment is mapped; a table that could not be set up is not pinned and goes with its mapping.
    unsafe {
        if let Err(error) = setup.try_call().and_then(|()| pin_segment(entry, segment, true)) {
            dsm_detach(segment);
            return Err(error);
        }
        Ok(Ok((dsm_segment_handle(segment), dsm_segment_address(segment))))
    }
}

/// Gives back tables that are only kept warm, with the areas they own.
pub(crate) fn reap_warm(entries: &[&DsmDirEnt]) -> Result<(), SiftError> {
    let mut areas = Vec::with_capacity(entries.len());
    let reaped = (|| {
        for entry in entries.iter().filter(|entry| entry.users.load(Ordering::Relaxed) == DSM_DIR_WARM_DSA) {
            let mut r = EntryAreaAttach { u32s_0: entry.handle.load(Ordering::Relaxed), ..Default::default() };
            // SAFETY: the entry says that its table owns an area.
            unsafe { r.try_call()? };
            areas.push(r.p0);
        }
        for &area in &areas {
            // SAFETY: the area was attached above.
            unsafe { EntryAreaUnpin { p0: area, ..Default::default() }.try_call()? };
        }
        for entry in entries {
            unpin_segment(entry.handle.load(Ordering::Relaxed))?;
            entry.free();
            entry.users.store(0, Ordering::Relaxed);
        }
        Ok(())
    })();
    for area in areas {
        // SAFETY: the area was attached above and nobody uses it here.
        unsafe { sift_shm_host_dsa_detach(area) };
    }
    reaped
}

pub(crate) fn mapped_bytes_table() -> Option<&'static [DsmDynBytes; DSM_DYN_MAX]> {
    let held = AddinLock::exclusive();
    let size = size_of::<[DsmDynBytes; DSM_DYN_MAX]>();
    let (at, found) = fixed_memory(&held, c"pg_sift_dsm_dyn_bytes", size).ok().flatten()?;
    // SAFETY: the memory has this size and stays mapped; every field is atomic, and zero is valid.
    unsafe {
        if !found {
            sift_pg_base::zero::zero_slice(at.as_ptr().cast::<u8>(), size);
        }
        Some(&*at.as_ptr().cast())
    }
}

pub(crate) fn in_plain_transaction() -> bool {
    unsafe { IsTransactionState() && !IsInParallelMode() }
}

pub(crate) fn is_writing_columns() -> bool {
    unsafe { sift_col_writing() }
}

#[cfg(not(feature = "testing"))]
pub(crate) fn note_deferred(_name: &CStr) {}

/// Counts for a test that the table `name` was wanted while an index was written.
#[cfg(feature = "testing")]
pub(crate) fn note_deferred(name: &CStr) {
    let name = name.to_bytes();
    // SAFETY: C reads these counters in the same thread, between calls.
    let slots = unsafe { &mut *(&raw mut sift_dsm_deferred) };
    let is_free = |slot: &CSiftDsmDeferred| {
        slot.n == 0 || CStr::from_bytes_until_nul(&slot.name).is_ok_and(|n| n.to_bytes() == name)
    };
    if let Some(slot) = slots.iter_mut().find(|slot| is_free(slot)) {
        let length = name.len().min(slot.name.len() - 1);
        slot.name = [0; 48];
        slot.name[..length].copy_from_slice(&name[..length]);
        slot.n += 1;
    }
}

/// Tells once for each reason that the table of `what` is not shared.
pub(crate) fn log_shortage(name: &CStr, what: &CStr, setting: Option<&CStr>, no_room: &NoRoom) {
    let why = no_room.why.to_bytes();
    let why = cstring_lossy(&why[..why.len().min(199)]);
    // SAFETY: both are C strings.
    if !unsafe { sift_shm_first(name.as_ptr(), why.as_ptr()) } {
        return;
    }
    let (what, why) = (what.to_string_lossy(), why.to_string_lossy());
    let message = cstring_lossy(format!("sift: {what} are not shared with other backends: {why}"));
    let hint = match (&no_room.hint, setting) {
        (Some(hint), _) => hint.clone(),
        (None, Some(setting)) => cstring_lossy(format!(
            "Increase the space available for dynamic shared memory or set {} to 0.",
            setting.to_string_lossy()
        )),
        (None, None) => HINT_SHORTAGE.into(),
    };
    let mut eb = SiftErrBuf::default();
    // SAFETY: writes to the log of the server on the backend thread.
    let _ = unsafe { crate::crt::entry::core_ereport_err(PG_LOG, 0, &message, Some(&hint), None, &mut eb) };
}

struct AttachContext<'a> {
    name: &'a CStr,
    size: usize,
    init: SiftDsmInitFn,
    test_error: Option<&'a CStr>,
    at: *mut c_void,
}

unsafe extern "C" fn attach_cb(arg: *mut c_void) {
    // SAFETY: `attach_in_subtransaction` passes its context, whose table and `init` fit.
    unsafe {
        let attach = &mut *arg.cast::<AttachContext<'_>>();
        if let Some(message) = attach.test_error {
            core_ereport(PG_ERROR, ACT_INSUFFICIENT_RESOURCES, message, None, None);
        }
        attach.at = crate::csys::dsmreg_entry::sift_dsm_join(attach.name.as_ptr(), attach.size, attach.init);
    }
}

/// Attaches the table in a transaction of its own, so that a failure leaves the one of the caller alive.
///
/// # Safety
/// `init` must make a valid table from `size` zeroed bytes.
pub(crate) unsafe fn attach_in_subtransaction(
    name: &CStr,
    size: usize,
    init: SiftDsmInitFn,
    what: &CStr,
    test_fail: bool,
) -> Result<Result<*mut c_void, NoRoom>, SiftError> {
    let test_error = cstring_lossy(format!("sift: test: the table of {} fails", what.to_string_lossy()));
    let test_error = test_fail.then_some(&*test_error);
    let mut attach = AttachContext { name, size, init, test_error, at: ptr::null_mut() };
    let (mut message, mut hint) = ([0u8; 256], [0u8; 256]);
    let mut r = EntrySubtransaction {
        p3: message.as_mut_ptr().cast(),
        p4: hint.as_mut_ptr().cast(),
        p6: crate::ffi_ptr(attach_cb as *const ()),
        p7: (&raw mut attach).cast(),
        u64s_1: message.len() as u64,
        u64s_2: hint.len() as u64,
        ..Default::default()
    };
    // SAFETY: the callback matches its context, and both texts have the room that the call is told.
    unsafe { r.try_call()? };
    if !r.b2 {
        return Ok(Ok(attach.at));
    }
    let text = |bytes: &[u8]| CStr::from_bytes_until_nul(bytes).unwrap_or(c"").to_owned();
    Ok(Err(NoRoom { why: text(&message), hint: Some(text(&hint)).filter(|hint| !hint.is_empty()) }))
}

pub(crate) fn dsm_host_is_bgworker() -> bool {
    unsafe { sift_pg_sys::pg::MyBackendType == sift_pg_sys::pg::BackendType::B_BG_WORKER }
}

/// The tables whose attach a test lets fail.
#[cfg(feature = "testing")]
pub(crate) fn dsm_host_test_fail_spec() -> *const c_char {
    unsafe { sift_test_dsm_fail }
}

#[cfg(feature = "testing")]
fn test_fails(name: &CStr) -> bool {
    // SAFETY: the setting is null or a C string.
    let spec = unsafe { sift_pg_base::cstr::cstr_lossy(dsm_host_test_fail_spec()) };
    name.to_str().is_ok_and(|name| test_dsm_fail_matches(&spec, name, dsm_host_is_bgworker()))
}
/* ---- Direct C-ABI exports moved from shm_dsmreg_pg.c ---- */
pub unsafe extern "C" fn sift_dsm_code_id() -> *const c_char {
    unsafe { dsm_host_code_id() }
}
fn tranche_new(name: &CStr) -> Result<c_int, SiftError> {
    let mut r = EntryInitLock { i32s_0: 3, p0: crate::ffi_ptr(name.as_ptr()), ..Default::default() };
    // SAFETY: the name is a C string.
    unsafe { r.try_call()? };
    Ok(r.i32s_1)
}

fn tranche_register(tranche: c_int, name: &CStr) -> Result<(), SiftError> {
    let p0 = crate::ffi_ptr(name.as_ptr());
    // SAFETY: the name is a C string.
    unsafe { EntryInitLock { i32s_0: 4, i32s_1: tranche, p0, ..Default::default() }.try_call() }
}

/// The lock tranche `name`, which all processes share.
fn tranche_shared(name: &CStr) -> Result<c_int, SiftError> {
    let key = cstring_lossy([b"sift_tranche:", name.to_bytes()].concat());
    if key.as_bytes_with_nul().len() > 48 {
        return Err(SiftError::invariant(format!("the shared tranche name {} is too long", name.to_string_lossy())));
    }
    let tranche = {
        let _held = AddinLock::exclusive();
        let mut r = EntrySharedStruct {
            p0: crate::ffi_ptr(key.as_ptr()),
            u64s_0: size_of::<c_int>() as u64,
            ..Default::default()
        };
        // SAFETY: the memory has the size of a tranche, and only the holder of the lock uses it.
        unsafe {
            r.try_call()?;
            let tranche = r.p2.cast::<c_int>();
            if !r.b2 {
                *tranche = tranche_new(name)?;
            }
            *tranche
        }
    };
    tranche_register(tranche, name)?;
    Ok(tranche)
}

/// # Safety
/// `name` must be a C string that stays valid.
pub unsafe fn core_tranche_new(name: *const c_char) -> c_int {
    // SAFETY: as the caller promises.
    unsafe { raised(0, || tranche_new(c_str(name))) }
}

/// # Safety
/// As [`core_tranche_new`].
pub unsafe fn core_tranche_register(tranche: c_int, name: *const c_char) {
    // SAFETY: as the caller promises.
    unsafe { raised((), || tranche_register(tranche, c_str(name))) };
}

/// # Safety
/// As [`core_tranche_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tranche_shared(name: *const c_char) -> c_int {
    // SAFETY: as the caller promises.
    unsafe { raised(0, || tranche_shared(c_str(name))) }
}
