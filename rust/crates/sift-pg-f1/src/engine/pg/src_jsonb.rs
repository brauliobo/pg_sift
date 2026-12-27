//! `SIFT_HOST_TRY`-guarded Format 1 TID/key/text filtering and `f1_jsonb_ops`
//! vtable callbacks (`host_pg/f1_pg_parallel_build.c` op 2/3).

use crate::abi::pg_req::{ParallelBuild, ParallelJson, ParallelPlanner};
use crate::engine::cube_abi::with_f1_rel;
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_host::SiftError;

use crate::abi::src::{SIFT_F1_MAX_TEXT_TESTS, SiftF1SrcC, SiftF1TextTestC};
use crate::abi::ws::{SiftAggBatchC, SiftF1ScanC, SiftF1TypeTestC, SiftSrcVecC};

use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::misc_orch::{
    sift_rs_eng_filter_key_loop, sift_rs_eng_lut_to_pass, sift_rs_eng_text_pass_rows,
    sift_rs_eng_tid_narrow_loop,
};
use crate::engine::pg::src_docs::BOOLOID;
use crate::engine::pg::src_docs::FLOAT4OID;
use crate::engine::pg::src_docs::FLOAT8OID;
use crate::engine::pg::src_docs::INT2OID;
use crate::engine::pg::src_docs::INT4OID;
use crate::engine::pg::src_docs::INT8OID;
use crate::engine::pg::src_docs::NUMERICOID;
use crate::engine::pg::src_docs::RELKIND_INDEX;
use crate::engine::pg::src_docs::RELKIND_MATVIEW;
use crate::engine::pg::src_docs::RELKIND_RELATION;
use crate::engine::pg::src_docs::SIFT_SB_PAGES;
use crate::engine::pg::src_docs::SIFT_SRC_DICT_ENTRY;
use crate::engine::pg::src_docs::SIFT_SRC_JT_PRESENT;
use crate::engine::pg::src_docs::SIFT_VEC_LEN;
use crate::engine::pg::src_docs::SiftTextQualC;
use crate::engine::pg::src_docs::TEXTOID;
use crate::engine::pg::src_docs::nwords;
use crate::engine::pg::src_docs::sift_f1_src_fetch_row;
use crate::engine::pg::src_docs::src_bit;
use crate::engine::pg::src_docs::src_fetch_doc_impl;
use crate::engine::{
    F1_LIKE_PREFIX, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ,
    SIFT_COL_CMP_PREFIX, SIFT_COL_CMP_SUFFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL, SVEC_STRVIEW,
};
use crate::host::sift_agg_bq_text;
use crate::root::pg_callbacks::{list_len, list_nth_ptr, mcxt_switch, palloc_cur, pfree};
use crate::root::scan_sample_exports::sift_rs_eng_init_batch_mask;
use crate::shred::sift_like_dict;
use crate::store_run::member::sift_rs_f1_member_value_leaf;

pub(crate) use crate::engine::pg::src_docs::sift_cpg_src_fill_heap_rows;

unsafe extern "C" fn tid_keeps_cb(arg: *mut c_void, tag: u64) -> bool {
    let s = unsafe { &mut *arg.cast::<SiftF1SrcC>() };
    let blk = tag >> 16;
    if blk < (s.tid_lo >> 16) || blk > (s.tid_hi >> 16) {
        return false;
    }
    if (blk > (s.tid_lo >> 16) && blk < (s.tid_hi >> 16)) || s.index_fetch.is_null() {
        return tag >= s.tid_lo && tag < s.tid_hi;
    }
    if !unsafe { sift_f1_src_fetch_row(s, tag) } {
        return false;
    }
    let mut rs = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: s.fslot, b4: true);
    let _ = unsafe { rs.try_call() };
    let key = (u64::from(rs.u32s_0) << 16) | u64::from(rs.u32s_1);
    key >= s.tid_lo && key < s.tid_hi
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_tid_pages(s_p: *mut SiftF1SrcC) -> *const c_void {
    let mut out = ptr::null();
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &mut *s_p;
            let rn = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 20, p0: s.rd.cast_mut(), p1: s.src).try_run()?;
            let nblocks = u64::from(rn.u32s_0) * SIFT_SB_PAGES as u64;
            let (lo, hi) = if s.tid_lo < s.tid_hi && nblocks > 0 {
                (s.tid_lo >> 16, (s.tid_hi >> 16).min(nblocks - 1))
            } else {
                (1, 0)
            };
            let mut rf =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 2, p0: s.cx, u64s_0: lo, u64s_1: hi);
            rf.try_call()?;
            out = rf.p1;
            Ok(())
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_tid_narrow(
    s_p: *mut SiftF1SrcC,
    b_p: *mut SiftAggBatchC,
) -> bool {
    let (s, b) = unsafe { (&mut *s_p, &mut *b_p) };
    if b.mask != s.mask.as_ptr() {
        unsafe { sift_rs_eng_init_batch_mask(s.mask.as_mut_ptr(), c_int::from(b.n), b.mask) };
    }
    b.mask = s.mask.as_ptr();
    unsafe {
        sift_rs_eng_tid_narrow_loop(
            c_int::from(b.n),
            s.mask.as_mut_ptr(),
            b.tag,
            tid_keeps_cb,
            s_p.cast(),
        )
    }
}

