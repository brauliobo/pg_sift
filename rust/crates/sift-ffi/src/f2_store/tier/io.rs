//! Live C-ABI cutover replacing `src/col/f2/tier/io.c`, backed by
//! `sift-f2-tier::store` and `sift-f2-tier::wire`.

use crate::f2_store::tier::s3_open::sift_tier_s3_open;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU32, Ordering};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::store::{TierScheme, parse_uri};
use sift_f2_tier::wire::key_ok;

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::f2_store::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_IO, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK,
    SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::ffi_guard;

use crate::f2_store::common::err_from_buf;
use crate::f2_store::common::pg_alloc_cur;

use crate::f2_store::abi::{KEY_SLOT_LEN, LISTING_CAP, SIFT_TIER_CHUNK, SIFT_TIER_ETAG_LEN};

static TMP_SERIAL: AtomicU32 = AtomicU32::new(0);

/// C-ABI mirror of `SiftTierObjInfo` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierObjInfo {
    pub len: u64,
    pub etag: [c_char; SIFT_TIER_ETAG_LEN],
}

const _: () = assert!(size_of::<CTierObjInfo>() == 72);

/// C-ABI mirror of `SiftTierRangeGet` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierRangeGet {
    pub key: *const c_char,
    pub off: u64,
    pub len: u64,
    pub dst: *mut c_void,
}

const _: () = assert!(size_of::<CTierRangeGet>() == 32);

/// C-ABI mirror of `SiftTierListing` (20496 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CTierListing {
    pub cursor: *mut c_void,
    pub n: c_int,
    pub keys: [[c_char; KEY_SLOT_LEN]; LISTING_CAP],
}

const _: () = assert!(size_of::<CTierListing>() == 20496);

/// C-ABI mirror of `SiftTierBackendOps` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CTierBackendOps {
    pub put: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *const c_void,
            *const c_char,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub head: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub get: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            u64,
            u64,
            *mut c_void,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub del:
        Option<unsafe extern "C" fn(*mut CTierBackend, *const c_char, *mut SiftTierErrC) -> c_int>,
    pub list: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *mut CTierListing,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub close: Option<unsafe extern "C" fn(*mut CTierBackend)>,
    pub multipart: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const c_char,
            *const c_void,
            *mut u32,
            *mut u8,
            *mut CTierObjInfo,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub get_batch: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *const CTierRangeGet,
            c_int,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub async_submit: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *mut c_void,
            *const CTierRangeGet,
            *mut c_void,
            *mut *mut c_void,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub async_step: Option<
        unsafe extern "C" fn(
            *mut CTierBackend,
            *mut c_void,
            c_int,
            *mut c_int,
            *mut SiftTierErrC,
        ) -> c_int,
    >,
    pub async_pop:
        Option<unsafe extern "C" fn(*mut CTierBackend, *mut c_void, *mut c_void) -> bool>,
    pub async_cancel: Option<unsafe extern "C" fn(*mut CTierBackend, *mut c_void)>,
}

// SAFETY: `CTierBackendOps` holds only immutable static C function pointers.
unsafe impl Sync for CTierBackendOps {}

/// C-ABI mirror of `SiftTierBackend` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierBackend {
    pub ops: *const c_void,
    pub is_local: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CTierBackend>() == 16);

/// C-ABI mirror of `SiftTierOpen` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierOpen {
    pub uri: *const c_char,
    pub endpoint: *const c_char,
    pub getenv_fn: Option<unsafe extern "C" fn(*const c_char) -> *const c_char>,
    pub curl_soname: *const c_char,
}

const _: () = assert!(size_of::<CTierOpen>() == 32);

/// C-ABI mirror of `FileBe` (backend header + NUL-terminated root directory).
#[repr(C)]
#[derive(Debug)]
pub struct CFileBe {
    pub base: CTierBackend,
    pub dir: [u8; 480],
}

struct FileListCursor {
    iter: fs::ReadDir,
}

