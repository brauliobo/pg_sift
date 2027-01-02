pub use sift_f2_manifest::manifest_prog_vm_rt_records::CSiftF2TableTrace as TableTrace;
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
        pub unsafe fn $n($($a: $t),*) -> Result<(), sift_host::SiftError> {
            unsafe { sift_pg_base::host_result!(($crate::host::host().$g.$n)($($a),*)) }
        }
    };
    (@unsafe [$($abi:tt)*] $g:ident $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        pub unsafe $($abi)* fn $n($($a: $t),*) -> $r {
            unsafe { ($crate::host::host().$g.$n)($($a),*) }
        }
    };
    (@safe [$($abi:tt)*] $g:ident $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        pub $($abi)* fn $n($($a: $t),*) -> $r {
            ($crate::host::host().$g.$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { host_call!(@unsafe [extern "C"] $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { host_call!(@unsafe [] $($rest)*); };
    (c_safe $($rest:tt)*) => { host_call!(@safe [extern "C"] $($rest)*); };
    (rs_safe $($rest:tt)*) => { host_call!(@safe [] $($rest)*); };
}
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
mod delta_staging;
mod engine;
mod f2;
pub use f2::sift_am_oid_is_derived;
mod l0;
mod manifest;
mod page;
mod root;
mod shared_state;
mod storage;
mod sys;
pub use compact::*;
pub use delta_staging::*;
pub use engine::*;
pub use f2::*;
pub use l0::*;
pub use manifest::*;
pub use page::*;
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
    pub manifest: &'static ManifestHost,
    pub manifest_b: &'static ManifestBHost,
    pub page: &'static PageHost,
    pub root: &'static RootHost,
    pub storage: &'static StorageHost,
    pub sys: &'static SysHost,
    pub sys_b: &'static SysBHost,
}
static HOST: OnceLock<&'static TableHost> = OnceLock::new();
pub fn register_host(table: &'static TableHost) {
    HOST.get_or_init(|| table);
}
#[inline]
fn host() -> &'static TableHost {
    match HOST.get() {
        Some(table) => table,
        None => sift_pg_base::host_unregistered("TableHost"),
    }
}
#[inline]
pub(crate) fn page() -> &'static PageHost {
    host().page
}
