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
use sift_pg_f2_storage::storage::leaf::{self, node_view, pg_mcxt_alloc, pg_pfree, preaggregate, primitives};

pub(crate) fn sift_pg_pp_note_stat(which: c_int) {
    unsafe {
        if (100..111).contains(&which) {
            primitives::LeafAPhaseVisit { index0: which - 70 }.invoke(None);
        } else if which == 6 {
            primitives::Lengthof { index0: 18, value0: 1 }.invoke(None);
        } else if which == 0 {
            primitives::pg_pp_note_stat_impl(which, ptr::null_mut());
        } else if (1..=5).contains(&which) {
            primitives::pg_pp_note_stat_impl_24_7(which, ptr::null_mut());
        }
    }
}

pub(crate) fn sift_pg_pp_env(o: &mut CPgEnvState) {
    let a = unsafe { primitives::Catalog230::default().query() };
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

pub(crate) fn copy_relname(name: Option<&core::ffi::CStr>) -> Result<*mut c_char, SiftError> {
    let mut copy = name.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut());
    pg_try(|eb| unsafe { primitives::pstrdup(&mut copy, eb) })?;
    Ok(copy.cast())
}

pub(crate) fn copy_predicate(pred: &sift_abi::PgNode) -> Result<*mut c_void, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::copyObjectImpl(ptr::from_ref(pred).cast()).cast())
    }
}

pub(crate) fn veto_append(
    veto: Option<&mut sift_abi::PgList>,
    oid: u32,
    reason: &core::ffi::CStr,
) -> Result<*mut c_void, SiftError> {
    let mut result = veto.map_or(ptr::null_mut(), ptr::from_mut);
    pg_try(|eb| unsafe { preaggregate::preagg_veto_append(&raw mut result, reason.as_ptr().cast_mut(), oid, eb) })?;
    Ok(result.cast())
}

pub(crate) fn sift_preagg_stored_oid_allowed(oid: u32, veto: Option<&sift_abi::PgList>) -> bool {
    let mut allowed = false;
    let veto_p = veto.map_or(ptr::null_mut(), |v| ptr::from_ref(v).cast_mut());
    unsafe { preaggregate::preagg_stored_oid_allowed(veto_p, oid, &mut allowed, ptr::null_mut()) };
    allowed
}

pub(crate) fn sift_pg_pp_rel_info(
    rel: Option<&HostRel>,
    read_nblocks: bool,
    o: &mut CPgRelInfo,
) -> Result<(), SiftError> {
    unsafe {
        opt_slice_mut((&raw mut *o).cast::<u8>(), size_of::<CPgRelInfo>()).fill(0);
        let Some(rel) = rel else { return Ok(()) };
        let rel = rel.as_ptr();
        let mut r0 = primitives::RelationGetDescr { arg0: rel.cast(), flag0: read_nblocks, ..Default::default() };
        pg_try(|eb| r0.call(eb))?;
        let mut r1 = primitives::Catalog::new(rel.cast());
        pg_try(|eb| r1.call(eb))?;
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
}

pub(crate) fn pp_table_open(oid: u32, lockmode: c_int) -> Result<*mut HostRel, SiftError> {
    let mut request = primitives::TableOpen::new(oid, lockmode);
    pg_try(|eb| unsafe { request.call(eb) })?;
    Ok(request.arg0.cast())
}

pub(crate) fn pp_index_open(oid: u32, lockmode: c_int) -> Result<*mut HostRel, SiftError> {
    let mut request = primitives::IndexOpen::new(oid, lockmode);
    pg_try(|eb| unsafe { request.call(eb) })?;
    Ok(request.arg0.cast())
}

pub(crate) fn pp_try_index_open_nowait(oid: u32, lockmode: c_int) -> Result<*mut HostRel, SiftError> {
    let mut relation = ptr::null_mut();
    pg_try(|eb| unsafe { primitives::try_index_open_nowait(&mut relation, oid, lockmode, &mut false, eb) })?;
    Ok(relation.cast())
}

pub(crate) fn pp_index_close(rel: &HostRel, lockmode: c_int) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { primitives::index_close(rel.as_ptr().cast(), lockmode, eb) })
}

