//! Document assembly, unique key hashing, INCLUDE attributes, and DocText windowed
//! fetching (`bm25_doc.c` and `bm25_doctext.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::wbuf_pack::unpack_sorted_doc_head;
use sift_host::SiftError;

use crate::bm25_engine::SiftTermFreq;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_bm25_ffi::pg_a::host_a::*;
use crate::r3_bm25_ffi::pg_a::{check_interrupts, pg_call, pg_ereport, unpack_tid, with_mcxt};
use crate::r3_bm25_ffi::pg_wbuf_ffi::sift_rs_bm25_unpack_doc_terms;
use crate::r3_bm25_ffi::seg_abi::CSiftAttrSrc;
use crate::r3_bm25_ffi::seg_abi::SIFT_ATTR_MAXCOLS;

const INDEX_MAX_KEYS: usize = 32;
use sift_bm25::SIFT_FIELD_SEP;
const ERR_PROGRAM_LIMIT: c_int = 3;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
const DOCTEXT_SNAPSHOT_DOCS: u32 = 256;
const DOCTEXT_WINDOW: u32 = 16384;
const DOCTEXT_WINDOW_FIRST: u32 = 256;
const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const KNOB_NO_HEAP_POSITIONS: c_int = 1;
const PHASE_BM25_ATTR_SOURCE: c_int = 5;

#[inline]
pub(crate) fn is_intlike(typid: u32) -> bool {
    matches!(
        typid,
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

pub(crate) fn keys_doc_impl(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    cx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let index = unsafe { bm25a_doc_keys_index(keys) };
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    let nkey = info.nkeyatts.max(0) as usize;
    let vals = unsafe { opt_slice(values, nkey) };
    let nulls = unsafe { opt_slice(isnull, nkey) };
    let any = nulls.iter().any(|&n| !n);
    with_mcxt(cx, || {
        if !any {
            if info.is_unique && info.nulls_not_distinct {
                let mut out = ptr::null_mut();
                host_try(|eb| unsafe { bm25a_cstring_to_text_try(b"".as_ptr(), 0, &mut out, eb) })?;
                return Ok(out);
            }
            return Ok(ptr::null_mut());
        }
        if nkey == 1 {
            let mut out = ptr::null_mut();
            host_try(|eb| unsafe { bm25a_doc_col_text_try(keys, 0, vals[0], &mut out, eb) })?;
            return Ok(out);
        }
        let mut cols = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut total_len = nkey - 1;
        for k in 0..nkey {
            if !nulls[k] {
                host_try(|eb| unsafe {
                    bm25a_doc_col_text_try(keys, k as c_int, vals[k], &mut cols[k], eb)
                })?;
                let mut p = ptr::null();
                let mut l = 0;
                unsafe { bm25a_text_slice(cols[k], &mut p, &mut l) };
                total_len += l.max(0) as usize;
            }
        }
        let max_text = unsafe { bm25a_max_alloc_size() - bm25a_varhdrsz() };
        if total_len > max_text {
            let rname = unsafe { core::ffi::CStr::from_ptr(bm25a_rel_name(index)) }
                .to_str()
                .unwrap_or("");
            return Err(pg_ereport(
                ERR_PROGRAM_LIMIT,
                &format!(
                    "the document of a row of index \"{rname}\" needs {} kB, more than a text holds ({} kB)",
                    total_len / 1024,
                    max_text / 1024
                ),
                None,
                Some("Index fewer or shorter columns."),
            ));
        }
        let mut doc = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cstring_to_text_try(ptr::null(), total_len as c_int, &mut doc, eb)
        })?;
        let mut dst_ptr = ptr::null();
        let mut _dst_len = 0;
        unsafe { bm25a_text_slice(doc, &mut dst_ptr, &mut _dst_len) };
        let dst = unsafe { opt_slice_mut(dst_ptr.cast_mut(), total_len) };
        let mut pos = 0usize;
        for k in 0..nkey {
            if k > 0 {
                dst[pos] = SIFT_FIELD_SEP;
                pos += 1;
            }
            if cols[k].is_null() {
                continue;
            }
            let mut sp = ptr::null();
            let mut sl = 0;
            unsafe { bm25a_text_slice(cols[k], &mut sp, &mut sl) };
            let slen = sl.max(0) as usize;
            if slen > 0 {
                dst[pos..pos + slen].copy_from_slice(unsafe { opt_slice(sp, slen) });
                pos += slen;
            }
            if cols[k] as usize != vals[k] as usize {
                unsafe { bm25a_pfree(cols[k]) };
            }
        }
        Ok(doc)
    })
}

