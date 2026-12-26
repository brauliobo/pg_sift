//! Second half of Slice A Core Rust orchestration (split from `core_exec.rs`
//! to stay well under the 1,000 LOC limit).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::host::r3_host_mcxt_reset;
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::{
    Bm25aCall, Bm25aIndexInfo, bm25a_check_interrupts_try, bm25a_ereport_try, bm25a_index_info,
    bm25a_leaf_sys,
};
use crate::bm25::pg_a::host_b::{bm25a_leaf_build, bm25a_leaf_ranges};
use crate::bm25::pg_a::host_doc::bm25a_leaf_doc;
use crate::bm25::pg_a::host_funcs::bm25a_leaf_funcs;
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, ChangeVarNodes, ExecDropSingleTupleTableSlot, FreeExecutorState,
    MemoryContextAllocZero, MemoryContextDelete, OutputFunctionCall, PopActiveSnapshot,
    RELKIND_HAS_STORAGE_I, cstring_to_text, find_all_inheritors, fmgr_info_cxt, get_rel_relkind,
    getTypeOutputInfo, index_close, index_open, lappend, list_copy, make_opclause, makeConst,
    makeFuncExpr, palloc, pg_detoast_datum_packed, pull_vars_of_level, relation_close,
    relation_open, set_opfuncid, shm_mq_attach, shm_mq_create, shm_mq_detach, shm_mq_receive,
    shm_mq_send, shm_mq_set_receiver, shm_mq_set_sender, sift_spool_arena_init, table_close,
    table_open, table_slot_create, try_index_open, tuplestore_putvalues,
};
use crate::bm25::pg_b::plan_ast::{list_len, list_nth, node_inspect};
use crate::bm25::pg_build_plan::SiftBuildParLayoutC;
use crate::bm25::pg_misc_api::sift_estimate_cached;
use crate::r3_core_ffi::crt::worker_par::{
    sift_par_end, sift_par_enter, sift_par_launch, sift_par_setup,
};

pub(crate) unsafe fn unique_make_tid_list_rs(
    keys: *const u64,
    n: usize,
    out_list: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut out = ptr::null_mut();
            for i in 0..n {
                let k = *keys.add(i);
                let blk = (k >> 16) as u32;
                let off = (k & 0xFFFF) as u16;
                let t = palloc(6).cast::<u16>();
                *t.add(0) = (blk >> 16) as u16;
                *t.add(1) = (blk & 0xFFFF) as u16;
                *t.add(2) = off;
                out = lappend(out, t.cast());
            }
            *out_list = out;
        })
    }
}

pub(crate) unsafe fn type_outfn_setup_rs(
    typid: u32,
    mcxt: *mut c_void,
    out_finfo: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let fi = MemoryContextAllocZero(mcxt, 64);
            let (mut of, mut iv) = (0u32, false);
            getTypeOutputInfo(typid, &mut of, &mut iv);
            fmgr_info_cxt(of, fi, mcxt);
            *out_finfo = fi;
        })
    }
}

pub(crate) unsafe fn outfn_call_rs(
    finfo: *mut c_void,
    val: u64,
    out_cstr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            *out_cstr = OutputFunctionCall(finfo, val as usize);
        })
    }
}

