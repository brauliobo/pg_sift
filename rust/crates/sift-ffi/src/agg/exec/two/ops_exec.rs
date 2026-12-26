//! Direct Rust implementations of `sift_tgv_two_op` exec sub-ops (op 6: 18..31, op 7, 9, 11, 12).

use crate::agg::exec::abi::entry::{sift_two_fold_arm, sift_two_run_raw};
use crate::sys::runtime::cpu_api::sift_cpu;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::abi::pg_leaves::{
    c_try, fast, list_len, list_nth_ptr, mcxt_alloc, mcxt_switch, p_u64, u64_p,
};
use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::abi::state::agg_state_tail;
use crate::agg::exec::abi::win_topn::CSiftAggScanSrc;
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::two::abi::state_tail;
use crate::bm25::pg_b::pg_syms::{
    ExecEndNode, tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot,
    tuplesort_performsort, tuplesort_puttupleslot,
};
use crate::tgv_host::CTgvIo;
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::abi::pg_sys::{
        CreateTemplateTupleDesc, ExecShutdownNode, ExplainPropertyList, ExplainPropertyText,
        TTSOpsVirtual, lappend, list_concat_copy,
    },
};
use crate::{
    agg::plan::pb::exports::part2::sift_agg_star_scan_keys,
    r3_apv_ffi::core_a::group_node::{sift_agg_group_free, sift_agg_group_next},
    sys::crt::host::runtime_ext::sift_mem_allocset_create,
};

unsafe extern "C" {
    pub(crate) fn ExecIndexEvalRuntimeKeys(econtext: *mut c_void, rtkeys: *mut c_void, nrt: c_int);
    pub(crate) fn ExecGetResultType(ps: *mut c_void) -> *mut c_void;
    pub(crate) fn TupleDescCopyEntry(
        dst: *mut c_void,
        dst_att: i16,
        src: *mut c_void,
        src_att: i16,
    );
    fn ExecInitExtraTupleSlot(es: *mut c_void, td: *mut c_void, ops: *const c_void) -> *mut c_void;
    fn sift_two_stream(
        spec: *const CSiftAggSpec,
        inputs: *mut c_void,
        arms: *mut c_void,
        arm_ids: *mut c_void,
        dim: *mut c_void,
        dim_ps: *mut c_void,
        fold_cx: *mut c_void,
        hash_cx: *mut c_void,
        gcx: *mut c_void,
        desc: *mut c_void,
        hash: *mut c_void,
        streamed: *mut c_int,
    ) -> *mut c_void;
    fn sift_two_stream_cov(
        spec: *const CSiftAggSpec,
        inputs: *mut c_void,
        arms: *mut c_void,
        arm_ids: *mut c_void,
        dim: *mut c_void,
        dim_ps: *mut c_void,
        fold_cx: *mut c_void,
        hash_cx: *mut c_void,
        gcx: *mut c_void,
        desc: *mut c_void,
        hash: *mut c_void,
        fold: *mut c_void,
        cov: *mut c_void,
        streamed: *mut c_int,
    ) -> *mut c_void;
    fn sift_two_stream_can_add(
        arms: *mut c_void,
        ids: *mut c_void,
        arm: *mut c_void,
        id: c_int,
        gcx: *mut c_void,
    ) -> bool;
}

#[repr(C)]
struct CSimdCpuHead {
    active: c_int,
}

