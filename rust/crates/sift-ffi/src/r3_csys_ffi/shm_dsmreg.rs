//! Live C-ABI cutover for `src/core/shm/dsmreg.c` (shrunk to a thin PG DSM/DSA
//! host adapter keeping `core/code_id.h` and `SIFT_HOST_TRY` hooks).
//!
//! Directory slot search, warm-build reaping, slot claiming, dynamic DSA
//! mapped-byte side-table tracking, `sift.test_dsm_fail` matching, and
//! `sift_dsm_attach` / `sift_dsm_try` orchestration live here and in
//! `sift_shm::dsmreg`.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::SIFT_DSM_CODE_ID_BYTES;
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_MAGIC, DSM_DIR_WARM_BITS, DSM_DIR_WARM_DSA, DSM_DIR_WARM_LEDGER,
    DSM_DYN_MAX, DSM_HANDLE_INVALID, DSM_NAME_LEN, DsmDir, DsmDirEnt, DsmDynBytes, cbuf_bytes,
    cbuf_copy, dyn_bytes_lookup, test_dsm_fail_matches,
};

pub type SiftDsmInitFn = unsafe extern "C" fn(*mut c_void, *mut c_void);

const WHY_BAD_DIR: &[u8] = b"the directory of the shared tables is not one this library can read\0";
const WHY_DIR_FULL: &[u8] = b"the directory of the shared tables is full\0";
const HINT_DIR_FULL: &[u8] =
    b"Every table is mapped by a backend; the tables are given back when their sessions end.\0";
const HINT_SHORTAGE: &[u8] =
    b"Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).\0";

struct DsmLocalState {
    why: [u8; 256],
    has_hint: bool,
    why_hint: [u8; 256],
    dir: *mut DsmDir,
    last_held: *mut DsmDirEnt,
    dyn_tried: bool,
    dyn_tbl: *mut DsmDynBytes,
}

impl DsmLocalState {
    const fn new() -> Self {
        Self {
            why: [0u8; 256],
            has_hint: false,
            why_hint: [0u8; 256],
            dir: ptr::null_mut(),
            last_held: ptr::null_mut(),
            dyn_tried: false,
            dyn_tbl: ptr::null_mut(),
        }
    }

    fn set_why(&mut self, msg: &[u8], hint: Option<&[u8]>) {
        cbuf_copy(&mut self.why, msg);
        match hint {
            Some(h) if !h.is_empty() => {
                cbuf_copy(&mut self.why_hint, h);
                self.has_hint = true;
            }
            _ => {
                self.why_hint[0] = 0;
                self.has_hint = false;
            }
        }
    }
}

thread_local! {
    static DSM_LOCAL: RefCell<DsmLocalState> = const { RefCell::new(DsmLocalState::new()) };
}

use crate::r3_core_ffi::core_vis_dsm_ops::{
    dsm_host_addin_lock as sift_dsm_host_addin_lock,
    dsm_host_addin_unlock as sift_dsm_host_addin_unlock, dsm_host_code_id as sift_dsm_host_code_id,
    dsm_host_col_writing as sift_dsm_host_col_writing,
    dsm_host_create_entry as sift_dsm_host_create_entry,
    dsm_host_deferred_note as sift_dsm_host_deferred_note, dsm_host_detach as sift_dsm_host_detach,
    dsm_host_dir_segment as sift_dsm_host_dir_segment,
    dsm_host_dyn_table as sift_dsm_host_dyn_table,
    dsm_host_find_mapping as sift_dsm_host_find_mapping,
    dsm_host_in_tx_non_parallel as sift_dsm_host_in_tx_non_parallel,
    dsm_host_is_bgworker as sift_dsm_host_is_bgworker,
    dsm_host_log_shortage as sift_dsm_host_log_shortage,
    dsm_host_map_entry as sift_dsm_host_map_entry,
    dsm_host_raise_invariant as sift_dsm_host_raise_invariant,
    dsm_host_reap_warm as sift_dsm_host_reap_warm,
    dsm_host_run_attach_subxact as sift_dsm_host_run_attach_subxact,
    dsm_host_seg_addr as sift_dsm_host_seg_addr, dsm_host_seg_handle as sift_dsm_host_seg_handle,
    dsm_host_shared_tables_limit as sift_dsm_host_shared_tables_limit,
    dsm_host_test_fail_spec as sift_dsm_host_test_fail_spec,
    dsm_host_unpin_segment as sift_dsm_host_unpin_segment,
};

