//! `SIFT_HOST_TRY`-guarded Format 1 source document/JSON/text/TID helpers and
//! `f1_jsonb_ops` vtable callbacks (`src/host_pg/f1_leaf_a2.c` op 2/3).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::SiftStrViewC;
use crate::r3_f1_bm_ffi::f1_engine::{
    SCL_OBJECT, SCL_SCALAR, SCV_CODE, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_PREFIX,
    SIFT_COLOP_SUFFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL, SIFT_LIKE_SUFFIX, SVEC_F64, SVEC_I64,
    SVEC_STRVIEW,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, list_len, list_nth_ptr, mcxt_switch, palloc_cur, pfree,
};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::{
    sift_rs_eng_filter_json_types, sift_rs_eng_scatter_json_tag,
};
use crate::r3_f1_ws_ffi::abi::{SIFT_AGG_MAX_COLS, SiftAggBatchC, SiftSrcVecC};
use crate::r3_f1_ws_ffi::abi_src::SiftF1SrcC;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::store_ops::{sift_f1_att_expr, sift_f1_att_heap_column, sift_f1_att_leaf};
use crate::r3_f1_ws_ffi::store_ops_member::{
    sift_f1_datum_int, sift_f1_member_poison, sift_f1_num_match, sift_f1_num_match_payload,
    sift_f1_put_f8_int, sift_rs_f1_member_doc, sift_rs_f1_member_raise,
    sift_rs_f1_member_value_leaf,
};

pub(super) use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
};

pub(super) use crate::abi::consts::{
    RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION, SIFT_SB_PAGES,
};
pub(super) use crate::r3_f1_ws_ffi::abi::{
    SAGG_JX_RAISES, SAGG_JX_VALUE, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_VALUE, SIFT_SRC_DICT_ENTRY,
    SiftAggJsonValueC,
};
pub(super) use sift_abi::agg::SIFT_VEC_LEN;

const JT_NONE: u8 = 5;
const SIFT_SRC_JT_MASKS: [u32; 7] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];
pub(super) const SIFT_SRC_JT_PRESENT: u32 = 0x7F & !0x20;

#[repr(C)]
pub(super) struct SiftLikeNeedleC {
    pub bytes: *mut u8,
    pub len: u32,
    pub fold: bool,
    pub has_ik: bool,
    pub first: u8,
    pub last: u8,
    pub first_or: u8,
    pub last_or: u8,
    pub tw_periodic: bool,
    pub tw_ell: i32,
    pub tw_per: u32,
}

#[repr(C)]
pub(super) struct SiftTextQualC {
    pub like: bool,
    pub negate: bool,
    pub shape: u32,
    pub bytes: *const u8,
    pub len: u32,
    pub needle: SiftLikeNeedleC,
}

#[inline]
pub(super) fn nwords(nrow: c_int) -> usize {
    ((nrow.max(0) as usize) + 63) / 64
}

#[inline]
pub(super) unsafe fn src_bit(bits: *const u64, r: usize) -> bool {
    ((unsafe { *bits.add(r >> 6) } >> (r & 63)) & 1) != 0
}

#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}

unsafe fn src_fetch_row_impl(s: &mut SiftF1SrcC, tag: u64) -> Result<bool, SiftError> {
    let blk = (tag >> 16) as u32;
    let off = (tag & 0xFFFF) as u32;
    if !s.index_fetch.is_null() {
        let mut r = SiftF1APgReq::sub(9)
            .p(0, s.index_fetch)
            .p(1, s.snap)
            .p(2, s.fslot)
            .u(0, blk)
            .u(1, off);
        unsafe { call3(20, &mut r)? };
        Ok(r.b[0])
    } else {
        let mut r = SiftF1APgReq::sub(0)
            .i(1, 1)
            .i(2, 7)
            .p(0, s.rels.heap)
            .p(1, s.snap)
            .p(2, s.fslot)
            .u(0, blk)
            .u(1, off);
        unsafe { f1a2_try(3, &mut r)? };
        Ok(r.b[0])
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch_row(s: *mut SiftF1SrcC, tag: u64) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = src_fetch_row_impl(&mut *s, tag)?;
                Ok(())
            })
        });
    }
    out
}

