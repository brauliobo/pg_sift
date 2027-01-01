//! Macros and startup-invariant helper for crate-local host callback tables.

/// Aborts the process if a crate's host table is accessed before `sift_rs_init`
/// has registered it, avoiding an unwind across an `extern "C"` boundary.
#[cold]
#[inline(never)]
pub fn host_unregistered(name: &'static str) -> ! {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "sift fatal: {name} host table is not registered (sift_rs_init has not run)");
    std::process::abort()
}

#[macro_export]
macro_rules! raw_enum {
    ($name:ident { $($variant:ident = $raw:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($variant,)+
        }
        impl $name {
            pub const fn from_raw(raw: u32) -> Option<Self> {
                match raw {
                    $($raw => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}
#[macro_export]
macro_rules! host_type {
    (c_unsafe, ($($t:ty),*), $r:ty $(, $lt:lifetime)?) => { $(for<$lt>)? unsafe extern "C" fn($($t),*) -> $r };
    (c_safe, ($($t:ty),*), $r:ty $(, $lt:lifetime)?) => { $(for<$lt>)? extern "C" fn($($t),*) -> $r };
    (rs_unsafe, ($($t:ty),*), $r:ty $(, $lt:lifetime)?) => { $(for<$lt>)? unsafe fn($($t),*) -> $r };
    (rs_safe, ($($t:ty),*), $r:ty $(, $lt:lifetime)?) => { $(for<$lt>)? fn($($t),*) -> $r };
}
#[macro_export]
macro_rules! host_call {
    (@unsafe [$($lt:lifetime)?] $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        pub unsafe fn $n$(<$lt>)?($($a: $t),*) -> $r {
            unsafe { (host().$n)($($a),*) }
        }
    };
    (@safe [$($lt:lifetime)?] $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        pub fn $n$(<$lt>)?($($a: $t),*) -> $r {
            (host().$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { $crate::host_call!(@unsafe $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { $crate::host_call!(@unsafe $($rest)*); };
    (c_safe $($rest:tt)*) => { $crate::host_call!(@safe $($rest)*); };
    (rs_safe $($rest:tt)*) => { $crate::host_call!(@safe $($rest)*); };
}
#[macro_export]
macro_rules! host_table {
    ($table:ident; $($(#[$m:meta])* $kind:ident fn $n:ident $(<$lt:lifetime>)? ($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?;)*) => {
        #[derive(Debug)]
        pub struct $table {
            $($(#[$m])* pub $n: $crate::host_type!($kind, ($($t),*), $crate::host_table!(@ret $($r)?) $(, $lt)?),)*
        }
        $($crate::host_table!(@call $kind [$($lt)?] [$(#[$m])*] $n ($($a: $t),*) $($r)?);)*
    };
    (@ret) => { () };
    (@ret $r:ty) => { $r };
    (@call $kind:ident $lt:tt [$($m:tt)*] $n:ident $args:tt) => { $crate::host_call!($kind $lt $($m)* $n $args ()); };
    (@call $kind:ident $lt:tt [$($m:tt)*] $n:ident $args:tt $r:ty) => { $crate::host_call!($kind $lt $($m)* $n $args $r); };
}