pub(crate) fn keys_unique_impl(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
) -> Result<Option<u64>, SiftError> {
    let index = unsafe { bm25a_doc_keys_index(keys) };
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    if !info.is_unique {
        return Ok(None);
    }
    let nkey = info.nkeyatts.max(0) as usize;
    let vals = unsafe { opt_slice(values, nkey) };
    let nulls = unsafe { opt_slice(isnull, nkey) };
    let mut h = 0u64;
    for k in 0..nkey {
        if nulls[k] {
            if !info.nulls_not_distinct {
                return Ok(None);
            }
            h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
            continue;
        }
        let mut next_h = 0u64;
        host_try(|eb| unsafe {
            bm25a_doc_hash_col_try(keys, k as c_int, vals[k], h, &mut next_h, eb)
        })?;
        h = next_h;
    }
    Ok(Some(h))
}

fn analyze_and_emit(
    an: *mut c_void,
    tp: *const u8,
    tl: c_int,
    ukey: Option<u64>,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: *mut c_int,
    dl_out: *mut u32,
    len_out: *mut c_int,
) -> Result<(), SiftError> {
    let (mut terms, mut dl, mut nterms) = (ptr::null_mut(), 0u32, 0);
    host_try(|eb| unsafe {
        bm25a_analyze_doc_try(an, tp, tl, &mut terms, &mut dl, &mut nterms, eb)
    })?;
    if let Some(k) = ukey {
        host_try(|eb| unsafe {
            bm25a_unique_terms_try(an, terms, nterms, k, &mut dl, &mut terms, &mut nterms, eb)
        })?;
    }
    unsafe {
        *terms_out = terms;
        *nterms_out = nterms;
        *dl_out = dl;
        *len_out = tl;
    }
    Ok(())
}

pub(crate) fn row_terms_impl(
    an: *mut c_void,
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: *mut c_int,
    dl_out: *mut u32,
    len_out: *mut c_int,
) -> Result<bool, SiftError> {
    let cur_cx = unsafe { bm25a_mcxt_current() };
    let t = keys_doc_impl(keys, values, isnull, cur_cx)?;
    if t.is_null() {
        return Ok(false);
    }
    let mut tp = ptr::null();
    let mut tl = 0;
    unsafe { bm25a_text_slice(t, &mut tp, &mut tl) };
    let ukey = keys_unique_impl(keys, values, isnull)?;
    analyze_and_emit(an, tp, tl, ukey, terms_out, nterms_out, dl_out, len_out)?;
    Ok(true)
}

/* ---- INCLUDE attributes ---- */