unsafe fn src_fetch_via_base(
    s: &mut SiftF1SrcC,
    tag: u64,
    atts: *const i16,
    n: c_int,
    vals: *mut usize,
    nulls: *mut bool,
) -> Result<bool, SiftError> {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 5)
        .p(0, ptr::addr_of_mut!(s.base).cast())
        .u64v(0, tag)
        .p(1, atts.cast_mut().cast())
        .i(3, n)
        .p(2, vals.cast())
        .p(3, nulls.cast());
    unsafe { f1a2_try(3, &mut r)? };
    Ok(r.b[3])
}

pub(super) unsafe fn src_fetch_doc_impl(
    s: &mut SiftF1SrcC,
    tag: u64,
    att: c_int,
    doc: &mut usize,
    isnull: &mut bool,
) -> Result<bool, SiftError> {
    let heapatt = unsafe { sift_f1_att_heap_column(s.lay, att) };
    if heapatt != 0 {
        return unsafe { src_fetch_via_base(s, tag, &heapatt, 1, doc, isnull) };
    }
    if !unsafe { src_fetch_row_impl(s, tag)? } {
        return Ok(false);
    }
    if s.doc_estate.is_null() {
        let old = unsafe { mcxt_switch(s.cx) };
        let res = (|| -> Result<(), SiftError> {
            let mut re = SiftF1APgReq::sub(1).i(1, 1).i(2, 0).p(0, s.fslot);
            unsafe { call1(3, &mut re)? };
            s.doc_estate = re.p[1];
            let na = unsafe { (*s.lay).natts } as usize;
            s.doc_expr = unsafe { palloc_cur(na * size_of::<*mut c_void>(), true)? }.cast();
            Ok(())
        })();
        unsafe { mcxt_switch(old) };
        res?;
    }
    let idx = (att - 1) as usize;
    if unsafe { (*s.doc_expr.add(idx)).is_null() } {
        let mut res_es = SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, s.doc_estate);
        unsafe { f1a2_try(2, &mut res_es)? };
        let old = unsafe { mcxt_switch(res_es.p[1].cast()) };
        let expr = unsafe { sift_f1_att_expr(s.lay, att) };
        let mut rpe = SiftF1APgReq::sub(0)
            .i(1, 2)
            .i(2, 3)
            .p(0, expr)
            .p(1, s.doc_estate);
        let r = unsafe { f1a2_try(2, &mut rpe) };
        unsafe { mcxt_switch(old) };
        r?;
        unsafe { *s.doc_expr.add(idx) = rpe.p[2] };
    }
    let mut rec = SiftF1APgReq::sub(1).i(1, 1).i(2, 0).p(0, s.fslot);
    // Get per-tuple expr context from existing doc_estate? Wait: `doc_estate` already exists,
    // use `CreateStandaloneExprContext` or read `GetPerTupleExprContext(s->doc_estate)`!
    // Even simpler: in `f1_leaf_a2.c` op 2, k=0, m=2, `i32[2] == 5` returns `es->es_query_cxt`, `es->es_snapshot`,
    // and we can also return `GetPerTupleExprContext(es)` in `r->p[3]` (1 line in `f1_leaf_a2.c`)!
    let _ = &mut rec;
    let mut res_es = SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, s.doc_estate);
    unsafe { f1a2_try(2, &mut res_es)? };
    let ec = res_es.p[3];
    let mut rrst = SiftF1APgReq::sub(1).i(1, 1).i(2, 1).p(0, ec);
    unsafe { call1_infallible(3, &mut rrst) };
    let mut rev = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 4)
        .p(0, unsafe { *s.doc_expr.add(idx) })
        .p(1, ec)
        .p(2, s.fslot);
    unsafe { f1a2_try(2, &mut rev)? };
    *doc = rev.u64s[0] as usize;
    *isnull = rev.b[0];
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch_doc(
    s: *mut SiftF1SrcC,
    tag: u64,
    att: c_int,
    doc: *mut usize,
    isnull: *mut bool,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = src_fetch_doc_impl(&mut *s, tag, att, &mut *doc, &mut *isnull)?;
                Ok(())
            })
        });
    }
    out
}

