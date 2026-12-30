#[macro_export]
macro_rules! pg_status {
    ($( $(#[$attr:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        unsafe extern "C" {
            $( $(#[$attr])* $vis fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;)*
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