use crate::f2_store::tier::policy::op_dispatch::{
    sift_r3_tier_file_ops, sift_r3_tier_src_len, sift_r3_tier_src_read_try,
};

fn cstr_to_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

fn file_be_dir(be: *const CTierBackend) -> String {
    // SAFETY: `be` points to a `CFileBe` allocated by `sift_rs_tier_file_open`.
    let fb = unsafe { &*be.cast::<CFileBe>() };
    let end = fb.dir.iter().position(|&b| b == 0).unwrap_or(fb.dir.len());
    String::from_utf8_lossy(&fb.dir[..end]).into_owned()
}

fn join_object_path(dir: &str, key: &str) -> Option<String> {
    if !key_ok(key) {
        return None;
    }
    let full = format!("{dir}/{key}");
    if full.len() >= 1024 {
        return None;
    }
    Some(full)
}

fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(f) = File::open(parent)
    {
        let _ = f.sync_all();
    }
}

fn fill_etag(meta: &fs::Metadata, info: &mut CTierObjInfo) {
    info.len = meta.len();
    let tag = format!(
        "f{:x}-{:x}-{:x}",
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec()
    );
    info.etag = [0; SIFT_TIER_ETAG_LEN];
    let bytes = tag.as_bytes();
    let n = bytes.len().min(SIFT_TIER_ETAG_LEN - 1);
    for (dst, &b) in info.etag[..n].iter_mut().zip(&bytes[..n]) {
        *dst = b as c_char;
    }
}

fn map_io_err_code(e: &std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::NotFound {
        SIFT_TIER_E_NOT_FOUND
    } else {
        SIFT_TIER_E_IO
    }
}

/// Validates an object key against the tiering key alphabet and length bounds.
///
/// # Safety
/// `key` must be a valid NUL-terminated C string.
pub(crate) unsafe fn sift_tier_key_ok(key: *const c_char) -> bool {
    cstr_to_str(key).is_some_and(key_ok)
}

/// Validates a tier location URI (`file:///...`, `s3://...`, `r2://...`).
///
/// # Safety
/// `uri` may be null or a valid NUL-terminated C string; `err` may be null or writable.
pub(crate) unsafe fn sift_tier_uri_check(uri: *const c_char, err: *mut SiftTierErrC) -> c_int {
    let Some(s) = cstr_to_str(uri) else {
        // SAFETY: `err` is null or writable.
        return unsafe {
            write_tier_err(err, SIFT_TIER_E_ARG, "the location is missing or too long")
        };
    };
    match parse_uri(s) {
        Ok(_) => SIFT_TIER_OK,
        Err(e) => {
            // SAFETY: `err` is null or writable.
            unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) }
        }
    }
}

/// Closes a listing cursor (Rust `FileListCursor` for local backends, `pfree` for S3).
///
/// # Safety
/// `be` and `page` must be valid.
pub(crate) unsafe fn sift_tier_list_close(be: *mut CTierBackend, page: *mut CTierListing) {
    // SAFETY: `be` and `page` are valid per caller contract.
    let (b, p) = unsafe { (&*be, &mut *page) };
    if !p.cursor.is_null() {
        if b.is_local {
            // SAFETY: `p.cursor` was created via `Box::into_raw` in `sift_rs_tier_file_list`.
            drop(unsafe { Box::from_raw(p.cursor.cast::<FileListCursor>()) });
        } else {
            // SAFETY: S3 listing cursor is a PG `palloc`'d string.
            unsafe { sift_host_free(p.cursor) };
        }
        p.cursor = ptr::null_mut();
    }
}

