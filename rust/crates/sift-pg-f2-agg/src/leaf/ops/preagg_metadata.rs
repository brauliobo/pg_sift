use crate::consts::NOT_EXPR;
use crate::preagg::core::abi::{CPgEnvState, CPgNodeView, CPgRelInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SAGG_C_TEXT;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::bridge::support::sift_agg_class;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColValue;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{node_view, pg_mcxt_alloc, pg_pfree};

pub(crate) fn sift_pg_pp_note_stat(which: c_int) {
    unsafe {
        if (100..111).contains(&which) {
            let mut a = leaf::primitives::LeafAPhaseVisit {
                index0: which - 70, // 30..40 in unified phase_visit table
            };
            a.call(ptr::null_mut());
        } else if which == 6 {
            let mut a = leaf::primitives::Lengthof {
                index0: 18, // stored_opens
                value0: 1,
            };
            a.call(ptr::null_mut());
        } else if (0..=5).contains(&which) {
            if which == 0 {
                leaf::primitives::pg_pp_note_stat_impl(which, ptr::null_mut());
            } else {
                leaf::primitives::pg_pp_note_stat_impl_24_7(which, ptr::null_mut());
            }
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

pub(crate) unsafe fn copy_relname(name: *const c_char) -> Result<*mut c_char, SiftError> {
    let mut copy = name.cast_mut().cast();
    pg_try(|eb| unsafe { leaf::primitives::pstrdup(&mut copy, eb) })?;
    Ok(copy.cast())
}

pub(crate) unsafe fn copy_predicate(pred: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut copy = pred;
    pg_try(|eb| unsafe { leaf::primitives::copy_object(&mut copy, eb) })?;
    Ok(copy.cast())
}

pub(crate) unsafe fn veto_append(
    veto: *mut c_void,
    oid: u32,
    reason: *const c_char,
) -> Result<*mut c_void, SiftError> {
    let mut result = veto;
    pg_try(|eb| unsafe {
        leaf::preaggregate::preagg_veto_append(
            (&raw mut result).cast(),
            reason.cast_mut().cast(),
            oid,
            eb,
        )
    })?;
    Ok(result)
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
) -> Result<(), SiftError> {
    unsafe {
        opt_slice_mut((&raw mut *o).cast::<u8>(), size_of::<CPgRelInfo>()).fill(0);
    }
    if rel.is_null() {
        return Ok(());
    }
    let mut r0 = leaf::primitives::RelationGetDescr {
        arg0: rel.cast(),
        flag0: read_nblocks,
        ..Default::default()
    };
    pg_try(|eb| unsafe { r0.call(eb) })?;
    let mut r1 = leaf::primitives::Catalog::new(rel.cast());
    pg_try(|eb| unsafe { r1.call(eb) })?;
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
    Ok(())
}

pub(crate) fn pp_table_open(oid: u32, lockmode: c_int) -> Result<*mut HostRel, SiftError> {
    let mut relation = ptr::null_mut();
    pg_try(|eb| unsafe { leaf::primitives::table_open(&mut relation, oid, lockmode, eb) })?;
    Ok(relation.cast())
}

pub(crate) fn pp_index_open(oid: u32, lockmode: c_int) -> Result<*mut HostRel, SiftError> {
    let mut relation = ptr::null_mut();
    pg_try(|eb| unsafe { leaf::primitives::index_open(&mut relation, oid, lockmode, eb) })?;
    Ok(relation.cast())
}

pub(crate) fn pp_try_index_open_nowait(
    oid: u32,
    lockmode: c_int,
) -> Result<*mut HostRel, SiftError> {
    let mut relation = ptr::null_mut();
    pg_try(|eb| unsafe {
        leaf::primitives::try_index_open_nowait(&mut relation, oid, lockmode, &mut false, eb)
    })?;
    Ok(relation.cast())
}

pub(crate) unsafe fn pp_index_close(rel: *mut HostRel, lockmode: c_int) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::primitives::index_close(rel.cast(), lockmode, eb) })
}

pub(crate) unsafe fn pp_table_close(rel: *mut HostRel, lockmode: c_int) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::primitives::table_close(rel.cast(), lockmode, eb) })
}

