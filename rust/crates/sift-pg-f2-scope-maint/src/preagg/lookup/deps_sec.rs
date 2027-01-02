use core::ffi::{c_char, c_void};
use core::ptr;
use sift_f2_part::rdep::RdepDir;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::check_deps_section;

crate::scope::store::pg::pg_safe_fns! {
    /// Null when the reverse dependency directory is sound.
    pub(super) rdep_damage(data: *const u8, len: u64, header_only: bool) -> *const c_char => { let bytes = { opt_slice(data, len as usize) }; let dir = if header_only { RdepDir::open(bytes) } else { RdepDir::open_checked(bytes) }; dir.err().map_or(ptr::null(), |damage| damage.0.as_ptr()) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_sec_validate(sec: *const c_void, len: u64, ngranules: u32) -> *const c_char {
    unsafe { sift_deps_sec_validate_spec(sec, len, ngranules, 0) }
}
pub unsafe extern "C" fn sift_deps_sec_validate_spec(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char {
    let bytes = unsafe { opt_slice(sec.cast(), len as usize) };
    check_deps_section(bytes, ngranules, expected_spec).err().map_or(ptr::null(), |damage| damage.as_ptr())
}
