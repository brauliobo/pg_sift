use super::pg_syms::InitMaterializedSRF;
use core::ffi::CStr;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::guard;

const MAX_COLUMNS: usize = 20;

unsafe extern "C" {
    fn bm25_pg_row(
        call: &HostCallInfo,
        kinds: *const u8,
        values: *const u64,
        nulls: *const bool,
        count: i32,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// A column of a row that a function of SQL returns.
#[derive(Clone, Copy, Debug)]
pub(super) enum Value<'a> {
    Null,
    Int8(i64),
    Int4(i32),
    Bool(bool),
    Float8(f64),
    Text(&'a CStr),
    Time(i64),
    #[cfg_attr(not(feature = "testing"), expect(dead_code, reason = "only test functions return rows of a table"))]
    Tid(&'a CItemPointerData),
    #[cfg(feature = "testing")]
    Bytea(&'a [u8]),
    #[cfg(feature = "testing")]
    Float4(f32),
}

impl Value<'_> {
    pub(super) const fn count(count: u64) -> Self {
        Self::Int8(count as i64)
    }

    pub(super) fn or_null(self, known: bool) -> Self {
        if known { self } else { Self::Null }
    }

    /// The code of the type in `bm25_pg_row`, and the bits of the value.
    fn encode(self) -> Result<(u8, u64), SiftError> {
        Ok(match self {
            Self::Null => (0, 0),
            Self::Int8(value) => (0, value as u64),
            Self::Int4(value) => (1, value as u64),
            Self::Bool(value) => (2, u64::from(value)),
            Self::Float8(value) => (3, value.to_bits()),
            Self::Text(text) => (4, text.as_ptr().expose_provenance() as u64),
            Self::Time(value) => (5, value as u64),
            Self::Tid(tid) => (6, ptr::from_ref(tid).expose_provenance() as u64),
            #[cfg(feature = "testing")]
            Self::Bytea(bytes) => (6, super::host::bytea(bytes)?),
            #[cfg(feature = "testing")]
            Self::Float4(value) => (7, u64::from(value.to_bits())),
        })
    }
}

fn put<const N: usize>(call: &HostCallInfo, row: [Value<'_>; N], result: Option<&mut u64>) -> Result<(), SiftError> {
    const { assert!(N <= MAX_COLUMNS) };
    let (mut kinds, mut values) = ([0; N], [0; N]);
    for (at, value) in row.into_iter().enumerate() {
        (kinds[at], values[at]) = value.encode()?;
    }
    let nulls = row.map(|value| matches!(value, Value::Null));
    let out = result.map_or(ptr::null_mut(), |r| ptr::from_mut(r));
    // SAFETY: the arrays have a value for each column, and texts and rows live as long as `row`.
    unsafe { host_status!(bm25_pg_row, call, kinds.as_ptr(), values.as_ptr(), nulls.as_ptr(), N as i32, out) }
}

/// The row that a function returns.
pub(super) fn result<const N: usize>(call: &HostCallInfo, row: [Value<'_>; N]) -> Result<Option<u64>, SiftError> {
    let mut datum = 0;
    put(call, row, Some(&mut datum))?;
    Ok(Some(datum))
}

/// The rows of a function that returns a set.
#[derive(Debug)]
pub(super) struct ResultSet<'a> {
    call: &'a HostCallInfo,
}

impl<'a> ResultSet<'a> {
    pub(super) fn begin(call: &'a HostCallInfo) -> Result<Self, SiftError> {
        // SAFETY: the call is running.
        guard(|| unsafe { InitMaterializedSRF(call.as_ptr(), 0) })?;
        Ok(Self { call })
    }

    pub(super) fn put<const N: usize>(&self, row: [Value<'_>; N]) -> Result<(), SiftError> {
        put(self.call, row, None)
    }
}
