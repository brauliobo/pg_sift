use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNUM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AM_PREAGG,
    SIFT_DICT_KIND_STR, SPK_STR, SPO_EQ,
};
use crate::map::contract::CMapPartDict;
use crate::preagg::core::abi::CSiftPreaggIndexSpec;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_bms_free, pg_list_free, pg_list_len, pg_list_nth,
};
pub(crate) unsafe fn sift_pg_map_veto_has_cost_exceeds(veto_list: *const c_void) -> bool {
    for entry in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(veto_list.cast()) } {
        let s = unsafe {
            leaf::primitives::StrVal::new(
                sift_pg_base::pg::ast::list_iter_ptr::<c_void>(entry.cast())
                    .nth(1)
                    .unwrap_or(ptr::null_mut())
                    .cast(),
            )
            .query()
        };
        if !s.arg0.is_null()
            && unsafe { CStr::from_ptr(s.arg0.cast::<c_char>()).to_bytes() }
                == b"cube_cost_exceeds_raw"
        {
            return true;
        }
    }
    false
}
pub(crate) unsafe fn sift_pg_map_live_subtract<G>(
    st: *const c_void,
    rec: *const c_void,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dict: *const c_void,
    aggs: *const c_void,
    naggs: c_int,
    meas: *const c_int,
    nn_meas: c_int,
    has_bcol: bool,
    has_dist: bool,
    is_per_fact: bool,
    bloom: u64,
    inputs: *const c_void,
    gran: *mut G,
) -> Result<bool, SiftError> {
    let (st_m, rec_m, o_m, cd_m, dict_m, aggs_m, meas_m, in_m) = (
        st.cast_mut(),
        rec.cast_mut(),
        o.cast_mut(),
        cd.cast_mut(),
        dict.cast_mut(),
        aggs.cast_mut(),
        meas.cast_mut(),
        inputs.cast_mut(),
    );
    let mut a = leaf::preaggregate::AggPreaggReadsForAggs {
        index1: naggs,
        index2: nn_meas,
        value0: bloom,
        flag0: has_bcol,
        flag1: has_dist,
        flag2: is_per_fact,
        arg0: st_m.cast(),
        arg1: rec_m.cast(),
        arg2: o_m.cast(),
        arg3: cd_m.cast(),
        arg4: dict_m.cast(),
        arg5: aggs_m.cast(),
        arg6: meas_m.cast(),
        arg7: in_m.cast(),
        arg8: gran.cast(),
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_pull_quals_attnos(
    index: *mut HostRel,
    fact_quals: *mut c_void,
    out: *mut c_int,
    cap: c_int,
) -> Result<c_int, SiftError> {
    let mut ri = leaf::primitives::Catalog::new(index.cast());
    pg_try(|eb| unsafe { ri.call(eb) })?;
    let mut attnos: *mut c_void = ptr::null_mut();
    for q in [ri.arg1, fact_quals.cast()] {
        if !q.is_null() {
            let mut pv = leaf::primitives::PullVarattnos::new(1, attnos.cast(), q.cast());
            if let Err(e) = pg_try(|eb| unsafe { pv.call(eb) }) {
                unsafe { pg_bms_free(attnos.cast()) };
                return Err(e);
            }
            attnos = pv.arg0.cast();
        }
    }
    let out_sl = unsafe { opt_slice_mut(out, cap.max(0) as usize) };
    let mut n = 0i32;
    let mut bit = -1i32;
    loop {
        let nx = unsafe { leaf::primitives::BmsNextMember::new(bit, attnos.cast()).query() };
        bit = nx.index0;
        if bit < 0 {
            break;
        }
        if n >= cap {
            n = -1;
            break;
        }
        out_sl[n as usize] = bit + FIRST_LOW_INVALID_HEAP_ATTNUM;
        n += 1;
    }
    unsafe { pg_bms_free(attnos.cast()) };
    Ok(n)
}
pub(crate) unsafe fn sift_pg_map_filter_inputs_bms<S>(
    stored_inputs: *const sift_abi::PgBitmapset,
    store: *const S,
    used_bits: *const u64,
    nwords: c_int,
    bloom_out: &mut u64,
) -> Result<*const sift_abi::PgBitmapset, SiftError> {
    let (si_m, store_m) = (stored_inputs.cast_mut(), store.cast_mut());
    let mut cp = leaf::primitives::BmsCopy::new(si_m.cast());
    pg_try(|eb| unsafe { cp.call(eb) })?;
    let mut rel = cp.arg0;
    let st = unsafe { &*store.cast::<crate::preagg::core::abi::CSiftF2StoreView>() };
    let sc = unsafe { &*st.schema };
    let cols = unsafe { opt_slice(sc.cols, sc.ncols.max(0) as usize) };
    let leaf_attno = unsafe { opt_slice(st.leaf_attno, sc.ncols.max(0) as usize) };
    let used_sl = unsafe { opt_slice(used_bits, nwords.max(0) as usize) };
    let mut leaf = -1i32;
    loop {
        let nx = unsafe { leaf::primitives::BmsNextMember::new(leaf, si_m.cast()).query() };
        leaf = nx.index0;
        if leaf < 0 {
            break;
        }
        let widx = (leaf >> 6) as usize;
        let is_used = widx < used_sl.len() && ((used_sl[widx] >> (leaf & 63)) & 1) != 0;
        let lu = leaf as usize;
        if lu < cols.len() && cols[lu].parent < 0 && !is_used {
            let attno = leaf_attno[lu];
            let mut al =
                leaf::primitives::F2StoreAttrLeaves::new(i32::from(attno), store_m.cast());
            pg_try(|eb| unsafe { al.call(eb) })?;
            if al.index0 == 1 {
                let mut dl = leaf::primitives::BmsDelMember::new(leaf, rel.cast());
                pg_try(|eb| unsafe { dl.call(eb) })?;
                rel = dl.arg0.cast();
            }
        }
    }
    let eq = unsafe { leaf::primitives::BmsEqual::new(rel.cast(), si_m.cast()).query() };
    if eq.flag0 {
        unsafe { pg_bms_free(rel.cast()) };
        Ok(stored_inputs)
    } else {
        let mut bl = leaf::preaggregate::PreaggInputsAttBloom::new(rel.cast(), store_m.cast());
        pg_try(|eb| unsafe { bl.call(eb) })?;
        *bloom_out = bl.value0;
        Ok(rel.cast())
    }
}
pub(crate) unsafe fn sift_pg_map_notnull_elem_var(quals: *const sift_abi::PgList) -> c_int {
    if unsafe { pg_list_len(quals.cast()) } != 1 {
        return -1;
    }
    let a = unsafe { node_view(pg_list_nth(quals.cast(), 0).cast(), false) };
    if a.kind != 5 || a.row_test || a.test_kind != 1 {
        return -1; // NullTest, !argisrow, IS_NOT_NULL (1)
    }
    let v = unsafe { node_view(a.args.cast(), false) };
    let (_, _, index_var) = pg_special_vars();
    if v.kind != 1 || v.varno != (index_var as i32) {
        return -1;
    }
    v.attno - SIFT_AGG_ELEM_VATT
}
pub(crate) unsafe fn sift_pg_map_on_const_true(on: *const c_void) -> bool {
    for elem in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(on.cast()) } {
        let a = unsafe { node_view(elem.cast(), false) };
        if a.kind != 2 || a.is_null || a.type_id != BOOLOID || a.value == 0 {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn sift_pg_map_host_schema(
    host: *mut c_void,
    is_table: bool,
    priv_rel: bool,
    first_out: &mut *const c_int,
) -> Result<*const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema, SiftError> {
    let mut a = leaf::primitives::F2StoreOpen {
        arg0: host.cast(),
        flag0: is_table,
        flag1: priv_rel,
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    *first_out = a.arg2.cast();
    Ok(a.arg1.cast())
}
pub(crate) unsafe fn sift_pg_map_close_owned_pgexpr(pg_v: *mut c_void) {
    unsafe {
        let pg = &*pg_v.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
        if !pg.econtext.is_null() {
            let mut a = leaf::custom_scan::FreeExprContext::new(pg.econtext.cast());
            a.call(ptr::null_mut());
        }
        if !pg.slot.is_null() {
            let mut a = leaf::custom_scan::ExecDropSingleTupleTableSlot::new(pg.slot);
            a.call(ptr::null_mut());
        }
        if !pg.result_cx.is_null() {
            crate::common::sift_host_pg_mcxt_delete(pg.result_cx, ptr::null_mut());
        }
        if !pg.val_cache.is_null() {
            let ccx = *pg.val_cache.cast::<*mut c_void>();
            if !ccx.is_null() {
                crate::common::sift_host_pg_mcxt_delete(ccx.cast(), ptr::null_mut());
            }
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
    let nu = unsafe { node_view(node, true) };
    match nu.kind {
        3 => {
            if nu.count == 2 {
                let a0 = unsafe { node_view(nu.first.cast(), true) };
                let a1 = unsafe { node_view(nu.second.cast(), true) };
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
                        && unsafe { opt_slice(first, att as usize + 1)[att as usize] }
                            == target_leaf
                    {
                        let mut oc = leaf::primitives::GetOpcode::new(9, nu.operator_id);
                        pg_try(|eb| unsafe { oc.call(eb) })?;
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
            for arg in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(nu.args.cast()) } {
                if !unsafe { map_cal_align_walk(arg.cast(), first, target_leaf)? } {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        5 => unsafe { map_cal_align_walk(nu.args.cast(), first, target_leaf) },
        _ => Ok(true),
    }
}
pub(crate) unsafe fn sift_pg_map_quals_cal_aligned(
    quals: *const sift_abi::PgList,
    first: *const c_int,
    target_leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe { map_cal_align_walk(quals.cast(), first, target_leaf) }
}
pub(crate) unsafe fn sift_pg_map_quals_varattnos(
    lst: *const c_void,
    is_fact_idx: bool,
    base_v: *mut c_void,
    out: *mut c_int,
    cap: c_int,
) -> Result<c_int, SiftError> {
    let mut rm = leaf::primitives::RelationGetDescr::new(base_v.cast());
    pg_try(|eb| unsafe { rm.call(eb) })?;
    let map_idx = is_fact_idx && rm.flag1;
    let out_sl = unsafe { opt_slice_mut(out, cap.max(0) as usize) };
    let mut n = 0i32;
    for q in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(lst.cast()) } {
        let nu = unsafe { node_view(q.cast(), false) };
        if nu.kind == 5 {
            continue; // NullTest
        }
        let mut pv = leaf::primitives::PullVarattnos::new(1, ptr::null_mut(), q.cast());
        pg_try(|eb| unsafe { pv.call(eb) })?;
        let atts = pv.arg0;
        let mut att = -1i32;
        loop {
            let nx = unsafe { leaf::primitives::BmsNextMember::new(att, atts).query() };
            att = nx.index0;
            if att < 0 {
                break;
            }
            let mut attno = att + FIRST_LOW_INVALID_HEAP_ATTNUM;
            if attno > 0 && map_idx {
                let mut fk = leaf::primitives::RelationGetDescr212::new(attno, base_v.cast());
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
pub(crate) unsafe fn sift_pg_map_load_part_dict(
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    out_v: &mut CMapPartDict,
    raw_out: &mut *const c_void,
) -> Result<bool, SiftError> {
    let o_m = o.cast_mut();
    let mut oa = leaf::preaggregate::Rel1064::new(4, o_m.cast());
    pg_try(|eb| unsafe { oa.call(eb) })?;
    let mut pd = leaf::preaggregate::PartDictLoad::new(
        SIFT_DICT_KIND_STR as u32,
        leaf,
        oa.arg0.cast(),
        oa.arg1,
    );
    pg_try(|eb| unsafe { pd.call(eb) })?;
    if pd.arg0.is_null() {
        return Ok(false);
    }
    let d = unsafe {
        &*pd.arg0
            .cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftPartDict>()
    };
    *out_v = CMapPartDict {
        n: d.n,
        off: d.off,
        bytes: d.bytes.cast::<u8>(),
    };
    *raw_out = pd.arg0.cast();
    Ok(true)
}
pub(crate) unsafe fn sift_pg_map_filter_eq_str(
    spec_v: *const CSiftAggSpec,
    o: *const CSiftF2GranOffer,
    f: c_int,
    want_leaf: c_int,
    bytes_out: &mut *const u8,
    len_out: &mut u32,
) -> Result<bool, SiftError> {
    let mut pi_opt = None;
    pg_try(|eb| {
        pi_opt = unsafe {
            sift_pg_f2_storage::storage::leaf::pg_bind_single_pred(spec_v.cast(), f, eb)
        };
        sift_abi::SiftStatus::Ok
    })?;
    let Some(pi) = pi_opt else {
        return Ok(false);
    };
    if pi.oid0 != SPO_EQ || pi.oid1 != SPK_STR {
        return Ok(false);
    }
    let sp = unsafe { &*spec_v };
    let col = &sp.fcol[pi.index2 as usize];
    if col.src != SAGG_SRC_ELEM || col.derive != 0 {
        return Ok(false);
    }
    let ext = unsafe { &*sp.ext };
    let o_m = o.cast_mut();
    let mut ol = leaf::preaggregate::F2OfferLeaf::new(
        ext.elem.col_leaf[col.slot as usize],
        o_m.cast(),
    );
    pg_try(|eb| unsafe { ol.call(eb) })?;
    if ol.index1 != want_leaf {
        return Ok(false);
    }
    *bytes_out = pi.arg1.cast();
    *len_out = pi.oid3;
    Ok(true)
}
pub(crate) unsafe fn sift_pg_map_where_eq_str(
    eev: *const sift_abi::handles::SiftAggElemEval,
    col: c_int,
    bytes_out: &mut *const u8,
    len_out: &mut u32,
) -> Result<bool, SiftError> {
    let eev_m = eev.cast_mut();
    let mut a = leaf::preaggregate::AggElemEvalWhereEqStr::new(col, eev_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    *bytes_out = a.arg1.cast();
    *len_out = a.oid1;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_bind_filter_clause<C>(
    spec_v: *const c_void,
    f: c_int,
    cl_out: *mut C,
) -> Result<(), SiftError> {
    let spec_m = spec_v.cast_mut();
    let mut a9 = leaf::preaggregate::AggSpecNvec::new(
        9,
        ptr::null_mut(),
        ptr::null_mut(),
        spec_m.cast(),
    );
    pg_try(|eb| unsafe { a9.call(eb) })?;
    let mut ba = leaf::preaggregate::AggClauseBind::new(
        unsafe { pg_list_nth(a9.arg1.cast(), f).cast() },
        spec_m.cast(),
        cl_out.cast(),
    );
    pg_try(|eb| unsafe { ba.call(eb) })?;
    if !ba.flag0 {
        let mut inv = leaf::primitives::SiftInvariant::default();
        let msg_m = c"FILTER clause of aggregate scan is not compiled"
            .as_ptr()
            .cast_mut();
        inv.arg0 = msg_m.cast();
        pg_try(|eb| unsafe { inv.call(eb) })?;
    }
    Ok(())
}
pub(crate) unsafe fn sift_pg_map_spec_probe_meta(
    base: *mut u8,
    base_oid: &mut u32,
    inval: &mut u64,
    cid: &mut u32,
) {
    let rm = unsafe { leaf::primitives::RelationGetDescr::new(base.cast()).query() };
    let env = unsafe { leaf::primitives::Catalog230::default().query() };
    *base_oid = rm.oid0;
    *inval = env.value0;
    *cid = env.oid0;
}
pub(crate) unsafe fn sift_pg_map_probe_preagg_index<S, L>(
    heap_v: *mut c_void,
    base_v: *mut c_void,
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
    let mut op = leaf::primitives::TryIndexOpenNowait {
        oid1: oid,
        index0: 1,
        ..Default::default()
    };
    pg_try(|eb| unsafe { op.call(eb) })?;
    *busy_out = op.flag0;
    let derived = op.arg0;
    if op.flag0 || derived.is_null() {
        return Ok(false);
    }
    let mut ok = false;
    let res = (|| -> Result<(), SiftError> {
        let mut rm = leaf::primitives::RelationGetDescr::new(derived.cast());
        pg_try(|eb| unsafe { rm.call(eb) })?;
        let mut ri = leaf::primitives::Catalog::new(derived.cast());
        pg_try(|eb| unsafe { ri.call(eb) })?;
        let indpred = ri.arg1;
        *has_pred_out = ri.flag0;
        let mut pb = leaf::preaggregate::DerivedPlanBaseOid::new(5, oid, heap_v.cast());
        let fq_m = fq.cast_mut();
        let mut imp = leaf::primitives::PredicateImpliedBy {
            arg0: indpred,
            arg1: fq_m.cast(),
            ..Default::default()
        };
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
            let mut pr = leaf::preaggregate::DerivedBound::new(
                5,
                heap_v.cast(),
                derived.cast(),
                base_v.cast(),
            );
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
                    let mut tmp: crate::preagg::core::abi::CSiftPreaggStored =
                        FromZeros::new_zeroed();
                    tmp.index = derived.cast();
                    *implied_out = unsafe {
                        super::map_context::sift_pg_map_stored_implied_preds(
                            (&raw const tmp).cast(),
                            base_v.cast(),
                            schema.cast(),
                            preds.cast(),
                            npred,
                        )?
                    };
                }
            }
        }
        Ok(())
    })();
    let mut cl = leaf::primitives::IndexClose::new(1, derived.cast());
    let close_res = pg_try(|eb| unsafe { cl.call(eb) });
    res.and(close_res)?;
    Ok(ok)
}
pub(crate) unsafe fn sift_pg_map_stored_candidates(
    heap: *mut HostRel,
    preferred: u32,
    veto: *mut c_void,
    out: *mut u32,
    cap: c_int,
) -> Result<c_int, SiftError> {
    let mut a =
        leaf::preaggregate::PreaggStoredCandidates::new(preferred, heap.cast(), veto.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    if a.arg0.is_null() {
        return Ok(0);
    }
    let oids = a.arg0;
    let len = unsafe { pg_list_len(oids.cast()) };
    let n = len.min(cap).max(0);
    let out_sl = unsafe { opt_slice_mut(out, n as usize) };
    for (i, slot) in out_sl.iter_mut().enumerate() {
        let g = unsafe { leaf::primitives::ListNthOid::new(3, i as c_int, oids.cast()).query() };
        *slot = g.oid0;
    }
    unsafe { pg_list_free(oids.cast()) };
    Ok(n)
}
pub(crate) unsafe fn sift_pg_map_two_finish_dead_lookup<U, S, X>(
    u: *mut U,
    spec: *const S,
    dead_left: c_int,
    key_lookup_dims: u32,
    ext: *mut X,
) -> Result<(), SiftError> {
    let spec_m = spec.cast_mut();
    let mut a = leaf::preaggregate::AggScanSrcMake::new(
        key_lookup_dims,
        dead_left,
        u.cast(),
        spec_m.cast(),
        ext.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_pull_only_granule<U>(
    u: *mut U,
    o: *const CSiftF2GranOffer,
    sub_preds: *const SiftColPred,
) -> Result<(), SiftError> {
    let (o_m, sp_m) = (o.cast_mut(), sub_preds.cast_mut());
    let mut a = leaf::preaggregate::F2PullBegin::new(u.cast(), o_m.cast(), sp_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_inline_ok(o: *const CSiftF2GranOffer) -> bool {
    let o_m = o.cast_mut();
    let a = unsafe { leaf::preaggregate::F2Rel::new(o_m.cast()).query() };
    a.flag0
}