pub(crate) unsafe fn run_two_exec_direct(
    op: u32,
    s: i64,
    io: &mut CTgvIo,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftError> {
    unsafe {
        match (op, s) {
            (6, 9) => {
                let mut ds_i = [0u64; 4];
                let _ = fast(17, p_u64(io.p[0]), p_u64(ds_i.as_mut_ptr()), 0);
                let dv = u64_p::<u64>(ds_i[0]);
                let dn = u64_p::<bool>(ds_i[1]);
                let off = io.i[1] as usize;
                let nc = io.i[2] as usize;
                if !io.p[1].is_null() {
                    let _ = crate::agg::exec::abi::pg_leaves::pg_op(6, &[3, p_u64(io.p[1])])?;
                    let mut sp_i = [0u64; 4];
                    let _ = fast(17, p_u64(io.p[1]), p_u64(sp_i.as_mut_ptr()), 0);
                    let sv = u64_p::<u64>(sp_i[0]);
                    let sn = u64_p::<bool>(sp_i[1]);
                    ptr::copy_nonoverlapping(sv, dv.add(off), nc);
                    ptr::copy_nonoverlapping(sn, dn.add(off), nc);
                } else {
                    ptr::write_bytes(dv.add(off), 0, nc);
                    ptr::write_bytes(dn.add(off), 1, nc);
                }
            }
            (6, 18) => {
                io.b[0] = c_try(|| {
                    crate::agg::exec::two::direct::sift_two_hash_unique_for_exprs(
                        io.p[0].cast(),
                        io.p[1],
                        io.p[2].cast(),
                    )
                })?;
            }
            (6, 19) => run_preagg_arm(io)?,
            (6, 20) => {
                let ists = u64_p::<*mut c_void>(io.u[0]);
                let ord = io.p[2].cast::<c_int>();
                c_try(|| {
                    crate::agg::exec::two::cohorts::sift_two_run_preagg_cohorts(
                        io.p[0],
                        io.p[1],
                        ord,
                        io.i[1] as c_int,
                        io.i[2] as c_int,
                        io.p[3],
                        io.p[4].cast(),
                        io.p[5].cast(),
                        ists,
                        u64_p(io.u[1]),
                        io.b[0],
                        io.i[3] as c_int,
                        io.i[4] as c_int,
                        u64_p(io.u[2]),
                        u64_p(io.u[3]),
                        u64_p(io.u[4]),
                        u64_p(io.u[5]),
                    );
                })?;
                io.b[1] = agg_state_tail(*ists.add((*ord) as usize)).star_preopened;
            }
            (6, 21) => {
                let raises = c_try(|| {
                    crate::agg::exec::two::direct::sift_two_fold_arm_projection_raises(io.p[2])
                })?;
                io.b[0] = !raises
                    && c_try(|| {
                        sift_two_stream_can_add(
                            io.p[0],
                            io.p[1],
                            io.p[2],
                            io.i[1] as c_int,
                            io.p[3],
                        )
                    })?;
            }
            (6, 23) => run_scope_level(io)?,
            (6, 24) => {
                io.b[0] = c_try(|| {
                    crate::agg::exec::two::direct::sift_two_fold_arm_projection_raises(io.p[0])
                })?;
            }
            (6, 25) => {
                let ist = agg_state_tail(io.p[0]);
                c_try(|| {
                    crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(&raw mut ist.arm);
                })?;
            }
            (6, 26) => {
                c_try(|| sift_two_fold_arm(io.p[0].cast(), io.p[1], io.p[2]))?;
            }
            (6, 27) => {
                let st_p = state_tail(io.p[0]);
                let mut css_i = [0u64; 9];
                let _ = fast(18, p_u64(io.p[0]), p_u64(css_i.as_mut_ptr()), 0);
                let mut sl_i = [0u64; 4];
                let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
                let desc = u64_p::<c_void>(sl_i[2]);
                let (spec, inputs, arms, arm_ids, dim) =
                    (st_p.spec, st_p.inputs, io.p[1], io.p[2], io.p[3]);
                let (fcx, hcx, gcx, hash, cov) = (
                    st_p.fold_cx,
                    st_p.hash_cx,
                    st_p.gcx.cast(),
                    io.p[4],
                    io.p[5],
                );
                let streamed = &raw mut st_p.streamed;
                io.p[0] = c_try(|| {
                    if cov.is_null() {
                        sift_two_stream(
                            spec,
                            inputs,
                            arms,
                            arm_ids,
                            dim,
                            ptr::null_mut(),
                            fcx,
                            hcx,
                            gcx,
                            desc,
                            hash,
                            streamed,
                        )
                    } else {
                        sift_two_stream_cov(
                            spec,
                            inputs,
                            arms,
                            arm_ids,
                            dim,
                            ptr::null_mut(),
                            fcx,
                            hcx,
                            gcx,
                            desc,
                            hash,
                            cov,
                            ptr::null_mut(),
                            streamed,
                        )
                    }
                })?;
            }
            (6, 28) => {
                let st_p = state_tail(io.p[0]);
                let mut css_i = [0u64; 9];
                let _ = fast(18, p_u64(io.p[0]), p_u64(css_i.as_mut_ptr()), 0);
                let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
                io.p[2] = mcxt_switch(qcx).cast();
                st_p.gcx = c_try(|| {
                    sift_mem_allocset_create(qcx.cast(), c"sift agg two groups".as_ptr())
                })?
                .cast();
                let na = list_len(st_p.arms).max(0) as usize;
                st_p.arm_groups = mcxt_alloc(st_p.gcx, na * size_of::<*mut c_void>())?.cast();
            }
            (6, 29) => {
                let st_p = state_tail(io.p[0]);
                let mut css_i = [0u64; 9];
                let _ = fast(18, p_u64(io.p[0]), p_u64(css_i.as_mut_ptr()), 0);
                let mut sl_i = [0u64; 4];
                let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
                let desc = u64_p::<c_void>(sl_i[2]);
                let (dim, dim_ps) = if st_p.ndims != 0 {
                    let mut io_q = CTgvIo::default();
                    io_q.i[0] = 0;
                    io_q.p[0] = io.p[0];
                    let st = crate::tgv_host::sift_tgv_two_op(12, &raw mut io_q, eb);
                    if st != SiftStatus::Ok {
                        return Err(SiftError::from_err_buf(st, &*eb));
                    }
                    (list_nth_ptr(st_p.dims, 0), list_nth_ptr(io_q.p[1], 0))
                } else {
                    (ptr::null_mut(), ptr::null_mut())
                };
                io.p[1] = c_try(|| {
                    sift_two_stream(
                        st_p.spec,
                        st_p.inputs,
                        st_p.arms,
                        st_p.arm_id_attnos,
                        dim,
                        dim_ps,
                        st_p.fold_cx,
                        st_p.hash_cx,
                        st_p.gcx.cast(),
                        desc,
                        ptr::null_mut(),
                        &raw mut st_p.streamed,
                    )
                })?;
            }
            (6, 30) => {
                mcxt_switch(io.p[0].cast());
            }
            (6, 31) => {
                let _ = crate::agg::exec::abi::pg_leaves::plan_op(11, &[0, p_u64(io.p[0])])?;
            }
            (7, 0) => {
                let st_p = state_tail(io.p[0]);
                let mut css_i = [0u64; 9];
                let _ = fast(18, p_u64(io.p[0]), p_u64(css_i.as_mut_ptr()), 0);
                let sl = u64_p::<c_void>(css_i[1]);
                let mut sl_i = [0u64; 4];
                let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
                let (vals, nulls, td) = (
                    u64_p::<u64>(sl_i[0]),
                    u64_p::<bool>(sl_i[1]),
                    u64_p::<c_void>(sl_i[2]),
                );
                st_p.sorted = c_try(|| {
                    tuplesort_begin_heap(
                        td,
                        io.i[1] as c_int,
                        io.p[1].cast(),
                        io.p[2].cast(),
                        io.p[3].cast(),
                        io.p[4].cast(),
                        crate::pg::externs::work_mem,
                        ptr::null_mut(),
                        0,
                    )
                })?;
                for i in 0..(st_p.n_arm_groups as usize) {
                    let ag = (*st_p.arm_groups.add(i)).cast::<CSiftAggGroup>();
                    loop {
                        let _ = fast(6, css_i[1], 0, 0);
                        if !c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                            break;
                        }
                        let _ = fast(6, css_i[1], 1, 0);
                        c_try(|| tuplesort_puttupleslot(st_p.sorted, sl))?;
                    }
                }
                loop {
                    let _ = fast(6, css_i[1], 0, 0);
                    if !c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                        break;
                    }
                    let _ = fast(6, css_i[1], 1, 0);
                    c_try(|| tuplesort_puttupleslot(st_p.sorted, sl))?;
                }
                c_try(|| tuplesort_performsort(st_p.sorted))?;
            }
            (7, 1) => c_try(|| tuplesort_end(io.p[0]))?,
            (9, 7) => {
                let arm = io.p[0];
                let c0 = crate::r3_apv_ffi::core_a::ca_call(23, 0, 0, arm, ptr::null_mut())?;
                let c1 = crate::r3_apv_ffi::core_a::ca_call(23, 1, 0, arm, ptr::null_mut())?;
                let (sub, css) = if c1.w[1] == 3 {
                    // SubqueryScanState: check !sub->ss.ps.qual and subplan is CustomScanState
                    let sp = c1.p[1];
                    let has_q =
                        crate::r3_apv_ffi::core_a::ca_call(24, 0, 0, c0.p[4], ptr::null_mut())?;
                    if !sp.is_null() && has_q.p[5].is_null() {
                        let sp0 =
                            crate::r3_apv_ffi::core_a::ca_call(23, 0, 0, sp, ptr::null_mut())?;
                        let sp_p1 = crate::r3_apv_ffi::core_a::ca_call(
                            24,
                            1,
                            0,
                            sp0.p[4],
                            ptr::null_mut(),
                        )?;
                        if sp_p1.w[3] == 15 {
                            (arm, sp)
                        } else {
                            (arm, ptr::null_mut())
                        }
                    } else {
                        (arm, ptr::null_mut())
                    }
                } else {
                    let p1 =
                        crate::r3_apv_ffi::core_a::ca_call(24, 1, 0, c0.p[4], ptr::null_mut())?;
                    if p1.w[3] == 15 {
                        (ptr::null_mut(), arm)
                    } else {
                        (ptr::null_mut(), ptr::null_mut())
                    }
                };
                let ok = if !css.is_null() {
                    let cs0 = crate::r3_apv_ffi::core_a::ca_call(23, 0, 0, css, ptr::null_mut())?;
                    let cs_p0 =
                        crate::r3_apv_ffi::core_a::ca_call(24, 0, 0, cs0.p[4], ptr::null_mut())?;
                    let cs_p1 =
                        crate::r3_apv_ffi::core_a::ca_call(24, 1, 0, cs0.p[4], ptr::null_mut())?;
                    cs_p1.b[2] && cs_p0.p[5].is_null()
                } else {
                    false
                };
                io.b[0] = ok;
                if ok {
                    let ist = agg_state_tail(css);
                    let sp = ist.spec;
                    io.p[1] = sub;
                    io.p[2] = css;
                    io.i[1] = if !sp.is_null() {
                        i64::from((*sp).par_strategy)
                    } else {
                        0
                    };
                    io.i[2] = if !sp.is_null() {
                        i64::from((*sp).topk)
                    } else {
                        0
                    };
                    io.i[3] = i64::from(ist.nsources);
                    let mut flags = 0u64;
                    if ist.ran {
                        flags |= 1;
                    }
                    if ist.arm.started {
                        flags |= 2;
                    }
                    if !ist.fallback.is_null() {
                        flags |= 4;
                    }
                    if !sp.is_null() {
                        flags |= 8;
                        if !(*sp).ext.is_null() {
                            flags |= 16;
                            if (*(*sp).ext).unnest {
                                flags |= 32;
                            }
                        }
                        if (*sp).text_indexoid != 0 {
                            flags |= 64;
                        }
                        if (*sp).rows {
                            flags |= 128;
                        }
                    }
                    io.u[0] = flags;
                }
            }
            (9, 14) => {
                let st = agg_state_tail(io.p[0]);
                if !io.b[0] {
                    c_try(|| {
                        crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_clear_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                        );
                    })?;
                }
                if io.b[0] || !st.star_preopened {
                    c_try(|| crate::agg::exec::two::cohorts::sift_two_arm_star_close(io.p[0]))?;
                }
            }
            (9, 15) => {
                c_try(|| crate::agg::exec::two::cohorts::sift_two_arm_star_close(io.p[0]))?;
            }
            (10, 9) => {
                use crate::agg::exec::abi::pg_leaves::{list_nth_i32, node_fields};
                use crate::agg::exec::two::abi::CTwoPlan;
                use sift_abi::agg::SAGG_GROUPING;
                use sift_abi::pg::INT4OID;
                let t = &*io.p[0].cast::<CTwoPlan>();
                let gf = io.p[1];
                // Read GroupingFunc refs & agglevelsup via ast_bridge? Actually GroupingFunc has simple layout: Expr(4)+pad(4)+args(8)+refs(8)+cols(8)+agglevelsup(4).
                #[repr(C)]
                struct CGroupingFunc {
                    _tag: c_int,
                    args: *mut c_void,
                    refs: *mut c_void,
                    cols: *mut c_void,
                    agglevelsup: u32,
                }
                let gfp = &*gf.cast::<CGroupingFunc>();
                let nargs = list_len(gfp.refs);
                let mut ok = (nargs as usize) <= SIFT_AGG_MAX_KEYS && gfp.agglevelsup == 0;
                let mut keys = [0i32; SIFT_AGG_MAX_KEYS];
                if ok {
                    let pgc = u64_p::<c_void>(node_fields(21, t.root)?[0]);
                    let npgc = list_len(pgc);
                    for ri in 0..nargs {
                        let r = list_nth_i32(gfp.refs, ri) as u32;
                        let mut ki = -1i32;
                        for j in 0..npgc {
                            let sgc = list_nth_ptr(pgc, j);
                            let mut ca = crate::r3_apv_ffi::core_a::CoreAArgs::default();
                            ca.w[0] = 3;
                            ca.p[1] = sgc;
                            crate::r3_apv_ffi::core_a::ca_op(32, &mut ca)?;
                            if ca.w[2] == r {
                                ki = j;
                                break;
                            }
                        }
                        if ki < 0 {
                            ok = false;
                            break;
                        }
                        keys[ri as usize] = ki;
                    }
                }
                if ok {
                    let sp = &mut *t.spec;
                    let fi = sp.nfuncs as usize;
                    let func_ptr = sp
                        .func
                        .cast::<crate::agg::exec::abi::agg::CSiftAggFunc>()
                        .add(fi);
                    (*func_ptr).nargs = nargs;
                    (*func_ptr).key = keys;
                    let ai = sp.naggs as usize;
                    let call = sp.agg.add(ai);
                    *call = core::mem::zeroed();
                    (*call).kind = SAGG_GROUPING;
                    (*call).arg.attno = sp.nfuncs;
                    (*call).restype = INT4OID;
                    sp.nfuncs += 1;
                    sp.naggs += 1;
                }
                io.b[0] = ok;
            }
            (11, 0) => {
                let ist_ptr = find_arm_agg_st(io.p[0])?;
                let r = if !ist_ptr.is_null() {
                    let ist = agg_state_tail(ist_ptr);
                    if !ist.spec.is_null() {
                        (*ist.spec)
                            .route
                            .cast::<crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute>()
                    } else {
                        ptr::null()
                    }
                } else {
                    ptr::null()
                };
                let ok =
                    !r.is_null() && (!(*r).keys.is_null() || (io.b[0] && !(*r).router.is_null()));
                io.b[1] = ok;
                if ok {
                    let ist = agg_state_tail(ist_ptr);
                    let rt = &*r;
                    let relid = (*ist.spec).relid;
                    io.p[1] = r.cast_mut().cast();
                    io.u[0] = u64::from(relid);
                    io.u[1] = u64::from(if rt.summary_oid != 0 {
                        rt.summary_oid
                    } else {
                        relid
                    });
                    io.u[2] = rt.ord as u64;
                    io.u[3] = rt.kept as u64;
                    io.u[4] = rt.total as u64;
                    io.b[2] = rt.once;
                    io.b[3] = !rt.router.is_null();
                }
            }
            (11, 1) => {
                c_try(|| {
                    crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_route_explain(
                        io.p[0].cast(),
                        io.u[0] as u32,
                        io.p[1],
                    );
                })?;
            }
            (11, 2) => {
                let ist_ptr = find_arm_agg_st(io.p[0])?;
                io.b[0] = !ist_ptr.is_null();
                if !ist_ptr.is_null() {
                    let ist = agg_state_tail(ist_ptr);
                    io.p[1] = (&raw mut ist.stats).cast();
                    io.p[2] = ist.group.cast();
                    io.u[0] = u64::from(ist.star_passes);
                }
            }
            (11, 3) => {
                c_try(|| {
                    crate::r3_apv_ffi::core_a::explain_stats::sift_agg_explain(
                        io.p[0],
                        io.p[1].cast(),
                        crate::core_runtime::cpu_api::sift_simd_level_name(
                            sift_cpu.active.load(core::sync::atomic::Ordering::Relaxed),
                        ),
                        0,
                        0,
                    );
                })?;
            }
            (11, 4) => {
                let st_p = state_tail(io.p[0]);
                let es = io.p[1];
                let mut keys = ptr::null_mut();
                let mut aggs = ptr::null_mut();
                let klist = list_nth_ptr(st_p.labels, io.i[1] as c_int);
                for i in 0..list_len(klist) {
                    let sv = u64_p::<c_void>(fast(13, p_u64(list_nth_ptr(klist, i)), 0, 0));
                    keys = c_try(|| lappend(keys, sv))?;
                }
                c_try(|| {
                    crate::r3_apv_ffi::core_a::explain::sift_agg_explain_grouping(
                        st_p.spec, keys, es,
                    );
                })?;
                let cells_node = list_nth_ptr(st_p.labels, io.i[2] as c_int);
                let cells = u64_p::<c_char>(fast(13, p_u64(cells_node), 0, 0));
                if !cells.is_null() && *cells != 0 {
                    c_try(|| ExplainPropertyText(c"Intermediate Group Key".as_ptr(), cells, es))?;
                }
                let alist = list_nth_ptr(st_p.labels, io.i[3] as c_int);
                for i in 0..list_len(alist) {
                    let sv = u64_p::<c_void>(fast(13, p_u64(list_nth_ptr(alist, i)), 0, 0));
                    aggs = c_try(|| lappend(aggs, sv))?;
                }
                if !aggs.is_null() {
                    c_try(|| ExplainPropertyList(c"Aggregates".as_ptr(), aggs, es))?;
                }
            }
            (12, 2) => {
                let st_p = state_tail(io.p[0]);
                let cps = two_custom_ps(io.p[0], eb)?;
                for d in 0..(st_p.ndims as usize) {
                    let td = c_try(|| ExecGetResultType(list_nth_ptr(cps, d as c_int)))?;
                    *st_p.dim_ncols.add(d) = *(td.cast::<c_int>());
                }
            }
            (12, 3) => {
                let st_p = state_tail(io.p[0]);
                let cps = two_custom_ps(io.p[0], eb)?;
                let td = c_try(|| CreateTemplateTupleDesc((io.i[1] as c_int).max(1)))?;
                let mut att: i16 = 1;
                for d in 0..(st_p.ndims as usize) {
                    let dt = c_try(|| ExecGetResultType(list_nth_ptr(cps, d as c_int)))?;
                    let natts = *(dt.cast::<c_int>());
                    for c in 0..natts {
                        c_try(|| TupleDescCopyEntry(td, att, dt, (c + 1) as i16))?;
                        att += 1;
                    }
                }
                let _ = crate::agg::exec::abi::pg_leaves::pg_op(13, &[0, p_u64(td)])?;
                st_p.dim_slot =
                    c_try(|| ExecInitExtraTupleSlot(io.p[1], td, &raw const TTSOpsVirtual))?;
            }
            (12, 5) => run_two_next_row(io)?,
            (12, 7) => {
                let st_p = state_tail(io.p[0]);
                let cps = two_custom_ps(io.p[0], eb)?;
                let all = c_try(|| list_concat_copy(st_p.arms, cps))?;
                for i in 0..list_len(all) {
                    let arm = list_nth_ptr(all, i);
                    c_try(|| ExecEndNode(arm))?;
                }
            }
            (12, 8) => {
                let st_p = state_tail(io.p[0]);
                for i in 0..list_len(st_p.arms) {
                    let arm = list_nth_ptr(st_p.arms, i);
                    c_try(|| ExecShutdownNode(arm))?;
                }
            }
            (12, 9) => {
                let st_p = state_tail(io.p[0]);
                let ps = u64_p::<c_void>(fast(15, 4, p_u64(io.p[0]), 0));
                for i in 0..list_len(st_p.arms) {
                    let arm = list_nth_ptr(st_p.arms, i);
                    c_try(|| crate::ile_ffi::keys_src::sift_agg_rescan_child(ps, arm))?;
                }
                let _ = crate::agg::exec::abi::pg_leaves::pg_op(11, &[p_u64(io.p[0])])?;
            }
            _ => {}
        }
        Ok(())
    }
}

