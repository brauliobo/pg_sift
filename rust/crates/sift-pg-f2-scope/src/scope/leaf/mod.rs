pub(crate) mod custom_scan;
pub(crate) mod entity_probe;
pub(crate) mod merge_host;
pub(crate) mod unnest_expr;
pub(crate) mod unnest_pairs;
pub(crate) mod unnest_plan;
pub(crate) mod unnest_scan;

pub(crate) use sift_pg_base::guard::host_out as call_host_init;

pub(crate) fn ref_raw<T, U>(r: &T) -> *mut U {
    core::ptr::from_ref(r).cast_mut().cast()
}
pub(crate) fn mut_raw<T, U>(r: &mut T) -> *mut U {
    core::ptr::from_mut(r).cast()
}
pub(crate) fn opt_raw<T, U>(o: Option<&T>) -> *mut U {
    o.map_or(core::ptr::null_mut(), ref_raw)
}
pub(crate) fn opt_mut_raw<T, U>(o: Option<&mut T>) -> *mut U {
    o.map_or(core::ptr::null_mut(), mut_raw)
}
pub(crate) fn slice_raw<T, U>(s: &[T]) -> *mut U {
    s.as_ptr().cast_mut().cast()
}
pub(crate) fn opt_slice_raw<T, U>(o: Option<&[T]>) -> *mut U {
    o.map_or(core::ptr::null_mut(), slice_raw)
}

macro_rules! host_call {
    ($req:expr) => {{
        let mut a = $req;
        sift_pg_base::guard::call_host(|err| a.call(err)).map(|()| a)
    }};
}
macro_rules! host_run {
    ($req:expr) => {{
        let mut a = $req;
        sift_pg_base::guard::call_host(|err| a.call(err))
    }};
}
macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident$(<$($g:tt),*>)?($($params:tt)*) $(-> $ret:ty)? { $($body:tt)* })*) => {$(
        $(#[$meta])*
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
            unsafe { $($body)* }
        }
    )*};
}
macro_rules! pg_safe_impl {
    (impl<$($ig:tt),*> $ty:ident<$($ta:tt),*> { $($(#[$meta:meta])* $vis:vis fn $name:ident$(<$($g:tt),*>)?($($params:tt)*) $(-> $ret:ty)? { $($body:tt)* })* }) => {
        impl<$($ig),*> $ty<$($ta),*> {$(
            $(#[$meta])*
            #[allow(unused_unsafe, unused_braces)]
            $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
                unsafe { $($body)* }
            }
        )*}
    };
    (impl $ty:ty { $($(#[$meta:meta])* $vis:vis fn $name:ident$(<$($g:tt),*>)?($($params:tt)*) $(-> $ret:ty)? { $($body:tt)* })* }) => {
        impl $ty {$(
            $(#[$meta])*
            #[allow(unused_unsafe, unused_braces)]
            $vis fn $name$(<$($g),*>)?($($params)*) $(-> $ret)? {
                unsafe { $($body)* }
            }
        )*}
    };
}
pub(crate) use {host_call, host_run, pg_safe_fns, pg_safe_impl};
