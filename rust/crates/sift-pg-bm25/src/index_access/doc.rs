#[cfg(not(feature = "host-embed"))]
use crate::consts::INDEX_MAX_KEYS;
use crate::guard::opt_slice;
#[cfg(not(feature = "host-embed"))]
use crate::index_access::document::{Document, KeyColumns};
use crate::index_access::host::system::*;
use crate::index_access::pg_call;
use crate::index_access::safe_requests::stored_columns;
use crate::seg_abi::SIFT_ATTR_MAXCOLS;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
#[cfg(not(feature = "host-embed"))]
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg::{borrow::PgRef, planner};
use sift_pg_base::sys::pg;
#[inline]
pub(crate) fn is_intlike(typid: u32) -> bool {
    matches!(typid, BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
pub(crate) struct AttrSet {
    pub has_null: bool,
    pub values: Vec<i64>,
}

/// # Safety
/// The array datum must be live in the current context for the borrow.
pub(crate) unsafe fn array<'a>(datum: usize) -> Result<PgRef<'a, pg::ArrayType>, SiftError> {
    let raw = super::guarded_call(|| unsafe { pg::pg_detoast_datum(pg::DatumGetPointer(datum)) })?;
    unsafe { planner::live(raw) }
}
pub(crate) fn with_elements<T>(
    array: PgRef<'_, pg::ArrayType>,
    read: impl FnOnce(&[usize], &[bool]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let parts = planner::deconstruct(array)?;
    let n = parts.count as usize;
    unsafe {
        let result = read(opt_slice(parts.values, n), opt_slice(parts.nulls, n));
        bm25a_pfree(parts.values);
        bm25a_pfree(parts.nulls);
        result
    }
}
pub(crate) fn attr_set(array: PgRef<'_, pg::ArrayType>) -> Result<AttrSet, SiftError> {
    let element = unsafe { (*array.as_ptr()).elemtype };
    with_elements(array, |values, nulls| {
        let mut items: Vec<_> = values
            .iter()
            .zip(nulls)
            .filter(|(_, null)| !**null)
            .map(|(&value, _)| bm25a_attr_datum(element, value as u64))
            .collect();
        let has_null = items.len() != values.len();
        let count = sift_abi::sorted::sort_dedup(&mut items);
        items.truncate(count);
        Ok(AttrSet { values: items, has_null })
    })
}
/// The layout of the columns stored beside the keys: their number, and a bit for each that holds numbers.
pub(crate) fn build_attr_layout(index: &HostRel, types_out: &mut [u32; SIFT_ATTR_MAXCOLS]) -> Result<u16, SiftError> {
    let columns = stored_columns(index)?;
    *types_out = columns.types;
    let numbers = (0..columns.count).filter(|&column| is_intlike(columns.types[column]));
    Ok(numbers.fold(columns.count as u16, |layout, column| layout | 1 << (8 + column)))
}
/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */
#[cfg(not(feature = "host-embed"))]
fn text_of<'a>(
    index: &'a HostRel,
    values: &'a [u64],
    isnull: &'a [bool],
    cx: McxtRef<'a>,
) -> Result<Option<Document<'a>>, SiftError> {
    // SAFETY: `index` is open, `values`/`isnull` cover its key columns, and `cx` is live.
    unsafe {
        let row = KeyColumns::open(index, McxtRef::from_raw(ptr::null_mut()))?.row(values, isnull);
        Ok(row.document(cx)?)
    }
}
#[cfg(not(feature = "host-embed"))]
pub unsafe extern "C" fn sift_bm25_assemble_doc(
    index: *mut HostRel,
    values: *const u64,
    isnull: *const bool,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::handles::Varlena {
    pg_call(unsafe { index.as_ref() }, || unsafe {
        text_of(&*index, opt_slice(values, INDEX_MAX_KEYS), opt_slice(isnull, INDEX_MAX_KEYS), McxtRef::from_raw(cx))
            .map(|doc| doc.map_or(ptr::null_mut(), |d| d.text.as_ptr()))
    })
}
#[cfg(not(feature = "host-embed"))]
pub unsafe extern "C" fn sift_bm25_slot_doc(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    slot: *mut sift_abi::HostSlot,
    estate: *mut sift_abi::PgExecutorState,
) -> *mut sift_abi::handles::Varlena {
    pg_call(unsafe { index.as_ref() }, || unsafe {
        let mut values = [0u64; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        bm25a_doc_slot_values_try(&*heap, &*info, &*slot, &*estate, &mut values, &mut isnull)?;
        text_of(&*index, &values, &isnull, McxtRef::from_raw(ptr::null_mut()))
            .map(|doc| doc.map_or(ptr::null_mut(), |d| d.text.as_ptr()))
    })
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_index_access_doc: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_bm25_assemble_doc as *const (), sift_bm25_slot_doc as *const ()]);

pub(crate) unsafe fn query_texts<'a>(datum: usize) -> Result<Vec<&'a [u8]>, SiftError> {
    with_elements(unsafe { array(datum)? }, |values, nulls| {
        values
            .iter()
            .zip(nulls)
            .filter(|(_, null)| !**null)
            .map(|(&value, _)| {
                super::guarded_call(|| unsafe {
                    let text = pg::pg_detoast_datum_packed(pg::DatumGetPointer(value));
                    crate::dispatch::pos_text_slice(&*text.cast())
                })
            })
            .collect()
    })
}
