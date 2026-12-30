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
use sift_abi::pg::BOOLOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_bms_free, pg_list_free, pg_list_len, pg_list_nth,
};
pub(crate) unsafe fn sift_pg_map_veto_has_cost_exceeds(veto_list: *const c_void) -> bool {
    let n = unsafe { pg_list_len(veto_list.cast()) };
    for i in 0..n {
        let entry = unsafe { pg_list_nth(veto_list.cast(), i) };
        let s =
            unsafe { leaf::primitives::StrVal::new(pg_list_nth(entry.cast(), 1).cast()).query() };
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
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggPreaggReadsForAggs {
        index1: naggs,
        index2: nn_meas,
        value0: bloom,
        flag0: has_bcol,
        flag1: has_dist,
        flag2: is_per_fact,
        arg0: st.cast_mut().cast(),
        arg1: rec.cast_mut().cast(),
        arg2: o.cast_mut().cast(),
        arg3: cd.cast_mut().cast(),
        arg4: dict.cast_mut().cast(),
        arg5: aggs.cast_mut().cast(),
        arg6: meas.cast_mut().cast(),
        arg7: inputs.cast_mut().cast(),
        arg8: gran.cast(),
    };
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_pull_quals_attnos(
    index: *mut HostRel,
    fact_quals: *mut c_void,
    out: *mut c_int,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    #[allow(unused_unsafe)]
    let Some(ri) =
        super::ok_opt(unsafe { (leaf::primitives::Catalog::new(index.cast())).with_status(err) })
    else {
        return -1;
    };
    let mut attnos: *mut c_void = ptr::null_mut();
    for q in [ri.arg1, fact_quals.cast()] {
        if !q.is_null() {
            let mut pv = leaf::primitives::PullVarattnos::new(1, attnos.cast(), q.cast());
            if unsafe { pv.call(err) } != SiftStatus::Ok {
                unsafe { pg_bms_free(attnos.cast()) };
                return -1;
            }
            attnos = pv.arg0.cast();
        }
    }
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
        unsafe { *out.add(n as usize) = bit + FIRST_LOW_INVALID_HEAP_ATTNUM };
        n += 1;
    }
    unsafe { pg_bms_free(attnos.cast()) };
    n
}
pub(crate) unsafe fn sift_pg_map_filter_inputs_bms<S>(
    stored_inputs: *const sift_abi::PgBitmapset,
    store: *const S,
    used_bits: *const u64,
    nwords: c_int,
    bloom_out: &mut u64,
    err: *mut SiftErrBuf,
) -> *const sift_abi::PgBitmapset {
    #[allow(unused_unsafe)]
    let Some(cp) = super::ok_opt(unsafe {
        (leaf::primitives::BmsCopy::new(stored_inputs.cast_mut().cast())).with_status(err)
    }) else {
        return stored_inputs;
    };
    let mut rel = cp.arg0;
    let st = unsafe { &*store.cast::<crate::preagg::core::abi::CSiftF2StoreView>() };
    let sc = unsafe { &*st.schema };
    let cols: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef = sc.cols;
    let mut leaf = -1i32;
    loop {
        let nx = unsafe {
            leaf::primitives::BmsNextMember::new(leaf, stored_inputs.cast_mut().cast()).query()
        };
        leaf = nx.index0;
        if leaf < 0 {
            break;
        }
        let widx = leaf >> 6;
        let is_used =
            widx < nwords && ((unsafe { *used_bits.add(widx as usize) } >> (leaf & 63)) & 1) != 0;
        if leaf < sc.ncols && unsafe { (*cols.add(leaf as usize)).parent } < 0 && !is_used {
            let attno = unsafe { *st.leaf_attno.add(leaf as usize) };
            let mut al =
                leaf::primitives::F2StoreAttrLeaves::new(i32::from(attno), store.cast_mut().cast());
            unsafe { al.call(err) };
            if al.index0 == 1 {
                #[allow(unused_unsafe)]
                let (_, dl) = unsafe {
                    (leaf::primitives::BmsDelMember::new(leaf, rel.cast())).with_status(err)
                };
                rel = dl.arg0.cast();
            }
        }
    }
    let eq = unsafe {
        leaf::primitives::BmsEqual::new(rel.cast(), stored_inputs.cast_mut().cast()).query()
    };
    if eq.flag0 {
        unsafe { pg_bms_free(rel.cast()) };
        stored_inputs
    } else {
        let mut bl =
            leaf::preaggregate::PreaggInputsAttBloom::new(rel.cast(), store.cast_mut().cast());
        if unsafe { bl.call(err) } != SiftStatus::Ok {
            return stored_inputs;
        }
        *bloom_out = bl.value0;
        rel.cast()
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
    let n = unsafe { pg_list_len(on.cast()) };
    for i in 0..n {
        let a = unsafe { node_view(pg_list_nth(on.cast(), i).cast(), false) };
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
    err: *mut SiftErrBuf,
) -> *const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::primitives::F2StoreOpen {
            arg0: host.cast(),
            flag0: is_table,
            flag1: priv_rel,
            ..Default::default()
        })
        .with_status(err)
    }) else {
        return ptr::null();
    };
    *first_out = a.arg2.cast();
    a.arg1.cast()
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
    err: *mut SiftErrBuf,
) -> bool {
    if node.is_null() {
        return true;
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
                        && unsafe { *first.add(att as usize) } == target_leaf
                    {
                        #[allow(unused_unsafe)]
                        let (_, oc) = unsafe {
                            (leaf::primitives::GetOpcode::new(9, nu.operator_id)).with_status(err)
                        };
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
                            return false;
                        }
                    }
                }
            }
            true
        }
        4 | 6 | 7 | 8 => {
            let n = unsafe { pg_list_len(nu.args.cast()) };
            for i in 0..n {
                if !unsafe {
                    map_cal_align_walk(
                        pg_list_nth(nu.args.cast(), i).cast(),
                        first,
                        target_leaf,
                        err,
                    )
                } {
                    return false;
                }
            }
            true
        }
        5 => unsafe { map_cal_align_walk(nu.args.cast(), first, target_leaf, err) },
        _ => true,
    }
}
pub(crate) unsafe fn sift_pg_map_quals_cal_aligned(
    quals: *const sift_abi::PgList,
    first: *const c_int,
    target_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { map_cal_align_walk(quals.cast(), first, target_leaf, err) }
}
pub(crate) unsafe fn sift_pg_map_quals_varattnos(
    lst: *const c_void,
    is_fact_idx: bool,
    base_v: *mut c_void,
    out: *mut c_int,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    #[allow(unused_unsafe)]
    let Some(rm) = super::ok_opt(unsafe {
        (leaf::primitives::RelationGetDescr::new(base_v.cast())).with_status(err)
    }) else {
        return -1;
    };
    let map_idx = is_fact_idx && rm.flag1;
    let nq = unsafe { pg_list_len(lst.cast()) };
    let mut n = 0i32;
    for i in 0..nq {
        let q = unsafe { pg_list_nth(lst.cast(), i) };
        let nu = unsafe { node_view(q.cast(), false) };
        if nu.kind == 5 {
            continue; // NullTest
        }
        #[allow(unused_unsafe)]
        let Some(pv) = super::ok_opt(unsafe {
            (leaf::primitives::PullVarattnos::new(1, ptr::null_mut(), q.cast())).with_status(err)
        }) else {
            return -1;
        };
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
                #[allow(unused_unsafe)]
                let (_, fk) = unsafe {
                    (leaf::primitives::RelationGetDescr212::new(attno, base_v.cast()))
                        .with_status(err)
                };
                attno = if fk.index1 > 0 { fk.index1 } else { 0 };
            }
            if attno > 0 {
                if n >= cap {
                    unsafe { pg_bms_free(atts.cast()) };
                    return -1;
                }
                unsafe { *out.add(n as usize) = attno };
                n += 1;
            }
        }
        unsafe { pg_bms_free(atts.cast()) };
    }
    n
}
pub(crate) unsafe fn sift_pg_map_load_part_dict(
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    out_v: &mut CMapPartDict,
    raw_out: &mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    #[allow(unused_unsafe)]
    let (_, oa) =
        unsafe { (leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast())).with_status(err) };
    let mut pd = leaf::preaggregate::PartDictLoad::new(
        SIFT_DICT_KIND_STR as u32,
        leaf,
        oa.arg0.cast(),
        oa.arg1,
    );
    if unsafe { pd.call(err) } != SiftStatus::Ok || pd.arg0.is_null() {
        return false;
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
    true
}
pub(crate) unsafe fn sift_pg_map_filter_eq_str(
    spec_v: *const CSiftAggSpec,
    o: *const CSiftF2GranOffer,
    f: c_int,
    want_leaf: c_int,
    bytes_out: &mut *const u8,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let Some(pi) =
        (unsafe { sift_pg_f2_storage::storage::leaf::pg_bind_single_pred(spec_v.cast(), f, err) })
    else {
        return false;
    };
    if pi.oid0 != SPO_EQ || pi.oid1 != SPK_STR {
        return false;
    }
    let sp = unsafe { &*spec_v };
    let col = &sp.fcol[pi.index2 as usize];
    if col.src != SAGG_SRC_ELEM || col.derive != 0 {
        return false;
    }
    let ext = unsafe { &*sp.ext };
    #[allow(unused_unsafe)]
    let (_, ol) = unsafe {
        (leaf::preaggregate::F2OfferLeaf::new(
            ext.elem.col_leaf[col.slot as usize],
            o.cast_mut().cast(),
        ))
        .with_status(err)
    };
    if ol.index1 != want_leaf {
        return false;
    }
    *bytes_out = pi.arg1.cast();
    *len_out = pi.oid3;
    true
}
pub(crate) unsafe fn sift_pg_map_where_eq_str(
    eev: *const sift_abi::handles::SiftAggElemEval,
    col: c_int,
    bytes_out: &mut *const u8,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::AggElemEvalWhereEqStr::new(col, eev.cast_mut().cast()))
            .with_status(err)
    }) else {
        return false;
    };
    *bytes_out = a.arg1.cast();
    *len_out = a.oid1;
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_bind_filter_clause<C>(
    spec_v: *const c_void,
    f: c_int,
    cl_out: *mut C,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, a9) = unsafe {
        (leaf::preaggregate::AggSpecNvec::new(
            9,
            ptr::null_mut(),
            ptr::null_mut::<u8>().cast(),
            spec_v.cast_mut().cast(),
        ))
        .with_status(err)
    };
    let mut ba = leaf::preaggregate::AggClauseBind::new(
        unsafe { pg_list_nth(a9.arg1.cast(), f).cast() },
        spec_v.cast_mut().cast(),
        cl_out.cast(),
    );
    if unsafe { ba.call(err) } == SiftStatus::Ok && !ba.flag0 {
        let mut inv = leaf::primitives::SiftInvariant::default();
        inv.arg0 = c"FILTER clause of aggregate scan is not compiled"
            .as_ptr()
            .cast_mut()
            .cast();
        unsafe { inv.call(err) };
    }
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
    err: *mut SiftErrBuf,
) -> bool {
    #[allow(unused_unsafe)]
    let Some(op) = super::ok_opt(unsafe {
        (leaf::primitives::TryIndexOpenNowait {
            oid1: oid,
            index0: 1,
            ..Default::default()
        })
        .with_status(err)
    }) else {
        return false;
    };
    *busy_out = op.flag0;
    let derived = op.arg0;
    if op.flag0 || derived.is_null() {
        return false;
    }
    let mut ok = false;
    let mut rm = leaf::primitives::RelationGetDescr::new(derived.cast());
    let mut ri = leaf::primitives::Catalog::new(derived.cast());
    if unsafe { rm.call(err) } == SiftStatus::Ok && unsafe { ri.call(err) } == SiftStatus::Ok {
        let indpred = ri.arg1;
        *has_pred_out = ri.flag0;
        let mut pb = leaf::preaggregate::DerivedPlanBaseOid::new(5, oid, heap_v.cast());
        let mut imp = leaf::primitives::PredicateImpliedBy {
            arg0: indpred,
            arg1: fq.cast_mut().cast(),
            ..Default::default()
        };
        let dkind = crate::preagg::core::host::sift_derived_kind(rm.oid1);
        let pred_ok = rm.flag2
            && dkind == SIFT_AM_PREAGG as u32
            && unsafe { pb.call(err) } == SiftStatus::Ok
            && pb.oid0 == base_oid
            && unsafe { imp.call(err) } == SiftStatus::Ok
            && imp.flag0;
        if pred_ok {
            let mut pr = leaf::preaggregate::DerivedBound::new(
                5,
                heap_v.cast(),
                derived.cast(),
                base_v.cast(),
            );
            if unsafe { pr.call(err) } == SiftStatus::Ok {
                *gran_out = pr.oid0;
                if !pr.arg0.is_null() {
                    let sp = unsafe { &*pr.arg0.cast::<CSiftPreaggIndexSpec>() };
                    ok = true;
                    unsafe {
                        *gl_out = sp.group_leaf;
                        let lo = layout_out.cast::<CSiftPreaggBindLayout>();
                        (*lo).ncubes = sp.plan.ncubes;
                        sift_pg_base::guard::copy_opt(
                            sp.plan.cube.as_ptr(),
                            (*lo).cube.as_mut_ptr(),
                            sp.plan.ncubes.max(0) as usize,
                        );
                    }
                    if ri.flag0 && !schema.is_null() && npred > 0 {
                        let mut tmp: crate::preagg::core::abi::CSiftPreaggStored =
                            FromZeros::new_zeroed();
                        tmp.index = derived.cast();
                        let imp_bms = unsafe {
                            super::map_context::sift_pg_map_stored_implied_preds(
                                (&raw const tmp).cast(),
                                base_v.cast(),
                                schema.cast(),
                                preds.cast(),
                                npred,
                                err,
                            )
                        };
                        *implied_out = imp_bms;
                    }
                }
            }
        }
    }
    #[allow(unused_unsafe)]
    let (_, _cl) =
        unsafe { (leaf::primitives::IndexClose::new(1, derived.cast())).with_status(err) };
    ok
}
pub(crate) unsafe fn sift_pg_map_stored_candidates(
    heap: *mut HostRel,
    preferred: u32,
    veto: *mut c_void,
    out: *mut u32,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut a =
        leaf::preaggregate::PreaggStoredCandidates::new(preferred, heap.cast(), veto.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok || a.arg0.is_null() {
        return 0;
    }
    let oids = a.arg0;
    let len = unsafe { pg_list_len(oids.cast()) };
    let n = len.min(cap);
    for i in 0..n {
        let g = unsafe { leaf::primitives::ListNthOid::new(3, i, oids.cast()).query() };
        unsafe { *out.add(i as usize) = g.oid0 };
    }
    unsafe { pg_list_free(oids.cast()) };
    n
}
pub(crate) unsafe fn sift_pg_map_two_finish_dead_lookup<U, S, X>(
    u: *mut U,
    spec: *const S,
    dead_left: c_int,
    key_lookup_dims: u32,
    ext: *mut X,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::AggScanSrcMake::new(
            key_lookup_dims,
            dead_left,
            u.cast(),
            spec.cast_mut().cast(),
            ext.cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_pull_only_granule<U>(
    u: *mut U,
    o: *const CSiftF2GranOffer,
    sub_preds: *const SiftColPred,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::F2PullBegin::new(
            u.cast(),
            o.cast_mut().cast(),
            sub_preds.cast_mut().cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_inline_ok(o: *const CSiftF2GranOffer) -> bool {
    let a = unsafe { leaf::preaggregate::F2Rel::new(o.cast_mut().cast()).query() };
    a.flag0
}