#[inline]
unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        return &[];
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p).to_bytes() }
}

/// Initializes a freshly allocated `DsmDir` segment (called from PG DSM init callback).
///
/// # Safety
/// `dir` must point to a writable `DsmDir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dsm_dir_init(dir: *mut DsmDir) {
    if dir.is_null() {
        return;
    }
    // SAFETY: caller owns exclusive initialization of newly allocated `DsmDir`.
    unsafe { (*dir).init() };
}

/// Evaluates `sift.test_dsm_fail` against `name` using `sift_shm::dsmreg::test_dsm_fail_matches`.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dsm_test_fails(name: *const c_char) -> bool {
    // SAFETY: host helpers read PG globals `sift_test_dsm_fail` and `MyBackendType`.
    let spec_ptr = unsafe { sift_dsm_host_test_fail_spec() };
    if spec_ptr.is_null() || name.is_null() {
        return false;
    }
    // SAFETY: both pointers are valid NUL-terminated strings.
    let Ok(spec) = (unsafe { CStr::from_ptr(spec_ptr).to_str() }) else {
        return false;
    };
    // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
    let Ok(tbl) = (unsafe { CStr::from_ptr(name).to_str() }) else {
        return false;
    };
    // SAFETY: reads `MyBackendType == B_BG_WORKER`.
    let is_bg = unsafe { sift_dsm_host_is_bgworker() };
    test_dsm_fail_matches(spec, tbl, is_bg)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_dsm_why() -> *const c_char {
    DSM_LOCAL.with(|c| c.borrow().why.as_ptr() as *const c_char)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dsm_why_hint() -> *const c_char {
    DSM_LOCAL.with(|c| {
        let s = c.borrow();
        if s.has_hint {
            s.why_hint.as_ptr() as *const c_char
        } else {
            ptr::null()
        }
    })
}

fn dir_segment_get(err: *mut SiftErrBuf) -> Result<*mut DsmDir, SiftStatus> {
    let cached = DSM_LOCAL.with(|c| c.borrow().dir);
    if !cached.is_null() {
        return Ok(cached);
    }
    let mut out_dir: *mut DsmDir = ptr::null_mut();
    let mut why_buf = [0u8; 256];
    let mut shortage = false;
    // SAFETY: host helper attaches/creates `pg_sift_dsm_dir` inside `SIFT_HOST_TRY`.
    status_ok(unsafe {
        sift_dsm_host_dir_segment(
            &mut out_dir,
            why_buf.as_mut_ptr() as *mut c_char,
            why_buf.len(),
            &mut shortage,
            err,
        )
    })?;
    if shortage || out_dir.is_null() {
        DSM_LOCAL.with(|c| {
            c.borrow_mut()
                .set_why(cbuf_bytes(&why_buf), Some(cbuf_bytes(HINT_SHORTAGE)));
        });
        return Ok(ptr::null_mut());
    }
    DSM_LOCAL.with(|c| c.borrow_mut().dir = out_dir);
    Ok(out_dir)
}

fn dir_get(err: *mut SiftErrBuf) -> Result<*mut DsmDir, SiftStatus> {
    let d = dir_segment_get(err)?;
    if d.is_null() {
        return Ok(ptr::null_mut());
    }
    // SAFETY: `d` points to mapped `DsmDir`.
    if unsafe { (*d).magic } == DSM_DIR_MAGIC {
        return Ok(d);
    }
    DSM_LOCAL.with(|c| {
        c.borrow_mut().set_why(cbuf_bytes(WHY_BAD_DIR), None);
    });
    Ok(ptr::null_mut())
}

fn dir_reap_locked(
    d: *mut DsmDir,
    name: &[u8],
    build: &[u8],
    size: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller holds `AddinShmemInitLock` in exclusive mode; `d` is valid.
    let dir = unsafe { &mut *d };
    for i in 0..DSM_DIR_ENTRIES {
        let handle = dir.ent[i].handle;
        let users = dir.ent[i].users.load(Ordering::Relaxed);
        if handle == DSM_HANDLE_INVALID || (users & !DSM_DIR_WARM_BITS) != 0 {
            continue;
        }
        let stale_build = cbuf_bytes(&dir.ent[i].build) != build;
        if users != 0 {
            if stale_build {
                let mut target_build = [0u8; SIFT_DSM_CODE_ID_BYTES];
                target_build.copy_from_slice(&dir.ent[i].build);
                let tb = cbuf_bytes(&target_build);
                let mut indices = [0usize; DSM_DIR_ENTRIES];
                if let Some(n) = dir.collect_idle_warm_build(tb, &mut indices)
                    && n > 0
                {
                    // SAFETY: host helper attaches/unpins warm DSA areas and unpins segments inside `SIFT_HOST_TRY`.
                    st_try!(unsafe { sift_dsm_host_reap_warm(d, indices.as_ptr(), n, err) });
                }
            }
            continue;
        }
        if dir.is_plain_reapable(i, name, build, size) {
            // SAFETY: unpins unreferenced stale segment under exclusive lock.
            unsafe { sift_dsm_host_unpin_segment(handle) };
            dir.ent[i].handle = DSM_HANDLE_INVALID;
        }
    }
    SiftStatus::Ok
}

fn dsm_try_impl(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    retention: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid writable `out_ptr`.
    unsafe { *out_ptr = ptr::null_mut() };
    let d = match dir_get(err) {
        Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
        Ok(ptr) => ptr,
        Err(st) => return st,
    };
    // SAFETY: `name` and host `code_id` are valid NUL-terminated C strings.
    let build_ptr = unsafe { sift_dsm_host_code_id() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let name_bytes = unsafe { cstr_bytes(name) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let build_bytes = unsafe { cstr_bytes(build_ptr) };
    if name_bytes.len() >= DSM_NAME_LEN || build_bytes.len() >= SIFT_DSM_CODE_ID_BYTES {
        const MSG: &[u8] = b"sift: the name or the build of the shared table %s is too long\0";
        // SAFETY: raises invariant error via `SIFT_HOST_TRY`.
        return unsafe { sift_dsm_host_raise_invariant(MSG.as_ptr() as *const c_char, name, err) };
    }

    // SAFETY: reads PG GUC/limit for max shared tables.
    let limit = unsafe { sift_dsm_host_shared_tables_limit() }.min(DSM_DIR_ENTRIES);
    let match_size = if first_size { 0u64 } else { size as u64 };

    // SAFETY: acquires `AddinShmemInitLock` in shared mode first.
    unsafe { sift_dsm_host_addin_lock(false) };
    // SAFETY: `d` is valid and locked.
    let mut found_idx = unsafe { (*d).find_index(name_bytes, build_bytes, match_size, limit) };
    let exclusive = match found_idx {
        None => true,
        Some(idx) => {
            // SAFETY: reads `ent[idx].handle` under shared lock.
            let h = unsafe { (*d).ent[idx].handle };
            // SAFETY: probes current backend's DSM mapping table.
            unsafe { sift_dsm_host_find_mapping(h) }.is_null()
        }
    };
    if exclusive {
        // SAFETY: upgrades to exclusive `AddinShmemInitLock`.
        unsafe {
            sift_dsm_host_addin_unlock();
            sift_dsm_host_addin_lock(true);
        }
        // SAFETY: re-scans directory under exclusive lock.
        found_idx = unsafe { (*d).find_index(name_bytes, build_bytes, match_size, limit) };
    }

    let mut seg: *mut c_void = ptr::null_mut();
    let mut ret_st: SiftStatus;

    if let Some(idx) = found_idx {
        // SAFETY: `idx < DSM_DIR_ENTRIES`.
        let ent_ptr = unsafe { &mut (*d).ent[idx] as *mut DsmDirEnt };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ent_size = unsafe { (*ent_ptr).size };
        // SAFETY: host helper maps entry in `TopMemoryContext` under `SIFT_HOST_TRY`.
        ret_st = unsafe { sift_dsm_host_map_entry(ent_ptr, &mut seg, err) };
        if ret_st == SiftStatus::Ok {
            DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
            if exclusive {
                ret_st = dir_reap_locked(d, name_bytes, build_bytes, ent_size, err);
            }
        }
    } else {
        ret_st = dir_reap_locked(d, name_bytes, build_bytes, size as u64, err);
        if ret_st == SiftStatus::Ok {
            // SAFETY: `d` is valid and exclusively locked.
            match unsafe { (*d).claim_slot(limit) } {
                None => {
                    DSM_LOCAL.with(|c| {
                        c.borrow_mut()
                            .set_why(cbuf_bytes(WHY_DIR_FULL), Some(cbuf_bytes(HINT_DIR_FULL)));
                    });
                }
                Some((idx, evicted_handle)) => {
                    if let Some(eh) = evicted_handle {
                        // SAFETY: unpins idle segment before reusing slot.
                        unsafe {
                            sift_dsm_host_unpin_segment(eh);
                            (*d).ent[idx].handle = DSM_HANDLE_INVALID;
                        }
                    }
                    // SAFETY: `idx < DSM_DIR_ENTRIES`.
                    let ent_ptr = unsafe { &mut (*d).ent[idx] as *mut DsmDirEnt };
                    let mut why_buf = [0u8; 256];
                    let mut shortage = false;
                    // SAFETY: creates segment, runs `init`, holds & pins inside `SIFT_HOST_TRY`.
                    ret_st = unsafe {
                        sift_dsm_host_create_entry(
                            ent_ptr,
                            name,
                            size,
                            init,
                            &mut seg,
                            why_buf.as_mut_ptr() as *mut c_char,
                            why_buf.len(),
                            &mut shortage,
                            err,
                        )
                    };
                    if ret_st == SiftStatus::Ok {
                        if shortage || seg.is_null() {
                            DSM_LOCAL.with(|c| {
                                c.borrow_mut()
                                    .set_why(cbuf_bytes(&why_buf), Some(cbuf_bytes(HINT_SHORTAGE)));
                            });
                        } else {
                            // SAFETY: `ent_ptr` is exclusively locked and `seg` is pinned.
                            let ent = unsafe { &mut *ent_ptr };
                            if retention != 0 {
                                ent.users.fetch_or(retention, Ordering::AcqRel);
                            }
                            cbuf_copy(&mut ent.name, name_bytes);
                            cbuf_copy(&mut ent.build, build_bytes);
                            ent.size = size as u64;
                            // SAFETY: reads handle of created segment.
                            ent.handle = unsafe { sift_dsm_host_seg_handle(seg) };
                            DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
                        }
                    }
                }
            }
        }
    }

    // SAFETY: always release `AddinShmemInitLock` before returning.
    unsafe { sift_dsm_host_addin_unlock() };

    if ret_st == SiftStatus::Ok && !seg.is_null() {
        // SAFETY: `seg` is mapped in this backend; returns its virtual address.
        unsafe { *out_ptr = sift_dsm_host_seg_addr(seg) };
    }
    ret_st
}

/// Core FFI entry for `sift_dsm_try` / `sift_dsm_try_warm` / `dsm_attach_cb`.
///
/// # Safety
/// `name`, `out_ptr`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dsm_try(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    warm_mode: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let retention = match warm_mode {
        1 => DSM_DIR_WARM_LEDGER,
        2 => DSM_DIR_WARM_DSA,
        _ => 0,
    };
    dsm_try_impl(name, size, init, first_size, retention, out_ptr, err)
}

/// Core FFI entry for `sift_dsm_unmap`.
///
/// # Safety
/// `name` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_dsm_unmap(
    name: *const c_char,
    size: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = match dir_get(err) {
        Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
        Ok(ptr) => ptr,
        Err(st) => return st,
    };
    // SAFETY: `name` and host `code_id` are valid C strings.
    let build_ptr = unsafe { sift_dsm_host_code_id() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let name_bytes = unsafe { cstr_bytes(name) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let build_bytes = unsafe { cstr_bytes(build_ptr) };
    // SAFETY: reads PG shared tables limit.
    let limit = unsafe { sift_dsm_host_shared_tables_limit() }.min(DSM_DIR_ENTRIES);

    // SAFETY: acquires exclusive `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_lock(true) };
    // SAFETY: `d` is valid and locked.
    if let Some(idx) = unsafe { (*d).find_index(name_bytes, build_bytes, size as u64, limit) } {
        // SAFETY: `idx < DSM_DIR_ENTRIES`.
        let ent = unsafe { &mut (*d).ent[idx] };
        let h = ent.handle;
        // SAFETY: probes current backend's DSM mapping.
        let seg = unsafe { sift_dsm_host_find_mapping(h) };
        if !seg.is_null() {
            // SAFETY: detaches segment; detach callback decrements `ent.users`.
            unsafe { sift_dsm_host_detach(seg) };
            if ent.users.load(Ordering::Acquire) == 0 {
                // SAFETY: last user unpins the segment.
                unsafe { sift_dsm_host_unpin_segment(h) };
                ent.handle = DSM_HANDLE_INVALID;
            }
        }
    }
    // SAFETY: releases `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_unlock() };
    SiftStatus::Ok
}

/// Core FFI entry for `sift_dsm_find_build`.
///
/// # Safety
/// `name`, `build`, `out_ptr`, and `err` must be valid; `size_out` may be null.
pub unsafe extern "C" fn sift_rs_dsm_find_build(
    name: *const c_char,
    build: *const c_char,
    size_out: *mut usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_ptr`.
    unsafe { *out_ptr = ptr::null_mut() };
    let d = match dir_get(err) {
        Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
        Ok(ptr) => ptr,
        Err(st) => return st,
    };
    // SAFETY: `name` and `build` are valid C strings.
    let name_bytes = unsafe { cstr_bytes(name) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let build_bytes = unsafe { cstr_bytes(build) };

    // SAFETY: acquires shared `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_lock(false) };
    // SAFETY: searches all `DSM_DIR_ENTRIES` under shared lock.
    let found = unsafe { (*d).find_index(name_bytes, build_bytes, 0, DSM_DIR_ENTRIES) };
    let mut seg: *mut c_void = ptr::null_mut();
    let mut ret_st = SiftStatus::Ok;
    if let Some(idx) = found {
        // SAFETY: `idx < DSM_DIR_ENTRIES`.
        let ent_ptr = unsafe { &mut (*d).ent[idx] as *mut DsmDirEnt };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ent_size = unsafe { (*ent_ptr).size as usize };
        // SAFETY: maps entry inside `SIFT_HOST_TRY`.
        ret_st = unsafe { sift_dsm_host_map_entry(ent_ptr, &mut seg, err) };
        if ret_st == SiftStatus::Ok {
            DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
            if !size_out.is_null() {
                // SAFETY: caller passed valid `size_out`.
                unsafe { *size_out = ent_size };
            }
        }
    }
    // SAFETY: releases `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_unlock() };

    if ret_st == SiftStatus::Ok && !seg.is_null() {
        // SAFETY: `seg` is valid.
        unsafe { *out_ptr = sift_dsm_host_seg_addr(seg) };
    }
    ret_st
}

fn dyn_table_get() -> *mut [DsmDynBytes; DSM_DYN_MAX] {
    DSM_LOCAL.with(|c| {
        let mut s = c.borrow_mut();
        if !s.dyn_tried {
            s.dyn_tried = true;
            // SAFETY: host helper initializes/attaches `pg_sift_dsm_dyn_bytes` shmem struct.
            s.dyn_tbl = unsafe { sift_dsm_host_dyn_table() };
        }
        s.dyn_tbl as *mut [DsmDynBytes; DSM_DYN_MAX]
    })
}

/// Records dynamic DSA backing bytes for a named control table.
///
/// # Safety
/// `name` may be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dsm_note_mapped_bytes(name: *const c_char, bytes: u64) {
    let dyn_ptr = dyn_table_get();
    if dyn_ptr.is_null() || name.is_null() {
        return;
    }
    // SAFETY: `name` is valid C string.
    let name_bytes = unsafe { cstr_bytes(name) };
    if name_bytes.is_empty() {
        return;
    }
    // SAFETY: `dyn_ptr` points to shared array of `DSM_DYN_MAX` entries.
    let tbl = unsafe { &*dyn_ptr };
    for entry in tbl.iter() {
        if cbuf_bytes(&entry.name) == name_bytes {
            entry.bytes.store(bytes, Ordering::Relaxed);
            return;
        }
    }
    // SAFETY: acquires exclusive `AddinShmemInitLock` to claim a free slot.
    unsafe { sift_dsm_host_addin_lock(true) };
    // SAFETY: exclusively locked for slot insertion.
    let tbl_mut = unsafe { &mut *dyn_ptr };
    for entry in tbl_mut.iter_mut() {
        if entry.name[0] == 0 || cbuf_bytes(&entry.name) == name_bytes {
            cbuf_copy(&mut entry.name, name_bytes);
            entry.bytes.store(bytes, Ordering::Relaxed);
            break;
        }
    }
    // SAFETY: releases `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_unlock() };
}