pub(crate) unsafe fn pp_rel_index_list(
    rel: *mut HostRel,
    preferred: u32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let mut a = leaf::primitives::RelationGetIndexList {
        arg0: rel.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    let mut l = leaf::primitives::OidIsValid::new(preferred, a.arg0.cast());
    pg_try(|eb| unsafe { l.call(eb) })?;
    Ok(l.arg0)
}

pub(crate) fn pp_relid_relam(oid: u32) -> Result<u32, SiftError> {
    let mut method = 5;
    pg_try(|eb| unsafe { leaf::primitives::relid_relam(&mut method, oid, eb) })?;
    Ok(method)
}

pub(crate) fn pp_get_rel_name(oid: u32) -> Result<*mut c_char, SiftError> {
    let mut name = ptr::null_mut();
    pg_try(|eb| unsafe { leaf::primitives::get_rel_name(&mut name, oid, eb) })?;
    Ok(name.cast())
}

pub(crate) unsafe fn pp_rel_attno(rel: *mut HostRel, attno: c_int) -> Result<c_int, SiftError> {
    let mut a = leaf::primitives::RelationGetDescr212::new(attno, rel.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.index1)
}

pub(crate) unsafe fn pp_lookup_relid(
    schema: *const c_char,
    relname: *const c_char,
) -> Result<u32, SiftError> {
    let mut a =
        leaf::primitives::OidIsValid216::new(6, schema.cast_mut().cast(), relname.cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}

pub(crate) unsafe fn pp_index_advice(
    relid: u32,
    spec: *mut c_void,
) -> Result<(*mut c_void, u32), SiftError> {
    let mut a = leaf::primitives::RelationOpen {
        oid1: relid,
        index0: 0, // NoLock
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    let b = a.arg0;
    let mut rm = leaf::primitives::RelationGetDescr::new(b.cast());
    let _ = pg_try(|eb| unsafe { rm.call(eb) });
    let mut adv = leaf::preaggregate::AggIndexAdvice::new(b.cast(), spec);
    let res = pg_try(|eb| unsafe { adv.call(eb) });
    let mut close = leaf::primitives::RelationClose::new(b.cast());
    let _ = pg_try(|eb| unsafe { close.call(eb) });
    res?;
    Ok((adv.arg0.cast(), if rm.flag1 { rm.oid2 } else { relid }))
}

pub(crate) unsafe fn pp_f2_store_open(
    rel: *mut HostRel,
) -> Result<([*const c_void; 3], [c_int; 2]), SiftError> {
    let mut a = leaf::primitives::F2StoreOpen {
        arg0: rel.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((
        [a.arg1.cast(), a.arg2.cast(), a.arg5.cast()],
        [a.index1, i32::from(a.flag2)],
    ))
}

pub(crate) unsafe fn sift_pg_pp_node_view(
    n: *const c_void,
    strip_relabel: bool,
    o: &mut CPgNodeView,
) {
    unsafe {
        opt_slice_mut((&raw mut *o).cast::<u8>(), size_of::<CPgNodeView>()).fill(0);
        let a = node_view(n.cast(), strip_relabel);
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
                o.typid = a.type_id;
                if a.kind == 1 {
                    (o.kind, o.varno, o.subkind, o.varlevelsup) =
                        (5, a.varno, a.attno, a.levels_up);
                } else if a.kind == 2 {
                    (o.kind, o.flag, o.constval) = (6, a.is_null, a.value);
                } else {
                    (o.kind, o.flag, o.subkind) =
                        (7, a.param_kind == 0 || a.param_kind == 1, a.param_kind);
                }
                return;
            }
            _ => return,
        };
        o.kind = k;
        o.flag = fl;
        o.opno = opno;
        o.collid = coll;
        o.subkind = sub;
        o.args = args;
        o.inner = inner;
    }
}

pub use sift_pg_f2_scope::shared::CSiftPreaggDictPred;

pub(crate) fn pp_expr_commutator(opno: u32) -> Result<u32, SiftError> {
    let mut r = leaf::primitives::GetCommutator {
        oid0: 8,
        oid1: opno,
        ..Default::default()
    };
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.oid0)
}

pub(crate) fn pp_expr_element_type(typid: u32) -> Result<u32, SiftError> {
    let mut r = leaf::primitives::GetElementType {
        oid0: 1,
        oid1: typid,
        ..Default::default()
    };
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.oid0)
}

pub(crate) fn pp_expr_btree_strategy(
    opno: u32,
    typid: u32,
    is_opexpr: bool,
    use_or: bool,
) -> Result<Option<c_int>, SiftError> {
    let mut a = leaf::primitives::DefaultBtreeOpfamily::new(7, typid, is_opexpr);
    pg_try(|eb| unsafe { a.call(eb) })?;
    if a.oid0 == 0 {
        return Ok(None);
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
        pg_try(|eb| unsafe { pr.call(eb) })?;
        return Ok(Some(pr.index0));
    }
    let mut st_a =
        leaf::primitives::AggQualPrivateStrategy::new(10, fam, opno, is_opexpr || !use_or);
    pg_try(|eb| unsafe { st_a.call(eb) })?;
    Ok(Some(st_a.index0))
}

pub(crate) unsafe fn pp_expr_pred_key_value(
    typid: u32,
    val: u64,
    out: *mut SiftColValue,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { sift_r3_pred_key_value_try(typid, -1, val as usize, out, eb) })
}

