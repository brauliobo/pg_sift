//! Index support functions, document conversion and parallel worker setup.

use crate::index_access::guarded_call;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use sift_abi::{HostMemCtx, HostRel, HostWriteTarget, PgNode, SiftErrBuf, SiftStatus};

use crate::bm25::sift_par_end;
use crate::bm25::sift_par_enter;
use crate::bm25::sift_par_launch;
use crate::bm25::sift_par_setup;
use crate::entry::build_plan::SiftBuildParLayoutC;
use crate::entry::misc_api::sift_estimate_cached;
use crate::host::pg_mcxt_reset;
use crate::index_access::guarded_status;
use crate::index_access::host::build::bm25a_leaf_build;
use crate::index_access::host::build::bm25a_leaf_ranges;
use crate::index_access::host::doc::bm25a_leaf_doc;
use crate::index_access::host::funcs::bm25a_leaf_funcs;
use crate::index_access::host::system::Bm25aCall;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::host::system::bm25a_check_interrupts_try;
use crate::index_access::host::system::bm25a_ereport_try;
use crate::index_access::host::system::bm25a_index_info;
use crate::index_access::host::system::bm25a_leaf_sys;
use crate::index_access::ranges_exec::check_st;
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ChangeVarNodes, ExecDropSingleTupleTableSlot, FreeExecutorState,
    MemoryContextAllocZero, MemoryContextDelete, OutputFunctionCall, PopActiveSnapshot,
    RELKIND_HAS_STORAGE_I, cstring_to_text, find_all_inheritors, fmgr_info_cxt, get_rel_relkind,
    getTypeOutputInfo, index_close, index_open, lappend, list_copy, make_opclause, makeConst,
    makeFuncExpr, pg_detoast_datum_packed, pull_vars_of_level, relation_close, relation_open,
    set_opfuncid, shm_mq_attach, shm_mq_create, shm_mq_receive, shm_mq_send, shm_mq_set_receiver,
    shm_mq_set_sender, sift_spool_arena_init, table_close, table_open, table_slot_create,
    try_index_open, tuplestore_putvalues,
};
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::node_inspect;

pub(crate) unsafe fn type_outfn_setup_rs(
    typid: u32,
    mcxt: *mut HostMemCtx,
    out_finfo: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fi = MemoryContextAllocZero(mcxt, 64);
            let (mut of, mut iv) = (0u32, false);
            getTypeOutputInfo(typid, &mut of, &mut iv);
            fmgr_info_cxt(of, fi, mcxt);
            *out_finfo = fi.cast();
        })
    }
}

pub(crate) unsafe fn outfn_call_rs(
    finfo: *mut c_void,
    val: u64,
    out_cstr: &mut *mut c_char,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { *out_cstr = OutputFunctionCall(finfo.cast(), val as usize) })
}

pub(crate) unsafe fn match_selectivity_rs(
    root: *mut c_void,
    stats: &crate::index_access::host::funcs::MatchStats,
    named_oid: Option<u32>,
) -> Result<f64, SiftError> {
    let mut oids = [0u32; 64];
    let a = unsafe {
        Bm25aCall::new((root, stats.rel, stats.expr, oids.as_mut_ptr()))
            .ints([oids.len() as i64])
            .invoke(bm25a_leaf_funcs, 12)
    }?;
    let n = (a.i[1].max(0) as usize).min(oids.len());
    let rel_tuples = a.f[0];
    let mut sel = crate::index_access::funcs::DEFAULT_MATCH_SEL;
    if n > 0 {
        oids[..n].sort_unstable();
        guarded_call(|| unsafe {
            let an = named_oid.unwrap_or_else(|| {
                let mut dflt = false;
                for &oid in &oids[..n] {
                    dflt |= crate::index_access::funcs::sift_index_serves(oid, 0);
                }
                if !dflt { oids[0] } else { 0 }
            });
            for &oid in &oids[..n] {
                if !crate::index_access::funcs::sift_index_serves(oid, an) {
                    continue;
                }
                let idx = index_open(oid, ACCESS_SHARE_LOCK);
                let mut info = Bm25aIndexInfo::default();
                bm25a_index_info(idx, &mut info);
                if info.relkind != RELKIND_HAS_STORAGE_I {
                    index_close(idx, ACCESS_SHARE_LOCK);
                    continue;
                }
                let mut qt = stats.query;
                let mut est = crate::eval_api::CSiftEstimate::default();
                sift_estimate_cached(idx, &mut qt, 1, &mut est);
                index_close(idx, ACCESS_SHARE_LOCK);
                let denom = if rel_tuples > 0.0 {
                    rel_tuples
                } else {
                    est.ndocs
                }
                .max(1.0);
                sel = est.docs / denom;
                break;
            }
        })?;
    }
    Ok(sel.clamp(0.0, 1.0))
}