pub(crate) unsafe fn match_selectivity_rs(
    root: *mut c_void,
    rel: *mut c_void,
    expr: *mut c_void,
    query: *mut c_void,
    named_oid: u32,
    has_named: bool,
    sel_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut oids = [0u32; 64];
    let mut a = Bm25aCall::default();
    a.p[0] = root;
    a.p[1] = rel;
    a.p[2] = expr;
    a.p[3] = oids.as_mut_ptr().cast();
    a.i[0] = oids.len() as i64;
    let st = unsafe { bm25a_leaf_funcs(12, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = (a.i[1].max(0) as usize).min(oids.len());
    let rel_tuples = a.f[0];
    let mut sel = 0.05f64;
    if n > 0 {
        oids[..n].sort_unstable();
        let st2 = unsafe {
            guarded_status(err, || {
                let mut an = named_oid;
                if !has_named {
                    let mut dflt = false;
                    for &oid in &oids[..n] {
                        dflt |= crate::bm25::pg_a::funcs::sift_index_serves(oid, 0);
                    }
                    an = if !dflt { oids[0] } else { 0 };
                }
                for &oid in &oids[..n] {
                    if !crate::bm25::pg_a::funcs::sift_index_serves(oid, an) {
                        continue;
                    }
                    let idx = index_open(oid, ACCESS_SHARE_LOCK);
                    let mut info = Bm25aIndexInfo::default();
                    bm25a_index_info(idx, &mut info);
                    if info.relkind != RELKIND_HAS_STORAGE_I {
                        index_close(idx, ACCESS_SHARE_LOCK);
                        continue;
                    }
                    let mut qt = query;
                    let mut est = crate::bm25::eval_api::CSiftEstimate::default();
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
            })
        };
        if st2 != SiftStatus::Ok {
            return st2;
        }
    }
    unsafe { *sel_out = sel };
    SiftStatus::Ok
}

pub(crate) unsafe fn build_info_srf_rs(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = fcinfo;
    let st = unsafe { bm25a_leaf_funcs(21, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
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
    let mut a = Bm25aCall::default();
    a.p[0] = dt;
    let st = unsafe { bm25a_leaf_doc(21, &mut a, err) };
    if st == SiftStatus::Ok && !a.p[2].is_null() {
        unsafe { r3_host_mcxt_reset(a.p[2]) };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn shm_mq_op_rs(
    sub: i64,
    sh: *mut c_void,
    p1: *mut c_void,
    i1: i64,
    u0: u64,
    out_p: *mut *mut c_void,
    out_u: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            if sub == 0 || sub == 1 {
                let mut a = Bm25aCall::default();
                a.i[0] = sub;
                a.i[1] = i1;
                a.p[0] = sh;
                a.p[1] = p1;
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_ranges(12, &mut a, &mut eb), &eb);
                let (rq, myproc, seg, hdl, qbytes) =
                    (a.p[2], a.p[3], a.p[4], a.p[5], a.u[0] as usize);
                let mq = if sub == 0 {
                    let m = shm_mq_create(rq, qbytes);
                    shm_mq_set_receiver(m, myproc);
                    m
                } else {
                    shm_mq_set_sender(rq, myproc);
                    rq
                };
                *out_p = shm_mq_attach(mq, seg, hdl);
            } else if sub == 2 {
                let rc = shm_mq_send(sh, u0 as usize, p1, false, true);
                if rc != 0 {
                    let mut eb = SiftErrBuf::zeroed();
                    check_st(
                        bm25a_ereport_try(
                            0,
                            c"posting range receiver detached".as_ptr(),
                            ptr::null(),
                            ptr::null(),
                            &mut eb,
                        ),
                        &eb,
                    );
                }
            } else if sub == 3 {
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_check_interrupts_try(&mut eb), &eb);
                let mut n = 0usize;
                let mut ch = ptr::null_mut();
                let rc = shm_mq_receive(sh, &mut n, &mut ch, false);
                if rc != 0 {
                    let mut eb2 = SiftErrBuf::zeroed();
                    check_st(
                        bm25a_ereport_try(
                            0,
                            c"posting range sender detached".as_ptr(),
                            ptr::null(),
                            ptr::null(),
                            &mut eb2,
                        ),
                        &eb2,
                    );
                }
                *out_p = ch;
                *out_u = n as u64;
            } else if sub == 4 {
                shm_mq_detach(sh);
            }
        })
    }
}

pub(crate) unsafe fn build_wt_begin_rs(
    index: *mut c_void,
    init_only: bool,
    bulk_pages_bytes: usize,
    analyzer_hash: u32,
    analyzer_cfg: *const c_char,
    out_wt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = index;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(24, &mut a, &mut eb), &eb);
            let opts = a.p[1];
            let wt = crate::r3_core_ffi::crt::io_stream::sift_wt_begin(
                index,
                if init_only { 2 } else { 0 },
            );
            if !init_only {
                crate::r3_core_ffi::crt::io_stream::sift_wt_bulk_pages(wt, bulk_pages_bytes);
            }
            crate::r3_core_ffi::crt::io_stream::sift_store_init_meta(
                wt,
                opts,
                analyzer_hash,
                analyzer_cfg,
            );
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
    out_tr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            if op == 0 && !arg2.is_null() {
                let tr = MemoryContextAllocZero(arg1, 256);
                crate::r3_core_ffi::memtrack::sift_mem_init_sub(
                    tr.cast(),
                    arg2,
                    arg1,
                    false,
                    budget,
                );
                if !out_tr.is_null() {
                    *out_tr = tr;
                }
            } else if op == 1 && !arg1.is_null() {
                #[cfg(feature = "testing")]
                crate::r3_core_ffi::core_test::mem_leak::sift_mem_assert_within(arg1);
            } else {
                #[cfg(feature = "testing")]
                match op {
                    0 => crate::bm25::pg_b::exports_plan::mem_watch(arg1),
                    2 => crate::bm25::pg_b::exports_plan::mem_clear(),
                    3 => crate::bm25::pg_b::exports_plan::mem_track(arg1, slot),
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
    cxt: *mut c_void,
    st_out: *mut *mut c_void,
    errctx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = scan;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_sys(58, &mut a, &mut eb), &eb);
            let idx = a.p[1];
            let ec = MemoryContextAllocZero(
                cxt,
                core::mem::size_of::<crate::r3_core_ffi::errctx_extlock::CErrCtx>(),
            );
            let is = crate::bm25::eval_api::sift_state_open(idx, cxt);
            let mut m = Bm25aCall::default();
            m.p[0] = is.cast();
            check_st(bm25a_leaf_sys(59, &mut m, &mut eb), &eb);
            let flags = m.u[0] as u32;
            let relid = m.u[1] as u32;
            crate::r3_ajsp_ffi::quar_pg_ops::sift_quarantine_net(idx, flags);
            crate::r3_core_ffi::errctx_extlock::sift_errctx_push(ec.cast(), relid);
            *st_out = is.cast();
            *errctx_out = ec;
        })
    }
}

