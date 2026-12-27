//! `SIFT_HOST_TRY`-guarded Format 1 source document/JSON/text/TID helpers and
//! `f1_jsonb_ops` vtable callbacks (`host_pg/f1_pg_parallel_build.c` op 2/3).

use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootPage};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{SIFT_AGG_MAX_COLS, SiftAggBatchC};

use crate::core::store_card::SiftSrcLeafC;
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::{SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::root::pg_callbacks::{list_len, mcxt_switch, palloc_cur};
use crate::root::scan_sample_exports::{
    sift_rs_eng_filter_json_types, sift_rs_eng_scatter_json_tag,
};
use crate::store_run::member::sift_f1_datum_int;
use crate::store_run::member::sift_f1_member_poison;
use crate::store_run::member::sift_f1_num_match;
use crate::store_run::member::sift_f1_num_match_payload;
use crate::store_run::member::sift_f1_put_f8_int;
use crate::store_run::member::sift_rs_f1_member_doc;
use crate::store_run::member::sift_rs_f1_member_raise;
use crate::store_run::sift_f1_att_expr;
use crate::store_run::sift_f1_att_heap_column;

pub(crate) use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
};

pub(crate) use crate::abi::ws::{
    JSON_EXTRACT_RAISES, JSON_EXTRACT_VALUE, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_VALUE,
    SIFT_SRC_DICT_ENTRY, SiftAggJsonValueC,
};
pub(crate) use sift_abi::agg::SIFT_VEC_LEN;
pub(crate) use sift_pg_base::abi::consts::{
    RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION, SIFT_SB_PAGES,
};

const JT_NONE: u8 = 5;
const SIFT_SRC_JT_MASKS: [u32; 7] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];
pub(crate) const SIFT_SRC_JT_PRESENT: u32 = 0x7F & !0x20;

#[repr(C)]
pub(crate) struct SiftLikeNeedleC {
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
pub(crate) struct SiftTextQualC {
    pub like: bool,
    pub negate: bool,
    pub shape: u32,
    pub bytes: *const u8,
    pub len: u32,
    pub needle: SiftLikeNeedleC,
}

#[inline]
pub(crate) fn nwords(nrow: c_int) -> usize {
    ((nrow.max(0) as usize) + 63) / 64
}

#[inline]
pub(crate) unsafe fn src_bit(bits: *const u64, r: usize) -> bool {
    ((unsafe { *bits.add(r >> 6) } >> (r & 63)) & 1) != 0
}

#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}

fn src_fetch_row_impl(s: &mut SiftF1SrcC, tag: u64) -> Result<bool, SiftError> {
    let blk = (tag >> 16) as u32;
    let off = (tag & 0xFFFF) as u32;
    if !s.index_fetch.is_null() {
        let mut r = pg_leaf!(RootPage; i32s_0: 9, p0: s.index_fetch, p1: s.snap, p2: s.fslot, u32s_0: blk, u32s_1: off);
        unsafe { r.try_call()? };
        Ok(r.b0)
    } else {
        // SAFETY: caller upholds PG leaf call invariants.
        let r = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 7, p0: s.rels.heap, p1: s.snap, p2: s.fslot, u32s_0: blk, u32s_1: off).try_run()?
        };
        Ok(r.b0)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fetch_row(s: *mut SiftF1SrcC, tag: u64) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = src_fetch_row_impl(&mut *s, tag)?;
            Ok(())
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
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: ptr::addr_of_mut!(s.base), u64s_0: tag, p1: atts.cast_mut(), i32s_3: n, p2: vals, p3: nulls).try_run()?
    };
    Ok(r.b3)
}

