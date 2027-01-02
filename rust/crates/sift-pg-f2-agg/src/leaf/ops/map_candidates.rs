use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNUM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AM_PREAGG, SIFT_DICT_KIND_STR, SPK_STR,
    SPO_EQ,
};
use crate::leaf::preaggregate;
use crate::preagg::core::abi::CSiftPreaggIndexSpec;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf::{custom_scan, primitives};
use sift_pg_f2_storage::storage::leaf::{node_view, pg_bms_free, pg_list_free, pg_list_len, pg_list_nth};
use sift_pg_f2_storage::storage::store::types_scan::CSiftPartDict;
pub(crate) fn sift_pg_map_veto_has_cost_exceeds(veto_list: Option<&PgList>) -> bool {
    let Some(veto_list) = veto_list else { return false };
    unsafe {
        for entry in list_iter_ptr::<c_void>(ptr::from_ref(veto_list).cast()) {
            let s =
                primitives::StrVal::new(list_iter_ptr::<c_void>(entry.cast()).nth(1).unwrap_or(ptr::null_mut()).cast())
                    .query();
            if !s.arg0.is_null() && (CStr::from_ptr(s.arg0.cast::<c_char>()).to_bytes()) == b"cube_cost_exceeds_raw" {
                return true;
            }
        }
        false
    }
}
pub(crate) fn sift_pg_map_live_subtract<R, D, A, I, G>(
    st: &sift_pg_f2_scope::shared::CSiftPreaggStored,
    rec: Option<&R>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    dict: Option<&D>,
    aggs: &A,
    naggs: c_int,
    meas: &[c_int],
    nn_meas: c_int,
    has_bcol: bool,
    has_dist: bool,
    is_per_fact: bool,
    bloom: u64,
    inputs: Option<&I>,
    gran: &mut G,
) -> Result<bool, SiftError> {
    unsafe {
        let aggs_sl = sift_pg_base::guard::opt_slice(
            ptr::from_ref(aggs).cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggCall>(),
            naggs.max(0) as usize,
        );
        let rd = super::preagg_direct::reads_for_aggs(cd, aggs_sl, meas, nn_meas, has_bcol, has_dist, is_per_fact);
        sift_pg_base::pg::pg_try_call(|| {
            crate::preagg::live::elem::sift_preagg_elem_live_subtract(
                ptr::from_ref(st).cast_mut().as_mut(),
                rec.and_then(|r| {
                    ptr::from_ref(r).cast::<sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord>().as_ref()
                }),
                o,
                Some(cd),
                dict.and_then(|d| {
                    ptr::from_ref(d)
                        .cast_mut()
                        .cast::<[crate::preagg::scope::CSiftKeyDict; crate::preagg::elem_month::SIFT_PREAGG_MAX_DIMS]>()
                        .as_mut()
                }),
                Some(&*(&raw const rd).cast()),
                bloom,
                inputs.and_then(|i| ptr::from_ref(i).cast::<sift_abi::PgBitmapset>().as_ref()),
                ptr::from_mut(gran).cast::<sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran>().as_mut(),
            )
        })
    }
}
pub(crate) fn sift_pg_map_pull_quals_attnos(
    index: &HostRel,
    fact_quals: Option<&PgList>,
    out: &mut [c_int],
) -> Result<c_int, SiftError> {
    let cap = out.len() as c_int;
    let fact_q = fact_quals.map_or(ptr::null_mut(), |q| ptr::from_ref(q).cast_mut()).cast();
    unsafe {
        let mut ri = primitives::Catalog::new(index.as_ptr().cast());
        pg_try(|eb| ri.call(eb))?;
        let mut attnos: *mut c_void = ptr::null_mut();
        for q in [ri.arg1, fact_q] {
            if !q.is_null() {
                let mut pv = primitives::PullVarattnos::new(1, attnos.cast(), q.cast());
                if let Err(e) = pg_try(|eb| pv.call(eb)) {
                    pg_bms_free(attnos.cast());
                    return Err(e);
                }
                attnos = pv.arg0.cast();
            }
        }
        let mut n = 0i32;
        let mut bit = -1i32;
        loop {
            bit = primitives::BmsNextMember::new(bit, attnos.cast()).query().index0;
            if bit < 0 {
                break;
            }
            if n >= cap {
                n = -1;
                break;
            }
            out[n as usize] = bit + FIRST_LOW_INVALID_HEAP_ATTNUM;
            n += 1;
        }
        pg_bms_free(attnos.cast());
        Ok(n)
    }
}
pub(crate) fn sift_pg_map_filter_inputs_bms<S>(
    stored_inputs: &sift_abi::PgBitmapset,
    store: &S,
    used_bits: &[u64],
    bloom_out: &mut u64,
) -> Result<*const sift_abi::PgBitmapset, SiftError> {
    let (si_m, store_m) = (ptr::from_ref(stored_inputs).cast_mut(), ptr::from_ref(store).cast_mut());
    unsafe {
        let mut cp = primitives::BmsCopy::new(si_m.cast());
        pg_try(|eb| cp.call(eb))?;
        let mut rel = cp.arg0;
        let st = &*store_m.cast::<sift_pg_table::types::CSiftF2Store>();
        let sc = &*st.schema.cast::<sift_pg_table::col::api::SiftColSchema>();
        let cols = sc.cols();
        let leaf_attno = opt_slice(st.leaf_attno, sc.ncols());
        let mut leaf = -1i32;
        loop {
            leaf = primitives::BmsNextMember::new(leaf, si_m.cast()).query().index0;
            if leaf < 0 {
                break;
            }
            let widx = (leaf >> 6) as usize;
            let is_used = widx < used_bits.len() && ((used_bits[widx] >> (leaf & 63)) & 1) != 0;
            let lu = leaf as usize;
            if lu < cols.len() && cols[lu].parent < 0 && !is_used {
                let mut al = primitives::F2StoreAttrLeaves::new(i32::from(leaf_attno[lu]), store_m.cast());
                pg_try(|eb| al.call(eb))?;
                if al.index0 == 1 {
                    let mut dl = primitives::BmsDelMember::new(leaf, rel.cast());
                    pg_try(|eb| dl.call(eb))?;
                    rel = dl.arg0.cast();
                }
            }
        }
        if primitives::BmsEqual::new(rel.cast(), si_m.cast()).query().flag0 {
            pg_bms_free(rel.cast());
            Ok(ptr::from_ref(stored_inputs))
        } else {
            *bloom_out = super::preagg_direct::inputs_att_bloom(
                rel.cast::<sift_abi::PgBitmapset>().as_ref(),
                &*store_m.cast::<sift_pg_table::types::CSiftF2Store>(),
            );
            Ok(rel.cast())
        }
    }
}
pub(crate) fn sift_pg_map_notnull_elem_var(quals: Option<&PgList>) -> c_int {
    unsafe {
        if pg_list_len(quals) != 1 {
            return -1;
        }
        let a = node_view(pg_list_nth(quals, 0).as_ptr().cast::<PgNode>().as_ref(), false);
        if a.kind != 5 || a.row_test || a.test_kind != 1 {
            return -1; // NullTest, !argisrow, IS_NOT_NULL (1)
        }
        let v = node_view(a.args.cast::<PgNode>().as_ref(), false);
        let (_, _, index_var) = pg_special_vars();
        if v.kind != 1 || v.varno != (index_var as i32) {
            return -1;
        }
        v.attno - SIFT_AGG_ELEM_VATT
    }
}
pub(crate) fn sift_pg_map_on_const_true(on: Option<&PgList>) -> bool {
    let Some(on) = on else { return true };
    unsafe {
        for elem in list_iter_ptr::<c_void>(ptr::from_ref(on).cast()) {
            let a = node_view(elem.cast::<PgNode>().as_ref(), false);
            if a.kind != 2 || a.is_null || a.type_id != BOOLOID || a.value == 0 {
                return false;
            }
        }
        true
    }
}
pub(crate) fn sift_pg_map_host_schema(
    host: &HostRel,
    is_table: bool,
    priv_rel: bool,
    first_out: &mut *const c_int,
) -> Result<*const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema, SiftError> {
    let mut a =
        primitives::F2StoreOpen { arg0: host.as_ptr().cast(), flag0: is_table, flag1: priv_rel, ..Default::default() };
    pg_try(|eb| unsafe { a.call(eb) })?;
    *first_out = a.arg2.cast();
    Ok(a.arg1.cast())
}
pub(crate) fn sift_pg_map_close_owned_pgexpr(pg: &mut sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr) {
    unsafe {
        if !pg.econtext.is_null() {
            let mut a = custom_scan::FreeExprContext::new(pg.econtext.cast());
            a.invoke(None);
        }
        if !pg.slot.is_null() {
            let mut a = custom_scan::ExecDropSingleTupleTableSlot::new(pg.slot);
            a.invoke(None);
        }
        if !pg.result_cx.is_null() {
            pg_mcxt_delete(pg.result_cx);
        }
        if let Some(cache) = pg.val_cache.as_ref() {
            pg_mcxt_delete(cache.context().as_ptr());
        }
    }
}
fn map_cal_align_walk(node: Option<&PgNode>, first: Option<&c_int>, target_leaf: c_int) -> Result<bool, SiftError> {
    let Some(node) = node else {
        return Ok(true);
    };
    let first_p = first.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        let nu = node_view(Some(node), true);
        match nu.kind {
            3 => {
                if nu.count == 2 {
                    let a0 = node_view(nu.first.cast::<PgNode>().as_ref(), true);
                    let a1 = node_view(nu.second.cast::<PgNode>().as_ref(), true);
                    let swapped = a1.kind == 1 && a0.kind == 2;
                    let (v, c) = if a0.kind == 1 && a1.kind == 2 {
                        (Some(a0), Some(a1))
                    } else if swapped {
                        (Some(a1), Some(a0))
                    } else {
                        (None, None)
                    };
                    if let (Some(v), Some(c)) = (v, c) {
                        let att = v.attno;
                        if !c.is_null
                            && c.type_id == 1082
                            && att > 0
                            && !first_p.is_null()
                            && opt_slice(first_p, att as usize + 1)[att as usize] == target_leaf
                        {
                            let mut oc = primitives::GetOpcode::new(9, nu.operator_id);
                            pg_try(|eb| oc.call(eb))?;
                            let fid = if swapped {
                                match oc.oid0 {
                                    1090 => 1088,
                                    1088 => 1090,
                                    1089 => 1087,
                                    1087 => 1089,
                                    x => x,
                                }
                            } else {
                                oc.oid0
                            };
                            let dt = i64::from(c.value as i32);
                            let ok = match fid {
                                1090 | 1087 => crate::preagg::elem_month::day_is_month_start(dt),
                                1088 | 1089 => crate::preagg::elem_month::day_is_month_end(dt),
                                _ => fid != 1086,
                            };
                            if !ok {
                                return Ok(false);
                            }
                        }
                    }
                }
                Ok(true)
            }
            4 | 6 | 7 | 8 => {
                for arg in list_iter_ptr::<c_void>(nu.args.cast()) {
                    if !map_cal_align_walk(arg.cast::<PgNode>().as_ref(), first, target_leaf)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            5 => map_cal_align_walk(nu.args.cast::<PgNode>().as_ref(), first, target_leaf),
            _ => Ok(true),
        }
    }
}
pub(crate) fn sift_pg_map_quals_cal_aligned(
    quals: Option<&PgList>,
    first: Option<&c_int>,
    target_leaf: c_int,
) -> Result<bool, SiftError> {
    map_cal_align_walk(quals.map(|q| unsafe { &*ptr::from_ref(q).cast() }), first, target_leaf)
}
pub(crate) fn sift_pg_map_quals_varattnos(
    lst: Option<&PgList>,
    is_fact_idx: bool,
    base_v: &HostRel,
    out: &mut [c_int],
    cap: c_int,
) -> Result<c_int, SiftError> {
    let lst = lst.map_or(ptr::null(), ptr::from_ref).cast::<c_void>();
    let base_v = base_v.as_ptr().cast::<c_void>();
    unsafe {
        let mut rm = primitives::RelationGetDescr::new(base_v.cast());
        pg_try(|eb| rm.call(eb))?;
        let map_idx = is_fact_idx && rm.flag1;
        let mut n = 0i32;
        for q in list_iter_ptr::<c_void>(lst.cast()) {
            let nu = node_view(q.cast::<PgNode>().as_ref(), false);
            if nu.kind == 5 {
                continue; // NullTest
            }
            let mut pv = primitives::PullVarattnos::new(1, ptr::null_mut(), q.cast());
            pg_try(|eb| pv.call(eb))?;
            let atts = pv.arg0;
            let mut att = -1i32;
            loop {
                att = primitives::BmsNextMember::new(att, atts).query().index0;
                if att < 0 {
                    break;
                }
                let mut attno = att + FIRST_LOW_INVALID_HEAP_ATTNUM;
                if attno > 0 && map_idx {
                    let mut fk = primitives::RelationGetDescr212::new(attno, base_v.cast());
                    pg_try(|eb| fk.call(eb))?;
                    attno = if fk.index1 > 0 { fk.index1 } else { 0 };
                }
                if attno > 0 {
                    if n >= cap {
                        pg_bms_free(atts.cast());
                        return Ok(-1);
                    }
                    out[n as usize] = attno;
                    n += 1;
                }
            }
            pg_bms_free(atts.cast());
        }
        Ok(n)
    }
}
pub(crate) fn sift_pg_map_load_part_dict<'a>(
    o: &GranuleOffer<'_>,
    leaf: c_int,
) -> Result<Option<&'a CSiftPartDict>, SiftError> {
    unsafe {
        let mut oa = preaggregate::Rel1064::new(4, ptr::from_ref(o).cast_mut().cast());
        pg_try(|eb| oa.call(eb))?;
        let mut pd = preaggregate::PartDictLoad::new(SIFT_DICT_KIND_STR as u32, leaf, oa.arg0.cast(), oa.arg1);
        pg_try(|eb| pd.call(eb))?;
        Ok(pd.arg0.cast::<CSiftPartDict>().as_ref())
    }
}
/// The text that the only predicate of filter `f` compares the column `want_leaf` with.
pub(crate) fn sift_pg_map_filter_eq_str<'a>(
    spec_v: &CSiftAggSpec,
    o: &GranuleOffer<'_>,
    f: c_int,
    want_leaf: c_int,
) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        let Some(pi) = super::preagg_direct::pg_bind_single_pred(
            &*ptr::from_ref(spec_v).cast::<sift_abi::handles::SiftAggSpec>(),
            f,
        )?
        else {
            return Ok(None);
        };
        if pi.oid0 != SPO_EQ || pi.oid1 != SPK_STR {
            return Ok(None);
        }
        let col = &spec_v.fcol[pi.index2 as usize];
        if col.src != SAGG_SRC_ELEM || col.derive != 0 {
            return Ok(None);
        }
        let ext = &*spec_v.ext;
        let mut ol = preaggregate::F2OfferLeaf::new(
            ext.elem.col_leaf[col.slot as usize],
            ptr::from_ref(o.record()).cast_mut().cast(),
        );
        pg_try(|eb| ol.call(eb))?;
        if ol.index1 != want_leaf {
            return Ok(None);
        }
        Ok(Some(opt_slice(pi.arg1.cast(), pi.oid3 as usize)))
    }
}
/// The text that the predicates on the elements compare the column `col` with.
pub(crate) fn sift_pg_map_where_eq_str<'a>(
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    col: c_int,
) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        let mut ptr_out: *const core::ffi::c_char = ptr::null();
        let mut len_out: u32 = 0;
        let ok = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_where_eq_str(
                sift_pg_base::pg::borrow::PgRef::from_raw(
                    eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
                ),
                col,
                Some(&mut ptr_out),
                Some(&mut len_out),
            )
        })?;
        Ok(ok.then(|| opt_slice(ptr_out.cast(), len_out as usize)))
    }
}
pub(crate) fn sift_pg_map_bind_filter_clause<C>(
    spec_v: &CSiftAggSpec,
    f: c_int,
    cl_out: &mut C,
) -> Result<(), SiftError> {
    let spec_m = ptr::from_ref(spec_v).cast_mut();
    unsafe {
        let mut a9 = preaggregate::AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut(), spec_m.cast());
        pg_try(|eb| a9.call(eb))?;
        let expr = pg_list_nth(a9.arg1.cast::<PgList>().as_ref(), f).as_ptr();
        let ok = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_bind(
                sift_pg_base::pg::mcxt_current().cast(),
                expr.cast(),
                spec_m.cast(),
                ptr::from_mut(cl_out).cast(),
            )
        })?;
        if !ok {
            let mut inv = primitives::SiftInvariant::default();
            inv.arg0 = c"FILTER clause of aggregate scan is not compiled".as_ptr().cast_mut().cast();
            pg_try(|eb| inv.call(eb))?;
        }
        Ok(())
    }
}
pub(crate) fn sift_pg_map_spec_probe_meta(base: &HostRel, base_oid: &mut u32, inval: &mut u64, cid: &mut u32) {
    let (rm, env) = unsafe {
        (primitives::RelationGetDescr::new(base.as_ptr().cast()).query(), primitives::Catalog230::default().query())
    };
    *base_oid = rm.oid0;
    *inval = env.value0;
    *cid = env.oid0;
}
pub(crate) fn sift_pg_map_probe_preagg_index<S, L>(
    heap_v: &HostRel,
    base_v: &HostRel,
    oid: u32,
    base_oid: u32,
    fq: Option<&PgList>,
    schema: Option<&S>,
    preds: &[SiftColPred],
    busy_out: &mut bool,
    has_pred_out: &mut bool,
    gl_out: &mut c_int,
    gran_out: &mut u32,
    layout_out: &mut L,
    implied_out: &mut *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    unsafe {
        let mut op = primitives::TryIndexOpenNowait { oid1: oid, index0: 1, ..Default::default() };
        pg_try(|eb| op.call(eb))?;
        *busy_out = op.flag0;
        let derived = op.arg0;
        if op.flag0 || derived.is_null() {
            return Ok(false);
        }
        let mut ok = false;
        let res = (|| -> Result<(), SiftError> {
            let mut rm = primitives::RelationGetDescr::new(derived.cast());
            pg_try(|eb| rm.call(eb))?;
            let mut ri = primitives::Catalog::new(derived.cast());
            pg_try(|eb| ri.call(eb))?;
            let indpred = ri.arg1;
            *has_pred_out = ri.flag0;
            let fq_m = fq.map_or(ptr::null_mut(), |q| ptr::from_ref(q).cast_mut());
            let mut imp = primitives::PredicateImpliedBy { arg0: indpred, arg1: fq_m.cast(), ..Default::default() };
            let dkind = crate::preagg::core::host::sift_derived_kind(rm.oid1);
            let mut pred_ok = rm.flag2 && dkind == SIFT_AM_PREAGG as u32;
            if pred_ok {
                let p_oid = sift_pg_base::pg::pg_try_call(|| {
                    sift_pg_f2_scope::preagg::pdl::derived_bind::sift_derived_plan_base_oid(heap_v, oid)
                })?;
                pred_ok = p_oid == base_oid;
            }
            if pred_ok {
                pg_try(|eb| imp.call(eb))?;
                pred_ok = imp.flag0;
            }
            if pred_ok {
                let (gran, spec_ptr) = sift_pg_base::pg::pg_try_call(|| {
                    let derived_rel = &*derived.cast::<HostRel>();
                    let bd = sift_pg_f2_scope::preagg::pdl::derived_bind::sift_derived_bound(
                        heap_v,
                        derived_rel,
                        Some(base_v),
                    );
                    let gran = sift_pg_f2_scope::preagg::pdl::preagg::sift_preagg_index_granularity(derived_rel) as u32;
                    let sp = if !bd.rel.is_null() {
                        sift_pg_f2_scope::preagg::pdl::preagg_spec::validate::sift_preagg_index_prepare(
                            heap_v,
                            derived_rel,
                            &bd,
                            false,
                        )
                    } else {
                        ptr::null()
                    };
                    (gran, sp)
                })?;
                *gran_out = gran;
                if !spec_ptr.is_null() {
                    let sp = &*spec_ptr.cast::<CSiftPreaggIndexSpec>();
                    ok = true;
                    *gl_out = sp.group_leaf;
                    let lo = &mut *ptr::from_mut(layout_out).cast::<CSiftPreaggBindLayout>();
                    lo.ncubes = sp.plan.ncubes;
                    sift_pg_base::guard::copy_opt(
                        sp.plan.cube.as_ptr(),
                        lo.cube.as_mut_ptr(),
                        sp.plan.ncubes.max(0) as usize,
                    );
                    if ri.flag0
                        && let Some(schema) = schema
                        && !preds.is_empty()
                    {
                        let mut tmp: crate::preagg::core::abi::CSiftPreaggStored = FromZeros::new_zeroed();
                        tmp.index = derived.cast();
                        *implied_out = super::map_context::sift_pg_map_stored_implied_preds(
                            &*(&raw const tmp).cast(),
                            base_v,
                            schema,
                            preds,
                        )?;
                    }
                }
            }
            Ok(())
        })();
        let mut cl = primitives::IndexClose::new(1, derived.cast());
        let close_res = pg_try(|eb| cl.call(eb));
        res.and(close_res)?;
        Ok(ok)
    }
}
pub(crate) fn sift_pg_map_stored_candidates(
    heap: &HostRel,
    preferred: u32,
    veto: Option<&PgList>,
    out: &mut [u32],
) -> Result<c_int, SiftError> {
    unsafe {
        let cap = out.len() as c_int;
        let oids = sift_pg_base::pg::pg_try_call(|| {
            crate::preagg::core::source::sift_preagg_stored_candidates(
                heap.as_ptr(),
                preferred,
                veto.map_or(ptr::null_mut(), |v| ptr::from_ref(v).cast_mut()),
            )
        })?;
        if oids.is_null() {
            return Ok(0);
        }
        let len = pg_list_len(oids.cast::<PgList>().as_ref());
        let n = len.min(cap).max(0);
        for (i, slot) in out[..n as usize].iter_mut().enumerate() {
            *slot = primitives::ListNthOid::new(3, i as c_int, oids.cast()).query().oid0;
        }
        pg_list_free(oids.cast());
        Ok(n)
    }
}
pub(crate) fn sift_pg_map_two_finish_dead_lookup<U, S, X>(
    u: &mut U,
    spec: &S,
    dead_left: c_int,
    key_lookup_dims: u32,
    ext: &mut X,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let ur = &*ptr::from_ref(u).cast::<sift_pg_f2_scope::scope::unnest::run::abi::CUnRun>();
            let host_oid = sift_pg_base::pg::RelFields::oid(&*ur.host);
            let ops = sift_pg_agg_exec::host::sift_store_ops_require(host_oid, ur.table);
            let mut fact = sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc::default();
            fact.spec = ptr::from_ref(spec).cast();
            fact.heap = ur.vet.heap.cast();
            fact.index = if ur.table { ptr::null_mut() } else { ur.host };
            fact.ops = ops.cast();
            let ext_p = ptr::from_mut(ext).cast::<crate::two::core::abi::CSiftTwoExtPlan>();
            sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_agg_two_classify_mapping_dim(
                ext_p.cast::<sift_pg_agg_plan::plan::abi::unnest::CSiftTwoExtPlan>().as_mut(),
                key_lookup_dims,
            );
            let star_ref = ur.star.cast::<sift_pg_agg_plan::plan::star::run::CSiftAggStarRun>().as_ref();
            (*ext_p).dead_lookup.dim_states =
                sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_states(star_ref).cast();
            sift_pg_agg_plan::plan::unnest::cells::two_bind::sift_two_bind_dead_lookup_plan(
                (&raw const (*ur.x).dim[dead_left as usize]).cast::<sift_pg_agg_abi::agg::CSiftAggXDim>().as_ref(),
                sift_pg_base::pg::borrow::PgRef::from_raw(
                    sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_ps(star_ref, dead_left).cast(),
                ),
                sift_pg_base::pg::borrow::PgRef::from_raw((&raw const fact).cast_mut().cast()),
                (&raw mut (*ext_p).dead_lookup)
                    .cast::<sift_pg_agg_plan::plan::abi::unnest::CSiftTwoDeadLookup>()
                    .as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw(sift_pg_base::pg::mcxt_current()),
            );
        })
    }
}
pub(crate) fn sift_pg_map_pull_only_granule<U>(
    u: &mut U,
    o: &GranuleOffer<'_>,
    sub_preds: Option<&SiftColPred>,
) -> Result<(), SiftError> {
    let mut a = preaggregate::F2PullBegin::new(
        ptr::from_mut(u).cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
        sub_preds.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut()).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_pg_map_inline_ok(o: &GranuleOffer<'_>) -> bool {
    super::preagg_direct::f2_rel_inline_ok(o)
}
