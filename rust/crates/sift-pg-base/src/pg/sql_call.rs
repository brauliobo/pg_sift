//! The call that the function manager passes to an SQL function.

use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostCallInfo;
use sift_host::SiftError;
use sift_pg_sys::pg as pg_sys;
use sift_pg_sys::pg::{FunctionCallInfoBaseData, NullableDatum};

use super::{caught::PgError, entry, exprs, guard, server};

/// An SQL argument of a type that PostgreSQL passes by value.
pub trait FromDatum {
    fn from_datum(datum: u64) -> Self;
}

/// An SQL result. `None` is NULL.
pub trait IntoDatum {
    fn into_datum(self) -> Option<u64>;
}

/// A `text` result.
#[derive(Clone, Copy, Debug)]
pub struct SqlText(u64);

impl SqlText {
    pub fn new(text: impl AsRef<[u8]>) -> Result<Self, SiftError> {
        let text = text.as_ref();
        let len = i32::try_from(text.len())
            .map_err(|_| SiftError::invariant("a text result is longer than PostgreSQL allows"))?;
        // SAFETY: the function reads `len` bytes of the text, and the guard catches an error.
        let datum = guard(|| unsafe { server::cstring_to_text_with_len(text.as_ptr().cast(), len) })?;
        Ok(Self(datum as u64))
    }
}

impl IntoDatum for SqlText {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        Some(self.0)
    }
}

/// A result of a row type.
#[derive(Clone, Copy, Debug)]
pub struct Row(u64);

impl IntoDatum for Row {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        Some(self.0)
    }
}

/// The set of rows that an SQL function returns.
#[derive(Debug)]
pub struct SetRows<'call> {
    info: NonNull<pg_sys::ReturnSetInfo>,
    call: PhantomData<&'call FunctionCallInfoBaseData>,
}

impl SetRows<'_> {
    /// The result record, for a writer in C.
    pub const fn as_ptr(&mut self) -> *mut pg_sys::ReturnSetInfo {
        self.info.as_ptr()
    }

    /// The types of the columns that the query expects.
    pub fn column_types(&self) -> impl ExactSizeIterator<Item = u32> + '_ {
        // SAFETY: `InitMaterializedSRF` set the descriptor, which lives as long as the query.
        column_types_ptr(unsafe { &*(*self.info.as_ptr()).setDesc.cast() })
    }

    /// # Safety
    /// Each value whose null flag is false is a datum of the type of its column.
    pub unsafe fn put(&mut self, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        let columns = self.column_types().len();
        if values.len() < columns || nulls.len() < columns {
            return Err(SiftError::invariant("a result row is shorter than its columns"));
        }
        // SAFETY: the arrays have a value for each column, and the caller promises their types.
        Ok(guard(|| unsafe {
            let info = self.info.as_ptr();
            pg_sys::tuplestore_putvalues((*info).setResult, (*info).setDesc, values.as_ptr(), nulls.as_ptr());
        })?)
    }
}

/// The types of the columns of `desc`.
///
/// # Safety
/// `desc` is the descriptor of a row, and stays alive while the types are read.
pub unsafe fn column_types(desc: &sift_abi::PgTupleDesc) -> impl ExactSizeIterator<Item = u32> + '_ {
    // SAFETY: the caller upholds the contract.
    column_types_ptr(unsafe { &*ptr::from_ref(desc).cast() })
}

fn column_types_ptr(desc: &sift_pg_sys::pg::TupleDescData) -> impl ExactSizeIterator<Item = u32> + '_ {
    let desc = ptr::from_ref(desc);
    // SAFETY: the descriptor is live and has this many columns.
    let count = unsafe { sift_pg_sys::pg_tupdesc_natts(desc) };
    (0..usize::try_from(count).unwrap_or(0))
        .map(move |at| unsafe { sift_pg_sys::pg_att_type(sift_pg_sys::pg_tupdesc_full_attr(desc, at)) })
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
    u64:  |d| d, |v| v;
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
pub struct SqlCall<'a>(&'a FunctionCallInfoBaseData, &'a [NullableDatum]);

/// The arguments of a call that a function still takes as a handle.
pub trait CallArgs {
    fn args(&self) -> SqlCall<'_>;
}

impl CallArgs for HostCallInfo {
    #[inline]
    fn args(&self) -> SqlCall<'_> {
        // SAFETY: a `&HostCallInfo` is the running call.
        SqlCall::from_raw(unsafe { &*self.as_ptr().cast() })
    }
}

impl<'a> SqlCall<'a> {
    #[inline]
    fn from_raw(call: &'a FunctionCallInfoBaseData) -> Self {
        let nargs = usize::from(call.nargs.unsigned_abs());
        // SAFETY: the function manager keeps `call` and its `nargs` arguments alive.
        Self(call, unsafe { crate::guard::opt_slice((&raw const call.args).cast(), nargs) })
    }