pub(crate) fn attr_array_set_impl(
    d: u64,
    max_n: c_int,
    out_set: *mut *mut i64,
    any_null: *mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        *out_set = ptr::null_mut();
        *any_null = false;
    }
    let mut elemtype = 0u32;
    let mut elems = ptr::null_mut();
    let mut nulls = ptr::null_mut();
    let mut n = 0;
    host_try(|eb| unsafe {
        bm25a_attr_deconstruct_array_try(d, &mut elemtype, &mut elems, &mut nulls, &mut n, eb)
    })?;
    if n == 0 || n > max_n {
        unsafe {
            bm25a_pfree(elems.cast());
            bm25a_pfree(nulls.cast());
        }
        return Ok(if n == 0 { 0 } else { -1 });
    }
    let nu = n as usize;
    let es = unsafe { opt_slice(elems, nu) };
    let ns = unsafe { opt_slice(nulls, nu) };
    let mut vals: Vec<i64> = Vec::with_capacity(nu);
    let mut saw_null = false;
    for i in 0..nu {
        if ns[i] {
            saw_null = true;
        } else {
            vals.push(unsafe { bm25a_attr_datum(elemtype, es[i]) });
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
    let u = sift_bm25::wbuf_pack::attr_sort_dedup(&mut vals);
    let mut raw = ptr::null_mut();
    let cx = unsafe { bm25a_mcxt_current() };
    host_try(|eb| unsafe {
        bm25a_palloc_try(
            cx,
            vals.len() * core::mem::size_of::<i64>(),
            false,
            false,
            &mut raw,
            eb,
        )
    })?;
    let dst = unsafe { opt_slice_mut(raw.cast::<i64>(), u) };
    dst.copy_from_slice(&vals[..u]);
    unsafe { *out_set = raw.cast::<i64>() };
    Ok(u as c_int)
}

pub(crate) fn build_attr_layout(
    index: *mut c_void,
    types_out: &mut [u32; SIFT_ATTR_MAXCOLS],
) -> u16 {
    let mut attnos = [0i16; SIFT_ATTR_MAXCOLS];
    let mut _nkey = 0;
    let mut ncols = 0;
    unsafe {
        bm25a_attr_index_inc_types(
            index,
            types_out.as_mut_ptr(),
            attnos.as_mut_ptr(),
            &mut _nkey,
            &mut ncols,
        )
    };
    let mut layout = ncols as u16;
    for c in 0..(ncols.max(0) as usize).min(SIFT_ATTR_MAXCOLS) {
        if is_intlike(types_out[c]) {
            layout |= 1u16 << (8 + c);
        }
    }
    layout
}

struct HeapAttrState {
    heap: *mut c_void,
    slot: *mut c_void,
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
    let mut eb = SiftErrBuf::zeroed();
    let st = if h.slot.is_null() {
        unsafe {
            bm25a_attr_fetch_heap_try(
                h.heap,
                blk,
                offs,
                n,
                h.ncols,
                h.attnos.as_ptr(),
                h.types.as_ptr(),
                h.intlike.as_ptr(),
                vals,
                state,
                &mut eb,
            )
        }
    } else {
        unsafe {
            bm25a_attr_fetch_table_try(
                h.heap,
                h.slot,
                blk,
                offs,
                n,
                h.ncols,
                h.attnos.as_ptr(),
                h.types.as_ptr(),
                h.intlike.as_ptr(),
                vals,
                state,
                &mut eb,
            )
        }
    };
    if st != SiftStatus::Ok {
        // SAFETY: no Rust Drop locals are live here; re-raise into PG.
        unsafe { crate::r3_bm25_ffi::host::r3_raise_err(st, &eb) };
    }
}

unsafe extern "C" fn attr_close_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let h = unsafe { Box::from_raw(arg.cast::<HeapAttrState>()) };
    unsafe { bm25a_attr_src_close_leaf(h.heap, h.slot) };
}

fn attr_src_impl(wt: *mut c_void, mcxt: *mut c_void) -> Result<*mut CSiftAttrSrc, SiftError> {
    let mut heap = ptr::null_mut();
    let mut slot = ptr::null_mut();
    let mut attnos = [0i16; SIFT_ATTR_MAXCOLS];
    let mut types = [0u32; SIFT_ATTR_MAXCOLS];
    let mut ncols = 0;
    host_try(|eb| unsafe {
        bm25a_attr_src_alloc_try(
            wt,
            mcxt,
            &mut heap,
            &mut slot,
            attnos.as_mut_ptr(),
            types.as_mut_ptr(),
            &mut ncols,
            eb,
        )
    })?;
    if ncols <= 0 {
        return Ok(ptr::null_mut());
    }
    host_try(|eb| unsafe { bm25a_test_phase_gate_try(PHASE_BM25_ATTR_SOURCE, eb) })?;
    let mut intlike = [false; SIFT_ATTR_MAXCOLS];
    for c in 0..(ncols as usize).min(SIFT_ATTR_MAXCOLS) {
        intlike[c] = is_intlike(types[c]);
    }
    let mut raw_src = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_palloc_try(
            mcxt,
            core::mem::size_of::<CSiftAttrSrc>(),
            true,
            false,
            &mut raw_src,
            eb,
        )
    })?;
    let state_ptr = Box::into_raw(Box::new(HeapAttrState {
        heap,
        slot,
        ncols,
        attnos,
        types,
        intlike,
    }));
    unsafe {
        *raw_src.cast::<CSiftAttrSrc>() = CSiftAttrSrc {
            ncols,
            intlike,
            fetch: Some(attr_fetch_cb),
            arg: state_ptr.cast::<c_void>(),
            close: Some(attr_close_cb),
        };
    }
    Ok(raw_src.cast::<CSiftAttrSrc>())
}

/* ---- DocCursor & DocText ---- */