/// Core FFI entry for `sift_dsm_list`.
///
fn resolve_dsm_slot(
    dir: Result<*mut DsmDir, SiftStatus>,
    i: c_int,
) -> Result<Option<(*mut DsmDir, usize)>, SiftStatus> {
    let d = dir?;
    if d.is_null() || i < 0 || (i as usize) >= DSM_DIR_ENTRIES {
        Ok(None)
    } else {
        Ok(Some((d, i as usize)))
    }
}

/// # Safety
/// `name_out` must point to at least `DSM_NAME_LEN` writable bytes; `size_out`,
/// `out_has_more`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dsm_list(
    i: c_int,
    name_out: *mut c_char,
    size_out: *mut u64,
    out_has_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_has_more`.
    unsafe { *out_has_more = false };
    let (d, idx) = match resolve_dsm_slot(dir_get(err), i) {
        Ok(Some(v)) => v,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    // SAFETY: reads active code id string.
    let build_bytes = unsafe { cstr_bytes(sift_dsm_host_code_id()) };
    let mut matched = false;
    let mut copied_name = [0u8; DSM_NAME_LEN];
    let mut entry_size = 0u64;

    // SAFETY: acquires shared `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_lock(false) };
    // SAFETY: `idx` is in `0..DSM_DIR_ENTRIES`.
    let ent = unsafe { &(*d).ent[idx] };
    if ent.handle != DSM_HANDLE_INVALID && cbuf_bytes(&ent.build) == build_bytes {
        cbuf_copy(&mut copied_name, cbuf_bytes(&ent.name));
        entry_size = ent.size;
        matched = true;
    }
    // SAFETY: releases `AddinShmemInitLock`.
    unsafe { sift_dsm_host_addin_unlock() };

    if matched {
        let dyn_ptr = dyn_table_get();
        if !dyn_ptr.is_null() {
            // SAFETY: `dyn_ptr` points to valid shared `DsmDynBytes` array.
            let dyn_bytes = dyn_bytes_lookup(unsafe { &*dyn_ptr }, cbuf_bytes(&copied_name));
            if dyn_bytes > entry_size {
                entry_size = dyn_bytes;
            }
        }
        // SAFETY: `name_out` has `DSM_NAME_LEN` writable bytes; `size_out` is valid.
        unsafe {
            ptr::copy_nonoverlapping(copied_name.as_ptr(), name_out as *mut u8, DSM_NAME_LEN);
            *size_out = entry_size;
        }
    } else {
        // SAFETY: `name_out` is valid.
        unsafe { *name_out = 0 };
    }
    // SAFETY: caller provided writable `out_has_more`.
    unsafe { *out_has_more = true };
    SiftStatus::Ok
}

