use core::ffi::{CStr, c_char};
use std::sync::OnceLock;

use super::abi::mysql_real_data_home;
use crate::SERVER_VERSION;

unsafe extern "C" {
    fn dlsym(handle: *mut c_char, name: *const c_char) -> *const c_char;
}

/// A text of the server; `None` for a null pointer.
///
/// # Safety
/// A pointer that is not null points to bytes with a zero at their end, which do not change during the call.
pub(super) unsafe fn text(at: *const c_char) -> Option<String> {
    // SAFETY: the caller's promise.
    (!at.is_null()).then(|| unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned())
}

/// The data directory of the server, with a slash at its end.
pub fn data_home() -> String {
    // SAFETY: the server fills this array before it loads a library and never changes it.
    unsafe { text((&raw const mysql_real_data_home).cast()) }.unwrap_or_default()
}

fn running_version() -> Option<String> {
    // SAFETY: a null handle searches the whole process; the symbol is an array that never changes.
    unsafe { text(dlsym(core::ptr::null_mut(), c"server_version".as_ptr())) }
}

/// `major.minor` of a version text.
fn series(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    let mut number = || parts.next()?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok();
    Some((number()?, number()?))
}

/// Why this library cannot run here: a server of another series may lay out its structures differently.
pub(super) fn wrong_series() -> Option<String> {
    static REFUSAL: OnceLock<Option<String>> = OnceLock::new();
    REFUSAL.get_or_init(|| series_error(SERVER_VERSION, &running_version()?)).clone()
}

fn series_error(built: &str, running: &str) -> Option<String> {
    let differs = series(running).is_some_and(|now| Some(now) != series(built));
    differs.then(|| {
        format!(
            "sift: libsift_udf.so was built for MariaDB {built}, this server is {running}: rebuild it against the headers of \
             this server"
        )
    })
}
