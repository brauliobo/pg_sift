//! Functions that PostgreSQL calls: see [`pg_entry`](crate::pg::pg_entry).

use core::panic::AssertUnwindSafe;
use sift_abi::HostMemCtx;
#[doc(hidden)]
pub use sift_abi::HostRel;
use sift_pg_sys::pg::{Relation, ScanDirection};

use super::{
    caught::{PgError, fail_with_kept_panic},
    frame::{CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push},
    rel_kind::{AccessMethod, IndexRel, Ours, TableRel, narrow},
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

/// Types that C and Rust pass alike. A crate uses it for its own `#[repr(C)]` structs.
#[macro_export]
macro_rules! pg_plain {
    ($(impl<$($of:ident),+> $t:ty),+ $(,)?) => { $($crate::pg_plain!(@one [$($of),+] $t);)+ };
    (@one [$($of:ident),*] $t:ty) => {
        $crate::pg_by_address!(@one [$($of),*] $t);

        impl<$($of),*> $crate::pg::entry::FromPg<'_> for $t {
            type Raw = $t;

            #[inline]
            unsafe fn from_pg(raw: $t, _: &$crate::pg::entry::CallScope) -> Result<Self, $crate::pg::PgError> {
                Ok(raw)
            }
        }

        impl<$($of),*> $crate::pg::entry::IntoPg for $t {
            type Raw = $t;

            #[inline]
            fn into_pg(self) -> $t {
                self
            }
        }
    };
    ($($t:ty),+ $(,)?) => { $($crate::pg_plain!(@one [] $t);)+ };
}

pg_plain!(bool, i8, i16, i32, i64, i128, u8, u16, u32, u64, usize, f32, f64, ScanDirection);
#[cfg(not(feature = "pg17"))]
pg_plain!(sift_pg_sys::pg::CompareType);
pg_plain!(impl<T> *const T, impl<T> *mut T);
pg_plain!(sift_host::engine_abi_types::CMetaPeek);

macro_rules! callbacks {
    ($($($of:ident)+;)*) => {$(
        pg_plain!(impl<R, $($of),+> unsafe extern "C" fn($($of),+) -> R);
        pg_plain!(impl<R, $($of),+> Option<unsafe extern "C" fn($($of),+) -> R>);
    )*};
}

callbacks!(A; A B; A B C; A B C D; A B C D E; A B C D E F;);

fn no_value() -> PgError {
    sift_host::SiftError::invariant("PostgreSQL passed no value for a parameter that needs one").into()
}

/// A type that an entry takes as `&T`: [`pg_plain!`](crate::pg_plain) and [`pg_by_address!`](crate::pg_by_address) implement it.
pub trait ByAddress: Sized {
    /// The pointer as PostgreSQL or C declares it.
    type Raw: Copy;

    fn address(raw: Self::Raw) -> *const Self;

    /// Refuses a value that is not what the type promises.
    #[inline]
    fn check(&self) -> Result<(), PgError> {
        Ok(())
    }
}

/// Types that an entry takes only as `&T`. A crate uses it for its own `#[repr(C)]` structs that C passes by address.
#[macro_export]
macro_rules! pg_by_address {
    (@one [$($of:ident),*] $t:ty) => {
        impl<$($of),*> $crate::pg::entry::ByAddress for $t {
            type Raw = *const $t;

            #[inline]
            fn address(raw: *const $t) -> *const $t {
                raw
            }
        }
    };
    ($($t:ty),+ $(,)?) => { $($crate::pg_by_address!(@one [] $t);)+ };
}

macro_rules! handles {
    ($($t:ty, $raw:ty;)+) => { $(
        impl ByAddress for $t {
            type Raw = $raw;

            #[inline]
            fn address(raw: $raw) -> *const $t {
                raw.cast_const().cast()
            }
        }
    )+ };
}

handles! {
    HostRel, Relation;
    HostMemCtx, *mut HostMemCtx;
}

