pub mod am_exec;
pub mod batch;
pub mod bridge;
pub mod fetch_part;
pub mod fill;
pub mod frontier;
pub mod frontier_pin;
pub(crate) mod layout;
pub mod ord_cursor;
pub mod ord_emit;
pub mod ord_exec;
pub mod ord_stream;
pub mod rescan;
pub mod unit_zones;
pub mod verdict;
pub mod zones;
pub mod zones_dyn;

macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($lt:lifetime),* $(,)?>)?($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[inline]
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($lt),*>)?($($arg: $ty),*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
pub(crate) use pg_safe_fns;