pub(crate) fn doc_next_impl(c: *mut c_void) -> Result<bool, SiftError> {
    let (mut cur_key, mut any, mut maxterms, mut terms) = (0u64, false, 0u32, ptr::null_mut());
    unsafe { bm25a_doccursor_meta(c, &mut cur_key, &mut any, &mut maxterms, &mut terms) };
    loop {
        let mut payload = ptr::null();
        let mut plen = 0usize;
        let mut ok = false;
        host_try(|eb| unsafe {
            bm25a_doccursor_next_datum_try(c, &mut payload, &mut plen, &mut ok, eb)
        })?;
        if !ok {
            return Ok(false);
        }
        let data = unsafe { opt_slice(payload, plen) };
        let Some(head) = unpack_sorted_doc_head(data) else {
            return Ok(false);
        };
        if any && head.key == cur_key {
            continue;
        }
        if head.nterms > maxterms {
            let mut grown = ptr::null_mut();
            let bytes = (head.nterms as usize) * core::mem::size_of::<SiftTermFreq>();
            host_try(|eb| unsafe {
                bm25a_repalloc_try(terms.cast(), bytes, true, &mut grown, eb)
            })?;
            terms = grown.cast::<SiftTermFreq>();
            maxterms = head.nterms;
        }
        unsafe {
            sift_rs_bm25_unpack_doc_terms(payload, plen, terms);
            bm25a_doccursor_set(c, true, head.key, head.dl, head.nterms, terms, maxterms);
        }
        return Ok(true);
    }
}

fn reads_rows(
    index: *mut c_void,
) -> Result<(bool, crate::bm25_engine::SiftAnalyzerConfig), SiftError> {
    let mut cfg = crate::r3_bm25_ffi::pg_a::zeroed_analyzer_cfg();
    host_try(|eb| unsafe { bm25a_analyzer_cfg_from_index_try(index, &mut cfg, eb) })?;
    if unsafe { bm25a_testing_knob(KNOB_NO_HEAP_POSITIONS) } != 0 {
        return Ok((false, cfg));
    }
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    Ok((info.positions && !cfg.keyword, cfg))
}

fn doctext_writers_busy_impl(index: *mut c_void) -> Result<bool, SiftError> {
    if !unsafe { bm25a_doctext_top_xid_valid() } {
        return Ok(false);
    }
    let (rr, _) = reads_rows(index)?;
    if !rr {
        return Ok(false);
    }
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(index, &mut info) };
    let mut heap = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_table_open_try(info.heap_relid, false, &mut heap, eb) })?;
    let res = (|| {
        if !unsafe { bm25a_doctext_stages_rows(heap) } {
            return Ok(false);
        }
        let mut any = false;
        host_try(|eb| unsafe {
            bm25a_doctext_other_writers_try(info.heap_relid, false, &mut any, eb)
        })?;
        Ok(any)
    })();
    unsafe { bm25a_table_close(heap, false) };
    res
}

fn doctext_snapshot(dt: *mut c_void, st: &mut Bm25aDocTextState) -> Result<(), SiftError> {
    if st.batch_left > 0 {
        st.batch_left -= 1;
        unsafe { bm25a_doctext_set_state(dt, st) };
        return Ok(());
    }
    st.batch_left = DOCTEXT_SNAPSHOT_DOCS - 1;
    let pop_first = st.snapshot;
    host_try(|eb| unsafe { bm25a_doctext_snapshot_push_try(dt, pop_first, eb) })?;
    st.snapshot = true;
    unsafe { bm25a_doctext_set_state(dt, st) };
    Ok(())
}

fn doctext_fetch(
    dt: *mut c_void,
    st: &mut Bm25aDocTextState,
    blk: u32,
    off: u16,
) -> Result<bool, SiftError> {
    let mut ok = false;
    host_try(|eb| unsafe { bm25a_doctext_fetch_any_try(dt, blk, off, &mut ok, eb) })?;
    if ok {
        return Ok(true);
    }
    if !st.settle {
        return Ok(false);
    }
    st.settle = false;
    let heap = unsafe { bm25a_doctext_heap(dt) };
    let mut hinfo = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(heap, &mut hinfo) };
    let mut _any = false;
    host_try(|eb| unsafe { bm25a_doctext_other_writers_try(hinfo.relid, true, &mut _any, eb) })?;
    host_try(|eb| unsafe { bm25a_vis_nblocks_try(heap, &mut st.nblocks, eb) })?;
    unsafe { bm25a_doctext_set_state(dt, st) };
    host_try(|eb| unsafe { bm25a_doctext_fetch_any_try(dt, blk, off, &mut ok, eb) })?;
    Ok(ok)
}