unsafe fn doc_type(doc: usize, path: *mut c_void) -> Result<u8, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 0).u64v(0, doc as u64).p(0, path);
    unsafe { f1a2_try(3, &mut r)? };
    Ok(r.i32s[2] as u8)
}

unsafe fn fetch_types(
    s: &mut SiftF1SrcC,
    l: &SiftSrcLeafC,
    rows: &[u32],
    bits: *mut u64,
    tags: *mut u8,
) -> Result<(), SiftError> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tids = [CItemPointerData {
        bi_hi: 0,
        bi_lo: 0,
        ip_posid: 0,
    }; SIFT_VEC_LEN];
    let mut rt = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 15)
        .p(0, s.rd.cast_mut())
        .p(1, s.src)
        .p(2, ptr::addr_of_mut!(s.unit).cast())
        .p(3, rows.as_ptr().cast_mut().cast())
        .i(3, rows.len() as i32)
        .p(4, tids.as_mut_ptr().cast());
    unsafe { f1a2_try(2, &mut rt)? };
    for (j, &row) in rows.iter().enumerate() {
        let t = tids[j];
        let blk = (u64::from(t.bi_hi) << 16) | u64::from(t.bi_lo);
        let tag = (blk << 16) | u64::from(t.ip_posid);
        let mut doc = 0usize;
        let mut isnull = false;
        if unsafe { src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? } {
            let tg = if isnull {
                JT_NONE
            } else {
                unsafe { doc_type(doc, l.path)? }
            };
            unsafe { *tags.add(row as usize) = tg };
        } else {
            let r = row as usize;
            unsafe { *bits.add(r >> 6) &= !(1u64 << (r & 63)) };
        }
    }
    Ok(())
}

