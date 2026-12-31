//! For a test program without a server, in which nothing may open a spill file.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::AtomicPtr;

macro_rules! unreachable_functions {
    ($($name:ident)*) => {
        $(
            #[unsafe(no_mangle)]
            extern "C" fn $name() {
                std::process::abort();
            }
        )*
    };
}

macro_rules! null_variables {
    ($($name:ident)*) => {
        $(
            #[unsafe(no_mangle)]
            #[allow(non_upper_case_globals)]
            static $name: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        )*
    };
}

unreachable_functions! {
    AllocSetContextCreateInternal
    BufFileClose
    BufFileCreateTemp
    BufFileRead
    BufFileSeek
    BufFileWrite
    ResourceOwnerEnlarge
    ResourceOwnerForget
    ResourceOwnerRemember
    sift_guard
}

null_variables! {
    CurrentMemoryContext
    CurrentResourceOwner
    TopTransactionContext
}
