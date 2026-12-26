//! `SIFT_HOST_TRY`-guarded Format 1 TID/key/text filtering and `f1_jsonb_ops`
//! vtable callbacks (`src/host_pg/f1_leaf_a2.c` op 2/3).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

use crate::agg_core::plan::qual_exports::sift_agg_bq_text;
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::misc_orch::{
    sift_rs_eng_filter_key_loop, sift_rs_eng_lut_to_pass, sift_rs_eng_text_pass_rows,
    sift_rs_eng_tid_narrow_loop,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_src_docs::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, RELKIND_INDEX,
    RELKIND_MATVIEW, RELKIND_RELATION, SIFT_SB_PAGES, SIFT_SRC_DICT_ENTRY, SIFT_SRC_JT_PRESENT,
    SIFT_VEC_LEN, SiftTextQualC, TEXTOID, nwords, sift_f1_src_fetch_row, src_bit,
    src_fetch_doc_impl,
};
use crate::r3_f1_bm_ffi::f1_engine::{
    F1_LIKE_PREFIX, SCL_OBJECT, SCL_SCALAR, SCV_CODE, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ,
    SIFT_COLOP_PREFIX, SIFT_COLOP_SUFFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL, SIFT_LIKE_SUFFIX,
    SVEC_STRVIEW,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, list_len, list_nth_ptr, mcxt_switch, palloc_cur, pfree,
};
use crate::r3_f1_bm_ffi::root::scan_sample_ffi::sift_rs_eng_init_batch_mask;
use crate::r3_f1_ws_ffi::abi::SiftF1RelC;
use crate::r3_f1_ws_ffi::abi::{
    SiftAggBatchC, SiftF1ScanC, SiftF1TypeTestC, SiftSrcDictC, SiftSrcVecC,
};
use crate::r3_f1_ws_ffi::abi_src::{SIFT_F1_MAX_TEXT_TESTS, SiftF1SrcC, SiftF1TextTestC};
use crate::r3_f1_ws_ffi::amscan::pg_ops::call1;
use crate::r3_f1_ws_ffi::store_ops_member::sift_rs_f1_member_value_leaf;
use crate::shred::sift_like_dict;

pub(crate) use super::pg_src_docs::sift_cpg_src_fill_heap_rows;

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
    let mut rs = SiftF1APgReq::sub(0).i(1, 5).p(0, s.fslot).b(4, true);
    let _ = unsafe { f1a2_try(2, &mut rs) };
    let key = (u64::from(rs.u32s[0]) << 16) | u64::from(rs.u32s[1]);
    key >= s.tid_lo && key < s.tid_hi
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_tid_pages(s_p: *mut SiftF1SrcC) -> *const c_void {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *s_p;
                let mut rn = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 20)
                    .p(0, s.rd.cast_mut())
                    .p(1, s.src);
                f1a2_try(2, &mut rn)?;
                let nblocks = u64::from(rn.u32s[0]) * SIFT_SB_PAGES as u64;
                let (lo, hi) = if s.tid_lo < s.tid_hi && nblocks > 0 {
                    (s.tid_lo >> 16, (s.tid_hi >> 16).min(nblocks - 1))
                } else {
                    (1, 0)
                };
                let mut rf = SiftF1APgReq::sub(0)
                    .i(1, 2)
                    .p(0, s.cx.cast())
                    .u64v(0, lo)
                    .u64v(1, hi);
                f1a2_try(3, &mut rf)?;
                out = rf.p[1];
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_tid_narrow(
    s_p: *mut SiftF1SrcC,
    b_p: *mut SiftAggBatchC,
) -> bool {
    let s = unsafe { &mut *s_p };
    let b = unsafe { &mut *b_p };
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let c = &*arg.cast::<FilterKeyCtx>();
                let s = &mut *c.s;
                let n = n as usize;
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
                    .p(3, rows.cast_mut().cast())
                    .i(3, n as i32)
                    .p(4, tids.as_mut_ptr().cast());
                f1a2_try(2, &mut rt)?;
                for j in 0..n {
                    let t = tids[j];
                    let tag = (((u64::from(t.bi_hi) << 16) | u64::from(t.bi_lo)) << 16)
                        | u64::from(t.ip_posid);
                    let mut doc = 0usize;
                    let mut isnull = false;
                    if src_fetch_doc_impl(s, tag, c.attno, &mut doc, &mut isnull)? && !isnull {
                        let mut re = SiftF1APgReq::sub(0)
                            .i(1, 1)
                            .i(2, 0)
                            .u64v(0, doc as u64)
                            .u64v(1, c.key as u64);
                        f1a2_try(3, &mut re)?;
                        if re.b[0] {
                            let r = *rows.add(j) as usize;
                            *c.bits.add(r >> 6) |= 1u64 << (r & 63);
                        }
                    }
                }
                Ok(())
            })
        });
    }
}

