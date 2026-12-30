use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
pub use sift_pg_table::types::SiftDsmInitFn;
use sift_shm::SIFT_DSM_CODE_ID_BYTES;
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_MAGIC, DSM_DIR_WARM_BITS, DSM_DIR_WARM_DSA, DSM_DIR_WARM_LEDGER,
    DSM_DYN_MAX, DSM_HANDLE_INVALID, DSM_NAME_LEN, DsmDir, DsmDirEnt, DsmDynBytes, cbuf_bytes,
    cbuf_copy, dyn_bytes_lookup, test_dsm_fail_matches,
};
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
sift_pg_base::pg_backend_local! {
    static DSM_LOCAL: RefCell<DsmLocalState> = const { RefCell::new(DsmLocalState::new()) };
}
use crate::crt::vis_dsm::{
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
    unsafe { CStr::from_ptr(p).to_bytes() }
}
pub(crate) unsafe fn sift_rs_dsm_dir_init(dir: *mut DsmDir) {
    if dir.is_null() {
        return;
    }
    unsafe { (&mut *dir).init() };
}
pub(crate) unsafe fn sift_rs_dsm_test_fails(name: *const c_char) -> bool {
    unsafe {
        let spec_ptr = sift_dsm_host_test_fail_spec();
        let Some(spec) = sift_pg_base::guard::opt_cstr(spec_ptr) else {
            return false;
        };
        let Some(tbl) = sift_pg_base::guard::opt_cstr(name) else {
            return false;
        };
        let is_bg = sift_dsm_host_is_bgworker();
        test_dsm_fail_matches(spec, tbl, is_bg)
    }
}
pub extern "C" fn sift_dsm_why() -> *const c_char {
    DSM_LOCAL.with(|c| c.borrow().why.as_ptr() as *const c_char)
}
pub(crate) fn sift_rs_dsm_why_hint() -> *const c_char {
    DSM_LOCAL.with(|c| {
        let s = c.borrow();
        if s.has_hint {
            s.why_hint.as_ptr() as *const c_char
        } else {
            ptr::null()
        }
    })
}
fn dir_segment_get() -> Result<*mut DsmDir, SiftError> {
    let cached = DSM_LOCAL.with(|c| c.borrow().dir);
    if !cached.is_null() {
        return Ok(cached);
    }
    let mut why_buf = [0u8; 256];
    let (out_dir, shortage) =
        unsafe { sift_dsm_host_dir_segment(why_buf.as_mut_ptr() as *mut c_char, why_buf.len())? };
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
fn dir_get() -> Result<*mut DsmDir, SiftError> {
    let d = dir_segment_get()?;
    if d.is_null() {
        return Ok(ptr::null_mut());
    }
    if unsafe { &*d }.magic == DSM_DIR_MAGIC {
        return Ok(d);
    }
    DSM_LOCAL.with(|c| {
        c.borrow_mut().set_why(cbuf_bytes(WHY_BAD_DIR), None);
    });
    Ok(ptr::null_mut())
}
fn dir_reap_locked(
    dir: &mut DsmDir,
    name: &[u8],
    build: &[u8],
    size: u64,
) -> Result<(), SiftError> {
    unsafe {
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
                        sift_dsm_host_reap_warm(dir, &indices[..n])?;
                    }
                }
                continue;
            }
            if dir.is_plain_reapable(i, name, build, size) {
                sift_dsm_host_unpin_segment(handle);
                dir.ent[i].handle = DSM_HANDLE_INVALID;
            }
        }
        Ok(())
    }
}
fn dsm_try_impl(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    retention: u32,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let d_ptr = dir_get()?;
        if d_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let dir = &mut *d_ptr;
        let build_ptr = sift_dsm_host_code_id();
        let (name_bytes, build_bytes) = (cstr_bytes(name), cstr_bytes(build_ptr));
        if name_bytes.len() >= DSM_NAME_LEN || build_bytes.len() >= SIFT_DSM_CODE_ID_BYTES {
            const MSG: &[u8] = b"sift: the name or the build of the shared table %s is too long\0";
            sift_dsm_host_raise_invariant(MSG.as_ptr() as *const c_char, name)?;
            return Ok(ptr::null_mut());
        }
        let limit = sift_dsm_host_shared_tables_limit().min(DSM_DIR_ENTRIES);
        let match_size = if first_size { 0u64 } else { size as u64 };
        sift_dsm_host_addin_lock(false);
        let mut found_idx = dir.find_index(name_bytes, build_bytes, match_size, limit);
        let exclusive = match found_idx {
            None => true,
            Some(idx) => {
                let h = dir.ent[idx].handle;
                sift_dsm_host_find_mapping(h).is_null()
            }
        };
        if exclusive {
            sift_dsm_host_addin_unlock();
            sift_dsm_host_addin_lock(true);
            found_idx = dir.find_index(name_bytes, build_bytes, match_size, limit);
        }
        let res: Result<*mut sift_abi::handles::DsmSegment, SiftError> = (|| {
            if let Some(idx) = found_idx {
                let ent_size = dir.ent[idx].size;
                let seg = sift_dsm_host_map_entry(&mut dir.ent[idx])?;
                let ent_ptr = &raw mut dir.ent[idx];
                DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
                if exclusive {
                    dir_reap_locked(dir, name_bytes, build_bytes, ent_size)?;
                }
                return Ok(seg);
            }
            dir_reap_locked(dir, name_bytes, build_bytes, size as u64)?;
            let Some((idx, evicted_handle)) = dir.claim_slot(limit) else {
                DSM_LOCAL.with(|c| {
                    c.borrow_mut()
                        .set_why(cbuf_bytes(WHY_DIR_FULL), Some(cbuf_bytes(HINT_DIR_FULL)));
                });
                return Ok(ptr::null_mut());
            };
            if let Some(eh) = evicted_handle {
                sift_dsm_host_unpin_segment(eh);
                dir.ent[idx].handle = DSM_HANDLE_INVALID;
            }
            let mut why_buf = [0u8; 256];
            let (seg, shortage) = sift_dsm_host_create_entry(
                &mut dir.ent[idx],
                name,
                size,
                init,
                why_buf.as_mut_ptr() as *mut c_char,
                why_buf.len(),
            )?;
            if shortage || seg.is_null() {
                DSM_LOCAL.with(|c| {
                    c.borrow_mut()
                        .set_why(cbuf_bytes(&why_buf), Some(cbuf_bytes(HINT_SHORTAGE)));
                });
                return Ok(ptr::null_mut());
            }
            let ent = &mut dir.ent[idx];
            if retention != 0 {
                ent.users.fetch_or(retention, Ordering::AcqRel);
            }
            cbuf_copy(&mut ent.name, name_bytes);
            cbuf_copy(&mut ent.build, build_bytes);
            ent.size = size as u64;
            ent.handle = sift_dsm_host_seg_handle(seg);
            let ent_ptr: *mut DsmDirEnt = ent;
            DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
            Ok(seg)
        })();
        sift_dsm_host_addin_unlock();
        let seg = res?;
        if !seg.is_null() {
            Ok(sift_dsm_host_seg_addr(seg))
        } else {
            Ok(ptr::null_mut())
        }
    }
}
pub unsafe fn sift_rs_dsm_try(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    first_size: bool,
    warm_mode: u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_ptr = ptr::null_mut() };
    let retention = match warm_mode {
        1 => DSM_DIR_WARM_LEDGER,
        2 => DSM_DIR_WARM_DSA,
        _ => 0,
    };
    match dsm_try_impl(name, size, init, first_size, retention) {
        Ok(p) => {
            unsafe { *out_ptr = p };
            SiftStatus::Ok
        }
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_dsm_unmap(
    name: *const c_char,
    size: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let d = match dir_get() {
            Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
            Ok(ptr) => &mut *ptr,
            Err(e) => return write_error(err, &e),
        };
        let build_ptr = sift_dsm_host_code_id();
        let (name_bytes, build_bytes) = (cstr_bytes(name), cstr_bytes(build_ptr));
        let limit = sift_dsm_host_shared_tables_limit().min(DSM_DIR_ENTRIES);
        sift_dsm_host_addin_lock(true);
        if let Some(idx) = d.find_index(name_bytes, build_bytes, size as u64, limit) {
            let ent = &mut d.ent[idx];
            let h = ent.handle;
            let seg = sift_dsm_host_find_mapping(h);
            if !seg.is_null() {
                sift_dsm_host_detach(seg);
                if ent.users.load(Ordering::Acquire) == 0 {
                    sift_dsm_host_unpin_segment(h);
                    ent.handle = DSM_HANDLE_INVALID;
                }
            }
        }
        sift_dsm_host_addin_unlock();
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_dsm_find_build(
    name: *const c_char,
    build: *const c_char,
    size_out: *mut usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<*mut c_void, SiftError> = (|| unsafe {
        let d_ptr = dir_get()?;
        if d_ptr.is_null() {
            return Ok(ptr::null_mut());
        }
        let dir = &mut *d_ptr;
        let (name_bytes, build_bytes) = (cstr_bytes(name), cstr_bytes(build));
        sift_dsm_host_addin_lock(false);
        let found = dir.find_index(name_bytes, build_bytes, 0, DSM_DIR_ENTRIES);
        let seg_res = match found {
            Some(idx) => {
                let ent_size = dir.ent[idx].size as usize;
                let r = sift_dsm_host_map_entry(&mut dir.ent[idx]);
                if r.is_ok() {
                    let ent_ptr = &raw mut dir.ent[idx];
                    DSM_LOCAL.with(|c| c.borrow_mut().last_held = ent_ptr);
                    sift_pg_base::guard::write_opt(size_out, ent_size);
                }
                r
            }
            None => Ok(ptr::null_mut()),
        };
        sift_dsm_host_addin_unlock();
        let seg = seg_res?;
        if !seg.is_null() {
            Ok(sift_dsm_host_seg_addr(seg))
        } else {
            Ok(ptr::null_mut())
        }
    })();
    match res {
        Ok(p) => {
            unsafe { *out_ptr = p };
            SiftStatus::Ok
        }
        Err(e) => {
            unsafe { *out_ptr = ptr::null_mut() };
            unsafe { write_error(err, &e) }
        }
    }
}
fn dyn_table_get() -> *mut [DsmDynBytes; DSM_DYN_MAX] {
    DSM_LOCAL.with(|c| {
        let mut s = c.borrow_mut();
        if !s.dyn_tried {
            s.dyn_tried = true;
            s.dyn_tbl = sift_dsm_host_dyn_table();
        }
        s.dyn_tbl as *mut [DsmDynBytes; DSM_DYN_MAX]
    })
}
pub unsafe fn sift_dsm_note_mapped_bytes(name: *const c_char, bytes: u64) {
    unsafe {
        let dyn_ptr = dyn_table_get();
        if dyn_ptr.is_null() || name.is_null() {
            return;
        }
        let name_bytes = cstr_bytes(name);
        if name_bytes.is_empty() {
            return;
        }
        let tbl = &*dyn_ptr;
        for entry in tbl.iter() {
            if cbuf_bytes(&entry.name) == name_bytes {
                entry.bytes.store(bytes, Ordering::Relaxed);
                return;
            }
        }
        sift_dsm_host_addin_lock(true);
        let tbl_mut = &mut *dyn_ptr;
        for entry in tbl_mut.iter_mut() {
            if entry.name[0] == 0 || cbuf_bytes(&entry.name) == name_bytes {
                cbuf_copy(&mut entry.name, name_bytes);
                entry.bytes.store(bytes, Ordering::Relaxed);
                break;
            }
        }
        sift_dsm_host_addin_unlock();
    }
}
fn resolve_dsm_slot(
    dir: Result<*mut DsmDir, SiftError>,
    i: c_int,
) -> Result<Option<(*mut DsmDir, usize)>, SiftError> {
    let d = dir?;
    if d.is_null() || i < 0 || (i as usize) >= DSM_DIR_ENTRIES {
        Ok(None)
    } else {
        Ok(Some((d, i as usize)))
    }
}
pub(crate) unsafe fn sift_rs_dsm_list(
    i: c_int,
    name_out: *mut c_char,
    size_out: *mut u64,
    out_has_more: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_has_more = false;
        let (d, idx) = match resolve_dsm_slot(dir_get(), i) {
            Ok(Some(v)) => v,
            Ok(None) => return SiftStatus::Ok,
            Err(e) => return write_error(err, &e),
        };
        let build_bytes = cstr_bytes(sift_dsm_host_code_id());
        let mut matched = false;
        let mut copied_name = [0u8; DSM_NAME_LEN];
        let mut entry_size = 0u64;
        sift_dsm_host_addin_lock(false);
        let ent = &(&*d).ent[idx];
        if ent.handle != DSM_HANDLE_INVALID && cbuf_bytes(&ent.build) == build_bytes {
            cbuf_copy(&mut copied_name, cbuf_bytes(&ent.name));
            entry_size = ent.size;
            matched = true;
        }
        sift_dsm_host_addin_unlock();
        if matched {
            let dyn_ptr = dyn_table_get();
            if !dyn_ptr.is_null() {
                let dyn_bytes = dyn_bytes_lookup(&*dyn_ptr, cbuf_bytes(&copied_name));
                if dyn_bytes > entry_size {
                    entry_size = dyn_bytes;
                }
            }
            sift_pg_base::guard::copy_opt(copied_name.as_ptr(), name_out as *mut u8, DSM_NAME_LEN);
            *size_out = entry_size;
        } else {
            *name_out = 0;
        }
        *out_has_more = true;
        SiftStatus::Ok
    }
}

pub unsafe fn sift_rs_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
    out_ptr: &'_ mut *mut c_void,
    err: &'_ mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<*mut c_void, SiftError> = (|| unsafe {
        if !sift_dsm_host_in_tx_non_parallel() {
            let p = dsm_try_impl(name, size, init, false, 0)?;
            if p.is_null() {
                *failed = true;
                sift_dsm_host_log_shortage(name, what, guc, sift_dsm_why(), sift_rs_dsm_why_hint());
            }
            return Ok(p);
        }
        if sift_dsm_host_col_writing() {
            sift_dsm_host_deferred_note(name);
            return Ok(ptr::null_mut());
        }
        let mut msg_buf = [0u8; 256];
        let mut hint_buf = [0u8; 256];
        let (p, sub_failed) = sift_dsm_host_run_attach_subxact(
            name,
            size,
            init,
            what,
            test_fail,
            false,
            msg_buf.as_mut_ptr() as *mut c_char,
            msg_buf.len(),
            hint_buf.as_mut_ptr() as *mut c_char,
            hint_buf.len(),
        )?;
        if sub_failed {
            let hint_ptr = if hint_buf[0] != 0 {
                hint_buf.as_ptr() as *const c_char
            } else {
                ptr::null()
            };
            *failed = true;
            sift_dsm_host_log_shortage(
                name,
                what,
                guc,
                msg_buf.as_ptr() as *const c_char,
                hint_ptr,
            );
            return Ok(ptr::null_mut());
        }
        Ok(p)
    })();
    match res {
        Ok(p) => {
            *out_ptr = p;
            SiftStatus::Ok
        }
        Err(e) => {
            *out_ptr = ptr::null_mut();
            unsafe { write_error(err, &e) }
        }
    }
}