unsafe fn heap_types(
    s: &mut SiftF1SrcC,
    l: &SiftSrcLeafC,
    bits: *mut u64,
    tags: *mut u8,
) -> Result<(), SiftError> {
    let mut rows = [0u32; SIFT_VEC_LEN];
    let mut k = 0usize;
    let nrow = s.unit.nrow as usize;
    for r in 0..nrow {
        if !unsafe { src_bit(bits, r) } {
            continue;
        }
        if k == SIFT_VEC_LEN {
            unsafe { fetch_types(s, l, &rows[..k], bits, tags)? };
            k = 0;
        }
        rows[k] = r as u32;
        k += 1;
    }
    unsafe { fetch_types(s, l, &rows[..k], bits, tags) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_filter_types(
    s_p: *mut SiftF1SrcC,
    l_p: *const SiftSrcLeafC,
    types: u32,
    bits: *mut u64,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *s_p;
                let l = &*l_p;
                let nw = nwords(s.unit.nrow);
                let mut given = vec![0u64; nw + 8];
                ptr::copy_nonoverlapping(bits, given.as_mut_ptr(), nw);
                let mut rft = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 16)
                    .p(0, s.rd.cast_mut())
                    .p(1, s.src)
                    .p(2, ptr::addr_of_mut!(s.unit).cast())
                    .i(3, l.id)
                    .u(0, types)
                    .p(3, bits.cast());
                f1a2_try(2, &mut rft)?;
                if rft.b[1] {
                    out = rft.b[0];
                    return Ok(());
                }
                ptr::copy_nonoverlapping(given.as_ptr(), bits, nw);
                let mut tags = vec![0u8; (s.unit.nrow.max(1)) as usize + 64];
                heap_types(s, l, bits, tags.as_mut_ptr())?;
                out = sift_rs_eng_filter_json_types(
                    bits,
                    nw as u32,
                    tags.as_ptr(),
                    s.unit.nrow as u32,
                    SIFT_SRC_JT_MASKS.as_ptr(),
                    SIFT_SRC_JT_MASKS.len() as u32,
                    types,
                );
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_read_types(s_p: *mut SiftF1SrcC, i: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *s_p;
                let nw = nwords(s.unit.nrow);
                let old = mcxt_switch(s.unit_cx);
                let jtag_res = palloc_cur(s.unit.nrow.max(1) as usize, true);
                mcxt_switch(old);
                let jtag = jtag_res?;
                s.jtag[i as usize] = jtag;
                let jl = &*s.jleaf[i as usize];
                let mut bits = vec![0u64; nw + 8];
                for (t, &mask) in SIFT_SRC_JT_MASKS.iter().enumerate() {
                    ptr::copy_nonoverlapping(s.bits, bits.as_mut_ptr(), nw);
                    let mut rft = SiftF1APgReq::sub(1)
                        .i(1, 1)
                        .i(2, 16)
                        .p(0, s.rd.cast_mut())
                        .p(1, s.src)
                        .p(2, ptr::addr_of_mut!(s.unit).cast())
                        .i(3, jl.id)
                        .u(0, mask)
                        .p(3, bits.as_mut_ptr().cast());
                    f1a2_try(2, &mut rft)?;
                    if !rft.b[0] && rft.b[1] {
                        continue;
                    }
                    if !rft.b[1] {
                        let sbits = s.bits;
                        heap_types(s, jl, sbits, jtag)?;
                        return Ok(());
                    }
                    sift_rs_eng_scatter_json_tag(
                        bits.as_ptr(),
                        nw as u32,
                        jtag,
                        s.unit.nrow as u32,
                        t as u8,
                    );
                }
                Ok(())
            })
        });
    }
}

unsafe fn fill_docs_impl(s: &mut SiftF1SrcC, b: &SiftAggBatchC) -> Result<(), SiftError> {
    if s.ndocs <= 0 {
        return Ok(());
    }
    let nd = s.ndocs as usize;
    let mut vals = [0usize; SIFT_AGG_MAX_COLS];
    let mut nulls = [false; SIFT_AGG_MAX_COLS];
    for r in 0..b.n as usize {
        if !b.mask.is_null() && !unsafe { src_bit(b.mask, r) } {
            continue;
        }
        let found = unsafe {
            src_fetch_via_base(
                s,
                *b.tag.add(r),
                s.doc_att.as_ptr(),
                s.ndocs,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
            )?
        };
        if !found {
            return Err(SiftError::Invariant {
                msg: "a row the aggregate scan keeps is there when its document is read".into(),
            });
        }
        let old = unsafe { mcxt_switch(s.batch_cx) };
        let res = (|| -> Result<(), SiftError> {
            for d in 0..nd {
                let i = s.doc_col[d] as usize;
                if !nulls[d] {
                    let mut rdt = SiftF1APgReq::sub(0).i(1, 1).i(2, 1).u64v(0, vals[d] as u64);
                    unsafe { f1a2_try(3, &mut rdt)? };
                    unsafe {
                        *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                        *s.data[i].cast::<usize>().add(r) = rdt.u64s[1] as usize;
                    }
                }
            }
            Ok(())
        })();
        unsafe { mcxt_switch(old) };
        res?;
    }
    Ok(())
}

