use crate::consts::NOT_EXPR;
use crate::preagg::core::abi::{CPgEnvState, CPgNodeView, CPgRelInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan::plan::bridge::support::sift_agg_class;
use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{node_view, pg_mcxt_alloc, pg_pfree};
pub(crate) fn sift_pg_pp_note_stat(which: c_int) {
    unsafe {
        if which >= 100 && which < 111 {
            let mut a = leaf::primitives::LeafAPhaseVisit::default();
            a.index0 = which - 70; // 30..40 in unified phase_visit table

            a.call(ptr::null_mut());
        } else if which == 6 {
            let mut a = leaf::primitives::Lengthof::default();
            a.index0 = 18; // stored_opens
            a.value0 = 1;

            a.call(ptr::null_mut());
        } else if (0..=5).contains(&which) {
            if which == 0 {
                leaf::primitives::pg_pp_note_stat_impl(which, ptr::null_mut())
            } else {
                leaf::primitives::pg_pp_note_stat_impl_24_7(which, ptr::null_mut())
            };
        }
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
pub(crate) unsafe fn pg_string_value(node: *mut sift_abi::PgNode) -> *const c_char {
    let mut value = node;
    unsafe { leaf::primitives::str_val((&raw mut value).cast(), ptr::null_mut()) };
    value.cast()
}
pub(crate) unsafe fn copy_relname(name: *const c_char, err: *mut SiftErrBuf) -> *mut c_char {
    let mut copy = name.cast_mut().cast();
    if unsafe { leaf::primitives::pstrdup(&mut copy, err) }.is_ok() {
        copy.cast()
    } else {
        ptr::null_mut()
    }
}
pub(crate) unsafe fn copy_predicate(pred: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut copy = pred;
    if unsafe { leaf::primitives::copy_object(&mut copy, err) }.is_ok() {
        copy.cast()
    } else {
        ptr::null_mut()
    }
}
pub(crate) unsafe fn veto_append(
    veto: *mut c_void,
    oid: u32,
    reason: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut result = veto;
    if unsafe {
        leaf::preaggregate::preagg_veto_append(
            (&raw mut result).cast(),
            reason.cast_mut().cast(),
            oid,
            err,
        )
    }
    .is_ok()
    {
        result
    } else {
        veto
    }
}
pub(crate) unsafe fn sift_preagg_stored_oid_allowed(
    oid: u32,
    veto: *const sift_abi::PgList,
) -> bool {
    let mut allowed = false;
    unsafe {
        leaf::preaggregate::preagg_stored_oid_allowed(
            veto.cast_mut().cast(),
            oid,
            &mut allowed,
            ptr::null_mut(),
        )
    };
    allowed
}
pub(crate) unsafe fn sift_pg_pp_rel_info(
    rel: *mut HostRel,
    read_nblocks: bool,
    o: &mut CPgRelInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (&raw mut *o).cast::<u8>(),
            core::mem::size_of::<CPgRelInfo>(),
        )
        .fill(0);
        if rel.is_null() {
            return;
        }
        let mut r0 = leaf::primitives::RelationGetDescr {
            arg0: rel.cast(),
            flag0: read_nblocks,
            ..Default::default()
        };
        if r0.call(err) != SiftStatus::Ok {
            return;
        }
        #[allow(unused_unsafe)]
        let Some(r1) =
            super::ok_opt(unsafe { (leaf::primitives::Catalog::new(rel.cast())).with_status(err) })
        else {
            return;
        };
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
            indpred: r1.arg1.cast(),
        };
    }
}
pub(crate) unsafe fn pp_table_open(
    oid: u32,
    lockmode: c_int,
    err: *mut SiftErrBuf,
) -> *mut HostRel {
    let mut relation = ptr::null_mut();
    if unsafe { leaf::primitives::table_open(&mut relation, oid, lockmode, err) }.is_ok() {
        relation.cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn pp_index_open(
    oid: u32,
    lockmode: c_int,
    err: *mut SiftErrBuf,
) -> *mut HostRel {
    let mut relation = ptr::null_mut();
    if unsafe { leaf::primitives::index_open(&mut relation, oid, lockmode, err) }.is_ok() {
        relation.cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn pp_try_index_open_nowait(
    oid: u32,
    lockmode: c_int,
    err: *mut SiftErrBuf,
) -> *mut HostRel {
    let mut relation = ptr::null_mut();
    if unsafe {
        leaf::primitives::try_index_open_nowait(&mut relation, oid, lockmode, &mut false, err)
    }
    .is_ok()
    {
        relation.cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn pp_index_close(rel: *mut HostRel, lockmode: c_int, err: *mut SiftErrBuf) {
    let _ = unsafe { leaf::primitives::index_close(rel.cast(), lockmode, err) };
}

pub(crate) unsafe fn pp_table_close(rel: *mut HostRel, lockmode: c_int, err: *mut SiftErrBuf) {
    let _ = unsafe { leaf::primitives::table_close(rel.cast(), lockmode, err) };
}

pub(crate) unsafe fn pp_rel_index_list(
    rel: *mut HostRel,
    preferred: u32,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgList {
    let (st, a) = unsafe {
        leaf::primitives::RelationGetIndexList {
            arg0: rel.cast(),
            ..Default::default()
        }
        .with_status(err)
    };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let (st, l) =
        unsafe { leaf::primitives::OidIsValid::new(preferred, a.arg0.cast()).with_status(err) };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    l.arg0
}

pub(crate) unsafe fn pp_relid_relam(oid: u32, err: *mut SiftErrBuf) -> u32 {
    let mut method = 5;
    if unsafe { leaf::primitives::relid_relam(&mut method, oid, err) } == SiftStatus::Ok {
        method
    } else {
        0
    }
}

pub(crate) unsafe fn pp_get_rel_name(oid: u32, err: *mut SiftErrBuf) -> *mut c_char {
    let mut name = ptr::null_mut();
    if unsafe { leaf::primitives::get_rel_name(&mut name, oid, err) } == SiftStatus::Ok {
        name.cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn pp_rel_attno(rel: *mut HostRel, attno: c_int, err: *mut SiftErrBuf) -> c_int {
    let (st, a) =
        unsafe { leaf::primitives::RelationGetDescr212::new(attno, rel.cast()).with_status(err) };
    if st == SiftStatus::Ok { a.index1 } else { 0 }
}

pub(crate) unsafe fn pp_lookup_relid(
    schema: *const c_char,
    relname: *const c_char,
    err: *mut SiftErrBuf,
) -> u32 {
    let (st, a) = unsafe {
        leaf::primitives::OidIsValid216::new(6, schema.cast_mut().cast(), relname.cast_mut().cast())
            .with_status(err)
    };
    if st == SiftStatus::Ok { a.oid0 } else { 0 }
}

pub(crate) unsafe fn pp_index_advice(
    relid: u32,
    spec: *mut c_void,
    adv_out: *mut *mut c_void,
    tbl_out: *mut u32,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::primitives::RelationOpen {
        oid1: relid,
        index0: 0, // NoLock
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return;
    }
    let b = a.arg0;
    let (_, rm) = unsafe { leaf::primitives::RelationGetDescr::new(b.cast()).with_status(err) };
    let mut adv = leaf::preaggregate::AggIndexAdvice::new(b.cast(), spec);
    let st = unsafe { adv.call(err) };
    let _ = unsafe { leaf::primitives::RelationClose::new(b.cast()).with_status(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *adv_out = adv.arg0.cast();
            ptr::write_unaligned(tbl_out, if rm.flag1 { rm.oid2 } else { relid });
        }
    }
}

pub(crate) unsafe fn pp_f2_store_open(
    rel: *mut HostRel,
    ptrs: *mut *const c_void,
    ints: *mut c_int,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::primitives::F2StoreOpen {
        arg0: rel.cast(),
        ..Default::default()
    };
    if unsafe { a.call(err) } == SiftStatus::Ok {
        unsafe {
            *ptrs = a.arg1.cast();
            *ptrs.add(1) = a.arg2.cast();
            *ptrs.add(2) = a.arg5.cast();
            *ints = a.index1;
            *ints.add(1) = i32::from(a.flag2);
        }
    }
}
pub(crate) unsafe fn sift_pg_pp_node_view(
    n: *const c_void,
    strip_relabel: bool,
    o: &mut CPgNodeView,
) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (&raw mut *o).cast::<u8>(),
            core::mem::size_of::<CPgNodeView>(),
        )
        .fill(0);
        let a = node_view(n.cast_mut().cast(), strip_relabel);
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
}
pub use sift_pg_f2_scope::shared::CSiftPreaggDictPred;
pub(crate) unsafe fn pp_expr_commutator(opno: u32, err: *mut SiftErrBuf) -> Option<u32> {
    let (st, r) = unsafe {
        leaf::primitives::GetCommutator {
            oid0: 8,
            oid1: opno,
            ..Default::default()
        }
        .with_status(err)
    };
    (st == SiftStatus::Ok).then_some(r.oid0)
}

pub(crate) unsafe fn pp_expr_element_type(typid: u32, err: *mut SiftErrBuf) -> Option<u32> {
    let (st, r) = unsafe {
        leaf::primitives::GetElementType {
            oid0: 1,
            oid1: typid,
            ..Default::default()
        }
        .with_status(err)
    };
    (st == SiftStatus::Ok).then_some(r.oid0)
}

pub(crate) unsafe fn pp_expr_btree_strategy(
    opno: u32,
    typid: u32,
    is_opexpr: bool,
    use_or: bool,
    err: *mut SiftErrBuf,
) -> Option<c_int> {
    let mut a = leaf::primitives::DefaultBtreeOpfamily::new(7, typid, is_opexpr);
    if unsafe { a.call(err) } != SiftStatus::Ok || a.oid0 == 0 {
        return None;
    }
    let fam = a.oid0;
    if !is_opexpr && !use_or {
        let mut pr = leaf::primitives::AggQualPrivateStrategy {
            oid0: 10,
            oid1: fam,
            oid2: opno,
            flag1: true,
            flag2: true,
            ..Default::default()
        };
        if unsafe { pr.call(err) } != SiftStatus::Ok {
            return None;
        }
        return Some(pr.index0);
    }
    let mut st_a =
        leaf::primitives::AggQualPrivateStrategy::new(10, fam, opno, is_opexpr || !use_or);
    if unsafe { st_a.call(err) } != SiftStatus::Ok {
        return None;
    }
    Some(st_a.index0)
}

pub(crate) unsafe fn pp_expr_pred_key_value(
    typid: u32,
    val: u64,
    out: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { sift_r3_pred_key_value_try(typid, -1, val as usize, out, err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_expr_array_values(
    elem_type: u32,
    val: u64,
    lim: u32,
    err: *mut SiftErrBuf,
) -> Option<(*mut SiftColValue, c_int)> {
    unsafe {
        if lim > 0 {
            let mut ni = leaf::primitives::ArrayGetNitems::new(val);
            if ni.call(err) != SiftStatus::Ok || ni.index0 > (lim as c_int) || ni.flag0 {
                return None;
            }
        }
        let (st, da) =
            leaf::primitives::StoreDeconstructArray::new(elem_type, val).with_status(err);
        if st != SiftStatus::Ok {
            return None;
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
            pg_pfree(da.arg0.cast());
            pg_pfree(da.arg1.cast());
            return None;
        }
        let is_text = sift_agg_class(elem_type) == SAGG_C_TEXT as c_int;
        let mut nv = 0i32;
        for i in 0..n as usize {
            if !*nls.add(i) {
                let dst = vs.add(nv as usize);
                if sift_r3_pred_key_value_try(elem_type, -1, *els.add(i), dst, err)
                    != SiftStatus::Ok
                {
                    pg_pfree(da.arg0.cast());
                    pg_pfree(da.arg1.cast());
                    return None;
                }
                let vr = &mut *dst;
                if is_text && vr.len > 0 {
                    let cp = pg_mcxt_alloc(ptr::null_mut(), vr.len as usize, 0, false, err);
                    if cp.is_null() {
                        pg_pfree(da.arg0.cast());
                        pg_pfree(da.arg1.cast());
                        return None;
                    }
                    sift_pg_base::guard::copy_opt(
                        vr.v.s.cast::<u8>(),
                        cp.cast::<u8>(),
                        vr.len as usize,
                    );
                    vr.v.s = cp.cast();
                }
                nv += 1;
            }
        }
        pg_pfree(da.arg0.cast());
        pg_pfree(da.arg1.cast());
        Some((vs, nv))
    }
}

pub(crate) unsafe fn pp_expr_vqual_dict_pred(
    clause: *mut c_void,
    err: *mut SiftErrBuf,
) -> Option<CSiftPreaggDictPred> {
    let mut a = leaf::preaggregate::AggCellsVqualDictVar {
        arg0: clause.cast(),
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok || a.arg0.is_null() {
        return None;
    }
    let vu = unsafe { node_view(a.arg0.cast(), false) };
    Some(CSiftPreaggDictPred {
        node: clause.cast(),
        attno: vu.attno as i16,
        typid: vu.type_id,
        typmod: -1,
        collid: vu.collation,
        leaf: -1,
    })
}

pub(crate) unsafe fn pp_expr_vqual_absent_leaf(
    clause: *mut c_void,
    err: *mut SiftErrBuf,
) -> Option<c_int> {
    let (st, r) =
        unsafe { leaf::preaggregate::AggCellsVqualAbsentLeaf::new(clause.cast()).with_status(err) };
    (st == SiftStatus::Ok).then_some(r.index1)
}

pub(crate) unsafe fn pp_expr_replace_rhs_placeholder(
    clause: *mut c_void,
    err: *mut SiftErrBuf,
) -> Option<*mut c_void> {
    unsafe {
        let node = copy_predicate(clause, err);
        if node.is_null() {
            return None;
        }
        let nu = node_view(node.cast(), false);
        let sa = nu.kind == 7;
        let rhs = nu.second;
        let ru = node_view(rhs.cast(), true);
        let ptype = ru.type_id;
        let pcoll = ru.collation;
        let ptypmod = ru.typmod;
        let mut ph_ok = false;
        let (ph_st, ph_val) =
            sift_pg_f2_storage::storage::leaf::pg_placeholder_datum(ptype, true, &mut ph_ok, err);
        if ph_st != SiftStatus::Ok || !ph_ok {
            return None;
        }
        let (st, ti) = leaf::primitives::GetTyplenbyvalalign::new(ptype).with_status(err);
        if st != SiftStatus::Ok {
            return None;
        }
        let (st, mc) = leaf::primitives::MakeConst::new(
            ptype,
            pcoll,
            if sa { -1 } else { ptypmod },
            ti.index0,
            ph_val,
            ti.flag0,
        )
        .with_status(err);
        if st != SiftStatus::Ok {
            return None;
        }
        let raw_u = node_view(rhs.cast(), false);
        let replacement = if raw_u.kind != 9 {
            let (st, rl) =
                leaf::primitives::MakeRelabelType::new(mc.arg0.cast(), rhs.cast()).with_status(err);
            if st != SiftStatus::Ok {
                return None;
            }
            rl.arg0
        } else {
            mc.arg0.cast()
        };
        if let Some(cell) = sift_pg_base::sys::pg_list_nth_cell(nu.args.cast(), 1) {
            cell.byte_add(sift_pg_base::sys::pg_layout().cell_ptr)
                .cast::<*mut c_void>()
                .write(replacement.cast());
            return Some(node);
        }
        Some(ptr::null_mut())
    }
}

pub(crate) unsafe fn pp_expr_predicate_implied_by(
    single_clause: bool,
    pred: *mut c_void,
    clauses: *mut sift_abi::PgList,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::primitives::PredicateImpliedBy::new(single_clause, pred.cast(), clauses);
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
