use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::scope::unnest::run::abi::{
    CSiftAggCol, CSiftAggInCol, CSiftColPrune, CSiftUnLayout, CUNodeInfo, CUnLeaves, CUnRun,
};
use crate::host::call_a;
use crate::host::call_b;
use crate::host::call_c;
use crate::host::pg_mcxt_alloc;
use crate::host::pg_mcxt_current;
use crate::host::pg_mcxt_parent;
use crate::host::pg_mcxt_switch;
use crate::host::pg_repalloc0;
use crate::shared::A_DATUM_OP;
use crate::shared::CSiftAggPipe;
use crate::shared::CSiftAggScanStats;
use crate::shared::CSiftAggSpec;
use crate::shared::CSiftAggXElem;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftUnEmit;
use crate::shared::CSiftVec;
use crate::shared::F2AggLeafArgs;

pub(crate) unsafe fn u_pg_node_unpack(n: *const c_void, strip_relabel: bool, o: *mut CUNodeInfo) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    let a = unsafe { node_view(n.cast_mut(), strip_relabel) };
    let ov = unsafe { &mut *o };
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_const_extract(
    c: *const c_void,
    kind: c_int,
    sp: *mut *const c_char,
    slen: &mut u32,
    im: &mut i32,
    id: &mut i32,
    it: &mut i64,
    fin: &mut bool,
) {
    let nu = unsafe { node_view(c.cast_mut(), false) };
    let mut a = F2AggLeafArgs::default().us_arr([nu.value]);
    if kind == 0 {
        a.w[0] = 4;
        unsafe { call_a(A_DATUM_OP, &mut a, ptr::null_mut()) };
        unsafe {
            *sp = a.p[0].cast();
            *slen = a.w[0];
        }
    } else {
        a.w[0] = 5;
        unsafe { call_a(A_DATUM_OP, &mut a, ptr::null_mut()) };
        *fin = a.b[0];
        *im = a.s[0];
        *id = a.s[1];
        *it = a.i[0];
    }
}

pub(crate) unsafe fn u_pg_alloc(
    cx: *mut c_void,
    old_p: *mut c_void,
    old_sz: usize,
    sz: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if !old_p.is_null() {
        return unsafe { pg_repalloc0(old_p, old_sz, sz, err) };
    }
    unsafe { pg_mcxt_alloc(cx.cast(), sz, align, zero, err) }
}

pub(crate) unsafe fn u_pg_mcxt_ctx(cx: *mut c_void, op: c_int) -> *mut c_void {
    match op {
        0 => unsafe { pg_mcxt_parent(cx.cast()) }.cast(),
        1 => unsafe { pg_mcxt_current() }.cast(),
        _ => unsafe { pg_mcxt_switch(cx.cast()) }.cast(),
    }
}

pub(crate) unsafe fn u_pg_globals(wm_kb: &mut u64, hm_bytes: &mut u64, exact_f: &mut bool) {
    let a = unsafe { leaf::primitives_pg::Catalog230::default().query() };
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
    let mut a = leaf::primitives_pg::GetTyplenbyvalalign::new(typid);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *len = a.index0 as i16;
        *byval = a.flag0;
        *align = a.index1 as c_char;
    }
    st
}

pub(crate) unsafe fn u_pg_datum_copy(
    cx: *mut c_void,
    d: usize,
    byval: bool,
    typlen: i16,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = if !cx.is_null() {
        unsafe { pg_mcxt_switch(cx.cast()) }
    } else {
        ptr::null_mut()
    };
    let mut a = leaf::primitives_pg::DatumGetSize::new(d as u64, byval, i32::from(typlen));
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
    let a = unsafe { leaf::primitives_pg::RdIndex::new(att, host.cast()).query() };
    a.index1 as i16
}

