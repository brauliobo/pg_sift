use crate::f2::scope::unnest::run::abi::{
    CSiftAggCol, CSiftAggInCol, CSiftColPrune, CSiftUnLayout, CUNodeInfo, CUnLeaves, CUnRun,
};
use crate::host::{pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_parent, pg_mcxt_switch, pg_repalloc0};
use crate::shared::{
    CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, CSiftBatchSel, CSiftUnEmit,
    CSiftVec,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use leaf::custom_scan as scan;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub(crate) unsafe fn u_pg_node_unpack(n: *const c_void, strip_relabel: bool, o: &mut CUNodeInfo) {
    *o = sift_pg_base::zero::FromZeros::new_zeroed();
    let a = unsafe { node_view(n.cast_mut().cast(), strip_relabel) };
    let ov = &mut *o;
    ov.kind = a.kind;
    let (o1, o2, i1, i2, b1, p1, p2) = match a.kind {
        1 => (
            a.type_id,
            0,
            a.varno,
            a.attno,
            a.levels_up == 0,
            ptr::null_mut(),
            ptr::null_mut(),
        ),
        2 => {
            ov.oid = a.type_id;
            ov.b1 = a.is_null;
            ov.val = a.value as usize;
            return;
        }
        3 => (
            a.operator_id,
            a.function_id,
            a.count,
            a.collation as c_int,
            false,
            a.args,
            a.second,
        ),
        4 => (a.function_id, 0, a.count, 0, false, a.args, ptr::null_mut()),
        5 => (0, 0, a.test_kind, 0, a.row_test, a.args, ptr::null_mut()),
        6 => (0, 0, a.bool_op, a.count, false, a.args, ptr::null_mut()),
        7 => (
            a.operator_id,
            a.collation,
            a.count,
            0,
            a.use_or,
            a.args,
            ptr::null_mut(),
        ),
        8 => (0, 0, a.count, 0, false, a.args, a.first),
        9 => (
            a.type_id,
            0,
            a.param_kind,
            a.param_id,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
        ),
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
pub(crate) unsafe fn u_pg_const_extract(
    c: *const c_void,
    kind: c_int,
    sp: &mut *const c_char,
    slen: &mut u32,
    im: &mut i32,
    id: &mut i32,
    it: &mut i64,
    fin: &mut bool,
) {
    let nu = unsafe { node_view(c.cast_mut().cast(), false) };
    if kind == 0 {
        let text =
            unsafe { leaf::primitives::AggJsonTextUnambiguous::new(4, nu.value, false).query() };
        *sp = text.arg0.cast();
        *slen = text.oid0;
    } else {
        let interval = unsafe { leaf::primitives::ReadInterval::new(nu.value).query() };
        *fin = interval.finite;
        *im = interval.months;
        *id = interval.days;
        *it = interval.time;
    }
}
#[inline]
pub(crate) unsafe fn u_pg_alloc(
    cx: *mut HostMemCtx,
    old_p: *mut c_void,
    old_sz: usize,
    sz: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        if !old_p.is_null() {
            return pg_repalloc0(old_p, old_sz, sz, err);
        }
        pg_mcxt_alloc(cx, sz, align, zero, err)
    }
}
#[inline]
pub(crate) unsafe fn u_pg_mcxt_ctx(cx: *mut HostMemCtx, op: c_int) -> *mut HostMemCtx {
    unsafe {
        match op {
            0 => pg_mcxt_parent(cx),
            1 => pg_mcxt_current(),
            _ => pg_mcxt_switch(cx),
        }
    }
}
pub(crate) fn u_pg_globals(wm_kb: &mut u64, hm_bytes: &mut u64, exact_f: &mut bool) {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    *wm_kb = a.index0 as u64;
    *hm_bytes = a.value2;
    *exact_f = a.flag5;
}
pub(crate) use crate::host::pg_list_nth_int as u_pg_list_nth_int;
#[inline]
pub(crate) unsafe fn u_pg_type_meta(
    typid: u32,
    len: &mut i16,
    byval: &mut bool,
    align: &mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::GetTyplenbyvalalign::new(typid);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *len = a.index0 as i16;
                *byval = a.flag0;
                *align = a.index1 as c_char;
            }
            st
        })
    }
}
pub(crate) unsafe fn u_pg_datum_copy(
    cx: *mut HostMemCtx,
    d: usize,
    byval: bool,
    typlen: i16,
    out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let old = if !cx.is_null() {
            unsafe { pg_mcxt_switch(cx) }
        } else {
            ptr::null_mut()
        };
        let mut a = leaf::primitives::DatumGetSize::new(d as u64, byval, i32::from(typlen));
        let st = unsafe { a.call(err) };
        if !cx.is_null() {
            unsafe { pg_mcxt_switch(old) };
        }
        if st == SiftStatus::Ok {
            *out = a.value0 as usize;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn u_pg_heap_attno(host: *mut c_void, table: bool, att: c_int) -> i16 {
    unsafe {
        if table {
            return att as i16;
        }
        let a = leaf::primitives::RdIndex::new(att, host.cast()).query();
        a.index1 as i16
    }
}
#[inline]
pub(crate) unsafe fn u_pg_spec_vatt_col(
    spec: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> CSiftAggCol {
    unsafe {
        let mut out = CSiftAggCol::default();
        let _a = leaf::custom_scan::AggSpecVattCol::new(
            attno,
            scale,
            typid,
            spec.cast_mut().cast(),
            (&raw mut out).cast(),
        )
        .query();
        out
    }
}
#[inline]
pub(crate) unsafe fn u_pg_pdel_lookup(
    lk: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    arg: *mut c_void,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::PdelLookup::new(lk as usize as *mut _, arg);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0.cast();
            }
            st
        })
    }
}
pub(crate) fn u_pg_phase_visit(which: c_int) {
    if (0..5).contains(&which) {
        let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(60 + which).query() };
    }
}
#[inline]
pub(crate) unsafe fn u_pg_float_overflow() -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::FloatOverflowError::default();
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_host_leaves(
    host: *mut c_void,
    table: bool,
    out: *mut CUnLeaves,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = sift_pg_base::req!(leaf::primitives::F2StoreOpen; arg0: host.cast(), flag0: table, flag1: !table);
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            unsafe {
                *out = CUnLeaves {
                    schema: a.arg1.cast(),
                    first: a.arg2.cast(),
                    key_leaf: a.arg4.cast(),
                };
            }
        }
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) u_pg_map_begin(u: *mut CUnRun, out: *mut *mut c_void) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::host::sift_rs_map_preagg_begin(u.cast(), out.cast(), err) });
    pub(crate) u_pg_map_end(map: *mut c_void) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::host::sift_rs_map_preagg_end(map.cast(), err) });
}
pub(crate) unsafe fn u_pg_star_scan_keys(
    star: *mut c_void,
    index: *mut HostRel,
    base: *mut sift_abi::handles::ScanKeyData,
    nbase: c_int,
    max_vals: c_int,
    out: &mut *mut sift_abi::handles::ScanKeyData,
    n_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (st, a) = unsafe {
            leaf::custom_scan::AggStarScanKeys::new(
                nbase,
                max_vals,
                star,
                index.cast(),
                base.cast(),
            )
            .with_status(err)
        };
        if st == SiftStatus::Ok {
            *out = a.arg0.cast();
            *n_out = a.index3;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn u_pg_star_attach(
    star: *mut c_void,
    pipe: *mut CSiftAggPipe,
    open_raw: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if open_raw {
            scan::OpenRawStar::new(star, pipe.cast()).call(err)
        } else {
            scan::AttachStar::new(star, pipe.cast()).call(err)
        }
    })
}
#[inline]
pub(crate) unsafe fn u_pg_pipe_sink(
    p: *mut CSiftAggPipe,
    bs: *const CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::Sink::new(p.cast(), bs.cast_mut().cast());
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_vet_begin(
    v: *mut c_void,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggVetBegin::new(
                v.cast(),
                heap.cast(),
                snap.cast(),
                stats.cast(),
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_bq_open(
    u: *mut CUnRun,
    cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggInCol) -> *const CSiftVec,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let ur = unsafe { &mut *u };
        let mut inp = [0u64; 1400];
        let mut ii = leaf::custom_scan::AggInputInitRel::new(
            !ur.table,
            inp.as_mut_ptr().cast(),
            ur.host.cast(),
        );
        crate::try_status!(unsafe { ii.call(err) });
        let mut a = leaf::custom_scan::AggBqOpen::new(
            u.cast(),
            inp.as_mut_ptr().cast(),
            core::ptr::with_exposed_provenance_mut(cb as usize),
            arg,
        );
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            ur.bq = a.arg0;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn u_pg_bq_filter(
    bq: *mut c_void,
    bs: *mut CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggBqFilter::new(bq.cast(), bs.cast());
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_elem_eval_open(
    ew: *mut c_void,
    out: *mut *mut sift_abi::handles::SiftAggElemEval,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::preaggregate::AggElemEvalOpen::new(ew.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0.cast();
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_elem_eval(
    eev: *mut sift_abi::handles::SiftAggElemEval,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    in_p: *const crate::shared::CSiftUnnestIn,
    keep: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggElemEval::new(
                lo,
                hi,
                eev.cast(),
                ev.cast_mut().cast(),
                in_p.cast_mut().cast(),
                keep.cast(),
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_elem_col_vec(
    el: *const CSiftAggXElem,
    c: c_int,
    et: u32,
    data: *const u8,
    valid: *const u64,
    n: u32,
    cx: *mut HostMemCtx,
    out: *mut CSiftVec,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::custom_scan::AggElemColVec {
            index1: c,
            oid1: et,
            oid2: n,
            arg0: el.cast_mut().cast(),
            arg1: data.cast_mut().cast(),
            arg2: valid.cast_mut().cast(),
            arg3: cx.cast(),
            arg4: out.cast(),
        };
        unsafe { a.call(err) }
    })
}
pub(crate) unsafe fn u_pg_clause_bind<C>(
    exprs: *const sift_abi::PgList,
    spec: *const CSiftAggSpec,
    out: *mut C,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::preaggregate::AggClauseBind::new(
            exprs.cast_mut().cast(),
            spec.cast_mut().cast(),
            out.cast(),
        );
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            *ok = a.flag0;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn u_pg_zone_tests(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *mut c_void,
    nz: &mut c_int,
    stats: *mut CSiftAggScanStats,
    out: &mut *const CSiftColPrune,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::F2AggZoneTests::new(
                spec.cast_mut().cast(),
                host.cast(),
                star.cast(),
                stats.cast(),
            );
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *nz = a.index1;
                *out = a.arg0.cast();
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_un_setup(
    em: *mut CSiftUnEmit,
    lay: *const CSiftUnLayout,
    g: *mut c_void,
    star: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::UnSetup::new(
                em.cast(),
                lay.cast_mut().cast(),
                g.cast(),
                star.cast(),
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_un_emit_op(
    em: *mut CSiftUnEmit,
    op: c_int,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
    k: c_int,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let emit = em.cast();
        unsafe {
            match op {
                0 => scan::EmitPairs::new(emit, fact.cast_mut().cast(), elems.cast_mut().cast(), m)
                    .call(err),
                1 => leaf::preaggregate::EmitPgPairs::new(emit.cast(), k).call(err),
                3 => leaf::preaggregate::EmitArithmeticPairs::new(emit.cast(), m, k).call(err),
                _ => leaf::preaggregate::UnEmitDerivePairs::new(m, emit).call(err),
            }
        }
    })
}
pub(crate) unsafe fn u_pg_pair_buf_op(
    buf: *mut u8,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    k: u32,
    late: *const *mut c_void,
    op: c_int,
    cnt_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let emit = em.cast_mut().cast();
        let fact = fact.cast_mut().cast();
        let elements = ev.cast_mut().cast();
        unsafe {
            match op {
                0 => scan::FlushPairs::new(buf.cast(), emit, fact).call(err),
                1 => scan::PushPair::new(buf.cast(), emit, fact, elements, row, k).call(err),
                _ => {
                    let (status, chunk) = scan::EmitChunk::new(
                        buf.cast(),
                        emit,
                        fact,
                        elements,
                        keep.cast_mut().cast(),
                        late.cast_mut().cast(),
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
        }
    })
}
#[inline]
pub(crate) unsafe fn u_pg_un_month_col(
    em: *mut CSiftUnEmit,
    i: c_int,
    src: *const CSiftVec,
    n: u16,
    mask: *const u64,
    cx: *mut HostMemCtx,
    out: *mut CSiftVec,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::UnMonthColumn::new(
                i,
                u32::from(n),
                em.cast(),
                src.cast_mut().cast(),
                mask.cast_mut().cast(),
                cx.cast(),
                out.cast(),
            );
            a.call(err)
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_un_pairs_new(
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a = leaf::custom_scan::UnPairsNew::new(ncols, nel, eused, pipe.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out = a.arg0;
            }
            st
        })
    }
}