pub(crate) unsafe fn pp_expr_array_values(
    elem_type: u32,
    val: u64,
    lim: u32,
) -> Result<Option<(*mut SiftColValue, c_int)>, SiftError> {
    unsafe {
        if lim > 0 {
            let mut ni = leaf::primitives::ArrayGetNitems::new(val);
            pg_try(|eb| ni.call(eb))?;
            if ni.index0 > (lim as c_int) || ni.flag0 {
                return Ok(None);
            }
        }
        let mut da = leaf::primitives::StoreDeconstructArray::new(elem_type, val);
        pg_try(|eb| da.call(eb))?;
        let n = da.index0.max(0) as usize;
        let els_p: *const usize = da.arg0.cast();
        let els = opt_slice(els_p, n);
        let nls = opt_slice(da.arg1.cast::<bool>(), n);
        let vs: *mut SiftColValue = crate::common::call_eb(|eb| {
            pg_mcxt_alloc(
                ptr::null_mut(),
                n.max(1) * size_of::<SiftColValue>(),
                0,
                true,
                eb,
            )
        })
        .inspect_err(|_| {
            pg_pfree(da.arg0.cast());
            pg_pfree(da.arg1.cast());
        })?
        .cast();
        if vs.is_null() {
            pg_pfree(da.arg0.cast());
            pg_pfree(da.arg1.cast());
            return Ok(None);
        }
        let vs_sl = opt_slice_mut(vs, n);
        let is_text = sift_agg_class(elem_type) == SAGG_C_TEXT as c_int;
        let mut nv = 0usize;
        let res = (|| -> Result<Option<(*mut SiftColValue, c_int)>, SiftError> {
            for (&el, &nl) in els.iter().zip(nls.iter()) {
                if !nl {
                    let vr = &mut vs_sl[nv];
                    pg_try(|eb| sift_r3_pred_key_value_try(elem_type, -1, el, vr, eb))?;
                    if is_text && vr.len > 0 {
                        let cp = crate::common::call_eb(|eb| {
                            pg_mcxt_alloc(ptr::null_mut(), vr.len as usize, 0, false, eb)
                        })?;
                        if cp.is_null() {
                            return Ok(None);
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
            Ok(Some((vs, nv as c_int)))
        })();
        pg_pfree(da.arg0.cast());
        pg_pfree(da.arg1.cast());
        res
    }
}

pub(crate) unsafe fn pp_expr_vqual_dict_pred(
    clause: *mut c_void,
) -> Result<Option<CSiftPreaggDictPred>, SiftError> {
    let mut a = leaf::preaggregate::AggCellsVqualDictVar {
        arg0: clause.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    if a.arg0.is_null() {
        return Ok(None);
    }
    let vu = unsafe { node_view(a.arg0.cast(), false) };
    Ok(Some(CSiftPreaggDictPred {
        node: clause.cast(),
        attno: vu.attno as i16,
        typid: vu.type_id,
        typmod: -1,
        collid: vu.collation,
        leaf: -1,
    }))
}

pub(crate) unsafe fn pp_expr_vqual_absent_leaf(clause: *mut c_void) -> Result<c_int, SiftError> {
    let mut r = leaf::preaggregate::AggCellsVqualAbsentLeaf::new(clause.cast());
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.index1)
}

pub(crate) unsafe fn pp_expr_replace_rhs_placeholder(
    clause: *mut c_void,
) -> Result<Option<*mut c_void>, SiftError> {
    unsafe {
        let node = copy_predicate(clause)?;
        if node.is_null() {
            return Ok(None);
        }
        let nu = node_view(node.cast(), false);
        let sa = nu.kind == 7;
        let rhs = nu.second;
        let ru = node_view(rhs.cast(), true);
        let ptype = ru.type_id;
        let pcoll = ru.collation;
        let ptypmod = ru.typmod;
        let mut ph_ok = false;
        let mut ph_val = 0u64;
        pg_try(|eb| {
            let (st, v) = leaf::pg_placeholder_datum(ptype, true, &mut ph_ok, eb);
            ph_val = v;
            st
        })?;
        if !ph_ok {
            return Ok(None);
        }
        let mut ti = leaf::primitives::GetTyplenbyvalalign::new(ptype);
        pg_try(|eb| ti.call(eb))?;
        let mut mc = leaf::primitives::MakeConst::new(
            ptype,
            pcoll,
            if sa { -1 } else { ptypmod },
            ti.index0,
            ph_val,
            ti.flag0,
        );
        pg_try(|eb| mc.call(eb))?;
        let raw_u = node_view(rhs.cast(), false);
        let replacement = if raw_u.kind != 9 {
            let mut rl = leaf::primitives::MakeRelabelType::new(mc.arg0.cast(), rhs.cast());
            pg_try(|eb| rl.call(eb))?;
            rl.arg0
        } else {
            mc.arg0.cast()
        };
        if let Some(cell) = sift_pg_base::sys::pg_list_nth_cell(nu.args.cast(), 1) {
            cell.byte_add(sift_pg_base::sys::pg_layout().cell_ptr)
                .cast::<*mut c_void>()
                .write(replacement.cast());
            return Ok(Some(node));
        }
        Ok(Some(ptr::null_mut()))
    }
}

pub(crate) unsafe fn pp_expr_predicate_implied_by(
    single_clause: bool,
    pred: *mut c_void,
    clauses: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut a = leaf::primitives::PredicateImpliedBy::new(single_clause, pred.cast(), clauses);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
