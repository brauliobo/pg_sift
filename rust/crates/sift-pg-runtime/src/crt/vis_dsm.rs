use crate::abi::consts::PG_CACHE_LINE_SIZE;
use crate::crt::entry::{
    ACT_INSUFFICIENT_RESOURCES, ERRCODE_CONFIG_LIMIT_EXCEEDED, ERRCODE_DISK_FULL_CODE,
    ERRCODE_OUT_OF_MEM, PG_ERROR, PG_LOG, core_clear_saved_err, core_ereport, core_limits,
    sift_vis_page_cache,
};
use crate::csys::shm_dsmreg::SiftDsmInitFn;
use crate::csys::vis::{CSiftVis, SiftTidTestFn, SiftVisNextFn};
use crate::pg::externs::MyBackendType;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::handles::{DsmSegment, IndexFetchTableData};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::sys::crt_entry::*;
use sift_pg_agg_exec::abi::pg_sys::dsm_find_mapping;
use sift_pg_base::pg::frame::global as pg_global;
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_DSA, DSM_DYN_MAX, DSM_HANDLE_INVALID, DsmDir, DsmDirEnt,
    DsmDynBytes,
};

#[repr(C)]
#[cfg(feature = "testing")]
struct CSiftDsmDeferred {
    name: [c_char; 48],
    n: i64,
}

