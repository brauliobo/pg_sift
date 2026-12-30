//! Functions that PostgreSQL calls: see [`pg_entry`](crate::pg::pg_entry).

use core::panic::AssertUnwindSafe;
use sift_abi::{HostMemCtx, HostRel};

use super::{
    McxtRef,
    caught::{PgError, fail_with_kept_panic},
    frame::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push},
};
use crate::kept;

/// An argument that PostgreSQL passes to an entry.
pub trait FromPg: Sized {
    type Raw: Copy;

    /// # Safety
    /// `raw` must be what PostgreSQL passed for this parameter, and the result must not be used after
    /// the entry returns.
    unsafe fn from_pg(raw: Self::Raw) -> Result<Self, PgError>;
}

/// A value that an entry returns to PostgreSQL.
pub trait IntoPg {
    type Raw: Copy;

    fn into_pg(self) -> Self::Raw;
}

macro_rules! plain {
    ($($t:ty),*) => {$(
        impl FromPg for $t {
            type Raw = $t;

            #[inline]
            unsafe fn from_pg(raw: $t) -> Result<Self, PgError> {
                Ok(raw)
            }
        }

        impl IntoPg for $t {
            type Raw = $t;

            #[inline]
            fn into_pg(self) -> $t {
                self
            }
        }
    )*};
}

plain!(bool, i8, i16, i32, i64, u8, u16, u32, u64, usize, f32, f64);

impl IntoPg for () {
    type Raw = ();

    #[inline]
    fn into_pg(self) {}
}

impl IntoPg for (bool, u64) {
    type Raw = Self;

    #[inline]
    fn into_pg(self) -> Self {
        self
    }
}

impl FromPg for McxtRef<'_> {
    type Raw = *mut HostMemCtx;

    #[inline]
    unsafe fn from_pg(raw: *mut HostMemCtx) -> Result<Self, PgError> {
        // SAFETY: PostgreSQL passed a context that lives for the call.
        Ok(unsafe { McxtRef::from_raw(raw) })
    }
}

/// An array that PostgreSQL passes to an entry as two arguments, a pointer and a count:
/// `#[pg_entry(slice(values, count))]`.
///
/// `&[T]` and `&mut [T]` refuse a null pointer with a count above zero. `Option<&[T]>` is `None` for a
/// null pointer, whatever the count is.
pub trait FromPgSlice: Sized {
    type Item;

    /// # Safety
    /// As [`FromPg::from_pg`], for both parameters. The items must be initialized, and nothing else may
    /// use them during the entry if `Self` can change them.
    unsafe fn from_pg(first: *mut Self::Item, count: i32) -> Result<Self, PgError>;
}

fn no_array(count: i32) -> PgError {
    sift_host::SiftError::invariant(format!("PostgreSQL passed no array for {count} values")).into()
}

impl<T> FromPgSlice for &[T] {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32) -> Result<Self, PgError> {
        match usize::try_from(count) {
            Ok(0) => Ok(&[]),
            // SAFETY: PostgreSQL passed this many items, which live for the call.
            Ok(count) if !first.is_null() => Ok(unsafe { crate::guard::opt_slice(first, count) }),
            _ => Err(no_array(count)),
        }
    }
}

impl<T> FromPgSlice for &mut [T] {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32) -> Result<Self, PgError> {
        match usize::try_from(count) {
            Ok(0) => Ok(&mut []),
            // SAFETY: as above, and the caller promises exclusive use.
            Ok(count) if !first.is_null() => Ok(unsafe { crate::guard::opt_slice_mut(first, count) }),
            _ => Err(no_array(count)),
        }
    }
}

impl<T> FromPgSlice for Option<&[T]> {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32) -> Result<Self, PgError> {
        if first.is_null() {
            return Ok(None);
        }
        // SAFETY: the caller upholds the same contract.
        unsafe { FromPgSlice::from_pg(first, count) }.map(Some)
    }
}

/// Runs the body of an entry. An error or a panic is raised in PostgreSQL after every Rust value of
/// the body is gone.
///
/// # Safety
/// Call from PostgreSQL on the backend thread, from a frame without values that need `Drop`.
/// `relation` is null or a relation that stays open for the call.
#[inline]
pub unsafe fn run<T: IntoPg, F: FnOnce() -> Result<T, PgError>>(relation: *mut HostRel, body: F) -> T::Raw {
    // SAFETY: the caller upholds the same contract.
    unsafe { run_value(relation, || body().map(T::into_pg)) }
}

