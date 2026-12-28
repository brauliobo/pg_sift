use crate::SiftTermFreq;
use crate::consts::{ERR_PROGRAM_LIMIT, INDEX_MAX_KEYS};
use crate::entry::wbuf::sift_rs_bm25_unpack_doc_terms;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::index_access::build::progress::{
    attr_src_alloc_rs, attr_src_close_rs, doc_deconstruct_array_rs, doctext_close_rs,
    doctext_wcx_reset_rs, table_open_rs,
};
use crate::index_access::host::system::*;
use crate::index_access::index_support::{doc_key_to_text_rs, doctext_open_rs};
use crate::index_access::{check_interrupts, pg_call, pg_ereport, unpack_tid, with_mcxt};
use crate::seg_abi::{CSiftAttrSrc, SIFT_ATTR_MAXCOLS};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_FIELD_SEP;
use sift_bm25::wbuf_pack::unpack_sorted_doc_head;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
const DOCTEXT_SNAPSHOT_DOCS: u32 = 256;
const DOCTEXT_WINDOW: u32 = 16384;
const DOCTEXT_WINDOW_FIRST: u32 = 256;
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
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let index = bm25a_doc_keys_index(keys);
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        let nkey = info.nkeyatts.max(0) as usize;
        let (vals, nulls) = (opt_slice(values, nkey), opt_slice(isnull, nkey));
        let any = nulls.iter().any(|&n| !n);
        with_mcxt(cx, || {
            if !any {
                if info.is_unique && info.nulls_not_distinct {
                    let out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        bm25a_cstring_to_text_try(b"".as_ptr(), 0, output, eb)
                    })?;
                    return Ok(out);
                }
                return Ok(ptr::null_mut());
            }
            if nkey == 1 {
                let mut out = ptr::null_mut();
                (doc_key_to_text_rs(keys, 0, vals[0], &mut out))?;
                return Ok(out);
            }
            let mut cols = [ptr::null_mut(); INDEX_MAX_KEYS];
            let mut total_len = nkey - 1;
            for k in 0..nkey {
                if !nulls[k] {
                    (doc_key_to_text_rs(keys, k as i32, vals[k], &mut cols[k]))?;
                    let (mut p, mut l) = (ptr::null(), 0);
                    bm25a_text_slice(cols[k], &mut p, &mut l);
                    total_len += l.max(0) as usize;
                }
            }
            let max_text = bm25a_max_alloc_size() - bm25a_varhdrsz();
            if total_len > max_text {
                let rname = core::ffi::CStr::from_ptr(bm25a_rel_name(index))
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
            let doc = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_cstring_to_text_try(ptr::null(), total_len as i32, output, eb)
            })?;
            let (mut dst_ptr, mut _dst_len) = (ptr::null(), 0);
            bm25a_text_slice(doc, &mut dst_ptr, &mut _dst_len);
            let dst = opt_slice_mut(dst_ptr.cast_mut(), total_len);
            let mut pos = 0usize;
            for k in 0..nkey {
                if k > 0 {
                    dst[pos] = SIFT_FIELD_SEP;
                    pos += 1;
                }
                if cols[k].is_null() {
                    continue;
                }
                let (mut sp, mut sl) = (ptr::null(), 0);
                bm25a_text_slice(cols[k], &mut sp, &mut sl);
                let slen = sl.max(0) as usize;
                if slen > 0 {
                    dst[pos..pos + slen].copy_from_slice(opt_slice(sp, slen));
                    pos += slen;
                }
                if cols[k] as usize != vals[k] as usize {
                    bm25a_pfree(cols[k]);
                }
            }
            Ok(doc)
        })
    }
}
pub(crate) fn keys_unique_impl(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let index = bm25a_doc_keys_index(keys);
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        if !info.is_unique {
            return Ok(None);
        }
        let nkey = info.nkeyatts.max(0) as usize;
        let (vals, nulls) = (opt_slice(values, nkey), opt_slice(isnull, nkey));
        let mut h = 0u64;
        for k in 0..nkey {
            if nulls[k] {
                if !info.nulls_not_distinct {
                    return Ok(None);
                }
                h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
                continue;
            }
            let next_h = (bm25a_doc_hash_col_try(keys, k as i32, vals[k], h))?;
            h = next_h;
        }
        Ok(Some(h))
    }
}
struct AnalyzeAndEmitArgs<'a0, 'a1, 'a2> {
    an: *mut c_void,
    tp: *const u8,
    tl: c_int,
    ukey: Option<u64>,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: &'a0 mut c_int,
    dl_out: &'a1 mut u32,
    len_out: &'a2 mut c_int,
}
fn analyze_and_emit(
    AnalyzeAndEmitArgs {
        an,
        tp,
        tl,
        ukey,
        terms_out,
        nterms_out,
        dl_out,
        len_out,
    }: AnalyzeAndEmitArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (mut terms, mut dl, mut nterms) = (ptr::null_mut(), 0u32, 0);
        (bm25a_analyze_doc_try(an, tp, tl, &mut terms, &mut dl, &mut nterms))?;
        if let Some(k) = ukey {
            (bm25a_unique_terms_try(an, terms, nterms, k, &mut dl, &mut terms, &mut nterms))?;
        }
        *terms_out = terms;
        *nterms_out = nterms;
        *dl_out = dl;
        *len_out = tl;
        Ok(())
    }
}
pub(crate) struct RowTermsImplArgs<'a0, 'a1, 'a2> {
    pub(crate) an: *mut c_void,
    pub(crate) keys: *mut c_void,
    pub(crate) values: *const u64,
    pub(crate) isnull: *const bool,
    pub(crate) terms_out: *mut *mut SiftTermFreq,
    pub(crate) nterms_out: &'a0 mut c_int,
    pub(crate) dl_out: &'a1 mut u32,
    pub(crate) len_out: &'a2 mut c_int,
}
pub(crate) fn row_terms_impl(
    RowTermsImplArgs {
        an,
        keys,
        values,
        isnull,
        terms_out,
        nterms_out,
        dl_out,
        len_out,
    }: RowTermsImplArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let cur_cx = bm25a_mcxt_current();
        let t = keys_doc_impl(keys, values, isnull, cur_cx)?;
        if t.is_null() {
            return Ok(false);
        }
        let (mut tp, mut tl) = (ptr::null(), 0);
        bm25a_text_slice(t, &mut tp, &mut tl);
        let ukey = keys_unique_impl(keys, values, isnull)?;
        analyze_and_emit(AnalyzeAndEmitArgs {
            an,
            tp,
            tl,
            ukey,
            terms_out,
            nterms_out: &mut *(nterms_out),
            dl_out: &mut *(dl_out),
            len_out: &mut *(len_out),
        })?;
        Ok(true)
    }
}
/* ---- INCLUDE attributes ---- */
pub(crate) fn attr_array_set_impl(
    d: u64,
    max_n: c_int,
    out_set: &mut *mut i64,
    any_null: &mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        *out_set = ptr::null_mut();
        *any_null = false;
        let (mut elemtype, mut elems, mut nulls, mut n) =
            (0u32, ptr::null_mut(), ptr::null_mut(), 0);
        (doc_deconstruct_array_rs(d, &mut elemtype, &mut elems, &mut nulls, &mut n))?;
        if n == 0 || n > max_n {
            bm25a_pfree(elems.cast());
            bm25a_pfree(nulls.cast());
            return Ok(if n == 0 { 0 } else { -1 });
        }
        let nu = n as usize;
        let (es, ns) = (opt_slice(elems, nu), opt_slice(nulls, nu));
        let mut vals: Vec<i64> = Vec::with_capacity(nu);
        let mut saw_null = false;
        for i in 0..nu {
            if ns[i] {
                saw_null = true;
            } else {
                vals.push(bm25a_attr_datum(elemtype, es[i]));
            }
        }
        bm25a_pfree(elems.cast());
        bm25a_pfree(nulls.cast());
        *any_null = saw_null;
        if vals.is_empty() {
            return Ok(0);
        }
        let u = sift_bm25::wbuf_pack::attr_sort_dedup(&mut vals);
        let cx = bm25a_mcxt_current();
        let raw = sift_pg_base::guard::host_out(ptr::null_mut(), |raw, eb| {
            bm25a_palloc_try(
                cx,
                vals.len() * core::mem::size_of::<i64>(),
                false,
                false,
                raw,
                eb,
            )
        })?;
        let dst = opt_slice_mut(raw.cast::<i64>(), u);
        dst.copy_from_slice(&vals[..u]);
        *out_set = raw.cast::<i64>();
        Ok(u as i32)
    }
}
pub(crate) fn build_attr_layout(
    index: *mut HostRel,
    types_out: &mut [u32; SIFT_ATTR_MAXCOLS],
) -> u16 {
    let mut attnos = [0i16; SIFT_ATTR_MAXCOLS];
    let (mut _nkey, mut ncols) = (0, 0);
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
    unsafe {
        let h = &*(arg.cast::<HeapAttrState>());
        let mut eb = SiftErrBuf::default();
        let st = if h.slot.is_null() {
            bm25a_attr_fetch_heap_try(
                h.heap,
                blk,
                offs,
                n,
                h.ncols,
                h.attnos.as_ptr(),
                Bm25aAttrFetchHeapTryArgs {
                    types: h.types.as_ptr(),
                    intlike: h.intlike.as_ptr(),
                    vals,
                    state,
                    err: &mut eb,
                },
            )
        } else {
            bm25a_attr_fetch_table_try(Bm25aAttrFetchTableTryArgs {
                heap: h.heap,
                slot: h.slot,
                blk,
                offs,
                n,
                ncols: h.ncols,
                attnos: h.attnos.as_ptr(),
                types: h.types.as_ptr(),
                intlike: h.intlike.as_ptr(),
                vals,
                state,
                err: &mut eb,
            })
        };
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
    }
}
unsafe extern "C" fn attr_close_cb(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let h = Box::from_raw(arg.cast::<HeapAttrState>());
        attr_src_close_rs(h.heap, h.slot);
    }
}
fn attr_src_impl(
    wt: *mut sift_abi::HostWriteTarget,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftAttrSrc, SiftError> {
    unsafe {
        let (mut heap, mut slot) = (ptr::null_mut(), ptr::null_mut());
        let mut attnos = [0i16; SIFT_ATTR_MAXCOLS];
        let mut types = [0u32; SIFT_ATTR_MAXCOLS];
        let mut ncols = 0;
        (attr_src_alloc_rs(
            wt,
            mcxt,
            &mut heap,
            &mut slot,
            attnos.as_mut_ptr(),
            types.as_mut_ptr(),
            &mut ncols,
        ))?;
        if ncols <= 0 {
            return Ok(ptr::null_mut());
        }
        bm25a_test_phase_gate_try(PHASE_BM25_ATTR_SOURCE)?;
        let mut intlike = [false; SIFT_ATTR_MAXCOLS];
        for c in 0..(ncols as usize).min(SIFT_ATTR_MAXCOLS) {
            intlike[c] = is_intlike(types[c]);
        }
        let raw_src = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            bm25a_palloc_try(
                mcxt,
                core::mem::size_of::<CSiftAttrSrc>(),
                true,
                false,
                output,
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
        *raw_src.cast::<CSiftAttrSrc>() = CSiftAttrSrc {
            ncols,
            intlike,
            fetch: Some(attr_fetch_cb),
            arg: state_ptr.cast::<c_void>(),
            close: Some(attr_close_cb),
        };
        Ok(raw_src.cast::<CSiftAttrSrc>())
    }
}
/* ---- DocCursor & DocText ---- */
pub(crate) fn doc_next_impl(c: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let (mut cur_key, mut any, mut maxterms, mut terms) = (0u64, false, 0u32, ptr::null_mut());
        bm25a_doccursor_meta(c, &mut cur_key, &mut any, &mut maxterms, &mut terms);
        loop {
            let (mut payload, mut plen) = (ptr::null(), 0usize);
            let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                bm25a_doccursor_next_datum_try(c, &mut payload, &mut plen, output, eb)
            })?;
            if !ok {
                return Ok(false);
            }
            let data = opt_slice(payload, plen);
            let Some(head) = unpack_sorted_doc_head(data) else {
                return Ok(false);
            };
            if any && head.key == cur_key {
                continue;
            }
            if head.nterms > maxterms {
                let bytes = (head.nterms as usize) * core::mem::size_of::<SiftTermFreq>();
                let grown = sift_pg_base::guard::host_out(ptr::null_mut(), |grown, eb| {
                    bm25a_repalloc_try(terms.cast(), bytes, true, grown, eb)
                })?;
                terms = grown.cast::<SiftTermFreq>();
                maxterms = head.nterms;
            }
            sift_rs_bm25_unpack_doc_terms(payload, plen, terms);
            bm25a_doccursor_set(c, true, head.key, head.dl, head.nterms, terms, maxterms);
            return Ok(true);
        }
    }
}
fn reads_rows(index: *mut HostRel) -> Result<(bool, crate::SiftAnalyzerConfig), SiftError> {
    unsafe {
        let mut cfg = crate::index_access::zeroed_analyzer_cfg();
        (bm25a_analyzer_cfg_from_index_try(index, &mut cfg))?;
        if bm25a_testing_knob(KNOB_NO_HEAP_POSITIONS) != 0 {
            return Ok((false, cfg));
        }
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        Ok((info.positions && !cfg.keyword, cfg))
    }
}
fn doctext_writers_busy_impl(index: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        if !bm25a_doctext_top_xid_valid() {
            return Ok(false);
        }
        let (rr, _) = reads_rows(index)?;
        if !rr {
            return Ok(false);
        }
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(index, &mut info);
        let mut heap = ptr::null_mut();
        (table_open_rs(info.heap_relid, false, &mut heap))?;
        let res = (|| {
            if !bm25a_doctext_stages_rows(heap) {
                return Ok(false);
            }
            let any = bm25a_doctext_other_writers_try(info.heap_relid, false)?;
            Ok(any)
        })();
        bm25a_table_close(heap, false);
        res
    }
}
fn doctext_snapshot(dt: *mut c_void, st: &mut Bm25aDocTextState) -> Result<(), SiftError> {
    unsafe {
        if st.batch_left > 0 {
            st.batch_left -= 1;
            bm25a_doctext_set_state(dt, st);
            return Ok(());
        }
        st.batch_left = DOCTEXT_SNAPSHOT_DOCS - 1;
        let pop_first = st.snapshot;
        sift_pg_base::host_result!(bm25a_doctext_snapshot_push_try(dt, pop_first))?;
        st.snapshot = true;
        bm25a_doctext_set_state(dt, st);
        Ok(())
    }
}
fn doctext_fetch(
    dt: *mut c_void,
    st: &mut Bm25aDocTextState,
    blk: u32,
    off: u16,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ok = false;
        (bm25a_doctext_fetch_any_try(dt, blk, off, &mut ok))?;
        if ok {
            return Ok(true);
        }
        if !st.settle {
            return Ok(false);
        }
        st.settle = false;
        let heap = bm25a_doctext_heap(dt);
        let mut hinfo = Bm25aIndexInfo::default();
        bm25a_index_info(heap, &mut hinfo);
        let _any = bm25a_doctext_other_writers_try(hinfo.relid, true)?;
        (bm25a_vis_nblocks_try(heap, &mut st.nblocks))?;
        bm25a_doctext_set_state(dt, st);
        (bm25a_doctext_fetch_any_try(dt, blk, off, &mut ok))?;
        Ok(ok)
    }
}
fn doctext_prime_impl(dt: *mut c_void, c: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let (mut saved_key, mut saved_any, mut _maxt, mut _terms) =
            (0u64, false, 0u32, ptr::null_mut());
        bm25a_doccursor_meta(c, &mut saved_key, &mut saved_any, &mut _maxt, &mut _terms);
        let limit = bm25a_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 4;
        let mut st = Bm25aDocTextState::default();
        bm25a_doctext_get_state(dt, &mut st);
        sift_pg_base::host_result!(doctext_wcx_reset_rs(dt))?;
        bm25a_doccursor_mark_restore_try(c, false)?;
        let mut n = 0u32;
        while n < st.wmax && doc_next_impl(c)? {
            let (mut k, mut _a, mut _m, mut _t) = (0u64, false, 0u32, ptr::null_mut());
            bm25a_doccursor_meta(c, &mut k, &mut _a, &mut _m, &mut _t);
            bm25a_doctext_window_set_key(dt, n, k);
            n += 1;
        }
        bm25a_doccursor_mark_restore_try(c, true)?;
        let (mut _k2, mut _a2, mut mt2, mut t2) = (0u64, false, 0u32, ptr::null_mut());
        bm25a_doccursor_meta(c, &mut _k2, &mut _a2, &mut mt2, &mut t2);
        bm25a_doccursor_set(c, saved_any, saved_key, 0, 0, t2, mt2);
        st.nwin = n;
        st.wpos = 0;
        let mut order: Vec<(u64, u32)> = Vec::with_capacity(n as usize);
        for i in 0..n {
            let (blk, off) = unpack_tid(bm25a_doctext_window_get_key(dt, i));
            let loc = bm25a_doctext_fetch_order_try(dt, blk, off)?;
            order.push((loc, i));
        }
        order.sort_unstable();
        let mut bytes = 0usize;
        let mut values = [0u64; INDEX_MAX_KEYS];
        let mut isnull = [false; INDEX_MAX_KEYS];
        for &(_loc, doc_idx) in &order {
            check_interrupts()?;
            if bytes >= limit {
                let _added = sift_pg_base::guard::host_out(0usize, |output, eb| {
                    bm25a_doctext_window_store_try(Bm25aDoctextWindowStoreTryArgs {
                        dt,
                        idx: doc_idx,
                        unread: true,
                        text_ptr: ptr::null_mut(),
                        ukey: 0,
                        has_ukey: false,
                        bytes_out: output,
                        err: eb,
                    })
                })?;
                continue;
            }
            let (blk, off) = unpack_tid(bm25a_doctext_window_get_key(dt, doc_idx));
            doctext_snapshot(dt, &mut st)?;
            if !doctext_fetch(dt, &mut st, blk, off)? {
                let _added = sift_pg_base::guard::host_out(0usize, |output, eb| {
                    bm25a_doctext_window_store_try(Bm25aDoctextWindowStoreTryArgs {
                        dt,
                        idx: doc_idx,
                        unread: false,
                        text_ptr: ptr::null_mut(),
                        ukey: 0,
                        has_ukey: false,
                        bytes_out: output,
                        err: eb,
                    })
                })?;
                continue;
            }
            let (mut pt_cx, mut keys, mut _an) =
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            (bm25a_doctext_form_datum_try(
                dt,
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
                &mut pt_cx,
                &mut keys,
                &mut _an,
            ))?;
            let (t, ukey_opt) = with_mcxt(pt_cx, || {
                let u = keys_unique_impl(keys, values.as_ptr(), isnull.as_ptr())?;
                let t = keys_doc_impl(keys, values.as_ptr(), isnull.as_ptr(), pt_cx)?;
                Ok((t, u))
            })?;
            let added = sift_pg_base::guard::host_out(0usize, |output, eb| {
                bm25a_doctext_window_store_try(Bm25aDoctextWindowStoreTryArgs {
                    dt,
                    idx: doc_idx,
                    unread: false,
                    text_ptr: t,
                    ukey: ukey_opt.unwrap_or(0),
                    has_ukey: ukey_opt.is_some(),
                    bytes_out: output,
                    err: eb,
                })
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
        bm25a_doctext_set_state(dt, &st);
        Ok(())
    }
}
fn doctext_terms_impl(
    dt: *mut c_void,
    blk: u32,
    off: u16,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: &mut c_int,
    dl_out: &mut u32,
    len_out: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let mut st = Bm25aDocTextState::default();
        bm25a_doctext_get_state(dt, &mut st);
        if st.has_window {
            let idx = st.wpos;
            st.wpos += 1;
            bm25a_doctext_set_state(dt, &st);
            let (mut unread, mut t, mut ukey, mut has_ukey, mut an) =
                (false, ptr::null_mut(), 0u64, false, ptr::null_mut());
            bm25a_doctext_window_take(
                dt,
                idx,
                &mut unread,
                &mut t,
                &mut ukey,
                &mut has_ukey,
                &mut an,
            );
            if !unread {
                if t.is_null() {
                    return Ok(false);
                }
                let (mut tp, mut tl) = (ptr::null(), 0);
                bm25a_text_slice(t, &mut tp, &mut tl);
                analyze_and_emit(AnalyzeAndEmitArgs {
                    an,
                    tp,
                    tl,
                    ukey: has_ukey.then_some(ukey),
                    terms_out,
                    nterms_out: &mut *(nterms_out),
                    dl_out: &mut *(dl_out),
                    len_out: &mut *(len_out),
                })?;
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
        (bm25a_doctext_form_datum_try(
            dt,
            values.as_mut_ptr(),
            isnull.as_mut_ptr(),
            &mut pt_cx,
            &mut keys,
            &mut an,
        ))?;
        with_mcxt(pt_cx, || {
            row_terms_impl(RowTermsImplArgs {
                an,
                keys,
                values: values.as_ptr(),
                isnull: isnull.as_ptr(),
                terms_out,
                nterms_out,
                dl_out,
                len_out,
            })
        })
    }
}
#[inline]
unsafe fn read_tid(tid: *const c_void) -> (u32, u16) {
    unsafe {
        let p = tid.cast::<u16>();
        let blk = (u32::from(*p) << 16) | u32::from(*p.add(1));
        (blk, *p.add(2))
    }
}
/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */
pub unsafe extern "C" fn sift_bm25_doc_keys(
    index: *mut HostRel,
    keys: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
) {
    pg_call(index, || {
        let mut info = Bm25aIndexInfo::default();
        unsafe {
            bm25a_index_info(index, &mut info);
            bm25a_doc_keys_init_try(index, keys, cx, info.is_unique)
        }
    });
}
pub unsafe extern "C" fn sift_bm25_keys_doc(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut c_void {
    let idx = unsafe { bm25a_doc_keys_index(keys) };
    pg_call(idx, || keys_doc_impl(keys, values, isnull, cx))
}
pub unsafe extern "C" fn sift_bm25_assemble_doc(
    index: *mut HostRel,
    values: *const u64,
    isnull: *const bool,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut c_void {
    unsafe {
        pg_call(index, || {
            let cur_cx = bm25a_mcxt_current();
            let keys_buf = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_palloc_try(cur_cx, 4096, true, false, output, eb)
            })?;
            let r = (|| {
                bm25a_doc_keys_init_try(index, keys_buf, cur_cx, false)?;
                keys_doc_impl(keys_buf, values, isnull, cx)
            })();
            bm25a_pfree(keys_buf);
            r
        })
    }
}
pub unsafe extern "C" fn sift_bm25_slot_doc(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    estate: *mut sift_abi::PgExecutorState,
) -> *mut c_void {
    unsafe {
        pg_call(index, || {
            let mut values = [0u64; INDEX_MAX_KEYS];
            let mut isnull = [false; INDEX_MAX_KEYS];
            bm25a_doc_slot_values_try(
                heap,
                info,
                slot,
                estate,
                values.as_mut_ptr(),
                isnull.as_mut_ptr(),
            )?;
            let cx = bm25a_mcxt_current();
            let keys_buf = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_palloc_try(cx, 4096, true, false, output, eb)
            })?;
            let r = (|| {
                bm25a_doc_keys_init_try(index, keys_buf, cx, false)?;
                keys_doc_impl(keys_buf, values.as_ptr(), isnull.as_ptr(), cx)
            })();
            bm25a_pfree(keys_buf);
            r
        })
    }
}
pub unsafe fn sift_bm25_keys_unique(
    keys: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    out_key: &mut u64,
) -> bool {
    let idx = unsafe { bm25a_doc_keys_index(keys) };
    pg_call(idx, || {
        if let Some(v) = keys_unique_impl(keys, values, isnull)? {
            *out_key = v;
            Ok(true)
        } else {
            Ok(false)
        }
    })
}
pub fn sift_attr_array_set(
    d: u64,
    max_n: c_int,
    out_set: &mut *mut i64,
    any_null: &mut bool,
) -> c_int {
    pg_call(ptr::null_mut(), || {
        attr_array_set_impl(d, max_n, out_set, any_null)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_attr_src(
    wt: *mut sift_abi::HostWriteTarget,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftAttrSrc {
    pg_call(ptr::null_mut(), || attr_src_impl(wt, mcxt))
}
pub fn sift_doc_next(c: *mut c_void) -> bool {
    pg_call(ptr::null_mut(), || doc_next_impl(c))
}
pub fn sift_doctext_writers_busy(index: *mut HostRel) -> bool {
    pg_call(index, || doctext_writers_busy_impl(index))
}
pub unsafe fn sift_doctext_open(index: *mut HostRel, settle: bool, windowed: bool) -> *mut c_void {
    pg_call(index, || {
        let (rr, cfg) = reads_rows(index)?;
        if !rr {
            return Ok(ptr::null_mut());
        }
        let mut dt = ptr::null_mut();
        unsafe { doctext_open_rs(index, &cfg, settle, windowed, &mut dt) }?;
        Ok(dt)
    })
}
pub unsafe fn sift_doctext_close(dt: *mut c_void) {
    pg_call(ptr::null_mut(), || {
        if !dt.is_null() {
            unsafe { doctext_close_rs(dt) }?;
        }
        Ok(())
    });
}
pub unsafe fn sift_doctext_exists(dt: *mut c_void, tid: *const c_void) -> bool {
    unsafe {
        pg_call(ptr::null_mut(), || {
            let (blk, off) = read_tid(tid);
            let mut st = Bm25aDocTextState::default();
            bm25a_doctext_get_state(dt, &mut st);
            doctext_fetch(dt, &mut st, blk, off)
        })
    }
}
pub fn sift_doctext_prime(dt: *mut c_void, c: *mut c_void) {
    pg_call(ptr::null_mut(), || doctext_prime_impl(dt, c));
}
pub unsafe fn sift_doctext_terms(
    dt: *mut c_void,
    tid: *const c_void,
    terms_out: *mut *mut SiftTermFreq,
    nterms_out: &mut c_int,
    dl_out: &mut u32,
    len_out: &mut c_int,
) -> bool {
    pg_call(ptr::null_mut(), || {
        let (blk, off) = unsafe { read_tid(tid) };
        doctext_terms_impl(dt, blk, off, terms_out, nterms_out, dl_out, len_out)
    })
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_index_access_doc: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_bm25_assemble_doc as *const ::core::ffi::c_void,
    sift_bm25_doc_keys as *const ::core::ffi::c_void,
    sift_bm25_slot_doc as *const ::core::ffi::c_void,
]);
