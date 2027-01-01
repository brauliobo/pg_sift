use crate::bm25::sift_wt_index;
use crate::consts::INDEX_MAX_KEYS;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::unwrap_or_raise;
use crate::index_access::build::progress::doc_deconstruct_array_rs;
use crate::index_access::document::{Document, KeyColumns};
use crate::index_access::host::system::*;
use crate::index_access::pg_call;
use crate::index_access::safe_requests::stored_columns;
use crate::seg_abi::{CSiftAttrSrc, SIFT_ATTR_MAXCOLS};
use crate::write::TableColumns;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_bm25::segment::attributes::AttributeState;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
pub(crate) fn is_intlike(typid: u32) -> bool {
    matches!(typid, BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
/* ---- INCLUDE attributes ---- */
pub(crate) fn attr_array_set_impl(
    d: u64,
    max_n: c_int,
    out_set: &mut *mut i64,
    any_null: &mut bool,
) -> Result<c_int, SiftError> {
    {
        *out_set = ptr::null_mut();
        *any_null = false;
    }
    let mut elemtype = 0u32;
    let mut elems = ptr::null_mut();
    let mut nulls = ptr::null_mut();
    let mut n = 0;
    unsafe { doc_deconstruct_array_rs(d, &mut elemtype, &mut elems, &mut nulls, &mut n) }?;
    if n == 0 || n > max_n {
        unsafe {
            bm25a_pfree(elems.cast());
            bm25a_pfree(nulls.cast());
        }
        return Ok(if n == 0 { 0 } else { -1 });
    }
    let nu = n as usize;
    let (es, ns) = unsafe { (opt_slice(elems, nu), opt_slice(nulls, nu)) };
    let mut vals: Vec<i64> = Vec::with_capacity(nu);
    let mut saw_null = false;
    for i in 0..nu {
        if ns[i] {
            saw_null = true;
        } else {
            vals.push(bm25a_attr_datum(elemtype, es[i]));
        }
    }
    unsafe {
        bm25a_pfree(elems.cast());
        bm25a_pfree(nulls.cast());
        *any_null = saw_null;
    }
    if vals.is_empty() {
        return Ok(0);
    }
    let u = sift_abi::sorted::sort_dedup(&mut vals);
    let cx = unsafe { bm25a_mcxt_current() };
    let raw = sift_pg_base::guard::host_out(ptr::null_mut(), |raw, eb| unsafe {
        bm25a_palloc_try(cx, vals.len() * core::mem::size_of::<i64>(), false, false, raw, eb)
    })?;
    let dst = unsafe {
        {
            let ptr: *mut i64 = raw.cast();
            opt_slice_mut(ptr, u)
        }
    };
    dst.copy_from_slice(&vals[..u]);

    *out_set = raw.cast::<i64>();
    Ok(u as c_int)
}
/// The layout of the columns stored beside the keys: their number, and a bit for each that holds numbers.
pub(crate) fn build_attr_layout(index: &HostRel, types_out: &mut [u32; SIFT_ATTR_MAXCOLS]) -> Result<u16, SiftError> {
    let columns = stored_columns(index)?;
    *types_out = columns.types;
    let numbers = (0..columns.count).filter(|&column| is_intlike(columns.types[column]));
    Ok(numbers.fold(columns.count as u16, |layout, column| layout | 1 << (8 + column)))
}
unsafe extern "C" fn attr_fetch_cb(
    columns: *mut c_void,
    block: u32,
    offsets: *const u16,
    rows: c_int,
    values: *mut i64,
    states: *mut u8,
) {
    // SAFETY: the writer passes the columns of `attr_src_impl`, and has room for every column of the rows.
    let read = unsafe {
        let columns = &*columns.cast::<TableColumns<'_>>();
        let (rows, cells) = (rows as usize, rows as usize * columns.layout().columns());
        states.write_bytes(AttributeState::Unknown as u8, cells);
        let (values, states) = (opt_slice_mut(values, cells), opt_slice_mut(states.cast(), cells));
        columns.read(block, opt_slice(offsets, rows), values, states)
    };
    unwrap_or_raise(read);
}
unsafe extern "C" fn attr_close_cb(columns: *mut c_void) {
    // SAFETY: the writer closes the columns of `attr_src_impl` once.
    drop(unsafe { sift_pg_base::guard::take_raw_box(columns.cast::<TableColumns<'_>>()) });
}
fn attr_src_impl(wt: &sift_abi::HostWriteTarget, mcxt: McxtRef<'_>) -> Result<*mut CSiftAttrSrc, SiftError> {
    // SAFETY: the target has its index open, and the context lives until the writer has closed the columns.
    let columns = unsafe { TableColumns::open(&*sift_wt_index(wt.as_ptr()), mcxt) }?;
    let Some(columns) = columns else {
        return Ok(ptr::null_mut());
    };
    let layout = columns.layout();
    let raw_src = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        bm25a_palloc_try(mcxt.as_ptr(), core::mem::size_of::<CSiftAttrSrc>(), true, false, output, eb)
    })?;
    // SAFETY: the memory has the size of the source.
    unsafe {
        *raw_src.cast::<CSiftAttrSrc>() = CSiftAttrSrc {
            ncols: layout.columns() as c_int,
            intlike: core::array::from_fn(|column| layout.is_integer(column)),
            fetch: Some(attr_fetch_cb),
            arg: Box::into_raw(Box::new(columns)).cast(),
            close: Some(attr_close_cb),
        };
    }
    Ok(raw_src.cast::<CSiftAttrSrc>())
}
/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */
fn text_of(
    index: &HostRel,
    values: &[u64],
    isnull: &[bool],
    cx: McxtRef<'_>,
) -> Result<*mut sift_abi::handles::Varlena, SiftError> {
    // SAFETY: `index` is open, `values`/`isnull` cover its key columns, and `cx` is live.
    unsafe {
        let row =
            KeyColumns::open(index, McxtRef::from_raw(ptr::null_mut()))?.row(values.as_ptr().cast(), isnull.as_ptr());
        Ok(row.document(cx)?.map_or(ptr::null_mut(), Document::as_ptr))
    }
}
pub unsafe extern "C" fn sift_bm25_assemble_doc(
    index: *mut HostRel,
    values: *const u64,
    isnull: *const bool,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::handles::Varlena {
    pg_call(index, || unsafe {
        text_of(&*index, opt_slice(values, INDEX_MAX_KEYS), opt_slice(isnull, INDEX_MAX_KEYS), McxtRef::from_raw(cx))
    })
}
pub unsafe extern "C" fn sift_bm25_slot_doc(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    slot: *mut sift_abi::HostSlot,
    estate: *mut sift_abi::PgExecutorState,
) -> *mut sift_abi::handles::Varlena {
    pg_call(index, || unsafe {
        let mut values = [0u64; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        bm25a_doc_slot_values_try(&*heap, info, slot, estate, &mut values, &mut isnull)?;
        text_of(&*index, &values, &isnull, McxtRef::from_raw(ptr::null_mut()))
    })
}
pub fn sift_attr_array_set(d: u64, max_n: c_int, out_set: &mut *mut i64, any_null: &mut bool) -> c_int {
    pg_call(ptr::null_mut(), || attr_array_set_impl(d, max_n, out_set, any_null))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_src(
    wt: *mut sift_abi::HostWriteTarget,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftAttrSrc {
    pg_call(ptr::null_mut(), || unsafe { attr_src_impl(&*wt, McxtRef::from_raw(mcxt)) })
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_index_access_doc: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_bm25_assemble_doc as *const (), sift_bm25_slot_doc as *const ()]);
