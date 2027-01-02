use super::{host_call, host_run, mut_raw, opt_mut_raw, opt_raw, opt_slice_raw, pg_safe_fns, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::{
    CSiftAggCol, CSiftAggInCol, CSiftColPrune, CSiftUnLayout, CUNodeInfo, CUnLeaves, CUnRun,
};
use crate::host::{pg_mcxt_current, pg_mcxt_parent};
use crate::shared::{
    CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, CSiftBatchSel, CSiftUnEmit, CSiftVec,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr::{self, NonNull};
use leaf::custom_scan as scan;
use sift_abi::{HostMemCtx, HostPendingIndex, HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pg_safe_fns! {
pub(crate) fn u_pg_node_unpack(n: Option<&sift_abi::PgNode>, strip_relabel: bool, o: &mut CUNodeInfo) {
    *o = sift_pg_base::zero::FromZeros::new_zeroed();
    let a = { node_view(n, strip_relabel) };
    let ov = &mut *o;
    ov.kind = a.kind;
    let (o1, o2, i1, i2, b1, p1, p2) = match a.kind {
        1 => (a.type_id, 0, a.varno, a.attno, a.levels_up == 0, ptr::null_mut(), ptr::null_mut()),
        2 => {
            ov.oid = a.type_id;
            ov.b1 = a.is_null;
            ov.val = a.value as usize;
            return;
        }
        3 => (a.operator_id, a.function_id, a.count, a.collation as c_int, false, a.args, a.second),
        4 => (a.function_id, 0, a.count, 0, false, a.args, ptr::null_mut()),
        5 => (0, 0, a.test_kind, 0, a.row_test, a.args, ptr::null_mut()),
        6 => (0, 0, a.bool_op, a.count, false, a.args, ptr::null_mut()),
        7 => (a.operator_id, a.collation, a.count, 0, a.use_or, a.args, ptr::null_mut()),
        8 => (0, 0, a.count, 0, false, a.args, a.first),
        9 => (a.type_id, 0, a.param_kind, a.param_id, false, ptr::null_mut(), ptr::null_mut()),
        _ => return,
    };
    ov.oid = o1;
    ov.oid2 = o2;
    ov.i1 = i1;
    ov.i2 = i2;
    ov.b1 = b1;
    ov.p1 = p1;
    ov.p2 = p2;
}
pub(crate) fn u_pg_const_extract(
    c: Option<&sift_abi::PgNode>,
    kind: c_int,
    sp: &mut *const c_char,
    slen: &mut u32,
    im: &mut i32,
    id: &mut i32,
    it: &mut i64,
    fin: &mut bool,
) {
            let nu = node_view(c, false);
        if kind == 0 {
            let text = leaf::primitives::AggJsonTextUnambiguous::new(4, nu.value, false).query();
            *sp = text.arg0.cast();
            *slen = text.oid0;
        } else {
            let interval = leaf::primitives::ReadInterval::new(nu.value).query();
            *fin = interval.finite;
            *im = interval.months;
            *id = interval.days;
            *it = interval.time;
        }

}
pub(crate) fn u_pg_mcxt_ctx(cx: Option<&HostMemCtx>, op: c_int) -> *mut HostMemCtx {
            match op {
            0 => pg_mcxt_parent(opt_raw(cx)),
            _ => pg_mcxt_current(),
        }

}
pub(crate) fn u_pg_globals(wm_kb: &mut u64, hm_bytes: &mut u64, exact_f: &mut bool) {
    let a = { leaf::primitives::Catalog230::default().query() };
    *wm_kb = a.index0 as u64;
    *hm_bytes = a.value2;
    *exact_f = a.flag5;
}
pub(crate) fn u_pg_type_meta(typid: u32, len: &mut i16, byval: &mut bool, align: &mut c_char) -> Result<(), SiftError> {
    let mut request = leaf::primitives::GetTyplenbyvalalign::new(typid);
    // SAFETY: the request holds only a type identifier, and an unknown one is an error.
    sift_pg_base::guard::call_host(|err| { request.call(err) })?;
    (*len, *byval, *align) = (request.index0 as i16, request.flag0, request.index1 as c_char);
    Ok(())
}
pub(crate) fn u_pg_datum_copy(
    cx: Option<&HostMemCtx>,
    d: usize,
    byval: bool,
    typlen: i16,
    out: &mut usize,
) -> Result<(), SiftError> {
    let cx_p: *mut HostMemCtx = opt_raw(cx);
    sift_pg_base::guard::call_host(|err| {
        let _mcxt = (!cx_p.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx_p));
        let mut a = leaf::primitives::DatumGetSize::new(d as u64, byval, i32::from(typlen));
        let st = a.call(err);
        drop(_mcxt);
        if st == SiftStatus::Ok {
            *out = a.value0 as usize;
        }
        st
    })
}
pub(crate) fn u_pg_heap_attno(host: Option<&c_void>, table: bool, att: c_int) -> i16 {
    if table {
        return att as i16;
    }
    { leaf::primitives::RdIndex::new(att, opt_raw(host)).query() }.index1 as i16
}
pub(crate) fn u_pg_spec_vatt_col(spec: &CSiftAggSpec, attno: c_int, typid: u32, scale: c_int) -> CSiftAggCol {
            let mut out = CSiftAggCol::default();
        let _a =
            leaf::custom_scan::AggSpecVattCol::new(attno, scale, typid, ref_raw(spec), (&raw mut out).cast()).query();
        out

}
/// The index of the rows that `lookup` lists as deleted. No row is when it is `None`.
pub(crate) fn u_pg_pdel_lookup(
    lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
) -> Result<Option<NonNull<HostPendingIndex>>, SiftError> {
    let lookup = lookup.map_or(ptr::null_mut(), |lookup| lookup as *mut c_void);
    let mut request = leaf::custom_scan::PdelLookup::new(lookup.cast(), arg);
    // SAFETY: the caller passes a `lookup` that takes `arg`, or none.
    sift_pg_base::guard::call_host(|err| { request.call(err) })?;
    Ok(NonNull::new(request.arg0.cast()))
}
pub(crate) fn u_pg_phase_visit(which: c_int) {
    if (0..5).contains(&which) {
        let _a = { leaf::primitives::LeafAPhaseVisit::new(60 + which).query() };
    }
}
pub(crate) fn u_pg_host_leaves(host: *mut HostRel, table: bool) -> Result<CUnLeaves, SiftError> {
    let req = leaf::primitives::F2StoreOpen { arg0: host.cast(), flag0: table, flag1: !table, ..Default::default() };
    let a = { host_call!(req) }?;
    Ok(CUnLeaves { schema: a.arg1.cast(), first: a.arg2.cast(), key_leaf: a.arg4.cast() })
}
pub(crate) fn u_pg_map_begin(u: &mut CUnRun) -> Result<*mut c_void, SiftError> {
    { crate::host::sift_rs_map_preagg_begin(mut_raw(u)) }.map(|map| map.cast())
}
pub(crate) fn u_pg_map_end(map: NonNull<c_void>) -> Result<(), SiftError> {
    { crate::host::sift_rs_map_preagg_end(map.as_ptr().cast()) }
}
pub(crate) fn u_pg_star_scan_keys(
    star: &mut c_void,
    index: &HostRel,
    base: Option<&mut sift_pg_sys::pg::ScanKeyData>,
    nbase: c_int,
    max_vals: c_int,
    out: &mut *mut sift_pg_sys::pg::ScanKeyData,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    let star_p: *mut c_void = mut_raw(star);
    let idx_p = index.as_ptr();
    let base_p: *mut c_void = opt_mut_raw(base);
    sift_pg_base::guard::call_host(|err| {
        let (st, a) = {
            leaf::custom_scan::AggStarScanKeys::new(nbase, max_vals, star_p, idx_p.cast(), base_p.cast())
                .with_status(err)
        };
        if st == SiftStatus::Ok {
            *out = a.arg0.cast();
            *n_out = a.index3;
        }
        st
    })
}
pub(crate) fn u_pg_star_attach(star: &mut c_void, pipe: &mut CSiftAggPipe, open_raw: bool) -> Result<(), SiftError> {
    let star_p: *mut c_void = mut_raw(star);
    let pipe_p: *mut c_void = mut_raw(pipe);
    sift_pg_base::guard::call_host(|err| {
        if open_raw {
            scan::OpenRawStar::new(star_p, pipe_p.cast()).call(err)
        } else {
            scan::AttachStar::new(star_p, pipe_p.cast()).call(err)
        }
    })
}
pub(crate) fn u_pg_pipe_sink(p: &mut CSiftAggPipe, bs: &CSiftBatchSel) -> Result<(), SiftError> {
    { host_run!(leaf::custom_scan::Sink::new(mut_raw(p), ref_raw(bs))) }
}
pub(crate) fn u_pg_vet_begin<V>(
    v: &mut V,
    heap: Option<&HostRel>,
    snap: Option<&sift_abi::HostSnap>,
    stats: Option<&mut CSiftAggScanStats>,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::AggVetBegin::new(
            mut_raw(v),
            opt_raw(heap),
            opt_raw(snap),
            stats.map_or(ptr::null_mut(), |p| mut_raw(p)),
        ))

}
pub(crate) fn u_pg_bq_open<T>(
    ur: &mut CUnRun,
    cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggInCol) -> *const CSiftVec,
    arg: &mut T,
) -> Result<(), SiftError> {
    let mut inp = [0u64; 1400];
    {
        host_run!(leaf::custom_scan::AggInputInitRel::new(!ur.table, inp.as_mut_ptr().cast(), ur.host.cast()))?;
        let a = host_call!(leaf::custom_scan::AggBqOpen::new(
            mut_raw(ur),
            inp.as_mut_ptr().cast(),
            core::ptr::with_exposed_provenance_mut(cb as usize),
            mut_raw(arg),
        ))?;
        ur.bq = a.arg0;
    }
    Ok(())
}
pub(crate) fn u_pg_bq_filter(bq: &mut c_void, bs: &mut CSiftBatchSel) -> Result<(), SiftError> {
    { host_run!(leaf::custom_scan::AggBqFilter::new(mut_raw(bq), mut_raw(bs))) }
}
pub(crate) fn u_pg_elem_eval_open(
    ew: &c_void,
    out: &mut *mut sift_abi::handles::SiftAggElemEval,
) -> Result<(), SiftError> {
    *out = sift_pg_base::pg::pg_try_call(|| {
        sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_open(
            sift_pg_base::pg::mcxt_current(),
            ref_raw(ew),
        )
    })?;
    Ok(())
}
pub(crate) fn u_pg_elem_eval(
    eev: &mut sift_abi::handles::SiftAggElemEval,
    ev: &CSiftVec,
    lo: u32,
    hi: u32,
    in_p: Option<&crate::shared::CSiftUnnestIn>,
    keep: &mut u64,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::AggElemEval::new(
            lo,
            hi,
            eev.as_ptr().cast(),
            ref_raw(ev),
            in_p.map_or(ptr::null_mut(), |p| ref_raw(p)),
            mut_raw(keep),
        ))

}
pub(crate) fn u_pg_elem_col_vec(
    el: &CSiftAggXElem,
    c: c_int,
    et: u32,
    data: Option<&u8>,
    valid: Option<&u64>,
    n: u32,
    cx: &HostMemCtx,
    out: &mut CSiftVec,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::AggElemColVec {
            index1: c,
            oid1: et,
            oid2: n,
            arg0: ref_raw(el),
            arg1: data.map_or(ptr::null_mut(), |p| ref_raw(p)),
            arg2: valid.map_or(ptr::null_mut(), |p| ref_raw(p)),
            arg3: cx.as_ptr().cast(),
            arg4: mut_raw(out),
        })

}
pub(crate) fn u_pg_clause_bind<C>(
    exprs: Option<&sift_abi::PgList>,
    spec: &CSiftAggSpec,
    out: &mut C,
    ok: &mut bool,
) -> Result<(), SiftError> {
    *ok = sift_pg_base::pg::pg_try_call(|| {
        sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_bind(
            sift_pg_base::pg::mcxt_current().cast(),
            opt_raw(exprs),
            ref_raw(spec),
            mut_raw(out),
        )
    })?;
    Ok(())
}
pub(crate) fn u_pg_zone_tests(
    spec: &CSiftAggSpec,
    host: Option<&c_void>,
    star: Option<&c_void>,
    nz: &mut c_int,
    stats: Option<&mut CSiftAggScanStats>,
    out: &mut *const CSiftColPrune,
) -> Result<(), SiftError> {
    let a = {
        host_call!(leaf::custom_scan::F2AggZoneTests::new(
            ref_raw(spec),
            host.map_or(ptr::null_mut(), |p| ref_raw(p)),
            star.map_or(ptr::null_mut(), |p| ref_raw(p)),
            stats.map_or(ptr::null_mut(), |p| mut_raw(p)),
        ))
    }?;
    *nz = a.index1;
    *out = a.arg0.cast();
    Ok(())
}
pub(crate) fn u_pg_un_setup(
    em: &mut CSiftUnEmit,
    lay: &CSiftUnLayout,
    g: Option<&c_void>,
    star: Option<&c_void>,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::UnSetup::new(
            mut_raw(em),
            ref_raw(lay),
            g.map_or(ptr::null_mut(), |p| ref_raw(p)),
            star.map_or(ptr::null_mut(), |p| ref_raw(p)),
        ))

}
pub(crate) fn u_pg_un_emit_op(
    em: &mut CSiftUnEmit,
    op: c_int,
    fact: Option<&[CSiftVec]>,
    elems: Option<&[CSiftVec]>,
    m: u32,
    k: c_int,
) -> Result<(), SiftError> {
    if !matches!(op, 0 | 1 | 3) {
        return sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_derive_pairs(
                ptr::from_ref(em).cast::<sift_pg_agg_exec::unnest::plan::CSiftUnEmit>().as_ref(),
                m,
            );
        });
    }
    sift_pg_base::guard::call_host(|err| {
        match op {
            0 => scan::EmitPairs::new(mut_raw(em), opt_slice_raw(fact), opt_slice_raw(elems), m).call(err),
            1 => sift_pg_base::pg::pg_try_eb(err, || unsafe {
                sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_pg_pairs(mut_raw(em), k)
            }),
            _ => sift_pg_base::pg::pg_try_eb(err, || unsafe {
                sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_arith_pairs(mut_raw(em), k, m)
            }),
        }
    })
}
pub(crate) fn u_pg_pair_buf_op(
    buf: &mut [u8],
    em: &CSiftUnEmit,
    fact: &[CSiftVec],
    ev: Option<&[CSiftVec]>,
    keep: Option<&u64>,
    nel: u32,
    row: u32,
    k: u32,
    late: Option<&*mut c_void>,
    op: c_int,
    cnt_out: &mut u32,
) -> Result<(), SiftError> {
    let buf_p = buf.as_mut_ptr().cast();
    sift_pg_base::guard::call_host(|err| {
        match op {
            0 => scan::FlushPairs::new(buf_p, ref_raw(em), slice_raw(fact)).call(err),
            1 => scan::PushPair::new(buf_p, ref_raw(em), slice_raw(fact), opt_slice_raw(ev), row, k).call(err),
            _ => {
                let (status, chunk) = scan::EmitChunk::new(
                    buf_p,
                    ref_raw(em),
                    slice_raw(fact),
                    opt_slice_raw(ev),
                    opt_raw(keep),
                    opt_raw(late),
                    nel,
                    row,
                )
                .with_status(err);
                if status.is_ok() {
                    *cnt_out = chunk.count;
                }
                status
            }
        }
    })
}
pub(crate) fn u_pg_un_month_col(
    em: &mut CSiftUnEmit,
    i: c_int,
    src: &CSiftVec,
    n: u16,
    mask: &[u64],
    cx: &HostMemCtx,
    out: &mut CSiftVec,
) -> Result<(), SiftError> {
            host_run!(leaf::custom_scan::UnMonthColumn::new(
            i,
            u32::from(n),
            mut_raw(em),
            ref_raw(src),
            slice_raw(mask),
            cx.as_ptr().cast(),
            mut_raw(out),
        ))

}
pub(crate) fn u_pg_un_pairs_new(
    pipe: &mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    *out = { host_call!(leaf::custom_scan::UnPairsNew::new(ncols, nel, eused, mut_raw(pipe))) }?.arg0;
    Ok(())
}
}
