//! Rust orchestration for BM25 Facet PG leaves (`open_check`, `rls`, `fwd`,
//! `buf_tsort`, `reduce_tsort`, `sort_kb`), shrinking facet C leaves from
//! 565 LOC to ~210 LOC inside consolidated `src/host_pg/bm25_pg_c.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval_abi::CSiftIndexState;
use crate::bm25::host::{r3_host_mcxt_reset, r3_host_mcxt_switch};
use crate::bm25::host_ops::r3_pos_text_slice;
use crate::bm25::pg_a::doc::sift_bm25_slot_doc;
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::{
    Bm25aCall, Bm25aIndexInfo, bm25a_check_interrupts_try, bm25a_ereport_try, bm25a_index_info,
    bm25a_rel_name,
};
use crate::bm25::pg_a::host_ext_a::bm25a_leaf_facet;
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, ACL_SELECT, BYTEA_LESS_OP, BYTEAOID, BuildIndexInfo, CreateExecutorState,
    CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, FreeExecutorState, FreeTupleDesc,
    GetActiveSnapshot, GetUserId, InitMaterializedSRF, MakeSingleTupleTableSlot, SPI_connect,
    SPI_execute_with_args, SPI_finish, TIDOID, TupleDescInitEntry, aclcheck_error, construct_array,
    cstring_to_text_with_len, get_relkind_objtype, index_open, palloc, palloc0, pfree,
    pg_class_aclcheck, sift_rel_must_exist, table_open, table_slot_create, tuplesort_begin_heap,
    tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot,
    tuplesort_set_bound, tuplestore_puttupleslot,
};
use crate::bm25_engine::SiftTermFreq;
use crate::bm25_engine::analyze_api::sift_analyze_doc;
use crate::r3_ajsp_ffi::quar_pg_ops::sift_quarantine_require;
use crate::r3_core_ffi::memtrack::sift_mem_sort_kb;
use crate::r3_csys_ffi::vis::sift_vis_end;
use crate::r3_csys_ffi::vis_entry::{sift_vis_begin, sift_vis_fetch};

use crate::abi::consts::SPI_OK_SELECT;
use crate::bm25::consts::SIFT_ANALYZER_KEYWORD;
const TIDARRAYOID: u32 = 1010;
const SPI_OK_CONNECT: c_int = 1;

#[allow(clippy::too_many_arguments)]
unsafe fn facet_sort_next_rs(
    sort: *mut c_void,
    got: *mut c_void,
    out_cap: c_int,
    out_buf: *mut u8,
    with_count: bool,
    ok_out: *mut bool,
    out_len: *mut c_int,
    out_count: *mut i64,
    eb: &mut SiftErrBuf,
) {
    unsafe {
        let ok = tuplesort_gettupleslot(sort, true, false, got, ptr::null_mut());
        *ok_out = ok;
        if ok {
            let mut a = Bm25aCall::default();
            a.i[0] = 5;
            a.i[1] = i64::from(out_cap);
            a.p[0] = got;
            a.p[1] = out_buf.cast();
            a.b[0] = with_count;
            check_st(bm25a_leaf_facet(25, &mut a, eb), eb);
            *out_len = a.i[2] as c_int;
            if with_count && !out_count.is_null() {
                *out_count = a.i[3];
            }
        }
    }
}

unsafe fn open_facet_idx_rs(oid: u32) -> (*mut c_void, Bm25aIndexInfo) {
    unsafe {
        let i = index_open(sift_rel_must_exist(oid), ACCESS_SHARE_LOCK);
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(i, &mut info);
        let mut eb = SiftErrBuf::zeroed();
        if !info.is_sift_am || info.relkind != b'i' {
            let rn = CStr::from_ptr(bm25a_rel_name(i)).to_string_lossy();
            let msg =
                std::ffi::CString::new(format!("\"{rn}\" is not a sift index")).unwrap_or_default();
            check_st(
                bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), ptr::null(), &mut eb),
                &eb,
            );
        }
        if !info.is_valid {
            let rn = CStr::from_ptr(bm25a_rel_name(i)).to_string_lossy();
            let msg =
                std::ffi::CString::new(format!("index \"{rn}\" is not valid")).unwrap_or_default();
            let hint = c"Wait for its CREATE INDEX CONCURRENTLY to finish, or REINDEX it.";
            check_st(
                bm25a_ereport_try(7, msg.as_ptr(), ptr::null(), hint.as_ptr(), &mut eb),
                &eb,
            );
        }
        (i, info)
    }
}

