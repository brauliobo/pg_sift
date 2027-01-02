/// Runs the first kernel the current CPU supports, else the scalar one. Each `check => kernel` entry names the
/// `CpuState` predicate that proves the features the kernel is compiled for.
macro_rules! dispatch {
    (@call $kernel:ident ($($arg:expr),*)) => {
        // SAFETY: the `CpuState` predicate of this entry verified the features the kernel is compiled for.
        unsafe { $kernel($($arg),*) }
    };
    ($scalar:ident $args:tt $(, x86 $x86_check:ident => $x86:ident)* $(, neon $neon_check:ident => $neon:ident)*) => {{
        #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
        {
            let cpu = $crate::cpu::cpu_state();
            $(if cpu.$x86_check() {
                return dispatch!(@call $x86 $args);
            })*
        }
        #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
        {
            $(if $crate::cpu::cpu_state().$neon_check() {
                return dispatch!(@call $neon $args);
            })*
        }
        $scalar $args
    }};
}

/// Defines public functions that dispatch to the first supported SIMD kernel via [`dispatch!`].
macro_rules! dispatch_fns {
    ($(
        $(#[$meta:meta])*
        pub fn $name:ident ($($arg:ident : $ty:ty),* $(,)?) $(-> $ret:ty)?
            => $scalar:ident $(, x86 $x86_check:ident => $x86:ident)* $(, neon $neon_check:ident => $neon:ident)*;
    )*) => {
        $(
            $(#[$meta])*
            pub fn $name($($arg: $ty),*) $(-> $ret)? {
                dispatch!($scalar($($arg),*) $(, x86 $x86_check => $x86)* $(, neon $neon_check => $neon)*)
            }
        )*
    };
}
