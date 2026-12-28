use crate::f2::scope::unnest::run::abi::{
    CSiftAggCol, CSiftAggInCol, CSiftColPrune, CSiftUnLayout, CUNodeInfo, CUnLeaves, CUnRun,
};
use crate::host::{
    call_a, call_b, call_c, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_parent, pg_mcxt_switch,
    pg_repalloc0,
};
use crate::shared::{
    A_DATUM_OP, CSiftAggPipe, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, CSiftBatchSel,
    CSiftUnEmit, CSiftVec, F2AggLeafArgs,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
pub(crate) unsafe fn u_pg_node_unpack(n: *const c_void, strip_relabel: bool, o: &mut CUNodeInfo) {
    unsafe {
        ptr::write_bytes(o, 0, 1);
        let a = node_view(n.cast_mut(), strip_relabel);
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
                a.collation as i32,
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
}
pub(crate) struct UPgConstExtractArgs<'a4, 'a5> {
    pub(crate) it: &'a4 mut i64,
    pub(crate) fin: &'a5 mut bool,
}
pub(crate) unsafe fn u_pg_const_extract(
    c: *const c_void,
    kind: c_int,
    sp: &mut *const c_char,
    slen: &mut u32,
    im: &mut i32,
    id: &mut i32,
    UPgConstExtractArgs { it, fin }: UPgConstExtractArgs<'_, '_>,
) {
    unsafe {
        let nu = node_view(c.cast_mut(), false);
        let mut a = F2AggLeafArgs::default().us_arr([nu.value]);
        if kind == 0 {
            a.w[0] = 4;
            call_a(A_DATUM_OP, &mut a, ptr::null_mut());
            *sp = a.p[0].cast();
            *slen = a.w[0];
        } else {
            a.w[0] = 5;
            call_a(A_DATUM_OP, &mut a, ptr::null_mut());
            *fin = a.b[0];
            *im = a.s[0];
            *id = a.s[1];
            *it = a.i[0];
        }
    }
}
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
pub(crate) unsafe fn u_pg_type_meta(
    typid: u32,
    len: &mut i16,
    byval: &mut bool,
    align: &mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives::GetTyplenbyvalalign::new(typid);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *len = a.index0 as i16;
        *byval = a.flag0;
        *align = a.index1 as c_char;
    }
    st
}
pub(crate) unsafe fn u_pg_datum_copy(
    cx: *mut HostMemCtx,
    d: usize,
    byval: bool,
    typlen: i16,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
}
pub(crate) unsafe fn u_pg_heap_attno(host: *mut c_void, table: bool, att: c_int) -> i16 {
    if table {
        return att as i16;
    }
    let a = unsafe { leaf::primitives::RdIndex::new(att, host).query() };
    a.index1 as i16
}
pub(crate) unsafe fn u_pg_spec_vatt_col(
    spec: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> CSiftAggCol {
    let mut out = CSiftAggCol::default();
    let _a = unsafe {
        leaf::custom_scan::AggSpecVattCol::new(
            attno,
            scale,
            typid,
            spec.cast_mut().cast(),
            (&raw mut out).cast(),
        )
        .query()
    };
    out
}
pub(crate) unsafe fn u_pg_pdel_lookup(
    lk: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    arg: *mut c_void,
    out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::PdelLookup::new(lk as usize as *mut c_void, arg);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out = a.arg0;
    }
    st
}
pub(crate) fn u_pg_phase_visit(which: c_int) {
    if (0..5).contains(&which) {
        let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(60 + which).query() };
    }
}
pub(crate) unsafe fn u_pg_float_overflow(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = leaf::primitives::FloatOverflowError::default();
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_host_leaves(
    host: *mut c_void,
    table: bool,
    out: *mut CUnLeaves,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives::F2StoreOpen {
        arg0: host,
        flag0: table,
        flag1: !table,
        ..Default::default()
    };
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
}
pub(crate) unsafe fn u_pg_map_begin(
    u: *mut CUnRun,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::host::sift_rs_map_preagg_begin(u.cast(), out.cast(), err) }
}
pub(crate) unsafe fn u_pg_map_end(map: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::host::sift_rs_map_preagg_end(map.cast(), err) }
}
pub(crate) struct UPgStarScanKeysArgs<'a0, 'a1> {
    pub(crate) star: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *mut c_void,
    pub(crate) nbase: c_int,
    pub(crate) max_vals: c_int,
    pub(crate) out: &'a0 mut *mut c_void,
    pub(crate) n_out: &'a1 mut c_int,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_star_scan_keys(
    UPgStarScanKeysArgs {
        star,
        index,
        base,
        nbase,
        max_vals,
        out,
        n_out,
        err,
    }: UPgStarScanKeysArgs<'_, '_>,
) -> SiftStatus {
    let (st, a) = unsafe {
        leaf::custom_scan::AggStarScanKeys::new(nbase, max_vals, star, index.cast(), base)
            .with_status(err)
    };
    if st == SiftStatus::Ok {
        *out = a.arg0;
        *n_out = a.index3;
    }
    st
}
pub(crate) unsafe fn u_pg_star_attach(
    star: *mut c_void,
    pipe: *mut CSiftAggPipe,
    open_raw: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, if open_raw { 29 } else { 31 }).ptrs((star, pipe));
    unsafe { call_c(202, &mut a, err) }
}
pub(crate) unsafe fn u_pg_pipe_sink(
    p: *mut CSiftAggPipe,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::Sink::new(p.cast(), bs.cast_mut().cast());
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_vet_begin(
    v: *mut c_void,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggVetBegin::new(v, heap.cast(), snap.cast(), stats.cast());
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_bq_open(
    u: *mut CUnRun,
    cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggInCol) -> *const CSiftVec,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &mut *u };
    let mut inp = [0u64; 1400];
    let mut ii =
        leaf::custom_scan::AggInputInitRel::new(!ur.table, inp.as_mut_ptr().cast(), ur.host);
    crate::try_status!(unsafe { ii.call(err) });
    let mut a = leaf::custom_scan::AggBqOpen::new(
        u.cast(),
        inp.as_mut_ptr().cast(),
        cb as usize as *mut c_void,
        arg,
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        ur.bq = a.arg0;
    }
    st
}
pub(crate) unsafe fn u_pg_bq_filter(
    bq: *mut c_void,
    bs: *mut CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggBqFilter::new(bq, bs.cast());
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_elem_eval_open(
    ew: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::preaggregate::AggElemEvalOpen::new(ew);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.arg0 };
    }
    st
}
pub(crate) unsafe fn u_pg_elem_eval(
    eev: *mut c_void,
    ev: *const CSiftVec,
    lo: u32,
    hi: u32,
    in_p: *const crate::shared::CSiftUnnestIn,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggElemEval::new(
        lo,
        hi,
        eev,
        ev.cast_mut().cast(),
        in_p.cast_mut().cast(),
        keep.cast(),
    );
    unsafe { a.call(err) }
}
pub(crate) struct UPgElemColVecArgs {
    pub(crate) el: *const CSiftAggXElem,
    pub(crate) c: c_int,
    pub(crate) et: u32,
    pub(crate) data: *const c_void,
    pub(crate) valid: *const u64,
    pub(crate) n: u32,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) out: *mut CSiftVec,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_elem_col_vec(
    UPgElemColVecArgs {
        el,
        c,
        et,
        data,
        valid,
        n,
        cx,
        out,
        err,
    }: UPgElemColVecArgs,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggElemColVec {
        index1: c,
        oid1: et,
        oid2: n,
        arg0: el.cast_mut().cast(),
        arg1: data.cast_mut(),
        arg2: valid.cast_mut().cast(),
        arg3: cx.cast(),
        arg4: out.cast(),
    };
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_clause_bind<C>(
    exprs: *const sift_abi::PgList,
    spec: *const CSiftAggSpec,
    out: *mut C,
    ok: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
}
pub(crate) unsafe fn u_pg_zone_tests(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *mut c_void,
    nz: &mut c_int,
    stats: *mut CSiftAggScanStats,
    out: &mut *const CSiftColPrune,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        leaf::custom_scan::F2AggZoneTests::new(spec.cast_mut().cast(), host, star, stats.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *nz = a.index1;
        *out = a.arg0.cast();
    }
    st
}
pub(crate) unsafe fn u_pg_un_setup(
    em: *mut CSiftUnEmit,
    lay: *const CSiftUnLayout,
    g: *mut c_void,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::UnSetup::new(em.cast(), lay.cast_mut().cast(), g, star);
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_un_emit_op(
    em: *mut CSiftUnEmit,
    op: c_int,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
    k: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        if op == 0 {
            a.s[0] = 9;
            a.w[1] = m;
            a.p[0] = em.cast();
            a.p[1] = fact.cast_mut().cast();
            a.p[2] = elems.cast_mut().cast();
            return call_c(203, &mut a, err);
        }
        a.w[0] = 2;
        a.s[0] = if op == 1 {
            1
        } else if op == 3 {
            2
        } else {
            0
        };
        a.s[1] = k;
        a.w[1] = m;
        a.p[0] = em.cast();
        call_b(104, &mut a, err)
    }
}
pub(crate) struct UPgPairBufOpArgs<'a0> {
    pub(crate) buf: *mut c_void,
    pub(crate) em: *const CSiftUnEmit,
    pub(crate) fact: *const CSiftVec,
    pub(crate) ev: *const CSiftVec,
    pub(crate) keep: *const u64,
    pub(crate) nel: u32,
    pub(crate) row: u32,
    pub(crate) k: u32,
    pub(crate) late: *const *mut c_void,
    pub(crate) op: c_int,
    pub(crate) cnt_out: &'a0 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_pair_buf_op(
    UPgPairBufOpArgs {
        buf,
        em,
        fact,
        ev,
        keep,
        nel,
        row,
        k,
        late,
        op,
        cnt_out,
        err,
    }: UPgPairBufOpArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        a.s[0] = match op {
            0 => 10,
            1 => 11,
            _ => 12,
        };
        a.p[0] = buf;
        a.p[1] = em.cast_mut().cast();
        a.p[2] = fact.cast_mut().cast();
        a.p[3] = ev.cast_mut().cast();
        if op == 1 {
            a.w[1] = row;
            a.w[2] = k;
        } else if op != 0 {
            a.p[4] = keep.cast_mut().cast();
            a.p[5] = late.cast_mut().cast();
            a.w[1] = nel;
            a.w[2] = row;
        }
        let st = call_c(203, &mut a, err);
        if st == SiftStatus::Ok && op != 0 && op != 1 {
            *cnt_out = a.w[0];
        }
        st
    }
}
pub(crate) struct UPgUnMonthColArgs {
    pub(crate) em: *mut CSiftUnEmit,
    pub(crate) i: c_int,
    pub(crate) src: *const CSiftVec,
    pub(crate) n: u16,
    pub(crate) mask: *const u64,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) out: *mut CSiftVec,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_un_month_col(
    UPgUnMonthColArgs {
        em,
        i,
        src,
        n,
        mask,
        cx,
        out,
        err,
    }: UPgUnMonthColArgs,
) -> SiftStatus {
    let mut a = leaf::custom_scan::UnMonthColumn::new(
        i,
        u32::from(n),
        em.cast(),
        src.cast_mut().cast(),
        mask.cast_mut().cast(),
        cx.cast(),
        out.cast(),
    );
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_un_pairs_new(
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::UnPairsNew::new(ncols, nel, eused, pipe.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out = a.arg0;
    }
    st
}