pub(crate) unsafe fn u_pg_spec_vatt_col(
    spec: *const CSiftAggSpec,
    attno: c_int,
    typid: u32,
    scale: c_int,
) -> CSiftAggCol {
    let mut out: CSiftAggCol = unsafe { core::mem::zeroed() };
    let _a = unsafe {
        leaf::custom_scan_pg::AggSpecVattCol::new(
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
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        leaf::custom_scan_pg::PdelLookup::new((lk as usize as *mut c_void).cast(), arg.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.arg0 };
    }
    st
}

pub(crate) unsafe fn u_pg_phase_visit(which: c_int) {
    if (0..5).contains(&which) {
        let _a = unsafe { leaf::primitives_pg::LeafAPhaseVisit::new(60 + which).query() };
    }
}

pub(crate) unsafe fn u_pg_float_overflow(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = leaf::primitives_pg::FloatOverflowError::default();
    unsafe { a.call(err) }
}

pub(crate) unsafe fn u_pg_host_leaves(
    host: *mut c_void,
    table: bool,
    out: *mut CUnLeaves,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives_pg::F2StoreOpen {
        arg0: host.cast(),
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_star_scan_keys(
    star: *mut c_void,
    index: *mut HostRel,
    base: *mut c_void,
    nbase: c_int,
    max_vals: c_int,
    out: *mut *mut c_void,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, a) = unsafe {
        leaf::custom_scan_pg::AggStarScanKeys::new(
            nbase,
            max_vals,
            star.cast(),
            index.cast(),
            base.cast(),
        )
        .with_status(err)
    };
    if st == SiftStatus::Ok {
        unsafe {
            *out = a.arg0;
            *n_out = a.index3;
        }
    }
    st
}

pub(crate) unsafe fn u_pg_star_attach(
    star: *mut c_void,
    pipe: *mut CSiftAggPipe,
    open_raw: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::ws(0, if open_raw { 29 } else { 31 }).ptrs((star, pipe));
    unsafe { call_c(202, &mut a, err) }
}

pub(crate) unsafe fn u_pg_pipe_sink(
    p: *mut CSiftAggPipe,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::Sink::new(p.cast(), bs.cast_mut().cast());
    unsafe { a.call(err) }
}

pub(crate) unsafe fn u_pg_vet_begin(
    v: *mut c_void,
    heap: *mut HostRel,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        leaf::custom_scan_pg::AggVetBegin::new(v.cast(), heap.cast(), snap.cast(), stats.cast());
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
    let mut ii = leaf::custom_scan_pg::AggInputInitRel::new(
        !ur.table,
        inp.as_mut_ptr().cast(),
        ur.host.cast(),
    );
    crate::try_status!(unsafe { ii.call(err) });
    let mut a = leaf::custom_scan_pg::AggBqOpen::new(
        u.cast(),
        inp.as_mut_ptr().cast(),
        (cb as usize as *mut c_void).cast(),
        arg.cast(),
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
    let mut a = leaf::custom_scan_pg::AggBqFilter::new(bq.cast(), bs.cast());
    unsafe { a.call(err) }
}

pub(crate) unsafe fn u_pg_elem_eval_open(
    ew: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::preaggregate_pg::AggElemEvalOpen::new(ew.cast());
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
    let mut a = leaf::custom_scan_pg::AggElemEval::new(
        lo,
        hi,
        eev.cast(),
        ev.cast_mut().cast(),
        in_p.cast_mut().cast(),
        keep.cast(),
    );
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_elem_col_vec(
    el: *const CSiftAggXElem,
    c: c_int,
    et: u32,
    data: *const c_void,
    valid: *const u64,
    n: u32,
    cx: *mut c_void,
    out: *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggElemColVec {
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
}

pub(crate) unsafe fn u_pg_clause_bind<C>(
    exprs: *const c_void,
    spec: *const CSiftAggSpec,
    out: *mut C,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::preaggregate_pg::AggClauseBind::new(
        exprs.cast_mut().cast(),
        spec.cast_mut().cast(),
        out.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *ok = a.flag0 };
    }
    st
}

pub(crate) unsafe fn u_pg_zone_tests(
    spec: *const CSiftAggSpec,
    host: *mut c_void,
    star: *mut c_void,
    nz: &mut c_int,
    stats: *mut CSiftAggScanStats,
    out: *mut *const CSiftColPrune,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::F2AggZoneTests::new(
        spec.cast_mut().cast(),
        host.cast(),
        star.cast(),
        stats.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *nz = a.index1;
            *out = a.arg0.cast();
        }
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
    let mut a =
        leaf::custom_scan_pg::UnSetup::new(em.cast(), lay.cast_mut().cast(), g.cast(), star.cast());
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
    let mut a = F2AggLeafArgs::default();
    if op == 0 {
        a.s[0] = 9;
        a.w[1] = m;
        a.p[0] = em.cast();
        a.p[1] = fact.cast_mut().cast();
        a.p[2] = elems.cast_mut().cast();
        return unsafe { call_c(203, &mut a, err) };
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
    unsafe { call_b(104, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_pair_buf_op(
    buf: *mut c_void,
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    k: u32,
    late: *const *mut c_void,
    op: c_int,
    cnt_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
    let st = unsafe { call_c(203, &mut a, err) };
    if st == SiftStatus::Ok && op != 0 && op != 1 && !cnt_out.is_null() {
        unsafe { *cnt_out = a.w[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_un_month_col(
    em: *mut CSiftUnEmit,
    i: c_int,
    src: *const CSiftVec,
    n: u16,
    mask: *const u64,
    cx: *mut c_void,
    out: *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::UnMonthColumn::new(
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
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::UnPairsNew::new(ncols, nel, eused, pipe.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.arg0 };
    }
    st
}
