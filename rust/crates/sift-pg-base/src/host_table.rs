#[macro_export]
macro_rules! host_type {
    (c_unsafe, ($($t:ty),*), $r:ty) => { unsafe extern "C" fn($($t),*) -> $r };
    (c_safe, ($($t:ty),*), $r:ty) => { extern "C" fn($($t),*) -> $r };
    (rs_unsafe, ($($t:ty),*), $r:ty) => { unsafe fn($($t),*) -> $r };
    (rs_safe, ($($t:ty),*), $r:ty) => { fn($($t),*) -> $r };
}

#[macro_export]
macro_rules! host_call {
    (@unsafe $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        /// # Safety
        /// The contract of the registered target.
        pub unsafe fn $n($($a: $t),*) -> $r {
            // SAFETY: the caller upholds the contract of the registered target.
            unsafe { (host().$n)($($a),*) }
        }
    };
    (@safe $(#[$m:meta])* $n:ident ($($a:ident: $t:ty),*) $r:ty) => {
        $(#[$m])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub fn $n($($a: $t),*) -> $r {
            (host().$n)($($a),*)
        }
    };
    (c_unsafe $($rest:tt)*) => { $crate::host_call!(@unsafe $($rest)*); };
    (rs_unsafe $($rest:tt)*) => { $crate::host_call!(@unsafe $($rest)*); };
    (c_safe $($rest:tt)*) => { $crate::host_call!(@safe $($rest)*); };
    (rs_safe $($rest:tt)*) => { $crate::host_call!(@safe $($rest)*); };
}

// Each row below is `<abi>_<safety> fn name(..)`: `c` targets are `extern "C"`, `rs` targets use the Rust ABI.
#[macro_export]
macro_rules! host_table {
    ($table:ident; $($(#[$m:meta])* $kind:ident fn $n:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?;)*) => {
        #[allow(missing_debug_implementations)]
        pub struct $table {
            $($(#[$m])* pub $n: $crate::host_type!($kind, ($($t),*), $crate::host_table!(@ret $($r)?)),)*
        }

        $($crate::host_table!(@call $kind [$(#[$m])*] $n ($($a: $t),*) $($r)?);)*
    };
    (@ret) => { () };
    (@ret $r:ty) => { $r };
    (@call $kind:ident [$($m:tt)*] $n:ident $args:tt) => { $crate::host_call!($kind $($m)* $n $args ()); };
    (@call $kind:ident [$($m:tt)*] $n:ident $args:tt $r:ty) => { $crate::host_call!($kind $($m)* $n $args $r); };
}
