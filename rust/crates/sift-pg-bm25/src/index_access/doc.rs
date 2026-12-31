use crate::consts::INDEX_MAX_KEYS;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::index_access::build::progress::{attr_src_alloc_rs, attr_src_close_rs, doc_deconstruct_array_rs};
use crate::index_access::document::{Document, KeyColumns};
use crate::index_access::host::system::*;
use crate::index_access::pg_call;
use crate::index_access::requests::Request;
use crate::index_access::safe_requests::{stored_columns, visit_phase};
use crate::seg_abi::{CSiftAttrSrc, SIFT_ATTR_MAXCOLS};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
const PHASE_BM25_ATTR_SOURCE: c_int = 5;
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
struct HeapAttrState {
    heap: *mut HostRel,
    slot: *mut sift_abi::HostSlot,
    ncols: c_int,
    attnos: [i16; SIFT_ATTR_MAXCOLS],
    types: [u32; SIFT_ATTR_MAXCOLS],
    intlike: [bool; SIFT_ATTR_MAXCOLS],
}
unsafe extern "C" fn attr_fetch_cb(
    arg: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    vals: *mut i64,
    state: *mut u8,
) {
    let h = unsafe { &*(arg.cast::<HeapAttrState>()) };
    let mut eb = SiftErrBuf::default();
    let mut request = super::requests::ReadAttributes {
        heap: h.heap.cast(),
        slot: h.slot.cast(),
        block: blk.into(),
        offsets: crate::host::ffi_input(offs),
        rows: n.into(),
        columns: h.ncols.into(),
        attributes: crate::host::ffi_input(h.attnos.as_ptr()),
        types: crate::host::ffi_input(h.types.as_ptr()),
        intlike: crate::host::ffi_input(h.intlike.as_ptr()),
        values: vals.cast(),
        status: state.cast(),
        use_table: !h.slot.is_null(),
    };
    let st = unsafe { request.call(&mut eb) };
    if st != SiftStatus::Ok {
        unsafe { crate::host::pg_raise_err(st, &eb) };
    }
}
unsafe extern "C" fn attr_close_cb(arg: *mut c_void) {
    unsafe {
        let Some(h) = sift_pg_base::guard::take_raw_box(arg.cast::<HeapAttrState>()) else {
            return;
        };
        attr_src_close_rs(h.heap, h.slot);
    }
}
fn attr_src_impl(wt: &sift_abi::HostWriteTarget, mcxt: McxtRef<'_>) -> Result<*mut CSiftAttrSrc, SiftError> {
    let mut heap = ptr::null_mut();
    let mut slot = ptr::null_mut();
    let mut attnos = [0i16; SIFT_ATTR_MAXCOLS];
    let mut types = [0u32; SIFT_ATTR_MAXCOLS];
    let mut ncols = 0;
    unsafe {
        attr_src_alloc_rs(
            wt.as_ptr(),
            mcxt.as_ptr(),
            &mut heap,
            &mut slot,
            attnos.as_mut_ptr(),
            types.as_mut_ptr(),
            &mut ncols,
        )
    }?;
    if ncols <= 0 {
        return Ok(ptr::null_mut());
    }
    visit_phase(PHASE_BM25_ATTR_SOURCE)?;
    let mut intlike = [false; SIFT_ATTR_MAXCOLS];
    for c in 0..(ncols as usize).min(SIFT_ATTR_MAXCOLS) {
        intlike[c] = is_intlike(types[c]);
    }
    let raw_src = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        bm25a_palloc_try(mcxt.as_ptr(), core::mem::size_of::<CSiftAttrSrc>(), true, false, output, eb)
    })?;
    let state_ptr = Box::into_raw(Box::new(HeapAttrState { heap, slot, ncols, attnos, types, intlike }));
    unsafe {
        *raw_src.cast::<CSiftAttrSrc>() = CSiftAttrSrc {
            ncols,
            intlike,
            fetch: Some(attr_fetch_cb),
            arg: state_ptr.cast(),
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