unsafe fn exception_member(
    s: &mut SiftF1SrcC,
    i: usize,
    tag: u64,
) -> Result<*const c_void, SiftError> {
    let mut doc = 0usize;
    let mut isnull = false;
    let l = unsafe { &*s.col_leaf[i] };
    if !unsafe { src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? } {
        return Err(SiftError::Invariant {
            msg: "a row the aggregate scan keeps is there when its document is read".into(),
        });
    }
    if isnull {
        return Ok(ptr::null());
    }
    if unsafe { list_len(l.path) } == 1 {
        let mut rm = SiftF1APgReq::sub(0)
            .i(1, 1)
            .i(2, 2)
            .u64v(0, doc as u64)
            .p(0, l.path);
        unsafe { f1a2_try(3, &mut rm)? };
        return Ok(rm.p[1]);
    }
    let mut rp = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 3)
        .u64v(0, doc as u64)
        .p(0, l.path)
        .p(1, s.batch_cx.cast());
    unsafe { f1a2_try(3, &mut rp)? };
    Ok(if rp.b[0] { rp.p[2] } else { ptr::null() })
}

#[inline]
fn exception_type(s: &SiftF1SrcC, i: usize) -> u32 {
    if s.r#in.col[i].r#type == SVEC_STRVIEW as c_int {
        TEXTOID
    } else {
        s.r#in.col[i].typid
    }
}

#[inline]
unsafe fn varlena_size(p: *const c_void) -> u32 {
    let hdr = unsafe { *p.cast::<u32>() };
    (hdr >> 2) & 0x3FFF_FFFF
}