pub(crate) unsafe fn build_info_srf_rs(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new((fcinfo,));
    crate::try_status!(unsafe { bm25a_leaf_funcs(21, &mut a, err) });
    let (res, desc, ver, pg, lz4, zstd, asserts) = (
        a.p[1],
        a.p[2],
        a.p[3].cast::<c_char>(),
        a.p[4].cast::<c_char>(),
        a.p[5].cast::<c_char>(),
        a.p[6].cast::<c_char>(),
        a.p[7].cast::<c_char>(),
    );
    let rows: [(&CStr, *const c_char); 5] = [
        (c"version", ver),
        (c"postgres", pg),
        (c"lz4", lz4),
        (c"zstd", zstd),
        (c"assertions", asserts),
    ];
    unsafe {
        guarded_status(err, || {
            for (k, v) in rows {
                let mut vs = [
                    cstring_to_text(k.as_ptr()) as usize,
                    cstring_to_text(v) as usize,
                ];
                let mut ns = [false, false];
                tuplestore_putvalues(res, desc, vs.as_mut_ptr(), ns.as_mut_ptr());
            }
        })
    }
}

pub(crate) unsafe fn doctext_wcx_reset_rs(dt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = Bm25aCall::new((dt,));
    let st = unsafe { bm25a_leaf_doc(21, &mut a, err) };
    if st == SiftStatus::Ok && !a.p[2].is_null() {
        unsafe { pg_mcxt_reset(a.p[2].cast()) };
    }
    st
}

pub(super) enum QueueEndpoint {
    Receiver { context: *mut c_void, worker: c_int },
    Sender { segment: *mut c_void },
}

pub(super) unsafe fn attach_queue(shared: *mut c_void, endpoint: QueueEndpoint) -> *mut c_void {
    let mut args = match endpoint {
        QueueEndpoint::Receiver { context, worker } => {
            Bm25aCall::new((shared, context)).ints([0, i64::from(worker)])
        }
        QueueEndpoint::Sender { segment } => Bm25aCall::new((shared, segment)).ints([1]),
    };
    let mut err = SiftErrBuf::zeroed();
    unsafe {
        check_st(bm25a_leaf_ranges(12, &mut args, &mut err), &err);
        let [_, _, queue, process, segment, handle, ..] = args.p;
        let mq = match endpoint {
            QueueEndpoint::Receiver { .. } => {
                let mq = shm_mq_create(queue, args.u[0] as usize);
                shm_mq_set_receiver(mq, process);
                mq
            }
            QueueEndpoint::Sender { .. } => {
                shm_mq_set_sender(queue, process);
                queue
            }
        };
        shm_mq_attach(mq, segment, handle)
    }
}

fn queue_error(message: &CStr) {
    let mut err = SiftErrBuf::zeroed();
    unsafe {
        check_st(
            bm25a_ereport_try(0, message.as_ptr(), ptr::null(), ptr::null(), &mut err),
            &err,
        )
    };
}

pub(super) unsafe fn send_range(queue: *mut c_void, bytes: &[u8]) {
    if unsafe { shm_mq_send(queue, bytes.len(), bytes.as_ptr().cast(), false, true) } != 0 {
        queue_error(c"posting range receiver detached");
    }
}