struct FilterKeyCtx {
    s: *mut SiftF1SrcC,
    attno: c_int,
    key: usize,
    bits: *mut u64,
}

unsafe extern "C" fn filter_key_flush_cb(arg: *mut c_void, rows: *const u32, n: c_int) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let c = &*arg.cast::<FilterKeyCtx>();
            let s = &mut *c.s;
            let n = n as usize;
            let tids = crate::engine::pg::src_docs::row_tids(s, rows, n)?;
            for j in 0..n {
                let t = tids[j];
                let tag = (((u64::from(t.bi_hi) << 16) | u64::from(t.bi_lo)) << 16)
                    | u64::from(t.ip_posid);
                let mut doc = 0usize;
                let mut isnull = false;
                if src_fetch_doc_impl(s, tag, c.attno, &mut doc, &mut isnull)? && !isnull {
                    let re = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 0, u64s_0: doc as u64, u64s_1: c.key as u64).try_run()?;
                    if re.b0 {
                        let r = *rows.add(j) as usize;
                        *c.bits.add(r >> 6) |= 1u64 << (r & 63);
                    }
                }
            }
            Ok(())
        });
    }
}

unsafe fn src_filter_key_impl(
    s: &mut SiftF1SrcC,
    t: &SiftF1TypeTestC,
    bits: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let l = &*(*s.lay).leaf.add(t.leaf as usize);
        let nw = nwords(s.unit.nrow);
        let old = mcxt_switch(s.unit_cx);
        let res = (|| -> Result<bool, SiftError> {
            let mut given = vec![0u64; nw + 8];
            ptr::copy_nonoverlapping(bits, given.as_mut_ptr(), nw);
            let k0 = list_nth_ptr(l.path.cast(), 0);
            // `linitial(l->path)` is PG `String *`; get text datum via `f1_pg_root_hooks.c`? No, `String` is `{ NodeTag (4), pad (4), char *sval (8) }`:
            let sval = *(k0.cast::<*const c_char>().add(1));
            let slen = core::ffi::CStr::from_ptr(sval).to_bytes().len() as u32;
            let rk = pg::f4_datum(0, false, 0.0, true, sval.cast_mut().cast(), slen, false, 0)?;
            let rft = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 16, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, u32s_0: t.types, p3: bits).try_run()?;
            let known = rft.b1;
            let mut v: SiftSrcVecC = MaybeUninit::zeroed().assume_init();
            if !known {
                ptr::write_bytes(bits, 0, nw);
            } else if !t.rootless {
                let _rrd = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 17, p0: s.rd.cast_mut(), p1: s.src, p2: ptr::addr_of_mut!(s.unit), i32s_3: l.id, p3: ptr::from_mut(&mut v)).try_run()?;
            }
            let mut fctx = FilterKeyCtx {
                s: ptr::from_mut(s),
                attno: l.attno,
                key: rk as usize,
                bits,
            };
            Ok(sift_rs_eng_filter_key_loop(
                s.unit.nrow as u32,
                given.as_ptr(),
                bits,
                v.ovf,
                known,
                t.rootless,
                SIFT_VEC_LEN,
                filter_key_flush_cb,
                ptr::from_mut(&mut fctx).cast(),
            ))
        })();
        mcxt_switch(old);
        res
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_filter_key(
    s: *mut SiftF1SrcC,
    t: *const SiftF1TypeTestC,
    bits: *mut u64,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = src_filter_key_impl(&mut *s, &*t, bits)?;
            Ok(())
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_read_presence(s_p: *mut SiftF1SrcC, i: c_int) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &mut *s_p;
            let idx = i as usize;
            let nw = nwords(s.unit.nrow);
            let t = SiftF1TypeTestC {
                leaf: s.jleaf[idx].offset_from((*s.lay).leaf) as c_int,
                types: SIFT_SRC_JT_PRESENT,
                key: true,
                rootless: s.jrootless[idx],
            };
            let mut has = vec![0u64; nw + 8];
            ptr::copy_nonoverlapping(s.bits, has.as_mut_ptr(), nw);
            let _ = src_filter_key_impl(s, &t, has.as_mut_ptr())?;
            let old = mcxt_switch(s.unit_cx);
            let jt = palloc_cur(s.unit.nrow.max(1) as usize, false);
            mcxt_switch(old);
            let jt = jt?;
            s.jtag[idx] = jt;
            for r in 0..s.unit.nrow as usize {
                *jt.add(r) = u8::from(src_bit(has.as_ptr(), r));
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_bind_tests(s_p: *mut SiftF1SrcC, scan_p: *const SiftF1ScanC) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &mut *s_p;
            let scan = &*scan_p;
            let nt = scan.ntypes as usize;
            s.types[..nt].copy_from_slice(&scan.types[..nt]);
            s.ntypes = scan.ntypes;
            for t in 0..nt {
                if s.types[t].key {
                    let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                    let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: s.rels.rel, p3: ptr::from_mut(&mut st), b0: s.r#in.is_table).try_run()?;
                    s.types[t].rootless = st.rootless[s.types[t].leaf as usize] > 0.0;
                }
            }
            let mut i = 0;
            let mut attno = 0i16;
            while (s.ntexts as usize) < SIFT_F1_MAX_TEXT_TESTS {
                let q = sift_agg_bq_text(scan.texts, &mut i, &mut attno);
                if q.is_null() {
                    break;
                }
                for c in 0..s.r#in.ncols as usize {
                    let l = s.col_leaf[c];
                    if s.r#in.col[c].attno == attno
                        && s.r#in.col[c].r#type == SVEC_STRVIEW as c_int
                        && s.r#in.col[c].path.is_null()
                        && !l.is_null()
                    {
                        let lr = &*l;
                        if lr.vtype == SCV_CODE
                            && lr.parent < 0
                            && lr.path.is_null()
                            && !lr.wide
                            && !lr.lossy
                        {
                            let ti = s.ntexts as usize;
                            s.texts[ti] = SiftF1TextTestC {
                                leaf: lr.id,
                                q: q,
                                dict: ptr::null(),
                                pass: ptr::null_mut(),
                            };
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_text_pass(s_p: *mut SiftF1SrcC) -> bool {
    let mut out = true;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &mut *s_p;
            for ti in 0..s.ntexts as usize {
                let t_leaf = s.texts[ti].leaf;
                let q = &*s.texts[ti].q.cast::<SiftTextQualC>();
                let op = text_op(q);
                let unit = ptr::addr_of_mut!(s.unit);
                let leaf_request = |action| pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: action, p0: s.rd.cast_mut(), p1: s.src, p2: unit, i32s_3: t_leaf);
                let text_request = |action| ParallelPlanner {
                    i32s_4: op,
                    p3: q.bytes.cast_mut().cast(),
                    u32s_0: q.len,
                    ..leaf_request(action)
                };
                let mut rft = ParallelPlanner {
                    b1: q.negate,
                    p4: s.bits.cast(),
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
                let mut v: SiftSrcVecC = MaybeUninit::zeroed().assume_init();
                let mut rrd = ParallelPlanner {
                    p3: ptr::from_mut(&mut v).cast(),
                    ..leaf_request(17)
                };
                rrd.try_call()?;
                if v.dict.is_null() {
                    continue;
                }
                let d = &*v.dict;
                if s.texts[ti].dict != d.id {
                    if !s.texts[ti].pass.is_null() {
                        pfree(s.texts[ti].pass);
                        s.texts[ti].pass = ptr::null_mut();
                    }
                    let old = mcxt_switch(s.cx);
                    let ps = palloc_cur(d.n.max(1) as usize * size_of::<bool>(), false);
                    mcxt_switch(old);
                    let pass = ps?.cast::<bool>();
                    s.texts[ti].pass = pass;
                    s.texts[ti].dict = d.id;
                    let mut lut = vec![0u64; ((d.n.max(1) as usize) + 63) / 64 + 8];
                    let mut rdm = ParallelPlanner {
                        p4: lut.as_mut_ptr().cast(),
                        ..text_request(19)
                    };
                    rdm.try_call()?;
                    if rdm.b0 {
                        sift_rs_eng_lut_to_pass(d.n, lut.as_ptr(), q.negate, pass);
                    } else if q.like
                        && q.shape == SIFT_LIKE_CONTAINS
                        && !d.off.is_null()
                        && !d.bytes.is_null()
                    {
                        sift_like_dict(
                            ptr::addr_of!(q.needle).cast(),
                            d.n,
                            d.off,
                            d.bytes.cast(),
                            lut.as_mut_ptr(),
                            ptr::null_mut(),
                        );
                        sift_rs_eng_lut_to_pass(d.n, lut.as_ptr(), q.negate, pass);
                    } else {
                        let mut buf = [0u8; SIFT_SRC_DICT_ENTRY];
                        for c in 0..d.n {
                            let rs = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: v.dict.cast_mut(), u32s_0: c, p1: buf.as_mut_ptr()).try_run()?;
                            *pass.add(c as usize) = sift_pg_agg_exec::host::sift_text_qual_holds(
                                s.texts[ti].q,
                                rs.p2.cast(),
                                rs.u32s_1,
                            );
                        }
                    }
                }
                if !sift_rs_eng_text_pass_rows(
                    s.unit.nrow as u32,
                    s.bits,
                    v.ovf,
                    v.isnull,
                    v.data.cast(),
                    s.texts[ti].pass,
                ) {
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
    matches!(
        t,
        BOOLOID | INT2OID | INT4OID | INT8OID | FLOAT4OID | FLOAT8OID | NUMERICOID | TEXTOID
    )
}

unsafe fn jsonb_key_leaf_impl(
    relid: u32,
    is_table: bool,
    att: c_int,
    path: *const c_void,
) -> Result<c_int, SiftError> {
    if !is_table {
        // SAFETY: caller upholds PG leaf call invariants.
        let rk = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: relid).try_run()?
        };
        if rk.u32s_1 != RELKIND_INDEX {
            return Ok(-1);
        }
    }
    let res = with_f1_rel(relid, is_table, |rel| -> Result<c_int, SiftError> {
        let mut rlay =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel, b0: is_table);
        unsafe { rlay.try_call()? };
        let lay = unsafe { &*rlay.p3.cast::<SiftSrcLayoutC>() };
        if unsafe { list_len(path.cast_mut().cast()) } != 1 {
            return Ok(-1);
        }
        for (i, l) in unsafe { sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves as usize) }
            .iter()
            .enumerate()
        {
            if l.attno == att
                && l.parent < 0
                && l.kind == SCL_SCALAR
                && !l.lossy
                && l.name[0] != b'#' as c_char
                && typed_leaf(l.typid)
            {
                let req = unsafe { pg::scan_equal(l.path, path.cast_mut()) }?;
                if req {
                    return Ok(i as c_int);
                }
            }
        }
        Ok(-1)
    });
    res
}

pub unsafe extern "C" fn sift_rs_f1_jb_key_leaf(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const c_void,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = jsonb_key_leaf_impl(relid, is_t, att, path)?;
            Ok(())
        });
    }
    out
}

