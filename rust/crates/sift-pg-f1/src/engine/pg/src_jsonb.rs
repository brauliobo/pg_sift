use crate::abi::pg_req::{ParallelBuild, ParallelJson, ParallelPlanner};
use crate::abi::src::{SIFT_F1_MAX_TEXT_TESTS, SiftF1SrcC, SiftF1TextTestC};
use crate::abi::ws::{SiftAggBatchC, SiftF1ScanC, SiftF1TypeTestC, SiftSrcVecC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::cube_abi::with_f1_rel;
use crate::engine::misc_orch::{codes_from_bits, keep_codes, keep_tags, undecided_rows};
pub(crate) use crate::engine::pg::src_docs::sift_cpg_src_fill_heap_rows;
use crate::engine::pg::src_docs::{
    BOOLOID, Document, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, RELKIND_INDEX, RELKIND_MATVIEW,
    RELKIND_RELATION, SIFT_SB_PAGES, SIFT_SRC_DICT_ENTRY, SIFT_SRC_JT_PRESENT, SIFT_VEC_LEN, SiftTextQualC, TEXTOID,
    fetch_doc, nwords, sift_f1_src_fetch_row, src_bit,
};
use crate::engine::{
    F1_LIKE_PREFIX, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL, SVEC_STRVIEW,
};
use crate::host::sift_agg_bq_text;
use crate::leaf::pg;
use crate::root::pg_callbacks::palloc_cur;
use crate::root::scan_sample_exports::sift_rs_eng_init_batch_mask;
use crate::shred::sift_like_dict;
use crate::store_run::member::sift_rs_f1_member_value_leaf;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::bits::{RowMask, mask_words};
use sift_abi::handles::SiftAggBq;
use sift_abi::handles::SiftFilter;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
/// Whether the row of `tag` is in the range of addresses that a scan asks for.
unsafe fn in_tid_range(s: &mut SiftF1SrcC<'_>, tag: u64) -> bool {
    unsafe {
        let blk = tag >> 16;
        if blk < (s.tid_lo >> 16) || blk > (s.tid_hi >> 16) {
            return false;
        }
        if (blk > (s.tid_lo >> 16) && blk < (s.tid_hi >> 16)) || s.index_fetch().is_none() {
            return tag >= s.tid_lo && tag < s.tid_hi;
        }
        if !sift_f1_src_fetch_row(s, tag) {
            return false;
        }
        let mut rs = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: s.fslot().as_ptr(), b4: true);
        let _ = rs.try_call();
        let key = (u64::from(rs.u32s_0) << 16) | u64::from(rs.u32s_1);
        key >= s.tid_lo && key < s.tid_hi
    }
}
pub unsafe extern "C" fn sift_f1_src_tid_pages(s_p: *mut SiftF1SrcC<'_>) -> *const SiftFilter {
    let mut out = ptr::null();
    unsafe {
        pg_global::result(|| {
            let s = &mut *s_p;
            let rn = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 20, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr())
                .try_run()?;
            let nblocks = u64::from(rn.u32s_0) * SIFT_SB_PAGES as u64;
            let (lo, hi) = if s.tid_lo < s.tid_hi && nblocks > 0 {
                (s.tid_lo >> 16, (s.tid_hi >> 16).min(nblocks - 1))
            } else {
                (1, 0)
            };
            let rf = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 2, p0: s.memory().as_ptr(), u64s_0: lo, u64s_1: hi)
                .try_run()?;
            out = rf.p1;
            Ok(())
        });
    }
    out.cast()
}
pub unsafe fn sift_f1_src_tid_narrow(s: &mut SiftF1SrcC<'_>, b: &mut SiftAggBatchC) -> bool {
    unsafe {
        if b.mask != s.mask.as_ptr() {
            let words = (b.n as usize).div_ceil(64);
            let prev = (!b.mask.is_null()).then(|| sift_pg_base::guard::opt_slice(b.mask, words));
            sift_rs_eng_init_batch_mask(&mut s.mask, c_int::from(b.n), prev);
        }
        b.mask = s.mask.as_ptr();
        let n = usize::from(b.n);
        let mut mask = s.mask;
        let left = keep_tags(&mut mask[..n.div_ceil(64)], opt_slice(b.tag, n), |tag| in_tid_range(s, tag));
        s.mask = mask;
        left
    }
}
/// Lets the rows through whose document has `key`.
unsafe fn test_documents(
    s: &mut SiftF1SrcC<'_>,
    attno: c_int,
    key: u64,
    rows: &[u32],
    passed: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let tags = crate::engine::pg::src_docs::row_tags(s, rows)?;
        for (&row, tag) in rows.iter().zip(tags) {
            if let Document::Value(doc) = fetch_doc(s, tag, attno)? {
                let re = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 0, u64s_0: doc as u64, u64s_1: key)
                    .try_run()?;
                passed[row as usize >> 6] |= u64::from(re.b0) << (row & 63);
            }
        }
        Ok(())
    }
}
unsafe fn src_filter_key_impl(
    s: &mut SiftF1SrcC<'_>,
    t: &SiftF1TypeTestC,
    bits: &mut RowMask<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let l = &*s.layout().leaf.add(t.leaf as usize);
        let nw = nwords(s.unit.nrow);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.unit_cx().as_ptr());
        let res = (|| -> Result<bool, SiftError> {
            let given = bits[..nw].to_vec();
            let k0 = crate::pg::list_nth::<sift_abi::PgNode>(l.path.cast(), 0).unwrap_or(core::ptr::null_mut());
            let sval = *(k0.cast::<*const c_char>().add(1));
            let slen = sift_pg_base::cstr::cstr_bytes(sval).len() as u32;
            let rk = pg::f4_datum(0, false, 0.0, true, sval.cast(), slen, false, 0)?;
            let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr(), p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, u32s_0: t.types, p3: bits.as_mut_ptr()).try_run()?;
            let known = rft.b1;
            let mut v = SiftSrcVecC::default();
            if !known {
                bits[..nw].fill(0);
            } else if !t.rootless {
                let _rrd = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 17, p0: ptr::from_ref(s.reader()).cast_mut(), p1: s.source().as_ptr(), p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, p3: ptr::from_mut(&mut v)).try_run()?;
            }
            let (nrow, passed) = (s.unit.nrow as usize, &mut bits[..nw]);
            let overflow = opt_slice(v.ovf, nrow.div_ceil(64));
            for rows in undecided_rows(nrow, &given, passed, overflow, known, t.rootless).chunks(SIFT_VEC_LEN) {
                test_documents(s, l.attno, rk, rows, passed)?;
            }
            Ok(passed.iter().any(|&word| word != 0))
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_f1_src_filter_key(s: &mut SiftF1SrcC<'_>, t: &SiftF1TypeTestC, bits: &mut RowMask<'_>) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            out = src_filter_key_impl(s, t, bits)?;
            Ok(())
        });
    }
    out
}
pub unsafe fn sift_f1_src_read_presence(s: &mut SiftF1SrcC<'_>, i: c_int) {
    unsafe {
        pg_global::result(|| {
            let idx = i as usize;
            let nw = nwords(s.unit.nrow);
            let t = SiftF1TypeTestC {
                leaf: ptr::from_ref(s.json_leaf(idx)?).offset_from(s.layout().leaf) as c_int,
                types: SIFT_SRC_JT_PRESENT,
                key: true,
                rootless: s.jrootless[idx],
            };
            let rows = s.unit.nrow as usize;
            let mut has = vec![0u64; mask_words(rows)];
            has[..nw]
                .copy_from_slice(opt_slice(s.unit_bits().map_or(core::ptr::null(), |p| p.as_ptr().cast_const()), nw));
            let mut mask = RowMask::new(&mut has, rows).ok_or_else(|| SiftError::invariant("short row mask"))?;
            let _ = src_filter_key_impl(s, &t, &mut mask)?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.unit_cx().as_ptr());
            let jt = palloc_cur(s.unit.nrow.max(1) as usize, false);
            drop(_old_mcxt);
            let jt = jt?;
            s.set_jtag(
                idx,
                core::ptr::NonNull::new(jt).ok_or_else(|| SiftError::invariant("missing JSON tag allocation"))?,
            );
            for r in 0..s.unit.nrow as usize {
                *jt.add(r) = u8::from(src_bit(&has, r));
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_f1_src_bind_tests(s_p: *mut SiftF1SrcC<'_>, scan_p: *const SiftF1ScanC) {
    unsafe {
        pg_global::result(|| {
            let s = &mut *s_p;
            let scan = &*scan_p;
            let nt = scan.ntypes as usize;
            s.types[..nt].copy_from_slice(&scan.types[..nt]);
            s.ntypes = scan.ntypes;
            for t in 0..nt {
                if s.types[t].key {
                    let mut st: SiftSrcStatsC = sift_pg_base::zero::FromZeros::new_zeroed();
                    let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: s.rels.rel, p3: ptr::from_mut(&mut st), b0: s.r#in.is_table).try_run()?;
                    s.types[t].rootless = st.rootless[s.types[t].leaf as usize] > 0.0;
                }
            }
            let (mut i, mut attno) = (0, 0i16);
            while (s.ntexts as usize) < SIFT_F1_MAX_TEXT_TESTS {
                let Some(q) = sift_agg_bq_text(scan.texts.cast::<SiftAggBq>().as_ref(), &mut i, &mut attno) else {
                    break;
                };
                for c in 0..s.r#in.ncols as usize {
                    let Some(lr) = s.column_leaf(c) else { continue };
                    if s.r#in.col[c].attno == attno
                        && s.r#in.col[c].r#type == SVEC_STRVIEW as c_int
                        && s.r#in.col[c].path.is_null()
                    {
                        if lr.vtype == SCV_CODE && lr.parent < 0 && lr.path.is_null() && !lr.wide && !lr.lossy {
                            let ti = s.ntexts as usize;
                            s.texts[ti] = SiftF1TextTestC { leaf: lr.id, q, dict: ptr::null(), pass: ptr::null_mut() };
                            s.ntexts += 1;
                            break;
                        }
                    }
                }
            }
            Ok(())
        });
    }
}
#[inline]
fn text_op(q: &SiftTextQualC) -> c_int {
    (if !q.like || q.shape == SIFT_LIKE_EQUAL {
        SIFT_COL_CMP_EQ
    } else if q.shape == SIFT_LIKE_CONTAINS {
        SIFT_COL_CMP_CONTAINS
    } else if q.shape == F1_LIKE_PREFIX {
        SIFT_COL_CMP_PREFIX
    } else {
        SIFT_COL_CMP_SUFFIX
    }) as c_int
}
pub unsafe fn sift_f1_src_text_pass(s: &mut SiftF1SrcC<'_>) -> bool {
    let mut out = true;
    unsafe {
        pg_global::result(|| {
            for ti in 0..s.ntexts as usize {
                let t_leaf = s.texts[ti].leaf;
                let q = &*s.texts[ti].q.cast::<SiftTextQualC>();
                let op = text_op(q);
                let unit = ptr::addr_of_mut!(s.unit);
                let (reader, src) = (ptr::from_ref(s.reader()).cast_mut(), s.source().as_ptr());
                let leaf_request = |action| pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: action, p0: reader, p1: src, p2: unit, i32s_3: t_leaf);
                let text_request = |action| ParallelPlanner {
                    i32s_4: op,
                    p3: q.bytes.cast::<core::ffi::c_void>().cast_mut(),
                    u32s_0: q.len,
                    ..leaf_request(action)
                };
                let mut rft = ParallelPlanner {
                    b1: q.negate,
                    p4: s.unit_bits().map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr).cast(),
                    ..text_request(18)
                };
                rft.try_call()?;
                if rft.b0 {
                    if !rft.b2 {
                        out = false;
                        return Ok(());
                    }
                    continue;
                }
                let mut v = SiftSrcVecC::default();
                let mut rrd = ParallelPlanner { p3: ptr::from_mut(&mut v).cast(), ..leaf_request(17) };
                rrd.try_call()?;
                if v.dict.is_null() {
                    continue;
                }
                let d = &*v.dict;
                if s.texts[ti].dict != d.id {
                    if !s.texts[ti].pass.is_null() {
                        crate::pg::externs::pfree(s.texts[ti].pass.cast());
                        s.texts[ti].pass = ptr::null_mut();
                    }
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.memory().as_ptr());
                    let ps = palloc_cur(d.n.max(1) as usize * size_of::<bool>(), false);
                    drop(_old_mcxt);
                    let pass = ps?.cast::<bool>();
                    s.texts[ti].pass = pass;
                    s.texts[ti].dict = d.id;
                    let mut lut = vec![0u64; ((d.n.max(1) as usize) + 63) / 64 + 8];
                    let mut rdm = ParallelPlanner { p4: lut.as_mut_ptr().cast(), ..text_request(19) };
                    rdm.try_call()?;
                    if rdm.b0 {
                        codes_from_bits(&lut, q.negate, opt_slice_mut(pass, d.n as usize));
                    } else if q.like && q.shape == SIFT_LIKE_CONTAINS && !d.off.is_null() && !d.bytes.is_null() {
                        sift_like_dict(
                            ptr::addr_of!(q.needle).cast(),
                            d.n,
                            d.off,
                            d.bytes.cast(),
                            lut.as_mut_ptr(),
                            ptr::null_mut(),
                        );
                        codes_from_bits(&lut, q.negate, opt_slice_mut(pass, d.n as usize));
                    } else {
                        let mut buf = [0u8; SIFT_SRC_DICT_ENTRY];
                        for c in 0..d.n {
                            let rs = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: v.dict.cast_mut(), u32s_0: c, p1: buf.as_mut_ptr()).try_run()?;
                            *pass.add(c as usize) =
                                sift_pg_agg_exec::host::sift_text_qual_holds(s.texts[ti].q, rs.p2.cast(), rs.u32s_1);
                        }
                    }
                }
                let n = s.unit.nrow as usize;
                let (rows, overflow) = (
                    opt_slice_mut(
                        s.unit_bits().map_or(core::ptr::null_mut(), core::ptr::NonNull::as_ptr),
                        n.div_ceil(64),
                    ),
                    opt_slice(v.ovf, n.div_ceil(64)),
                );
                let pass = opt_slice(s.texts[ti].pass, d.n as usize);
                let codes: *const u32 = v.data.cast();
                if !keep_codes(rows, overflow, opt_slice(v.isnull, n), opt_slice(codes, n), pass) {
                    out = false;
                    return Ok(());
                }
            }
            Ok(())
        });
    }
    out
}
/* ---- `f1_jsonb_ops` vtable callbacks ---- */
#[inline]
fn typed_leaf(t: u32) -> bool {
    matches!(t, BOOLOID | INT2OID | INT4OID | INT8OID | FLOAT4OID | FLOAT8OID | NUMERICOID | TEXTOID)
}
unsafe fn jsonb_key_leaf_impl(
    relid: u32,
    is_table: bool,
    att: c_int,
    path: PgListRef<'_, Node>,
) -> Result<c_int, SiftError> {
    unsafe {
        if !is_table {
            let rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: relid).try_run()?;
            if rk.u32s_1 != RELKIND_INDEX {
                return Ok(-1);
            }
        }
        with_f1_rel(relid, is_table, |rel| -> Result<c_int, SiftError> {
            let rlay =
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.as_ptr(), b0: is_table).try_run()?;
            let lay = &*rlay.p3.cast::<SiftSrcLayoutC>();
            if path.len() != 1 {
                return Ok(-1);
            }
            for (i, l) in sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves.max(0) as usize).iter().enumerate() {
                if l.attno == att
                    && l.parent < 0
                    && l.kind == SCL_SCALAR
                    && !l.lossy
                    && l.name[0] != b'#' as c_char
                    && typed_leaf(l.typid)
                {
                    let req = sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_base::pg::server::equal(l.path.cast(), path.as_ptr().cast())
                    })?;
                    if req {
                        return Ok(i as c_int);
                    }
                }
            }
            Ok(-1)
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_jb_key_leaf(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const sift_abi::PgList,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_global::result(|| {
            out = jsonb_key_leaf_impl(relid, is_t, att, PgListRef::from_raw(path.cast()))?;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_jb_member_leaf(relid: u32, att: c_int, path: *const sift_abi::PgList) -> c_int {
    let mut out = -1;
    unsafe {
        pg_global::result(|| {
            let mut rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: relid);
            rk.try_call()?;
            let is_t = rk.u32s_1 == RELKIND_RELATION || rk.u32s_1 == RELKIND_MATVIEW;
            if !is_t && rk.u32s_1 != RELKIND_INDEX {
                return Ok(());
            }
            let leaf_res = with_f1_rel(relid, is_t, |rel| -> Result<c_int, SiftError> {
                let rlay =
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.as_ptr(), b0: is_t).try_run()?;
                sift_rs_f1_member_value_leaf(
                    &*rlay.p3.cast(),
                    att,
                    sift_pg_base::pg::borrow::PgListRef::from_raw(path.cast()),
                )
            });
            let leaf = leaf_res?;
            out =
                if leaf >= 0 { leaf } else { jsonb_key_leaf_impl(relid, is_t, att, PgListRef::from_raw(path.cast()))? };
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_jb_path_declared(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const sift_abi::PgList,
) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            let res = with_f1_rel(relid, is_t, |rel| -> Result<bool, SiftError> {
                let rlay =
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.as_ptr(), b0: is_t).try_run()?;
                let lay = &*rlay.p3.cast::<SiftSrcLayoutC>();
                let plen = crate::pg::list_len(path.cast()) as i32;
                for l in sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves.max(0) as usize) {
                    if l.attno != att || l.parent >= 0 {
                        continue;
                    }
                    if l.kind == SCL_OBJECT {
                        let llen = crate::pg::list_len(l.path.cast()) as i32;
                        if plen == llen + 1 {
                            let mut ok_eq = true;
                            for (a, b) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(path.cast())
                                .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(l.path.cast()))
                            {
                                if !sift_pg_base::pg::pg_try_call(|| {
                                    sift_pg_base::pg::server::equal(a.cast(), b.cast())
                                })? {
                                    ok_eq = false;
                                    break;
                                }
                            }
                            if ok_eq {
                                return Ok(true);
                            }
                        }
                    } else {
                        let req = sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_base::pg::server::equal(l.path.cast(), path.cast())
                        })?;
                        if req {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            });
            out = res?;
            Ok(())
        });
    }
    out
}