pub(crate) unsafe fn facet_open_check_rs(
    index_oid: u32,
    findex_oid: u32,
    index_out: *mut *mut c_void,
    findex_out: *mut *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let (idx, iinfo) = open_facet_idx_rs(index_oid);
            let (fidx, finfo) = open_facet_idx_rs(findex_oid);
            sift_quarantine_require(idx, c"sift.facets".as_ptr());
            sift_quarantine_require(fidx, c"sift.facets".as_ptr());
            let h = table_open(iinfo.heap_relid, ACCESS_SHARE_LOCK);
            let mut hinfo = Bm25aIndexInfo::default();
            bm25a_index_info(h, &mut hinfo);
            let mut eb = SiftErrBuf::zeroed();
            if finfo.heap_relid != iinfo.heap_relid {
                let n1 = CStr::from_ptr(bm25a_rel_name(idx)).to_string_lossy();
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx)).to_string_lossy();
                let msg = std::ffi::CString::new(format!(
                    "indexes \"{n1}\" and \"{n2}\" are on different tables"
                ))
                .unwrap_or_default();
                let hint = c"Create the keyword index on the table of the main index.";
                check_st(
                    bm25a_ereport_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), &mut eb),
                    &eb,
                );
            }
            if finfo.analyzer_kind != SIFT_ANALYZER_KEYWORD {
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx)).to_string_lossy();
                let msg = std::ffi::CString::new(format!("index \"{n2}\" is not a keyword index"))
                    .unwrap_or_default();
                let hint = c"Create it with WITH (analyzer = keyword).";
                check_st(
                    bm25a_ereport_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), &mut eb),
                    &eb,
                );
            }
            if finfo.has_pred {
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx)).to_string_lossy();
                let msg = std::ffi::CString::new(format!("index \"{n2}\" is a partial index"))
                    .unwrap_or_default();
                let det = c"Rows outside its predicate would be counted as having no value.";
                let hint = c"Create the keyword index without a predicate and filter in the query.";
                check_st(
                    bm25a_ereport_try(1, msg.as_ptr(), det.as_ptr(), hint.as_ptr(), &mut eb),
                    &eb,
                );
            }
            if pg_class_aclcheck(hinfo.relid, GetUserId(), ACL_SELECT) != 0 {
                aclcheck_error(
                    1,
                    get_relkind_objtype(hinfo.relkind as c_char),
                    bm25a_rel_name(h),
                );
            }
            *index_out = idx;
            *findex_out = fidx;
            *heap_out = h;
        })
    }
}

pub(crate) unsafe fn facet_srf_init_rs(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { guarded_status(err, || InitMaterializedSRF(fcinfo, 0)) }
}

