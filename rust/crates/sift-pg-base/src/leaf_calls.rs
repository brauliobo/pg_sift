#[macro_export]
macro_rules! pg_leaf_calls {
    (@arg $slot:ident) => { *$slot };
    (@arg $slot:ident out) => { $slot };
    (@type $ty:ty) => { $ty };
    (@type $ty:ty, out) => { &mut $ty };
    ($(slots $field:ident: $elem:ty = [$($binding:ident),+];)+
        fn $name:ident($op:ident, $state:ident: $ty:ty, $err:ident) match $key:expr;
        $($case:pat => $leaf:ident($($slot:ident $($out:ident)?),*),)*) => {
        macro_rules! slot_type {
            $($(($binding) => { $elem };)+)+
        }
        unsafe extern "C" {
            $(fn $leaf($($slot: $crate::pg_leaf_calls!(@type slot_type!($slot) $(, $out)?),)* err: *mut SiftErrBuf) -> SiftStatus;)*
        }

        #[inline]
        pub(crate) unsafe fn $name($op: u32, $state: &mut $ty, $err: *mut SiftErrBuf) -> SiftStatus {
            let key = $key;
            $(let [$($binding),+] = &mut $state.$field;)+
            // SAFETY: the caller supplies live PostgreSQL handles. Outputs borrow disjoint fields for one call.
            unsafe {
                match key {
                    $($case => $leaf($($crate::pg_leaf_calls!(@arg $slot $($out)?),)* $err),)*
                    _ => SiftStatus::Ok,
                }
            }
        }
    };
}