/// Core FFI entry for `sift_dsm_attach`.
///
/// # Safety
/// All pointer arguments must be valid (`guc` may be null).
pub unsafe extern "C" fn sift_rs_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_ptr`.
    unsafe { *out_ptr = ptr::null_mut() };
    // SAFETY: checks `IsTransactionState() && !IsInParallelMode()`.
    if !unsafe { sift_dsm_host_in_tx_non_parallel() } {
        st_try!(dsm_try_impl(name, size, init, false, 0, out_ptr, err));
        // SAFETY: `out_ptr` is valid.
        if unsafe { *out_ptr }.is_null() {
            // SAFETY: `failed` is valid; logs shortage once via host shim.
            unsafe {
                *failed = true;
                sift_dsm_host_log_shortage(name, what, guc, sift_dsm_why(), sift_rs_dsm_why_hint());
            }
        }
        return SiftStatus::Ok;
    }
    // SAFETY: checks `sift_col_writing()`.
    if unsafe { sift_dsm_host_col_writing() } {
        // SAFETY: records deferred attach under SIFT_TESTING (no-op in non-testing build).
        unsafe { sift_dsm_host_deferred_note(name) };
        return SiftStatus::Ok;
    }
    let mut sub_failed = false;
    let mut msg_buf = [0u8; 256];
    let mut hint_buf = [0u8; 256];
    // SAFETY: runs attach inside a PG subtransaction wrapped in `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_dsm_host_run_attach_subxact(
            name,
            size,
            init,
            what,
            test_fail,
            false,
            out_ptr,
            &mut sub_failed,
            msg_buf.as_mut_ptr() as *mut c_char,
            msg_buf.len(),
            hint_buf.as_mut_ptr() as *mut c_char,
            hint_buf.len(),
            err,
        )
    });
    if sub_failed {
        let hint_ptr = if hint_buf[0] != 0 {
            hint_buf.as_ptr() as *const c_char
        } else {
            ptr::null()
        };
        // SAFETY: `failed` is valid; logs shortage once via host shim.
        unsafe {
            *failed = true;
            sift_dsm_host_log_shortage(
                name,
                what,
                guc,
                msg_buf.as_ptr() as *const c_char,
                hint_ptr,
            );
            *out_ptr = ptr::null_mut();
        }
    }
    SiftStatus::Ok
}

