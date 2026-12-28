use crate::bm25::{sift_par_end, sift_par_enter, sift_par_launch, sift_par_setup};
use crate::entry::build_plan::SiftBuildParLayoutC;
use crate::entry::misc_api::sift_estimate_cached;
use crate::host::pg_mcxt_reset;
use crate::index_access::guarded_status;
use crate::index_access::host::system::{
    Bm25aIndexInfo, bm25a_check_interrupts_try, bm25a_ereport_try, bm25a_index_info,
};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ChangeVarNodes, ExecDropSingleTupleTableSlot, FreeExecutorState,
    MemoryContextDelete, OutputFunctionCall, PopActiveSnapshot, RELKIND_HAS_STORAGE_I,
    cstring_to_text, find_all_inheritors, fmgr_info_cxt, get_rel_relkind, getTypeOutputInfo,
    index_close, index_open, lappend, list_copy, make_func_expr, make_opclause,
    memory_context_alloc_zero, pg_detoast_datum_packed, pull_vars_of_level, relation_close,
    relation_open, set_opfuncid, shm_mq_attach, shm_mq_create, shm_mq_receive, shm_mq_send,
    shm_mq_set_receiver, shm_mq_set_sender, sift_spool_arena_init, table_close, table_open,
    table_slot_create, try_index_open, tuplestore_putvalues,
};
use crate::planner_maintenance::plan::ast::{list_len, list_nth, node_inspect};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostWriteTarget, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) unsafe fn type_outfn_setup_rs(
    typid: u32,
    mcxt: *mut HostMemCtx,
    out_finfo: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fi = memory_context_alloc_zero(mcxt, 64);
            let (mut of, mut iv) = (0u32, false);
            getTypeOutputInfo(typid, &mut of, &mut iv);
            fmgr_info_cxt(of, fi.cast(), mcxt);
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
    root: *mut sift_abi::HostPlannerInfo,
    stats: &crate::index_access::host::funcs::MatchStats,
    named_oid: Option<u32>,
) -> Result<f64, SiftError> {
    let mut oids = [0u32; 64];
    let request = sift_pg_base::req!(requests::Selectivity; capacity: oids.len() as i64, root: root.cast(), relation: (stats.rel).cast(), indexes: (stats.expr).cast(), output: (oids.as_mut_ptr()).cast());
    let a = unsafe { request.invoke() }?;
    let n = (a.count.max(0) as usize).min(oids.len());
    let rel_tuples = a.tuples;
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = sift_pg_base::req!(requests::BuildInfoRows; call: fcinfo.cast());
    crate::try_status!(unsafe { a.call(err) });
    let (res, desc, ver, pg, lz4, zstd, asserts) = (
        a.store,
        a.descriptor,
        a.context.cast::<c_char>(),
        a.values.cast::<c_char>(),
        a.nulls.cast::<c_char>(),
        a.data.cast::<c_char>(),
        a.result.cast::<c_char>(),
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
                tuplestore_putvalues(res.cast(), desc.cast(), vs.as_mut_ptr(), ns.as_mut_ptr());
            }
        })
    }
}
pub(crate) unsafe fn doctext_wcx_reset_rs(dt: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    let mut a = sift_pg_base::req!(requests::TextState; state: dt.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok && !a.context.is_null() {
        unsafe { pg_mcxt_reset(a.context.cast()) };
    }
    st
}
pub(super) enum QueueEndpoint {
    Receiver { context: *mut c_void, worker: c_int },
    Sender { segment: *mut c_void },
}
pub(super) unsafe fn attach_queue(
    shared: *mut c_void,
    endpoint: QueueEndpoint,
) -> *mut sift_abi::handles::ShmMqHandle {
    let mut args = match endpoint {
        QueueEndpoint::Receiver { context, worker } => {
            sift_pg_base::req!(requests::AttachQueue; action: 0, worker: i64::from(worker), shared: shared.cast(), leader: context.cast())
        }
        QueueEndpoint::Sender { segment } => {
            sift_pg_base::req!(requests::AttachQueue; action: 1, shared: shared.cast(), leader: segment.cast())
        }
    };
    let mut err = SiftErrBuf::default();
    unsafe {
        check_st(args.call(&mut err), &err);
        let requests::AttachQueue {
            queue,
            process,
            segment,
            handle,
            ..
        } = args;
        let mq = match endpoint {
            QueueEndpoint::Receiver { .. } => {
                let mq = shm_mq_create(queue, args.size as usize);
                shm_mq_set_receiver(mq, process);
                mq
            }
            QueueEndpoint::Sender { .. } => {
                let queue = queue.cast();
                shm_mq_set_sender(queue, process);
                queue
            }
        };
        shm_mq_attach(mq, segment, handle)
    }
}
fn queue_error(message: &CStr) {
    let mut err = SiftErrBuf::default();
    unsafe {
        check_st(
            bm25a_ereport_try(0, message.as_ptr(), ptr::null(), ptr::null(), &mut err),
            &err,
        )
    };
}
pub(super) unsafe fn send_range(queue: *mut sift_abi::handles::ShmMqHandle, bytes: &[u8]) {
    if unsafe { shm_mq_send(queue, bytes.len(), bytes.as_ptr().cast(), false, true) } != 0 {
        queue_error(c"posting range receiver detached");
    }
}
pub(super) unsafe fn receive_range(
    queue: *mut sift_abi::handles::ShmMqHandle,
) -> (*const u8, usize) {
    let mut err = SiftErrBuf::default();
    let (mut len, mut data) = (0, ptr::null_mut());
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
            let mut a = sift_pg_base::req!(requests::BuildOptions; index: index.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let opts = a.options;
            let wt = crate::bm25::sift_wt_begin(index, if init_only { 2 } else { 0 });
            if !init_only {
                crate::bm25::sift_wt_bulk_pages(wt, bulk_pages_bytes);
            }
            crate::bm25::sift_store_init_meta(wt, opts.cast(), analyzer_hash, analyzer_cfg);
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
    out_tr: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            if op == 0 && !arg2.is_null() {
                let tr = memory_context_alloc_zero(arg1.cast(), 256);
                crate::bm25::sift_mem_init_sub(tr.cast(), arg2, arg1.cast(), false, budget);

                *out_tr = tr.cast();
            } else if op == 1 && !arg1.is_null() {
                #[cfg(feature = "testing")]
                crate::bm25::sift_mem_assert_within(arg1.cast());
            } else {
                #[cfg(feature = "testing")]
                match op {
                    0 => crate::planner_maintenance::exports_plan::mem_watch(arg1.cast()),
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
    scan: *mut sift_abi::HostIndexScan,
    cxt: *mut HostMemCtx,
    st_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::CountScan; scan: scan.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let idx = a.index;
            let _ec = crate::planner_maintenance::pg_syms::memory_context_alloc_zero(
                cxt,
                core::mem::size_of::<sift_pg_base::abi::engine::CErrCtx>(),
            );
            let is = crate::eval_api::sift_state_open(idx.cast(), cxt);
            let mut m = sift_pg_base::req!(requests::IndexFlags; state: is.cast());
            check_st(m.call(&mut eb), &eb);
            let flags = m.flags as u32;
            let _relid = m.relid as u32;
            crate::bm25::sift_quarantine_net(idx.cast(), flags);
            *st_out = is.cast();
        })
    }
}
pub(crate) unsafe fn doctext_close_rs(dt: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::CloseText; state: dt.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            if a.snapshot {
                PopActiveSnapshot();
            }
            if !a.context.is_null() {
                MemoryContextDelete(a.context.cast());
            }
            ExecDropSingleTupleTableSlot(a.slot.cast());
            FreeExecutorState(a.estate.cast());
            table_close(a.heap.cast(), ACCESS_SHARE_LOCK);
        })
    }
}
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
                let mut a = sift_pg_base::req!(requests::HeapColumns; index: idx.cast(), heap: h.cast(), attributes: attnos_out.cast(), types: types_out.cast());
                a.keys = i64::from(info.nkeyatts);
                a.count = i64::from(nc);
                let mut eb = SiftErrBuf::zero();
                check_st(a.call(&mut eb), &eb);
                let sl = if !a.standard {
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
            let mut a = sift_pg_base::req!(requests::Simplify; request: req.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let (match_idx_fn, args, inputcollid) = (a.function as u32, a.args, a.collation as u32);
            let cnst = crate::planner_maintenance::pg_syms::make_const(
                26,
                -1,
                0,
                4,
                analyzer_oid as usize,
                false,
                true,
            );
            let new_args = lappend(list_copy(args.cast()), cnst.cast());
            *out_node = make_func_expr(match_idx_fn, 16, new_args.cast(), 0, inputcollid, 0).cast();
        })
    }
}
pub(crate) unsafe fn support_make_index_cond_rs(
    req: *mut c_void,
    out_node: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::IndexCondition; request: req.cast());
            let mut eb = SiftErrBuf::default();
            check_st(a.call(&mut eb), &eb);
            let op = make_opclause(
                a.operator as u32,
                16,
                false,
                a.args.cast(),
                a.query.cast(),
                0,
                a.collation as u32,
            );
            *out_node = lappend(ptr::null_mut(), op.cast()).cast();
        })
    }
}
pub(crate) unsafe fn keyed_indexes_rs(
    root: *mut sift_abi::HostPlannerInfo,
    expr: *mut PgNode,
    oids_out: *mut u32,
    cap: c_int,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::KeyedRelation; root: root.cast(), expression: expr.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            if !a.valid {
                *n_out = 0;
                return;
            }
            let (relid, tbl_oid) = (a.relid as c_int, a.oid as u32);
            let h = relation_open(tbl_oid, ACCESS_SHARE_LOCK);
            let mut idx_oids = [0u32; 128];
            let mut il = sift_pg_base::req!(requests::ListIndexes; capacity: idx_oids.len() as i64, relation: h.cast(), indexes: (idx_oids.as_mut_ptr()).cast());
            check_st(il.call(&mut eb), &eb);
            let nidx = (il.count.max(0) as usize).min(idx_oids.len());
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
                    let mut ki = sift_pg_base::req!(requests::IndexKeys; index: idx.cast(), keys: (ks.as_mut_ptr()).cast());
                    check_st(ki.call(&mut eb), &eb);
                    let ex = ki.descriptor;
                    ChangeVarNodes(ex.cast(), 1, relid, 0);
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
    let mut a = sift_pg_base::req!(requests::Conjunction; node: n.cast());
    let mut eb = SiftErrBuf::zero();
    unsafe { check_st(a.call(&mut eb), &eb) };
    match a.kind {
        1 => {
            let list = a.args;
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
            if a.count == 1 {
                unsafe { set_opfuncid(n.cast()) };
                let mut b = sift_pg_base::req!(requests::Conjunction; node: n.cast());
                unsafe { check_st(b.call(&mut eb), &eb) };
                a.oid = b.oid;
            }
            let fid = a.oid;
            if fid != match_fn && fid != match_idx_fn {
                return false;
            }
            let arg0 = list_nth(a.args.cast(), 0);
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
pub(crate) unsafe fn call_quiet_check_rs(
    fid: u32,
    args: *mut c_void,
    query: *const sift_abi::handles::Query,
    mode_out: &mut c_int,
    q_text_out: &mut *mut c_void,
    idx_oid_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::QuietCheck; function: u64::from(fid), args: args.cast(), query: query.cast_mut().cast());
            let mut eb = SiftErrBuf::default();
            check_st(a.call(&mut eb), &eb);
            *mode_out = 0;
            if a.kind == 1 {
                let (relid, inh, is_max, varno) = (a.function as u32, a.valid, a.flag, a.count);
                let (quals, match_fn, match_idx_fn) = (a.result, a.oid, a.value);
                let mut ok = true;
                if inh {
                    let rels = find_all_inheritors(relid, ACCESS_SHARE_LOCK, ptr::null_mut());
                    let nr = list_len(rels);
                    if is_max && nr > 1 {
                        ok = false;
                    }
                    for i in 0..nr {
                        let mut o = sift_pg_base::req!(requests::ListOid; index: i as i64, list: rels.cast());
                        check_st(o.call(&mut eb), &eb);
                        let rk = get_rel_relkind(o.oid as u32) as u8;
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
            } else if a.kind == 2 {
                *mode_out = if a.valid { 1 } else { 2 };
                if !a.valid {
                    *q_text_out = pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(
                        a.function as usize,
                    ));
                    *idx_oid_out = a.oid as u32;
                }
            }
        })
    }
}
pub(crate) struct BuildParEnterSetupRsArgs<'a0, 'a1, 'a2> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) info: *mut sift_abi::PgIndexInfo,
    pub(crate) nworkers: c_int,
    pub(crate) scan_budget: usize,
    pub(crate) f21: bool,
    pub(crate) lay: *const SiftBuildParLayoutC,
    pub(crate) out_ldr: &'a0 mut *mut sift_abi::HostParallelLeader,
    pub(crate) out_shared: &'a1 mut *mut c_void,
    pub(crate) out_pcxt: &'a2 mut *mut c_void,
}
pub(crate) unsafe fn build_par_enter_setup_rs(
    BuildParEnterSetupRsArgs {
        heap,
        index,
        info,
        nworkers,
        scan_budget,
        f21,
        lay,
        out_ldr,
        out_shared,
        out_pcxt,
    }: BuildParEnterSetupRsArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut eb = SiftErrBuf::zero();
            let mut c0 = sift_pg_base::req!(requests::BuildInfo; info: info.cast());
            check_st(c0.call(&mut eb), &eb);
            let concurrent = c0.concurrent;
            let ldr = sift_par_enter(concurrent);
            let mut sz_a = requests::PartitionSize {
                ..Default::default()
            };
            check_st(sz_a.call(&mut eb), &eb);
            let part_sz = sz_a.size as usize;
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
            let mut init_a = sift_pg_base::req!(requests::InitParallel; heap: heap.cast(), index: index.cast(), leader: ldr.cast(), layout: lay.cast_mut().cast());
            init_a.budget = scan_budget as u64;
            init_a.concurrent = f21;
            init_a.leader_participates = concurrent;
            check_st(init_a.call(&mut eb), &eb);
            sift_spool_arena_init(init_a.fileset.cast(), lref.spool_budget);
            let mut sc_a = requests::ParallelScan {
                heap: heap.cast(),
                scan: ldr.cast(),
            };
            check_st(sc_a.call(&mut eb), &eb);
            if sift_par_launch(ldr, c"sift".as_ptr(), index, nworkers, ptr::null_mut()) {
                *out_ldr = ldr;
                *out_shared = init_a.shared.cast();
                *out_pcxt = init_a.scan.cast();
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
            let mut eb = SiftErrBuf::default();
            let mut a =
                sift_pg_base::req!(requests::KeyOutput; column: i64::from(col), keys: keys.cast());
            check_st(a.call(&mut eb), &eb);
            let cur = crate::index_access::host::system::bm25a_mcxt_current();
            let sc = crate::planner_maintenance::pg_syms::AllocSetContextCreateInternal(
                cur.cast(),
                c"sift build key output".as_ptr(),
                0,
                1024,
                8192,
            );
            let old = crate::host::pg_mcxt_switch(sc);
            let s = OutputFunctionCall(a.output.cast(), val as usize);
            let _ = crate::host::pg_mcxt_switch(old);
            let mut sp = sift_pg_base::req!(requests::ChunkSpace; pointer: s.cast());
            check_st(sp.call(&mut eb), &eb);
            *out_cstr = s;
            *space_out = sp.size as usize;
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
            let mut eb = SiftErrBuf::zero();
            let mut a =
                sift_pg_base::req!(requests::KeyOutput; column: i64::from(col), keys: keys.cast());
            check_st(a.call(&mut eb), &eb);
            if a.valid {
                let s = OutputFunctionCall(a.output.cast(), val as usize);
                *out = cstring_to_text(s).cast();
                crate::planner_maintenance::pg_syms::pfree(s.cast());
            } else {
                *out =
                    pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(val as usize));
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
            let mut a = sift_pg_base::req!(requests::OpenText; index: index.cast(), heap: h.cast(), analyzer: ii.cast(), keys: es.cast(), state: sl.cast(), context: an.cast());
            a.snapshot = settle;
            a.window = windowed;
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            crate::index_access::doc::sift_bm25_doc_keys(index, a.info.cast(), cur);
            *out_dt = a.slot.cast();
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
            let mut a =
                sift_pg_base::req!(requests::ParallelSize; heap: heap.cast(), leader: ldr.cast());
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            *out_scan_end = a.size as usize;
            *out_spool_ref_sz = a.offset as usize;
            sift_par_end(ldr);
        })
    }
}
