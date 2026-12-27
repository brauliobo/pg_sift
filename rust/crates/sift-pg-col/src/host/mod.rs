//! Calls from the columnar layer into the domains the embedding crate owns, registered once at load.

use std::sync::OnceLock;

macro_rules! host_group {
    ($group:ident: $Host:ident { $($(#[$meta:meta])* $kind:ident $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)* }) => {
        #[derive(Debug)]
        #[allow(clippy::type_complexity)]
        pub struct $Host {
            $($(#[$meta])* pub $name: host_group!(@ptr $kind ($($ty),*) $(-> $ret)?),)*
        }
        $(host_group!(@call [$(#[$meta])*] $kind $group $name($($arg: $ty),*) $(-> $ret)?);)*
    };
    (@ptr fallible ($($ty:ty),*)) => { unsafe fn($($ty,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus };
    (@ptr fallible_c ($($ty:ty),*)) => { unsafe extern "C" fn($($ty,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus };
    (@call [$($head:tt)*] fallible_c $($rest:tt)*) => { host_group!(@call [$($head)*] fallible $($rest)*); };
    (@call [$($head:tt)*] fallible $group:ident $name:ident($($arg:ident: $ty:ty),*)) => {
        $($head)*
        /// # Safety
        /// The contract of the registered target.
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) -> Result<(), sift_host::SiftError> {
            sift_pg_base::guard::host_try(|err| unsafe { (crate::host::get().$group.$name)($($arg,)* err) })
        }
    };
    (@ptr safe $args:tt $(-> $ret:ty)?) => { host_group!(@fn [] $args $(-> $ret)?) };
    (@ptr safe_c $args:tt $(-> $ret:ty)?) => { host_group!(@fn [extern "C"] $args $(-> $ret)?) };
    (@ptr raw $args:tt $(-> $ret:ty)?) => { host_group!(@fn [unsafe] $args $(-> $ret)?) };
    (@ptr raw_c $args:tt $(-> $ret:ty)?) => { host_group!(@fn [unsafe extern "C"] $args $(-> $ret)?) };
    (@fn [$($abi:tt)*] ($($ty:ty),*) $(-> $ret:ty)?) => { $($abi)* fn($($ty),*) $(-> $ret)? };
    (@call [$($head:tt)*] safe $($rest:tt)*) => { host_group!(@safe [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] safe_c $($rest:tt)*) => { host_group!(@safe [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] raw $($rest:tt)*) => { host_group!(@raw [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] raw_c $($rest:tt)*) => { host_group!(@raw [$($head)*] $($rest)*); };
    (@safe [$($head:tt)*] $group:ident $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $($head)*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub fn $name($($arg: $ty),*) $(-> $ret)? {
            (crate::host::get().$group.$name)($($arg),*)
        }
    };
    (@raw [$($head:tt)*] $group:ident $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $($head)*
        /// # Safety
        /// The contract of the registered function of the same name.
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
            // SAFETY: forwarded to the caller of this wrapper.
            unsafe { (crate::host::get().$group.$name)($($arg),*) }
        }
    };
}

pub mod agg;
pub mod f1;
pub mod f2;
pub mod f2_part;
pub mod f2_store;
pub mod sys;
pub mod table;
pub mod types;

/// The function table the embedding crate registers.
#[derive(Debug)]
pub struct ColHost {
    pub agg: agg::AggHost,
    pub f1: f1::F1Host,
    pub f2: f2::F2Host,
    pub f2_part: f2_part::F2PartHost,
    pub f2_store: f2_store::F2StoreHost,
    pub sys: sys::SysHost,
    pub table: table::TableHost,
}

static HOST: OnceLock<&'static ColHost> = OnceLock::new();

/// Installs the table; the first registration wins.
pub fn register(host: &'static ColHost) {
    let _ = HOST.set(host);
}

/// The registered table.
///
/// # Panics
/// When nothing was registered: `sift_rs_init` registers it before any columnar entry point runs.
#[inline]
pub fn get() -> &'static ColHost {
    match HOST.get() {
        Some(host) => host,
        None => panic!("columnar host table is not registered: sift_rs_init has not run"),
    }
}