fn doctext_prime_impl(dt: *mut c_void, c: *mut c_void) -> Result<(), SiftError> {
    let (mut saved_key, mut saved_any, mut _maxt, mut _terms) =
        (0u64, false, 0u32, ptr::null_mut());
    unsafe { bm25a_doccursor_meta(c, &mut saved_key, &mut saved_any, &mut _maxt, &mut _terms) };
    let limit = unsafe { bm25a_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) } / 4;
    let mut st = Bm25aDocTextState::default();
    unsafe { bm25a_doctext_get_state(dt, &mut st) };
    host_try(|eb| unsafe { bm25a_doctext_window_reset_try(dt, eb) })?;
    host_try(|eb| unsafe { bm25a_doccursor_mark_restore_try(c, false, eb) })?;
    let mut n = 0u32;
    while n < st.wmax && doc_next_impl(c)? {
        let (mut k, mut _a, mut _m, mut _t) = (0u64, false, 0u32, ptr::null_mut());
        unsafe {
            bm25a_doccursor_meta(c, &mut k, &mut _a, &mut _m, &mut _t);
            bm25a_doctext_window_set_key(dt, n, k);
        }
        n += 1;
    }
    host_try(|eb| unsafe { bm25a_doccursor_mark_restore_try(c, true, eb) })?;
    let (mut _k2, mut _a2, mut mt2, mut t2) = (0u64, false, 0u32, ptr::null_mut());
    unsafe {
        bm25a_doccursor_meta(c, &mut _k2, &mut _a2, &mut mt2, &mut t2);
        bm25a_doccursor_set(c, saved_any, saved_key, 0, 0, t2, mt2);
    }
    st.nwin = n;
    st.wpos = 0;
    let mut order: Vec<(u64, u32)> = Vec::with_capacity(n as usize);
    for i in 0..n {
        let (blk, off) = unpack_tid(unsafe { bm25a_doctext_window_get_key(dt, i) });
        let mut loc = 0u64;
        host_try(|eb| unsafe { bm25a_doctext_fetch_order_try(dt, blk, off, &mut loc, eb) })?;
        order.push((loc, i));
    }
    order.sort_unstable();
    let mut bytes = 0usize;
    let mut values = [0u64; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    for &(_loc, doc_idx) in &order {
        check_interrupts()?;
        if bytes >= limit {
            let mut _added = 0usize;
            host_try(|eb| unsafe {
                bm25a_doctext_window_store_try(
                    dt,
                    doc_idx,
                    true,
                    ptr::null_mut(),
                    0,
                    false,
                    &mut _added,
                    eb,
                )
            })?;
            continue;
        }
        let (blk, off) = unpack_tid(unsafe { bm25a_doctext_window_get_key(dt, doc_idx) });
        doctext_snapshot(dt, &mut st)?;
        if !doctext_fetch(dt, &mut st, blk, off)? {
            let mut _added = 0usize;
            host_try(|eb| unsafe {
                bm25a_doctext_window_store_try(
                    dt,
                    doc_idx,
                    false,
                    ptr::null_mut(),
                    0,
                    false,
                    &mut _added,
                    eb,
                )
            })?;
            continue;
        }
        let (mut pt_cx, mut keys, mut _an) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        host_try(|eb| unsafe {
            bm25a_doctext_form_datum_try(
                dt,
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
                &mut pt_cx,
                &mut keys,
                &mut _an,
                eb,
            )
        })?;
        let (t, ukey_opt) = with_mcxt(pt_cx, || {
            let u = keys_unique_impl(keys, values.as_ptr(), isnull.as_ptr())?;
            let t = keys_doc_impl(keys, values.as_ptr(), isnull.as_ptr(), pt_cx)?;
            Ok((t, u))
        })?;
        let mut added = 0usize;
        host_try(|eb| unsafe {
            bm25a_doctext_window_store_try(
                dt,
                doc_idx,
                false,
                t,
                ukey_opt.unwrap_or(0),
                ukey_opt.is_some(),
                &mut added,
                eb,
            )
        })?;
        bytes += added;
    }
    st.wmax = if bytes >= limit {
        (st.wmax / 2).max(DOCTEXT_WINDOW_FIRST / 4)
    } else if bytes < limit / 2 {
        (st.wmax * 2).min(DOCTEXT_WINDOW)
    } else {
        st.wmax
    };
    unsafe { bm25a_doctext_set_state(dt, &st) };
    Ok(())
}