pub(crate) fn src_fetch_doc_impl(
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
    if !src_fetch_row_impl(s, tag)? {
        return Ok(false);
    }
    if s.doc_estate.is_null() {
        let old = unsafe { mcxt_switch(s.cx) };
        let res = (|| -> Result<(), SiftError> {
            let re = unsafe { pg::create_executor_state(s.fslot) }?;
            s.doc_estate = re.0;
            let na = unsafe { (*s.lay).natts } as usize;
            s.doc_expr = unsafe { palloc_cur(na * size_of::<*mut c_void>(), true)? }.cast();
            Ok(())
        })();
        unsafe { mcxt_switch(old) };
        res?;
    }
    let idx = (att - 1) as usize;
    if unsafe { (*s.doc_expr.add(idx)).is_null() } {
        let mut res_es =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate);
        unsafe { res_es.try_call()? };
        let old = unsafe { mcxt_switch(res_es.p1.cast()) };
        let expr = unsafe { sift_f1_att_expr(s.lay, att) };
        let mut rpe =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 3, p0: expr, p1: s.doc_estate);
        let r = unsafe { rpe.try_call() };
        unsafe { mcxt_switch(old) };
        r?;
        unsafe { *s.doc_expr.add(idx) = rpe.p2 };
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let res_es = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate).try_run()?
    };
    let ec = res_es.p3;

    {
        {
            let _ = unsafe { pg::reset_expr_context(ec.cast()) };
        }
    };
    // SAFETY: caller upholds PG leaf call invariants.
    let rev = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 4, p0:  *s.doc_expr.add(idx) , p1: ec, p2: s.fslot).try_run()?
    };
    *doc = rev.u64s_0 as usize;
    *isnull = rev.b0;
    Ok(true)
}

