//! The call that the function manager passes to an SQL function.

use core::ptr;
use sift_abi::HostCallInfo;

use super::{caught::PgError, entry};

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CNullableDatum {
    value: u64,
    isnull: bool,
}

/// `FunctionCallInfoBaseData`.
#[repr(C)]
#[derive(Debug)]
pub struct CCallInfo {
    flinfo: *mut u8,
    context: *mut u8,
    resultinfo: *mut u8,
    fncollation: u32,
    isnull: bool,
    nargs: i16,
    args: [CNullableDatum; 0],
}

/// An SQL argument of a type that PostgreSQL passes by value.
pub trait FromDatum {
    fn from_datum(datum: u64) -> Self;
}

/// An SQL result. `None` is NULL.
pub trait IntoDatum {
    fn into_datum(self) -> Option<u64>;
}

macro_rules! by_value {
    ($($t:ty: |$d:ident| $from:expr, |$v:ident| $into:expr;)*) => {$(
        impl FromDatum for $t {
            #[inline]
            fn from_datum($d: u64) -> Self {
                $from
            }
        }

        impl IntoDatum for $t {
            #[inline]
            fn into_datum(self) -> Option<u64> {
                let $v = self;
                Some($into)
            }
        }
    )*};
}

by_value! {
    bool: |d| d as u8 != 0, |v| u64::from(v);
    i16:  |d| d as i16, |v| v as u64;
    i32:  |d| d as i32, |v| v as u64;
    i64:  |d| d as i64, |v| v as u64;
    u32:  |d| d as u32, |v| u64::from(v);
    f32:  |d| f32::from_bits(d as u32), |v| u64::from(v.to_bits());
    f64:  |d| f64::from_bits(d), |v| v.to_bits();
}

impl IntoDatum for () {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        Some(0)
    }
}

impl<T: IntoDatum> IntoDatum for Option<T> {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        self.and_then(T::into_datum)
    }
}

/// The arguments of the running SQL function, which cannot be kept after it returns:
///
/// ```compile_fail,E0308
/// use sift_pg_base::pg::{PgError, SqlCall, pg_entry};
/// #[pg_entry(sql)]
/// pub fn keep(call: SqlCall<'static>) -> Result<Option<i64>, PgError> {
///     Ok(call.arg(0))
/// }
/// ```
#[derive(Debug)]
pub struct SqlCall<'a>(&'a CCallInfo, &'a [CNullableDatum]);

/// The arguments of a call that a function still takes as a handle.
pub trait CallArgs {
    fn args(&self) -> SqlCall<'_>;
}

impl CallArgs for HostCallInfo {
    #[inline]
    fn args(&self) -> SqlCall<'_> {
        // SAFETY: a `&HostCallInfo` is the running call.
        unsafe { SqlCall::from_raw(self.as_ptr().cast()) }
    }
}

impl SqlCall<'_> {
    /// # Safety
    /// The function manager passed `call`, and keeps it and its `nargs` arguments alive and unchanged.
    #[inline]
    unsafe fn from_raw(call: *const CCallInfo) -> Self {
        // SAFETY: the caller upholds the contract.
        unsafe {
            let nargs = usize::from((*call).nargs.unsigned_abs());
            Self(&*call, crate::guard::opt_slice((&raw const (*call).args).cast(), nargs))
        }
    }

    /// Whether argument `index` is NULL or was not passed.
    #[inline]
    pub fn is_null(&self, index: usize) -> bool {
        self.1.get(index).is_none_or(|arg| arg.isnull)
    }

    /// Argument `index`, or zero when it is NULL.
    #[inline]
    pub fn value<T: FromDatum + Default>(&self, index: usize) -> T {
        self.arg(index).unwrap_or_default()
    }

    pub fn collation(&self) -> u32 {
        self.0.fncollation
    }

    /// Argument `index`, or `None` when it is NULL or was not passed.
    #[inline]
    pub fn arg<T: FromDatum>(&self, index: usize) -> Option<T> {
        self.1.get(index).filter(|arg| !arg.isnull).map(|arg| T::from_datum(arg.value))
    }
}

/// # Safety
/// As [`entry::run`]; the function manager passed `call`.
#[inline]
pub unsafe fn run<T: IntoDatum, E>(call: *mut CCallInfo, body: for<'a> fn(SqlCall<'a>) -> Result<T, E>) -> u64
where
    PgError: From<E>,
{
    // SAFETY: the function manager keeps the call and its `nargs` arguments alive and unchanged.
    unsafe {
        let datum = entry::run(ptr::null_mut(), move || {
            let datum = body(SqlCall::from_raw(call))?.into_datum();
            Ok((datum.is_none(), datum.unwrap_or_default()))
        });
        (*call).isnull = datum.0;
        datum.1
    }
}