pub(crate) unsafe fn facet_rls_spi_rs(
    rls_ctx: *mut c_void,
    versions: *mut u64,
    n: usize,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut qcall = Bm25aCall::default();
            qcall.p[0] = rls_ctx;
            qcall.i[0] = 0;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_facet(5, &mut qcall, &mut eb), &eb);
            let query = qcall.p[1].cast::<c_char>();
            let es = palloc(n.max(1) * core::mem::size_of::<usize>()).cast::<usize>();
            let ts = palloc(n.max(1) * 6).cast::<u16>();
            for i in 0..n {
                let v = *versions.add(i);
                let blk = (v >> 16) as u32;
                let off = (v & 0xFFFF) as u16;
                let tp = ts.add(i * 3);
                *tp.add(0) = (blk >> 16) as u16;
                *tp.add(1) = (blk & 0xFFFF) as u16;
                *tp.add(2) = off;
                *es.add(i) = tp as usize;
            }
            let arr = construct_array(es, n as c_int, TIDOID, 6, false, b's' as c_char);
            let mut at = TIDARRAYOID;
            let mut arg = arr as usize;
            if SPI_connect() != SPI_OK_CONNECT {
                check_st(
                    bm25a_ereport_try(
                        0,
                        c"sift.facets: SPI_connect failed".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        &mut eb,
                    ),
                    &eb,
                );
            }
            if SPI_execute_with_args(query, 1, &mut at, &mut arg, ptr::null(), true, 0)
                != SPI_OK_SELECT
            {
                check_st(
                    bm25a_ereport_try(
                        0,
                        c"sift.facets: the row-level security read failed".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        &mut eb,
                    ),
                    &eb,
                );
            }
            let mut rcall = Bm25aCall::default();
            rcall.i[0] = 1;
            rcall.p[1] = versions.cast();
            check_st(bm25a_leaf_facet(5, &mut rcall, &mut eb), &eb);
            *out_n = rcall.u[1] as usize;
            let _ = SPI_finish();
            pfree(es.cast());
            pfree(ts.cast());
        })
    }
}

pub(crate) unsafe fn facet_rls_close_rs(rls_ctx: *mut c_void) {
    if rls_ctx.is_null() {
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            let mut a = Bm25aCall::default();
            a.p[0] = rls_ctx;
            let _ = bm25a_leaf_facet(6, &mut a, ptr::null_mut());
            sift_vis_end(a.p[1].cast());
            ExecDropSingleTupleTableSlot(a.p[2]);
            pfree(a.p[3]);
            pfree(rls_ctx);
        })
    };
}

#[repr(C)]
struct RsFctFwd {
    heap: *mut c_void,
    findex: *mut c_void,
    estate: *mut c_void,
    fiinfo: *mut c_void,
    slot: *mut c_void,
    vis: *mut c_void,
}

pub(crate) unsafe fn facet_fwd_open_rs(
    heap: *mut c_void,
    findex: *mut c_void,
    out_fwd: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let es = CreateExecutorState();
            let ii = BuildIndexInfo(findex);
            let sl = table_slot_create(heap, ptr::null_mut());
            let mut a = Bm25aCall::default();
            a.i[0] = 4;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_facet(9, &mut a, &mut eb), &eb);
            let vis = a.p[1];
            sift_vis_begin(vis.cast(), heap, GetActiveSnapshot(), ptr::null_mut(), 0);
            let fw = palloc0(core::mem::size_of::<RsFctFwd>()).cast::<RsFctFwd>();
            *fw = RsFctFwd {
                heap,
                findex,
                estate: es,
                fiinfo: ii,
                slot: sl,
                vis,
            };
            *out_fwd = fw.cast();
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_fwd_visit_rs(
    fwd: *mut c_void,
    fst: *mut c_void,
    tmpcx: *mut c_void,
    blk: u32,
    off: u16,
    term_buf: *mut u8,
    term_len_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            *term_len_out = 0;
            let fw = &*fwd.cast::<RsFctFwd>();
            let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
            if sift_vis_fetch(fw.vis.cast(), tid.as_mut_ptr().cast(), fw.slot) {
                let old = r3_host_mcxt_switch(tmpcx);
                let mut r = Bm25aCall::default();
                r.p[0] = fw.estate;
                r.i[0] = 5;
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_facet(9, &mut r, &mut eb), &eb);
                let doc = sift_bm25_slot_doc(fw.heap, fw.findex, fw.fiinfo, fw.slot, fw.estate);
                if !doc.is_null() {
                    let mut dp = ptr::null();
                    let mut dlen: c_int = 0;
                    r3_pos_text_slice(doc, &mut dp, &mut dlen);
                    let mut ts: *mut SiftTermFreq = ptr::null_mut();
                    let mut dl = 0u32;
                    let an = (*fst.cast::<CSiftIndexState>()).analyzer;
                    if sift_analyze_doc(an.cast(), dp, dlen, &mut ts, &mut dl) > 0 {
                        let t0 = &*ts;
                        ptr::copy_nonoverlapping(t0.term.cast::<u8>(), term_buf, t0.len as usize);
                        *term_len_out = c_int::from(t0.len);
                    }
                }
                let _ = r3_host_mcxt_switch(old);
                r3_host_mcxt_reset(tmpcx);
            }
        })
    }
}