pub(crate) fn pp_table_close(rel: &HostRel, lockmode: c_int) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { primitives::table_close(rel.as_ptr().cast(), lockmode, eb) })
}

pub(crate) fn pp_rel_index_list(rel: &HostRel, preferred: u32) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe {
        let mut a = primitives::RelationGetIndexList { arg0: rel.as_ptr().cast(), ..Default::default() };
        pg_try(|eb| a.call(eb))?;
        let mut l = primitives::OidIsValid::new(preferred, a.arg0.cast());
        pg_try(|eb| l.call(eb))?;
        Ok(l.arg0)
    }
}

pub(crate) fn pp_relid_relam(oid: u32) -> Result<u32, SiftError> {
    let mut method = 5;
    pg_try(|eb| unsafe { primitives::relid_relam(&mut method, oid, eb) })?;
    Ok(method)
}

pub(crate) fn pp_get_rel_name(oid: u32) -> Result<*mut c_char, SiftError> {
    let mut request = primitives::GetRelName::new(oid);
    pg_try(|eb| unsafe { request.call(eb) })?;
    Ok(request.arg0.cast())
}

pub(crate) fn pp_rel_attno(rel: &HostRel, attno: c_int) -> Result<c_int, SiftError> {
    let mut a = primitives::RelationGetDescr212::new(attno, rel.as_ptr().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.index1)
}

pub(crate) fn pp_lookup_relid(
    schema: Option<&core::ffi::CStr>,
    relname: Option<&core::ffi::CStr>,
) -> Result<u32, SiftError> {
    let mut a = primitives::OidIsValid216::new(
        6,
        schema.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()),
        relname.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}

pub(crate) fn pp_index_advice<S>(relid: u32, spec: &S) -> Result<(*mut c_void, u32), SiftError> {
    unsafe {
        let mut a = primitives::RelationOpen { oid1: relid, index0: 0, ..Default::default() };
        pg_try(|eb| a.call(eb))?;
        let b = a.arg0;
        let mut rm = primitives::RelationGetDescr::new(b.cast());
        let rm_res = pg_try(|eb| rm.call(eb));
        let mut adv = preaggregate::AggIndexAdvice::new(b.cast(), ptr::from_ref(spec).cast_mut().cast());
        let res = pg_try(|eb| adv.call(eb));
        let mut close = primitives::RelationClose::new(b.cast());
        let close_res = pg_try(|eb| close.call(eb));
        rm_res.and(res).and(close_res)?;
        Ok((adv.arg0.cast(), if rm.flag1 { rm.oid2 } else { relid }))
    }
}

pub(crate) fn pp_f2_store_open(rel: &HostRel) -> Result<([*const c_void; 3], [c_int; 2]), SiftError> {
    let mut a = primitives::F2StoreOpen { arg0: rel.as_ptr().cast(), ..Default::default() };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(([a.arg1.cast(), a.arg2.cast(), a.arg5.cast()], [a.index1, i32::from(a.flag2)]))
}