unsafe fn put_exception(
    s: &mut SiftF1SrcC,
    i: usize,
    r: usize,
    m: *const c_void,
) -> Result<(), SiftError> {
    let typid = exception_type(s, i);
    let mlen = unsafe { varlena_size(m) };
    let col = &s.r#in.col[i];
    if col.r#type == SVEC_I64 as c_int && !col.jint && !col.jsonb_cast && typid == INT8OID {
        let mut out_v = 0i64;
        if unsafe {
            crate::r3_col_ffi::shred_exports::sift_rs_shred_held_int(m.cast(), mlen, &mut out_v)
        } > 0
        {
            unsafe {
                *s.data[i].cast::<i64>().add(r) = out_v;
                *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
            }
        }
        return Ok(());
    }
    let mut v = SiftAggJsonValueC {
        text: ptr::null(),
        tlen: 0,
        value: 0,
    };
    let mut rr = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 21)
        .u(0, typid)
        .u(1, mlen)
        .p(1, m.cast_mut())
        .p(2, s.batch_cx.cast())
        .p(3, ptr::from_mut(&mut v).cast())
        .b(0, false)
        .b(1, col.jsonb_cast);
    unsafe { f1a2_try(2, &mut rr)? };
    let x = rr.i32s[3];
    let raises = x == SAGG_JX_RAISES;
    unsafe { *s.raises[i].add(r >> 6) |= u64::from(raises) << (r & 63) };
    s.has_raises |= raises;
    if x != SAGG_JX_VALUE {
        return Ok(());
    }
    unsafe {
        if col.r#type == SVEC_F64 as c_int {
            *s.data[i].cast::<f64>().add(r) = f64::from_bits(v.value as u64);
        } else if col.r#type == SVEC_I64 as c_int {
            *s.data[i].cast::<i64>().add(r) = sift_f1_datum_int(typid, v.value);
        } else {
            *s.data[i].cast::<SiftStrViewC>().add(r) = SiftStrViewC::make(v.text.cast(), v.tlen);
        }
        *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_put_num_match(
    s_p: *mut SiftF1SrcC,
    i: c_int,
    r: u32,
    n: c_int,
) {
    let s = unsafe { &mut *s_p };
    let idx = i as usize;
    let nu = n as usize;
    let ru = r as usize;
    let v = &s.read_vec[s.col_read[idx] as usize];
    let ovf = !v.ovf.is_null() && unsafe { src_bit(v.ovf, ru) };
    if !ovf && !v.isnull.is_null() && unsafe { *v.isnull.add(ru) != 0 } {
        return;
    }
    let mut ci = SiftF1APgReq::sub(1)
        .i(1, 0)
        .p(0, s.r#in.col[idx].numeric_match.cast_mut());
    unsafe { call1_infallible(1, &mut ci) };
    let wanted = ci.u64s[0] as i64;
    let mut out_v = 0i64;
    let f = unsafe { *v.data.cast::<f64>().add(ru) };
    if ovf || !unsafe { sift_f1_num_match(f, wanted, &mut out_v) } {
        unsafe { *s.unheld[idx].add(nu >> 6) |= 1u64 << (nu & 63) };
        s.has_unheld[idx] = true;
        return;
    }
    unsafe {
        *s.data[idx].cast::<i64>().add(nu) = out_v;
        *s.valid[idx].add(nu >> 6) |= 1u64 << (nu & 63);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_put_f8_int(s_p: *mut SiftF1SrcC, i: c_int, n: c_int, f: f64) {
    let s = unsafe { &mut *s_p };
    let idx = i as usize;
    let nu = n as usize;
    unsafe { *s.data[idx].cast::<i64>().add(nu) = 0 };
    if s.r#in.col[idx].jsonb_cast {
        unsafe {
            sift_f1_put_f8_int(
                s.r#in.col[idx].typid,
                f,
                n as u32,
                s.data[idx].cast(),
                s.valid[idx],
                s.unheld[idx],
                &mut s.has_unheld[idx],
                s.raises[idx],
                &mut s.has_raises,
            );
        }
    } else {
        unsafe { *s.unheld[idx].add(nu >> 6) |= 1u64 << (nu & 63) };
        s.has_unheld[idx] = true;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_raise(base: *mut c_void, col: c_int, tag: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *base.cast::<SiftF1SrcC>();
                let c = col as usize;
                if !s.col_mem[c].is_null() {
                    let mut doc = 0usize;
                    let mut isnull = false;
                    if src_fetch_doc_impl(s, tag, i32::from(s.mem_att[c]), &mut doc, &mut isnull)?
                        && !isnull
                    {
                        let mut eb2 = SiftErrBuf::zeroed();
                        check_host_st(
                            sift_rs_f1_member_raise(s.col_mem[c], doc, s.batch_cx, &mut eb2),
                            &eb2,
                        )?;
                    }
                } else if s.jkind[c] == SIFT_F1_JSON_VALUE {
                    let m = exception_member(s, c, tag)?;
                    if !m.is_null() {
                        let mlen = varlena_size(m);
                        let mut rr = SiftF1APgReq::sub(1)
                            .i(1, 1)
                            .i(2, 21)
                            .u(0, exception_type(s, c))
                            .u(1, mlen)
                            .p(1, m.cast_mut())
                            .p(2, s.batch_cx.cast())
                            .b(0, true)
                            .b(1, s.r#in.col[c].jsonb_cast);
                        f1a2_try(2, &mut rr)?;
                    }
                }
                Err(SiftError::Invariant {
                    msg: format!(
                        "row {tag} of relation {} has a value whose cast raises",
                        s.r#in.indexoid
                    ),
                })
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fill_docs(s: *mut SiftF1SrcC, b: *const SiftAggBatchC) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { fill_docs_impl(&mut *s, &*b) })
        });
    }
}

pub(crate) unsafe fn sift_cpg_src_fill_heap_rows(
    vs: *mut c_void,
    vb: *mut c_void,
    docs: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let s = unsafe { &mut *vs.cast::<SiftF1SrcC>() };
            let b = unsafe { &mut *vb.cast::<SiftAggBatchC>() };
            s.reread.fill(0);
            if docs {
                unsafe { fill_docs_impl(s, b)? };
            }
            let old = unsafe { mcxt_switch(s.batch_cx) };
            let res1 = (|| -> Result<(), SiftError> {
                let nc = s.r#in.ncols as usize;
                let bn = b.n as usize;
                for i in 0..nc {
                    if !s.has_unheld[i] {
                        continue;
                    }
                    for r in 0..bn {
                        if !unsafe { src_bit(s.unheld[i], r) }
                            || (!b.mask.is_null() && !unsafe { src_bit(b.mask, r) })
                        {
                            continue;
                        }
                        s.reread[r >> 6] |= 1u64 << (r & 63);
                        if s.jkind[i] == SIFT_F1_JSON_NUM_MATCH {
                            let m = unsafe { exception_member(s, i, s.tag[r])? };
                            if !m.is_null() {
                                let mlen = unsafe { varlena_size(m) };
                                let v = unsafe {
                                    sift_f1_num_match_payload(
                                        s.r#in.col[i].numeric_match,
                                        m.cast(),
                                        mlen,
                                    )
                                };
                                unsafe {
                                    *s.data[i].cast::<i64>().add(r) = v;
                                    *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                                }
                            }
                        } else if s.jkind[i] != SIFT_F1_JSON_VALUE {
                            let mut d = 0usize;
                            let mut isnull = false;
                            let att = unsafe { (*s.col_leaf[i]).attno } as i16;
                            let found = unsafe {
                                src_fetch_via_base(s, s.tag[r], &att, 1, &mut d, &mut isnull)?
                            };
                            if !found || isnull {
                                return Err(SiftError::Invariant {
                                    msg: format!(
                                        "row {} of relation {} has the NaN its leaf holds",
                                        s.tag[r], s.r#in.indexoid
                                    ),
                                });
                            }
                            if s.r#in.col[i].r#type == SVEC_F64 as c_int {
                                let fv = if unsafe { (*s.col_leaf[i]).typid } == FLOAT4OID {
                                    f4_datum_wide(d as u64)
                                } else {
                                    f64::from_bits(d as u64)
                                };
                                unsafe { *s.data[i].cast::<f64>().add(r) = fv };
                            } else {
                                unsafe { *s.data[i].cast::<usize>().add(r) = d };
                            }
                        } else {
                            let m = unsafe { exception_member(s, i, s.tag[r])? };
                            if !m.is_null() {
                                unsafe { put_exception(s, i, r, m)? };
                            }
                        }
                    }
                }
                Ok(())
            })();
            unsafe { mcxt_switch(old) };
            res1?;

            let nc = s.r#in.ncols as usize;
            let bn = b.n as usize;
            let mut eb2 = SiftErrBuf::zeroed();
            for i in 0..nc {
                if s.col_mem[i].is_null() {
                    continue;
                }
                let poison = unsafe { sift_f1_member_poison(s.col_mem[i]) };
                for r in 0..bn {
                    if !unsafe { src_bit(poison, r) }
                        || (!b.mask.is_null() && !unsafe { src_bit(b.mask, r) })
                    {
                        continue;
                    }
                    s.reread[r >> 6] |= 1u64 << (r & 63);
                    let mut doc = 0usize;
                    let mut isnull = false;
                    let tag = unsafe { *b.tag.add(r) };
                    if !unsafe {
                        src_fetch_doc_impl(s, tag, i32::from(s.mem_att[i]), &mut doc, &mut isnull)?
                    } {
                        return Err(SiftError::Invariant {
                            msg:
                                "a row the aggregate scan keeps is there when its document is read"
                                    .into(),
                        });
                    }
                    let mut ok_doc = false;
                    if !isnull {
                        let st = unsafe {
                            sift_rs_f1_member_doc(
                                s.col_mem[i],
                                doc,
                                s.batch_cx,
                                s.data[i],
                                r as u32,
                                s.raises[i],
                                &mut s.has_raises,
                                &mut ok_doc,
                                &mut eb2,
                            )
                        };
                        check_host_st(st, &eb2)?;
                    }
                    unsafe {
                        if ok_doc {
                            *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                        } else {
                            *s.valid[i].add(r >> 6) &= !(1u64 << (r & 63));
                        }
                    }
                }
            }
            b.pad_40 = if s.has_raises {
                s.raises.as_ptr() as usize as u64
            } else {
                0
            };
            for w in 0..nwords(c_int::from(b.n)) {
                s.rows_reread += u64::from(s.reread[w].count_ones());
            }
            Ok(())
        })(),
        eb,
    )
}