pub(crate) unsafe fn doctext_close_rs(dt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = dt;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(20, &mut a, &mut eb), &eb);
            if a.b[0] {
                PopActiveSnapshot();
            }
            if !a.p[1].is_null() {
                MemoryContextDelete(a.p[1]);
            }
            ExecDropSingleTupleTableSlot(a.p[2]);
            FreeExecutorState(a.p[3]);
            table_close(a.p[4], ACCESS_SHARE_LOCK);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn attr_src_alloc_rs(
    wt: *mut c_void,
    mcxt: *mut c_void,
    heap_out: *mut *mut c_void,
    slot_out: *mut *mut c_void,
    attnos_out: *mut i16,
    types_out: *mut u32,
    ncols_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let idx = crate::r3_core_ffi::crt::io_stream::sift_wt_index(wt);
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(idx, &mut info);
            let nc = (info.natts - info.nkeyatts).clamp(0, 8);
            *ncols_out = nc;
            if nc > 0 {
                let h = table_open(info.heap_relid, ACCESS_SHARE_LOCK);
                let mut a = Bm25aCall::default();
                a.p = [
                    idx,
                    h,
                    attnos_out.cast(),
                    types_out.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
                a.i[0] = i64::from(info.nkeyatts);
                a.i[1] = i64::from(nc);
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_doc(8, &mut a, &mut eb), &eb);
                let sl = if !a.b[0] {
                    let old = crate::bm25::host::r3_host_mcxt_switch(mcxt);
                    let s = table_slot_create(h, ptr::null_mut());
                    let _ = crate::bm25::host::r3_host_mcxt_switch(old);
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
    out_node: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = req;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(17, &mut a, &mut eb), &eb);
            let (match_idx_fn, args, inputcollid) = (a.u[0] as u32, a.p[1], a.u[1] as u32);
            let cnst = makeConst(26, -1, 0, 4, analyzer_oid as usize, false, true);
            let new_args = lappend(list_copy(args), cnst);
            *out_node = makeFuncExpr(match_idx_fn, 16, new_args, 0, inputcollid, 0);
        })
    }
}

