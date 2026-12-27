pub mod access;
pub mod granules;
#[cfg(feature = "testing")]
pub mod testing;
pub mod values;

type Handle = *mut core::ffi::c_void;
type ErrorBuf = *mut sift_abi::SiftErrBuf;
use sift_abi::SiftStatus as Status;

macro_rules! pg_leaf {
    ($func:path $(, $arg:expr)* $(,)?) => {
        crate::guard::host_try(|eb| $func($($arg,)* eb))
    };
    ([$($out:ident),+ $(,)?], $func:path $(, $arg:expr)* $(,)?) => {{
        $(let mut $out = Default::default();)*
        crate::guard::host_try(|eb| $func($($arg,)* $(&mut $out,)* eb)).map(|()| ($($out),*))
    }};
}
pub(crate) use pg_leaf;
