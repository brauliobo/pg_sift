use crate::analyze_api::sift_analyze_doc;
use crate::bm25::{
    sift_mem_sort_kb, sift_quarantine_require, sift_vis_begin, sift_vis_end, sift_vis_fetch,
};
use crate::consts::SIFT_ANALYZER_KEYWORD;
use crate::dispatch::pos_text_slice;
use crate::eval_abi::CSiftIndexState;
use crate::host::{pg_mcxt_reset, pg_mcxt_switch};
use crate::index_access::doc::sift_bm25_slot_doc;
use crate::index_access::host::system::{
    Bm25aIndexInfo, bm25a_check_interrupts_try, bm25a_ereport_try, bm25a_index_info, bm25a_rel_name,
};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, guarded_status, requests};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ACL_SELECT, BYTEA_LESS_OP, BYTEAOID, BuildIndexInfo, CreateExecutorState,
    CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, FreeExecutorState, FreeTupleDesc,
    GetActiveSnapshot, GetUserId, InitMaterializedSRF, MakeSingleTupleTableSlot, SPI_connect,
    SPI_execute_with_args, SPI_finish, TIDOID, TupleDescInitEntry, aclcheck_error, construct_array,
    cstring_to_text_with_len, get_relkind_objtype, index_open, palloc, palloc0, pfree,
    pg_class_aclcheck, sift_rel_must_exist, table_open, table_slot_create, tuplesort_begin_heap,
    tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort, tuplesort_puttupleslot,
    tuplesort_set_bound, tuplestore_puttupleslot,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SPI_OK_SELECT;
