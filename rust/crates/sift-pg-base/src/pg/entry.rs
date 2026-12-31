//! Functions that PostgreSQL calls: see [`pg_entry`](crate::pg::pg_entry).

use core::panic::AssertUnwindSafe;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_sys::pg::{Relation, ScanDirection};

use super::{
    McxtOps, McxtRef,
    caught::{PgError, fail_with_kept_panic},
    frame::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push},
};
use crate::kept;

/// An argument that PostgreSQL passes to an entry.
///
/// It cannot be used after the entry returns, so a parameter that claims to live longer does not compile:
///
/// ```compile_fail,E0716
/// use sift_pg_base::pg::{McxtRef, PgError, pg_entry};
/// type Forever = McxtRef<'static>;
/// #[pg_entry]
/// fn keep(cx: Forever) -> Result<(), PgError> {
///     let _ = cx;
///     Ok(())
/// }
/// ```
///
/// ```compile_fail,E0716
/// use sift_pg_base::pg::{PgError, pg_entry};
/// #[pg_entry(slice(values, count))]
/// fn keep(values: &'static [i64]) -> Result<i64, PgError> {
///     Ok(values.iter().sum())
/// }
/// ```
///
/// ```
/// use sift_pg_base::pg::{McxtRef, PgError, pg_entry};
/// #[pg_entry(slice(values, count))]
/// fn borrow(cx: McxtRef<'_>, values: &[i64]) -> Result<i64, PgError> {
///     let _ = cx;
///     Ok(values.iter().sum())
/// }
/// ```
pub trait FromPg<'a>: Sized {
    type Raw: Copy;

    /// # Safety
    /// `raw` must be what PostgreSQL passed for this parameter, and the result must not be used after
    /// the entry returns.
    unsafe fn from_pg(raw: Self::Raw, call: &'a CallScope) -> Result<Self, PgError>;
}

/// The running call of an entry. Arguments borrow it, so that none can claim a longer life.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct CallScope;

/// A value that an entry returns to PostgreSQL.
pub trait IntoPg {
    type Raw: Copy;

    fn into_pg(self) -> Self::Raw;
}

macro_rules! plain {
    ($($t:ty),*) => {$(
        impl FromPg<'_> for $t {
            type Raw = $t;

            #[inline]
            unsafe fn from_pg(raw: $t, _: &CallScope) -> Result<Self, PgError> {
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

plain!(bool, i8, i16, i32, i64, u8, u16, u32, u64, usize, f32, f64, ScanDirection);
#[cfg(not(feature = "pg17"))]
plain!(sift_pg_sys::pg::CompareType);

impl IntoPg for () {
    type Raw = ();

    #[inline]
    fn into_pg(self) {}
}

/// A text that PostgreSQL only reads. `None` is a null pointer.
impl IntoPg for Option<&'static core::ffi::CStr> {
    type Raw = *mut core::ffi::c_char;

    #[inline]
    fn into_pg(self) -> *mut core::ffi::c_char {
        self.map_or(core::ptr::null_mut(), |text| text.as_ptr().cast_mut())
    }
}

impl IntoPg for (bool, u64) {
    type Raw = Self;

    #[inline]
    fn into_pg(self) -> Self {
        self
    }
}

impl<'a> FromPg<'a> for McxtRef<'a> {
    type Raw = *mut HostMemCtx;

    #[inline]
    unsafe fn from_pg(raw: *mut HostMemCtx, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: PostgreSQL passed a context that lives for the call.
        Ok(unsafe { McxtRef::from_raw(raw) })
    }
}

/// A relation that PostgreSQL holds open for the call. `Option<&HostRel>` where it may pass none.
impl<'a> FromPg<'a> for &'a HostRel {
    type Raw = Relation;

    #[inline]
    unsafe fn from_pg(raw: Relation, call: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: the caller upholds the same contract.
        unsafe { Option::<Self>::from_pg(raw, call) }?
            .ok_or_else(|| sift_host::SiftError::invariant("PostgreSQL passed no relation".to_owned()).into())
    }
}

impl<'a> FromPg<'a> for Option<&'a HostRel> {
    type Raw = Relation;

    #[inline]
    unsafe fn from_pg(raw: Relation, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: PostgreSQL passed null or a relation that stays open for the call.
        Ok(unsafe { raw.cast::<HostRel>().as_ref() })
    }
}

