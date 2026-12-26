//! Rust leaf wrappers & migrated orchestration for `map_*` (replacing `f2_agg_pg_f2e_map.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, ZoneVerdict};
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_BMS_OP, A_ENV_GLOBALS, A_ERR_OP, A_EXPR_PRED, A_LIST_OP, A_MEM_TRACKER, A_NODE_UNPACK,
    A_REL_META, A_REL_OPEN_CLOSE, A_STORE_META, A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a,
    call_b, pg_bms_free, pg_chunk_cx, pg_list_free, pg_list_len, pg_list_nth,
};
use crate::f2e_f2agg_ffi::map_contract_ffi::CMapPartDict;
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggDistRef;
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPreaggIndexSpec;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_source_preds::CSiftPreaggBindLayout;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::agg::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_ELEM_VATT;
use crate::f2::agg::consts::SIFT_AM_PREAGG;
use crate::f2::agg::consts::SIFT_DICT_KIND_STR;
use crate::f2::agg::consts::SPK_STR;
use crate::f2::agg::consts::SPO_EQ;
use crate::pg::pg_special_vars;

// ---- Migrated loops & logic from `f2_agg_pg_f2e_map.c` ----

pub(crate) unsafe fn sift_pg_map_veto_has_cost_exceeds(veto_list: *const c_void) -> bool {
    let n = unsafe { pg_list_len(veto_list) };
    for i in 0..n {
        let entry = unsafe { pg_list_nth(veto_list, i) };
        let s = unsafe {
            F2AggLeafArgs::default()
                .ps([pg_list_nth(entry, 1)])
                .qa(A_STR_NODE)
        };
        if !s.p[0].is_null()
            && unsafe { CStr::from_ptr(s.p[0].cast::<c_char>()).to_bytes() }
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([23, naggs, nn_meas])
        .us_arr([bloom])
        .bs_arr([has_bcol, has_dist, is_per_fact])
        .ps([
            st.cast_mut(),
            rec.cast_mut(),
            o.cast_mut().cast(),
            cd.cast_mut().cast(),
            dict.cast_mut(),
            aggs.cast_mut(),
            meas.cast_mut().cast(),
            inputs.cast_mut(),
            gran.cast(),
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_pull_quals_attnos(
    index: *mut c_void,
    fact_quals: *mut c_void,
    out: *mut c_int,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut ri = F2AggLeafArgs::ws(1, 0).ps([index]);
    if unsafe { call_a(A_REL_META, &mut ri, err) } != SiftStatus::Ok {
        return -1;
    }
    let mut attnos: *mut c_void = ptr::null_mut();
    for q in [ri.p[1], fact_quals] {
        if !q.is_null() {
            let mut pv = F2AggLeafArgs::default().ws_arr([8, 1]).ps([attnos, q]);
            if unsafe { call_a(A_BMS_OP, &mut pv, err) } != SiftStatus::Ok {
                unsafe { pg_bms_free(attnos) };
                return -1;
            }
            attnos = pv.p[0];
        }
    }
    let mut n = 0i32;
    let mut bit = -1i32;
    loop {
        let nx = unsafe { F2AggLeafArgs::ws(5, bit).ps([attnos]).qa(A_BMS_OP) };
        bit = nx.s[0];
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
    bloom_out: *mut u64,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut cp = F2AggLeafArgs::ws(2, 0).ps([stored_inputs.cast_mut()]);
    if unsafe { call_a(A_BMS_OP, &mut cp, err) } != SiftStatus::Ok {
        return stored_inputs;
    }
    let mut rel = cp.p[0];
    // `SiftF2Store`: read schema/ncols/leaf_attno from `store` via `CSiftF2StoreView` or `store_open`!
    // Look at `CSiftF2Store`: `schema: *const SiftColSchema` (at offset 0? Let's use `preagg_core_ffi::abi::CSiftF2StoreView`!).
    let st =
        unsafe { &*store.cast::<crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftF2StoreView>() };
    let sc = unsafe { &*st.schema };
    let cols: *const crate::f2_part_l0_ffi::zone_verdict::SiftColDef = sc.cols.cast();
    let mut leaf = -1i32;
    loop {
        let nx = unsafe {
            F2AggLeafArgs::ws(5, leaf)
                .ps([stored_inputs.cast_mut()])
                .qa(A_BMS_OP)
        };
        leaf = nx.s[0];
        if leaf < 0 {
            break;
        }
        let widx = leaf >> 6;
        let is_used =
            widx < nwords && ((unsafe { *used_bits.add(widx as usize) } >> (leaf & 63)) & 1) != 0;
        if leaf < sc.ncols && unsafe { (*cols.add(leaf as usize)).parent } < 0 && !is_used {
            let attno = unsafe { *st.leaf_attno.add(leaf as usize) };
            let mut al = F2AggLeafArgs::ws(2, i32::from(attno)).ps([store.cast_mut().cast()]);
            unsafe { call_a(A_STORE_META, &mut al, err) };
            if al.s[0] == 1 {
                let mut dl = F2AggLeafArgs::ws(3, leaf).ps([rel]);
                unsafe { call_a(A_BMS_OP, &mut dl, err) };
                rel = dl.p[0];
            }
        }
    }
    let eq = unsafe {
        F2AggLeafArgs::ws(4, 0)
            .ps([rel, stored_inputs.cast_mut()])
            .qa(A_BMS_OP)
    };
    if eq.b[0] {
        unsafe { pg_bms_free(rel) };
        stored_inputs
    } else {
        let mut bl = F2AggLeafArgs::ws(5, 22).ps([rel, store.cast_mut().cast()]);
        if unsafe { call_b(103, &mut bl, err) } != SiftStatus::Ok {
            return stored_inputs;
        }
        unsafe { *bloom_out = bl.u[0] };
        rel
    }
}

pub(crate) unsafe fn sift_pg_map_notnull_elem_var(quals: *const c_void) -> c_int {
    if unsafe { pg_list_len(quals) } != 1 {
        return -1;
    }
    let a = unsafe {
        F2AggLeafArgs::default()
            .ps([pg_list_nth(quals, 0)])
            .qa(A_NODE_UNPACK)
    };
    if a.s[0] != 5 || a.b[0] || a.s[1] != 1 {
        return -1; // NullTest, !argisrow, IS_NOT_NULL (1)
    }
    let v = unsafe { F2AggLeafArgs::default().ps([a.p[1]]).qa(A_NODE_UNPACK) };
    let (_, _, index_var) = pg_special_vars();
    if v.s[0] != 1 || v.s[1] != (index_var as i32) {
        return -1;
    }
    v.s[2] - SIFT_AGG_ELEM_VATT
}

pub(crate) unsafe fn sift_pg_map_on_const_true(on: *const c_void) -> bool {
    let n = unsafe { pg_list_len(on) };
    for i in 0..n {
        let a = unsafe {
            F2AggLeafArgs::default()
                .ps([pg_list_nth(on, i)])
                .qa(A_NODE_UNPACK)
        };
        if a.s[0] != 2 || a.b[0] || a.w[0] != BOOLOID || a.u[0] == 0 {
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
) -> *const crate::f2d_storage_ffi::abi_structs::CSiftColSchema {
    let mut a = F2AggLeafArgs::default()
        .ps([host])
        .bs_arr([is_table, priv_rel]);
    if unsafe { call_a(A_STORE_META, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    unsafe { *first_out = a.p[2].cast() };
    a.p[1].cast()
}

pub(crate) unsafe fn sift_pg_map_close_owned_pgexpr(pg_v: *mut c_void) {
    let pg = unsafe { &*pg_v.cast::<crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr>() };
    if !pg.econtext.is_null() {
        let mut a = F2AggLeafArgs::ws(2, 15).ps([pg.econtext]);
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::call_c(201, &mut a, ptr::null_mut()) };
    }
    if !pg.slot.is_null() {
        let mut a = F2AggLeafArgs::ws(9, 16).ps([pg.slot]);
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::call_c(200, &mut a, ptr::null_mut()) };
    }
    if !pg.result_cx.is_null() {
        unsafe {
            crate::r3_f2as_ffi::sift_host_pg_mcxt_delete(pg.result_cx.cast(), ptr::null_mut());
        }
    }
    if !pg.val_cache.is_null() {
        let ccx = unsafe { *pg.val_cache.cast::<*mut c_void>() };
        if !ccx.is_null() {
            unsafe {
                crate::r3_f2as_ffi::sift_host_pg_mcxt_delete(ccx.cast(), ptr::null_mut());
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
    let mut nu = F2AggLeafArgs::default()
        .ps([node.cast_mut()])
        .bs_arr([true]);
    if unsafe { call_a(A_NODE_UNPACK, &mut nu, err) } != SiftStatus::Ok {
        return false;
    }
    match nu.s[0] {
        3 => {
            if nu.s[1] == 2 {
                let mut a0 = F2AggLeafArgs::default().ps([nu.p[2]]).bs_arr([true]);
                let mut a1 = F2AggLeafArgs::default().ps([nu.p[3]]).bs_arr([true]);
                unsafe {
                    call_a(A_NODE_UNPACK, &mut a0, err);
                    call_a(A_NODE_UNPACK, &mut a1, err);
                }
                let flip = a1.s[0] == 1 && a0.s[0] == 2;
                let (v, c) = if a0.s[0] == 1 && a1.s[0] == 2 {
                    (Some(a0), Some(a1))
                } else if flip {
                    (Some(a1), Some(a0))
                } else {
                    (None, None)
                };
                if let (Some(v), Some(c)) = (v, c) {
                    // DATEOID=1082, F_DATE_EQ=1086, LT=1087, LE=1088, GT=1089, GE=1090
                    let att = v.s[2];
                    if !c.b[0]
                        && c.w[0] == 1082
                        && att > 0
                        && !first.is_null()
                        && unsafe { *first.add(att as usize) } == target_leaf
                    {
                        let mut oc = F2AggLeafArgs::default().ws_arr([9, nu.w[0]]);
                        unsafe { call_a(A_TYPE_OP, &mut oc, err) };
                        let fid = if flip {
                            match oc.w[0] {
                                1090 => 1088,
                                1088 => 1090,
                                1089 => 1087,
                                1087 => 1089,
                                x => x,
                            }
                        } else {
                            oc.w[0]
                        };
                        let dt = i64::from(c.u[0] as i32);
                        let ok = match fid {
                            1090 | 1087 => {
                                crate::f2e_f2agg_ffi::preagg_elem_month::day_is_month_start(dt)
                            }
                            1088 | 1089 => {
                                crate::f2e_f2agg_ffi::preagg_elem_month::day_is_month_end(dt)
                            }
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
            let n = unsafe { pg_list_len(nu.p[1]) };
            for i in 0..n {
                if !unsafe { map_cal_align_walk(pg_list_nth(nu.p[1], i), first, target_leaf, err) }
                {
                    return false;
                }
            }
            true
        }
        5 => unsafe { map_cal_align_walk(nu.p[1], first, target_leaf, err) },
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
    let mut rm = F2AggLeafArgs::default().ps([base_v]);
    if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
        return -1;
    }
    let map_idx = is_fact_idx && rm.b[1];
    let nq = unsafe { pg_list_len(lst) };
    let mut n = 0i32;
    for i in 0..nq {
        let q = unsafe { pg_list_nth(lst, i) };
        let nu = unsafe { F2AggLeafArgs::default().ps([q]).qa(A_NODE_UNPACK) };
        if nu.s[0] == 5 {
            continue; // NullTest
        }
        let mut pv = F2AggLeafArgs::default()
            .ws_arr([8, 1])
            .ps([ptr::null_mut(), q]);
        if unsafe { call_a(A_BMS_OP, &mut pv, err) } != SiftStatus::Ok {
            return -1;
        }
        let atts = pv.p[0];
        let mut att = -1i32;
        loop {
            let nx = unsafe { F2AggLeafArgs::ws(5, att).ps([atts]).qa(A_BMS_OP) };
            att = nx.s[0];
            if att < 0 {
                break;
            }
            let mut attno = att + FIRST_LOW_INVALID_HEAP_ATTNUM;
            if attno > 0 && map_idx {
                let mut fk = F2AggLeafArgs::ws(2, attno).ps([base_v]);
                unsafe { call_a(A_REL_META, &mut fk, err) };
                attno = if fk.s[1] > 0 { fk.s[1] } else { 0 };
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
    out_v: *mut CMapPartDict,
    raw_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut oa = F2AggLeafArgs::ws(4, 1).ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut oa, err) };
    let mut pd = F2AggLeafArgs::default()
        .ws_arr([5, SIFT_DICT_KIND_STR])
        .ss_arr([leaf])
        .ps([oa.p[0], oa.p[1]]);
    if unsafe { call_b(102, &mut pd, err) } != SiftStatus::Ok || pd.p[0].is_null() {
        return false;
    }
    let d = unsafe { &*pd.p[0].cast::<crate::f2_storage::store::types_scan::CSiftPartDict>() };
    unsafe {
        *out_v = CMapPartDict {
            n: d.n,
            off: d.off,
            bytes: d.bytes.cast::<u8>(),
        };
        *raw_out = pd.p[0];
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
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a9 = F2AggLeafArgs::ws(0, 9).ps([ptr::null_mut(), ptr::null_mut(), spec_v.cast_mut()]);
    unsafe { call_b(106, &mut a9, err) };
    let clause_sz = a9.u[0] as usize;
    let _cl_buf = vec![0u8; clause_sz];
    let Some(pi) =
        (unsafe { crate::f2e_f2agg_ffi::leaf_bridge::pg_bind_single_pred(spec_v, f, err) })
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
    let ext = unsafe { &*sp.ext.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>() };
    let mut ol = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([3, ext.elem.col_leaf[col.slot as usize]])
        .ps([o.cast_mut().cast()]);
    unsafe { call_b(106, &mut ol, err) };
    if ol.s[1] != want_leaf {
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
    len_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([1])
        .ss_arr([5, col])
        .ps([eev.cast_mut()]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *bytes_out = a.p[1].cast();
        *len_out = a.w[1];
    }
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_bind_filter_clause<C>(
    spec_v: *const c_void,
    f: c_int,
    cl_out: *mut C,
    err: *mut SiftErrBuf,
) {
    let mut a9 = F2AggLeafArgs::ws(0, 9).ps([ptr::null_mut(), ptr::null_mut(), spec_v.cast_mut()]);
    unsafe { call_b(106, &mut a9, err) };
    let mut ba = F2AggLeafArgs::ws(1, 0).ps([
        unsafe { pg_list_nth(a9.p[1], f) },
        spec_v.cast_mut(),
        cl_out.cast(),
    ]);
    if unsafe { call_b(104, &mut ba, err) } == SiftStatus::Ok && !ba.b[0] {
        let mut inv = F2AggLeafArgs::ws(6, 0);
        inv.p[0] = c"FILTER clause of aggregate scan is not compiled"
            .as_ptr()
            .cast_mut()
            .cast();
        unsafe { call_a(A_ERR_OP, &mut inv, err) };
    }
}

pub(crate) unsafe fn sift_pg_map_spec_probe_meta(
    base: *mut c_void,
    base_oid: *mut u32,
    inval: *mut u64,
    cid: *mut u32,
) {
    let rm = unsafe { F2AggLeafArgs::default().ps([base]).qa(A_REL_META) };
    let env = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    unsafe {
        *base_oid = rm.w[0];
        *inval = env.u[0];
        *cid = env.w[0];
    }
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
    busy_out: *mut bool,
    has_pred_out: *mut bool,
    gl_out: *mut c_int,
    gran_out: *mut u32,
    layout_out: *mut L,
    implied_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut op = F2AggLeafArgs::default().ws_arr([5, oid]);
    op.s[0] = 1; // AccessShareLock
    if unsafe { call_a(A_REL_OPEN_CLOSE, &mut op, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe { *busy_out = op.b[0] };
    let derived = op.p[0];
    if op.b[0] || derived.is_null() {
        return false;
    }
    let mut ok = false;
    let mut rm = F2AggLeafArgs::default().ps([derived]);
    let mut ri = F2AggLeafArgs::ws(1, 0).ps([derived]);
    if unsafe { call_a(A_REL_META, &mut rm, err) } == SiftStatus::Ok
        && unsafe { call_a(A_REL_META, &mut ri, err) } == SiftStatus::Ok
    {
        let indpred = ri.p[1];
        unsafe { *has_pred_out = ri.b[0] };
        let mut pb = F2AggLeafArgs::default()
            .ws_arr([5, oid])
            .ss_arr([25])
            .ps([heap_v]);
        let mut imp = F2AggLeafArgs::default().ps([indpred, fq.cast_mut()]);
        let dkind =
            unsafe { crate::f2e_f2agg_ffi::preagg_core_ffi::host::sift_derived_kind(rm.w[1]) };
        let pred_ok = rm.b[2]
            && dkind == SIFT_AM_PREAGG
            && unsafe { call_b(103, &mut pb, err) } == SiftStatus::Ok
            && pb.w[0] == base_oid
            && unsafe { call_a(A_EXPR_PRED, &mut imp, err) } == SiftStatus::Ok
            && imp.b[0];
        if pred_ok {
            let mut pr = F2AggLeafArgs::ws(5, 24).ps([heap_v, derived, base_v]);
            if unsafe { call_b(103, &mut pr, err) } == SiftStatus::Ok {
                unsafe { *gran_out = pr.w[0] };
                if !pr.p[0].is_null() {
                    let sp = unsafe { &*pr.p[0].cast::<CSiftPreaggIndexSpec>() };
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
                    if ri.b[0] && !schema.is_null() && npred > 0 {
                        let mut tmp: crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPreaggStored =
                            unsafe { core::mem::zeroed() };
                        tmp.index = derived;
                        let imp_bms = unsafe {
                            super::map_a::sift_pg_map_stored_implied_preds(
                                (&raw const tmp).cast(),
                                base_v,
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
    let mut cl = F2AggLeafArgs::ws(7, 1).ps([derived]);
    unsafe { call_a(A_REL_OPEN_CLOSE, &mut cl, err) };
    ok
}

pub(crate) unsafe fn sift_pg_map_stored_candidates(
    heap: *mut c_void,
    preferred: u32,
    veto: *mut c_void,
    out: *mut u32,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, preferred])
        .ss_arr([19])
        .ps([heap, veto]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok || a.p[0].is_null() {
        return 0;
    }
    let oids = a.p[0];
    let len = unsafe { pg_list_len(oids) };
    let n = len.min(cap);
    for i in 0..n {
        let g = unsafe { F2AggLeafArgs::ws(3, i).ps([oids]).qa(A_LIST_OP) };
        unsafe { *out.add(i as usize) = g.w[0] };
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([3, key_lookup_dims])
        .ss_arr([5, dead_left])
        .ps([u.cast(), spec.cast_mut().cast(), ext.cast()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_pull_only_granule<U>(
    u: *mut U,
    o: *const CSiftF2GranOffer,
    sub_preds: *const SiftColPred,
    err: *mut SiftErrBuf,
) {
    let mut a =
        F2AggLeafArgs::ws(4, 7).ps([u.cast(), o.cast_mut().cast(), sub_preds.cast_mut().cast()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_inline_ok(o: *const CSiftF2GranOffer) -> bool {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(105, 2, 4, &[o.cast_mut().cast()]) };
    a.b[0]
}
