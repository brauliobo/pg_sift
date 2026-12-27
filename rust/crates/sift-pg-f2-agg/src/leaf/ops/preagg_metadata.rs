use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::preagg::core::abi::{CPgEnvState, CPgNodeView, CPgRelInfo};
use sift_pg_agg_plan::plan::bridge::support::sift_agg_class;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue;
use sift_pg_f2_storage::storage::leaf::A_REL_META;
use sift_pg_f2_storage::storage::leaf::A_REL_OPEN_CLOSE;
use sift_pg_f2_storage::storage::leaf::A_STAT_PHASE;
use sift_pg_f2_storage::storage::leaf::A_STORE_META;
use sift_pg_f2_storage::storage::leaf::A_STR_NODE;
use sift_pg_f2_storage::storage::leaf::A_TYPE_OP;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;
use sift_pg_f2_storage::storage::leaf::call_a;
use sift_pg_f2_storage::storage::leaf::call_b;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
use sift_pg_f2_storage::storage::leaf::pg_pfree;

use crate::consts::NOT_EXPR;

use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;

pub(crate) fn sift_pg_pp_note_stat(which: c_int) {
    let mut a = F2AggLeafArgs::default();
    if which >= 100 && which < 111 {
        a.s[0] = which - 70; // 30..40 in unified phase_visit table
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    } else if which == 6 {
        a.w[0] = 4;
        a.s[0] = 18; // stored_opens
        a.u[0] = 1;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    } else if (0..=5).contains(&which) {
        a.w[0] = 7;
        a.s[0] = which;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    }
}

pub(crate) fn sift_pg_pp_env(o: &mut CPgEnvState) {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    *o = CPgEnvState {
        inval: a.value0,
        cid: a.oid0,
        dbid: a.oid1,
        preagg_am: a.oid2,
        gran_rows: a.oid3,
        point_max_vals: a.oid4,
        work_mem_bytes: a.value1 as usize,
        enable_scan: a.flag0,
        agg_force: a.flag1,
        arms_noted: a.flag2,
        serializable: a.flag3,
        in_recovery: a.flag4,
    };
}

pub(crate) unsafe fn pg_string_value(node: *mut c_void) -> *const c_char {
    let args = F2AggLeafArgs::default().ptrs((node,));
    unsafe { args.qa(A_STR_NODE).p[0].cast() }
}

pub(crate) unsafe fn copy_relname(name: *const c_char, err: *mut SiftErrBuf) -> *mut c_char {
    let args = F2AggLeafArgs::ws(2, 0).ptrs((name.cast_mut(),));
    unsafe { args.ptr_a(A_STR_NODE, err) }
}

pub(crate) unsafe fn copy_predicate(pred: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let args = F2AggLeafArgs::ws(4, 0).ptrs((pred,));
    unsafe { args.ptr_a(A_STR_NODE, err) }
}

pub(crate) unsafe fn veto_append(
    veto: *mut c_void,
    oid: u32,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let args = F2AggLeafArgs::ws(0, 55)
        .ws_arr([0, oid])
        .ptrs((veto, reason.cast_mut()));
    let (status, result) = unsafe { args.run_b(107, err) };
    if status.is_ok() { result.p[0] } else { veto }
}

pub(crate) unsafe fn sift_preagg_stored_oid_allowed(oid: u32, veto: *const c_void) -> bool {
    let args = F2AggLeafArgs::ws(0, 56)
        .ws_arr([0, oid])
        .ptrs((veto.cast_mut(),));
    unsafe { args.qb(107).b[0] }
}

