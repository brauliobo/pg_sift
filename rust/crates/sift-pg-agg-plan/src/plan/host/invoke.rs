/// Call a typed C callback or named C function and catch a PostgreSQL error.
macro_rules! caught {
    ($f:expr $(, $a:expr)* $(,)?) => {
        $crate::plan::host::pg::try_pg(|| {
            // SAFETY: `$f` is a live callback of the declared type, and the arguments match that ABI.
            #[allow(unused_unsafe)]
            unsafe {
                ($f)($($a),*)
            }
        })
    };
}
pub(crate) use caught;

pub(crate) fn need<T>(f: Option<T>, what: &'static str) -> Result<T, sift_host::SiftError> {
    f.ok_or_else(|| sift_host::SiftError::invariant(what))
}

pub(crate) fn live_ref<T>(p: Option<core::ptr::NonNull<T>>) -> Option<&'static T> {
    p.map(|p| raw!(p.as_ref()))
}

macro_rules! live {
    ($p:expr) => {{
        let p: *const _ = $p;
        $crate::plan::host::invoke::live_ref(core::ptr::NonNull::new(p.cast_mut()))
    }};
}
pub(crate) use live;

macro_rules! raw {
    ($body:expr) => {{
        #[allow(unused_unsafe)]
        unsafe {
            $body
        }
    }};
}
macro_rules! opt_ref {
    ($p:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::pg::borrow::PgRef::from_raw(($p).cast()))
    };
}
macro_rules! opt_list {
    ($p:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::pg::borrow::PgListRef::from_raw(($p).cast()))
    };
}
macro_rules! live_mut {
    ($p:expr) => {
        $crate::plan::host::invoke::raw!(($p).as_mut())
    };
}
macro_rules! need_mut {
    ($p:expr, $m:expr) => {
        $crate::plan::host::invoke::need($crate::plan::host::invoke::live_mut!($p), $m)
    };
}
macro_rules! planner_live {
    ($p:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::pg::planner::live($p))
    };
}
macro_rules! mcxt_switch {
    ($cx:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::pg::PgMcxtGuard::switch(($cx).cast()))
    };
}
macro_rules! host_call { ($($tt:tt)*) => { $crate::plan::host::invoke::raw!(sift_pg_base::host_result!($($tt)*)) }; }
macro_rules! cstr_bytes {
    ($p:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::cstr::cstr_bytes(($p).cast()))
    };
}
macro_rules! cstr_opt {
    ($p:expr) => {{
        let p: *const core::ffi::c_char = ($p).cast();
        (!p.is_null()).then(|| $crate::plan::host::invoke::raw!(core::ffi::CStr::from_ptr(p)))
    }};
}
macro_rules! slice_opt {
    ($p:expr, $len:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::guard::opt_slice($p, $len))
    };
}
macro_rules! copy_bytes {
    ($src:expr, $dst:expr, $len:expr) => {
        $crate::plan::host::invoke::raw!(sift_pg_base::guard::copy_opt($src, $dst, $len))
    };
}
macro_rules! pg_raw {
    ($($tt:tt)*) => {
        $crate::plan::common::pg_call(|| $crate::plan::host::invoke::raw!({ $($tt)* }))
    };
}
macro_rules! pg_ret {
    ($def:expr, $($tt:tt)*) => {
        $crate::plan::common::pg_call_ret($def, || $crate::plan::host::invoke::raw!({ $($tt)* }))
    };
}
pub(crate) use {
    copy_bytes, cstr_bytes, cstr_opt, host_call, live_mut, mcxt_switch, need_mut, opt_list, opt_ref, pg_raw, pg_ret,
    planner_live, raw, slice_opt,
};
