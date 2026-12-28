#[macro_export]
macro_rules! pg_status {
    ($( $(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        unsafe extern "C" {
            $( $(#[$attr])* $vis fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;)*
        }
    };
}
#[macro_export]
macro_rules! pg_request {
    ($name:ident, $symbol:ident $(, $mode:ident $field:ident: $ty:ty)* $(,)?) => {
        #[derive(Default)]
        pub(crate) struct $name {
            $(pub(crate) $field: $ty,)*
        }
        impl Request for $name {
            unsafe fn call(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
                $crate::pg_status! {
                    fn $symbol($($field: $crate::pg_leaf!(@type $mode $ty)),*);
                }
                unsafe { $symbol($($crate::pg_leaf!(@arg $mode self $field),)* err) }
            }
        }
    };
}
#[macro_export]
macro_rules! pg_extern {
    ($($item:item)*) => {
        unsafe extern "C" {
            $($item)*
        }
    };
}
#[macro_export]
macro_rules! req {
    ($($ty:ident)::+ ; $($field:ident $(: $val:expr)?),* $(,)?) => {
        $($ty)::+ { $($field $(: $val)?,)* ..Default::default() }
    };
}