pub(super) unsafe fn receive_range(queue: *mut c_void) -> (*const u8, usize) {
    let mut err = SiftErrBuf::zeroed();
    let mut len = 0;
    let mut data = ptr::null_mut();
    unsafe {
        check_st(bm25a_check_interrupts_try(&mut err), &err);
        if shm_mq_receive(queue, &mut len, &mut data, false) != 0 {
            queue_error(c"posting range sender detached");
        }
    }
    (data.cast(), len)
}

pub(crate) unsafe fn build_wt_begin_rs(
    index: *mut HostRel,
    init_only: bool,
    bulk_pages_bytes: usize,
    analyzer_hash: u32,
    analyzer_cfg: *const c_char,
    out_wt: &mut *mut HostWriteTarget,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((index,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(24, &mut a, &mut eb), &eb);
            let opts = a.p[1];
            let wt = crate::bm25::sift_wt_begin(index, if init_only { 2 } else { 0 });
            if !init_only {
                crate::bm25::sift_wt_bulk_pages(wt, bulk_pages_bytes);
            }
            crate::bm25::sift_store_init_meta(wt, opts, analyzer_hash, analyzer_cfg);
            *out_wt = wt;
        })
    }
}

pub(crate) unsafe fn build_mem_tracker_rs(
    op: c_int,
    arg1: *mut c_void,
    arg2: *const c_char,
    budget: usize,
    slot: c_int,
    out_tr: *mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            if op == 0 && !arg2.is_null() {
                let tr = MemoryContextAllocZero(arg1.cast(), 256);
                crate::bm25::sift_mem_init_sub(tr.cast(), arg2, arg1.cast(), false, budget);
                if !out_tr.is_null() {
                    *out_tr = tr.cast();
                }
            } else if op == 1 && !arg1.is_null() {
                #[cfg(feature = "testing")]
                crate::bm25::sift_mem_assert_within(arg1.cast());
            } else {
                #[cfg(feature = "testing")]
                match op {
                    0 => crate::planner_maintenance::exports_plan::mem_watch(arg1),
                    2 => crate::planner_maintenance::exports_plan::mem_clear(),
                    3 => crate::planner_maintenance::exports_plan::mem_track(arg1, slot),
                    _ => {}
                }
                #[cfg(not(feature = "testing"))]
                let _ = slot;
            }
        })
    }
}

pub(crate) unsafe fn am_bitmap_open_rs(
    scan: *mut c_void,
    cxt: *mut HostMemCtx,
    st_out: &mut *mut c_void,
    errctx_out: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((scan,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_sys(58, &mut a, &mut eb), &eb);
            let idx = a.p[1];
            let ec = MemoryContextAllocZero(
                cxt,
                core::mem::size_of::<sift_pg_base::abi::engine::CErrCtx>(),
            );
            let is = crate::eval_api::sift_state_open(idx.cast(), cxt);
            let mut m = Bm25aCall::new((is,));
            check_st(bm25a_leaf_sys(59, &mut m, &mut eb), &eb);
            let flags = m.u[0] as u32;
            let relid = m.u[1] as u32;
            crate::bm25::sift_quarantine_net(idx.cast(), flags);
            crate::bm25::sift_errctx_push(ec.cast(), relid);
            *st_out = is.cast();
            *errctx_out = ec.cast();
        })
    }
}

pub(crate) unsafe fn doctext_close_rs(dt: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((dt,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(20, &mut a, &mut eb), &eb);
            if a.b[0] {
                PopActiveSnapshot();
            }
            if !a.p[1].is_null() {
                MemoryContextDelete(a.p[1].cast());
            }
            ExecDropSingleTupleTableSlot(a.p[2].cast());
            FreeExecutorState(a.p[3].cast());
            table_close(a.p[4].cast(), ACCESS_SHARE_LOCK);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn attr_src_alloc_rs(
    wt: *mut HostWriteTarget,
    mcxt: *mut HostMemCtx,
    heap_out: &mut *mut HostRel,
    slot_out: &mut *mut sift_abi::HostSlot,
    attnos_out: *mut i16,
    types_out: *mut u32,
    ncols_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let idx = crate::bm25::sift_wt_index(wt);
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(idx, &mut info);
            let nc = (info.natts - info.nkeyatts).clamp(0, 8);
            *ncols_out = nc;
            if nc > 0 {
                let h = table_open(info.heap_relid, ACCESS_SHARE_LOCK);
                let mut a = Bm25aCall::new((idx, h, attnos_out, types_out));
                a.i[0] = i64::from(info.nkeyatts);
                a.i[1] = i64::from(nc);
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_doc(8, &mut a, &mut eb), &eb);
                let sl = if !a.b[0] {
                    let old = crate::host::pg_mcxt_switch(mcxt);
                    let s = table_slot_create(h, ptr::null_mut());
                    let _ = crate::host::pg_mcxt_switch(old);
                    s
                } else {
                    ptr::null_mut()
                };
                *heap_out = h;
                *slot_out = sl;
            }
        })
    }
}

