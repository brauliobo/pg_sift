use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootPage};
use crate::abi::src::SiftF1SrcC;
pub(crate) use crate::abi::ws::{
    JSON_EXTRACT_RAISES, JSON_EXTRACT_VALUE, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_VALUE, SIFT_SRC_DICT_ENTRY,
    SiftAggJsonValueC,
};
use crate::abi::ws::{SIFT_AGG_MAX_COLS, SiftAggBatchC};
use crate::core::store_card::SiftSrcLeafC;
use crate::engine::preagg_orch::SiftStrViewC;
use crate::engine::{SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::leaf::pg;
use crate::root::pg_callbacks::palloc_cur;
use crate::root::scan_sample_exports::{sift_rs_eng_filter_json_types, sift_rs_eng_scatter_json_tag};
use crate::store_run::member::{
    sift_f1_datum_int, sift_f1_member_poison, sift_f1_num_match, sift_f1_num_match_payload, sift_f1_put_f8_int,
    sift_rs_f1_member_doc, sift_rs_f1_member_raise,
};
use crate::store_run::{sift_f1_att_expr, sift_f1_att_heap_column};
use core::ffi::c_int;
use core::ptr;
pub(crate) use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::bits::{RowMask, mask_words};
use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
pub(crate) use sift_pg_base::abi::consts::{RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_RELATION, SIFT_SB_PAGES};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::pg_leaf;
const JT_NONE: u8 = 5;
const SIFT_SRC_JT_MASKS: [u32; 7] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];
pub(crate) const SIFT_SRC_JT_PRESENT: u32 = 0x7F & !0x20;
pub(crate) use crate::shred::CSiftLikeNeedle as SiftLikeNeedleC;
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
pub(crate) fn src_bit(bits: &[u64], r: usize) -> bool {
    ((bits[r >> 6] >> (r & 63)) & 1) != 0
}
#[inline]
fn f4_datum_wide(d: u64) -> f64 {
    f64::from(f32::from_bits(d as u32))
}
fn src_fetch_row_impl(s: &mut SiftF1SrcC<'_>, tag: u64) -> Result<bool, SiftError> {
    unsafe {
        let blk = (tag >> 16) as u32;
        let off = (tag & 0xFFFF) as u32;
        if s.index_fetch().is_some() {
            let r = pg_leaf!(RootPage; i32s_0: 9, p0: s.index_fetch().as_ptr(), p1: s.snap().as_ptr(), p2: s.fslot().as_ptr(), u32s_0: blk, u32s_1: off)
                .try_run()?;
            Ok(r.b0)
        } else {
            let r =
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 7, p0: s.rels.heap, p1: s.snap().as_ptr(), p2: s.fslot().as_ptr(), u32s_0: blk, u32s_1: off).try_run()?
        ;
            Ok(r.b0)
        }
    }
}
pub unsafe extern "C" fn sift_f1_src_fetch_row(s: *mut SiftF1SrcC<'_>, tag: u64) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            out = src_fetch_row_impl(&mut *s, tag)?;
            Ok(())
        });
    }
    out
}
pub(super) enum Document {
    Missing,
    Null,
    Value(usize),
}
unsafe fn fetch_columns<const N: usize>(
    s: &mut SiftF1SrcC<'_>,
    tag: u64,
    atts: &[i16],
    vals: &mut [usize; N],
    nulls: &mut [bool; N],
) -> Result<bool, SiftError> {
    if atts.len() > N {
        return Err(SiftError::invariant("too many document columns"));
    }
    let r = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: ptr::addr_of_mut!(s.base), u64s_0: tag,
            p1: atts.as_ptr().cast_mut(), i32s_3: atts.len() as c_int, p2: vals.as_mut_ptr(), p3: nulls.as_mut_ptr())
        .try_run()?
    };
    Ok(r.b3)
}
unsafe fn heap_column(s: &mut SiftF1SrcC<'_>, tag: u64, att: i16) -> Result<Document, SiftError> {
    let (mut vals, mut nulls) = ([0], [false]);
    Ok(if !unsafe { fetch_columns(s, tag, &[att], &mut vals, &mut nulls)? } {
        Document::Missing
    } else if nulls[0] {
        Document::Null
    } else {
        Document::Value(vals[0])
    })
}
pub(super) unsafe fn fetch_doc(s: &mut SiftF1SrcC<'_>, tag: u64, att: c_int) -> Result<Document, SiftError> {
    let heapatt = sift_f1_att_heap_column(s.layout(), att);
    if heapatt != 0 {
        return unsafe { heap_column(s, tag, heapatt) };
    }
    if !src_fetch_row_impl(s, tag)? {
        return Ok(Document::Missing);
    }
    if s.doc_estate().is_none() {
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(s.memory().as_ptr()) };
        let res = (|| -> Result<(), SiftError> {
            let re = unsafe { pg::create_executor_state(s.fslot().as_ptr().cast()) }?;
            s.set_doc_estate(unsafe { PgRef::from_raw(re.0.cast()) });
            s.allocate_doc_exprs()?;
            Ok(())
        })();
        drop(_old_mcxt);
        res?;
    }
    let idx = (att - 1) as usize;
    if s.doc_exprs()?[idx].is_none() {
        let res_es = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate().as_ptr()).try_run()?
        };
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(res_es.p1.cast()) };
        let expr = sift_f1_att_expr(s.layout(), att).map_or(ptr::null_mut(), |e| e.as_ptr());
        let mut rpe = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 3, p0: expr, p1: s.doc_estate().as_ptr());
        let r = unsafe { rpe.try_call() };
        drop(_old_mcxt);
        r?;
        s.doc_exprs()?[idx] = core::ptr::NonNull::new(rpe.p2.cast());
    }
    let res_es =
        unsafe { pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: s.doc_estate().as_ptr()).try_run()? };
    let ec = res_es.p3;

    let _ = unsafe { pg::reset_expr_context(ec.cast()) };

    let rev = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 4, p0: s.doc_exprs()?[idx].map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr), p1: ec, p2: s.fslot().as_ptr()).try_run()?
    };
    Ok(if rev.b0 { Document::Null } else { Document::Value(rev.u64s_0 as usize) })
}
unsafe fn doc_type(doc: usize, leaf: &SiftSrcLeafC) -> Result<u8, SiftError> {
    let r = unsafe { pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 0, u64s_0: doc as u64, p0: leaf.path).try_run()? };
    Ok(r.i32s_2 as u8)
}
unsafe fn fetch_types(
    s: &mut SiftF1SrcC<'_>,
    l: &SiftSrcLeafC,
    rows: &[u32],
    bits: &mut [u64],
    tags: &mut [u8],
) -> Result<(), SiftError> {
    unsafe {
        if rows.is_empty() {
            return Ok(());
        }
        for (&row, tag) in rows.iter().zip(row_tags(s, rows)?) {
            let r = row as usize;
            match fetch_doc(s, tag, l.attno)? {
                Document::Missing => bits[r >> 6] &= !(1u64 << (r & 63)),
                Document::Null => tags[r] = JT_NONE,
                Document::Value(doc) => tags[r] = doc_type(doc, l)?,
            }
        }
        Ok(())
    }
}
unsafe fn heap_types(
    s: &mut SiftF1SrcC<'_>,
    l: &SiftSrcLeafC,
    bits: &mut [u64],
    tags: &mut [u8],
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
pub unsafe fn sift_f1_src_filter_types(
    s: &mut SiftF1SrcC<'_>,
    l: &SiftSrcLeafC,
    types: u32,
    bits: &mut RowMask<'_>,
) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            let given = bits.to_vec();
            let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr(), p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, u32s_0: types, p3: bits.as_mut_ptr()).try_run()?;
            if rft.b1 {
                out = rft.b0;
                return Ok(());
            }
            bits.copy_from_slice(&given);
            let mut tags = vec![0; s.unit.nrow as usize];
            heap_types(s, l, bits, &mut tags)?;
            out = sift_rs_eng_filter_json_types(bits, &tags, &SIFT_SRC_JT_MASKS, types);
            Ok(())
        });
    }
    out
}
pub unsafe fn sift_f1_src_read_types(s: &mut SiftF1SrcC<'_>, i: c_int) {
    unsafe {
        pg_global::result(|| {
            let nw = nwords(s.unit.nrow);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.unit_cx().as_ptr());
            let jtag_res = palloc_cur(s.unit.nrow.max(1) as usize, true);
            drop(_old_mcxt);
            let jtag = jtag_res?;
            s.set_jtag(
                i as usize,
                core::ptr::NonNull::new(jtag).ok_or_else(|| SiftError::invariant("missing JSON tag allocation"))?,
            );
            let tags = opt_slice_mut(jtag, s.unit.nrow as usize);
            let jl = s.json_leaf(i as usize)?;
            let mut bits = vec![0u64; mask_words(s.unit.nrow as usize)];
            for (t, &mask) in SIFT_SRC_JT_MASKS.iter().enumerate() {
                bits[..nw].copy_from_slice(opt_slice(
                    s.unit_bits().map_or(core::ptr::null(), |p| p.as_ptr().cast_const()),
                    nw,
                ));
                let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr(), p2: ptr::addr_of_mut!(s.unit), i32s_3: jl.id, u32s_0: mask, p3: bits.as_mut_ptr()).try_run()?;
                if !rft.b0 && rft.b1 {
                    continue;
                }
                if !rft.b1 {
                    return heap_types(
                        s,
                        jl,
                        opt_slice_mut(s.unit_bits().map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr), nw),
                        tags,
                    );
                }
                sift_rs_eng_scatter_json_tag(&bits[..nw], tags, t as u8);
            }
            Ok(())
        });
    }
}
fn fill_docs_impl(s: &mut SiftF1SrcC<'_>, b: &SiftAggBatchC) -> Result<(), SiftError> {
    unsafe {
        if s.ndocs <= 0 {
            return Ok(());
        }
        let nd = s.ndocs as usize;
        let bn = b.n as usize;
        let nw = nwords(c_int::from(b.n));
        let atts = s.doc_att;
        let mut vals = [0usize; SIFT_AGG_MAX_COLS];
        let mut nulls = [false; SIFT_AGG_MAX_COLS];
        for r in 0..bn {
            let tag = opt_slice(b.tag, bn)[r];
            if !b.mask.is_null() && !src_bit(opt_slice(b.mask, nw), r) {
                continue;
            }
            let found = fetch_columns(s, tag, &atts[..nd], &mut vals, &mut nulls)?;
            if !found {
                return Err(SiftError::invariant("a row the aggregate scan keeps is there when its document is read"));
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.batch_cx().as_ptr());
            let res = (|| -> Result<(), SiftError> {
                for d in 0..nd {
                    let i = s.doc_col[d] as usize;
                    if !nulls[d] {
                        let rdt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 1, u64s_0: vals[d] as u64)
                            .try_run()?;
                        s.set_valid(i, r, true)?;
                        ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<usize>().add(r), rdt.u64s_1 as usize);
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
fn exception_member<'a>(s: &'a mut SiftF1SrcC<'_>, i: usize, tag: u64) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        let l = s.column_leaf(i).ok_or_else(|| SiftError::invariant("missing document leaf"))?;
        let doc = match fetch_doc(s, tag, l.attno)? {
            Document::Missing => {
                return Err(SiftError::invariant("a row the aggregate scan keeps is there when its document is read"));
            }
            Document::Null => return Ok(None),
            Document::Value(doc) => doc,
        };
        let member = if crate::pg::list_len(l.path.cast()) == 1 {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 2, u64s_0: doc as u64, p0: l.path).try_run()?.p1
        } else {
            let rp =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 3, u64s_0: doc as u64, p0: l.path, p1: s.batch_cx().as_ptr())
                    .try_run()?;
            if !rp.b0 {
                return Ok(None);
            }
            rp.p2
        };
        if member.is_null() {
            return Ok(None);
        }
        let len = ptr::read_unaligned(member.cast::<u32>()) >> 2;
        Ok(Some(opt_slice(member.cast(), len as usize)))
    }
}
#[inline]
fn exception_type(s: &SiftF1SrcC<'_>, i: usize) -> u32 {
    if s.r#in.col[i].r#type == SVEC_STRVIEW as c_int { TEXTOID } else { s.r#in.col[i].typid }
}
unsafe fn put_exception(s: &mut SiftF1SrcC<'_>, i: usize, r: usize) -> Result<(), SiftError> {
    unsafe {
        let typid = exception_type(s, i);
        let col = &s.r#in.col[i];
        let (kind, jint, cast, cx) = (col.r#type, col.jint, col.jsonb_cast, s.batch_cx().as_ptr());
        let Some(member) = exception_member(s, i, s.tag[r])? else { return Ok(()) };
        if kind == SVEC_I64 as c_int && !jint && !cast && typid == INT8OID {
            if let Some(held) = crate::col::shred::exports::kept_jsonb_int(Some(member))? {
                ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<i64>().add(r), held);
                s.set_valid(i, r, true)?;
            }
            return Ok(());
        }
        let mut v = SiftAggJsonValueC { text: ptr::null(), tlen: 0, value: 0 };
        let rr = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 21, u32s_0: typid, u32s_1: member.len() as u32, p1: member.as_ptr().cast_mut(), p2: cx, p3: ptr::from_mut(&mut v), b0: false, b1: cast).try_run()?;
        let x = rr.i32s_3;
        let raises = x == JSON_EXTRACT_RAISES as c_int;
        if raises {
            s.mark_raises(i, r)?;
        }
        if x != JSON_EXTRACT_VALUE {
            return Ok(());
        }
        {
            if kind == SVEC_F64 as c_int {
                ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<f64>().add(r), f64::from_bits(v.value as u64));
            } else if kind == SVEC_I64 as c_int {
                ptr::write_unaligned(
                    s.column_data(i)?.as_ptr().cast::<i64>().add(r),
                    sift_f1_datum_int(typid, v.value),
                );
            } else {
                let sv_ptr: *mut SiftStrViewC = s.column_data(i)?.as_ptr().cast();
                opt_slice_mut(sv_ptr, r + 1)[r] =
                    SiftStrViewC::make(crate::guard::opt_slice(v.text.cast(), v.tlen as usize));
            }
            s.set_valid(i, r, true)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_f1_src_put_num_match(s: &mut SiftF1SrcC<'_>, i: c_int, r: u32, n: c_int) -> Result<(), SiftError> {
    unsafe {
        let idx = i as usize;
        let nu = n as usize;
        let ru = r as usize;
        let v = &s.read_vec[s.col_read[idx] as usize];
        let ovf = !v.ovf.is_null() && src_bit(opt_slice(v.ovf, (ru >> 6) + 1), ru);
        if !ovf && !v.isnull.is_null() && opt_slice(v.isnull, ru + 1)[ru] != 0 {
            return Ok(());
        }
        let ci = pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(s.r#in.col[idx].numeric_match.cast()))
            .unwrap_or_default();
        let wanted = ci.6 as i64;
        let f = ptr::read_unaligned(v.data.cast::<f64>().add(ru));
        let (out_v, exact) = sift_f1_num_match(f, wanted);
        if ovf || !exact {
            s.mark_unheld(idx, nu)?;
            return Ok(());
        }

        ptr::write_unaligned(s.column_data(idx)?.as_ptr().cast::<i64>().add(nu), out_v);
        s.set_valid(idx, nu, true)?;
    }
    Ok(())
}
pub unsafe fn sift_f1_src_put_f8_int(s: &mut SiftF1SrcC<'_>, i: c_int, n: c_int, f: f64) -> Result<(), SiftError> {
    unsafe {
        let (idx, nu) = (i as usize, n as usize);
        ptr::write_unaligned(s.column_data(idx)?.as_ptr().cast::<i64>().add(nu), 0);
        if s.r#in.col[idx].jsonb_cast {
            sift_f1_put_f8_int(s, idx, nu, f, None)?;
        } else {
            s.mark_unheld(idx, nu)?;
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_f1_src_raise(base: *mut sift_abi::handles::SiftAggSource, col: c_int, tag: u64) {
    unsafe {
        pg_global::result(|| {
            let s = &mut *base.cast::<SiftF1SrcC<'_>>();
            let c = col as usize;
            if let Some(member) = s.member(c) {
                if let Document::Value(doc) = fetch_doc(s, tag, i32::from(s.mem_att[c]))? {
                    sift_rs_f1_member_raise(member.as_ref(), doc, McxtRef::from_raw(s.batch_cx().as_ptr()))?;
                }
            } else if s.jkind[c] == SIFT_F1_JSON_VALUE {
                let (typid, cx, cast) = (exception_type(s, c), s.batch_cx().as_ptr(), s.r#in.col[c].jsonb_cast);
                if let Some(m) = exception_member(s, c, tag)? {
                    let _rr = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 21, u32s_0: typid, u32s_1: m.len() as u32, p1: m.as_ptr().cast_mut(), p2: cx, b0: true, b1: cast).try_run()?;
                }
            }
            Err(SiftError::invariant(format!(
                "row {tag} of relation {} has a value whose cast raises",
                s.r#in.indexoid
            )))
        });
    }
}
pub unsafe fn sift_f1_src_fill_docs(s: Option<&mut SiftF1SrcC<'_>>, b: Option<&SiftAggBatchC>) {
    if let (Some(s), Some(b)) = (s, b) {
        unsafe { pg_global::result(|| fill_docs_impl(s, b)) };
    }
}
pub(crate) unsafe fn sift_cpg_src_fill_heap_rows(
    s: &mut SiftF1SrcC<'_>,
    b: &mut SiftAggBatchC,
    docs: bool,
) -> Result<(), SiftError> {
    unsafe {
        s.reread.fill(0);
        if docs {
            fill_docs_impl(s, b)?;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.batch_cx().as_ptr());
        let res1 = (|| -> Result<(), SiftError> {
            let nc = s.r#in.ncols as usize;
            let bn = b.n as usize;
            let nw = nwords(c_int::from(b.n));
            for i in 0..nc {
                if !s.has_unheld[i] {
                    continue;
                }
                for r in 0..bn {
                    if !s.is_unheld(i, r)? || (!b.mask.is_null() && !src_bit(opt_slice(b.mask, nw), r)) {
                        continue;
                    }
                    s.reread[r >> 6] |= 1u64 << (r & 63);
                    if s.jkind[i] == SIFT_F1_JSON_NUM_MATCH {
                        let wanted = s.r#in.col[i].numeric_match;
                        if let Some(m) = exception_member(s, i, s.tag[r])? {
                            let v =
                                sift_f1_num_match_payload(sift_pg_base::sys::pg_const_value(wanted.cast()) as i64, m)?;
                            ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<i64>().add(r), v);
                            s.set_valid(i, r, true)?;
                        }
                    } else if s.jkind[i] != SIFT_F1_JSON_VALUE {
                        let att =
                            s.column_leaf(i).ok_or_else(|| SiftError::invariant("missing document leaf"))?.attno as i16;
                        let Document::Value(d) = heap_column(s, s.tag[r], att)? else {
                            return Err(SiftError::invariant(format!(
                                "row {} of relation {} has the NaN its leaf holds",
                                s.tag[r], s.r#in.indexoid
                            )));
                        };
                        if s.r#in.col[i].r#type == SVEC_F64 as c_int {
                            let fv =
                                if s.column_leaf(i).ok_or_else(|| SiftError::invariant("missing document leaf"))?.typid
                                    == FLOAT4OID
                                {
                                    f4_datum_wide(d as u64)
                                } else {
                                    f64::from_bits(d as u64)
                                };
                            ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<f64>().add(r), fv);
                        } else {
                            ptr::write_unaligned(s.column_data(i)?.as_ptr().cast::<usize>().add(r), d);
                        }
                    } else {
                        put_exception(s, i, r)?;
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
        for i in 0..nc {
            let Some(member) = s.member(i) else { continue };
            let poison = sift_f1_member_poison(member.as_ref());
            for r in 0..bn {
                let tag = opt_slice(b.tag, bn)[r];
                if !src_bit(poison, r) || (!b.mask.is_null() && !src_bit(opt_slice(b.mask, nw), r)) {
                    continue;
                }
                s.reread[r >> 6] |= 1u64 << (r & 63);
                let value = fetch_doc(s, tag, i32::from(s.mem_att[i]))?;
                if matches!(value, Document::Missing) {
                    return Err(SiftError::invariant(
                        "a row the aggregate scan keeps is there when its document is read",
                    ));
                }
                let mut ok_doc = false;
                if let Document::Value(doc) = value {
                    ok_doc = sift_rs_f1_member_doc(s, i, doc, r)?;
                }
                s.set_valid(i, r, ok_doc)?;
            }
        }
        b.pad_40 = if s.has_raises { s.raised_columns().as_ptr() as usize as u64 } else { 0 };
        for w in 0..nwords(c_int::from(b.n)) {
            s.rows_reread += u64::from(s.reread[w].count_ones());
        }
        Ok(())
    }
}
pub(super) unsafe fn row_tags(
    s: &mut SiftF1SrcC<'_>,
    rows: &[u32],
) -> Result<impl Iterator<Item = u64> + use<>, SiftError> {
    if rows.len() > SIFT_VEC_LEN {
        return Err(SiftError::invariant("row selection exceeds one vector"));
    }
    let mut tids = [CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 }; SIFT_VEC_LEN];
    let _rt = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 15, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr(), p2: ptr::addr_of_mut!(s.unit), p3: rows.as_ptr().cast_mut(), i32s_3: rows.len() as i32, p4: tids.as_mut_ptr()).try_run()?
    };
    Ok(tids
        .into_iter()
        .take(rows.len())
        .map(|t| (u64::from(t.bi_hi) << 32) | (u64::from(t.bi_lo) << 16) | u64::from(t.ip_posid)))
}
