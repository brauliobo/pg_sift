#[macro_export]
macro_rules! pg_leaf_calls {
    (@arg $state:ident $field:ident [$index:literal]) => { $state.$field[$index] };
    (@arg $state:ident $field:ident [$index:literal] out) => { &raw mut $state.$field[$index] };
    (fn $name:ident($op:ident, $state:ident: $ty:ty, $err:ident) match $key:expr;
        $($case:pat => $leaf:ident($($field:ident [$index:literal] $($out:ident)?),*),)*) => {
        #[inline]
        pub(super) unsafe fn $name($op: u32, $state: &mut $ty, $err: *mut SiftErrBuf) -> SiftStatus {
            // SAFETY: the caller supplies live PostgreSQL handles. Outputs borrow disjoint fields for one call.
            unsafe {
                match $key {
                    $($case => $leaf($($crate::pg_leaf_calls!(@arg $state $field [$index] $($out)?),)* $err),)*
                    _ => SiftStatus::Ok,
                }
            }
        }
    };
}