/// `file://` backend PUT called via `SIFT_RS_CALL` so `src->read` errors propagate safely.
///
/// # Safety
/// All pointers must be valid per `SiftTierBackendOps.put` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tier_file_put(
    be: *mut CTierBackend,
    key: *const c_char,
    src: *const c_void,
    _sha256_hex: *const c_char,
    info: *mut CTierObjInfo,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dir = file_be_dir(be);
        let key_s = cstr_to_str(key).unwrap_or("");
        let Some(path_s) = join_object_path(&dir, key_s) else {
            // SAFETY: `tier_err` and `rc_out` are valid.
            unsafe {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    &format!("{key_s} is not an object name"),
                ));
            }
            return Ok(());
        };
        let path = Path::new(&path_s);
        if let Some(parent) = path.parent()
            && let Err(e) = DirBuilder::new().recursive(true).mode(0o700).create(parent)
        {
            // SAFETY: `tier_err` and `rc_out` are valid.
            unsafe {
                rc_out.write(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("the directory of object {key_s} cannot be made: {e}"),
                ));
            }
            return Ok(());
        }
        let seq = TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp_s = format!("{path_s}.tmp.{}.{seq}", std::process::id());
        let mut f = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_s)
        {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: `tier_err` and `rc_out` are valid.
                unsafe {
                    rc_out.write(write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        &format!("{tmp_s} cannot be created: {e}"),
                    ));
                }
                return Ok(());
            }
        };
        // SAFETY: reads `src->len` without throwing.
        let total = unsafe { sift_r3_tier_src_len(src) };
        let mut buf = vec![0u8; SIFT_TIER_CHUNK.min(total.max(1)) as usize];
        let mut off = 0u64;
        let mut rc = SIFT_TIER_OK;
        while off < total && rc == SIFT_TIER_OK {
            let n = SIFT_TIER_CHUNK.min(total - off);
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `sift_r3_tier_src_read_try` catches PG errors via `SIFT_HOST_TRY`.
            let st =
                unsafe { sift_r3_tier_src_read_try(src, off, n, buf.as_mut_ptr().cast(), &mut eb) };
            if st != SiftStatus::Ok {
                drop(f);
                let _ = fs::remove_file(&tmp_s);
                return Err(err_from_buf(st, &eb));
            }
            if let Err(e) = f.write_all(&buf[..(n as usize)]) {
                // SAFETY: `tier_err` is null or writable.
                rc = unsafe {
                    write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        &format!("writing {tmp_s} failed: {e}"),
                    )
                };
                break;
            }
            off += n;
        }
        let mut meta_opt = None;
        if rc == SIFT_TIER_OK {
            match f.sync_all().and_then(|()| f.metadata()) {
                Ok(m) => meta_opt = Some(m),
                Err(e) => {
                    // SAFETY: `tier_err` is null or writable.
                    rc = unsafe {
                        write_tier_err(
                            tier_err,
                            SIFT_TIER_E_IO,
                            &format!("{tmp_s} cannot be synced: {e}"),
                        )
                    };
                }
            }
        }
        drop(f);
        if rc == SIFT_TIER_OK
            && let Err(e) = fs::rename(&tmp_s, path)
        {
            // SAFETY: `tier_err` is null or writable.
            rc = unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("{tmp_s} cannot be renamed into place: {e}"),
                )
            };
        }
        if rc != SIFT_TIER_OK {
            let _ = fs::remove_file(&tmp_s);
        } else {
            sync_parent_dir(path);
            if let Some(m) = meta_opt {
                // SAFETY: `info` is valid writable storage.
                fill_etag(&m, unsafe { &mut *info });
            }
        }
        // SAFETY: `rc_out` is valid writable storage.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}

fn resolve_file_obj<'a>(
    be: *mut CTierBackend,
    key: *const c_char,
    err: *mut SiftTierErrC,
) -> Result<(String, &'a str), c_int> {
    let dir = file_be_dir(be);
    let key_s = cstr_to_str(key).unwrap_or("");
    let Some(path_s) = join_object_path(&dir, key_s) else {
        // SAFETY: `err` is null or writable.
        return Err(unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_ARG,
                &format!("{key_s} is not an object name"),
            )
        });
    };
    Ok((path_s, key_s))
}

