use std::sync::OnceLock;
macro_rules! host_group {
    ($group:ident: $Host:ident { $($(#[$meta:meta])* $kind:ident $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;)* }) => {
        #[derive(Debug)]
        pub struct $Host {
            $($(#[$meta])* pub $name: host_group!(@ptr $kind $(<$lt>)? ($($ty),*) $(-> $ret)?),)*
        }
        $(host_group!(@call [$(#[$meta])*] $kind $group $name $(<$lt>)? ($($arg: $ty),*) $(-> $ret)?);)*
    };
    (@ptr checked ($($ty:ty),*)) => { host_group!(@fn [unsafe] ($($ty,)* &mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus) };
    (@call [$($head:tt)*] checked $($rest:tt)*) => { host_group!(@call [$($head)*] fallible $($rest)*); };
    (@ptr fallible ($($ty:ty),*)) => { host_group!(@fn [unsafe] ($($ty,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus) };
    (@ptr fallible_c ($($ty:ty),*)) => { host_group!(@fn [unsafe extern "C"] ($($ty,)* *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus) };
    (@call [$($head:tt)*] fallible_c $($rest:tt)*) => { host_group!(@call [$($head)*] fallible $($rest)*); };
    (@call [$($head:tt)*] fallible $group:ident $name:ident($($arg:ident: $ty:ty),*)) => {
        $($head)*
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) -> Result<(), sift_host::SiftError> {
            unsafe { sift_pg_base::host_result!((crate::host::get().$group.$name)($($arg),*)) }
        }
    };
    (@ptr safe $args:tt $(-> $ret:ty)?) => { host_group!(@fn [] $args $(-> $ret)?) };
    (@ptr safe <$lt:lifetime> ($($ty:ty),*) -> $ret:ty) => { for<$lt> fn($($ty),*) -> $ret };
    (@ptr safe_c $args:tt $(-> $ret:ty)?) => { host_group!(@fn [extern "C"] $args $(-> $ret)?) };
    (@ptr raw $args:tt $(-> $ret:ty)?) => { host_group!(@fn [unsafe] $args $(-> $ret)?) };
    (@ptr raw <$lt:lifetime> ($($ty:ty),*) -> $ret:ty) => { for<$lt> unsafe fn($($ty),*) -> $ret };
    (@ptr raw_c $args:tt $(-> $ret:ty)?) => { host_group!(@fn [unsafe extern "C"] $args $(-> $ret)?) };
    (@fn [$($abi:tt)*] ($($ty:ty),*) $(-> $ret:ty)?) => { $($abi)* fn($($ty),*) $(-> $ret)? };
    (@call [$($head:tt)*] safe $($rest:tt)*) => { host_group!(@safe [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] safe_c $($rest:tt)*) => { host_group!(@safe [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] raw $($rest:tt)*) => { host_group!(@raw [$($head)*] $($rest)*); };
    (@call [$($head:tt)*] raw_c $($rest:tt)*) => { host_group!(@raw [$($head)*] $($rest)*); };
    (@safe [$($head:tt)*] $group:ident $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $($head)*
        #[inline]
        pub fn $name($($arg: $ty),*) $(-> $ret)? {
            (crate::host::get().$group.$name)($($arg),*)
        }
    };
    (@safe [$($head:tt)*] $group:ident $name:ident <$lt:lifetime> ($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        $($head)*
        #[inline]
        pub fn $name<$lt>($($arg: $ty),*) -> $ret {
            (crate::host::get().$group.$name)($($arg),*)
        }
    };
    (@raw [$($head:tt)*] $group:ident $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $($head)*
        #[inline]
        pub unsafe fn $name($($arg: $ty),*) $(-> $ret)? {
            unsafe { (crate::host::get().$group.$name)($($arg),*) }
        }
    };
    (@raw [$($head:tt)*] $group:ident $name:ident <$lt:lifetime> ($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        $($head)*
        #[inline]
        pub unsafe fn $name<$lt>($($arg: $ty),*) -> $ret {
            unsafe { (crate::host::get().$group.$name)($($arg),*) }
        }
    };
}
pub mod agg;
pub mod f1;
pub mod f2;
pub mod f2_part;
pub mod f2_store;
#[cfg(feature = "host-pg")]
pub mod gran_port;
pub mod scope_pg;
pub mod sys;
pub mod table;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test_host;
pub mod types;
#[derive(Debug)]
pub struct ColHost {
    pub agg: agg::AggHost,
    pub f1: f1::F1Host,
    pub f2: f2::F2Host,
    pub f2_part: f2_part::F2PartHost,
    pub f2_store: f2_store::F2StoreHost,
    #[cfg(feature = "host-pg")]
    pub gran_port: gran_port::GranPortHost,
    pub scope_pg: scope_pg::ScopePgHost,
    pub sys: sys::SysHost,
    pub table: table::TableHost,
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub test: test_host::ColTestHost,
}
static HOST: OnceLock<&'static ColHost> = OnceLock::new();
pub fn register(host: &'static ColHost) {
    let _ = HOST.set(host);
}
#[inline]
pub fn get() -> &'static ColHost {
    match HOST.get() {
        Some(host) => host,
        None => sift_pg_base::host_unregistered("ColHost"),
    }
}
