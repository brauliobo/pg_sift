use super::pg_syms::InitMaterializedSRF;
use core::ffi::CStr;
use core::ptr;
use sift_abi::HostCallInfo;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_sys::pg::{self, PointerGetDatum, ReturnSetInfo};

const MAX_COLUMNS: usize = 20;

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
    let mut nulls = row.map(|value| matches!(value, Value::Null));
    // SAFETY: `call` is a live `FunctionCallInfo`; `values` and `nulls` cover all `N` columns.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut datums = [0usize; N];
            for i in 0..N {
                datums[i] = if nulls[i] {
                    0
                } else {
                    match kinds[i] {
                        0 | 3 | 5 | 6 => values[i] as usize,
                        1 => (values[i] as i32) as usize,
                        2 => usize::from(values[i] != 0),
                        4 => PointerGetDatum(pg::cstring_to_text(ptr::with_exposed_provenance(values[i] as usize))),
                        _ => (values[i] as u32) as usize,
                    }
                };
            }
            if let Some(res) = result {
                *res = sift_pg_base::pg::server::sift_result_row(
                    ptr::from_ref(call).cast_mut(),
                    datums.as_mut_ptr().cast(),
                    nulls.as_mut_ptr(),
                );
            } else {
                let rs =
                    (*ptr::from_ref(call).cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<ReturnSetInfo>();
                pg::tuplestore_putvalues((*rs).setResult, (*rs).setDesc, datums.as_mut_ptr(), nulls.as_mut_ptr());
            }
        })
    }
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
        crate::pg_guard! { InitMaterializedSRF(call.as_ptr(), 0) }?;
        Ok(Self { call })
    }

    pub(super) fn put<const N: usize>(&self, row: [Value<'_>; N]) -> Result<(), SiftError> {
        put(self.call, row, None)
    }
}