/// # Safety
/// As [`run`].
#[inline]
pub(super) unsafe fn run_value<T, F: FnOnce() -> Result<T, PgError>>(relation: *mut HostRel, body: F) -> T {
    struct EntryCall<T, F> {
        body: Option<F>,
        out: Option<T>,
    }
    unsafe fn call<T, F: FnOnce() -> Result<T, PgError>>(state: *mut ()) -> Result<(), PgError> {
        // SAFETY: `state` is the value below, used by this one call.
        let state = unsafe { &mut *state.cast::<EntryCall<T, F>>() };
        state.out = state.body.take().map(|body| body()).transpose()?;
        Ok(())
    }
    let mut state = EntryCall { body: Some(body), out: None };
    // SAFETY: `call` matches the type of `state`.
    unsafe { run_raw(relation, (&raw mut state).cast(), call::<T, F>) };
    match state.out {
        Some(out) => out,
        None => crate::guard::diverge_abort("an entry returned without a value"),
    }
}

/// # Safety
/// As [`run`]; `call(state)` must be valid to call once.
#[inline(never)]
pub(super) unsafe fn run_raw(relation: *mut HostRel, state: *mut (), call: unsafe fn(*mut ()) -> Result<(), PgError>) {
    let mut frame = CSiftFfiFrame::default();
    // SAFETY: the frame is popped before the error leaves, and `raise` consumes the last Rust value.
    unsafe {
        sift_ffi_frame_push(&raw mut frame, relation);
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| call(state)));
        sift_ffi_frame_pop(&raw mut frame);
        let result = outcome.map_or_else(|panic| Err(panic_error(panic)), fail_with_kept_panic);
        if let Err(error) = result {
            kept::take();
            error.raise(&raw mut frame);
        }
    }
}

#[cold]
fn panic_error(panic: Box<dyn core::any::Any + Send>) -> PgError {
    let mut buf = sift_abi::SiftErrBuf::zero();
    // SAFETY: the buffer is local and writable.
    let status = unsafe { crate::guard::report_panic(&raw mut buf, panic) };
    sift_host::SiftError::from_err_buf(status, &buf).into()
}

#[repr(C)]
#[derive(Debug)]
pub struct CFinfo {
    api_version: core::ffi::c_int,
}

/// The record that `PG_FUNCTION_INFO_V1` defines.
pub static FINFO_V1: CFinfo = CFinfo { api_version: 1 };

/// Expansion of [`pg_entry`](crate::pg::pg_entry).
#[doc(hidden)]
#[macro_export]
macro_rules! __pg_entry {
    (@marker $symbol:literal) => {
        const _: () = {
            #[used]
            #[unsafe(export_name = $symbol)]
            static MARKER: u8 = 0;
        };
    };
    (
        [export $marker:literal $(, relation = $rel:ident)?]
        $(#[$meta:meta])* $vis:vis fn $($function:tt)*
    ) => {
        $crate::__pg_entry!(@marker $marker);
        $crate::__pg_entry! {
            [local $(, relation = $rel)?] #[unsafe(no_mangle)] $(#[$meta])* $vis fn $($function)*
        }
    };
    (
        [sql $finfo:ident $finfo_marker:literal $marker:literal]
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($($raw:tt)*) -> Result<$ret:ty, $err:ty> { $($arg:tt)* } $body:item
    ) => {
        $crate::__pg_entry!(@marker $finfo_marker);
        $crate::__pg_entry!(@marker $marker);

        #[doc(hidden)]
        #[unsafe(no_mangle)]
        pub extern "C" fn $finfo() -> *const $crate::pg::entry::CFinfo {
            &raw const $crate::pg::entry::FINFO_V1
        }

        $(#[$meta])*
        /// # Safety
        /// Only the function manager may call this.
        #[unsafe(no_mangle)]
        $vis unsafe extern "C-unwind" fn $name(call: *mut $crate::pg::sql_call::CCallInfo) -> u64 {
            $body
            // SAFETY: the function manager passed a live call, and this frame holds only plain values.
            unsafe { $crate::pg::sql_call::run(call, body) }
        }
    };
    (
        [local $(, relation = $rel:ident)?]
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($($raw:tt)*) -> Result<$ret:ty, $err:ty> { $($arg:expr,)* } $body:item
    ) => {
        $(#[$meta])*
        /// # Safety
        /// Only PostgreSQL may call this, with the arguments its interface defines.
        $vis unsafe extern "C-unwind" fn $name($($raw)*) -> <$ret as $crate::pg::entry::IntoPg>::Raw {
            $body
            let relation = [$($rel.cast(),)? ::core::ptr::null_mut()][0];
            // SAFETY: PostgreSQL passed these arguments, and this frame holds only plain values.
            unsafe {
                $crate::pg::entry::run(relation, move || {
                    body($($arg),*).map_err($crate::pg::PgError::from)
                })
            }
        }
    };
}
