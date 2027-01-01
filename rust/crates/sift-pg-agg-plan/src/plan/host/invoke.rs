/// Call a typed C callback or named C function and catch a PostgreSQL error.
macro_rules! caught {
    ($f:expr $(, $a:expr)* $(,)?) => {
        $crate::plan::host::pg::try_pg(|| {
            // SAFETY: `$f` is a live callback of the declared type, and the arguments match that ABI.
            #[allow(unused_unsafe)]
            unsafe {
                ($f)($($a),*)
            }
        })
    };
}
pub(crate) use caught;

pub(crate) fn need<T>(f: Option<T>, what: &'static str) -> Result<T, sift_host::SiftError> {
    f.ok_or_else(|| sift_host::SiftError::invariant(what))
}

pub(crate) fn live_ref<T>(p: Option<core::ptr::NonNull<T>>) -> Option<&'static T> {
    // SAFETY: callers pass a live ABI record or null.
    match p {
        Some(p) => Some(unsafe { p.as_ref() }),
        None => None,
    }
}

macro_rules! live {
    ($p:expr) => {{
        let p: *const _ = $p;
        $crate::plan::host::invoke::live_ref(core::ptr::NonNull::new(p.cast_mut()))
    }};
}
pub(crate) use live;