unsafe fn find_arm_agg_st(mut p: *mut c_void) -> Result<*mut c_void, SiftError> {
    while !p.is_null() {
        let c1 = crate::r3_apv_ffi::core_a::ca_call(23, 1, 0, p, ptr::null_mut())?;
        if c1.w[1] == 3 {
            // SubqueryScanState
            p = c1.p[1];
            continue;
        }
        let c0 = crate::r3_apv_ffi::core_a::ca_call(23, 0, 0, p, ptr::null_mut())?;
        let p1 = crate::r3_apv_ffi::core_a::ca_call(24, 1, 0, c0.p[4], ptr::null_mut())?;
        // Limit(w3==7) or Sort/IncrementalSort(w3==8 && w4==3) -> outerPlanState(p)
        // Check Limit(7) or Sort/IncrementalSort via node_tag or ca_op(24, w0=0)->b[3] (Sort/IncrementalSort/Gather/GatherMerge)
        if p1.w[3] == 7 || (p1.w[3] == 8 && p1.w[4] == 3) {
            p = c0.p[2];
            continue;
        }
        // IncrementalSort: w3==8, w4==0, check nodeTag via ca_op(24, 0).b[3] (true for Sort/IncrementalSort/Gather/GatherMerge; Gather/GatherMerge have w3==17 or 8)
        if p1.w[3] == 8 && p1.w[4] == 0 {
            let p0 = crate::r3_apv_ffi::core_a::ca_call(24, 0, 0, c0.p[4], ptr::null_mut())?;
            if p0.b[3] {
                p = c0.p[2];
                continue;
            }
        }
        if p1.w[3] == 15 && p1.b[2] {
            return Ok(p);
        }
        return Ok(ptr::null_mut());
    }
    Ok(ptr::null_mut())
}