pub(crate) unsafe fn support_make_match_idx_rs(
    req: *mut c_void,
    analyzer_oid: u32,
    out_node: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((req,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(17, &mut a, &mut eb), &eb);
            let (match_idx_fn, args, inputcollid) = (a.u[0] as u32, a.p[1], a.u[1] as u32);
            let cnst = makeConst(26, -1, 0, 4, analyzer_oid as usize, false, true);
            let new_args = lappend(list_copy(args.cast()), cnst.cast());
            *out_node = makeFuncExpr(match_idx_fn, 16, new_args.cast(), 0, inputcollid, 0).cast();
        })
    }
}

pub(crate) unsafe fn support_make_index_cond_rs(
    req: *mut c_void,
    out_node: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((req,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(18, &mut a, &mut eb), &eb);
            let op = make_opclause(
                a.u[0] as u32,
                16,
                false,
                a.p[1],
                a.p[2].cast(),
                0,
                a.u[1] as u32,
            );
            *out_node = lappend(ptr::null_mut(), op.cast()).cast();
        })
    }
}

pub(crate) unsafe fn keyed_indexes_rs(
    root: *mut c_void,
    expr: *mut PgNode,
    oids_out: *mut u32,
    cap: c_int,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((root, expr));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(16, &mut a, &mut eb), &eb);
            if !a.b[0] {
                *n_out = 0;
                return;
            }
            let (relid, tbl_oid) = (a.i[0] as c_int, a.u[0] as u32);
            let h = relation_open(tbl_oid, ACCESS_SHARE_LOCK);
            let mut idx_oids = [0u32; 128];
            let mut il = Bm25aCall::new((h, idx_oids.as_mut_ptr())).ints([idx_oids.len() as i64]);
            check_st(bm25a_leaf_funcs(22, &mut il, &mut eb), &eb);
            let nidx = (il.i[1].max(0) as usize).min(idx_oids.len());
            let mut n = 0usize;
            let cap_u = cap.max(0) as usize;
            for &oid in &idx_oids[..nidx] {
                let idx = try_index_open(oid, ACCESS_SHARE_LOCK);
                if idx.is_null() {
                    continue;
                }
                let mut info = Bm25aIndexInfo::default();
                bm25a_index_info(idx, &mut info);
                if info.is_sift_am && info.is_valid && !info.has_pred {
                    let mut ks = [0i32; 32];
                    let mut ki = Bm25aCall::new((idx, ks.as_mut_ptr()));
                    check_st(bm25a_leaf_funcs(23, &mut ki, &mut eb), &eb);
                    let ex = ki.p[2];
                    ChangeVarNodes(ex, 1, relid, 0);
                    if crate::planner_maintenance::exports_plan::sift_key_is_whole(
                        info.nkeyatts,
                        ks.as_ptr(),
                        ex.cast(),
                        relid as u32,
                        expr,
                    ) && n < cap_u
                    {
                        *oids_out.add(n) = oid;
                        n += 1;
                    }
                }
                index_close(idx, ACCESS_SHARE_LOCK);
            }
            relation_close(h, ACCESS_SHARE_LOCK);
            *n_out = n as c_int;
        })
    }
}