pub unsafe fn sift_rs_dsm_entry(
    i: c_int,
    others_only: bool,
    name_out: *mut *const c_char,
    build_out: *mut *const c_char,
    size_out: *mut u64,
    handle_out: *mut u32,
    users_out: *mut u32,
    out_ok: &'_ mut bool,
    err: &'_ mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ok = false;
        let (d, idx) = match resolve_dsm_slot(dir_segment_get(), i) {
            Ok(Some(v)) => v,
            Ok(None) => return SiftStatus::Ok,
            Err(e) => return write_error(err, &e),
        };
        let ent = &(&*d).ent[idx];
        let handle = ent.handle;
        let mut users = ent.users.load(Ordering::Relaxed) & !DSM_DIR_WARM_BITS;
        if others_only
            && handle != DSM_HANDLE_INVALID
            && !sift_dsm_host_find_mapping(handle).is_null()
        {
            users = users.wrapping_sub(1);
        }
        {
            *name_out = ent.name.as_ptr() as *const c_char;
            *build_out = ent.build.as_ptr() as *const c_char;
            *size_out = ent.size;
            *handle_out = handle;
            *users_out = users;
            *out_ok = true;
        }
        SiftStatus::Ok
    }
}
pub(crate) fn sift_rs_dsm_test_leak_user() -> bool {
    let last = DSM_LOCAL.with(|c| c.borrow().last_held);
    if last.is_null() {
        return false;
    }
    unsafe { &*last }.users.fetch_add(1, Ordering::Relaxed);
    true
}
pub(crate) unsafe fn sift_rs_dsm_test_magic(
    magic: u32,
    was_out: &mut u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let d = match dir_segment_get() {
        Ok(ptr) if ptr.is_null() => return SiftStatus::Ok,
        Ok(ptr) => ptr,
        Err(e) => return unsafe { write_error(err, &e) },
    };
    unsafe {
        let dir = &mut *d;
        *was_out = dir.magic;
        dir.magic = magic;
        *ok_out = true;
    }
    SiftStatus::Ok
}
