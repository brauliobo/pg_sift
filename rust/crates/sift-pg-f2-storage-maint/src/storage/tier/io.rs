use crate::c::{sift_host_check_interrupts, sift_host_free};
use crate::f2::storage::abi::{LISTING_CAP, SIFT_TIER_CHUNK, SIFT_TIER_ETAG_LEN};
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_CORRUPT, SIFT_TIER_E_IO, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK, SiftTierErrC,
    map_tier_status, write_tier_err,
};
use crate::f2::storage::tier::policy::op_dispatch::CTierSrc;
use crate::f2::storage::tier::s3_open::sift_tier_s3_open;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_f2_tier::chunk_cache::RangeGet;
use sift_f2_tier::store::{TierScheme, parse_uri};
use sift_f2_tier::wire::key_ok;
use sift_host::SiftError;
use std::fs;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
static TMP_SERIAL: AtomicU32 = AtomicU32::new(0);
/// C-ABI mirror of `SiftTierObjInfo` (72 bytes).
#[derive(Copy, Clone, Debug)]
pub struct CTierObjInfo {
    pub len: u64,
    pub etag: [c_char; SIFT_TIER_ETAG_LEN],
}
impl Default for CTierObjInfo {
    fn default() -> Self {
        Self { len: 0, etag: [0; SIFT_TIER_ETAG_LEN] }
    }
}
/// Where the next page of a listing starts.
#[derive(Debug, Default)]
pub(crate) enum ListCursor {
    #[default]
    Start,
    Dir(fs::ReadDir),
    Token(String),
}
/// A page of object names, and the cursor to the next one when there is more.
#[derive(Debug, Default)]
pub struct Listing {
    pub(crate) cursor: ListCursor,
    pub keys: Vec<String>,
}
impl Listing {
    pub fn has_more(&self) -> bool {
        !matches!(self.cursor, ListCursor::Start)
    }
}
/// The first field of [`CFileBe`] and of the S3 backend: which of the two a handle is.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierBackend {
    pub is_local: bool,
}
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
use sift_pg_base::guard::opt_cstr;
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
fn obj_info(meta: &fs::Metadata) -> CTierObjInfo {
    let mut info = CTierObjInfo { len: meta.len(), ..CTierObjInfo::default() };
    let tag = format!("f{:x}-{:x}-{:x}", meta.len(), meta.mtime(), meta.mtime_nsec());
    let bytes = tag.as_bytes();
    let n = bytes.len().min(SIFT_TIER_ETAG_LEN - 1);
    for (dst, &b) in info.etag[..n].iter_mut().zip(&bytes[..n]) {
        *dst = b as c_char;
    }
    info
}
fn map_io_err_code(e: &std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::NotFound { SIFT_TIER_E_NOT_FOUND } else { SIFT_TIER_E_IO }
}
pub(crate) unsafe fn sift_tier_key_ok(key: *const c_char) -> bool {
    unsafe { opt_cstr(key) }.is_some_and(key_ok)
}
pub(crate) unsafe fn sift_tier_uri_check(uri: *const c_char, err: &mut SiftTierErrC) -> c_int {
    unsafe {
        let Some(s) = opt_cstr(uri) else {
            return write_tier_err(err, SIFT_TIER_E_ARG, "the location is missing or too long");
        };
        match parse_uri(s) {
            Ok(_) => SIFT_TIER_OK,
            Err(e) => write_tier_err(err, map_tier_status(e.status), &e.msg),
        }
    }
}
fn read_exact_at(f: &File, key_s: &str, off: u64, dst: &mut [u8], err: &mut SiftTierErrC) -> c_int {
    let mut cur_off = off;
    let mut rem = dst;
    while !rem.is_empty() {
        match f.read_at(rem, cur_off) {
            Ok(0) => {
                return write_tier_err(err, SIFT_TIER_E_CORRUPT, &format!("object {key_s} ends before byte {cur_off}"));
            }
            Ok(n) => {
                cur_off += n as u64;
                rem = &mut rem[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return write_tier_err(err, SIFT_TIER_E_IO, &format!("reading object {key_s}: {e}"));
            }
        }
    }
    SIFT_TIER_OK
}
fn not_a_name(key: &str, err: &mut SiftTierErrC) -> c_int {
    write_tier_err(err, SIFT_TIER_E_ARG, &format!("{key} is not an object name"))
}
fn failed(key: &str, e: &std::io::Error, err: &mut SiftTierErrC) -> c_int {
    write_tier_err(err, map_io_err_code(e), &format!("object {key}: {e}"))
}
impl CFileBe {
    fn root(&self) -> std::borrow::Cow<'_, str> {
        let end = self.dir.iter().position(|&b| b == 0).unwrap_or(self.dir.len());
        String::from_utf8_lossy(&self.dir[..end])
    }
    fn path(&self, key: &str) -> Option<String> {
        join_object_path(&self.root(), key)
    }
    pub(crate) fn head(&self, key: &str, err: &mut SiftTierErrC) -> (c_int, CTierObjInfo) {
        let rc = match self.path(key).map(fs::metadata) {
            Some(Ok(m)) => return (SIFT_TIER_OK, obj_info(&m)),
            Some(Err(e)) => failed(key, &e, err),
            None => not_a_name(key, err),
        };
        (rc, CTierObjInfo::default())
    }
    pub(crate) fn get(&self, key: &str, off: u64, dst: &mut [u8], err: &mut SiftTierErrC) -> c_int {
        match self.path(key).map(File::open) {
            Some(Ok(f)) => read_exact_at(&f, key, off, dst, err),
            Some(Err(e)) => failed(key, &e, err),
            None => not_a_name(key, err),
        }
    }
    pub(crate) fn get_batch(&self, gets: &mut [RangeGet<'_>], err: &mut SiftTierErrC) -> c_int {
        let mut open: Option<(&str, File)> = None;
        for g in gets {
            if open.as_ref().is_none_or(|(key, _)| *key != g.key) {
                open = match self.path(g.key).map(File::open) {
                    Some(Ok(f)) => Some((g.key, f)),
                    Some(Err(e)) => return failed(g.key, &e, err),
                    None => return not_a_name(g.key, err),
                };
            }
            if let Some((_, f)) = &open {
                let rc = read_exact_at(f, g.key, g.off, g.dst, err);
                if rc != SIFT_TIER_OK {
                    return rc;
                }
            }
        }
        SIFT_TIER_OK
    }
    pub(crate) fn del(&self, key: &str, err: &mut SiftTierErrC) -> c_int {
        let Some(path) = self.path(key) else {
            return not_a_name(key, err);
        };
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return write_tier_err(err, SIFT_TIER_E_IO, &format!("deleting object {key}: {e}"));
        }
        sync_parent_dir(Path::new(&path));
        SIFT_TIER_OK
    }
    /// # Safety
    /// `src.read` reads every range below `src.len` with `src.arg`.
    pub(crate) unsafe fn put(
        &self,
        key: &str,
        src: &CTierSrc,
        err: &mut SiftTierErrC,
    ) -> Result<(c_int, CTierObjInfo), SiftError> {
        let none = CTierObjInfo::default();
        let Some(path_s) = self.path(key) else {
            return Ok((not_a_name(key, err), none));
        };
        let path = Path::new(&path_s);
        if let Some(parent) = path.parent()
            && let Err(e) = DirBuilder::new().recursive(true).mode(0o700).create(parent)
        {
            let msg = format!("the directory of object {key} cannot be made: {e}");
            return Ok((write_tier_err(err, SIFT_TIER_E_IO, &msg), none));
        }
        let seq = TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp_s = format!("{path_s}.tmp.{}.{seq}", std::process::id());
        let f = match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp_s) {
            Ok(f) => f,
            Err(e) => {
                return Ok((write_tier_err(err, SIFT_TIER_E_IO, &format!("{tmp_s} cannot be created: {e}")), none));
            }
        };
        // SAFETY: the caller's promise about `src` is passed on.
        let written = unsafe { copy_source(f, src, &tmp_s) };
        let moved = written.map(|w| {
            w.and_then(|m| {
                fs::rename(&tmp_s, path).map_err(|e| format!("{tmp_s} cannot be renamed into place: {e}"))?;
                Ok(m)
            })
        });
        if !matches!(moved, Ok(Ok(_))) {
            let _ = fs::remove_file(&tmp_s);
        }
        Ok(match moved? {
            Ok(m) => {
                sync_parent_dir(path);
                (SIFT_TIER_OK, obj_info(&m))
            }
            Err(msg) => (write_tier_err(err, SIFT_TIER_E_IO, &msg), none),
        })
    }
    pub(crate) fn list(&self, prefix: &str, page: &mut Listing, err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
        page.keys.clear();
        let dpart = prefix.rfind('/').map_or("", |idx| &prefix[..idx]);
        let mut entries = match core::mem::take(&mut page.cursor) {
            ListCursor::Dir(entries) => entries,
            _ => match fs::read_dir(format!("{}/{dpart}", self.root())) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SIFT_TIER_OK),
                Err(e) => return Ok(write_tier_err(err, SIFT_TIER_E_IO, &format!("listing {prefix}: {e}"))),
            },
        };
        while page.keys.len() < LISTING_CAP {
            // SAFETY: the call is guarded and takes no argument.
            unsafe { sift_pg_base::host_result!(sift_host_check_interrupts()) }?;
            let name = match entries.next() {
                None => return Ok(SIFT_TIER_OK),
                Some(Err(e)) => return Ok(write_tier_err(err, SIFT_TIER_E_IO, &format!("listing {prefix}: {e}"))),
                Some(Ok(ent)) => ent.file_name(),
            };
            let Some(name_s) = name.to_str().filter(|n| !n.starts_with('.')) else {
                continue;
            };
            let key = if dpart.is_empty() { name_s.to_owned() } else { format!("{dpart}/{name_s}") };
            if key.starts_with(prefix) && key_ok(&key) {
                page.keys.push(key);
            }
        }
        page.cursor = ListCursor::Dir(entries);
        Ok(SIFT_TIER_OK)
    }
}
/// Writes the source into `f` and syncs it. The inner error is one of the file.
///
/// # Safety
/// `src.read` reads every range below `src.len` with `src.arg`.
unsafe fn copy_source(mut f: File, src: &CTierSrc, name: &str) -> Result<Result<fs::Metadata, String>, SiftError> {
    let mut buf = vec![0u8; SIFT_TIER_CHUNK.min(src.len.max(1)) as usize];
    for off in (0..src.len).step_by(SIFT_TIER_CHUNK as usize) {
        let piece = &mut buf[..SIFT_TIER_CHUNK.min(src.len - off) as usize];
        // SAFETY: the range is below `src.len`.
        unsafe { src.fill(off, piece)? };
        if let Err(e) = f.write_all(piece) {
            return Ok(Err(format!("writing {name} failed: {e}")));
        }
    }
    Ok(f.sync_all().and_then(|()| f.metadata()).map_err(|e| format!("{name} cannot be synced: {e}")))
}
pub(crate) unsafe fn sift_r3_file_close(be: *mut CTierBackend) {
    unsafe { sift_host_free(be) };
}
pub(crate) unsafe fn sift_rs_tier_open(
    o: &CTierOpen,
    tier_err: &mut SiftTierErrC,
    out_be: *mut *mut CTierBackend,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        out_be.write(ptr::null_mut());
        let open_ref = &*o;
        let Some(uri_s) = opt_cstr(open_ref.uri) else {
            {
                let _ = write_tier_err(tier_err, SIFT_TIER_E_ARG, "the location is missing or too long");
            }
            return Ok(());
        };
        let parsed = match parse_uri(uri_s) {
            Ok(u) => u,
            Err(e) => {
                {
                    let _ = write_tier_err(tier_err, map_tier_status(e.status), &e.msg);
                }
                return Ok(());
            }
        };
        if parsed.scheme == TierScheme::File {
            if let Err(e) = DirBuilder::new().recursive(true).mode(0o700).create(&parsed.path) {
                {
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        &format!("the directory {} cannot be made: {e}", parsed.path),
                    );
                }
                return Ok(());
            }
            let raw = pg_alloc_cur(size_of::<CFileBe>(), true)?.cast::<CFileBe>();
            let fb = &mut *raw;
            let pb = parsed.path.as_bytes();
            let n = pb.len().min(fb.dir.len() - 1);
            fb.dir[..n].copy_from_slice(&pb[..n]);
            fb.base.is_local = true;
            out_be.write(raw.cast());
            return Ok(());
        }
        let mut b_buf = [0u8; 64];
        let mut p_buf = [0u8; 480];
        let bb = parsed.bucket.as_bytes();
        b_buf[..bb.len().min(63)].copy_from_slice(&bb[..bb.len().min(63)]);
        let pb = parsed.path.as_bytes();
        p_buf[..pb.len().min(479)].copy_from_slice(&pb[..pb.len().min(479)]);
        let s3 = sift_tier_s3_open(
            o,
            parsed.scheme == TierScheme::R2,
            b_buf.as_ptr().cast(),
            p_buf.as_ptr().cast(),
            tier_err,
        );
        out_be.write(s3);
        Ok(())
    }
}