pub(crate) unsafe fn facet_fwd_close_rs(fwd: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            let fw = &*fwd.cast::<RsFctFwd>();
            sift_vis_end(fw.vis.cast());
            ExecDropSingleTupleTableSlot(fw.slot);
            FreeExecutorState(fw.estate);
            pfree(fw.vis);
            pfree(fwd);
        })
    };
}

#[repr(C)]
struct RsFctBufSort {
    desc: *mut c_void,
    sort: *mut c_void,
    put: *mut c_void,
    got: *mut c_void,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_buf_tsort_op_rs(
    op: c_int,
    kb: c_int,
    rec: *const u8,
    rec_len: c_int,
    state_slot: *mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
    out_len: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            if op == 0 {
                let bs = palloc0(core::mem::size_of::<RsFctBufSort>()).cast::<RsFctBufSort>();
                let desc = CreateTemplateTupleDesc(1);
                TupleDescInitEntry(desc, 1, c"r".as_ptr(), BYTEAOID, -1, 0);
                let mut a = Bm25aCall::default();
                a.i[0] = 0;
                a.p[0] = desc;
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                let (mut col, mut sop, mut coll, mut nf) = (1i16, BYTEA_LESS_OP, 0u32, false);
                (*bs).desc = desc;
                (*bs).sort = tuplesort_begin_heap(
                    desc,
                    1,
                    &mut col,
                    &mut sop,
                    &mut coll,
                    &mut nf,
                    kb,
                    ptr::null_mut(),
                    0,
                );
                (*bs).put = MakeSingleTupleTableSlot(desc, a.p[1]);
                *state_slot = bs.cast();
            } else if op == 1 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                let mut a = Bm25aCall::default();
                a.i[0] = 1;
                a.i[1] = i64::from(rec_len);
                a.p[0] = (*bs).put;
                a.p[1] = rec.cast_mut().cast();
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                tuplesort_puttupleslot((*bs).sort, (*bs).put);
            } else if op == 2 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                ExecDropSingleTupleTableSlot((*bs).put);
                (*bs).put = ptr::null_mut();
                let mut a = Bm25aCall::default();
                a.i[0] = 0;
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                (*bs).got = MakeSingleTupleTableSlot((*bs).desc, a.p[2]);
                tuplesort_performsort((*bs).sort);
                #[cfg(feature = "testing")]
                {
                    let mut st_a = Bm25aCall::default();
                    st_a.i[0] = 4;
                    st_a.i[1] = 0;
                    st_a.p[0] = (*bs).sort;
                    check_st(bm25a_leaf_facet(25, &mut st_a, &mut eb), &eb);
                }
            } else if op == 3 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                facet_sort_next_rs(
                    (*bs).sort,
                    (*bs).got,
                    out_cap,
                    out_buf,
                    false,
                    ok_out,
                    out_len,
                    ptr::null_mut(),
                    &mut eb,
                );
            } else if op == 4 && !(*state_slot).is_null() {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                if !(*bs).got.is_null() {
                    ExecDropSingleTupleTableSlot((*bs).got);
                }
                if !(*bs).put.is_null() {
                    ExecDropSingleTupleTableSlot((*bs).put);
                }
                if !(*bs).sort.is_null() {
                    tuplesort_end((*bs).sort);
                }
                FreeTupleDesc((*bs).desc);
                pfree(bs.cast());
                *state_slot = ptr::null_mut();
            }
        })
    }
}

