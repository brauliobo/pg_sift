use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_pg_agg_abi::sys::crt_entry::EntryAreaAttach;
use sift_pg_agg_abi::sys::crt_entry::EntryAreaUnpin;
use sift_pg_agg_abi::sys::crt_entry::EntryInitLock;
use sift_pg_agg_abi::sys::crt_entry::EntryNamedSegment;
use sift_pg_agg_abi::sys::crt_entry::EntryOwnerState;
use sift_pg_agg_abi::sys::crt_entry::EntrySegmentOpen;
use sift_pg_agg_abi::sys::crt_entry::EntrySegmentPin;
use sift_pg_agg_abi::sys::crt_entry::EntrySharedStruct;
use sift_pg_agg_abi::sys::crt_entry::EntrySubtransaction;
#[cfg(feature = "testing")]
use sift_pg_agg_abi::sys::crt_entry::EntryVisibilityGate;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::pg_sys::dsm_find_mapping;
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_DSA, DSM_DYN_MAX, DSM_HANDLE_INVALID, DsmDir, DsmDirEnt,
    DsmDynBytes,
};

use crate::crt::entry::ACT_INSUFFICIENT_RESOURCES;
use crate::crt::entry::ERRCODE_CONFIG_LIMIT_EXCEEDED;
use crate::crt::entry::ERRCODE_DISK_FULL_CODE;
use crate::crt::entry::ERRCODE_OUT_OF_MEM;
use crate::crt::entry::PG_ERROR;
use crate::crt::entry::PG_LOG;
use crate::crt::entry::core_clear_saved_err;
use crate::crt::entry::core_ereport;
use crate::crt::entry::core_limits;
use crate::crt::entry::sift_vis_page_cache;
use crate::csys::shm_dsmreg::SiftDsmInitFn;
use crate::csys::vis::{CSiftVis, SiftTidTestFn, SiftVisNextFn};
use crate::pg::externs::MyBackendType;