/// `file://` backend HEAD.
///
/// # Safety
/// Pointers must be valid per `SiftTierBackendOps.head`.
pub(crate) unsafe extern "C" fn sift_r3_file_head(
    be: *mut CTierBackend,
    key: *const c_char,
    info: *mut CTierObjInfo,
    err: *mut SiftTierErrC,
) -> c_int {
    let (path_s, key_s) = match resolve_file_obj(be, key, err) {
        Ok(v) => v,
        Err(rc) => return rc,
    };
    match fs::metadata(&path_s) {
        Ok(m) => {
            // SAFETY: `info` is valid writable storage.
            fill_etag(&m, unsafe { &mut *info });
            SIFT_TIER_OK
        }
        Err(e) => {
            // SAFETY: `err` is null or writable.
            unsafe { write_tier_err(err, map_io_err_code(&e), &format!("object {key_s}: {e}")) }
        }
    }
}

fn read_exact_at(f: &File, key_s: &str, off: u64, dst: &mut [u8], err: *mut SiftTierErrC) -> c_int {
    let mut got = 0usize;
    while got < dst.len() {
        match f.read_at(&mut dst[got..], off + got as u64) {
            Ok(0) => {
                // SAFETY: `err` is null or writable.
                return unsafe {
                    write_tier_err(
                        err,
                        SIFT_TIER_E_CORRUPT,
                        &format!("object {key_s} ends before byte {}", off + got as u64),
                    )
                };
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // SAFETY: `err` is null or writable.
                return unsafe {
                    write_tier_err(err, SIFT_TIER_E_IO, &format!("reading object {key_s}: {e}"))
                };
            }
        }
    }
    SIFT_TIER_OK
}

/// `file://` backend Range GET.
///
/// # Safety
/// Pointers must be valid per `SiftTierBackendOps.get`.
pub(crate) unsafe extern "C" fn sift_r3_file_get(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    let (path_s, key_s) = match resolve_file_obj(be, key, err) {
        Ok(v) => v,
        Err(rc) => return rc,
    };
    let f = match File::open(&path_s) {
        Ok(f) => f,
        Err(e) => {
            // SAFETY: `err` is null or writable.
            return unsafe {
                write_tier_err(err, map_io_err_code(&e), &format!("object {key_s}: {e}"))
            };
        }
    };
    if len == 0 {
        return SIFT_TIER_OK;
    }
    // SAFETY: `dst` holds `len` writable bytes per caller contract.
    let buf = unsafe { slice::from_raw_parts_mut(dst.cast::<u8>(), len as usize) };
    read_exact_at(&f, key_s, off, buf, err)
}

/// `file://` backend DELETE.
///
/// # Safety
/// Pointers must be valid per `SiftTierBackendOps.del`.
pub(crate) unsafe extern "C" fn sift_r3_file_del(
    be: *mut CTierBackend,
    key: *const c_char,
    err: *mut SiftTierErrC,
) -> c_int {
    let (path_s, key_s) = match resolve_file_obj(be, key, err) {
        Ok(v) => v,
        Err(rc) => return rc,
    };
    if let Err(e) = fs::remove_file(&path_s)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        // SAFETY: `err` is null or writable.
        return unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_IO,
                &format!("deleting object {key_s}: {e}"),
            )
        };
    }
    sync_parent_dir(Path::new(&path_s));
    SIFT_TIER_OK
}