unsafe fn two_custom_ps(
    st_ptr: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftError> {
    let mut io_q = CTgvIo::default();
    io_q.i[0] = 0;
    io_q.p[0] = st_ptr;
    let st = unsafe { crate::tgv_host::sift_tgv_two_op(12, &raw mut io_q, eb) };
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, unsafe { &*eb }));
    }
    Ok(io_q.p[1])
}

unsafe fn run_preagg_arm(io: &mut CTgvIo) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(io.p[0]);
        let mut es_info = [0u64; 2];
        let _ = fast(24, p_u64(io.p[1]), p_u64(es_info.as_mut_ptr()), 0);
        let snap = u64_p::<c_void>(es_info[0]);
        let (sub, css) = (io.p[2], io.p[3]);
        let ist = agg_state_tail(io.p[4]);
        let os = io.p[5].cast::<CSiftAggSpec>();
        let (pl, hash, fold) = (
            u64_p::<c_void>(io.u[0]),
            u64_p::<c_void>(io.u[1]),
            u64_p::<c_void>(io.u[2]),
        );
        let gr0 = ist.stats.grans_preagg;
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(css), p_u64(css_i.as_mut_ptr()), 0);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let (desc, ectx) = (u64_p::<c_void>(sl_i[2]), u64_p::<c_void>(css_i[3]));
        io.b[1] = true;
        for k in 0..(ist.nsources as usize) {
            let src = &mut *ist.sources.add(k);
            let icx = c_try(|| {
                sift_mem_allocset_create(st_p.gcx.cast(), c"sift agg two inner fallback".as_ptr())
            })?;
            let old = mcxt_switch(icx.cast());
            let ig = match c_try(|| {
                crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new(
                    src.spec.cast(),
                    icx.cast(),
                    desc,
                )
            }) {
                Ok(g) => g.cast::<CSiftAggGroup>(),
                Err(e) => {
                    mcxt_switch(old);
                    let _ = c_try(|| MemoryContextDelete(icx.cast()));
                    return Err(e);
                }
            };
            let mut uf = false;
            let mut keys = src.keys;
            let mut nk = src.nkeys;
            let mut bi = false;
            let body_res = (|| -> Result<(), SiftError> {
                if src.nrt > 0 {
                    c_try(|| ExecIndexEvalRuntimeKeys(ectx, src.rtkeys, src.nrt))?;
                }
                if !ist.star.is_null() && !src.index.is_null() {
                    let in_max = (*(*src.ops).zone).in_keys_max;
                    keys = c_try(|| {
                        sift_agg_star_scan_keys(
                            ist.star,
                            src.index,
                            src.keys,
                            0,
                            in_max,
                            (&raw mut nk).cast(),
                        )
                    })?;
                }
                let f: unsafe extern "C" fn(
                    *const CSiftAggSpec,
                    *mut c_void,
                    *const c_void,
                    *const CSiftAggSpec,
                    *mut CSiftAggGroup,
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    c_int,
                    *mut c_void,
                    *const c_void,
                    *mut CSiftAggScanStats,
                    *mut c_void,
                    *mut bool,
                ) -> bool =
                    crate::agg::exec::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_two_level);
                let fg = crate::agg::exec::two::fold::sift_two_fold_group(fold.cast());
                let ok = c_try(|| {
                    f(
                        os,
                        fg,
                        pl,
                        src.spec,
                        ig,
                        src.heap,
                        src.index,
                        keys,
                        nk,
                        snap,
                        src.router,
                        &raw mut ist.stats,
                        ist.star,
                        &raw mut uf,
                    )
                })?;
                if !ok {
                    if io.b[0] && k == 0 && ist.stats.grans_preagg == gr0 && !uf {
                        if st_p.fallback_reason.is_null() {
                            st_p.fallback_reason =
                                c"single-arm preagg bailed before any granule".as_ptr();
                        }
                        bi = true;
                    } else {
                        if st_p.fallback_reason.is_null() {
                            st_p.fallback_reason = c"single-arm preagg fell back to raw".as_ptr();
                        }
                        c_try(|| {
                            sift_two_run_raw(
                                io.p[4],
                                (src as *mut CSiftAggScanSrc).cast(),
                                ig.cast(),
                                keys,
                                nk,
                                snap,
                            );
                        })?;
                        uf = true;
                    }
                }
                if uf {
                    c_try(|| {
                        crate::agg::exec::two::exec::sift_two_drain_inner_group(
                            io.p[0],
                            sub,
                            css,
                            ig.cast(),
                            hash.cast(),
                            fold.cast(),
                        );
                    })?;
                }
                Ok(())
            })();
            mcxt_switch(old);
            let _ = c_try(|| {
                crate::agg::exec::two::exec::sift_two_note_inner_group(io.p[0], ig.cast());
                sift_agg_group_free(ig);
                MemoryContextDelete(icx.cast());
            });
            body_res?;
            if bi {
                io.b[1] = false;
                break;
            }
        }
        if io.b[1] {
            c_try(|| {
                crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(&raw mut ist.arm);
            })?;
            st_p.preagg_grans += ist.stats.grans_preagg.wrapping_sub(gr0);
            st_p.stored_preagg_arms += i32::from(ist.stats.derived_preagg_used);
        }
        Ok(())
    }
}