    /// The running call handle, for helpers that still take `&HostCallInfo`.
    #[inline]
    pub const fn host(&self) -> &'a HostCallInfo {
        // SAFETY: `HostCallInfo` is the opaque wrapper around `FunctionCallInfoBaseData`.
        unsafe { &*ptr::from_ref(self.0).cast() }
    }

    pub(super) const fn as_ptr(&self) -> *mut sift_pg_sys::pg::FunctionCallInfoBaseData {
        ptr::from_ref(self.0).cast_mut().cast()
    }

    /// Borrowed call handle for crates bridging legacy `HostCallInfo` SQL helpers.
    #[inline]
    pub const fn host_call(&self) -> &HostCallInfo {
        // SAFETY: `HostCallInfo` is an opaque handle to `FunctionCallInfoBaseData`.
        unsafe { &*ptr::from_ref(self.0).cast::<HostCallInfo>() }
    }

    /// Argument `index` of a type that the caller knows from the SQL declaration.
    pub(super) fn datum(&self, index: usize) -> Option<sift_pg_sys::pg::Datum> {
        self.arg::<i64>(index).map(|value| value as sift_pg_sys::pg::Datum)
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

    /// The bytes of the `text` argument `index`, or `None` when it is NULL or was not passed.
    pub fn text(&self, index: usize) -> Result<Option<Vec<u8>>, SiftError> {
        // SAFETY: the caller knows from the SQL declaration that the argument is a text.
        self.datum(index).map(exprs::text_bytes).transpose()
    }

    /// The type of argument `index` in the calling query.
    pub fn arg_type(&self, index: usize) -> Result<u32, SiftError> {
        let index = i32::try_from(index).map_err(|_| SiftError::invariant("no such argument"))?;
        // SAFETY: the function manager filled in the record of the function.
        Ok(guard(|| unsafe { pg_sys::get_fn_expr_argtype(self.0.flinfo.cast(), index) })?)
    }

    /// The set of rows that this function returns.
    pub fn rows(&self) -> Result<SetRows<'_>, SiftError> {
        // SAFETY: the call is live, and the function reports an error for a caller that takes no set.
        guard(|| unsafe { server::InitMaterializedSRF(self.as_ptr().cast(), 0) })?;
        let info = NonNull::new(self.0.resultinfo.cast())
            .ok_or_else(|| SiftError::invariant("a set function has no result record"))?;
        Ok(SetRows { info, call: PhantomData })
    }

    /// The types of the columns of the row that this function is declared to return.
    pub fn row_column_types(&self) -> Result<impl ExactSizeIterator<Item = u32> + '_, SiftError> {
        let mut desc = ptr::null_mut();
        crate::guard::call_host(|err| {
            // SAFETY: the call is live, and the function reports its error in `err`.
            unsafe { server::sift_result_desc(self.as_ptr().cast(), &raw mut desc, err) }
        })?;
        // SAFETY: PostgreSQL made the descriptor in the memory of this call.
        Ok(column_types_ptr(unsafe { &*desc.cast_const().cast() }))
    }

    /// The row that this function returns.
    ///
    /// # Safety
    /// The function is declared to return a row of `N` columns, and each value whose null flag is false is a datum of
    /// the type of its column.
    pub unsafe fn row<const N: usize>(&self, mut values: [u64; N], mut nulls: [bool; N]) -> Result<Row, SiftError> {
        // SAFETY: the caller promises that the arrays fit the declared row.
        let datum = guard(|| unsafe {
            server::sift_result_row(self.as_ptr().cast(), values.as_mut_ptr(), nulls.as_mut_ptr())
        })?;
        Ok(Row(datum))
    }

    pub fn collation(&self) -> u32 {
        self.0.fncollation
    }

    /// Argument `index`, or `None` when it is NULL or was not passed.
    #[inline]
    pub fn arg<T: FromDatum>(&self, index: usize) -> Option<T> {
        self.1.get(index).filter(|arg| !arg.isnull).map(|arg| T::from_datum(arg.value as u64))
    }
}

/// # Safety
/// As [`entry::run`]; the function manager passed `call`.
#[inline]
pub unsafe fn run<T: IntoDatum, E>(
    call: *mut FunctionCallInfoBaseData,
    body: for<'a> fn(SqlCall<'a>) -> Result<T, E>,
) -> u64
where
    PgError: From<E>,
{
    // SAFETY: the function manager keeps the call and its `nargs` arguments alive and unchanged.
    unsafe {
        let datum = entry::run(ptr::null_mut(), move || {
            let datum = body(SqlCall::from_raw(&*call))?.into_datum();
            Ok((datum.is_none(), datum.unwrap_or_default()))
        });
        (*call).isnull = datum.0;
        datum.1
    }
}
