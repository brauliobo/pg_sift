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
        pub unsafe fn try_call(&mut self) -> Result<(), sift_host::SiftError> {
            unsafe { $crate::host_result!(self.call()) }
        }
        #[inline]
        pub unsafe fn try_run(mut self) -> Result<Self, sift_host::SiftError> {
            unsafe { self.try_call()? };
            Ok(self)
        }
        #[inline]
        pub unsafe fn run(mut self) -> Self {
            let _ = unsafe { self.call(&mut sift_abi::SiftErrBuf::default()) };
            self
        }
        #[inline]
        pub unsafe fn call_checked(
            mut self,
            err: *mut sift_abi::SiftErrBuf,
        ) -> Result<Self, sift_abi::SiftStatus> {
            unsafe { self.call(err) }.into_result()?;
            Ok(self)
        }
        #[inline]
        pub unsafe fn with_status(mut self, err: *mut sift_abi::SiftErrBuf) -> (sift_abi::SiftStatus, Self) {
            (unsafe { self.call(err) }, self)
        }
    };
    (@type in $ty:ty) => { $ty };
    (@type out $ty:ty) => { *mut $ty };
    (@arg in $obj:ident $field:ident) => { $obj.$field };
    (@arg out $obj:ident $field:ident) => { &mut $obj.$field };
    ($name:ident, $symbol:ident, $method:ident($($arg:ident: $param:ty),*) -> $ret:ty, $($mode:ident $field:ident: $ty:ty),* $(,)?) => {
        #[derive(Debug, Default, Copy, Clone)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        impl $name {
            $crate::pg_leaf!(@methods $method);
            #[inline]
            pub unsafe fn $method(&mut self, $($arg: $param),*) -> $ret {
                unsafe extern "C" {
                    fn $symbol($($field: $crate::pg_leaf!(@type $mode $ty),)* $($arg: $param),*) -> $ret;
                }
                unsafe { $symbol($($crate::pg_leaf!(@arg $mode self $field),)* $($arg),*) }
            }
        }
    };
}