pub(crate) unsafe fn support_make_index_cond_rs(
    req: *mut c_void,
    out_node: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = req;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(18, &mut a, &mut eb), &eb);
            let op = make_opclause(a.u[0] as u32, 16, false, a.p[1], a.p[2], 0, a.u[1] as u32);
            *out_node = lappend(ptr::null_mut(), op);
        })
    }
}

pub(crate) unsafe fn keyed_indexes_rs(
    root: *mut c_void,
    expr: *mut c_void,
    oids_out: *mut u32,
    cap: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = root;
            a.p[1] = expr;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(16, &mut a, &mut eb), &eb);
            if !a.b[0] {
                *n_out = 0;
                return;
            }
            let (relid, tbl_oid) = (a.i[0] as c_int, a.u[0] as u32);
            let h = relation_open(tbl_oid, ACCESS_SHARE_LOCK);
            let mut idx_oids = [0u32; 128];
            let mut il = Bm25aCall::default();
            il.p[0] = h;
            il.p[1] = idx_oids.as_mut_ptr().cast();
            il.i[0] = idx_oids.len() as i64;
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
                    let mut ki = Bm25aCall::default();
                    ki.p[0] = idx;
                    ki.p[1] = ks.as_mut_ptr().cast();
                    check_st(bm25a_leaf_funcs(23, &mut ki, &mut eb), &eb);
                    let ex = ki.p[2];
                    ChangeVarNodes(ex, 1, relid, 0);
                    if crate::bm25::pg_b::exports_plan::sift_key_is_whole(
                        info.nkeyatts,
                        ks.as_ptr().cast(),
                        ex,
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
    n: *mut c_void,
    varno: i64,
    match_fn: u64,
    match_idx_fn: u64,
) -> bool {
    if n.is_null() {
        return false;
    }
    let mut a = Bm25aCall::default();
    a.p[0] = n;
    let mut eb = SiftErrBuf::zeroed();
    unsafe { check_st(bm25a_leaf_funcs(24, &mut a, &mut eb), &eb) };
    match a.i[0] {
        1 => {
            let list = a.p[1];
            let len = list_len(list).unwrap_or(0);
            for i in 0..len {
                if let Ok(elem) = list_nth(list, i)
                    && unsafe { conjunct_matches_rs(elem, varno, match_fn, match_idx_fn) }
                {
                    return true;
                }
            }
            false
        }
        2 => {
            if a.i[1] == 1 {
                unsafe { set_opfuncid(n) };
                let mut b = Bm25aCall::default();
                b.p[0] = n;
                unsafe { check_st(bm25a_leaf_funcs(24, &mut b, &mut eb), &eb) };
                a.u[0] = b.u[0];
            }
            let fid = a.u[0];
            if fid != match_fn && fid != match_idx_fn {
                return false;
            }
            let arg0 = match list_nth(a.p[1], 0) {
                Ok(v) => v,
                Err(_) => return false,
            };
            let vars = unsafe { pull_vars_of_level(arg0, 0) };
            let nv = list_len(vars).unwrap_or(0);
            if nv == 0 {
                return false;
            }
            for i in 0..nv {
                if let Ok(v) = list_nth(vars, i)
                    && let Ok(vi) = node_inspect(v)
                    && vi.i[2] != varno
                {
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
    mode_out: *mut c_int,
    q_text_out: *mut *mut c_void,
    idx_oid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.u[0] = u64::from(fid);
            a.p[0] = args;
            a.p[1] = query.cast_mut();
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_funcs(11, &mut a, &mut eb), &eb);
            *mode_out = 0;
            if a.i[0] == 1 {
                let (relid, inh, is_max, varno) = (a.u[0] as u32, a.b[0], a.b[1], a.i[1]);
                let (quals, match_fn, match_idx_fn) = (a.p[2], a.u[1], a.u[2]);
                let mut ok = true;
                if inh {
                    let rels = find_all_inheritors(relid, ACCESS_SHARE_LOCK, ptr::null_mut());
                    let nr = list_len(rels).unwrap_or(0);
                    if is_max && nr > 1 {
                        ok = false;
                    }
                    for i in 0..nr {
                        let mut o = Bm25aCall::default();
                        o.p[0] = rels;
                        o.i[0] = i as i64;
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
                if ok && conjunct_matches_rs(quals, varno, match_fn, match_idx_fn) {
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
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    nworkers: c_int,
    scan_budget: usize,
    f21: bool,
    lay: *const SiftBuildParLayoutC,
    out_ldr: *mut *mut c_void,
    out_shared: *mut *mut c_void,
    out_pcxt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut c0 = Bm25aCall::default();
            c0.p[0] = info;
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
            let mut init_a = Bm25aCall::default();
            init_a.p = [
                heap,
                index,
                ldr,
                lay.cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            init_a.u[0] = scan_budget as u64;
            init_a.b[0] = f21;
            init_a.b[1] = concurrent;
            check_st(bm25a_leaf_build(36, &mut init_a, &mut eb), &eb);
            sift_spool_arena_init(init_a.p[6], lref.spool_budget);
            let mut sc_a = Bm25aCall::default();
            sc_a.p[0] = heap;
            sc_a.p[1] = ldr;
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
    out_cstr: *mut *mut c_char,
    space_out: *mut usize,
    scratch_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = keys;
            a.i[0] = i64::from(col);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(2, &mut a, &mut eb), &eb);
            let cur = crate::bm25::pg_a::host_a::bm25a_mcxt_current();
            let sc = crate::bm25::pg_b::pg_syms::AllocSetContextCreateInternal(
                cur,
                c"sift build key output".as_ptr(),
                0,
                1024,
                8192,
            );
            let old = crate::bm25::host::r3_host_mcxt_switch(sc);
            let s = OutputFunctionCall(a.p[1], val as usize);
            let _ = crate::bm25::host::r3_host_mcxt_switch(old);
            let mut sp = Bm25aCall::default();
            sp.p[0] = s.cast();
            check_st(
                crate::bm25::pg_a::host_b::bm25a_leaf_extract(8, &mut sp, &mut eb),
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
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = keys;
            a.i[0] = i64::from(col);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(2, &mut a, &mut eb), &eb);
            if a.b[0] {
                let s = OutputFunctionCall(a.p[1], val as usize);
                *out = cstring_to_text(s);
                crate::bm25::pg_b::pg_syms::pfree(s.cast());
            } else {
                *out = pg_detoast_datum_packed(val as usize as *mut c_void);
            }
        })
    }
}

pub(crate) unsafe fn doctext_open_rs(
    index: *mut c_void,
    cfg: *const crate::bm25_engine::SiftAnalyzerConfig,
    settle: bool,
    windowed: bool,
    out_dt: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(index, &mut info);
            let h = table_open(info.heap_relid, ACCESS_SHARE_LOCK);
            let ii = crate::bm25::pg_b::pg_syms::BuildIndexInfo(index);
            let es = crate::bm25::pg_b::pg_syms::CreateExecutorState();
            let sl = table_slot_create(h, ptr::null_mut());
            let cur = crate::bm25::pg_a::host_a::bm25a_mcxt_current();
            let an = crate::bm25_engine::analyze_api::sift_analyzer_create(cfg, cur);
            crate::bm25_engine::analyze::sift_analyzer_set_positions(an, true);
            let mut a = Bm25aCall::default();
            a.p = [
                index,
                h,
                ii,
                es,
                sl,
                an.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            a.b[0] = settle;
            a.b[1] = windowed;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(19, &mut a, &mut eb), &eb);
            crate::bm25::pg_a::doc::sift_bm25_doc_keys(index, a.p[7], cur);
            *out_dt = a.p[6];
        })
    }
}

pub(crate) unsafe fn build_par_scan_end_rs(
    heap: *mut c_void,
    concurrent: bool,
    out_scan_end: *mut usize,
    out_spool_ref_sz: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let ldr = sift_par_enter(concurrent);
            let mut a = Bm25aCall::default();
            a.p[0] = heap;
            a.p[1] = ldr;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(37, &mut a, &mut eb), &eb);
            *out_scan_end = a.u[0] as usize;
            *out_spool_ref_sz = a.u[1] as usize;
            sift_par_end(ldr);
        })
    }
}