unsafe fn src_filter_key_impl(
    s: &mut SiftF1SrcC,
    t: &SiftF1TypeTestC,
    bits: *mut u64,
) -> Result<bool, SiftError> {
    let l = unsafe { &*(*s.lay).leaf.add(t.leaf as usize) };
    let nw = nwords(s.unit.nrow);
    let old = unsafe { mcxt_switch(s.unit_cx) };
    let res = (|| -> Result<bool, SiftError> {
        let mut given = vec![0u64; nw + 8];
        unsafe { ptr::copy_nonoverlapping(bits, given.as_mut_ptr(), nw) };
        let k0 = unsafe { list_nth_ptr(l.path, 0) };
        // `linitial(l->path)` is PG `String *`; get text datum via `f1_leaf_a3.c`? No, `String` is `{ NodeTag (4), pad (4), char *sval (8) }`:
        let sval = unsafe { *(k0.cast::<*const c_char>().add(1)) };
        let slen = unsafe { core::ffi::CStr::from_ptr(sval).to_bytes().len() as u32 };
        let mut rk = SiftF1APgReq::sub(2)
            .i(1, 4)
            .i(2, 3)
            .p(0, sval.cast_mut().cast())
            .u(0, slen)
            .b(1, true);
        unsafe { call1(0, &mut rk)? };
        let mut rft = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 16)
            .p(0, s.rd.cast_mut())
            .p(1, s.src)
            .p(2, ptr::addr_of_mut!(s.unit).cast())
            .i(3, l.id)
            .u(0, t.types)
            .p(3, bits.cast());
        unsafe { f1a2_try(2, &mut rft)? };
        let known = rft.b[1];
        let mut v: SiftSrcVecC = unsafe { MaybeUninit::zeroed().assume_init() };
        if !known {
            unsafe { ptr::write_bytes(bits, 0, nw) };
        } else if !t.rootless {
            let mut rrd = SiftF1APgReq::sub(1)
                .i(1, 1)
                .i(2, 17)
                .p(0, s.rd.cast_mut())
                .p(1, s.src)
                .p(2, ptr::addr_of_mut!(s.unit).cast())
                .i(3, l.id)
                .p(3, ptr::from_mut(&mut v).cast());
            unsafe { f1a2_try(2, &mut rrd)? };
        }
        let mut fctx = FilterKeyCtx {
            s: ptr::from_mut(s),
            attno: l.attno,
            key: rk.u64s[0] as usize,
            bits,
        };
        Ok(unsafe {
            sift_rs_eng_filter_key_loop(
                s.unit.nrow as u32,
                given.as_ptr(),
                bits,
                v.ovf,
                known,
                t.rootless,
                SIFT_VEC_LEN,
                filter_key_flush_cb,
                ptr::from_mut(&mut fctx).cast(),
            )
        })
    })();
    unsafe { mcxt_switch(old) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_filter_key(
    s: *mut SiftF1SrcC,
    t: *const SiftF1TypeTestC,
    bits: *mut u64,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = src_filter_key_impl(&mut *s, &*t, bits)?;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_read_presence(s_p: *mut SiftF1SrcC, i: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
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
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_bind_tests(s_p: *mut SiftF1SrcC, scan_p: *const SiftF1ScanC) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *s_p;
                let scan = &*scan_p;
                let nt = scan.ntypes as usize;
                s.types[..nt].copy_from_slice(&scan.types[..nt]);
                s.ntypes = scan.ntypes;
                for t in 0..nt {
                    if s.types[t].key {
                        let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                        let mut rst = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 2)
                            .p(0, s.rels.rel)
                            .p(3, ptr::from_mut(&mut st).cast())
                            .b(0, s.r#in.is_table);
                        f1a2_try(2, &mut rst)?;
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
                                    q: q.cast(),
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
            })
        });
    }
}