unsafe fn run_scope_level(io: &mut CTgvIo) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(io.p[0]);
        let ist = agg_state_tail(io.p[2]);
        let css = io.p[3];
        io.b[0] = false;
        if ist.nsources != 1 || (*ist.spec).route.is_null() {
            return Ok(());
        }
        let src = &*ist.sources;
        let f_ptr = (*(*src.ops).jsonb).two_scope_level;
        if f_ptr.is_null() {
            return Ok(());
        }
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(css), p_u64(css_i.as_mut_ptr()), 0);
        if src.nrt > 0 {
            c_try(|| ExecIndexEvalRuntimeKeys(u64_p(css_i[3]), src.rtkeys, src.nrt))?;
        }
        let mut es_info = [0u64; 2];
        let _ = fast(24, p_u64(io.p[1]), p_u64(es_info.as_mut_ptr()), 0);
        let arm_desc = c_try(|| ExecGetResultType(u64_p(io.u[2])))?;
        let mut delta = false;
        let f: unsafe extern "C" fn(
            *const CSiftAggSpec,
            *mut CSiftAggGroup,
            *const c_void,
            *const CSiftAggSpec,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            c_int,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut bool,
        ) -> bool = crate::agg::exec::abi::pg_leaves::fn_ptr(f_ptr);
        let ps = u64_p::<c_void>(fast(15, 4, p_u64(css), 0));
        if c_try(|| {
            f(
                io.p[4].cast(),
                io.p[5].cast(),
                u64_p(io.u[0]),
                src.spec,
                ps,
                src.heap,
                src.index,
                src.keys,
                src.nkeys,
                u64_p(es_info[0]),
                ist.star,
                u64_p(io.u[1]),
                arm_desc,
                &raw mut delta,
            )
        })? {
            c_try(|| {
                crate::plan_pg_ffi::plan_fuse_scope::sift_agg_fuse_detach(&raw mut ist.arm);
            })?;
            st_p.scope_served = true;
            st_p.scope_dirty |= delta;
            io.b[0] = true;
        }
        Ok(())
    }
}