unsafe fn conjunct_matches_rs(
    n: *mut PgNode,
    varno: i64,
    match_fn: u64,
    match_idx_fn: u64,
) -> bool {
    if n.is_null() {
        return false;
    }
    let mut a = Bm25aCall::new((n,));
    let mut eb = SiftErrBuf::zeroed();
    unsafe { check_st(bm25a_leaf_funcs(24, &mut a, &mut eb), &eb) };
    match a.i[0] {
        1 => {
            let list = a.p[1];
            let len = list_len(list.cast());
            for i in 0..len {
                let elem = list_nth(list.cast(), i);
                if unsafe { conjunct_matches_rs(elem, varno, match_fn, match_idx_fn) } {
                    return true;
                }
            }
            false
        }
        2 => {
            if a.i[1] == 1 {
                unsafe { set_opfuncid(n) };
                let mut b = Bm25aCall::new((n,));
                unsafe { check_st(bm25a_leaf_funcs(24, &mut b, &mut eb), &eb) };
                a.u[0] = b.u[0];
            }
            let fid = a.u[0];
            if fid != match_fn && fid != match_idx_fn {
                return false;
            }
            let arg0 = list_nth(a.p[1].cast(), 0);
            let vars = unsafe { pull_vars_of_level(arg0, 0) };
            let nv = list_len(vars);
            if nv == 0 {
                return false;
            }
            for i in 0..nv {
                let v = list_nth(vars, i);
                if node_inspect(v).kind != varno {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn call_quiet_check_rs(
    fid: u32,
    args: *mut c_void,
    query: *const c_void,
    mode_out: &mut c_int,
    q_text_out: &mut *mut c_void,
    idx_oid_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((args, query.cast_mut())).uints([u64::from(fid)]);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(11, &mut a, &mut eb), &eb);
            *mode_out = 0;
            if a.i[0] == 1 {
                let (relid, inh, is_max, varno) = (a.u[0] as u32, a.b[0], a.b[1], a.i[1]);
                let (quals, match_fn, match_idx_fn) = (a.p[2], a.u[1], a.u[2]);
                let mut ok = true;
                if inh {
                    let rels = find_all_inheritors(relid, ACCESS_SHARE_LOCK, ptr::null_mut());
                    let nr = list_len(rels);
                    if is_max && nr > 1 {
                        ok = false;
                    }
                    for i in 0..nr {
                        let mut o = Bm25aCall::new((rels,)).ints([i as i64]);
                        check_st(bm25a_leaf_funcs(25, &mut o, &mut eb), &eb);
                        let rk = get_rel_relkind(o.u[0] as u32) as u8;
                        if rk != b'r' && rk != b'm' && rk != b'p' {
                            ok = false;
                        }
                    }
                } else {
                    let rk = get_rel_relkind(relid) as u8;
                    if rk != b'r' && rk != b'm' && rk != b'p' {
                        ok = false;
                    }
                }
                if ok && conjunct_matches_rs(quals.cast(), varno, match_fn, match_idx_fn) {
                    *mode_out = 1;
                }
            } else if a.i[0] == 2 {
                *mode_out = if a.b[0] { 1 } else { 2 };
                if !a.b[0] {
                    *q_text_out = pg_detoast_datum_packed(a.u[0] as usize as *mut c_void);
                    *idx_oid_out = a.u[1] as u32;
                }
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_par_enter_setup_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    nworkers: c_int,
    scan_budget: usize,
    f21: bool,
    lay: *const SiftBuildParLayoutC,
    out_ldr: &mut *mut sift_abi::HostParallelLeader,
    out_shared: &mut *mut c_void,
    out_pcxt: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut c0 = Bm25aCall::new((info,));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(2, &mut c0, &mut eb), &eb);
            let concurrent = c0.b[0];
            let ldr = sift_par_enter(concurrent);
            let mut sz_a = Bm25aCall::default();
            check_st(bm25a_leaf_build(39, &mut sz_a, &mut eb), &eb);
            let part_sz = sz_a.u[0] as usize;
            let lref = &*lay;
            if !sift_par_setup(
                ldr,
                c"sift_build_worker".as_ptr(),
                nworkers,
                lref.shared_size,
                part_sz * (nworkers.max(0) as usize),
                ptr::null_mut(),
            ) {
                return;
            }
            let mut init_a = Bm25aCall::new((heap, index, ldr, lay.cast_mut()));
            init_a.u[0] = scan_budget as u64;
            init_a.b[0] = f21;
            init_a.b[1] = concurrent;
            check_st(bm25a_leaf_build(36, &mut init_a, &mut eb), &eb);
            sift_spool_arena_init(init_a.p[6], lref.spool_budget);
            let mut sc_a = Bm25aCall::new((heap, ldr));
            check_st(bm25a_leaf_build(42, &mut sc_a, &mut eb), &eb);
            if sift_par_launch(ldr, c"sift".as_ptr(), index, nworkers, ptr::null_mut()) {
                *out_ldr = ldr;
                *out_shared = init_a.p[4];
                *out_pcxt = init_a.p[5];
            }
        })
    }
}

pub(crate) unsafe fn extract_key_outfn_rs(
    keys: *mut c_void,
    col: c_int,
    val: u64,
    out_cstr: &mut *mut c_char,
    space_out: &mut usize,
    scratch_out: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((keys,)).ints([i64::from(col)]);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(2, &mut a, &mut eb), &eb);
            let cur = crate::index_access::host::system::bm25a_mcxt_current();
            let sc = crate::planner_maintenance::pg_syms::AllocSetContextCreateInternal(
                cur.cast(),
                c"sift build key output".as_ptr(),
                0,
                1024,
                8192,
            );
            let old = crate::host::pg_mcxt_switch(sc);
            let s = OutputFunctionCall(a.p[1].cast(), val as usize);
            let _ = crate::host::pg_mcxt_switch(old);
            let mut sp = Bm25aCall::new((s,));
            check_st(
                crate::index_access::host::build::bm25a_leaf_extract(8, &mut sp, &mut eb),
                &eb,
            );
            *out_cstr = s;
            *space_out = sp.u[0] as usize;
            *scratch_out = sc;
        })
    }
}