unsafe fn doc_type(doc: usize, path: *mut c_void) -> Result<u8, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 0, u64s_0: doc as u64, p0: path).try_run()?
    };
    Ok(r.i32s_2 as u8)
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
    let tids = unsafe { row_tids(s, rows.as_ptr(), rows.len())? };
    for (j, &row) in rows.iter().enumerate() {
        let t = tids[j];
        let blk = (u64::from(t.bi_hi) << 16) | u64::from(t.bi_lo);
        let tag = (blk << 16) | u64::from(t.ip_posid);
        let mut doc = 0usize;
        let mut isnull = false;
        if src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? {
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
        pg_result(ptr::null_mut(), || {
            let s = &mut *s_p;
            let l = &*l_p;
            let nw = nwords(s.unit.nrow);
            let mut given = vec![0u64; nw + 8];
            ptr::copy_nonoverlapping(bits, given.as_mut_ptr(), nw);
            let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, u32s_0: types, p3: bits).try_run()?;
            if rft.b1 {
                out = rft.b0;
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
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_read_types(s_p: *mut SiftF1SrcC, i: c_int) {
    unsafe {
        pg_result(ptr::null_mut(), || {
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
                let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), i32s_3: jl.id, u32s_0: mask, p3: bits.as_mut_ptr()).try_run()?;
                if !rft.b0 && rft.b1 {
                    continue;
                }
                if !rft.b1 {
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
        });
    }
}

fn fill_docs_impl(s: &mut SiftF1SrcC, b: &SiftAggBatchC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.ndocs <= 0 {
            return Ok(());
        }
        let nd = s.ndocs as usize;
        let mut vals = [0usize; SIFT_AGG_MAX_COLS];
        let mut nulls = [false; SIFT_AGG_MAX_COLS];
        for r in 0..b.n as usize {
            if !b.mask.is_null() && !src_bit(b.mask, r) {
                continue;
            }
            let found = src_fetch_via_base(
                s,
                *b.tag.add(r),
                s.doc_att.as_ptr(),
                s.ndocs,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
            )?;
            if !found {
                return Err(SiftError::Invariant {
                    msg: "a row the aggregate scan keeps is there when its document is read".into(),
                });
            }
            let old = mcxt_switch(s.batch_cx);
            let res = (|| -> Result<(), SiftError> {
                for d in 0..nd {
                    let i = s.doc_col[d] as usize;
                    if !nulls[d] {
                        let rdt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 1, u64s_0: vals[d] as u64).try_run()?;

                        *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                        *s.data[i].cast::<usize>().add(r) = rdt.u64s_1 as usize;
                    }
                }
                Ok(())
            })();
            mcxt_switch(old);
            res?;
        }
        Ok(())
    }
}

fn exception_member(s: &mut SiftF1SrcC, i: usize, tag: u64) -> Result<*const c_void, SiftError> {
    let mut doc = 0usize;
    let mut isnull = false;
    let l = unsafe { &*s.col_leaf[i] };
    if !src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? {
        return Err(SiftError::Invariant {
            msg: "a row the aggregate scan keeps is there when its document is read".into(),
        });
    }
    if isnull {
        return Ok(ptr::null());
    }
    if unsafe { list_len(l.path.cast()) } == 1 {
        let mut rm =
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 2, u64s_0: doc as u64, p0: l.path);
        unsafe { rm.try_call()? };
        return Ok(rm.p1);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rp = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 3, u64s_0: doc as u64, p0: l.path, p1: s.batch_cx).try_run()?
    };
    Ok(if rp.b0 { rp.p2 } else { ptr::null() })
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let typid = exception_type(s, i);
        let mlen = varlena_size(m);
        let col = &s.r#in.col[i];
        if col.r#type == SVEC_I64 as c_int && !col.jint && !col.jsonb_cast && typid == INT8OID {
            let mut out_v = 0i64;
            if crate::col::shred::exports::sift_rs_shred_held_int(m.cast(), mlen, &mut out_v) > 0 {
                *s.data[i].cast::<i64>().add(r) = out_v;
                *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
            }
            return Ok(());
        }
        let mut v = SiftAggJsonValueC {
            text: ptr::null(),
            tlen: 0,
            value: 0,
        };
        let rr = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 21, u32s_0: typid, u32s_1: mlen, p1: m.cast_mut(), p2: s.batch_cx, p3: ptr::from_mut(&mut v), b0: false, b1: col.jsonb_cast).try_run()?;
        let x = rr.i32s_3;
        let raises = x == JSON_EXTRACT_RAISES as c_int;
        *s.raises[i].add(r >> 6) |= u64::from(raises) << (r & 63);
        s.has_raises |= raises;
        if x != JSON_EXTRACT_VALUE {
            return Ok(());
        }
        {
            if col.r#type == SVEC_F64 as c_int {
                *s.data[i].cast::<f64>().add(r) = f64::from_bits(v.value as u64);
            } else if col.r#type == SVEC_I64 as c_int {
                *s.data[i].cast::<i64>().add(r) = sift_f1_datum_int(typid, v.value);
            } else {
                *s.data[i].cast::<SiftStrViewC>().add(r) =
                    SiftStrViewC::make(v.text.cast(), v.tlen);
            }
            *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
        }
        Ok(())
    }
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
    let ci =
        unsafe { pg::inspect_node(s.r#in.col[idx].numeric_match.cast_mut()) }.unwrap_or_default();
    let wanted = ci.6 as i64;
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
        pg_result(ptr::null_mut(), || {
            let s = &mut *base.cast::<SiftF1SrcC>();
            let c = col as usize;
            if !s.col_mem[c].is_null() {
                let mut doc = 0usize;
                let mut isnull = false;
                if src_fetch_doc_impl(s, tag, i32::from(s.mem_att[c]), &mut doc, &mut isnull)?
                    && !isnull
                {
                    sift_rs_f1_member_raise(s.col_mem[c], doc, s.batch_cx)?;
                }
            } else if s.jkind[c] == SIFT_F1_JSON_VALUE {
                let m = exception_member(s, c, tag)?;
                if !m.is_null() {
                    let mlen = varlena_size(m);
                    let _rr = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 21, u32s_0: exception_type(s, c), u32s_1: mlen, p1: m.cast_mut(), p2: s.batch_cx, b0: true, b1: s.r#in.col[c].jsonb_cast).try_run()?;
                }
            }
            Err(SiftError::Invariant {
                msg: format!(
                    "row {tag} of relation {} has a value whose cast raises",
                    s.r#in.indexoid
                ),
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_fill_docs(s: *mut SiftF1SrcC, b: *const SiftAggBatchC) {
    unsafe { pg_result(ptr::null_mut(), || fill_docs_impl(&mut *s, &*b)) };
}

pub(crate) unsafe fn sift_cpg_src_fill_heap_rows(
    vs: *mut c_void,
    vb: *mut c_void,
    docs: bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *vs.cast::<SiftF1SrcC>();
        let b = &mut *vb.cast::<SiftAggBatchC>();
        s.reread.fill(0);
        if docs {
            fill_docs_impl(s, b)?;
        }
        let old = mcxt_switch(s.batch_cx);
        let res1 = (|| -> Result<(), SiftError> {
            let nc = s.r#in.ncols as usize;
            let bn = b.n as usize;
            for i in 0..nc {
                if !s.has_unheld[i] {
                    continue;
                }
                for r in 0..bn {
                    if !src_bit(s.unheld[i], r) || (!b.mask.is_null() && !src_bit(b.mask, r)) {
                        continue;
                    }
                    s.reread[r >> 6] |= 1u64 << (r & 63);
                    if s.jkind[i] == SIFT_F1_JSON_NUM_MATCH {
                        let m = exception_member(s, i, s.tag[r])?;
                        if !m.is_null() {
                            let mlen = varlena_size(m);
                            let v = sift_f1_num_match_payload(
                                s.r#in.col[i].numeric_match,
                                m.cast(),
                                mlen,
                            );

                            *s.data[i].cast::<i64>().add(r) = v;
                            *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                        }
                    } else if s.jkind[i] != SIFT_F1_JSON_VALUE {
                        let mut d = 0usize;
                        let mut isnull = false;
                        let att = (*s.col_leaf[i]).attno as i16;
                        let found = src_fetch_via_base(s, s.tag[r], &att, 1, &mut d, &mut isnull)?;
                        if !found || isnull {
                            return Err(SiftError::Invariant {
                                msg: format!(
                                    "row {} of relation {} has the NaN its leaf holds",
                                    s.tag[r], s.r#in.indexoid
                                ),
                            });
                        }
                        if s.r#in.col[i].r#type == SVEC_F64 as c_int {
                            let fv = if (*s.col_leaf[i]).typid == FLOAT4OID {
                                f4_datum_wide(d as u64)
                            } else {
                                f64::from_bits(d as u64)
                            };
                            *s.data[i].cast::<f64>().add(r) = fv;
                        } else {
                            *s.data[i].cast::<usize>().add(r) = d;
                        }
                    } else {
                        let m = exception_member(s, i, s.tag[r])?;
                        if !m.is_null() {
                            put_exception(s, i, r, m)?;
                        }
                    }
                }
            }
            Ok(())
        })();
        mcxt_switch(old);
        res1?;

        let nc = s.r#in.ncols as usize;
        let bn = b.n as usize;
        for i in 0..nc {
            if s.col_mem[i].is_null() {
                continue;
            }
            let poison = sift_f1_member_poison(s.col_mem[i]);
            for r in 0..bn {
                if !src_bit(poison, r) || (!b.mask.is_null() && !src_bit(b.mask, r)) {
                    continue;
                }
                s.reread[r >> 6] |= 1u64 << (r & 63);
                let mut doc = 0usize;
                let mut isnull = false;
                let tag = *b.tag.add(r);
                if !src_fetch_doc_impl(s, tag, i32::from(s.mem_att[i]), &mut doc, &mut isnull)? {
                    return Err(SiftError::Invariant {
                        msg: "a row the aggregate scan keeps is there when its document is read"
                            .into(),
                    });
                }
                let mut ok_doc = false;
                if !isnull {
                    sift_rs_f1_member_doc(
                        s.col_mem[i],
                        doc,
                        s.batch_cx,
                        s.data[i],
                        r as u32,
                        s.raises[i],
                        &mut s.has_raises,
                        &mut ok_doc,
                    )?;
                }

                if ok_doc {
                    *s.valid[i].add(r >> 6) |= 1u64 << (r & 63);
                } else {
                    *s.valid[i].add(r >> 6) &= !(1u64 << (r & 63));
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
    }
}

pub(crate) unsafe fn row_tids(
    s: &mut SiftF1SrcC,
    rows: *const u32,
    n: usize,
) -> Result<[CItemPointerData; SIFT_VEC_LEN], SiftError> {
    let mut tids = [CItemPointerData {
        bi_hi: 0,
        bi_lo: 0,
        ip_posid: 0,
    }; SIFT_VEC_LEN];
    // SAFETY: caller upholds PG leaf call invariants.
    let _rt = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 15, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), p3: rows.cast_mut(), i32s_3: n as i32, p4: tids.as_mut_ptr()).try_run()?
    };
    Ok(tids)
}