pub(crate) unsafe fn sift_pg_pp_rel_info(
    rel: *mut HostRel,
    read_nblocks: bool,
    o: &mut CPgRelInfo,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    if rel.is_null() {
        return;
    }
    let mut r0 = leaf::primitives::RelationGetDescr {
        arg0: rel.cast(),
        flag0: read_nblocks,
        ..Default::default()
    };
    if unsafe { r0.call(err) } != SiftStatus::Ok {
        return;
    }
    let mut r1 = leaf::primitives::Catalog::new(rel.cast());
    if unsafe { r1.call(err) } != SiftStatus::Ok {
        return;
    }
    *o = CPgRelInfo {
        oid: r0.oid0,
        am: r0.oid1,
        indrelid: r0.oid2,
        relkind: r0.index1 as u8,
        is_index: r0.flag1,
        indisvalid: r0.flag2,
        indisready: r0.flag3,
        has_pred: r1.flag0,
        has_list_lookup: r1.flag1,
        has_unnest: r1.flag2,
        natts: r0.index0,
        nblocks: r0.value0 as u32,
        relname: r0.arg2.cast(),
        unnest_opt: r1.arg2.cast(),
        indpred: r1.arg1,
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_rel_op(
    op: c_int,
    oid: u32,
    rel: *mut HostRel,
    arg: c_int,
    s0: *const c_char,
    s1: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut a = F2AggLeafArgs::default();
        match op {
            0..=2 => {
                let mut a = F2AggLeafArgs::default()
                    .ws_arr([if op == 2 { 5 } else { op as u32 }, oid])
                    .ss_arr([arg]);
                if call_a(A_REL_OPEN_CLOSE, &mut a, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.p[0]
            }
            3 => {
                let mut a = F2AggLeafArgs::ws(
                    if arg >= 100 { 7 } else { 6 },
                    if arg >= 100 { arg - 100 } else { arg },
                )
                .ptrs((rel,));
                call_a(A_REL_OPEN_CLOSE, &mut a, err);
                ptr::null_mut()
            }
            4 => {
                a.w[0] = 10;
                a.p[0] = rel.cast();
                if call_a(A_REL_META, &mut a, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let mut l = leaf::primitives::OidIsValid::new(oid, a.p[0]);
                if l.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                l.arg0
            }
            5 | 6 => {
                let (st, r) = F2AggLeafArgs::default()
                    .ws_arr([if op == 5 { 5 } else { 4 }, oid])
                    .run_a(A_REL_META, err);
                if st != SiftStatus::Ok {
                    ptr::null_mut()
                } else if op == 5 {
                    r.w[0] as usize as *mut c_void
                } else {
                    r.p[0]
                }
            }
            7 => {
                let mut a = leaf::primitives::RelationGetDescr212::new(arg, rel.cast());
                if a.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.index1 as isize as *mut c_void
            }
            8 => {
                let mut a = leaf::primitives::OidIsValid216::new(
                    6,
                    s0.cast_mut().cast(),
                    s1.cast_mut().cast(),
                );
                if a.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.oid0 as usize as *mut c_void
            }
            10 => {
                a.w[0] = 2;
                a.w[1] = oid;
                a.s[0] = 0; // NoLock
                if call_a(A_REL_OPEN_CLOSE, &mut a, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let b = a.p[0];
                let mut rm = leaf::primitives::RelationGetDescr::new(b);
                rm.call(err);
                let mut adv = leaf::preaggregate::AggIndexAdvice::new(b, rel.cast());
                let st = adv.call(err);
                let mut cl = leaf::primitives::RelationClose::new(b);
                cl.call(err);
                if st == SiftStatus::Ok {
                    *s0.cast_mut().cast::<*mut c_void>() = adv.arg0;
                    *s1.cast_mut().cast::<u32>() = if rm.flag1 { rm.oid2 } else { oid };
                }
                ptr::null_mut()
            }
            _ => {
                a.p[0] = rel.cast();
                if call_a(A_STORE_META, &mut a, err) == SiftStatus::Ok {
                    {
                        let p = s0.cast_mut().cast::<*const c_void>();
                        let iv = s1.cast_mut().cast::<c_int>();
                        *p = a.p[1];
                        *p.add(1) = a.p[2];
                        *p.add(2) = a.p[5];
                        *iv = a.s[1];
                        *iv.add(1) = i32::from(a.b[2]);
                    }
                }
                ptr::null_mut()
            }
        }
    }
}

pub(crate) unsafe fn sift_pg_pp_node_view(
    n: *const c_void,
    strip_relabel: bool,
    o: &mut CPgNodeView,
) {
    unsafe { ptr::write_bytes(o, 0, 1) };
    let a = unsafe { node_view(n.cast_mut(), strip_relabel) };
    let ov = &mut *o;
    let (k, fl, opno, coll, sub, args, inner): (
        u8,
        bool,
        u32,
        u32,
        c_int,
        *const c_void,
        *const c_void,
    ) = match a.kind {
        3 => (1, false, a.operator_id, a.collation, 0, a.args, ptr::null()),
        7 => (
            2,
            a.use_or,
            a.operator_id,
            a.collation,
            0,
            a.args,
            ptr::null(),
        ),
        5 => (3, a.row_test, 0, 0, a.test_kind, ptr::null(), a.args),
        6 => {
            let is_not = a.bool_op == NOT_EXPR;
            (
                if is_not { 8 } else { 4 },
                false,
                0,
                0,
                a.bool_op,
                a.args,
                if is_not { a.first } else { ptr::null() },
            )
        }
        1 | 2 | 9 => {
            ov.typid = a.type_id;
            if a.kind == 1 {
                (ov.kind, ov.varno, ov.subkind, ov.varlevelsup) =
                    (5, a.varno, a.attno, a.levels_up);
            } else if a.kind == 2 {
                (ov.kind, ov.flag, ov.constval) = (6, a.is_null, a.value);
            } else {
                (ov.kind, ov.flag, ov.subkind) =
                    (7, a.param_kind == 0 || a.param_kind == 1, a.param_kind);
            }
            return;
        }
        _ => return,
    };
    ov.kind = k;
    ov.flag = fl;
    ov.opno = opno;
    ov.collid = coll;
    ov.subkind = sub;
    ov.args = args;
    ov.inner = inner;
}

pub use sift_pg_f2_scope::shared::CSiftPreaggDictPred;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_expr_leaf(
    op: c_int,
    a0: u32,
    b0: u32,
    val: u64,
    lim: u32,
    out0: *mut c_void,
    out1: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut a = F2AggLeafArgs::default();
        match op {
            0 => {
                a.w[0] = 8;
                a.w[1] = a0;
                if call_a(A_TYPE_OP, &mut a, err) != SiftStatus::Ok {
                    return false;
                }
                *out0.cast::<u32>() = a.w[0];
                true
            }
            1 | 3 => {
                let mut a = leaf::primitives::DefaultBtreeOpfamily::new(7, b0, op == 1);
                if a.call(err) != SiftStatus::Ok || a.oid0 == 0 {
                    *out1 = 0;
                    return false;
                }
                let fam = a.oid0;
                let mut st_a =
                    leaf::primitives::AggQualPrivateStrategy::new(10, fam, a0, op == 1 || lim == 0);
                if op == 3 && lim == 0 {
                    // Only private strategy
                    let mut pr = leaf::primitives::AggQualPrivateStrategy {
                        oid0: 10,
                        oid1: fam,
                        oid2: a0,
                        flag1: true,
                        flag2: true,
                        ..Default::default()
                    };
                    if pr.call(err) != SiftStatus::Ok {
                        return false;
                    }
                    *out1 = pr.index0;
                    return true;
                }
                if st_a.call(err) != SiftStatus::Ok {
                    return false;
                }
                *out1 = st_a.index0;
                true
            }
            2 => {
                sift_r3_pred_key_value_try(a0, -1, val as usize, out0.cast(), err) == SiftStatus::Ok
            }
            4 => {
                a.w[0] = 1;
                a.w[1] = a0;
                if call_a(A_TYPE_OP, &mut a, err) != SiftStatus::Ok {
                    return false;
                }
                *out0.cast::<u32>() = a.w[0];
                true
            }
            5 => {
                if lim > 0 {
                    let mut ni = leaf::primitives::ArrayGetNitems::new(val);
                    if ni.call(err) != SiftStatus::Ok || ni.index0 > (lim as c_int) || ni.flag0 {
                        return false;
                    }
                }
                let mut da = leaf::primitives::StoreDeconstructArray::new(a0, val);
                if da.call(err) != SiftStatus::Ok {
                    return false;
                }
                let els: *const usize = da.arg0.cast();
                let nls: *const bool = da.arg1.cast();
                let n = da.index0;
                let vs: *mut SiftColValue = pg_mcxt_alloc(
                    ptr::null_mut(),
                    (n.max(1) as usize) * size_of::<SiftColValue>(),
                    0,
                    true,
                    err,
                )
                .cast();
                if vs.is_null() {
                    pg_pfree(da.arg0);
                    pg_pfree(da.arg1);

                    return false;
                }
                let is_text = sift_agg_class(a0) == SAGG_C_TEXT as c_int;
                let mut nv = 0i32;
                for i in 0..n as usize {
                    if !*nls.add(i) {
                        let dst = vs.add(nv as usize);
                        if sift_r3_pred_key_value_try(a0, -1, *els.add(i), dst, err)
                            != SiftStatus::Ok
                        {
                            pg_pfree(da.arg0);
                            pg_pfree(da.arg1);

                            return false;
                        }
                        let vr = &mut *dst;
                        if is_text && vr.len > 0 {
                            let cp = pg_mcxt_alloc(ptr::null_mut(), vr.len as usize, 0, false, err);
                            if cp.is_null() {
                                pg_pfree(da.arg0);
                                pg_pfree(da.arg1);

                                return false;
                            }

                            ptr::copy_nonoverlapping(
                                vr.v.s.cast::<u8>(),
                                cp.cast::<u8>(),
                                vr.len as usize,
                            );
                            vr.v.s = cp.cast();
                        }
                        nv += 1;
                    }
                }

                pg_pfree(da.arg0);
                pg_pfree(da.arg1);
                *out0.cast::<*mut SiftColValue>() = vs;
                *out1 = nv;

                true
            }
            6 => {
                a.s[0] = 58;
                a.p[0] = out0;
                if call_b(107, &mut a, err) != SiftStatus::Ok || a.p[0].is_null() {
                    return false;
                }
                let vu = node_view(a.p[0], false);

                *out1.cast::<CSiftPreaggDictPred>() = CSiftPreaggDictPred {
                    node: out0,
                    attno: vu.attno as i16,
                    typid: vu.type_id,
                    typmod: -1,
                    collid: vu.collation,
                    leaf: -1,
                };

                true
            }
            7 => {
                let (st, r) =
                    leaf::preaggregate::AggCellsVqualAbsentLeaf::new(out0).with_status(err);
                if st == SiftStatus::Ok {
                    *out1 = r.index1;
                }
                st == SiftStatus::Ok
            }
            8 => {
                let node: *mut c_void =
                    F2AggLeafArgs::ws(4, 0).ptrs((out0,)).ptr_a(A_STR_NODE, err);
                if node.is_null() {
                    return false;
                }
                let nu = node_view(node, false);
                let sa = nu.kind == 7;
                let rhs = nu.second;
                let ru = node_view(rhs, true);
                let ptype = ru.type_id;
                let pcoll = ru.collation;
                let ptypmod = ru.typmod;
                let mut ph_ok = false;
                let (ph_st, ph_val) = sift_pg_f2_storage::storage::leaf::pg_placeholder_datum(
                    ptype, true, &mut ph_ok, err,
                );
                if ph_st != SiftStatus::Ok || !ph_ok {
                    return false;
                }
                let ph = F2AggLeafArgs::default().us_arr([ph_val]);
                let mut ti = leaf::primitives::GetTyplenbyvalalign::new(ptype);
                if ti.call(err) != SiftStatus::Ok {
                    return false;
                }
                let mut mc = leaf::primitives::MakeConst::new(
                    ptype,
                    pcoll,
                    if sa { -1 } else { ptypmod },
                    ti.index0,
                    ph.u[0],
                    ti.flag0,
                );
                if mc.call(err) != SiftStatus::Ok {
                    return false;
                }
                let raw_u = node_view(rhs, false);
                let replacement = if raw_u.kind != 9 {
                    let mut rl = leaf::primitives::MakeRelabelType::new(mc.arg0, rhs);
                    if rl.call(err) != SiftStatus::Ok {
                        return false;
                    }
                    rl.arg0
                } else {
                    mc.arg0
                };
                // Replace `lsecond(ca)` in-place: `List.elements[1].ptr_value` (PG List: tag:4,len:4,max:4,pad:4,elements:ptr).

                let elems = *nu.args.cast::<u8>().add(16).cast::<*mut *mut c_void>();
                *elems.add(1) = replacement;
                *out1.cast::<*mut c_void>() = node;

                true
            }
            _ => {
                let mut a = leaf::primitives::PredicateImpliedBy::new(lim != 0, out0, out1.cast());
                a.call(err) == SiftStatus::Ok && a.flag0
            }
        }
    }
}
