//! Engine services the table code calls but does not own. `sift-ffi` implements them and registers one
//! [`TableHost`] before any entry point of this crate runs.

use std::sync::OnceLock;

macro_rules! host_type {
    (rs_try, ($($t:ty),*), $r:ty) => { unsafe fn($($t,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus };
    (c_try, ($($t:ty),*), $r:ty) => { unsafe extern "C" fn($($t,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus };
    (c_unsafe, ($($t:ty),*), $r:ty) => { unsafe extern "C" fn($($t),*) -> $r };
    (c_safe, ($($t:ty),*), $r:ty) => { extern "C" fn($($t),*) -> $r };
    (rs_unsafe, ($($t:ty),*), $r:ty) => { unsafe fn($($t),*) -> $r };
    (rs_safe, ($($t:ty),*), $r:ty) => { fn($($t),*) -> $r };
}

macro_rules! host_call {
    (rs_try $($rest:tt)*) => { host_call!(@fallible $($rest)*); };
    (c_try $($rest:tt)*) => { host_call!(@fallible $($rest)*); };
    (@fallible $g:ident $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        /// # Safety
        /// The contract of the registered target.
        pub unsafe fn $n($($a: $t),*) -> Result<(), sift_host::SiftError> {
            sift_pg_base::guard::host_try(|err| unsafe { ($crate::host::host().$g.$n)($($a,)* err) })
        }
    };
    (@unsafe [$($abi:tt)*] $g:ident $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        /// # Safety
        /// The contract of the registered target.
        pub unsafe $($abi)* fn $n($($a: $t),*) -> $r {
            // SAFETY: the caller upholds the contract of the registered target.
            unsafe { ($crate::host::host().$g.$n)($($a),*) }
        }
    };
    (@safe [$($abi:tt)*] $g:ident $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub $($abi)* fn $n($($a: $t),*) -> $r {
            ($crate::host::host().$g.$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { host_call!(@unsafe [extern "C"] $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { host_call!(@unsafe [] $($rest)*); };
    (c_safe $($rest:tt)*) => { host_call!(@safe [extern "C"] $($rest)*); };
    (rs_safe $($rest:tt)*) => { host_call!(@safe [] $($rest)*); };
}

// Each row is `<abi>_<safety> fn name(..)`: `c` targets are `extern "C"`, `rs` targets use the Rust ABI.
macro_rules! host_table {
    ($g:ident $name:ident; $($(#[$m:meta])* $kind:ident fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?;)*) => {
        #[derive(Debug)]
        pub struct $name {
            $($(#[$m])* pub $n: host_type!($kind, ($($t),*), host_table!(@ret $($r)?)),)*
        }

        $(host_table!(@call $kind $g [$(#[$m])*] $n ($($a: $t),*) $($r)?);)*
    };
    (@ret) => { () };
    (@ret $r:ty) => { $r };
    (@call $kind:ident $g:ident [$($m:tt)*] $n:ident $args:tt) => { host_call!($kind $g $($m)* $n $args ()); };
    (@call $kind:ident $g:ident [$($m:tt)*] $n:ident $args:tt $r:ty) => { host_call!($kind $g $($m)* $n $args $r); };
}

mod compact;
mod deletion_count;
mod delta_staging;
mod engine;
mod f2;
mod l0;
mod manifest;
mod root;
mod shared_state;
mod storage;
mod sys;

pub use compact::*;
pub use deletion_count::*;
pub use delta_staging::*;
pub use engine::*;
pub use f2::*;
pub use l0::*;
pub use manifest::*;
pub use root::*;
pub use shared_state::*;
pub use storage::*;
pub use sys::*;

#[derive(Debug)]
pub struct TableHost {
    pub compact: &'static CompactHost,
    pub engine: &'static EngineHost,
    pub f2: &'static F2Host,
    pub l0: &'static L0Host,
    pub l0_b: &'static L0BHost,
    pub manifest: &'static ManifestHost,
    pub manifest_b: &'static ManifestBHost,
    pub root: &'static RootHost,
    pub storage: &'static StorageHost,
    pub sys: &'static SysHost,
    pub sys_b: &'static SysBHost,
}

static HOST: OnceLock<&'static TableHost> = OnceLock::new();

/// Installs the table; later calls keep the first one.
pub fn register_host(table: &'static TableHost) {
    HOST.get_or_init(|| table);
}

#[inline]
fn host() -> &'static TableHost {
    match HOST.get() {
        Some(table) => table,
        None => unreachable!("TableHost is registered at load, before any table entry point runs"),
    }
}