/// An array that PostgreSQL passes to an entry as two arguments, a pointer and a count:
/// `#[pg_entry(slice(values, count))]`.
///
/// `&[T]` and `&mut [T]` refuse a null pointer with a count above zero. `Option<&[T]>` is `None` for a
/// null pointer, whatever the count is.
pub trait FromPgSlice<'a>: Sized {
    type Item;

    /// # Safety
    /// As [`FromPg::from_pg`], for both parameters. The items must be initialized, and nothing else may
    /// use them during the entry if `Self` can change them.
    unsafe fn from_pg(first: *mut Self::Item, count: i32, call: &'a CallScope) -> Result<Self, PgError>;
}

fn no_array(count: i32) -> PgError {
    sift_host::SiftError::invariant(format!("PostgreSQL passed no array for {count} values")).into()
}

impl<'a, T> FromPgSlice<'a> for &'a [T] {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32, _: &'a CallScope) -> Result<Self, PgError> {
        match usize::try_from(count) {
            Ok(0) => Ok(&[]),
            // SAFETY: PostgreSQL passed this many items, which live for the call.
            Ok(count) if !first.is_null() => Ok(unsafe { crate::guard::opt_slice(first, count) }),
            _ => Err(no_array(count)),
        }
    }
}

impl<'a, T> FromPgSlice<'a> for &'a mut [T] {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32, _: &'a CallScope) -> Result<Self, PgError> {
        match usize::try_from(count) {
            Ok(0) => Ok(&mut []),
            // SAFETY: as above, and the caller promises exclusive use.
            Ok(count) if !first.is_null() => Ok(unsafe { crate::guard::opt_slice_mut(first, count) }),
            _ => Err(no_array(count)),
        }
    }
}

impl<'a, T> FromPgSlice<'a> for Option<&'a [T]> {
    type Item = T;

    #[inline]
    unsafe fn from_pg(first: *mut T, count: i32, call: &'a CallScope) -> Result<Self, PgError> {
        if first.is_null() {
            return Ok(None);
        }
        // SAFETY: the caller upholds the same contract.
        unsafe { FromPgSlice::from_pg(first, count, call) }.map(Some)
    }
}

/// Runs the body of an entry. An error or a panic is raised in PostgreSQL after every Rust value of
/// the body is gone.
///
/// # Safety
/// Call from PostgreSQL on the backend thread, from a frame without values that need `Drop`.
/// `relation` is null or a relation that stays open for the call.
#[inline]
pub unsafe fn run<T, F: FnOnce() -> Result<T, PgError>>(relation: *mut HostRel, body: F) -> T {
    struct EntryCall<T, F> {
        body: Option<F>,
        out: Option<T>,
    }
    unsafe fn call<T, F: FnOnce() -> Result<T, PgError>>(state: *mut ()) -> Result<(), PgError> {
        // SAFETY: `state` is the value below, used by this one call.
        let state = unsafe { &mut *state.cast::<EntryCall<T, F>>() };
        crate::fault::visit(core::any::type_name::<F>());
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
    let mut frame = core::mem::MaybeUninit::uninit();
    // SAFETY: the push fills the frame, which is popped before an error leaves.
    unsafe {
        sift_ffi_frame_push(frame.as_mut_ptr(), relation);
        let result = match std::panic::catch_unwind(AssertUnwindSafe(|| call(state))) {
            Ok(result) => result,
            Err(payload) => Err(panic_error(payload)),
        };
        sift_ffi_frame_pop(frame.as_mut_ptr());
        if result.is_err() || kept::any() {
            settle(result, frame.as_mut_ptr());
        }
    }
}

/// # Safety
/// As [`run`], with the popped frame of the entry.
#[cold]
#[inline(never)]
unsafe fn settle(result: Result<(), PgError>, frame: *mut CSiftFfiFrame) {
    if let Err(error) = fail_with_kept_panic(result) {
        kept::discard();
        // SAFETY: the caller upholds the same contract, and `raise` consumes the last Rust value.
        unsafe { error.raise(frame) }
    }
}

#[cold]
fn panic_error(payload: Box<dyn core::any::Any + Send>) -> PgError {
    let mut buf = sift_abi::SiftErrBuf::zero();
    // SAFETY: the buffer is local and writable.
    let status = unsafe { crate::guard::report_panic(&raw mut buf, payload) };
    crate::guard::err_from_buf(status, &buf).into()
}

#[repr(C)]
#[derive(Debug)]
pub struct CFinfo {
    api_version: core::ffi::c_int,
}

/// The record that `PG_FUNCTION_INFO_V1` defines.
pub static FUNCTION_INFO: CFinfo = CFinfo { api_version: 1 };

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
            &raw const $crate::pg::entry::FUNCTION_INFO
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
                    body($($arg),*).map($crate::pg::entry::IntoPg::into_pg).map_err($crate::pg::PgError::from)
                })
            }
        }
    };
}