pub unsafe extern "C" fn sift_rs_f1_jb_member_leaf(
    relid: u32,
    att: c_int,
    path: *const c_void,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: relid);
            rk.try_call()?;
            let is_t = rk.u32s_1 == RELKIND_RELATION || rk.u32s_1 == RELKIND_MATVIEW;
            if !is_t && rk.u32s_1 != RELKIND_INDEX {
                return Ok(());
            }
            let leaf_res = with_f1_rel(relid, is_t, |rel| -> Result<c_int, SiftError> {
                let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel, b0: is_t).try_run()?;
                let mut leaf = -1;
                sift_rs_f1_member_value_leaf(rlay.p3.cast(), att, path, &mut leaf)?;
                Ok(leaf)
            });
            let leaf = leaf_res?;
            out = if leaf >= 0 {
                leaf
            } else {
                jsonb_key_leaf_impl(relid, is_t, att, path)?
            };
            Ok(())
        });
    }
    out
}

pub unsafe extern "C" fn sift_rs_f1_jb_path_declared(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const c_void,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let res = with_f1_rel(relid, is_t, |rel| -> Result<bool, SiftError> {
                let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel, b0: is_t).try_run()?;
                let lay = &*rlay.p3.cast::<SiftSrcLayoutC>();
                let plen = list_len(path.cast_mut().cast());
                for l in sift_pg_base::guard::opt_slice(lay.leaf, lay.nleaves as usize) {
                    if l.attno != att || l.parent >= 0 {
                        continue;
                    }
                    if l.kind == SCL_OBJECT {
                        let llen = list_len(l.path.cast());
                        if plen == llen + 1 {
                            let mut ok_eq = true;
                            for k in 0..llen {
                                let a = list_nth_ptr(path.cast_mut().cast(), k);
                                let b = list_nth_ptr(l.path.cast(), k);
                                let req = pg::scan_equal(a, b)?;
                                if !req {
                                    ok_eq = false;
                                    break;
                                }
                            }
                            if ok_eq {
                                return Ok(true);
                            }
                        }
                    } else {
                        let req = pg::scan_equal(l.path, path.cast_mut())?;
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
