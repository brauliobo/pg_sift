//! Thin Rust host adapters for visibility (`r3_csys_ffi::vis`) and DSM registry
//! (`r3_csys_ffi::shm_dsmreg`), routing throwing PG C-API calls through
//! `sift_pg_core_op` in `src/host_pg/core_entry_pg.c`.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_DSA, DSM_DYN_MAX, DSM_HANDLE_INVALID, DsmDir, DsmDirEnt,
    DsmDynBytes,
};

use super::core_entry_pg_ops::{
    ERRCODE_CONFIG_LIMIT_EXCEEDED, ERRCODE_DISK_FULL_CODE, ERRCODE_INSUFFICIENT_RES,
    ERRCODE_OUT_OF_MEM, PG_ERROR, PG_LOG, SiftCorePgReq, core_clear_saved_err, core_ereport,
    core_limits, core_op, core_op_err,
};
use crate::r3_csys_ffi::shm_dsmreg::SiftDsmInitFn;
use crate::r3_csys_ffi::vis::{CSiftVis, SiftTidTestFn, SiftVisNextFn};

use sift_abi::ffi::CItemPointerData;

const PG_CACHE_LINE_SIZE: usize = 128;

#[repr(C)]
#[cfg(feature = "testing")]
struct CSiftDsmDeferred {
    name: [c_char; 48],
    n: i64,
}

thread_local! {
    static DIR_MADE: Cell<(bool, *mut AtomicU32)> = const { Cell::new((false, ptr::null_mut())) };
}

use crate::r3_core_ffi::crt::shm_host::sift_shm_host_dsa_detach;

unsafe extern "C" {
    static sift_vis_page_cache: bool;
    static MyBackendType: i32;
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
    #[cfg(feature = "testing")]
    static sift_dsm_test_build: [c_char; 16];
    #[cfg(feature = "testing")]
    static mut sift_dsm_deferred: [CSiftDsmDeferred; 8];

    fn ReleaseBuffer(buf: i32);
    fn read_stream_end(stream: *mut c_void);
    fn sift_rs_own(
        cx: *mut c_void,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    fn dsm_find_mapping(handle: u32) -> *mut c_void;
    fn dsm_segment_address(seg: *mut c_void) -> *mut c_void;
    fn dsm_segment_handle(seg: *mut c_void) -> u32;
    fn dsm_detach(seg: *mut c_void);
    fn dsm_unpin_segment(handle: u32);
    fn IsTransactionState() -> bool;
    fn IsInParallelMode() -> bool;
    fn sift_col_writing() -> bool;
    fn sift_shm_first(name: *const c_char, reason: *const c_char) -> bool;
    fn sift_library_build() -> *const c_char;
}

/* ---- Visibility host helpers (replaces src/host_pg/core_vis_pg.c) ---- */

pub(crate) unsafe fn vis_host_relid(heap: *mut c_void) -> u32 {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 0;
    r.p[0] = heap;
    let _ = unsafe { core_op_err(50, &mut r, &mut eb) };
    r.u32s[0]
}

pub(crate) unsafe fn vis_host_nblocks(
    heap: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 1;
    r.p[0] = heap;
    let st = unsafe { core_op_err(50, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u32s[0] };
    }
    st
}

pub(crate) unsafe fn vis_host_vm_nblocks(
    heap: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 2;
    r.p[0] = heap;
    let st = unsafe { core_op_err(50, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u32s[0] };
    }
    st
}

pub(crate) unsafe fn vis_host_read_vm_buf(
    heap: *mut c_void,
    mapblk: u32,
    out_buf: *mut i32,
    out_contents: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = 0;
        *out_contents = ptr::null();
    }
    let mut r = SiftCorePgReq::default();
    r.b[0] = true;
    r.p[0] = heap;
    r.u32s[0] = mapblk;
    let st = unsafe { core_op_err(51, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_buf = r.i32s[0];
            *out_contents = r.p[1].cast();
        }
    }
    st
}

pub(crate) unsafe fn vis_host_release_buf(buf: i32) {
    unsafe { ReleaseBuffer(buf) };
}