/// `file://` backend LIST (called via `SIFT_RS_CALL` for interrupt checks).
///
/// # Safety
/// Pointers must be valid per `SiftTierBackendOps.list`.
pub(crate) unsafe fn sift_rs_tier_file_list(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dir_root = file_be_dir(be);
        let pref_s = cstr_to_str(prefix).unwrap_or("");
        // SAFETY: `page` is valid writable storage.
        let p = unsafe { &mut *page };
        p.n = 0;
        let dpart = pref_s.rfind('/').map_or("", |idx| &pref_s[..idx]);
        let scan_dir = format!("{dir_root}/{dpart}");
        if p.cursor.is_null() {
            match fs::read_dir(&scan_dir) {
                Ok(iter) => {
                    p.cursor = Box::into_raw(Box::new(FileListCursor { iter })).cast();
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // SAFETY: `rc_out` is writable.
                    unsafe { rc_out.write(SIFT_TIER_OK) };
                    return Ok(());
                }
                Err(e) => {
                    // SAFETY: `tier_err` and `rc_out` are valid.
                    unsafe {
                        rc_out.write(write_tier_err(
                            tier_err,
                            SIFT_TIER_E_IO,
                            &format!("listing {pref_s}: {e}"),
                        ));
                    }
                    return Ok(());
                }
            }
        }
        while (p.n as usize) < LISTING_CAP {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: checks PG interrupts under `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_check_interrupts(&mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: closes cursor cleanly before returning error.
                unsafe { sift_tier_list_close(be, page) };
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: `p.cursor` is a valid `FileListCursor`.
            let cur = unsafe { &mut *p.cursor.cast::<FileListCursor>() };
            match cur.iter.next() {
                None => {
                    // SAFETY: closes cursor on EOF.
                    unsafe { sift_tier_list_close(be, page) };
                    // SAFETY: `rc_out` is writable.
                    unsafe { rc_out.write(SIFT_TIER_OK) };
                    return Ok(());
                }
                Some(Err(e)) => {
                    // SAFETY: closes cursor on error.
                    unsafe { sift_tier_list_close(be, page) };
                    // SAFETY: `tier_err` and `rc_out` are valid.
                    unsafe {
                        rc_out.write(write_tier_err(
                            tier_err,
                            SIFT_TIER_E_IO,
                            &format!("listing {pref_s}: {e}"),
                        ));
                    }
                    return Ok(());
                }
                Some(Ok(ent)) => {
                    let name = ent.file_name();
                    let Some(name_s) = name.to_str() else {
                        continue;
                    };
                    if name_s.starts_with('.') {
                        continue;
                    }
                    let full_key = if dpart.is_empty() {
                        name_s.to_owned()
                    } else {
                        format!("{dpart}/{name_s}")
                    };
                    if full_key.starts_with(pref_s) && key_ok(&full_key) {
                        let slot = &mut p.keys[p.n as usize];
                        slot.fill(0);
                        let kb = full_key.as_bytes();
                        let n = kb.len().min(KEY_SLOT_LEN - 1);
                        for (dst, &b) in slot[..n].iter_mut().zip(&kb[..n]) {
                            *dst = b as c_char;
                        }
                        p.n += 1;
                    }
                }
            }
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(SIFT_TIER_OK) };
        Ok(())
    })
}

/// `file://` backend batched Range GET.
///
/// # Safety
/// `gets` holds `n` entries; `be` and `err` valid.
pub(crate) unsafe extern "C" fn sift_r3_file_get_batch(
    be: *mut CTierBackend,
    gets: *const CTierRangeGet,
    n: c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    if n <= 0 || gets.is_null() {
        return SIFT_TIER_OK;
    }
    let dir = file_be_dir(be);
    // SAFETY: `gets` holds `n` valid entries.
    let items = unsafe { slice::from_raw_parts(gets, n as usize) };
    let mut cur_key = String::new();
    let mut cur_file: Option<File> = None;
    for g in items {
        let key_s = cstr_to_str(g.key).unwrap_or("");
        if cur_file.is_none() || cur_key != key_s {
            drop(cur_file.take());
            let Some(path_s) = join_object_path(&dir, key_s) else {
                // SAFETY: `err` is null or writable.
                return unsafe {
                    write_tier_err(
                        err,
                        SIFT_TIER_E_ARG,
                        &format!("{key_s} is not an object name"),
                    )
                };
            };
            match File::open(&path_s) {
                Ok(f) => {
                    cur_file = Some(f);
                    cur_key.clear();
                    cur_key.push_str(key_s);
                }
                Err(e) => {
                    // SAFETY: `err` is null or writable.
                    return unsafe {
                        write_tier_err(err, map_io_err_code(&e), &format!("object {key_s}: {e}"))
                    };
                }
            }
        }
        if g.len == 0 {
            continue;
        }
        if let Some(ref f) = cur_file {
            // SAFETY: `g.dst` holds `g.len` writable bytes.
            let buf = unsafe { slice::from_raw_parts_mut(g.dst.cast::<u8>(), g.len as usize) };
            let st = read_exact_at(f, key_s, g.off, buf, err);
            if st != SIFT_TIER_OK {
                return st;
            }
        }
    }
    SIFT_TIER_OK
}

/// `file://` backend close.
///
/// # Safety
/// `be` was allocated in PG memory context by `sift_rs_tier_open`.
pub(crate) unsafe extern "C" fn sift_r3_file_close(be: *mut CTierBackend) {
    // SAFETY: `be` was allocated via `sift_host_alloc`.
    unsafe { sift_host_free(be.cast()) };
}

/// Opens a `file://`, `s3://`, or `r2://` tiering backend (called via `SIFT_RS_CALL`).
///
/// # Safety
/// `o` must be valid; `tier_err` and `out_be` valid.
pub(crate) unsafe fn sift_rs_tier_open(
    o: *const CTierOpen,
    tier_err: *mut SiftTierErrC,
    out_be: *mut *mut CTierBackend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_be` is writable.
        unsafe { out_be.write(ptr::null_mut()) };
        // SAFETY: `o` is valid per caller contract.
        let open_ref = unsafe { &*o };
        let Some(uri_s) = cstr_to_str(open_ref.uri) else {
            // SAFETY: `tier_err` is null or writable.
            unsafe {
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_ARG,
                    "the location is missing or too long",
                );
            }
            return Ok(());
        };
        let parsed = match parse_uri(uri_s) {
            Ok(u) => u,
            Err(e) => {
                // SAFETY: `tier_err` is null or writable.
                unsafe {
                    let _ = write_tier_err(tier_err, map_tier_status(e.status), &e.msg);
                }
                return Ok(());
            }
        };
        if parsed.scheme == TierScheme::File {
            if let Err(e) = DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&parsed.path)
            {
                // SAFETY: `tier_err` is null or writable.
                unsafe {
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        &format!("the directory {} cannot be made: {e}", parsed.path),
                    );
                }
                return Ok(());
            }
            let raw = pg_alloc_cur(size_of::<CFileBe>(), true)?.cast::<CFileBe>();
            // SAFETY: `raw` is valid zeroed `CFileBe` storage.
            let fb = unsafe { &mut *raw };
            let pb = parsed.path.as_bytes();
            let n = pb.len().min(fb.dir.len() - 1);
            fb.dir[..n].copy_from_slice(&pb[..n]);
            fb.base.ops = sift_r3_tier_file_ops();
            fb.base.is_local = true;
            // SAFETY: `out_be` is writable.
            unsafe { out_be.write(&raw mut fb.base) };
            return Ok(());
        }
        let mut b_buf = [0u8; 64];
        let mut p_buf = [0u8; 480];
        let bb = parsed.bucket.as_bytes();
        b_buf[..bb.len().min(63)].copy_from_slice(&bb[..bb.len().min(63)]);
        let pb = parsed.path.as_bytes();
        p_buf[..pb.len().min(479)].copy_from_slice(&pb[..pb.len().min(479)]);
        // SAFETY: `sift_tier_s3_open` never throws (returns NULL + SiftTierErr).
        let s3 = unsafe {
            sift_tier_s3_open(
                o,
                parsed.scheme == TierScheme::R2,
                b_buf.as_ptr().cast(),
                p_buf.as_ptr().cast(),
                tier_err,
            )
        };
        // SAFETY: `out_be` is writable.
        unsafe { out_be.write(s3) };
        Ok(())
    })
}
