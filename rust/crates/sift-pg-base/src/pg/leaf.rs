#[macro_export]
macro_rules! pg_leaf {
    ($($ty:ident)::+; $($key:ident $(: $value:expr)?),+ $(,)?) => {
        $($ty)::+ { $($key $(: $crate::pg_leaf!(@value $key $value))?,)* ..Default::default() }
    };
    (@value p0 $v:expr) => { ($v).cast() };
    (@value p1 $v:expr) => { ($v).cast() };
    (@value p2 $v:expr) => { ($v).cast() };
    (@value p3 $v:expr) => { ($v).cast() };
    (@value p4 $v:expr) => { ($v).cast() };
    (@value p5 $v:expr) => { ($v).cast() };
    (@value p6 $v:expr) => { ($v).cast() };
    (@value p7 $v:expr) => { ($v).cast() };
    (@value $key:ident $v:expr) => { $v };
    (@methods read) => {};
    (@methods call) => {
        #[inline]
        pub fn try_call(&mut self) -> Result<(), sift_host::SiftError> {
            unsafe { $crate::host_result!(self.call()) }
        }
        #[inline]
        pub fn try_run(mut self) -> Result<Self, sift_host::SiftError> {
            self.try_call()?;
            Ok(self)
        }
        #[inline]
        pub unsafe fn with_status(mut self, err: *mut sift_abi::SiftErrBuf) -> (sift_abi::SiftStatus, Self) {
            (unsafe { self.call(err) }, self)
        }
    };
    (@invoke @host $symbol:path, $self:ident, ($($arg:ident: $param:ty),*) -> $ret:ty, $($mode:ident $field:ident: $ty:ty),*) => {
        $symbol($self, $($arg),*)
    };
    (@invoke $symbol:ident, $self:ident, ($($arg:ident: $param:ty),*) -> $ret:ty, $($mode:ident $field:ident: $ty:ty),*) => {{
        unsafe extern "C" {
            fn $symbol($($field: $crate::pg_leaf!(@type $mode $ty),)* $($arg: $param),*) -> $ret;
        }
        $symbol($($crate::pg_leaf!(@arg $mode $self $field),)* $($arg),*)
    }};
    (@type in $ty:ty) => { $ty };
    (@type out $ty:ty) => { *mut $ty };
    (@arg in $obj:ident $field:ident) => { $obj.$field };
    (@arg out $obj:ident $field:ident) => { &mut $obj.$field };
    ($name:ident, $($symbol:tt)+) => {
        $crate::pg_leaf!(@parse $name, [] $($symbol)+);
    };
    (@parse $name:ident, [$($sym:tt)*] , $method:ident($($arg:ident: $param:ty),*) -> $ret:ty, $($mode:ident $field:ident: $ty:ty),* $(,)?) => {
        #[derive(Debug, Default, Copy, Clone)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        impl $name {
            $crate::pg_leaf!(@methods $method);
            #[inline]
            pub unsafe fn $method(&mut self, $($arg: $param),*) -> $ret {
                unsafe { $crate::pg_leaf!(@invoke $($sym)*, self, ($($arg: $param),*) -> $ret, $($mode $field: $ty),*) }
            }
        }
    };
    (@parse $name:ident, [$($sym:tt)*] $head:tt $($rest:tt)+) => {
        $crate::pg_leaf!(@parse $name, [$($sym)* $head] $($rest)+);
    };
}