crate::pg_by_address!(sift_abi::HostMaintOps);

macro_rules! rel_handles {
    ($([$($param:tt)*] $t:ty, $host:expr;)+) => { $(
        /// A relation of one kind: an entry that takes `&ColumnIndex` refuses any other relation with 42809.
        impl<$($param)*> ByAddress for $t {
            type Raw = Relation;

            #[inline]
            fn address(raw: Relation) -> *const Self {
                raw.cast_const().cast()
            }

            #[inline]
            fn check(&self) -> Result<(), PgError> {
                narrow::<Self>($host(self)).map(drop)
            }
        }
    )+ };
}

rel_handles! {
    [] IndexRel, core::ops::Deref::deref;
    [] TableRel, core::ops::Deref::deref;
    [A: AccessMethod] Ours<A>, Ours::as_host;
}

/// The value must be initialized, and nothing may change it during the entry. A handle such as [`HostRel`] or
/// a memory context hides what PostgreSQL changes, and only has to stay open for the call.
impl<'a, T: ByAddress> FromPg<'a> for Option<&'a T> {
    type Raw = T::Raw;

    #[inline]
    unsafe fn from_pg(raw: T::Raw, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: null, or a value that lives for the call.
        let value = unsafe { T::address(raw).as_ref() };
        value.map_or(Ok(()), T::check)?;
        Ok(value)
    }
}

/// The value must be initialized, and nothing else may use it during the entry.
impl<'a, T> FromPg<'a> for Option<&'a mut T> {
    type Raw = *mut T;

    #[inline]
    unsafe fn from_pg(raw: *mut T, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: null, or a value that lives for the call and that only the entry uses.
        Ok(unsafe { raw.as_mut() })
    }
}

macro_rules! needs_value {
    ($([$($bound:tt)*] $reference:ty;)+) => { $(
        /// As for the `Option`, and a null pointer is an error.
        impl<'a, T $($bound)*> FromPg<'a> for $reference {
            type Raw = <Option<Self> as FromPg<'a>>::Raw;

            #[inline]
            unsafe fn from_pg(raw: Self::Raw, call: &'a CallScope) -> Result<Self, PgError> {
                // SAFETY: the caller upholds the same contract.
                unsafe { Option::<Self>::from_pg(raw, call) }?.ok_or_else(no_value)
            }
        }
    )+ };
}

needs_value! {
    [: ByAddress] &'a T;
    [] &'a mut T;
}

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
        [export $marker:literal $abi:literal $(, relation = $rel:ident)?]
        $(#[$meta:meta])* $vis:vis fn $($function:tt)*
    ) => {
        $crate::__pg_entry!(@marker $marker);
        $crate::__pg_entry! {
            [local $abi $(, relation = $rel)?] #[unsafe(no_mangle)] $(#[$meta])* $vis fn $($function)*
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
        [local $abi:literal $(, relation = $rel:ident)?]
        $(#[$meta:meta])*
        $vis:vis fn $name:ident($($raw:tt)*) -> Result<$ret:ty, $err:ty> { $($arg:expr,)* } $body:item
    ) => {
        $(#[$meta])*
        /// # Safety
        /// Only PostgreSQL may call this, with the arguments its interface defines.
        $vis unsafe extern $abi fn $name($($raw)*) -> <$ret as $crate::pg::entry::IntoPg>::Raw {
            $body
            let none = ::core::ptr::null::<$crate::pg::entry::HostRel>();
            let relation = [$($rel as *const $crate::pg::entry::HostRel,)? none][0].cast_mut();
            // SAFETY: PostgreSQL passed these arguments, and this frame holds only plain values.
            unsafe {
                $crate::pg::entry::run(relation, move || {
                    body($($arg),*).map($crate::pg::entry::IntoPg::into_pg).map_err($crate::pg::PgError::from)
                })
            }
        }
    };
}