unsafe fn run_two_next_row(io: &mut CTgvIo) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(io.p[0]);
        let mut css_i = [0u64; 9];
        let _ = fast(18, p_u64(io.p[0]), p_u64(css_i.as_mut_ptr()), 0);
        let sl = u64_p::<c_void>(css_i[1]);
        let mut sl_i = [0u64; 4];
        let _ = fast(17, css_i[1], p_u64(sl_i.as_mut_ptr()), 0);
        let (vals, nulls) = (u64_p::<u64>(sl_i[0]), u64_p::<bool>(sl_i[1]));
        let _ = fast(6, css_i[1], 0, 0);
        let mut ca_ec = crate::r3_apv_ffi::core_a::CoreAArgs::default();
        ca_ec.w[0] = 8;
        ca_ec.s[0] = 2;
        ca_ec.p[1] = u64_p(css_i[2]);
        ca_ec.p[2] = sl;
        ca_ec.p[3] = u64_p(css_i[3]);
        crate::r3_apv_ffi::core_a::ca_op(32, &mut ca_ec)?;
        mcxt_switch(ca_ec.p[6].cast());
        if !st_p.sorted.is_null() {
            let got = c_try(|| {
                tuplesort_gettupleslot(st_p.sorted, true, false, st_p.sorted_slot, ptr::null_mut())
            })?;
            io.p[1] = if got {
                let _ = crate::agg::exec::abi::pg_leaves::pg_op(
                    6,
                    &[0, p_u64(sl), p_u64(st_p.sorted_slot)],
                )?;
                sl
            } else {
                ptr::null_mut()
            };
        } else {
            while st_p.arm_group_at < st_p.n_arm_groups {
                let ag = (*st_p.arm_groups.add(st_p.arm_group_at as usize)).cast::<CSiftAggGroup>();
                if c_try(|| sift_agg_group_next(ag, vals.cast(), nulls))? {
                    let _ = fast(6, css_i[1], 1, 0);
                    io.p[1] = sl;
                    return Ok(());
                }
                st_p.arm_group_at += 1;
            }
            if c_try(|| sift_agg_group_next(st_p.group.cast(), vals.cast(), nulls))? {
                let _ = fast(6, css_i[1], 1, 0);
                io.p[1] = sl;
            } else {
                io.p[1] = ptr::null_mut();
            }
        }
        Ok(())
    }
}