pub(crate) unsafe fn sift_pg_pp_node_view(n: *const c_void, strip_relabel: bool, o: &mut CPgNodeView) {
    unsafe {
        opt_slice_mut((&raw mut *o).cast::<u8>(), size_of::<CPgNodeView>()).fill(0);
        let a = node_view(n.cast::<sift_abi::PgNode>().as_ref(), strip_relabel);
        let (k, fl, opno, coll, sub, args, inner): (u8, bool, u32, u32, c_int, *const c_void, *const c_void) = match a
            .kind
        {
            3 => (1, false, a.operator_id, a.collation, 0, a.args, ptr::null()),
            7 => (2, a.use_or, a.operator_id, a.collation, 0, a.args, ptr::null()),
            5 => (3, a.row_test, 0, 0, a.test_kind, ptr::null(), a.args),
            6 => {
                let is_not = a.bool_op == NOT_EXPR;
                (if is_not { 8 } else { 4 }, false, 0, 0, a.bool_op, a.args, if is_not { a.first } else { ptr::null() })
            }
            1 | 2 | 9 => {
                o.typid = a.type_id;
                if a.kind == 1 {
                    (o.kind, o.varno, o.subkind, o.varlevelsup) = (5, a.varno, a.attno, a.levels_up);
                } else if a.kind == 2 {
                    (o.kind, o.flag, o.constval) = (6, a.is_null, a.value);
                } else {
                    (o.kind, o.flag, o.subkind) = (7, a.param_kind == 0 || a.param_kind == 1, a.param_kind);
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
    let mut r = primitives::GetCommutator { oid0: 8, oid1: opno, ..Default::default() };
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.oid0)
}

pub(crate) fn pp_expr_element_type(typid: u32) -> Result<u32, SiftError> {
    let mut r = primitives::GetElementType { oid0: 1, oid1: typid, ..Default::default() };
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.oid0)
}

pub(crate) fn pp_expr_btree_strategy(
    opno: u32,
    typid: u32,
    is_opexpr: bool,
    use_or: bool,
) -> Result<Option<c_int>, SiftError> {
    unsafe {
        let mut a = primitives::DefaultBtreeOpfamily::new(7, typid, is_opexpr);
        pg_try(|eb| a.call(eb))?;
        if a.oid0 == 0 {
            return Ok(None);
        }
        let fam = a.oid0;
        if !is_opexpr && !use_or {
            let mut pr = primitives::AggQualPrivateStrategy {
                oid0: 10,
                oid1: fam,
                oid2: opno,
                flag1: true,
                flag2: true,
                ..Default::default()
            };
            pg_try(|eb| pr.call(eb))?;
            return Ok(Some(pr.index0));
        }
        let mut st_a = primitives::AggQualPrivateStrategy::new(10, fam, opno, is_opexpr || !use_or);
        pg_try(|eb| st_a.call(eb))?;
        Ok(Some(st_a.index0))
    }
}

pub(crate) fn pp_expr_pred_key_value(typid: u32, val: u64, out: &mut SiftColValue) -> Result<(), SiftError> {
    *out = sift_r3_pred_key_value_try(typid, -1, val as usize)?;
    Ok(())
}

pub(crate) fn pp_expr_array_values(
    elem_type: u32,
    val: u64,
    lim: u32,
) -> Result<Option<(*mut SiftColValue, c_int)>, SiftError> {
    unsafe {
        if lim > 0 {
            let mut ni = primitives::ArrayGetNitems::new(val);
            pg_try(|eb| ni.call(eb))?;
            if ni.index0 > (lim as c_int) || ni.flag0 {
                return Ok(None);
            }
        }
        let mut da = primitives::StoreDeconstructArray::new(elem_type, val);
        pg_try(|eb| da.call(eb))?;
        let n = da.index0.max(0) as usize;
        let els_p: *const usize = da.arg0.cast();
        let els = opt_slice(els_p, n);
        let nls = opt_slice(da.arg1.cast::<bool>(), n);
        let vs: *mut SiftColValue = pg_mcxt_alloc(None, n.max(1) * size_of::<SiftColValue>(), 0, true)
            .map(|data| data.into_raw().cast::<core::ffi::c_void>())
            .inspect_err(|_| {
                pg_pfree(da.arg0);
                pg_pfree(da.arg1);
            })?
            .cast();
        if vs.is_null() {
            pg_pfree(da.arg0);
            pg_pfree(da.arg1);
            return Ok(None);
        }
        let vs_sl = opt_slice_mut(vs, n);
        let is_text = sift_agg_class(elem_type) == SAGG_C_TEXT as c_int;
        let mut nv = 0usize;
        let res = (|| -> Result<Option<(*mut SiftColValue, c_int)>, SiftError> {
            for (&el, &nl) in els.iter().zip(nls.iter()) {
                if !nl {
                    let vr = &mut vs_sl[nv];
                    *vr = sift_r3_pred_key_value_try(elem_type, -1, el)?;
                    if is_text && vr.len > 0 {
                        let cp = pg_mcxt_alloc(None, vr.len as usize, 0, false)?.into_raw().cast::<core::ffi::c_void>();
                        if cp.is_null() {
                            return Ok(None);
                        }
                        sift_pg_base::guard::copy_opt(vr.v.s.cast::<u8>(), cp.cast::<u8>(), vr.len as usize);
                        vr.v.s = cp.cast();
                    }
                    nv += 1;
                }
            }
            Ok(Some((vs, nv as c_int)))
        })();
        pg_pfree(da.arg0);
        pg_pfree(da.arg1);
        res
    }
}

pub(crate) fn pp_expr_vqual_dict_pred(clause: &sift_abi::PgNode) -> Result<Option<CSiftPreaggDictPred>, SiftError> {
    unsafe {
        let mut a =
            preaggregate::AggCellsVqualDictVar { arg0: ptr::from_ref(clause).cast_mut().cast(), ..Default::default() };
        pg_try(|eb| a.call(eb))?;
        if a.arg0.is_null() {
            return Ok(None);
        }
        let vu = node_view(a.arg0.cast::<sift_abi::PgNode>().as_ref(), false);
        Ok(Some(CSiftPreaggDictPred {
            node: ptr::from_ref(clause).cast_mut().cast(),
            attno: vu.attno as i16,
            typid: vu.type_id,
            typmod: -1,
            collid: vu.collation,
            leaf: -1,
        }))
    }
}

pub(crate) fn pp_expr_vqual_absent_leaf(clause: &sift_abi::PgNode) -> Result<c_int, SiftError> {
    let mut r = preaggregate::AggCellsVqualAbsentLeaf::new(ptr::from_ref(clause).cast_mut().cast());
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.index1)
}

pub(crate) fn pp_expr_replace_rhs_placeholder(clause: &sift_abi::PgNode) -> Result<Option<*mut c_void>, SiftError> {
    unsafe {
        let node = copy_predicate(clause)?;
        if node.is_null() {
            return Ok(None);
        }
        let nu = node_view(node.cast::<sift_abi::PgNode>().as_ref(), false);
        let sa = nu.kind == 7;
        let rhs = nu.second;
        let ru = node_view(rhs.cast::<sift_abi::PgNode>().as_ref(), true);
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
        let mut ti = primitives::GetTyplenbyvalalign::new(ptype);
        pg_try(|eb| ti.call(eb))?;
        let mut mc =
            primitives::MakeConst::new(ptype, pcoll, if sa { -1 } else { ptypmod }, ti.index0, ph_val, ti.flag0);
        pg_try(|eb| mc.call(eb))?;
        let raw_u = node_view(rhs.cast::<sift_abi::PgNode>().as_ref(), false);
        let replacement = if raw_u.kind != 9 {
            let mut rl = primitives::MakeRelabelType::new(mc.arg0.cast(), rhs.cast());
            pg_try(|eb| rl.call(eb))?;
            rl.arg0
        } else {
            mc.arg0.cast()
        };
        if let Some(cell) = sift_pg_base::sys::pg_list_nth_cell(nu.args.cast(), 1) {
            cell.byte_add(sift_pg_base::sys::pg_layout().cell_ptr).cast::<*mut c_void>().write(replacement.cast());
            return Ok(Some(node));
        }
        Ok(Some(ptr::null_mut()))
    }
}

pub(crate) fn pp_expr_predicate_implied_by(
    single_clause: bool,
    pred: Option<&sift_abi::PgNode>,
    clauses: Option<&sift_abi::PgList>,
) -> Result<bool, SiftError> {
    let mut a = primitives::PredicateImpliedBy::new(
        single_clause,
        pred.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast(),
        clauses.map_or(ptr::null_mut(), |c| ptr::from_ref(c).cast_mut()),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
