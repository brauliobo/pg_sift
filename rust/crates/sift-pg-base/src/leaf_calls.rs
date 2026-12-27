#[macro_export]
macro_rules! pg_leaf_calls {
    (@arg $slot:ident) => { *$slot };
    (@arg $slot:ident out) => { $slot };
    (@type $ty:ty) => { $ty };
    (@type $ty:ty, out) => { &mut $ty };
    (@declare $module:ident :: $name:ident ($($args:tt)*)) => {};
    (@declare $name:ident ($($args:tt)*)) => {
        fn $name($($args)* err: *mut SiftErrBuf) -> SiftStatus;
    };
    ($(slots $field:ident: $elem:ty = [$($binding:ident),+];)+
        fn $name:ident($op:ident, $state:ident: $ty:ty, $err:ident) match $key:expr;
        $($case:pat => $leaf:ident $(:: $shared:ident)? ($($slot:ident $($out:ident)?),*),)*) => {
        macro_rules! slot_type {
            $($(($binding) => { $elem };)+)+
        }
        unsafe extern "C" {
            $($crate::pg_leaf_calls!(@declare $leaf $(:: $shared)? ($($slot: $crate::pg_leaf_calls!(@type slot_type!($slot) $(, $out)?),)*));)*
        }
        #[inline]
        pub(crate) unsafe fn $name($op: u32, $state: &mut $ty, $err: *mut SiftErrBuf) -> SiftStatus {
            let key = $key;
            $(let [$($binding),+] = &mut $state.$field;)+
            unsafe {
                match key {
                    $($case => $leaf $(:: $shared)? ($($crate::pg_leaf_calls!(@arg $slot $($out)?),)* $err),)*
                    _ => SiftStatus::Ok,
                }
            }
        }
    };
}