#[inline]
fn text_op(q: &SiftTextQualC) -> c_int {
    (if !q.like || q.shape == SIFT_LIKE_EQUAL {
        SIFT_COLOP_EQ
    } else if q.shape == SIFT_LIKE_CONTAINS {
        SIFT_COLOP_CONTAINS
    } else if q.shape == F1_LIKE_PREFIX {
        SIFT_COLOP_PREFIX
    } else {
        SIFT_COLOP_SUFFIX
    }) as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_src_text_pass(s_p: *mut SiftF1SrcC) -> bool {
    let mut out = true;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let s = &mut *s_p;
                for ti in 0..s.ntexts as usize {
                    let t_leaf = s.texts[ti].leaf;
                    let q = &*s.texts[ti].q.cast::<SiftTextQualC>();
                    let op = text_op(q);
                    let mut rft = SiftF1APgReq::sub(1)
                        .i(1, 1)
                        .i(2, 18)
                        .p(0, s.rd.cast_mut())
                        .p(1, s.src)
                        .p(2, ptr::addr_of_mut!(s.unit).cast())
                        .i(3, t_leaf)
                        .i(4, op)
                        .p(3, q.bytes.cast_mut().cast())
                        .u(0, q.len)
                        .b(1, q.negate)
                        .p(4, s.bits.cast());
                    f1a2_try(2, &mut rft)?;
                    if rft.b[0] {
                        if !rft.b[2] {
                            out = false;
                            return Ok(());
                        }
                        continue;
                    }
                    let mut v: SiftSrcVecC = MaybeUninit::zeroed().assume_init();
                    let mut rrd = SiftF1APgReq::sub(1)
                        .i(1, 1)
                        .i(2, 17)
                        .p(0, s.rd.cast_mut())
                        .p(1, s.src)
                        .p(2, ptr::addr_of_mut!(s.unit).cast())
                        .i(3, t_leaf)
                        .p(3, ptr::from_mut(&mut v).cast());
                    f1a2_try(2, &mut rrd)?;
                    if v.dict.is_null() {
                        continue;
                    }
                    let d = &*v.dict.cast::<SiftSrcDictC>();
                    if s.texts[ti].dict != d.id {
                        if !s.texts[ti].pass.is_null() {
                            pfree(s.texts[ti].pass.cast());
                            s.texts[ti].pass = ptr::null_mut();
                        }
                        let old = mcxt_switch(s.cx);
                        let ps = palloc_cur(d.n.max(1) as usize * size_of::<bool>(), false);
                        mcxt_switch(old);
                        let pass = ps?.cast::<bool>();
                        s.texts[ti].pass = pass;
                        s.texts[ti].dict = d.id;
                        let mut lut = vec![0u64; ((d.n.max(1) as usize) + 63) / 64 + 8];
                        let mut rdm = SiftF1APgReq::sub(1)
                            .i(1, 1)
                            .i(2, 19)
                            .p(0, s.rd.cast_mut())
                            .p(1, s.src)
                            .p(2, ptr::addr_of_mut!(s.unit).cast())
                            .i(3, t_leaf)
                            .i(4, op)
                            .p(3, q.bytes.cast_mut().cast())
                            .u(0, q.len)
                            .p(4, lut.as_mut_ptr().cast());
                        f1a2_try(2, &mut rdm)?;
                        if rdm.b[0] {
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
                                let mut rs = SiftF1APgReq::sub(1)
                                    .i(1, 1)
                                    .i(2, 22)
                                    .p(0, v.dict.cast_mut().cast())
                                    .u(0, c)
                                    .p(1, buf.as_mut_ptr().cast());
                                f1a2_try(2, &mut rs)?;
                                *pass.add(c as usize) =
                                    crate::flip6_planner::pb::misc::sift_text_qual_holds(
                                        s.texts[ti].q.cast(),
                                        rs.p[2].cast(),
                                        rs.u32s[1],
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
            })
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
        let mut rk = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, relid);
        unsafe { f1a2_try(1, &mut rk)? };
        if rk.u32s[1] != RELKIND_INDEX {
            return Ok(-1);
        }
    }
    let mut rel = SiftF1RelC {
        rel: ptr::null_mut(),
        heap: ptr::null_mut(),
    };
    let mut rop = SiftF1APgReq::sub(1)
        .i(1, 2)
        .p(0, ptr::from_mut(&mut rel).cast())
        .u(0, relid)
        .b(0, true)
        .b(1, is_table);
    unsafe { f1a2_try(2, &mut rop)? };
    let res = (|| -> Result<c_int, SiftError> {
        let mut rlay = SiftF1APgReq::sub(1)
            .i(1, 0)
            .i(2, 1)
            .p(0, rel.rel)
            .b(0, is_table);
        unsafe { f1a2_try(2, &mut rlay)? };
        let lay = unsafe { &*rlay.p[3].cast::<SiftSrcLayoutC>() };
        if unsafe { list_len(path.cast_mut()) } != 1 {
            return Ok(-1);
        }
        for i in 0..lay.nleaves as usize {
            let l = unsafe { &*lay.leaf.add(i) };
            if l.attno == att
                && l.parent < 0
                && l.kind == SCL_SCALAR
                && !l.lossy
                && l.name[0] != 0
                && l.name[0] != b'#' as c_char
                && typed_leaf(l.typid)
            {
                let mut req = SiftF1APgReq::sub(0)
                    .i(1, 2)
                    .i(2, 5)
                    .p(0, l.path)
                    .p(1, path.cast_mut());
                unsafe { call1(1, &mut req)? };
                if req.b[0] {
                    return Ok(i as c_int);
                }
            }
        }
        Ok(-1)
    })();
    let mut rcl = SiftF1APgReq::sub(1)
        .i(1, 2)
        .p(0, ptr::from_mut(&mut rel).cast())
        .b(0, false);
    let _ = unsafe { f1a2_try(2, &mut rcl) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jb_key_leaf(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const c_void,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = jsonb_key_leaf_impl(relid, is_t, att, path)?;
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jb_member_leaf(
    relid: u32,
    att: c_int,
    path: *const c_void,
) -> c_int {
    let mut out = -1;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rk = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, relid);
                f1a2_try(1, &mut rk)?;
                let is_t = rk.u32s[1] == RELKIND_RELATION || rk.u32s[1] == RELKIND_MATVIEW;
                if !is_t && rk.u32s[1] != RELKIND_INDEX {
                    return Ok(());
                }
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, is_t);
                f1a2_try(2, &mut rop)?;
                let leaf_res = (|| -> Result<c_int, SiftError> {
                    let mut rlay = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 1)
                        .p(0, rel.rel)
                        .b(0, is_t);
                    f1a2_try(2, &mut rlay)?;
                    let mut leaf = -1;
                    let mut eb2 = SiftErrBuf::zeroed();
                    check_host_st(
                        sift_rs_f1_member_value_leaf(
                            rlay.p[3].cast(),
                            att,
                            path,
                            &mut leaf,
                            &mut eb2,
                        ),
                        &eb2,
                    )?;
                    Ok(leaf)
                })();
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                let leaf = leaf_res?;
                out = if leaf >= 0 {
                    leaf
                } else {
                    jsonb_key_leaf_impl(relid, is_t, att, path)?
                };
                Ok(())
            })
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_jb_path_declared(
    relid: u32,
    is_t: bool,
    att: c_int,
    path: *const c_void,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, is_t);
                f1a2_try(2, &mut rop)?;
                let res = (|| -> Result<bool, SiftError> {
                    let mut rlay = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 1)
                        .p(0, rel.rel)
                        .b(0, is_t);
                    f1a2_try(2, &mut rlay)?;
                    let lay = &*rlay.p[3].cast::<SiftSrcLayoutC>();
                    let plen = list_len(path.cast_mut());
                    for i in 0..lay.nleaves as usize {
                        let l = &*lay.leaf.add(i);
                        if l.attno != att || l.parent >= 0 {
                            continue;
                        }
                        if l.kind == SCL_OBJECT {
                            let llen = list_len(l.path);
                            if plen == llen + 1 {
                                let mut ok_eq = true;
                                for k in 0..llen {
                                    let a = list_nth_ptr(path.cast_mut(), k);
                                    let b = list_nth_ptr(l.path, k);
                                    let mut req =
                                        SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, a).p(1, b);
                                    call1(1, &mut req)?;
                                    if !req.b[0] {
                                        ok_eq = false;
                                        break;
                                    }
                                }
                                if ok_eq {
                                    return Ok(true);
                                }
                            }
                        } else {
                            let mut req = SiftF1APgReq::sub(0)
                                .i(1, 2)
                                .i(2, 5)
                                .p(0, l.path)
                                .p(1, path.cast_mut());
                            call1(1, &mut req)?;
                            if req.b[0] {
                                return Ok(true);
                            }
                        }
                    }
                    Ok(false)
                })();
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = f1a2_try(2, &mut rcl);
                out = res?;
                Ok(())
            })
        });
    }
    out
}
