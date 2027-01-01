//! Named faults for tests. `sift.test_callback_fault = 'name'` makes the callback `name` panic; `'stop:name'` ends the
//! process there, as a termination request does; `'?'` writes the path of every callback that runs to the server log,
//! once for each process.

/// Panics here when the test setting names the enclosing function. Release libraries contain nothing of it.
#[macro_export]
macro_rules! fault_point {
    () => {{
        fn here() {}
        $crate::fault::visit(::core::any::type_name_of_val(&here));
    }};
}

#[cfg(not(feature = "testing"))]
#[inline(always)]
pub fn visit(_path: &'static str) {}

#[cfg(feature = "testing")]
pub use armed::{SETTING, visit};

#[cfg(feature = "testing")]
mod armed {
    use crate::pg::error::check_interrupts;
    use crate::pg::externs::{MyProcPid, SIGTERM, kill};
    use core::ffi::c_char;
    use core::sync::atomic::{AtomicPtr, Ordering};
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::sync::{Mutex, PoisonError};

    /// The text of the setting, which PostgreSQL stores.
    pub static SETTING: AtomicPtr<c_char> = AtomicPtr::new(core::ptr::null_mut());
    static SEEN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

    #[inline]
    pub fn visit(path: &'static str) {
        let name = SETTING.load(Ordering::Relaxed);
        // SAFETY: null or the text of the setting, which changes only between the statements of the backend. A stop
        // request is what another backend sends, and the interrupt check takes it here.
        unsafe {
            if !name.is_null() && *name != 0 {
                let name = crate::guard::cstr_or_empty(name);
                match name.strip_prefix("stop:") {
                    None => visit_named(name, path),
                    Some(at) if names(path, at) => {
                        kill(MyProcPid, SIGTERM);
                        if let Err(error) = check_interrupts() {
                            log(&format!("the stop at {at} was not taken: {error}"));
                        }
                    }
                    Some(_) => {}
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn visit_named(name: &str, path: &'static str) {
        if name == "?" {
            if SEEN.lock().unwrap_or_else(PoisonError::into_inner).insert(path) {
                log(&format!("callback {path}"));
            }
        } else if names(path, name) {
            let text = format!("injected fault in {name}");
            log(&text);
            std::panic::panic_any(text);
        }
    }

    fn names(path: &str, name: &str) -> bool {
        path.split("::").any(|part| part == name)
    }

    fn log(text: &str) {
        let _ = writeln!(std::io::stderr(), "sift: {text} [{}]", std::process::id());
    }
}