pub(crate) unsafe fn vis_host_buf_block_num(buf: i32) -> u32 {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 3;
    r.i32s[1] = buf;
    let _ = unsafe { core_op_err(50, &mut r, &mut eb) };
    r.u32s[0]
}

pub(crate) unsafe fn vis_host_buf_contents(buf: i32) -> *const u8 {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.b[0] = false;
    r.i32s[0] = buf;
    let _ = unsafe { core_op_err(51, &mut r, &mut eb) };
    r.p[1].cast()
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vis_host_begin(
    heap: *mut c_void,
    snapshot: *mut c_void,
    out_use_vm: *mut bool,
    out_mcxt: *mut *mut c_void,
    out_fetch: *mut *mut c_void,
    out_heap_nblocks: *mut u32,
    out_vm_nblocks: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = heap;
    r.p[1] = snapshot;
    let st = unsafe { core_op_err(53, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_use_vm = r.b[0];
            *out_mcxt = r.p[2];
            *out_fetch = r.p[3];
            *out_heap_nblocks = r.u32s[0];
            *out_vm_nblocks = r.u32s[1];
        }
    }
    st
}

pub(crate) unsafe fn vis_host_fetch_reset(fetch: *mut c_void) {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 1;
    r.p[0] = fetch;
    unsafe { core_op(61, &mut r) };
}

pub(crate) unsafe fn vis_host_fetch_end(fetch: *mut c_void) {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 2;
    r.p[0] = fetch;
    unsafe { core_op(61, &mut r) };
}

pub(crate) unsafe fn vis_host_dir_check(
    index: *mut c_void,
    dirbuf_inout: *mut i32,
    dir_version: u32,
    out_moved: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = index;
    r.i32s[0] = unsafe { *dirbuf_inout };
    r.u32s[0] = dir_version;
    let st = unsafe { core_op_err(54, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *dirbuf_inout = r.i32s[0];
            *out_moved = r.b[0];
        }
    }
    st
}

pub(crate) unsafe fn vis_host_test_pause(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        let mut r = SiftCorePgReq::default();
        unsafe { core_op_err(55, &mut r, err) }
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
    mcxt: *mut c_void,
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = unsafe { sift_rs_own(mcxt, ptr_val, drop_fn) };
    SiftStatus::Ok
}

pub(crate) unsafe fn vis_host_stream_begin(
    v: *mut CSiftVis,
    out_stream: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = v.cast();
    let st = unsafe { core_op_err(56, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_stream = r.p[1] };
    }
    st
}

pub(crate) unsafe fn vis_host_stream_next_buf(
    stream: *mut c_void,
    out_buf: *mut i32,
    out_seq: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = 0;
        *out_seq = 0;
    }
    let mut r = SiftCorePgReq::default();
    r.p[0] = stream;
    let st = unsafe { core_op_err(57, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_buf = r.i32s[0];
            *out_seq = r.u64s[0];
        }
    }
    st
}

pub(crate) unsafe fn vis_host_stream_end(stream: *mut c_void) {
    unsafe { read_stream_end(stream) };
}