/// Testing entry: inspect raw directory entry `i`.
///
/// # Safety
/// All output pointers and `err` must be valid.
pub unsafe extern "C" fn sift_rs_dsm_entry(
    i: c_int,
    others_only: bool,
    name_out: *mut *const c_char,
    build_out: *mut *const c_char,
    size_out: *mut u64,
    handle_out: *mut u32,
    users_out: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out_ok`.
    unsafe { *out_ok = false };
    let (d, idx) = match resolve_dsm_slot(dir_segment_get(err), i) {
        Ok(Some(v)) => v,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    // SAFETY: `idx` is in bounds and `d` points to mapped `DsmDir`.
    let ent = unsafe { &(*d).ent[idx] };
    let handle = ent.handle;
    let mut users = ent.users.load(Ordering::Relaxed) & !DSM_DIR_WARM_BITS;
    if others_only
        && handle != DSM_HANDLE_INVALID
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && !unsafe { sift_dsm_host_find_mapping(handle) }.is_null()
    {
        users = users.wrapping_sub(1);
    }
    // SAFETY: caller provided valid writable out pointers.
    unsafe {
        *name_out = ent.name.as_ptr() as *const c_char;
        *build_out = ent.build.as_ptr() as *const c_char;
        *size_out = ent.size;
        *handle_out = handle;
        *users_out = users;
        *out_ok = true;
    }
    SiftStatus::Ok
}

/// Testing entry: leak a user count on `last_held`. Returns `false` if none held.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dsm_test_leak_user() -> bool {
    let last = DSM_LOCAL.with(|c| c.borrow().last_held);
    if last.is_null() {
        return false;
    }
    // SAFETY: `last` points into the permanently mapped `DsmDir` segment.
    unsafe { (*last).users.fetch_add(1, Ordering::Relaxed) };
    true
}

/// Testing entry: overwrite directory magic and return previous value.
///
/// # Safety
/// `was_out`, `ok_out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dsm_test_magic(
    magic: u32,
    was_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `ok_out`.
    unsafe { *ok_out = false };
    let d = match dir_segment_get(err) {
        Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
        Ok(ptr) => ptr,
        Err(st) => return st,
    };
    // SAFETY: `d` is valid mapped `DsmDir`.
    unsafe {
        *was_out = (*d).magic;
        (*d).magic = magic;
        *ok_out = true;
    }
    SiftStatus::Ok
}