const TIDARRAYOID: u32 = 1010;
const SPI_OK_CONNECT: c_int = 1;
struct FacetSortNextRsArgs<'a0, 'a1, 'a2> {
    sort: *mut sift_abi::handles::Tuplesortstate,
    got: *mut HostSlot,
    out_cap: c_int,
    out_buf: *mut u8,
    with_count: bool,
    ok_out: &'a0 mut bool,
    out_len: &'a1 mut c_int,
    out_count: *mut i64,
    eb: &'a2 mut SiftErrBuf,
}
unsafe fn facet_sort_next_rs(
    FacetSortNextRsArgs {
        sort,
        got,
        out_cap,
        out_buf,
        with_count,
        ok_out,
        out_len,
        out_count,
        eb,
    }: FacetSortNextRsArgs<'_, '_, '_>,
) {
    unsafe {
        let ok = tuplesort_gettupleslot(sort, true, false, got, ptr::null_mut());
        *ok_out = ok;
        if ok {
            let mut a = sift_pg_base::req!(requests::FacetSort; valid: with_count, action: 5, column: i64::from(out_cap), descriptor: got.cast(), ops: out_buf.cast());
            check_st(a.call(eb), eb);
            *out_len = a.count as c_int;
            if with_count && !out_count.is_null() {
                *out_count = a.kind;
            }
        }
    }
}
fn open_facet_idx_rs(oid: u32) -> (*mut c_void, Bm25aIndexInfo) {
    unsafe {
        let i = index_open(sift_rel_must_exist(oid), ACCESS_SHARE_LOCK);
        let mut info = Bm25aIndexInfo::default();
        bm25a_index_info(i, &mut info);
        let mut eb = SiftErrBuf::default();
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
        (i.cast(), info)
    }
}
pub(crate) unsafe fn facet_open_check_rs(
    index_oid: u32,
    findex_oid: u32,
    index_out: &mut *mut HostRel,
    findex_out: &mut *mut c_void,
    heap_out: &mut *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let (idx, iinfo) = open_facet_idx_rs(index_oid);
            let (fidx, finfo) = open_facet_idx_rs(findex_oid);
            sift_quarantine_require(idx.cast(), c"sift.facets".as_ptr());
            sift_quarantine_require(fidx.cast(), c"sift.facets".as_ptr());
            let h = table_open(iinfo.heap_relid, ACCESS_SHARE_LOCK);
            let mut hinfo = Bm25aIndexInfo::default();
            bm25a_index_info(h, &mut hinfo);
            let mut eb = SiftErrBuf::default();
            if finfo.heap_relid != iinfo.heap_relid {
                let n1 = CStr::from_ptr(bm25a_rel_name(idx.cast())).to_string_lossy();
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx.cast())).to_string_lossy();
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
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx.cast())).to_string_lossy();
                let msg = std::ffi::CString::new(format!("index \"{n2}\" is not a keyword index"))
                    .unwrap_or_default();
                let hint = c"Create it with WITH (analyzer = keyword).";
                check_st(
                    bm25a_ereport_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), &mut eb),
                    &eb,
                );
            }
            if finfo.has_pred {
                let n2 = CStr::from_ptr(bm25a_rel_name(fidx.cast())).to_string_lossy();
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
            *index_out = idx.cast();
            *findex_out = fidx;
            *heap_out = h;
        })
    }
}
pub(crate) unsafe fn facet_srf_init_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    unsafe { guarded_call(|| InitMaterializedSRF(fcinfo, 0)) }
}
pub(crate) unsafe fn facet_rls_spi_rs(
    rls_ctx: *mut c_void,
    versions: *mut u64,
    n: usize,
    out_n: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut qcall =
                sift_pg_base::req!(requests::RlsQuery; action: 0, state: rls_ctx.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(qcall.call(&mut eb), &eb);
            let query = qcall.query.cast::<c_char>();
            let es = palloc(n.max(1) * core::mem::size_of::<usize>()).cast::<usize>();
            let ts = palloc(n.max(1) * 6).cast::<u16>();
            for (i, &v) in sift_pg_base::guard::opt_slice(versions, n)
                .iter()
                .enumerate()
            {
                let blk = (v >> 16) as u32;
                let off = (v & 0xFFFF) as u16;
                let tp = ts.add(i * 3);
                *tp = (blk >> 16) as u16;
                *tp.add(1) = (blk & 0xFFFF) as u16;
                *tp.add(2) = off;
                *es.add(i) = tp as usize;
            }
            let arr = construct_array(es, n as c_int, TIDOID, 6, false, b's' as c_char);
            let (mut at, mut arg) = (TIDARRAYOID, arr as usize);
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
            let mut rcall = requests::RlsQuery {
                ..Default::default()
            };
            rcall.action = 1;
            rcall.query = versions.cast();
            check_st(rcall.call(&mut eb), &eb);
            *out_n = rcall.count as usize;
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
    let _ = unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::RlsClose; state: rls_ctx.cast());
            let _ = a.call(ptr::null_mut());
            sift_vis_end(a.visibility.cast());
            ExecDropSingleTupleTableSlot(a.slot.cast());
            pfree(a.query.cast());
            pfree(rls_ctx.cast());
        })
    };
}
#[repr(C)]
pub(crate) struct RsFctFwd {
    heap: *mut HostRel,
    findex: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    fiinfo: *mut c_void,
    slot: *mut HostSlot,
    vis: *mut c_void,
}
pub(crate) unsafe fn facet_fwd_open_rs(
    heap: *mut HostRel,
    findex: *mut c_void,
    out_fwd: &mut *mut RsFctFwd,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let es = CreateExecutorState();
            let ii = BuildIndexInfo(findex.cast());
            let sl = table_slot_create(heap, ptr::null_mut());
            let mut a = sift_pg_base::req!(requests::FacetRecheck; action: 4);
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let vis = a.index;
            sift_vis_begin(vis.cast(), heap, GetActiveSnapshot(), ptr::null_mut(), 0);
            let fw = palloc0(core::mem::size_of::<RsFctFwd>()).cast::<RsFctFwd>();
            *fw = RsFctFwd {
                heap,
                findex,
                estate: es,
                fiinfo: ii.cast(),
                slot: sl,
                vis: vis.cast(),
            };
            *out_fwd = fw.cast();
        })
    }
}
pub(crate) unsafe fn facet_fwd_visit_rs(
    fwd: *mut RsFctFwd,
    fst: *mut CSiftIndexState,
    tmpcx: *mut sift_abi::HostMemCtx,
    blk: u32,
    off: u16,
    term_buf: *mut u8,
    term_len_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            *term_len_out = 0;
            let fw = &*fwd;
            let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
            if sift_vis_fetch(fw.vis.cast(), tid.as_mut_ptr().cast(), fw.slot) {
                let old = pg_mcxt_switch(tmpcx);
                let mut r =
                    sift_pg_base::req!(requests::FacetRecheck; action: 5, heap: (fw.estate).cast());
                let mut eb = SiftErrBuf::default();
                check_st(r.call(&mut eb), &eb);
                let doc = sift_bm25_slot_doc(
                    fw.heap,
                    fw.findex.cast(),
                    fw.fiinfo.cast(),
                    fw.slot,
                    fw.estate,
                );
                if !doc.is_null() {
                    let mut dp = ptr::null();
                    let mut dlen: c_int = 0;
                    pos_text_slice(doc, &mut dp, &mut dlen);
                    let (mut ts, mut dl) = (ptr::null_mut(), 0u32);
                    let an = (*fst).analyzer;
                    if sift_analyze_doc(an.cast(), dp, dlen, &mut ts, &mut dl) > 0 {
                        let t0 = &*ts;
                        ptr::copy_nonoverlapping(t0.term.cast::<u8>(), term_buf, t0.len as usize);
                        *term_len_out = c_int::from(t0.len);
                    }
                }
                let _ = pg_mcxt_switch(old);
                pg_mcxt_reset(tmpcx);
            }
        })
    }
}
pub(crate) unsafe fn facet_fwd_close_rs(fwd: *mut RsFctFwd) {
    let _ = unsafe {
        guarded_call(|| {
            let fw = &*fwd;
            sift_vis_end(fw.vis.cast());
            ExecDropSingleTupleTableSlot(fw.slot);
            FreeExecutorState(fw.estate);
            pfree(fw.vis.cast());
            pfree(fwd.cast());
        })
    };
}
#[repr(C)]
struct RsFctBufSort {
    desc: *mut sift_abi::PgTupleDesc,
    sort: *mut sift_abi::handles::Tuplesortstate,
    put: *mut HostSlot,
    got: *mut HostSlot,
}
pub(crate) struct FacetBufTsortOpRsArgs<'a0, 'a1> {
    pub(crate) out_cap: c_int,
    pub(crate) out_len: &'a0 mut c_int,
    pub(crate) ok_out: &'a1 mut bool,
}
pub(crate) unsafe fn facet_buf_tsort_op_rs(
    op: c_int,
    kb: c_int,
    rec: *const u8,
    rec_len: c_int,
    state_slot: &mut *mut c_void,
    out_buf: *mut u8,
    FacetBufTsortOpRsArgs {
        out_cap,
        out_len,
        ok_out,
    }: FacetBufTsortOpRsArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut eb = SiftErrBuf::default();
            if op == 0 {
                let bs = palloc0(core::mem::size_of::<RsFctBufSort>()).cast::<RsFctBufSort>();
                let desc = CreateTemplateTupleDesc(1);
                TupleDescInitEntry(desc, 1, c"r".as_ptr(), BYTEAOID, -1, 0);
                let mut a =
                    sift_pg_base::req!(requests::FacetSort; action: 0, descriptor: desc.cast());
                check_st(a.call(&mut eb), &eb);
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
                (*bs).put = MakeSingleTupleTableSlot(desc, a.ops.cast());
                *state_slot = bs.cast();
            } else if op == 1 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                let mut a = sift_pg_base::req!(requests::FacetSort; action: 1, column: i64::from(rec_len), descriptor: ((*bs).put).cast(), ops: rec.cast_mut().cast(), sort: ((*bs).sort).cast());
                check_st(a.call(&mut eb), &eb);
            } else if op == 2 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                ExecDropSingleTupleTableSlot((*bs).put);
                (*bs).put = ptr::null_mut();
                let mut a = sift_pg_base::req!(requests::FacetSort; action: 0);
                check_st(a.call(&mut eb), &eb);
                (*bs).got = MakeSingleTupleTableSlot((*bs).desc, a.slot.cast());
                tuplesort_performsort((*bs).sort);
                #[cfg(feature = "testing")]
                {
                    let mut st_a = sift_pg_base::req!(requests::FacetSort; action: 4, column: 0, descriptor: ((*bs).sort).cast());
                    check_st(st_a.call(&mut eb), &eb);
                }
            } else if op == 3 {
                let bs = (*state_slot).cast::<RsFctBufSort>();
                facet_sort_next_rs(FacetSortNextRsArgs {
                    sort: (*bs).sort,
                    got: (*bs).got,
                    out_cap,
                    out_buf,
                    with_count: false,
                    ok_out: &mut *(ok_out),
                    out_len: &mut *(out_len),
                    out_count: ptr::null_mut(),
                    eb: &mut eb,
                });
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
    sort: *mut sift_abi::handles::Tuplesortstate,
    put: *mut HostSlot,
    got: *mut HostSlot,
}
pub(crate) struct FacetReduceOpRsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) op: c_int,
    pub(crate) rsinfo: *mut c_void,
    pub(crate) partial: bool,
    pub(crate) kb: c_int,
    pub(crate) lim: i64,
    pub(crate) term: *const u8,
    pub(crate) term_len: c_int,
    pub(crate) count: i64,
    pub(crate) state_slot: &'a0 mut *mut c_void,
    pub(crate) out_buf: *mut u8,
    pub(crate) out_cap: c_int,
    pub(crate) out_len: &'a1 mut c_int,
    pub(crate) out_count: &'a2 mut i64,
    pub(crate) ok_out: &'a3 mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn facet_reduce_op_rs(
    FacetReduceOpRsArgs {
        op,
        rsinfo,
        partial,
        kb,
        lim,
        term,
        term_len,
        count,
        state_slot,
        out_buf,
        out_cap,
        out_len,
        out_count,
        ok_out,
        err,
    }: FacetReduceOpRsArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::default();
            if op == 0 {
                let rd = palloc0(core::mem::size_of::<RsFctRedSort>()).cast::<RsFctRedSort>();
                let mut a = sift_pg_base::req!(requests::FacetSort; valid: partial, action: 6, descriptor: rsinfo.cast());
                check_st(a.call(&mut eb), &eb);
                let (desc, ops_v, ops_m, op0, text_lt, c_coll, allow_bnd) = (
                    a.ops,
                    a.slot,
                    a.sort,
                    a.value as u32,
                    a.size as u32,
                    a.oid as u32,
                    a.column as c_int,
                );
                let mut cols = [2i16, 1i16];
                let mut ops = [op0, text_lt];
                let mut colls = [0u32, c_coll];
                let mut nfs = [false, false];
                let fst = usize::from(partial);
                let bnd = !partial && lim > 0;
                (*rd).sort = tuplesort_begin_heap(
                    desc.cast(),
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
                (*rd).put = MakeSingleTupleTableSlot(desc.cast(), ops_v.cast());
                (*rd).got = MakeSingleTupleTableSlot(desc.cast(), ops_m.cast());
                *state_slot = rd.cast();
            } else if op == 1 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                let t = if term.is_null() {
                    ptr::null_mut()
                } else {
                    cstring_to_text_with_len(term.cast(), term_len)
                };
                let mut a = sift_pg_base::req!(requests::FacetSort; action: 2, column: count, descriptor: ((*rd).put).cast(), ops: t.cast());
                check_st(a.call(&mut eb), &eb);
                tuplesort_puttupleslot((*rd).sort, (*rd).put);
                a.action = 3;
                check_st(a.call(&mut eb), &eb);
                if !t.is_null() {
                    pfree(t.cast());
                }
            } else if op == 2 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                tuplesort_performsort((*rd).sort);
                #[cfg(feature = "testing")]
                {
                    let mut a = sift_pg_base::req!(requests::FacetSort; action: 4);
                    a.column = if partial { 1 } else { 2 };
                    a.descriptor = (*rd).sort.cast();
                    check_st(a.call(&mut eb), &eb);
                }
            } else if op == 3 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                facet_sort_next_rs(FacetSortNextRsArgs {
                    sort: (*rd).sort,
                    got: (*rd).got,
                    out_cap,
                    out_buf,
                    with_count: true,
                    ok_out: &mut *(ok_out),
                    out_len: &mut *(out_len),
                    out_count,
                    eb: &mut eb,
                });
            } else if op == 4 || op == 5 {
                let rd = (*state_slot).cast::<RsFctRedSort>();
                if op == 5 {
                    let mut a = sift_pg_base::req!(requests::FacetSort; valid: true, action: 6, descriptor: rsinfo.cast());
                    check_st(a.call(&mut eb), &eb);
                    let set_res = a.data;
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
                        tuplestore_puttupleslot(set_res.cast(), (*rd).got);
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
pub(crate) fn facet_sort_kb_rs(kb: c_int) -> c_int {
    sift_mem_sort_kb(kb)
}
