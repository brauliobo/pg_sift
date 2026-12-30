use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootPage};
use crate::abi::src::SiftF1SrcC;
pub(crate) use crate::abi::ws::{
    JSON_EXTRACT_RAISES, JSON_EXTRACT_VALUE, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_VALUE,
    SIFT_SRC_DICT_ENTRY, SiftAggJsonValueC,
};
use crate::abi::ws::{SIFT_AGG_MAX_COLS, SiftAggBatchC};
use crate::core::store_card::SiftSrcLeafC;
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::{SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::leaf::pg;
use crate::root::pg_callbacks::{list_len, palloc_cur};
use crate::root::scan_sample_exports::{
    sift_rs_eng_filter_json_types, sift_rs_eng_scatter_json_tag,
};
use crate::store_run::member::{
    sift_f1_datum_int, sift_f1_member_poison, sift_f1_num_match, sift_f1_num_match_payload,
    sift_f1_put_f8_int, sift_rs_f1_member_doc, sift_rs_f1_member_raise,
};
use crate::store_run::{sift_f1_att_expr, sift_f1_att_heap_column};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
};
use sift_host::SiftError;
pub(crate) use sift_pg_base::abi::consts::{
    RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION, SIFT_SB_PAGES,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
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
    ((unsafe { opt_slice(bits, (r >> 6) + 1)[r >> 6] } >> (r & 63)) & 1) != 0
}
#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}
fn src_fetch_row_impl(s: &mut SiftF1SrcC, tag: u64) -> Result<bool, SiftError> {
    unsafe {
        let blk = (tag >> 16) as u32;
        let off = (tag & 0xFFFF) as u32;
        if !s.index_fetch.is_null() {
            let r = pg_leaf!(RootPage; i32s_0: 9, p0: s.index_fetch, p1: s.snap, p2: s.fslot, u32s_0: blk, u32s_1: off).try_run()?;
            Ok(r.b0)
        } else {
            let r =
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 7, p0: s.rels.heap, p1: s.snap, p2: s.fslot, u32s_0: blk, u32s_1: off).try_run()?
        ;
            Ok(r.b0)
        }
    }
}
pub unsafe extern "C" fn sift_f1_src_fetch_row(s: *mut SiftF1SrcC, tag: u64) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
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
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(s.cx) };
        let res = (|| -> Result<(), SiftError> {
            let re = unsafe { pg::create_executor_state(s.fslot.cast()) }?;
            s.doc_estate = re.0.cast();
            let na = unsafe { (&*s.lay).natts } as usize;
            s.doc_expr = unsafe { palloc_cur(na * size_of::<*mut c_void>(), true)? }.cast();
            Ok(())
        })();
        drop(_old_mcxt);
        res?;
    }
    let idx = (att - 1) as usize;
    let na = unsafe { (&*s.lay).natts } as usize;
    let exprs = unsafe { opt_slice_mut(s.doc_expr, na) };
    if exprs[idx].is_null() {
        let res_es = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate)
                .try_run()?
        };
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(res_es.p1.cast()) };
        let expr = unsafe { sift_f1_att_expr(s.lay, att) };
        let mut rpe =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 3, p0: expr, p1: s.doc_estate);
        let r = unsafe { rpe.try_call() };
        drop(_old_mcxt);
        r?;
        exprs[idx] = rpe.p2.cast();
    }
    let res_es = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate).try_run()?
    };
    let ec = res_es.p3;

    let _ = unsafe { pg::reset_expr_context(ec.cast()) };

    let rev = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 4, p0: exprs[idx], p1: ec, p2: s.fslot).try_run()?
    };
    *doc = rev.u64s_0 as usize;
    *isnull = rev.b0;
    Ok(true)
}
unsafe fn doc_type(doc: usize, path: *mut sift_abi::PgNode) -> Result<u8, SiftError> {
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
    unsafe {
        if rows.is_empty() {
            return Ok(());
        }
        let tids = row_tids(s, rows.as_ptr(), rows.len())?;
        let nrow = s.unit.nrow.max(0) as usize;
        let tags_sl = opt_slice_mut(tags, nrow);
        let bits_sl = opt_slice_mut(bits, nwords(s.unit.nrow));
        for (j, &row) in rows.iter().enumerate() {
            let t = tids[j];
            let blk = (u64::from(t.bi_hi) << 16) | u64::from(t.bi_lo);
            let tag = (blk << 16) | u64::from(t.ip_posid);
            let (mut doc, mut isnull) = (0usize, false);
            if src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? {
                let tg = if isnull {
                    JT_NONE
                } else {
                    doc_type(doc, l.path)?
                };
                tags_sl[row as usize] = tg;
            } else {
                let r = row as usize;
                bits_sl[r >> 6] &= !(1u64 << (r & 63));
            }
        }
        Ok(())
    }
}
unsafe fn heap_types(
    s: &mut SiftF1SrcC,
    l: &SiftSrcLeafC,
    bits: *mut u64,
    tags: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let mut rows = [0u32; SIFT_VEC_LEN];
        let (mut k, nrow) = (0usize, s.unit.nrow as usize);
        for r in 0..nrow {
            if !src_bit(bits, r) {
                continue;
            }
            if k == SIFT_VEC_LEN {
                fetch_types(s, l, &rows[..k], bits, tags)?;
                k = 0;
            }
            rows[k] = r as u32;
            k += 1;
        }
        fetch_types(s, l, &rows[..k], bits, tags)
    }
}
pub unsafe extern "C" fn sift_f1_src_filter_types(
    s_p: *mut SiftF1SrcC,
    l_p: *const SiftSrcLeafC,
    types: u32,
    bits: *mut u64,
) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            let s = &mut *s_p;
            let l = &*l_p;
            let nw = nwords(s.unit.nrow);
            let mut given = vec![0u64; nw + 8];
            sift_pg_base::guard::copy_opt(bits, given.as_mut_ptr(), nw);
            let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, u32s_0: types, p3: bits).try_run()?;
            if rft.b1 {
                out = rft.b0;
                return Ok(());
            }
            sift_pg_base::guard::copy_opt(given.as_ptr(), bits, nw);
            let mut tags = vec![0u8; (s.unit.nrow.max(1)) as usize + 64];
            heap_types(s, l, bits, tags.as_mut_ptr())?;
            out = sift_rs_eng_filter_json_types(
                opt_slice_mut(bits, (nw as u32) as usize),
                opt_slice(tags.as_ptr(), (s.unit.nrow as u32) as usize),
                &SIFT_SRC_JT_MASKS,
                types,
            );
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_f1_src_read_types(s_p: *mut SiftF1SrcC, i: c_int) {
    unsafe {
        pg_global::result(|| {
            let s = &mut *s_p;
            let nw = nwords(s.unit.nrow);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.unit_cx);
            let jtag_res = palloc_cur(s.unit.nrow.max(1) as usize, true);
            drop(_old_mcxt);
            let jtag = jtag_res?;
            s.jtag[i as usize] = jtag;
            let jl = &*s.jleaf[i as usize];
            let mut bits = vec![0u64; nw + 8];
            for (t, &mask) in SIFT_SRC_JT_MASKS.iter().enumerate() {
                sift_pg_base::guard::copy_opt(s.bits, bits.as_mut_ptr(), nw);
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
                    opt_slice(bits.as_ptr(), (nw as u32) as usize),
                    opt_slice_mut(jtag, (s.unit.nrow as u32) as usize),
                    t as u8,
                );
            }
            Ok(())
        });
    }
}
fn fill_docs_impl(s: &mut SiftF1SrcC, b: &SiftAggBatchC) -> Result<(), SiftError> {
    unsafe {
        if s.ndocs <= 0 {
            return Ok(());
        }
        let nd = s.ndocs as usize;
        let bn = b.n as usize;
        let nw = nwords(c_int::from(b.n));
        let b_tags = opt_slice(b.tag, bn);
        let mut vals = [0usize; SIFT_AGG_MAX_COLS];
        let mut nulls = [false; SIFT_AGG_MAX_COLS];
        for (r, &tag) in b_tags.iter().enumerate() {
            if !b.mask.is_null() && !src_bit(b.mask, r) {
                continue;
            }
            let found = src_fetch_via_base(
                s,
                tag,
                s.doc_att.as_ptr(),
                s.ndocs,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
            )?;
            if !found {
                return Err(SiftError::invariant(
                    "a row the aggregate scan keeps is there when its document is read",
                ));
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.batch_cx);
            let res = (|| -> Result<(), SiftError> {
                for d in 0..nd {
                    let i = s.doc_col[d] as usize;
                    if !nulls[d] {
                        let rdt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 1, u64s_0: vals[d] as u64).try_run()?;
                        opt_slice_mut(s.valid[i], nw)[r >> 6] |= 1u64 << (r & 63);
                        ptr::write_unaligned(s.data[i].cast::<usize>().add(r), rdt.u64s_1 as usize);
                    }
                }
                Ok(())
            })();
            drop(_old_mcxt);
            res?;
        }
        Ok(())
    }
}
fn exception_member(s: &mut SiftF1SrcC, i: usize, tag: u64) -> Result<*const c_void, SiftError> {
    unsafe {
        let (mut doc, mut isnull) = (0usize, false);
        let l = &*s.col_leaf[i];
        if !src_fetch_doc_impl(s, tag, l.attno, &mut doc, &mut isnull)? {
            return Err(SiftError::invariant(
                "a row the aggregate scan keeps is there when its document is read",
            ));
        }
        if isnull {
            return Ok(ptr::null());
        }
        if list_len(l.path.cast()) == 1 {
            let rm = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 2, u64s_0: doc as u64, p0: l.path).try_run()?;
            return Ok(rm.p1);
        }
        let rp =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 3, u64s_0: doc as u64, p0: l.path, p1: s.batch_cx).try_run()?
    ;
        Ok(if rp.b0 { rp.p2 } else { ptr::null() })
    }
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
    let hdr = unsafe { ptr::read_unaligned(p.cast::<u32>()) };
    (hdr >> 2) & 0x3FFF_FFFF
}
unsafe fn put_exception(
    s: &mut SiftF1SrcC,
    i: usize,
    r: usize,
    m: *const sift_abi::handles::Jsonb,
) -> Result<(), SiftError> {
    unsafe {
        let typid = exception_type(s, i);
        let mlen = varlena_size(m.cast());
        let col = &s.r#in.col[i];
        if col.r#type == SVEC_I64 as c_int && !col.jint && !col.jsonb_cast && typid == INT8OID {
            let mut out_v = 0i64;
            if crate::col::shred::exports::sift_rs_shred_held_int(m.cast(), mlen, &mut out_v) > 0 {
                ptr::write_unaligned(s.data[i].cast::<i64>().add(r), out_v);
                opt_slice_mut(s.valid[i], (r >> 6) + 1)[r >> 6] |= 1u64 << (r & 63);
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
        opt_slice_mut(s.raises[i], (r >> 6) + 1)[r >> 6] |= u64::from(raises) << (r & 63);
        s.has_raises |= raises;
        if x != JSON_EXTRACT_VALUE {
            return Ok(());
        }
        {
            if col.r#type == SVEC_F64 as c_int {
                ptr::write_unaligned(
                    s.data[i].cast::<f64>().add(r),
                    f64::from_bits(v.value as u64),
                );
            } else if col.r#type == SVEC_I64 as c_int {
                ptr::write_unaligned(
                    s.data[i].cast::<i64>().add(r),
                    sift_f1_datum_int(typid, v.value),
                );
            } else {
                let sv_ptr: *mut SiftStrViewC = s.data[i].cast();
                opt_slice_mut(sv_ptr, r + 1)[r] = SiftStrViewC::make(v.text.cast(), v.tlen);
            }
            opt_slice_mut(s.valid[i], (r >> 6) + 1)[r >> 6] |= 1u64 << (r & 63);
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f1_src_put_num_match(
    s_p: *mut SiftF1SrcC,
    i: c_int,
    r: u32,
    n: c_int,
) {
    unsafe {
        if s_p.is_null() {
            return;
        }
        let s = &mut *s_p;
        let idx = i as usize;
        let nu = n as usize;
        let ru = r as usize;
        let v = &s.read_vec[s.col_read[idx] as usize];
        let ovf = !v.ovf.is_null() && src_bit(v.ovf, ru);
        if !ovf && !v.isnull.is_null() && opt_slice(v.isnull, ru + 1)[ru] != 0 {
            return;
        }
        let ci =
            pg::inspect_node(s.r#in.col[idx].numeric_match.cast()).unwrap_or_default();
        let wanted = ci.6 as i64;
        let mut out_v = 0i64;
        let f = ptr::read_unaligned(v.data.cast::<f64>().add(ru));
        if ovf || !sift_f1_num_match(f, wanted, &mut out_v) {
            opt_slice_mut(s.unheld[idx], (nu >> 6) + 1)[nu >> 6] |= 1u64 << (nu & 63);
            s.has_unheld[idx] = true;
            return;
        }

        ptr::write_unaligned(s.data[idx].cast::<i64>().add(nu), out_v);
        opt_slice_mut(s.valid[idx], (nu >> 6) + 1)[nu >> 6] |= 1u64 << (nu & 63);
    }
}
pub unsafe extern "C" fn sift_f1_src_put_f8_int(s_p: *mut SiftF1SrcC, i: c_int, n: c_int, f: f64) {
    unsafe {
        if s_p.is_null() {
            return;
        }
        let s = &mut *s_p;
        let (idx, nu) = (i as usize, n as usize);
        ptr::write_unaligned(s.data[idx].cast::<i64>().add(nu), 0);
        if s.r#in.col[idx].jsonb_cast {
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
        } else {
            opt_slice_mut(s.unheld[idx], (nu >> 6) + 1)[nu >> 6] |= 1u64 << (nu & 63);
            s.has_unheld[idx] = true;
        }
    }
}
pub unsafe extern "C" fn sift_f1_src_raise(
    base: *mut sift_abi::handles::SiftAggSource,
    col: c_int,
    tag: u64,
) {
    unsafe {
        pg_global::result(|| {
            let s = &mut *base.cast::<SiftF1SrcC>();
            let c = col as usize;
            if !s.col_mem[c].is_null() {
                let (mut doc, mut isnull) = (0usize, false);
                if src_fetch_doc_impl(s, tag, i32::from(s.mem_att[c]), &mut doc, &mut isnull)?
                    && !isnull
                {
                    sift_rs_f1_member_raise(&*s.col_mem[c], doc, s.batch_cx)?;
                }
            } else if s.jkind[c] == SIFT_F1_JSON_VALUE {
                let m = exception_member(s, c, tag)?;
                if !m.is_null() {
                    let mlen = varlena_size(m);
                    let _rr = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 21, u32s_0: exception_type(s, c), u32s_1: mlen, p1: m.cast_mut(), p2: s.batch_cx, b0: true, b1: s.r#in.col[c].jsonb_cast).try_run()?;
                }
            }
            Err(SiftError::invariant(format!(
                "row {tag} of relation {} has a value whose cast raises",
                s.r#in.indexoid
            )))
        });
    }
}
pub unsafe extern "C" fn sift_f1_src_fill_docs(s: *mut SiftF1SrcC, b: *const SiftAggBatchC) {
    if s.is_null() || b.is_null() {
        return;
    }
    unsafe { pg_global::result(|| fill_docs_impl(&mut *s, &*b)) };
}
pub(crate) unsafe fn sift_cpg_src_fill_heap_rows(
    vs: *mut SiftF1SrcC,
    vb: *mut SiftAggBatchC,
    docs: bool,
) -> Result<(), SiftError> {
    unsafe {
        let s = &mut *vs.cast::<SiftF1SrcC>();
        let b = &mut *vb.cast::<SiftAggBatchC>();
        s.reread.fill(0);
        if docs {
            fill_docs_impl(s, b)?;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.batch_cx);
        let res1 = (|| -> Result<(), SiftError> {
            let nc = s.r#in.ncols as usize;
            let bn = b.n as usize;
            let nw = nwords(c_int::from(b.n));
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
                            ptr::write_unaligned(s.data[i].cast::<i64>().add(r), v);
                            opt_slice_mut(s.valid[i], nw)[r >> 6] |= 1u64 << (r & 63);
                        }
                    } else if s.jkind[i] != SIFT_F1_JSON_VALUE {
                        let mut d = 0usize;
                        let mut isnull = false;
                        let att = (&*s.col_leaf[i]).attno as i16;
                        let found = src_fetch_via_base(s, s.tag[r], &att, 1, &mut d, &mut isnull)?;
                        if !found || isnull {
                            return Err(SiftError::invariant(format!(
                                "row {} of relation {} has the NaN its leaf holds",
                                s.tag[r], s.r#in.indexoid
                            )));
                        }
                        if s.r#in.col[i].r#type == SVEC_F64 as c_int {
                            let fv = if (&*s.col_leaf[i]).typid == FLOAT4OID {
                                f4_datum_wide(d as u64)
                            } else {
                                f64::from_bits(d as u64)
                            };
                            ptr::write_unaligned(s.data[i].cast::<f64>().add(r), fv);
                        } else {
                            ptr::write_unaligned(s.data[i].cast::<usize>().add(r), d);
                        }
                    } else {
                        let m = exception_member(s, i, s.tag[r])?;
                        if !m.is_null() {
                            put_exception(s, i, r, m.cast())?;
                        }
                    }
                }
            }
            Ok(())
        })();
        drop(_old_mcxt);
        res1?;
        let nc = s.r#in.ncols as usize;
        let bn = b.n as usize;
        let nw = nwords(c_int::from(b.n));
        let b_tags = opt_slice(b.tag, bn);
        for i in 0..nc {
            if s.col_mem[i].is_null() {
                continue;
            }
            let poison = sift_f1_member_poison(s.col_mem[i]);
            for (r, &tag) in b_tags.iter().enumerate() {
                if !src_bit(poison, r) || (!b.mask.is_null() && !src_bit(b.mask, r)) {
                    continue;
                }
                s.reread[r >> 6] |= 1u64 << (r & 63);
                let mut doc = 0usize;
                let mut isnull = false;
                if !src_fetch_doc_impl(s, tag, i32::from(s.mem_att[i]), &mut doc, &mut isnull)? {
                    return Err(SiftError::invariant(
                        "a row the aggregate scan keeps is there when its document is read",
                    ));
                }
                let mut ok_doc = false;
                if !isnull {
                    sift_rs_f1_member_doc(
                        s.col_mem[i],
                        doc,
                        s.batch_cx,
                        s.data[i].cast(),
                        r as u32,
                        s.raises[i],
                        &mut s.has_raises,
                        &mut ok_doc,
                    )?;
                }
                let valid_sl = opt_slice_mut(s.valid[i], nw);
                if ok_doc {
                    valid_sl[r >> 6] |= 1u64 << (r & 63);
                } else {
                    valid_sl[r >> 6] &= !(1u64 << (r & 63));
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
    let _rt = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 15, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), p3: rows.cast_mut(), i32s_3: n as i32, p4: tids.as_mut_ptr()).try_run()?
    };
    Ok(tids)
}
