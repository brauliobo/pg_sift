use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::pg::{INT8OID, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::proj::sort_exec::CSiftAggSortStats;
use crate::proj::sort_open::exec_node::CProjSortBody;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_BMS_OP, A_ERR_OP, A_EXPR_PRED, A_LIST_OP, A_MCXT_CREATE, A_NODE_UNPACK, A_REL_META,
    A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a, call_c, pg_list_len, pg_list_nth,
    pg_list_nth_int, pg_mcxt_switch,
};

pub(crate) unsafe fn sift_pg_ps_body(node: *mut c_void) -> *mut CProjSortBody {
    let a = unsafe { sift_pg_f2_storage::storage::leaf_bridge::qc(200, 8, 0, &[node]) };
    a.p[8].cast()
}

pub(crate) unsafe fn sift_pg_ps_pack_ints(
    vals: *const c_int,
    n: c_int,
    keys: *mut c_void,
    proj: *const c_char,
    lim: *mut c_void,
    off: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut ints: *mut c_void = ptr::null_mut();
    for i in 0..n as usize {
        let mut ap = F2AggLeafArgs::ws(7, unsafe { *vals.add(i) }).ptrs((ints,));
        if unsafe { call_a(A_LIST_OP, &mut ap, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        ints = ap.p[0];
    }
    let mut ms = F2AggLeafArgs::ws(3, 0)
        .bs_arr([true])
        .ptrs((proj.cast_mut(),));
    if unsafe { call_a(A_STR_NODE, &mut ms, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let mut m5 = F2AggLeafArgs::ws(13, 5).ptrs((ints, keys, ms.p[0], lim, off));
    if unsafe { call_a(A_LIST_OP, &mut m5, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    m5.p[0]
}

pub(crate) unsafe fn sift_pg_ps_key_init(
    k: *const c_void,
    econtext: *mut c_void,
    sk: *mut c_void,
    null_arg: *mut bool,
    err: *mut SiftErrBuf,
) {
    let a_list = unsafe { pg_list_nth(k, 0) };
    let arg = unsafe { pg_list_nth(k, 1) };
    let nu = unsafe { node_view(arg, false) };
    let mut is_null = false;
    let v = if nu.kind == 2 {
        nu.value
    } else if econtext.is_null() {
        let mut et = F2AggLeafArgs::ws(3, 0).ptrs((arg,));
        if unsafe { call_a(A_NODE_UNPACK, &mut et, err) } != SiftStatus::Ok {
            return;
        }
        let mut ph_ok = false;
        let (st, val) = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::pg_placeholder_datum(
                et.w[0], false, &mut ph_ok, err,
            )
        };
        if st != SiftStatus::Ok {
            return;
        }
        val
    } else {
        let mut ie = F2AggLeafArgs::ws(2, 4).ptrs((arg,));
        if unsafe { call_c(201, &mut ie, err) } != SiftStatus::Ok {
            return;
        }
        let mut ev = F2AggLeafArgs::ws(2, 5).ptrs((ie.p[0], econtext));
        if unsafe { call_c(201, &mut ev, err) } != SiftStatus::Ok {
            return;
        }
        is_null = ev.b[0];
        ev.u[0]
    };
    if !null_arg.is_null() {
        unsafe { *null_arg |= is_null };
    }
    let mut ki = F2AggLeafArgs::default()
        .ws_arr([
            3,
            unsafe { pg_list_nth_int(a_list, 2) } as u32,
            unsafe { pg_list_nth_int(a_list, 3) } as u32,
            unsafe { pg_list_nth_int(a_list, 5) } as u32,
        ])
        .ptrs((sk,))
        .ss_arr([
            unsafe { pg_list_nth_int(a_list, 4) },
            unsafe { pg_list_nth_int(a_list, 0) },
            unsafe { pg_list_nth_int(a_list, 1) },
        ])
        .us_arr([v]);
    unsafe { call_c(200, &mut ki, err) };
}

pub(crate) unsafe fn sift_pg_ps_shape<T>(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    rte: *mut c_void,
    o: *mut T,
) {
    #[repr(C)]
    struct ShapeOut {
        base_ok: bool,
        has_pkeys: bool,
        pkeys_eq_sort: bool,
        has_limit: bool,
        has_offset: bool,
        limit_opt_count: bool,
        _pad0: [u8; 2],
        limit_count: *mut c_void,
        limit_offset: *mut c_void,
        query_pathkeys: *mut c_void,
        baserestrictinfo: *mut c_void,
        rte_relid: u32,
        _pad1: u32,
        rows: f64,
        tuples: f64,
        allvisfrac: f64,
        cpu_op_cost: f64,
        cpu_tup_cost: f64,
        pages: u32,
        proj_max_cols: u32,
        tablespace: u32,
        relid: c_int,
    }
    let a = unsafe {
        sift_pg_f2_storage::storage::leaf_bridge::qc(200, 0, 0, &[root, rel.cast(), rte])
    };
    let cpu_tup = unsafe { *(a.u[0] as usize as *const f64) };
    unsafe {
        *o.cast::<ShapeOut>() = ShapeOut {
            base_ok: a.w[4] != 0,
            has_pkeys: a.b[0],
            pkeys_eq_sort: a.b[1],
            has_limit: a.b[2],
            has_offset: a.b[3],
            limit_opt_count: a.b[4],
            _pad0: [0; 2],
            limit_count: a.p[0],
            limit_offset: a.p[1],
            query_pathkeys: a.p[2],
            baserestrictinfo: a.p[3],
            rte_relid: a.w[0],
            _pad1: 0,
            rows: a.f[0],
            tuples: a.f[1],
            allvisfrac: a.f[2],
            cpu_op_cost: a.f[3],
            cpu_tup_cost: cpu_tup,
            pages: a.w[1],
            proj_max_cols: a.w[2],
            tablespace: a.w[3],
            relid: a.s[0],
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_ps_order_key(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    pk: *const c_void,
    att_out: &mut i16,
    type_out: &mut u32,
    coll_out: &mut u32,
    sortop_out: &mut u32,
    desc_out: &mut bool,
    nf_out: &mut bool,
    nn_out: &mut bool,
    opf_ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(1, 0).ptrs((root, rel, pk.cast_mut()));
    if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
        return false;
    }
    let (coll, sortop, opfam, relid, desc, nf) = (a.w[0], a.w[1], a.w[2], a.s[0], a.b[1], a.b[2]);
    let nu = unsafe { node_view(a.p[0], true) };
    if nu.kind != 1 || nu.varno != relid || nu.levels_up != 0 || nu.attno <= 0 {
        return false;
    }
    let vatt = nu.attno;
    let vty = nu.type_id;
    let mut rm = F2AggLeafArgs::default().ptrs((heap,));
    if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
        return false;
    }
    let mut at = F2AggLeafArgs::ws(9, vatt).ptrs((rm.p[1],));
    if unsafe { call_a(A_REL_META, &mut at, err) } != SiftStatus::Ok {
        return false;
    }
    let mut bf = F2AggLeafArgs::default().ws_arr([7, vty]).bs_arr([true]);
    if unsafe { call_a(A_TYPE_OP, &mut bf, err) } != SiftStatus::Ok {
        return false;
    }
    *att_out = vatt as i16;
    *type_out = vty;
    *coll_out = coll;
    *sortop_out = sortop;
    *desc_out = desc;
    *nf_out = nf;
    *nn_out = at.b[1];
    *opf_ok_out = opfam == bf.w[0];
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_ps_plan_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    f0: *mut f64,
    f1: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let pred = if !a0.is_null() {
                a.w[0] = 1;
                a.p[0] = a0;
                if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[1]
            } else if !b0.is_null() {
                a.w[0] = 7;
                a.b[0] = true;
                a.p[2] = b0;
                if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            } else {
                ptr::null_mut()
            };
            if pred.is_null() {
                return false;
            }
            let mut rc = F2AggLeafArgs::ws(6, 0).ptrs((c0,));
            if unsafe { call_c(200, &mut rc, err) } != SiftStatus::Ok {
                return false;
            }
            let mut imp = F2AggLeafArgs::default()
                .bs_arr([true])
                .ptrs((rc.p[0], pred));
            unsafe { call_a(A_EXPR_PRED, &mut imp, err) == SiftStatus::Ok && imp.b[0] }
        }
        1 => {
            a = F2AggLeafArgs::ws(4, 0).ptrs((a0, b0, c0));
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *f0 = a.f[0] };
            true
        }
        2 => {
            let mut sh = F2AggLeafArgs::ws(7, 0).ptrs((a0, b0));
            if unsafe { call_c(200, &mut sh, err) } != SiftStatus::Ok {
                return false;
            }
            let heap_oid = sh.w[0];
            let relid = sh.s[0] as u32;
            let mut need: *mut c_void = ptr::null_mut();
            let mut pv = F2AggLeafArgs::default()
                .ws_arr([8, relid])
                .ptrs((need, sh.p[2]));
            if unsafe { call_a(A_BMS_OP, &mut pv, err) } != SiftStatus::Ok {
                return false;
            }
            need = pv.p[0];
            let nri = unsafe { sift_pg_f2_storage::storage::leaf_bridge::pg_list_len(sh.p[3]) };
            for i in 0..nri {
                let mut rc = F2AggLeafArgs::ws(6, 0).ptrs((unsafe { pg_list_nth(sh.p[3], i) },));
                if unsafe { call_c(200, &mut rc, err) } != SiftStatus::Ok {
                    return false;
                }
                let mut pv2 = F2AggLeafArgs::default()
                    .ws_arr([8, relid])
                    .ptrs((need, rc.p[0]));
                if unsafe { call_a(A_BMS_OP, &mut pv2, err) } != SiftStatus::Ok {
                    return false;
                }
                need = pv2.p[0];
            }
            unsafe {
                *c0.cast::<*mut c_void>() = need;
                *d0.cast::<u32>() = heap_oid;
            }
            true
        }
        3 => {
            a = F2AggLeafArgs::default()
                .ws_arr([9, INT8OID])
                .ss_arr([-1, 8])
                .bs_arr([false, true]);
            if unsafe { call_a(A_STR_NODE, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *c0.cast::<*mut c_void>() = a.p[0] };
            true
        }
        4 => {
            a = F2AggLeafArgs::ws(5, 0)
                .ptrs((a0, b0, c0))
                .fs_arr([unsafe { *f0 }]);
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *f0 = a.f[0];
                *f1 = a.f[1];
            }
            true
        }
        5 => {
            a = F2AggLeafArgs::ws(2, 0).ptrs((a0, b0, c0));
            unsafe {
                let ds = d0.cast::<f64>();
                a.f[0] = *ds;
                a.f[1] = *ds.add(1);
                a.f[2] = *ds.add(2);
            }
            unsafe { call_c(200, &mut a, err) == SiftStatus::Ok }
        }
        6 => {
            let (st, r) = unsafe { F2AggLeafArgs::ws(6, 0).ptrs((a0,)).run_c(200, err) };
            if st == SiftStatus::Ok {
                unsafe { *b0.cast::<*mut c_void>() = r.p[0] };
            }
            st == SiftStatus::Ok && r.b[0]
        }
        7 => {
            let (st, et) = unsafe {
                F2AggLeafArgs::ws(3, 0)
                    .ptrs((a0,))
                    .run_a(A_NODE_UNPACK, err)
            };
            if st != SiftStatus::Ok {
                return false;
            }
            let t = et.w[0];
            let ints = c0.cast::<c_int>();
            let mut pok = true;
            if unsafe { *ints } != 0 {
                let (st, _) = unsafe {
                    sift_pg_f2_storage::storage::leaf_bridge::pg_placeholder_datum(
                        t, false, &mut pok, err,
                    )
                };
                if st != SiftStatus::Ok {
                    return false;
                }
            }
            unsafe { *ints.add(1) = t as c_int };
            pok
        }
        8 => {
            let ints = c0.cast::<c_int>();
            let opno = unsafe { *ints } as u32;
            a.w[0] = 12;
            a.w[1] = opno;
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            let lst = a.p[0];
            let len = unsafe { pg_list_len(lst) };
            let mut strat = 0i32;
            for i in 0..len {
                let s = unsafe { pg_list_nth_int(lst, i) };
                if (1..=5).contains(&s) {
                    strat = s;
                    break;
                }
            }
            if strat == 0 {
                return false;
            }
            let mut oc = F2AggLeafArgs::default().ws_arr([9, opno]);
            if unsafe { call_a(A_TYPE_OP, &mut oc, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *ints.add(1) = strat;
                *ints.add(2) = oc.w[0] as c_int;
            }
            true
        }
        9 => {
            let ints = c0.cast::<c_int>();
            let arg = if !b0.is_null() {
                b0
            } else if unsafe { *ints.add(4) } == 0 {
                let mut bc = F2AggLeafArgs::ws(7, 0).bs_arr([true]);
                if unsafe { call_a(A_STR_NODE, &mut bc, err) } != SiftStatus::Ok {
                    return false;
                }
                bc.p[0]
            } else {
                let mut nc = F2AggLeafArgs::default().ws_arr([8, unsafe { *ints.add(2) } as u32]);
                if unsafe { call_a(A_STR_NODE, &mut nc, err) } != SiftStatus::Ok {
                    return false;
                }
                nc.p[0]
            };
            let mut m6 = F2AggLeafArgs::ws(14, 0);
            unsafe {
                m6.s[0] = *ints;
                m6.s[1] = *ints.add(1);
                m6.s[2] = *ints.add(2);
                m6.s[3] = *ints.add(3);
                m6.i[0] = i64::from(*ints.add(4));
                m6.i[1] = i64::from(*ints.add(5));
            }
            if unsafe { call_a(A_LIST_OP, &mut m6, err) } != SiftStatus::Ok {
                return false;
            }
            let mut m2 = F2AggLeafArgs::ws(13, 2).ptrs((m6.p[0], arg));
            if unsafe { call_a(A_LIST_OP, &mut m2, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *d0.cast::<*mut c_void>() = m2.p[0] };
            true
        }
        _ => {
            a = F2AggLeafArgs::default()
                .ws_arr([7, unsafe { *a0.cast::<u32>() }])
                .ss_arr([unsafe { *c0.cast::<c_int>() }]);
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<u32>() = a.w[0] };
            true
        }
    }
}

unsafe fn ps_eval_qual(node: *mut c_void, b: *mut CProjSortBody, err: *mut SiftErrBuf) -> bool {
    let mut ni = F2AggLeafArgs::ws(8, 0).ptrs((node,));
    unsafe { call_c(200, &mut ni, err) };
    let sc = ni.p[1];
    let ec = ni.p[4];
    let qual = ni.p[7];
    let vet_slot = unsafe { (*b).vet_slot };
    let mut eq = F2AggLeafArgs::ws(9, 18).ptrs((sc, vet_slot));
    unsafe { call_c(200, &mut eq, err) };
    let target = if eq.b[0] {
        vet_slot
    } else {
        let mut cp = F2AggLeafArgs::ws(9, 17).ptrs((sc, vet_slot));
        if unsafe { call_c(200, &mut cp, err) } != SiftStatus::Ok {
            return false;
        }
        cp.p[0]
    };
    let mut se = F2AggLeafArgs::ws(9, 21).ptrs((ec, target));
    unsafe { call_c(200, &mut se, err) };
    let mut qv = F2AggLeafArgs::ws(9, 19).ptrs((qual, ec));
    let ok = unsafe { call_c(200, &mut qv, err) == SiftStatus::Ok && qv.b[0] };
    let mut rs = F2AggLeafArgs::ws(9, 20).ptrs((ec,));
    unsafe { call_c(200, &mut rs, err) };
    ok
}

pub(crate) unsafe fn sift_pg_ps_exec_op(
    op: c_int,
    node: *mut c_void,
    b: *mut CProjSortBody,
    a0: *mut c_void,
    u0: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut ni = F2AggLeafArgs::ws(8, 0).ptrs((node,));
    unsafe { call_c(200, &mut ni, err) };
    let (cpriv, sc_slot, snap, heap, ec, per_tup, qcx) = (
        ni.p[0], ni.p[1], ni.p[2], ni.p[3], ni.p[4], ni.p[5], ni.p[6],
    );
    let br = unsafe { &mut *b };
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            unsafe { *a0.cast::<*mut c_void>() = cpriv };
            true
        }
        1 => {
            a = F2AggLeafArgs::ws(9, 5)
                .ptrs((br.fetch, snap, a0))
                .us_arr([u0]);
            unsafe { call_c(200, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        2 => {
            if sc_slot != a0 {
                a.w[0] = 9;
                a.s[0] = 17;
                a.p[0] = sc_slot;
                a.p[1] = a0;
                return unsafe { call_c(200, &mut a, err) == SiftStatus::Ok };
            }
            true
        }
        3 => unsafe { ps_eval_qual(node, b, err) },
        4 => {
            a = F2AggLeafArgs::ws(9, 0).ptrs((heap, snap));
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            let scan = a.p[0];
            let sp = unsafe { &*br.spec };
            if sp.norder == 0 {
                br.rel_scan = scan;
                return true;
            }
            let mut rm = F2AggLeafArgs::default().ptrs((heap,));
            if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
                return false;
            }
            let td = rm.p[1];
            let old = unsafe { pg_mcxt_switch(br.cx.cast()) };
            let mut ts = F2AggLeafArgs::default()
                .ws_arr([9])
                .ss_arr([8, sp.norder])
                .ptrs((
                    td,
                    sp.heap_att.as_ptr().cast_mut(),
                    sp.sortop.as_ptr().cast_mut(),
                    sp.collid.as_ptr().cast_mut(),
                    sp.nulls_first.as_ptr().cast_mut(),
                ));
            let st1 = unsafe { call_c(200, &mut ts, err) };
            br.sort = ts.p[0];
            let mut sl = F2AggLeafArgs::ws(9, 15).bs_arr([true]).ptrs((td,));
            let st2 = if st1 == SiftStatus::Ok {
                unsafe { call_c(200, &mut sl, err) }
            } else {
                st1
            };
            br.sort_slot = sl.p[0];
            unsafe { pg_mcxt_switch(old) };
            if st2 != SiftStatus::Ok {
                return false;
            }
            if sp.limit > 0 {
                let mut sb = F2AggLeafArgs::ws(9, 9)
                    .ptrs((br.sort,))
                    .is_arr([i64::from(sp.limit)]);
                if unsafe { call_c(200, &mut sb, err) } != SiftStatus::Ok {
                    return false;
                }
            }
            loop {
                let mut gn = F2AggLeafArgs::ws(9, 1).ptrs((scan, br.vet_slot));
                if unsafe { call_c(200, &mut gn, err) } != SiftStatus::Ok {
                    return false;
                }
                if !gn.b[0] {
                    break;
                }
                let mut cfi = F2AggLeafArgs::default();
                if unsafe { call_a(A_ERR_OP, &mut cfi, err) } != SiftStatus::Ok {
                    return false;
                }
                if unsafe { ps_eval_qual(node, b, err) } {
                    let mut pt = F2AggLeafArgs::ws(9, 10).ptrs((br.sort, br.vet_slot));
                    if unsafe { call_c(200, &mut pt, err) } != SiftStatus::Ok {
                        return false;
                    }
                }
            }
            let mut es = F2AggLeafArgs::ws(9, 2).ptrs((scan,));
            let _ = unsafe { call_c(200, &mut es, err) };
            let mut pf = F2AggLeafArgs::ws(9, 11).ptrs((br.sort,));
            unsafe { call_c(200, &mut pf, err) == SiftStatus::Ok }
        }
        5 => {
            a = F2AggLeafArgs::ws(9, 6)
                .ptrs((
                    if !br.index.is_null() {
                        br.index.cast()
                    } else {
                        heap
                    },
                    snap,
                ))
                .bs_arr([br.index.is_null()]);
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            let mut mc =
                F2AggLeafArgs::default().ptrs((qcx, c"sift proj sort scan".as_ptr().cast_mut()));
            if unsafe { call_a(A_MCXT_CREATE, &mut mc, err) } != SiftStatus::Ok {
                return false;
            }
            br.cx = mc.p[0];
            unsafe { *a0.cast::<*mut c_void>() = ec };
            true
        }
        6 => {
            a = F2AggLeafArgs::ws(9, 14).ptrs((heap,));
            if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            br.vet_slot = a.p[0];
            let mut ft = F2AggLeafArgs::ws(9, 3).ptrs((heap,));
            if unsafe { call_c(200, &mut ft, err) } != SiftStatus::Ok {
                return false;
            }
            br.fetch = ft.p[0];
            unsafe {
                let p = a0.cast::<*mut c_void>();
                *p = heap;
                *p.add(1) = snap;
            }
            true
        }
        7 => {
            for (sub, p) in [
                (13, br.sort),
                (2, br.rel_scan),
                (4, br.fetch),
                (16, br.vet_slot),
                (16, br.sort_slot),
            ] {
                if !p.is_null() {
                    let _ = unsafe { F2AggLeafArgs::ws(9, sub).ptrs((p,)).run_c(200, err) };
                }
            }
            if br.vmbuf != INVALID_BUFFER {
                let _ = unsafe {
                    F2AggLeafArgs::default()
                        .ws_arr([9])
                        .ss_arr([25, br.vmbuf])
                        .run_c(200, err)
                };
            }
            unsafe {
                let start = offset_of!(CProjSortBody, sort);
                let end = offset_of!(CProjSortBody, began);
                ptr::write_bytes(b.cast::<u8>().add(start), 0, end - start);
            }
            br.vmbuf = INVALID_BUFFER;
            true
        }
        8 => {
            if u0 != 0 {
                a.w[0] = 9;
                a.s[0] = 22;
                a.p[0] = sc_slot;
                unsafe { call_c(200, &mut a, err) };
            }
            unsafe {
                let p = a0.cast::<*mut c_void>();
                *p = sc_slot;
                *p.add(1) = snap;
                *p.add(2) = heap;
                *p.add(3) = per_tup;
            }
            true
        }
        9 | 10 => {
            let (s, p0, p1) = if op == 9 {
                (1, br.rel_scan, br.vet_slot)
            } else {
                (12, br.sort, br.sort_slot)
            };
            unsafe { F2AggLeafArgs::ws(9, s).ptrs((p0, p1)).ok_c(200, err) }
        }
        11 => unsafe { F2AggLeafArgs::ws(9, 7).ptrs((node,)).run_c(200, err).0 == SiftStatus::Ok },
        _ => {
            let es = unsafe { *a0.cast::<*mut c_void>() };
            let pname = unsafe { *a0.cast::<*const c_char>().add(1) };
            let st = unsafe { &*(u0 as usize as *const CSiftAggSortStats) };
            let mut an = F2AggLeafArgs::ws(10, 4).ptrs((es,));
            unsafe { call_c(200, &mut an, err) };
            let analyze = an.b[0];
            if !br.derived.is_null() {
                let mut ex = F2AggLeafArgs::default()
                    .ws_arr([9])
                    .ss_arr([26, if analyze { st.nparts } else { -1 }])
                    .ptrs((br.derived, es));
                unsafe { call_c(200, &mut ex, err) };
            }
            let mut et = F2AggLeafArgs::ws(10, 0).ptrs((
                es,
                c"Projection".as_ptr().cast_mut(),
                pname.cast_mut(),
            ));
            unsafe { call_c(200, &mut et, err) };
            let sp = unsafe { &*br.spec };
            if sp.ios {
                let mut eb = F2AggLeafArgs::ws(10, 1)
                    .bs_arr([true])
                    .ptrs((es, c"Index Only".as_ptr().cast_mut()));
                unsafe { call_c(200, &mut eb, err) };
            }
            if analyze && br.began {
                let src = if !br.scan.is_null() {
                    c"Ordered projection"
                } else if sp.limit == 0 {
                    c"None"
                } else {
                    c"Base relation with bounded sort"
                };
                et.p[1] = c"Source".as_ptr().cast_mut().cast();
                et.p[2] = src.as_ptr().cast_mut().cast();
                unsafe { call_c(200, &mut et, err) };
                if sp.ios && !br.scan.is_null() {
                    let mut ei = F2AggLeafArgs::ws(10, 2)
                        .is_arr([br.nfetch])
                        .ptrs((es, c"Heap Fetches".as_ptr().cast_mut()));
                    unsafe { call_c(200, &mut ei, err) };
                }
                let rows = [
                    (c"Projection Parts Sought", i64::from(st.nseeked)),
                    (
                        c"Projection Granules Skipped",
                        i64::from(st.granules_skipped),
                    ),
                    (c"Projection Granules Read", i64::from(st.granules_read)),
                    (c"Base Parts Read", i64::from(st.nbase)),
                    (c"Base Rows Read", st.nrest_rows),
                ];
                for (k, v) in rows {
                    let mut ei = F2AggLeafArgs::ws(10, 2)
                        .is_arr([v])
                        .ptrs((es, k.as_ptr().cast_mut()));
                    unsafe { call_c(200, &mut ei, err) };
                }
            }
            true
        }
    }
}
