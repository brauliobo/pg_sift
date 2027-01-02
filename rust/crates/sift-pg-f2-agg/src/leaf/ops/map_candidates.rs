use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNUM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AM_PREAGG, SIFT_DICT_KIND_STR, SPK_STR,
    SPO_EQ,
};
use crate::preagg::core::abi::CSiftPreaggIndexSpec;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf::{custom_scan, preaggregate, primitives};
use sift_pg_f2_storage::storage::leaf::{node_view, pg_bms_free, pg_list_free, pg_list_len, pg_list_nth};
use sift_pg_f2_storage::storage::store::types_scan::CSiftPartDict;
pub(crate) fn sift_pg_map_veto_has_cost_exceeds(veto_list: Option<&sift_abi::PgList>) -> bool {
    let Some(veto_list) = veto_list else { return false };
    unsafe {
        for entry in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ptr::from_ref(veto_list).cast()) {
            let s = primitives::StrVal::new(
                sift_pg_base::pg::ast::list_iter_ptr::<c_void>(entry.cast()).nth(1).unwrap_or(ptr::null_mut()).cast(),
            )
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
    let mut a = preaggregate::AggPreaggReadsForAggs {
        index1: naggs,
        index2: nn_meas,
        value0: bloom,
        flag0: has_bcol,
        flag1: has_dist,
        flag2: is_per_fact,
        arg0: ptr::from_ref(st).cast_mut().cast(),
        arg1: rec.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
        arg2: ptr::from_ref(o.record()).cast_mut().cast(),
        arg3: ptr::from_ref(cd).cast_mut().cast(),
        arg4: dict.map_or(ptr::null_mut(), |d| ptr::from_ref(d).cast_mut()).cast(),
        arg5: ptr::from_ref(aggs).cast_mut().cast(),
        arg6: meas.as_ptr().cast_mut().cast(),
        arg7: inputs.map_or(ptr::null_mut(), |i| ptr::from_ref(i).cast_mut()).cast(),
        arg8: ptr::from_mut(gran).cast(),
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_pull_quals_attnos(
    index: &HostRel,
    fact_quals: Option<&sift_abi::PgList>,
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
            let mut bl = preaggregate::PreaggInputsAttBloom::new(rel.cast(), store_m.cast());
            pg_try(|eb| bl.call(eb))?;
            *bloom_out = bl.value0;
            Ok(rel.cast())
        }
    }
}
pub(crate) fn sift_pg_map_notnull_elem_var(quals: Option<&sift_abi::PgList>) -> c_int {
    unsafe {
        if pg_list_len(quals) != 1 {
            return -1;
        }
        let a = node_view(pg_list_nth(quals, 0).as_ptr().cast::<sift_abi::PgNode>().as_ref(), false);
        if a.kind != 5 || a.row_test || a.test_kind != 1 {
            return -1; // NullTest, !argisrow, IS_NOT_NULL (1)
        }
        let v = node_view(a.args.cast::<sift_abi::PgNode>().as_ref(), false);
        let (_, _, index_var) = pg_special_vars();
        if v.kind != 1 || v.varno != (index_var as i32) {
            return -1;
        }
        v.attno - SIFT_AGG_ELEM_VATT
    }
}
pub(crate) fn sift_pg_map_on_const_true(on: Option<&sift_abi::PgList>) -> bool {
    let Some(on) = on else { return true };
    unsafe {
        for elem in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(ptr::from_ref(on).cast()) {
            let a = node_view(elem.cast::<sift_abi::PgNode>().as_ref(), false);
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
unsafe fn map_cal_align_walk(
    node: *const sift_abi::PgNode,
    first: *const c_int,
    target_leaf: c_int,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(true);
    }
    unsafe {
        let nu = node_view(node.as_ref(), true);
        match nu.kind {
            3 => {
                if nu.count == 2 {
                    let a0 = node_view(nu.first.cast::<sift_abi::PgNode>().as_ref(), true);
                    let a1 = node_view(nu.second.cast::<sift_abi::PgNode>().as_ref(), true);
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
                            && !first.is_null()
                            && opt_slice(first, att as usize + 1)[att as usize] == target_leaf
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
                for arg in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(nu.args.cast()) {
                    if !map_cal_align_walk(arg.cast(), first, target_leaf)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            5 => map_cal_align_walk(nu.args.cast(), first, target_leaf),
            _ => Ok(true),
        }
    }
}
pub(crate) unsafe fn sift_pg_map_quals_cal_aligned(
    quals: *const sift_abi::PgList,
    first: *const c_int,
    target_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe { map_cal_align_walk(quals.cast(), first, target_leaf) }
}
pub(crate) fn sift_pg_map_quals_varattnos(
    lst: Option<&sift_abi::PgList>,
    is_fact_idx: bool,
    base_v: &HostRel,
    out: &mut [c_int],
    cap: c_int,
) -> Result<c_int, SiftError> {
    let lst = lst.map_or(ptr::null(), ptr::from_ref).cast::<c_void>();
    let base_v = base_v.as_ptr().cast::<c_void>();
    let mut rm = primitives::RelationGetDescr::new(base_v.cast());
    pg_try(|eb| unsafe { rm.call(eb) })?;
    let map_idx = is_fact_idx && rm.flag1;
    let out_sl = &mut *out;
    let mut n = 0i32;
    for q in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(lst.cast()) } {
        let nu = unsafe { node_view(q.cast::<sift_abi::PgNode>().as_ref(), false) };
        if nu.kind == 5 {
            continue; // NullTest
        }
        let mut pv = primitives::PullVarattnos::new(1, ptr::null_mut(), q.cast());
        pg_try(|eb| unsafe { pv.call(eb) })?;
        let atts = pv.arg0;
        let mut att = -1i32;
        loop {
            let nx = unsafe { primitives::BmsNextMember::new(att, atts).query() };
            att = nx.index0;
            if att < 0 {
                break;
            }
            let mut attno = att + FIRST_LOW_INVALID_HEAP_ATTNUM;
            if attno > 0 && map_idx {
                let mut fk = primitives::RelationGetDescr212::new(attno, base_v.cast());
                pg_try(|eb| unsafe { fk.call(eb) })?;
                attno = if fk.index1 > 0 { fk.index1 } else { 0 };
            }
            if attno > 0 {
                if n >= cap {
                    unsafe { pg_bms_free(atts.cast()) };
                    return Ok(-1);
                }
                out_sl[n as usize] = attno;
                n += 1;
            }
        }
        unsafe { pg_bms_free(atts.cast()) };
    }
    Ok(n)
}
pub(crate) fn sift_pg_map_load_part_dict<'a>(
    o: &GranuleOffer<'_>,
    leaf: c_int,
) -> Result<Option<&'a CSiftPartDict>, SiftError> {
    let mut oa = preaggregate::Rel1064::new(4, ptr::from_ref(o).cast_mut().cast());
    pg_try(|eb| unsafe { oa.call(eb) })?;
    let mut pd = preaggregate::PartDictLoad::new(SIFT_DICT_KIND_STR as u32, leaf, oa.arg0.cast(), oa.arg1);
    pg_try(|eb| unsafe { pd.call(eb) })?;
    Ok(unsafe { pd.arg0.cast::<CSiftPartDict>().as_ref() })
}
/// The text that the only predicate of filter `f` compares the column `want_leaf` with.
pub(crate) fn sift_pg_map_filter_eq_str<'a>(
    spec_v: &CSiftAggSpec,
    o: &GranuleOffer<'_>,
    f: c_int,
    want_leaf: c_int,
) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe {
        let Some(pi) = sift_pg_f2_storage::storage::leaf::pg_bind_single_pred(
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
        let mut a = preaggregate::AggElemEvalWhereEqStr::new(
            col,
            eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
        );
        pg_try(|eb| a.call(eb))?;
        Ok(a.flag0.then(|| opt_slice(a.arg1.cast_const().cast(), a.oid1 as usize)))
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
        let mut ba = preaggregate::AggClauseBind::new(
            pg_list_nth(a9.arg1.cast::<sift_abi::PgList>().as_ref(), f).as_ptr().cast(),
            spec_m.cast(),
            ptr::from_mut(cl_out).cast(),
        );
        pg_try(|eb| ba.call(eb))?;
        if !ba.flag0 {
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
pub(crate) unsafe fn sift_pg_map_probe_preagg_index<S, L>(
    heap_v: *mut c_void,
    base_v: *mut HostRel,
    oid: u32,
    base_oid: u32,
    fq: *const c_void,
    schema: *const S,
    preds: *const SiftColPred,
    npred: c_int,
    busy_out: &mut bool,
    has_pred_out: &mut bool,
    gl_out: &mut c_int,
    gran_out: &mut u32,
    layout_out: *mut L,
    implied_out: &mut *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let mut op = primitives::TryIndexOpenNowait { oid1: oid, index0: 1, ..Default::default() };
    pg_try(|eb| unsafe { op.call(eb) })?;
    *busy_out = op.flag0;
    let derived = op.arg0;
    if op.flag0 || derived.is_null() {
        return Ok(false);
    }
    let mut ok = false;
    let res = (|| -> Result<(), SiftError> {
        let mut rm = primitives::RelationGetDescr::new(derived.cast());
        pg_try(|eb| unsafe { rm.call(eb) })?;
        let mut ri = primitives::Catalog::new(derived.cast());
        pg_try(|eb| unsafe { ri.call(eb) })?;
        let indpred = ri.arg1;
        *has_pred_out = ri.flag0;
        let mut pb = preaggregate::DerivedPlanBaseOid::new(5, oid, heap_v.cast());
        let fq_m = fq.cast_mut();
        let mut imp = primitives::PredicateImpliedBy { arg0: indpred, arg1: fq_m.cast(), ..Default::default() };
        let dkind = crate::preagg::core::host::sift_derived_kind(rm.oid1);
        let mut pred_ok = rm.flag2 && dkind == SIFT_AM_PREAGG as u32;
        if pred_ok {
            pg_try(|eb| unsafe { pb.call(eb) })?;
            pred_ok = pb.oid0 == base_oid;
        }
        if pred_ok {
            pg_try(|eb| unsafe { imp.call(eb) })?;
            pred_ok = imp.flag0;
        }
        if pred_ok {
            let mut pr = preaggregate::DerivedBound::new(5, heap_v.cast(), derived.cast(), base_v.cast());
            pg_try(|eb| unsafe { pr.call(eb) })?;
            *gran_out = pr.oid0;
            if !pr.arg0.is_null() {
                let sp = unsafe { &*pr.arg0.cast::<CSiftPreaggIndexSpec>() };
                ok = true;
                *gl_out = sp.group_leaf;
                let lo = unsafe { &mut *layout_out.cast::<CSiftPreaggBindLayout>() };
                lo.ncubes = sp.plan.ncubes;
                unsafe {
                    sift_pg_base::guard::copy_opt(
                        sp.plan.cube.as_ptr(),
                        lo.cube.as_mut_ptr(),
                        sp.plan.ncubes.max(0) as usize,
                    );
                }
                if ri.flag0 && !schema.is_null() && npred > 0 {
                    let mut tmp: crate::preagg::core::abi::CSiftPreaggStored = FromZeros::new_zeroed();
                    tmp.index = derived.cast();
                    *implied_out = super::map_context::sift_pg_map_stored_implied_preds(
                        unsafe { &*(&raw const tmp).cast() },
                        unsafe { &*base_v },
                        unsafe { &*schema },
                        unsafe { opt_slice(preds, npred.max(0) as usize) },
                    )?;
                }
            }
        }
        Ok(())
    })();
    let mut cl = primitives::IndexClose::new(1, derived.cast());
    let close_res = pg_try(|eb| unsafe { cl.call(eb) });
    res.and(close_res)?;
    Ok(ok)
}
pub(crate) fn sift_pg_map_stored_candidates(
    heap: &HostRel,
    preferred: u32,
    veto: Option<&sift_abi::PgList>,
    out: &mut [u32],
) -> Result<c_int, SiftError> {
    unsafe {
        let cap = out.len() as c_int;
        let mut a = preaggregate::PreaggStoredCandidates::new(
            preferred,
            heap.as_ptr().cast(),
            veto.map_or(ptr::null_mut(), |v| ptr::from_ref(v).cast_mut()).cast(),
        );
        pg_try(|eb| a.call(eb))?;
        if a.arg0.is_null() {
            return Ok(0);
        }
        let oids = a.arg0;
        let len = pg_list_len(oids.cast::<sift_abi::PgList>().as_ref());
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
    let mut a = preaggregate::AggScanSrcMake::new(
        key_lookup_dims,
        dead_left,
        ptr::from_mut(u).cast(),
        ptr::from_ref(spec).cast_mut().cast(),
        ptr::from_mut(ext).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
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
    let o_m = core::ptr::from_ref(o.record()).cast_mut();
    let a = unsafe { preaggregate::F2Rel::new(o_m.cast()).query() };
    a.flag0
}