pub(crate) unsafe fn vis_host_table_filter_page(
    fetch: *mut c_void,
    snapshot: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = fetch;
    r.p[1] = snapshot;
    r.p[2] = offmask.cast();
    r.u32s[0] = blk;
    let st = unsafe { core_op_err(58, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_left = r.i32s[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vis_host_heap_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    buf_in: i32,
    full_scan: bool,
    out_vis_words: *mut u64,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_left = 0 };
    let mut r = SiftCorePgReq::default();
    r.p[0] = v.cast();
    r.p[1] = out_vis_words.cast();
    r.p[2] = offmask.cast();
    r.u32s[0] = blk;
    r.i32s[0] = buf_in;
    r.b[0] = full_scan;
    let st = unsafe { core_op_err(59, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_left = r.i32s[1] };
    }
    st
}

pub(crate) unsafe fn vis_host_tid_test(
    blk: u32,
    off: u16,
    test: SiftTidTestFn,
    arg: *mut c_void,
    out_vis: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tid = CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: (blk & 0xffff) as u16,
        ip_posid: off,
    };
    let mut r = SiftCorePgReq::default();
    r.p[0] = (test as *const ()).cast_mut().cast();
    r.p[1] = arg;
    r.p[2] = (&raw mut tid).cast();
    let st = unsafe { core_op_err(60, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_vis = r.b[0] };
    }
    st
}

pub(crate) unsafe fn vis_host_fetch_tuple(
    fetch: *mut c_void,
    tid: *mut c_void,
    snapshot: *mut c_void,
    slot: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = fetch;
    r.p[1] = tid;
    r.p[2] = snapshot;
    r.p[3] = slot;
    let st = unsafe { core_op_err(61, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ok = r.b[0] };
    }
    st
}

pub(crate) unsafe fn vis_host_call_next(
    next: SiftVisNextFn,
    arg: *mut c_void,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.p[0] = (next as *const ()).cast_mut().cast();
    r.p[1] = arg;
    let st = unsafe { core_op_err(62, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = r.u32s[0] };
    }
    st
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

unsafe fn shmem_try_locked(
    name: &'static CStr,
    size: usize,
    found: &mut bool,
) -> Result<*mut c_void, SiftStatus> {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.p[0] = name.as_ptr().cast_mut().cast();
    r.u64s[0] = size as u64;
    let st = unsafe { core_op_err(90, &mut r, &mut eb) };
    if st == SiftStatus::Ok {
        *found = r.b[2];
        return Ok(r.p[2]);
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
    shortage_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { *shortage_out = false };
    let mut own = SiftCorePgReq::default();
    own.i32s[0] = 0;
    let st = unsafe { core_op_err(92, &mut own, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    #[cfg(feature = "testing")]
    if unsafe { crate::r3_csys_ffi::shm_dsmreg::sift_rs_dsm_test_fails(name) } {
        let mut rel = own;
        rel.i32s[0] = 1;
        rel.b[0] = true;
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { core_op_err(92, &mut rel, &mut eb2) };
        let msg = format!(
            "could not resize shared memory segment \"/PostgreSQL.0\" to {size} bytes: No space left on device (test)"
        );
        copy_c_msg(why_out, why_cap, msg.as_bytes());
        unsafe { *shortage_out = true };
        return Ok(ptr::null_mut());
    }
    let _ = name;
    let mut cr = SiftCorePgReq::default();
    cr.i32s[0] = 1;
    cr.u64s[0] = size as u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { core_op_err(94, &mut cr, &mut eb) };
    if st == SiftStatus::Ok {
        let mut rel = own;
        rel.i32s[0] = 1;
        rel.b[0] = false;
        let _ = unsafe { core_op_err(92, &mut rel, err) };
        return Ok(cr.p[4]);
    }
    let (sqlcode, _) = unsafe { core_clear_saved_err(false) };
    let mut rel = own;
    rel.i32s[0] = 1;
    rel.b[0] = true;
    let mut eb2 = SiftErrBuf::zeroed();
    let _ = unsafe { core_op_err(92, &mut rel, &mut eb2) };
    if (sqlcode & 0xfff) == ERRCODE_INSUFFICIENT_RES
        || sqlcode == ERRCODE_DISK_FULL_CODE
        || st == SiftStatus::ErrOom
    {
        let _ = unsafe { core_clear_saved_err(true) };
        let mlen = (eb.msg_len as usize).min(eb.msg.len());
        copy_c_msg(why_out, why_cap, &eb.msg[..mlen]);
        unsafe { *shortage_out = true };
        return Ok(ptr::null_mut());
    }
    if !err.is_null() {
        unsafe { *err = eb };
    }
    Err(st)
}

pub(crate) unsafe fn dsm_host_dir_segment(
    out_dir: *mut *mut DsmDir,
    why_out: *mut c_char,
    why_cap: usize,
    shortage_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_dir = ptr::null_mut();
        *shortage_out = false;
    }
    let made = DIR_MADE.with(|c| {
        let (tried, ptr_m) = c.get();
        if tried {
            return Ok(ptr_m);
        }
        unsafe { dsm_host_addin_lock(true) };
        let mut found = false;
        let res = unsafe { shmem_try_locked(c"pg_sift_dsm_dir_made", 4, &mut found) };
        if let Ok(p) = res {
            if !p.is_null() && !found {
                unsafe { (*p.cast::<AtomicU32>()).store(0, Ordering::Relaxed) };
            }
            c.set((true, p.cast()));
        } else {
            c.set((true, ptr::null_mut()));
        }
        unsafe { dsm_host_addin_unlock() };
        res.map(|p| p.cast::<AtomicU32>())
    });
    let made = match made {
        Ok(m) => m,
        Err(st) => return st,
    };
    if made.is_null() || unsafe { (*made).load(Ordering::Relaxed) == 0 } {
        match unsafe {
            create_seg_raw(
                c"pg_sift_dsm_dir".as_ptr(),
                core::mem::size_of::<DsmDir>(),
                why_out,
                why_cap,
                shortage_out,
                err,
            )
        } {
            Ok(p) if p.is_null() => return SiftStatus::Ok,
            Ok(p) => unsafe { dsm_detach(p) },
            Err(st) => return st,
        }
    }
    let mut r = SiftCorePgReq::default();
    r.p[0] = c"pg_sift_dsm_dir".as_ptr().cast_mut().cast();
    r.u64s[0] = core::mem::size_of::<DsmDir>() as u64;
    let st = unsafe { core_op_err(91, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_dir = r.p[2].cast() };
        if !made.is_null() {
            unsafe { (*made).store(1, Ordering::Relaxed) };
        }
    }
    st
}

pub(crate) unsafe fn dsm_host_code_id() -> *const c_char {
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

pub(crate) unsafe fn dsm_host_addin_lock(exclusive: bool) {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 0;
    r.b[0] = exclusive;
    let _ = unsafe { core_op_err(99, &mut r, &mut eb) };
}

pub(crate) unsafe fn dsm_host_addin_unlock() {
    let mut r = SiftCorePgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 1;
    let _ = unsafe { core_op_err(99, &mut r, &mut eb) };
}

pub(crate) unsafe fn dsm_host_find_mapping(handle: u32) -> *mut c_void {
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

pub(crate) unsafe fn dsm_host_unpin_segment(handle: u32) {
    unsafe { dsm_unpin_segment(handle) };
}

pub(crate) unsafe fn dsm_host_map_entry(
    e: *mut DsmDirEnt,
    out_seg: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_seg = ptr::null_mut() };
    let handle = unsafe { (*e).handle };
    let existing = unsafe { dsm_find_mapping(handle) };
    if !existing.is_null() {
        unsafe { *out_seg = existing };
        return SiftStatus::Ok;
    }
    let mut r = SiftCorePgReq::default();
    r.b[0] = true;
    r.i32s[0] = 0;
    r.u32s[0] = handle;
    r.p[0] = unsafe { (*e).name.as_ptr().cast_mut().cast() };
    let st = unsafe { core_op_err(94, &mut r, err) };
    if st != SiftStatus::Ok {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return st;
    }
    r.p[1] = ptr::null_mut();
    r.p[2] = unsafe { (&raw mut (*e).users).cast() };
    r.b[1] = false;
    let st2 = unsafe { core_op_err(95, &mut r, err) };
    if st2 != SiftStatus::Ok {
        let partial = unsafe { dsm_find_mapping(handle) };
        if !partial.is_null() {
            unsafe { dsm_detach(partial) };
        }
        return st2;
    }
    unsafe { *out_seg = r.p[4] };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dsm_host_create_entry(
    e: *mut DsmDirEnt,
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    out_seg: *mut *mut c_void,
    why_out: *mut c_char,
    why_cap: usize,
    shortage_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_seg = ptr::null_mut();
        *shortage_out = false;
    }
    let seg = match unsafe { create_seg_raw(name, size, why_out, why_cap, shortage_out, err) } {
        Ok(s) if s.is_null() => return SiftStatus::Ok,
        Ok(s) => s,
        Err(st) => return st,
    };
    let mut r = SiftCorePgReq::default();
    r.b[0] = true;
    r.b[1] = true;
    r.p[1] = (init as *const ()).cast_mut().cast();
    r.p[2] = unsafe { (&raw mut (*e).users).cast() };
    r.p[4] = seg;
    let st = unsafe { core_op_err(95, &mut r, err) };
    if st != SiftStatus::Ok {
        unsafe { dsm_detach(seg) };
        return st;
    }
    unsafe { *out_seg = seg };
    SiftStatus::Ok
}

pub(crate) unsafe fn dsm_host_reap_warm(
    d: *mut DsmDir,
    indices: *const usize,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut areas = [ptr::null_mut::<c_void>(); DSM_DIR_ENTRIES];
    let mut st = SiftStatus::Ok;
    for i in 0..n {
        let idx = unsafe { *indices.add(i) };
        let e = unsafe { &mut (*d).ent[idx] };
        if e.users.load(Ordering::Relaxed) == DSM_DIR_WARM_DSA {
            let mut r = SiftCorePgReq::default();
            r.u32s[0] = e.handle;
            st = unsafe { core_op_err(96, &mut r, err) };
            if st != SiftStatus::Ok {
                break;
            }
            areas[i] = r.p[0];
        }
    }
    if st == SiftStatus::Ok {
        for i in 0..n {
            let idx = unsafe { *indices.add(i) };
            let e = unsafe { &mut (*d).ent[idx] };
            if !areas[i].is_null() {
                let mut r = SiftCorePgReq::default();
                r.p[0] = areas[i];
                st = unsafe { core_op_err(97, &mut r, err) };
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
            unsafe { sift_shm_host_dsa_detach(*area) };
        }
    }
    let _ = PG_CACHE_LINE_SIZE;
    st
}

pub(crate) unsafe fn dsm_host_dyn_table() -> *mut DsmDynBytes {
    unsafe { dsm_host_addin_lock(true) };
    let mut found = false;
    let sz = core::mem::size_of::<DsmDynBytes>() * DSM_DYN_MAX;
    let ptr_res = unsafe { shmem_try_locked(c"pg_sift_dsm_dyn_bytes", sz, &mut found) };
    let dyn_p = match ptr_res {
        Ok(p) if !p.is_null() => {
            if !found {
                unsafe { ptr::write_bytes(p.cast::<u8>(), 0, sz) };
            }
            p.cast::<DsmDynBytes>()
        }
        _ => ptr::null_mut(),
    };
    unsafe { dsm_host_addin_unlock() };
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
    let mut reason = [0 as c_char; 200];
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
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        super::core_entry_pg_ops::core_ereport_err(PG_LOG, 0, &m, Some(&h), None, &mut eb)
    };
}

unsafe extern "C" fn dsm_attach_subxact_cb(arg: *mut c_void) {
    let r = unsafe { &mut *arg.cast::<SiftCorePgReq>() };
    if r.b[0] {
        let what = unsafe { CStr::from_ptr(r.p[2].cast()) }.to_string_lossy();
        let m = std::ffi::CString::new(format!("sift: test: the table of {what} fails"))
            .unwrap_or_default();
        unsafe { core_ereport(PG_ERROR, ERRCODE_INSUFFICIENT_RES, &m, None, None) };
    }
    let init: SiftDsmInitFn = unsafe { *(&raw const r.p[1]).cast::<SiftDsmInitFn>() };
    let p = unsafe {
        crate::r3_csys_ffi::dsmreg_entry::sift_dsm_try(r.p[0].cast(), r.u64s[0] as usize, init)
    };
    r.p[5] = p;
    if p.is_null() {
        let why = unsafe { CStr::from_ptr(crate::r3_csys_ffi::shm_dsmreg::sift_dsm_why()) }
            .to_string_lossy();
        let hp = crate::r3_csys_ffi::shm_dsmreg::sift_rs_dsm_why_hint();
        let m = std::ffi::CString::new(format!("sift: {why}")).unwrap_or_default();
        let h = if !hp.is_null() {
            Some(unsafe { CStr::from_ptr(hp) })
        } else {
            None
        };
        unsafe { core_ereport(PG_ERROR, ERRCODE_CONFIG_LIMIT_EXCEEDED, &m, h, None) };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dsm_host_run_attach_subxact(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    what: *const c_char,
    test_fail: bool,
    first_size: bool,
    out_ptr: *mut *mut c_void,
    failed_out: *mut bool,
    msg_out: *mut c_char,
    msg_cap: usize,
    hint_out: *mut c_char,
    hint_cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ptr = ptr::null_mut();
        *failed_out = false;
        if msg_cap > 0 {
            *msg_out = 0;
        }
        if hint_cap > 0 {
            *hint_out = 0;
        }
    }
    let mut r = SiftCorePgReq::default();
    r.p[0] = name.cast_mut().cast();
    r.p[1] = (init as *const ()).cast_mut().cast();
    r.p[2] = what.cast_mut().cast();
    r.p[3] = msg_out.cast();
    r.p[4] = hint_out.cast();
    r.p[6] = (dsm_attach_subxact_cb as *const ()).cast_mut().cast();
    r.u64s = [size as u64, msg_cap as u64, hint_cap as u64, 0];
    r.b[0] = test_fail;
    r.b[1] = first_size;
    let st = unsafe { core_op_err(98, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *failed_out = r.b[2];
            if !r.b[2] {
                *out_ptr = r.p[5];
            }
        }
    }
    st
}

pub(crate) fn dsm_host_is_bgworker() -> bool {
    // PostgreSQL `B_BG_WORKER` (enum BackendType: B_BG_WORKER == 5 in PG 17/18/19).
    unsafe { MyBackendType == 5 }
}

pub(crate) unsafe fn dsm_host_test_fail_spec() -> *const c_char {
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 2;
    r.p[0] = msg.cast_mut().cast();
    r.p[1] = name.cast_mut().cast();
    unsafe { core_op_err(99, &mut r, err) }
}

/* ---- Direct C-ABI exports moved from shm_dsmreg_pg.c ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_code_id() -> *const c_char {
    unsafe { dsm_host_code_id() }
}

pub(crate) unsafe fn core_tranche_new(name: *const c_char) -> c_int {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 3;
    r.p[0] = name.cast_mut().cast();
    unsafe { core_op(99, &mut r) };
    r.i32s[1]
}

pub(crate) unsafe fn core_tranche_register(tranche: c_int, name: *const c_char) {
    let mut r = SiftCorePgReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = tranche;
    r.p[0] = name.cast_mut().cast();
    unsafe { core_op(99, &mut r) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tranche_shared(name: *const c_char) -> c_int {
    let nbytes = unsafe { CStr::from_ptr(name).to_bytes() };
    let key = format!("sift_tranche:{}", String::from_utf8_lossy(nbytes));
    if key.len() + 1 > 48 {
        let mut r = SiftCorePgReq::default();
        r.i32s[0] = 2;
        r.p[0] = c"sift: shared tranche name is too long"
            .as_ptr()
            .cast_mut()
            .cast();
        r.p[1] = name.cast_mut().cast();
        unsafe { core_op(99, &mut r) };
    }
    let key_c = std::ffi::CString::new(key).unwrap_or_default();
    unsafe {
        dsm_host_addin_lock(true);
        let mut r = SiftCorePgReq::default();
        r.p[0] = key_c.as_ptr().cast_mut().cast();
        r.u64s[0] = core::mem::size_of::<c_int>() as u64;
        core_op(90, &mut r);
        let slot = r.p[2].cast::<c_int>();
        if !r.b[2] {
            *slot = core_tranche_new(name);
        }
        let tr = *slot;
        dsm_host_addin_unlock();
        core_tranche_register(tr, name);
        tr
    }
}