use crate::abi::consts::PG_CACHE_LINE_SIZE;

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
    pub(crate) fn sift_vis_host_nblocks(
        heap: *mut HostRel,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_vm_nblocks(
        heap: *mut HostRel,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_read_vm_buf(
        heap: *mut HostRel,
        mapblk: u32,
        out_buf: *mut i32,
        out_contents: *mut *const u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "BufferGetBlockNumber"]
    pub(crate) fn sift_vis_host_buf_block_num(buf: i32) -> u32;
    pub(crate) fn sift_vis_host_buf_contents(buf: i32) -> *const u8;
    pub(crate) fn sift_vis_host_begin(
        heap: *mut HostRel,
        snapshot: *mut HostSnap,
        out_use_vm: *mut bool,
        out_mcxt: *mut *mut HostMemCtx,
        out_fetch: *mut *mut c_void,
        out_heap_nblocks: *mut u32,
        out_vm_nblocks: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_dir_check(
        index: *mut HostRel,
        dirbuf_inout: *mut i32,
        dir_version: u32,
        out_moved: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_stream_begin(
        v: *mut CSiftVis,
        out_stream: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_stream_next_buf(
        stream: *mut c_void,
        out_buf: *mut i32,
        out_seq: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_table_filter_page(
        fetch: *mut c_void,
        snapshot: *mut HostSnap,
        blk: u32,
        offmask: *mut u64,
        out_left: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_heap_filter_page(
        v: *mut CSiftVis,
        blk: u32,
        buf_in: i32,
        full_scan: bool,
        out_vis_words: *mut u64,
        offmask: *mut u64,
        out_left: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_tid_test(
        blk: u32,
        off: u16,
        test: SiftTidTestFn,
        arg: *mut c_void,
        out_vis: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_fetch_tuple(
        fetch: *mut c_void,
        tid: *mut c_void,
        snapshot: *mut HostSnap,
        slot: *mut sift_abi::HostSlot,
        out_ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_call_next(
        next: SiftVisNextFn,
        arg: *mut c_void,
        out_blk: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_vis_host_fetch_reset(fetch: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_vis_host_fetch_end(fetch: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
}

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
    #[cfg(feature = "testing")]
    static sift_dsm_test_build: [c_char; 16];
    #[cfg(feature = "testing")]
    static mut sift_dsm_deferred: [CSiftDsmDeferred; 8];

    fn dsm_segment_address(seg: *mut c_void) -> *mut c_void;
    fn dsm_segment_handle(seg: *mut c_void) -> u32;
    fn dsm_detach(seg: *mut c_void);
    fn dsm_unpin_segment(handle: u32);
}
use crate::pg::externs::sift_shm_first;

use crate::f1::root::am::sift_col_writing;

/* ---- Visibility host helpers (replaces src/host_pg/core_vis_pg.c) ---- */

pub(crate) fn vis_host_release_buf(buf: i32) {
    unsafe { ReleaseBuffer(buf) };
}

pub(crate) unsafe fn vis_host_fetch_reset(fetch: *mut c_void) {
    unsafe { pg_global::call(|eb| sift_vis_host_fetch_reset(fetch, eb)) };
}

pub(crate) unsafe fn vis_host_fetch_end(fetch: *mut c_void) {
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

pub(crate) unsafe fn vis_host_own_cache(
    mcxt: *mut HostMemCtx,
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    let _ = unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::sift_externs::sift_rs_own(mcxt, ptr_val, drop_fn)
    };
    SiftStatus::Ok
}

pub(crate) unsafe fn vis_host_stream_end(stream: *mut c_void) {
    unsafe { read_stream_end(stream) };
}

/* ---- DSM registry host helpers (replaces src/host_pg/shm_dsmreg_pg.c) ---- */

fn copy_c_msg(dst: *mut c_char, cap: usize, src: &[u8]) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let n = src.len().min(cap - 1);
    unsafe {
        if n > 0 {
            ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), n);
        }
        *dst.add(n) = 0;
    }
}

fn shmem_try_locked(
    name: &'static CStr,
    size: usize,
    found: &mut bool,
) -> Result<*mut c_void, SiftStatus> {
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
    Err(st)
}

unsafe fn create_seg_raw(
    name: *const c_char,
    size: usize,
    why_out: *mut c_char,
    why_cap: usize,
    shortage_out: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    *shortage_out = false;
    let mut own = EntryOwnerState::default();
    own.i32s_0 = 0;
    let st = unsafe { own.call(err) };
    st.into_result()?;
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
        let _ = unsafe { rel.call(err) };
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
    // SAFETY: caller guarantees `err` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(err, eb) };
    Err(st)
}

pub(crate) unsafe fn dsm_host_dir_segment(
    out_dir: &mut *mut DsmDir,
    why_out: *mut c_char,
    why_cap: usize,
    shortage_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_dir = ptr::null_mut();
        *shortage_out = false;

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
                    (*p.cast::<AtomicU32>()).store(0, Ordering::Relaxed);
                }
                c.set((true, p.cast()));
            } else {
                c.set((true, ptr::null_mut()));
            }
            dsm_host_addin_unlock();
            res.map(|p| p.cast::<AtomicU32>())
        });
        let made = match made {
            Ok(m) => m,
            Err(st) => return st,
        };
        if made.is_null() || (*made).load(Ordering::Relaxed) == 0 {
            match create_seg_raw(
                c"pg_sift_dsm_dir".as_ptr(),
                core::mem::size_of::<DsmDir>(),
                why_out,
                why_cap,
                &mut *(shortage_out),
                err,
            ) {
                Ok(p) if p.is_null() => return SiftStatus::Ok,
                Ok(p) => dsm_detach(p),
                Err(st) => return st,
            }
        }
        let mut r = EntryNamedSegment::default();
        r.p0 = c"pg_sift_dsm_dir".as_ptr().cast_mut().cast();
        r.u64s_0 = core::mem::size_of::<DsmDir>() as u64;
        let st = r.call(err);
        if st == SiftStatus::Ok {
            *out_dir = r.p2.cast();
            if !made.is_null() {
                (*made).store(1, Ordering::Relaxed);
            }
        }
        st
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

pub(crate) fn dsm_host_find_mapping(handle: u32) -> *mut c_void {
    unsafe { dsm_find_mapping(handle) }
}

pub(crate) unsafe fn dsm_host_seg_addr(seg: *mut c_void) -> *mut c_void {
    unsafe { dsm_segment_address(seg) }
}

pub(crate) unsafe fn dsm_host_seg_handle(seg: *mut c_void) -> u32 {
    unsafe { dsm_segment_handle(seg) }
}

pub(crate) unsafe fn dsm_host_detach(seg: *mut c_void) {
    unsafe { dsm_detach(seg) };
}

pub(crate) fn dsm_host_unpin_segment(handle: u32) {
    unsafe { dsm_unpin_segment(handle) };
}

pub(crate) unsafe fn dsm_host_map_entry(
    e: *mut DsmDirEnt,
    out_seg: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *out_seg = ptr::null_mut();
    let handle = unsafe { (*e).handle };
    let existing = unsafe { dsm_find_mapping(handle) };
    if !existing.is_null() {
        *out_seg = existing;
        return SiftStatus::Ok;
    }
    let mut r = EntrySegmentOpen::default();
    r.b0 = true;
    r.i32s_0 = 0;
    r.u32s_0 = handle;
    r.p0 = unsafe { (*e).name.as_ptr().cast_mut().cast() };
    let st = unsafe { r.call(err) };
    if st != SiftStatus::Ok {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return st;
    }
    let mut r = pg_leaf!(EntrySegmentPin; b0: true, p4: r.p4, p2: unsafe { (&raw mut (*e).users) });
    let st2 = unsafe { r.call(err) };
    if st2 != SiftStatus::Ok {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return st2;
    }
    *out_seg = r.p4;
    SiftStatus::Ok
}

pub(crate) struct DsmHostCreateEntryArgs<'a0, 'a1, 'a2> {
    pub(crate) e: *mut DsmDirEnt,
    pub(crate) name: *const c_char,
    pub(crate) size: usize,
    pub(crate) init: SiftDsmInitFn,
    pub(crate) out_seg: &'a0 mut *mut c_void,
    pub(crate) why_out: *mut c_char,
    pub(crate) why_cap: usize,
    pub(crate) shortage_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn dsm_host_create_entry(
    DsmHostCreateEntryArgs {
        e,
        name,
        size,
        init,
        out_seg,
        why_out,
        why_cap,
        shortage_out,
        err,
    }: DsmHostCreateEntryArgs<'_, '_, '_>,
) -> SiftStatus {
    *out_seg = ptr::null_mut();
    *shortage_out = false;

    let seg =
        match unsafe { create_seg_raw(name, size, why_out, why_cap, &mut *(shortage_out), err) } {
            Ok(s) if s.is_null() => return SiftStatus::Ok,
            Ok(s) => s,
            Err(st) => return st,
        };
    let mut r = EntrySegmentPin::default();
    r.b0 = true;
    r.b1 = true;
    r.p1 = (init as *const ()).cast_mut().cast();
    r.p2 = unsafe { (&raw mut (*e).users).cast() };
    r.p4 = seg;
    let st = unsafe { r.call(err) };
    if st != SiftStatus::Ok {
        unsafe { dsm_detach(seg) };
        return st;
    }
    *out_seg = seg;
    SiftStatus::Ok
}

pub(crate) unsafe fn dsm_host_reap_warm(
    d: *mut DsmDir,
    indices: *const usize,
    n: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut areas = [ptr::null_mut::<c_void>(); DSM_DIR_ENTRIES];
    let mut st = SiftStatus::Ok;
    for (i, &idx) in unsafe { sift_pg_base::guard::opt_slice(indices, n) }
        .iter()
        .enumerate()
    {
        let e = unsafe { &mut (*d).ent[idx] };
        if e.users.load(Ordering::Relaxed) == DSM_DIR_WARM_DSA {
            let mut r = EntryAreaAttach::default();
            r.u32s_0 = e.handle;
            st = unsafe { r.call(err) };
            if st != SiftStatus::Ok {
                break;
            }
            areas[i] = r.p0;
        }
    }
    if st == SiftStatus::Ok {
        for (i, &idx) in unsafe { sift_pg_base::guard::opt_slice(indices, n) }
            .iter()
            .enumerate()
        {
            let e = unsafe { &mut (*d).ent[idx] };
            if !areas[i].is_null() {
                let mut r = EntryAreaUnpin::default();
                r.p0 = areas[i];
                st = unsafe { r.call(err) };
                if st != SiftStatus::Ok {
                    break;
                }
            }
            unsafe { dsm_unpin_segment(e.handle) };
            e.handle = DSM_HANDLE_INVALID;
            e.users.store(0, Ordering::Relaxed);
        }
    }
    for area in &areas[..n] {
        if !area.is_null() {
            unsafe { sift_shm_host_dsa_detach((*area).cast()) };
        }
    }
    let _ = PG_CACHE_LINE_SIZE;
    st
}

pub(crate) fn dsm_host_dyn_table() -> *mut DsmDynBytes {
    dsm_host_addin_lock(true);
    let mut found = false;
    let sz = core::mem::size_of::<DsmDynBytes>() * DSM_DYN_MAX;
    let ptr_res = shmem_try_locked(c"pg_sift_dsm_dyn_bytes", sz, &mut found);
    let dyn_p = match ptr_res {
        Ok(p) if !p.is_null() => {
            if !found {
                unsafe { ptr::write_bytes(p.cast::<u8>(), 0, sz) };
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
        let nm = CStr::from_ptr(name).to_bytes();
        let base = (&raw mut sift_dsm_deferred).cast::<CSiftDsmDeferred>();
        for i in 0..8 {
            let slot = base.add(i);
            let existing = CStr::from_ptr((*slot).name.as_ptr()).to_bytes();
            if (*slot).n == 0 || existing == nm {
                copy_c_msg((*slot).name.as_mut_ptr(), (*slot).name.len(), nm);
                (*slot).n += 1;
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
        CStr::from_ptr(msg).to_bytes()
    });
    if !unsafe { sift_shm_first(name, reason.as_ptr()) } {
        return;
    }
    let w = unsafe { CStr::from_ptr(what) }.to_string_lossy();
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
        let what = unsafe { CStr::from_ptr(r.what) }.to_string_lossy();
        let m = std::ffi::CString::new(format!("sift: test: the table of {what} fails"))
            .unwrap_or_default();
        unsafe { core_ereport(PG_ERROR, ACT_INSUFFICIENT_RESOURCES, &m, None, None) };
    }
    let p = unsafe { crate::csys::dsmreg_entry::sift_dsm_try(r.name, r.size, r.init) };
    r.result = p;
    if p.is_null() {
        let why =
            unsafe { CStr::from_ptr(crate::csys::shm_dsmreg::sift_dsm_why()) }.to_string_lossy();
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

pub(crate) struct DsmHostRunAttachSubxactArgs<'a0, 'a1, 'a2> {
    pub(crate) name: *const c_char,
    pub(crate) size: usize,
    pub(crate) init: SiftDsmInitFn,
    pub(crate) what: *const c_char,
    pub(crate) test_fail: bool,
    pub(crate) _first_size: bool,
    pub(crate) out_ptr: &'a0 mut *mut c_void,
    pub(crate) failed_out: &'a1 mut bool,
    pub(crate) msg_out: *mut c_char,
    pub(crate) msg_cap: usize,
    pub(crate) hint_out: *mut c_char,
    pub(crate) hint_cap: usize,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn dsm_host_run_attach_subxact(
    DsmHostRunAttachSubxactArgs {
        name,
        size,
        init,
        what,
        test_fail,
        _first_size,
        out_ptr,
        failed_out,
        msg_out,
        msg_cap,
        hint_out,
        hint_cap,
        err,
    }: DsmHostRunAttachSubxactArgs<'_, '_, '_>,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_ptr = ptr::null_mut();
        *failed_out = false;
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
        let st = r.call(err);
        if st == SiftStatus::Ok {
            *failed_out = r.b2;
            if !r.b2 {
                *out_ptr = ctx.result;
            }
        }
        st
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = EntryInitLock::default();
    r.i32s_0 = 2;
    r.p0 = msg.cast_mut().cast();
    r.p1 = name.cast_mut().cast();
    unsafe { r.call(err) }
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
    let nbytes = unsafe { CStr::from_ptr(name).to_bytes() };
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