sift_pg_base::pg_backend_local! {
    static DIR_MADE: Cell<(bool, *mut AtomicU32)> = const { Cell::new((false, ptr::null_mut())) };
}
use crate::crt::host::shm::sift_shm_host_dsa_detach;
use crate::pg::externs::{
    IsInParallelMode, IsTransactionState, ReleaseBuffer, read_stream_end, sift_library_build,
};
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
    fn dsm_unpin_segment(handle: u32);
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
fn copy_c_msg(dst: *mut c_char, cap: usize, src: &[u8]) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let n = src.len().min(cap - 1);
    unsafe {
        if n > 0 {
            sift_pg_base::guard::copy_opt(src.as_ptr(), dst.cast::<u8>(), n);
        }
        *dst.add(n) = 0;
    }
}
fn shmem_try_locked(
    name: &'static CStr,
    size: usize,
    found: &mut bool,
) -> Result<*mut c_void, sift_host::SiftError> {
    let mut r = EntrySharedStruct::default();
    let mut eb = SiftErrBuf::default();
    r.p0 = name.as_ptr().cast_mut().cast();
    r.u64s_0 = size as u64;
    let st = unsafe { r.call(&mut eb) };
    if st == SiftStatus::Ok {
        *found = r.b2;
        return Ok(r.p2);
    }
    let (sqlcode, _) = unsafe { core_clear_saved_err(false) };
    if sqlcode == ERRCODE_OUT_OF_MEM || st == SiftStatus::ErrOom {
        let _ = unsafe { core_clear_saved_err(true) };
        *found = false;
        return Ok(ptr::null_mut());
    }
    Err(sift_pg_base::guard::err_from_buf(st, &eb))
}
unsafe fn create_seg_raw(
    name: *const c_char,
    size: usize,
    why_out: *mut c_char,
    why_cap: usize,
    shortage_out: &mut bool,
) -> Result<*mut DsmSegment, sift_host::SiftError> {
    *shortage_out = false;
    let mut own = EntryOwnerState::default();
    own.i32s_0 = 0;
    unsafe { own.try_call()? };
    #[cfg(feature = "testing")]
    if unsafe { crate::csys::shm_dsmreg::sift_rs_dsm_test_fails(name) } {
        let mut rel = own;
        rel.i32s_0 = 1;
        rel.b0 = true;
        let mut eb2 = SiftErrBuf::default();
        let _ = unsafe { rel.call(&mut eb2) };
        let msg = format!(
            "could not resize shared memory segment \"/PostgreSQL.0\" to {size} bytes: No space left on device (test)"
        );
        copy_c_msg(why_out, why_cap, msg.as_bytes());
        *shortage_out = true;
        return Ok(ptr::null_mut());
    }
    let _ = name;
    let mut cr = EntrySegmentOpen::default();
    cr.i32s_0 = 1;
    cr.u64s_0 = size as u64;
    let mut eb = SiftErrBuf::default();
    let st = unsafe { cr.call(&mut eb) };
    if st == SiftStatus::Ok {
        let mut rel = own;
        rel.i32s_0 = 1;
        rel.b0 = false;
        let mut eb2 = SiftErrBuf::default();
        let _ = unsafe { rel.call(&mut eb2) };
        return Ok(cr.p4);
    }
    let (sqlcode, _) = unsafe { core_clear_saved_err(false) };
    let mut rel = own;
    rel.i32s_0 = 1;
    rel.b0 = true;
    let mut eb2 = SiftErrBuf::default();
    let _ = unsafe { rel.call(&mut eb2) };
    if (sqlcode & 0xfff) == ACT_INSUFFICIENT_RESOURCES
        || sqlcode == ERRCODE_DISK_FULL_CODE
        || st == SiftStatus::ErrOom
    {
        let _ = unsafe { core_clear_saved_err(true) };
        let mlen = (eb.msg_len as usize).min(eb.msg.len());
        copy_c_msg(why_out, why_cap, &eb.msg[..mlen]);
        *shortage_out = true;
        return Ok(ptr::null_mut());
    }
    Err(sift_pg_base::guard::err_from_buf(st, &eb))
}
pub(crate) unsafe fn dsm_host_dir_segment(
    why_out: *mut c_char,
    why_cap: usize,
) -> Result<(*mut DsmDir, bool), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut shortage = false;
        let made = DIR_MADE.with(|c| {
            let (tried, ptr_m) = c.get();
            if tried {
                return Ok(ptr_m);
            }
            dsm_host_addin_lock(true);
            let mut found = false;
            let res = shmem_try_locked(c"pg_sift_dsm_dir_made", 4, &mut found);
            if let Ok(p) = res {
                if !p.is_null() && !found {
                    (&*p.cast::<AtomicU32>()).store(0, Ordering::Relaxed);
                }
                c.set((true, p.cast()));
            } else {
                c.set((true, ptr::null_mut()));
            }
            dsm_host_addin_unlock();
            res.map(|p| p.cast::<AtomicU32>())
        })?;
        if made.is_null() || (&*made).load(Ordering::Relaxed) == 0 {
            let seg = create_seg_raw(
                c"pg_sift_dsm_dir".as_ptr(),
                core::mem::size_of::<DsmDir>(),
                why_out,
                why_cap,
                &mut shortage,
            )?;
            if seg.is_null() {
                return Ok((ptr::null_mut(), shortage));
            }
            dsm_detach(seg);
        }
        let mut r = EntryNamedSegment::default();
        r.p0 = c"pg_sift_dsm_dir".as_ptr().cast_mut().cast();
        r.u64s_0 = core::mem::size_of::<DsmDir>() as u64;
        r.try_call()?;
        if !made.is_null() {
            (&*made).store(1, Ordering::Relaxed);
        }
        Ok((r.p2.cast(), shortage))
    }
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
pub(crate) fn dsm_host_addin_lock(exclusive: bool) {
    let mut r = EntryInitLock::default();
    let mut eb = SiftErrBuf::default();
    r.i32s_0 = 0;
    r.b0 = exclusive;
    let _ = unsafe { r.call(&mut eb) };
}
pub(crate) fn dsm_host_addin_unlock() {
    let mut r = EntryInitLock::default();
    let mut eb = SiftErrBuf::default();
    r.i32s_0 = 1;
    let _ = unsafe { r.call(&mut eb) };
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
pub(crate) unsafe fn dsm_host_map_entry(
    e: &mut DsmDirEnt,
) -> Result<*mut DsmSegment, sift_host::SiftError> {
    let handle = e.handle;
    let existing = unsafe { dsm_find_mapping(handle) };
    if !existing.is_null() {
        return Ok(existing);
    }
    let mut r = EntrySegmentOpen::default();
    r.b0 = true;
    r.i32s_0 = 0;
    r.u32s_0 = handle;
    r.p0 = e.name.as_ptr().cast_mut().cast();
    if let Err(err) = unsafe { r.try_call() } {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return Err(err);
    }
    let mut pin = EntrySegmentPin {
        b0: true,
        p4: r.p4.cast(),
        users: &raw mut e.users,
        ..Default::default()
    };
    if let Err(err) = unsafe { pin.try_call() } {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return Err(err);
    }
    Ok(pin.p4)
}

pub(crate) unsafe fn dsm_host_create_entry(
    e: &mut DsmDirEnt,
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    why_out: *mut c_char,
    why_cap: usize,
) -> Result<(*mut DsmSegment, bool), sift_host::SiftError> {
    let mut shortage = false;
    let seg = unsafe { create_seg_raw(name, size, why_out, why_cap, &mut shortage)? };
    if seg.is_null() {
        return Ok((ptr::null_mut(), shortage));
    }
    let mut r = EntrySegmentPin::default();
    r.b0 = true;
    r.b1 = true;
    r.init = Some(init);
    r.users = &raw mut e.users;
    r.p4 = seg;
    if let Err(err) = unsafe { r.try_call() } {
        unsafe { dsm_detach(seg) };
        return Err(err);
    }
    Ok((seg, shortage))
}
pub(crate) unsafe fn dsm_host_reap_warm(
    d: &mut DsmDir,
    indices: &[usize],
) -> Result<(), sift_host::SiftError> {
    let mut areas = [ptr::null_mut::<sift_abi::PgDsaArea>(); DSM_DIR_ENTRIES];
    let mut res: Result<(), sift_host::SiftError> = Ok(());
    for (i, &idx) in indices.iter().enumerate() {
        let e = &mut d.ent[idx];
        if e.users.load(Ordering::Relaxed) == DSM_DIR_WARM_DSA {
            let mut r = EntryAreaAttach::default();
            r.u32s_0 = e.handle;
            match unsafe { r.try_call() } {
                Ok(()) => areas[i] = r.p0,
                Err(err) => {
                    res = Err(err);
                    break;
                }
            }
        }
    }
    if res.is_ok() {
        for (i, &idx) in indices.iter().enumerate() {
            let e = &mut d.ent[idx];
            if !areas[i].is_null() {
                let mut r = EntryAreaUnpin::default();
                r.p0 = areas[i];
                if let Err(err) = unsafe { r.try_call() } {
                    res = Err(err);
                    break;
                }
            }
            unsafe { dsm_unpin_segment(e.handle) };
            e.handle = DSM_HANDLE_INVALID;
            e.users.store(0, Ordering::Relaxed);
        }
    }
    for &area in &areas[..indices.len()] {
        if !area.is_null() {
            unsafe { sift_shm_host_dsa_detach(area) };
        }
    }
    let _ = PG_CACHE_LINE_SIZE;
    res
}
pub(crate) fn dsm_host_dyn_table() -> *mut DsmDynBytes {
    dsm_host_addin_lock(true);
    let mut found = false;
    let sz = core::mem::size_of::<DsmDynBytes>() * DSM_DYN_MAX;
    let ptr_res = shmem_try_locked(c"pg_sift_dsm_dyn_bytes", sz, &mut found);
    let dyn_p = match ptr_res {
        Ok(p) if !p.is_null() => {
            if !found {
                unsafe { sift_pg_base::zero::zero_slice(p.cast::<u8>(), sz) };
            }
            p.cast::<DsmDynBytes>()
        }
        _ => ptr::null_mut(),
    };
    dsm_host_addin_unlock();
    dyn_p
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
            let existing = CStr::from_ptr(slot.name.as_ptr()).to_bytes();
            if slot.n == 0 || existing == nm {
                copy_c_msg(slot.name.as_mut_ptr(), slot.name.len(), nm);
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
pub(crate) unsafe fn dsm_host_log_shortage(
    name: *const c_char,
    what: *const c_char,
    guc: *const c_char,
    msg: *const c_char,
    hint: *const c_char,
) {
    let mut reason: [c_char; 200] = [0; 200];
    copy_c_msg(reason.as_mut_ptr(), reason.len(), unsafe {
        sift_pg_base::cstr::cstr_bytes(msg)
    });
    if !unsafe { sift_shm_first(name, reason.as_ptr()) } {
        return;
    }
    let w = unsafe { sift_pg_base::cstr::cstr_lossy(what) };
    let rs = unsafe { CStr::from_ptr(reason.as_ptr()) }.to_string_lossy();
    let m = std::ffi::CString::new(format!(
        "sift: {w} are not shared with other backends: {rs}"
    ))
    .unwrap_or_default();
    let h = if !hint.is_null() {
        std::ffi::CString::new(unsafe { CStr::from_ptr(hint) }.to_bytes()).unwrap_or_default()
    } else if !guc.is_null() {
        let g = unsafe { CStr::from_ptr(guc) }.to_string_lossy();
        std::ffi::CString::new(format!(
            "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm), or set {g} to 0."
        ))
        .unwrap_or_default()
    } else {
        std::ffi::CString::new(
            "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).",
        )
        .unwrap_or_default()
    };
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { crate::crt::entry::core_ereport_err(PG_LOG, 0, &m, Some(&h), None, &mut eb) };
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
        let m = std::ffi::CString::new(format!("sift: test: the table of {what} fails"))
            .unwrap_or_default();
        unsafe { core_ereport(PG_ERROR, ACT_INSUFFICIENT_RESOURCES, &m, None, None) };
    }
    let p = unsafe { crate::csys::dsmreg_entry::sift_dsm_try(r.name, r.size, r.init) };
    r.result = p;
    if p.is_null() {
        let why =
            unsafe { sift_pg_base::cstr::cstr_lossy(crate::csys::shm_dsmreg::sift_dsm_why()) };
        let hp = crate::csys::shm_dsmreg::sift_rs_dsm_why_hint();
        let m = std::ffi::CString::new(format!("sift: {why}")).unwrap_or_default();
        let h = if !hp.is_null() {
            Some(unsafe { CStr::from_ptr(hp) })
        } else {
            None
        };
        unsafe { core_ereport(PG_ERROR, ERRCODE_CONFIG_LIMIT_EXCEEDED, &m, h, None) };
    }
}

pub(crate) unsafe fn dsm_host_run_attach_subxact(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    what: *const c_char,
    test_fail: bool,
    _first_size: bool,
    msg_out: *mut c_char,
    msg_cap: usize,
    hint_out: *mut c_char,
    hint_cap: usize,
) -> Result<(*mut c_void, bool), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if msg_cap > 0 {
            *msg_out = 0;
        }
        if hint_cap > 0 {
            *hint_out = 0;
        }

        let mut ctx = AttachContext {
            name,
            size,
            init,
            what,
            test_fail,
            result: ptr::null_mut(),
        };
        let mut r = EntrySubtransaction::default();
        r.p3 = msg_out.cast();
        r.p4 = hint_out.cast();
        r.p6 = (dsm_attach_subxact_cb as *const ()).cast_mut().cast();
        r.p7 = (&raw mut ctx).cast();
        r.u64s_1 = msg_cap as u64;
        r.u64s_2 = hint_cap as u64;
        r.try_call()?;
        let ptr = if r.b2 { ptr::null_mut() } else { ctx.result };
        Ok((ptr, r.b2))
    }
}
pub(crate) fn dsm_host_is_bgworker() -> bool {
    // PostgreSQL `B_BG_WORKER` (enum BackendType: B_BG_WORKER == 5 in PG 17/18/19).
    unsafe { MyBackendType == 5 }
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
pub(crate) unsafe fn dsm_host_raise_invariant(
    msg: *const c_char,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut r = EntryInitLock::default();
    r.i32s_0 = 2;
    r.p0 = msg.cast_mut().cast();
    r.p1 = name.cast_mut().cast();
    unsafe { r.try_call() }
}
/* ---- Direct C-ABI exports moved from shm_dsmreg_pg.c ---- */
pub unsafe extern "C" fn sift_dsm_code_id() -> *const c_char {
    unsafe { dsm_host_code_id() }
}
pub unsafe fn core_tranche_new(name: *const c_char) -> c_int {
    let mut r = EntryInitLock::default();
    r.i32s_0 = 3;
    r.p0 = name.cast_mut().cast();
    unsafe { pg_global::call(|err| r.call(err)) };
    r.i32s_1
}
pub unsafe fn core_tranche_register(tranche: c_int, name: *const c_char) {
    let mut r = EntryInitLock::default();
    r.i32s_0 = 4;
    r.i32s_1 = tranche;
    r.p0 = name.cast_mut().cast();
    unsafe { pg_global::call(|err| r.call(err)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tranche_shared(name: *const c_char) -> c_int {
    let nbytes = unsafe { sift_pg_base::cstr::cstr_bytes(name) };
    let key = format!("sift_tranche:{}", String::from_utf8_lossy(nbytes));
    if key.len() + 1 > 48 {
        let mut r = EntryInitLock::default();
        r.i32s_0 = 2;
        r.p0 = c"sift: shared tranche name is too long"
            .as_ptr()
            .cast_mut()
            .cast();
        r.p1 = name.cast_mut().cast();
        unsafe { pg_global::call(|err| r.call(err)) };
    }
    let key_c = std::ffi::CString::new(key).unwrap_or_default();
    unsafe {
        dsm_host_addin_lock(true);
        let mut r = EntrySharedStruct::default();
        r.p0 = key_c.as_ptr().cast_mut().cast();
        r.u64s_0 = core::mem::size_of::<c_int>() as u64;
        pg_global::call(|err| r.call(err));
        let slot = r.p2.cast::<c_int>();
        if !r.b2 {
            *slot = core_tranche_new(name);
        }
        let tr = *slot;
        dsm_host_addin_unlock();
        core_tranche_register(tr, name);
        tr
    }
}