fn doctext_terms_impl(
    dt: *mut c_void,
    blk: u32,
    off: u16,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: *mut c_int,
    dl_out: *mut u32,
    len_out: *mut c_int,
) -> Result<bool, SiftError> {
    let mut st = Bm25aDocTextState::default();
    unsafe { bm25a_doctext_get_state(dt, &mut st) };
    if st.has_window {
        let idx = st.wpos;
        st.wpos += 1;
        unsafe { bm25a_doctext_set_state(dt, &st) };
        let (mut unread, mut t, mut ukey, mut has_ukey, mut an) =
            (false, ptr::null_mut(), 0u64, false, ptr::null_mut());
        unsafe {
            bm25a_doctext_window_take(
                dt,
                idx,
                &mut unread,
                &mut t,
                &mut ukey,
                &mut has_ukey,
                &mut an,
            );
        }
        if !unread {
            if t.is_null() {
                return Ok(false);
            }
            let (mut tp, mut tl) = (ptr::null(), 0);
            unsafe { bm25a_text_slice(t, &mut tp, &mut tl) };
            analyze_and_emit(
                an,
                tp,
                tl,
                has_ukey.then_some(ukey),
                terms_out,
                nterms_out,
                dl_out,
                len_out,
            )?;
            return Ok(true);
        }
    }
    doctext_snapshot(dt, &mut st)?;
    if !doctext_fetch(dt, &mut st, blk, off)? {
        return Ok(false);
    }
    let mut values = [0u64; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    let (mut pt_cx, mut keys, mut an) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    host_try(|eb| unsafe {
        bm25a_doctext_form_datum_try(
            dt,
            values.as_mut_ptr(),
            isnull.as_mut_ptr(),
            &mut pt_cx,
            &mut keys,
            &mut an,
            eb,
        )
    })?;
    with_mcxt(pt_cx, || {
        row_terms_impl(
            an,
            keys,
            values.as_ptr(),
            isnull.as_ptr(),
            terms_out,
            nterms_out,
            dl_out,
            len_out,
        )
    })
}

#[inline]
unsafe fn read_tid(tid: *const c_void) -> (u32, u16) {
    let p = tid.cast::<u16>();
    let blk = (u32::from(unsafe { *p }) << 16) | u32::from(unsafe { *p.add(1) });
    (blk, unsafe { *p.add(2) })
}

/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_doc_keys(
    index: *mut c_void,
    keys: *mut c_void,
    cx: *mut c_void,
) {
    pg_call(index, || {
        let mut info = Bm25aIndexInfo::default();
        unsafe { bm25a_index_info(index, &mut info) };
        host_try(|eb| unsafe { bm25a_doc_keys_init_try(index, keys, cx, info.is_unique, eb) })
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_keys_doc(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    cx: *mut c_void,
) -> *mut c_void {
    let idx = unsafe { bm25a_doc_keys_index(keys) };
    pg_call(idx, || keys_doc_impl(keys, values, isnull, cx))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_assemble_doc(
    index: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    cx: *mut c_void,
) -> *mut c_void {
    pg_call(index, || {
        let cur_cx = unsafe { bm25a_mcxt_current() };
        let mut keys_buf = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_palloc_try(cur_cx, 4096, true, false, &mut keys_buf, eb) })?;
        let r = (|| {
            host_try(|eb| unsafe { bm25a_doc_keys_init_try(index, keys_buf, cur_cx, false, eb) })?;
            keys_doc_impl(keys_buf, values, isnull, cx)
        })();
        unsafe { bm25a_pfree(keys_buf) };
        r
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_slot_doc(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    slot: *mut c_void,
    estate: *mut c_void,
) -> *mut c_void {
    pg_call(index, || {
        let mut values = [0u64; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        host_try(|eb| unsafe {
            bm25a_doc_slot_values_try(
                heap,
                info,
                slot,
                estate,
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
                eb,
            )
        })?;
        let cx = unsafe { bm25a_mcxt_current() };
        let mut keys_buf = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_palloc_try(cx, 4096, true, false, &mut keys_buf, eb) })?;
        let r = (|| {
            host_try(|eb| unsafe { bm25a_doc_keys_init_try(index, keys_buf, cx, false, eb) })?;
            keys_doc_impl(keys_buf, values.as_ptr(), isnull.as_ptr(), cx)
        })();
        unsafe { bm25a_pfree(keys_buf) };
        r
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_keys_unique(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    out_key: *mut u64,
) -> bool {
    let idx = unsafe { bm25a_doc_keys_index(keys) };
    pg_call(idx, || {
        if let Some(v) = keys_unique_impl(keys, values, isnull)? {
            unsafe { *out_key = v };
            Ok(true)
        } else {
            Ok(false)
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_unique_key(
    index: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    out_key: *mut u64,
) -> bool {
    pg_call(index, || {
        let mut info = Bm25aIndexInfo::default();
        unsafe { bm25a_index_info(index, &mut info) };
        if !info.is_unique {
            return Ok(false);
        }
        let cx = unsafe { bm25a_mcxt_current() };
        let mut keys_buf = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_palloc_try(cx, 4096, true, false, &mut keys_buf, eb) })?;
        let r = (|| {
            host_try(|eb| unsafe { bm25a_doc_keys_init_try(index, keys_buf, cx, true, eb) })?;
            if let Some(v) = keys_unique_impl(keys_buf, values, isnull)? {
                unsafe { *out_key = v };
                Ok(true)
            } else {
                Ok(false)
            }
        })();
        unsafe { bm25a_pfree(keys_buf) };
        r
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_bm25_row_terms(
    an: *mut c_void,
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: *mut c_int,
    dl_out: *mut u32,
    len_out: *mut c_int,
) -> bool {
    let idx = unsafe { bm25a_doc_keys_index(keys) };
    pg_call(idx, || {
        row_terms_impl(
            an, keys, values, isnull, terms_out, nterms_out, dl_out, len_out,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_array_set(
    d: u64,
    max_n: c_int,
    out_set: *mut *mut i64,
    any_null: *mut bool,
) -> c_int {
    pg_call(ptr::null_mut(), || {
        attr_array_set_impl(d, max_n, out_set, any_null)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_src(wt: *mut c_void, mcxt: *mut c_void) -> *mut CSiftAttrSrc {
    pg_call(ptr::null_mut(), || attr_src_impl(wt, mcxt))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doc_next(c: *mut c_void) -> bool {
    pg_call(ptr::null_mut(), || doc_next_impl(c))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_writers_busy(index: *mut c_void) -> bool {
    pg_call(index, || doctext_writers_busy_impl(index))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_open(
    index: *mut c_void,
    settle: bool,
    windowed: bool,
) -> *mut c_void {
    pg_call(index, || {
        let (rr, cfg) = reads_rows(index)?;
        if !rr {
            return Ok(ptr::null_mut());
        }
        let mut dt = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_doctext_open_leaf_try(index, &cfg, settle, windowed, &mut dt, eb)
        })?;
        Ok(dt)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_close(dt: *mut c_void) {
    pg_call(ptr::null_mut(), || {
        if !dt.is_null() {
            host_try(|eb| unsafe { bm25a_doctext_close_leaf_try(dt, eb) })?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_exists(dt: *mut c_void, tid: *const c_void) -> bool {
    pg_call(ptr::null_mut(), || {
        let (blk, off) = unsafe { read_tid(tid) };
        let mut st = Bm25aDocTextState::default();
        unsafe { bm25a_doctext_get_state(dt, &mut st) };
        doctext_fetch(dt, &mut st, blk, off)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_prime(dt: *mut c_void, c: *mut c_void) {
    pg_call(ptr::null_mut(), || doctext_prime_impl(dt, c));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_doctext_terms(
    dt: *mut c_void,
    tid: *const c_void,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: *mut c_int,
    dl_out: *mut u32,
    len_out: *mut c_int,
) -> bool {
    pg_call(ptr::null_mut(), || {
        let (blk, off) = unsafe { read_tid(tid) };
        doctext_terms_impl(dt, blk, off, terms_out, nterms_out, dl_out, len_out)
    })
}