#[repr(C)]
struct RsFctRedSort {
    sort: *mut c_void,
    put: *mut c_void,
    got: *mut c_void,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_reduce_op_rs(
    op: c_int,
    rsinfo: *mut c_void,
    partial: bool,
    kb: c_int,
    lim: i64,
    term: *const u8,
    term_len: c_int,
    count: i64,
    state_slot: *mut *mut c_void,
    out_buf: *mut u8,
    out_cap: c_int,
    out_len: *mut c_int,
    out_count: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
            if op == 0 {
                let rd = palloc0(core::mem::size_of::<RsFctRedSort>()).cast::<RsFctRedSort>();
                let mut a = Bm25aCall::default();
                a.i[0] = 6;
                a.p[0] = rsinfo;
                a.b[0] = partial;
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                let (desc, ops_v, ops_m, op0, text_lt, c_coll, allow_bnd) = (
                    a.p[1],
                    a.p[2],
                    a.p[3],
                    a.u[0] as u32,
                    a.u[1] as u32,
                    a.u[2] as u32,
                    a.i[1] as c_int,
                );
                let mut cols = [2i16, 1i16];
                let mut ops = [op0, text_lt];
                let mut colls = [0u32, c_coll];
                let mut nfs = [false, false];
                let fst = usize::from(partial);
                let bnd = !partial && lim > 0;
                (*rd).sort = tuplesort_begin_heap(
                    desc,
                    (2 - fst) as c_int,
                    cols.as_mut_ptr().add(fst),
                    ops.as_mut_ptr().add(fst),
                    colls.as_mut_ptr().add(fst),
                    nfs.as_mut_ptr().add(fst),
                    kb,
                    ptr::null_mut(),
                    if bnd { allow_bnd } else { 0 },
                );
                if bnd {
                    tuplesort_set_bound((*rd).sort, lim);
                }
                (*rd).put = MakeSingleTupleTableSlot(desc, ops_v);
                (*rd).got = MakeSingleTupleTableSlot(desc, ops_m);
                *state_slot = rd.cast();
            } else if op == 1 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                let t = if term.is_null() {
                    ptr::null_mut()
                } else {
                    cstring_to_text_with_len(term.cast(), term_len)
                };
                let mut a = Bm25aCall::default();
                a.i[0] = 2;
                a.i[1] = count;
                a.p[0] = (*rd).put;
                a.p[1] = t;
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                tuplesort_puttupleslot((*rd).sort, (*rd).put);
                a.i[0] = 3;
                check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                if !t.is_null() {
                    pfree(t);
                }
            } else if op == 2 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                tuplesort_performsort((*rd).sort);
                #[cfg(feature = "testing")]
                {
                    let mut a = Bm25aCall::default();
                    a.i[0] = 4;
                    a.i[1] = if partial { 1 } else { 2 };
                    a.p[0] = (*rd).sort;
                    check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                }
            } else if op == 3 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                facet_sort_next_rs(
                    (*rd).sort,
                    (*rd).got,
                    out_cap,
                    out_buf,
                    true,
                    ok_out,
                    out_len,
                    out_count,
                    &mut eb,
                );
            } else if op == 4 || op == 5 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                if op == 5 {
                    let mut a = Bm25aCall::default();
                    a.i[0] = 6;
                    a.p[0] = rsinfo;
                    a.b[0] = true;
                    check_st(bm25a_leaf_facet(25, &mut a, &mut eb), &eb);
                    let set_res = a.p[4];
                    let mut i = 0i64;
                    while (lim < 0 || i < lim)
                        && tuplesort_gettupleslot(
                            (*rd).sort,
                            true,
                            false,
                            (*rd).got,
                            ptr::null_mut(),
                        )
                    {
                        check_st(bm25a_check_interrupts_try(&mut eb), &eb);
                        tuplestore_puttupleslot(set_res, (*rd).got);
                        i += 1;
                    }
                }
                ExecDropSingleTupleTableSlot((*rd).got);
                ExecDropSingleTupleTableSlot((*rd).put);
                tuplesort_end((*rd).sort);
                pfree(rd.cast());
                *state_slot = ptr::null_mut();
            }
        })
    }
}

pub(crate) unsafe fn facet_sort_kb_rs(kb: c_int) -> c_int {
    sift_mem_sort_kb(kb)
}