pub(crate) unsafe fn doc_key_to_text_rs(
    keys: *mut c_void,
    col: c_int,
    val: u64,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((keys,)).ints([i64::from(col)]);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(2, &mut a, &mut eb), &eb);
            if a.b[0] {
                let s = OutputFunctionCall(a.p[1].cast(), val as usize);
                *out = cstring_to_text(s);
                crate::planner_maintenance::pg_syms::pfree(s.cast());
            } else {
                *out = pg_detoast_datum_packed(val as usize as *mut c_void);
            }
        })
    }
}

pub(crate) unsafe fn doctext_open_rs(
    index: *mut HostRel,
    cfg: &crate::SiftAnalyzerConfig,
    settle: bool,
    windowed: bool,
    out_dt: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(index, &mut info);
            let h = table_open(info.heap_relid, ACCESS_SHARE_LOCK);
            let ii = crate::planner_maintenance::pg_syms::BuildIndexInfo(index);
            let es = crate::planner_maintenance::pg_syms::CreateExecutorState();
            let sl = table_slot_create(h, ptr::null_mut());
            let cur = crate::index_access::host::system::bm25a_mcxt_current();
            let an = crate::analyze_api::sift_analyzer_create(cfg, cur);
            crate::analyze::sift_analyzer_set_positions(an, true);
            let mut a = Bm25aCall::new((index, h, ii, es, sl, an));
            a.b[0] = settle;
            a.b[1] = windowed;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(19, &mut a, &mut eb), &eb);
            crate::index_access::doc::sift_bm25_doc_keys(index, a.p[7], cur);
            *out_dt = a.p[6];
        })
    }
}

pub(crate) unsafe fn build_par_scan_end_rs(
    heap: *mut HostRel,
    concurrent: bool,
    out_scan_end: &mut usize,
    out_spool_ref_sz: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let ldr = sift_par_enter(concurrent);
            let mut a = Bm25aCall::new((heap, ldr));
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(37, &mut a, &mut eb), &eb);
            *out_scan_end = a.u[0] as usize;
            *out_spool_ref_sz = a.u[1] as usize;
            sift_par_end(ldr);
        })
    }
}
