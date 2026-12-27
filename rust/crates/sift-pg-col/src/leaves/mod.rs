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
        sift_pg_base::host_result!(($func)($($arg),*))
    };
    ([$($out:ident),+ $(,)?], $func:path $(, $arg:expr)* $(,)?) => {{
        $(let mut $out = Default::default();)*
        sift_pg_base::host_result!(($func)($($arg,)* $(&mut $out),*)).map(|()| ($($out),*))
    }};
}
pub(crate) use pg_leaf;
