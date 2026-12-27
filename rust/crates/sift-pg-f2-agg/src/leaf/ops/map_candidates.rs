use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::pg::BOOLOID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::map::contract::CMapPartDict;
use crate::preagg::core::abi::CSiftPreaggIndexSpec;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_REL_OPEN_CLOSE, F2AggLeafArgs, call_a, pg_bms_free, pg_list_free, pg_list_len, pg_list_nth,
};

use crate::consts::{
    FIRST_LOW_INVALID_HEAP_ATTNUM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AM_PREAGG,
    SIFT_DICT_KIND_STR, SPK_STR, SPO_EQ,
};
use sift_pg_base::pg::pg_special_vars;

// ---- Migrated loops & logic from `f2_agg_pg_f2e_map.c` ----

pub(crate) unsafe fn sift_pg_map_veto_has_cost_exceeds(veto_list: *const c_void) -> bool {
    let n = unsafe { pg_list_len(veto_list) };
    for i in 0..n {
        let entry = unsafe { pg_list_nth(veto_list, i) };
        let s = unsafe { leaf::primitives_pg::StrVal::new((pg_list_nth(entry, 1)).cast()).query() };
        if !s.arg0.is_null()
            && unsafe { CStr::from_ptr(s.arg0.cast::<c_char>()).to_bytes() }
                == b"cube_cost_exceeds_raw"
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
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
    let mut a = leaf::preaggregate_pg::AggPreaggReadsForAggs {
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
    let mut ri = leaf::primitives_pg::Catalog::new(index.cast());
    if unsafe { ri.call(err) } != SiftStatus::Ok {
        return -1;
    }
    let mut attnos: *mut c_void = ptr::null_mut();
    for q in [ri.arg1, fact_quals] {
        if !q.is_null() {
            let mut pv = leaf::primitives_pg::PullVarattnos::new(1, attnos.cast(), q.cast());
            if unsafe { pv.call(err) } != SiftStatus::Ok {
                unsafe { pg_bms_free(attnos) };
                return -1;
            }
            attnos = pv.arg0;
        }
    }
    let mut n = 0i32;
    let mut bit = -1i32;
    loop {
        let nx = unsafe { leaf::primitives_pg::BmsNextMember::new(bit, attnos.cast()).query() };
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
    unsafe { pg_bms_free(attnos) };
    n
}

pub(crate) unsafe fn sift_pg_map_filter_inputs_bms<S>(
    stored_inputs: *const c_void,
    store: *const S,
    used_bits: *const u64,
    nwords: c_int,
    bloom_out: &mut u64,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut cp = leaf::primitives_pg::BmsCopy::new(stored_inputs.cast_mut().cast());
    if unsafe { cp.call(err) } != SiftStatus::Ok {
        return stored_inputs;
    }
    let mut rel = cp.arg0;
    // `SiftF2Store`: read schema/ncols/leaf_attno from `store` via `CSiftF2StoreView` or `store_open`!
    // Look at `CSiftF2Store`: `schema: *const SiftColSchema` (at offset 0? Let's use `preagg_core_ffi::abi::CSiftF2StoreView`!).
    let st = unsafe { &*store.cast::<crate::preagg::core::abi::CSiftF2StoreView>() };
    let sc = unsafe { &*st.schema };
    let cols: *const sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef = sc.cols;
    let mut leaf = -1i32;
    loop {
        let nx = unsafe {
            leaf::primitives_pg::BmsNextMember::new(leaf, stored_inputs.cast_mut().cast()).query()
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
            let mut al = leaf::primitives_pg::F2StoreAttrLeaves::new(
                i32::from(attno),
                store.cast_mut().cast(),
            );
            unsafe { al.call(err) };
            if al.index0 == 1 {
                let mut dl = leaf::primitives_pg::BmsDelMember::new(leaf, rel.cast());
                unsafe { dl.call(err) };
                rel = dl.arg0;
            }
        }
    }
    let eq = unsafe {
        leaf::primitives_pg::BmsEqual::new(rel.cast(), stored_inputs.cast_mut().cast()).query()
    };
    if eq.flag0 {
        unsafe { pg_bms_free(rel) };
        stored_inputs
    } else {
        let mut bl =
            leaf::preaggregate_pg::PreaggInputsAttBloom::new(rel.cast(), store.cast_mut().cast());
        if unsafe { bl.call(err) } != SiftStatus::Ok {
            return stored_inputs;
        }
        *bloom_out = bl.value0;
        rel
    }
}

pub(crate) unsafe fn sift_pg_map_notnull_elem_var(quals: *const c_void) -> c_int {
    if unsafe { pg_list_len(quals) } != 1 {
        return -1;
    }
    let a = unsafe { node_view(pg_list_nth(quals, 0), false) };
    if a.kind != 5 || a.row_test || a.test_kind != 1 {
        return -1; // NullTest, !argisrow, IS_NOT_NULL (1)
    }
    let v = unsafe { node_view(a.args, false) };
    let (_, _, index_var) = pg_special_vars();
    if v.kind != 1 || v.varno != (index_var as i32) {
        return -1;
    }
    v.attno - SIFT_AGG_ELEM_VATT
}

pub(crate) unsafe fn sift_pg_map_on_const_true(on: *const c_void) -> bool {
    let n = unsafe { pg_list_len(on) };
    for i in 0..n {
        let a = unsafe { node_view(pg_list_nth(on, i), false) };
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
    first_out: *mut *const c_int,
    err: *mut SiftErrBuf,
) -> *const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema {
    let mut a = leaf::primitives_pg::F2StoreOpen {
        arg0: host.cast(),
        flag0: is_table,
        flag1: priv_rel,
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    unsafe { *first_out = a.arg2.cast() };
    a.arg1.cast()
}

pub(crate) unsafe fn sift_pg_map_close_owned_pgexpr(pg_v: *mut c_void) {
    let pg =
        unsafe { &*pg_v.cast::<sift_pg_agg_exec::shared::sys_crt_expr_eval::CSiftAggPgExpr>() };
    if !pg.econtext.is_null() {
        let mut a = leaf::custom_scan_pg::FreeExprContext::new(pg.econtext.cast());
        unsafe { a.call(ptr::null_mut()) };
    }
    if !pg.slot.is_null() {
        let mut a = leaf::custom_scan_pg::ExecDropSingleTupleTableSlot::new(pg.slot.cast());
        unsafe { a.call(ptr::null_mut()) };
    }
    if !pg.result_cx.is_null() {
        unsafe {
            crate::common::sift_host_pg_mcxt_delete(pg.result_cx.cast(), ptr::null_mut());
        }
    }
    if !pg.val_cache.is_null() {
        let ccx = unsafe { *pg.val_cache.cast::<*mut c_void>() };
        if !ccx.is_null() {
            unsafe {
                crate::common::sift_host_pg_mcxt_delete(ccx.cast(), ptr::null_mut());
            }
        }
    }
}

unsafe fn map_cal_align_walk(
    node: *const c_void,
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
                let a0 = unsafe { node_view(nu.first, true) };
                let a1 = unsafe { node_view(nu.second, true) };
                let swapped = a1.kind == 1 && a0.kind == 2;
                let (v, c) = if a0.kind == 1 && a1.kind == 2 {
                    (Some(a0), Some(a1))
                } else if swapped {
                    (Some(a1), Some(a0))
                } else {
                    (None, None)
                };
                if let (Some(v), Some(c)) = (v, c) {
                    // DATEOID=1082, F_DATE_EQ=1086, LT=1087, LE=1088, GT=1089, GE=1090
                    let att = v.attno;
                    if !c.is_null
                        && c.type_id == 1082
                        && att > 0
                        && !first.is_null()
                        && unsafe { *first.add(att as usize) } == target_leaf
                    {
                        let mut oc = leaf::primitives_pg::GetOpcode::new(9, nu.operator_id);
                        unsafe { oc.call(err) };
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
            let n = unsafe { pg_list_len(nu.args) };
            for i in 0..n {
                if !unsafe { map_cal_align_walk(pg_list_nth(nu.args, i), first, target_leaf, err) }
                {
                    return false;
                }
            }
            true
        }
        5 => unsafe { map_cal_align_walk(nu.args, first, target_leaf, err) },
        _ => true,
    }
}

pub(crate) unsafe fn sift_pg_map_quals_cal_aligned(
    quals: *const c_void,
    first: *const c_int,
    target_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { map_cal_align_walk(quals, first, target_leaf, err) }
}

pub(crate) unsafe fn sift_pg_map_quals_varattnos(
    lst: *const c_void,
    is_fact_idx: bool,
    base_v: *mut c_void,
    out: *mut c_int,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut rm = leaf::primitives_pg::RelationGetDescr::new(base_v.cast());
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return -1;
    }
    let map_idx = is_fact_idx && rm.flag1;
    let nq = unsafe { pg_list_len(lst) };
    let mut n = 0i32;
    for i in 0..nq {
        let q = unsafe { pg_list_nth(lst, i) };
        let nu = unsafe { node_view(q, false) };
        if nu.kind == 5 {
            continue; // NullTest
        }
        let mut pv = leaf::primitives_pg::PullVarattnos::new(
            1,
            (ptr::null_mut::<core::ffi::c_void>()).cast(),
            q.cast(),
        );
        if unsafe { pv.call(err) } != SiftStatus::Ok {
            return -1;
        }
        let atts = pv.arg0;
        let mut att = -1i32;
        loop {
            let nx = unsafe { leaf::primitives_pg::BmsNextMember::new(att, atts.cast()).query() };
            att = nx.index0;
            if att < 0 {
                break;
            }
            let mut attno = att + FIRST_LOW_INVALID_HEAP_ATTNUM;
            if attno > 0 && map_idx {
                let mut fk = leaf::primitives_pg::RelationGetDescr212::new(attno, base_v.cast());
                unsafe { fk.call(err) };
                attno = if fk.index1 > 0 { fk.index1 } else { 0 };
            }
            if attno > 0 {
                if n >= cap {
                    unsafe { pg_bms_free(atts) };
                    return -1;
                }
                unsafe { *out.add(n as usize) = attno };
                n += 1;
            }
        }
        unsafe { pg_bms_free(atts) };
    }
    n
}

pub(crate) unsafe fn sift_pg_map_load_part_dict(
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    out_v: &mut CMapPartDict,
    raw_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut oa = leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast());
    unsafe { oa.call(err) };
    let mut pd = leaf::preaggregate_pg::PartDictLoad::new(
        SIFT_DICT_KIND_STR as u32,
        leaf,
        (oa.arg0).cast(),
        (oa.arg1).cast(),
    );
    if unsafe { pd.call(err) } != SiftStatus::Ok || pd.arg0.is_null() {
        return false;
    }
    let d = unsafe {
        &*pd.arg0
            .cast::<sift_pg_f2_storage::storage::store::types_scan::CSiftPartDict>()
    };
    unsafe {
        *out_v = CMapPartDict {
            n: d.n,
            off: d.off,
            bytes: d.bytes.cast::<u8>(),
        };
        *raw_out = pd.arg0;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_filter_eq_str(
    spec_v: *const c_void,
    o: *const CSiftF2GranOffer,
    f: c_int,
    want_leaf: c_int,
    bytes_out: *mut *const u8,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a9 = leaf::preaggregate_pg::AggSpecNvec::new(
        9,
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        spec_v.cast_mut().cast(),
    );
    unsafe { a9.call(err) };
    let clause_sz = a9.value0 as usize;
    let _cl_buf = vec![0u8; clause_sz];
    let Some(pi) =
        (unsafe { sift_pg_f2_storage::storage::leaf_bridge::pg_bind_single_pred(spec_v, f, err) })
    else {
        return false;
    };
    if pi.w[0] != SPO_EQ || pi.w[1] != SPK_STR {
        return false;
    }
    let sp = unsafe { &*spec_v.cast::<CSiftAggSpec>() };
    let col = &sp.fcol[pi.s[2] as usize];
    if col.src != SAGG_SRC_ELEM || col.derive != 0 {
        return false;
    }
    let ext = unsafe { &*sp.ext };
    let mut ol = leaf::preaggregate_pg::F2OfferLeaf::new(
        ext.elem.col_leaf[col.slot as usize],
        o.cast_mut().cast(),
    );
    unsafe { ol.call(err) };
    if ol.index1 != want_leaf {
        return false;
    }
    unsafe {
        *bytes_out = pi.p[1].cast();
        *len_out = pi.w[3];
    }
    true
}

pub(crate) unsafe fn sift_pg_map_where_eq_str(
    eev: *const c_void,
    col: c_int,
    bytes_out: *mut *const u8,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate_pg::AggElemEvalWhereEqStr::new(col, eev.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *bytes_out = a.arg1.cast();
        *len_out = a.oid1;
    }
    a.flag0
}

pub(crate) unsafe fn sift_pg_map_bind_filter_clause<C>(
    spec_v: *const c_void,
    f: c_int,
    cl_out: *mut C,
    err: *mut SiftErrBuf,
) {
    let mut a9 = leaf::preaggregate_pg::AggSpecNvec::new(
        9,
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        spec_v.cast_mut().cast(),
    );
    unsafe { a9.call(err) };
    let mut ba = leaf::preaggregate_pg::AggClauseBind::new(
        (unsafe { pg_list_nth(a9.arg1, f) }).cast(),
        spec_v.cast_mut().cast(),
        cl_out.cast(),
    );
    if unsafe { ba.call(err) } == SiftStatus::Ok && !ba.flag0 {
        let mut inv = leaf::primitives_pg::SiftInvariant::default();
        inv.arg0 = c"FILTER clause of aggregate scan is not compiled"
            .as_ptr()
            .cast_mut()
            .cast();
        unsafe { inv.call(err) };
    }
}

pub(crate) unsafe fn sift_pg_map_spec_probe_meta(
    base: *mut c_void,
    base_oid: &mut u32,
    inval: &mut u64,
    cid: &mut u32,
) {
    let rm = unsafe { leaf::primitives_pg::RelationGetDescr::new(base.cast()).query() };
    let env = unsafe { leaf::primitives_pg::Catalog230::default().query() };
    *base_oid = rm.oid0;
    *inval = env.value0;
    *cid = env.oid0;
}

#[allow(clippy::too_many_arguments)]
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
    implied_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut op = F2AggLeafArgs::default().ws_arr([5, oid]);
    op.s[0] = 1; // AccessShareLock
    if unsafe { call_a(A_REL_OPEN_CLOSE, &mut op, err) } != SiftStatus::Ok {
        return false;
    }
    *busy_out = op.b[0];
    let derived = op.p[0];
    if op.b[0] || derived.is_null() {
        return false;
    }
    let mut ok = false;
    let mut rm = leaf::primitives_pg::RelationGetDescr::new(derived.cast());
    let mut ri = leaf::primitives_pg::Catalog::new(derived.cast());
    if unsafe { rm.call(err) } == SiftStatus::Ok && unsafe { ri.call(err) } == SiftStatus::Ok {
        let indpred = ri.arg1;
        *has_pred_out = ri.flag0;
        let mut pb = leaf::preaggregate_pg::DerivedPlanBaseOid::new(5, oid, heap_v.cast());
        let mut imp = leaf::primitives_pg::PredicateImpliedBy {
            arg0: indpred.cast(),
            arg1: fq.cast_mut().cast(),
            ..Default::default()
        };
        let dkind = unsafe { crate::preagg::core::host::sift_derived_kind(rm.oid1) };
        let pred_ok = rm.flag2
            && dkind == SIFT_AM_PREAGG as u32
            && unsafe { pb.call(err) } == SiftStatus::Ok
            && pb.oid0 == base_oid
            && unsafe { imp.call(err) } == SiftStatus::Ok
            && imp.flag0;
        if pred_ok {
            let mut pr = leaf::preaggregate_pg::DerivedBound::new(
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
                        ptr::copy_nonoverlapping(
                            sp.plan.cube.as_ptr(),
                            (*lo).cube.as_mut_ptr(),
                            sp.plan.ncubes.max(0) as usize,
                        );
                    }
                    if ri.flag0 && !schema.is_null() && npred > 0 {
                        let mut tmp: crate::preagg::core::abi::CSiftPreaggStored =
                            unsafe { core::mem::zeroed() };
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
                        unsafe { *implied_out = imp_bms };
                    }
                }
            }
        }
    }
    let mut cl = leaf::primitives_pg::IndexClose::new(1, derived.cast());
    unsafe { cl.call(err) };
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
        leaf::preaggregate_pg::PreaggStoredCandidates::new(preferred, heap.cast(), veto.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok || a.arg0.is_null() {
        return 0;
    }
    let oids = a.arg0;
    let len = unsafe { pg_list_len(oids) };
    let n = len.min(cap);
    for i in 0..n {
        let g = unsafe { leaf::primitives_pg::ListNthOid::new(3, i, oids.cast()).query() };
        unsafe { *out.add(i as usize) = g.oid0 };
    }
    unsafe { pg_list_free(oids) };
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
    let mut a = leaf::preaggregate_pg::AggScanSrcMake::new(
        key_lookup_dims,
        dead_left,
        u.cast(),
        spec.cast_mut().cast(),
        ext.cast(),
    );
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_pg_map_pull_only_granule<U>(
    u: *mut U,
    o: *const CSiftF2GranOffer,
    sub_preds: *const SiftColPred,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::F2PullBegin::new(
        u.cast(),
        o.cast_mut().cast(),
        sub_preds.cast_mut().cast(),
    );
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_pg_map_inline_ok(o: *const CSiftF2GranOffer) -> bool {
    let a = unsafe { leaf::preaggregate_pg::F2Rel::new(o.cast_mut().cast()).query() };
    a.flag0
}
