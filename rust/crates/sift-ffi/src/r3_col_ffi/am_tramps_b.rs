//! Split submodule of `am_tramps`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::codec_policy::{SiftCcPolicy, sift_cc_policy_for_columns};
use crate::flip4_table_f2::col_am_opts::{
    CSiftKeyOrderItem, sift_rs_col_key_cut_strip, sift_rs_col_sketch_validate,
    sift_rs_key_order_parse,
};
use crate::flip7_core_root::col_abi::{SiftColDef, SiftColPred, SiftColValue};
use crate::kll::SiftKllSpecCol as CSiftKllSpecCol;
use crate::kll_wire::sift_kll_spec_parse;
use crate::r3_ajsp_ffi::col_am_orch::{
    sift_rs_col_chain_root_hit, sift_rs_col_is_scope_journal, sift_rs_col_key_cut_auto,
    sift_rs_col_key_order_auto, sift_rs_col_key_order_auto_pending, sift_rs_col_paths_unresolved,
};
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_FORMAT_MAJOR, cm_col_ops, cm_op, cm_opt_str_raw, cm_q,
    cm_rel_info, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_table_close, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_host_b::{CSiftColIndexMeta, CSiftColRel};
use crate::r3_col_ffi::am_sql::{conn_fill_none_try, sql_resolve_major};
use crate::r3_col_ffi::col_admin::{
    CSiftIxScan, sift_rs_ix_att_pos, sift_rs_ixscan_init, sift_rs_ixscan_next,
    sift_rs_ixscan_next_slot, sift_rs_ixscan_rescan,
};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_alter;
use crate::r3_col_ffi::scope_make::sift_rs_scope_journal_alter;
use crate::r3_col_ffi::track_hear::sift_rs_col_open_heap_briefly;
use crate::r3_col_ffi::track_swap::sift_rs_col_track_trigger_index;
use crate::r3_f1_bm_ffi::abi::SiftConnStampC;
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_row_key_check;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};
use crate::r3_tbl2_ffi::col_am_conn::{
    CSiftConnParent, CSiftConnSpec, CSiftConnSpecs, sift_rs_conn_parents, sift_rs_conn_route_alter,
    sift_rs_conn_route_check_parents, sift_rs_conn_route_format1, sift_rs_conn_route_serving,
    sift_rs_conn_serving_index, sift_rs_jrnl_changed, sift_rs_jrnl_covers_rows,
    sift_rs_jrnl_inserted_rows, sift_rs_jrnl_on, sift_rs_jrnl_take, sift_rs_jrnl_unchanged,
    sift_rs_jrnl_vouches, sift_rs_scope_journal_read_stamp,
};
use crate::r3_tbl2_ffi::col_am_lock::{sift_rs_col_drain_writers, sift_rs_col_prepare_connect};
use crate::r3_tbl2_ffi::col_am_options::{
    sift_rs_col_am_return_walk, sift_rs_col_amoptions, sift_rs_col_option_error,
    sift_rs_col_validate_opt, sift_rs_col_warn_f2_build_relopts,
    sift_rs_col_warn_f2_deprecated_relopts,
};
use crate::r3_tbl2_ffi::col_am_preds::{
    sift_rs_col_eq_pred, sift_rs_col_handed_sel, sift_rs_col_key_preds, sift_rs_col_key_value,
    sift_rs_col_or_consts,
};
use crate::r3_tbl2_ffi::col_am_preds_core::CColKeys;
use crate::r3_tbl2_ffi::col_am_rel::{
    sift_rs_col_build_rel, sift_rs_col_oid_format, sift_rs_col_plan_cache_memo,
    sift_rs_col_plan_end, sift_rs_col_plan_rel, sift_rs_col_rekey,
};
use crate::r3_tbl2_ffi::col_am_router::{
    sift_rs_col_flush_held, sift_rs_col_ops_for_build, sift_rs_col_ops_of_major,
    sift_rs_col_route_ambeginscan, sift_rs_col_route_ambuild, sift_rs_col_route_ambuildempty,
    sift_rs_col_route_ambuildphasename, sift_rs_col_route_ambulkdelete,
    sift_rs_col_route_amcanreturn, sift_rs_col_route_amcostestimate, sift_rs_col_route_aminsert,
    sift_rs_col_route_amvacuumcleanup,
};
use crate::tbc_rest_ffi::col_am_rest::{CColTrackEntry, sift_rs_col_track_get};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::JSONBOID;
use sift_abi::{SiftErrBuf, SiftStatus};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_order_parse(
    text: *const c_char,
    items: *mut CSiftKeyOrderItem,
    n: *mut c_int,
    table: bool,
) -> *const c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_key_order_parse(text, items, n, table, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_am_oid() -> u32 {
    let mut c = CpgCall::default();
    unsafe { cm_q(24, &mut c) };
    c.u[0] as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_index(idx: *mut c_void) -> bool {
    let info = unsafe { cm_rel_info(idx) };
    info.u[0] as u32 == info.u[2] as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_is_index_oid(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut oc = CpgCall::default();
            oc.i[0] = 10;
            oc.u[0] = oid as u64;
            oc.b[0] = false;
            let st = cm_op(16, &mut oc, eb);
            if st != SiftStatus::Ok || oc.p[1].is_null() {
                return st;
            }
            let rinfo = cm_rel_info(oc.p[1]);
            *out = rinfo.u[0] != rinfo.u[4] && rinfo.u[0] == rinfo.u[2];
            oc.b[0] = true;
            oc.p[0] = oc.p[1];
            cm_op(16, &mut oc, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel(idx: *mut c_void) -> *mut c_void {
    let info = unsafe { cm_rel_info(idx) };
    if !info.p[3].is_null() {
        return info.p[3];
    }
    let r = unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_build_rel(idx, info.p[5].cast(), out, eb)
        })
    };
    let mut sc = CpgCall::default();
    sc.p[0] = idx;
    sc.p[2] = r;
    unsafe { cm_q(21, &mut sc) };
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_built(idx: *mut c_void) -> *const c_void {
    unsafe { cm_rel_info(idx) }.p[3]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ops(idx: *mut c_void) -> *const c_void {
    let info = unsafe { cm_rel_info(idx) };
    if !info.p[3].is_null() {
        return unsafe { *(info.p[3].cast::<*const c_void>()) };
    }
    unsafe {
        pg_rs_call_out(idx, ptr::null(), |out, eb| match cm_col_ops(idx, eb) {
            Ok(o) => {
                *out = o;
                SiftStatus::Ok
            }
            Err(st) => st,
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_format_major(idx: *mut c_void) -> u16 {
    let ops = unsafe { sift_col_ops(idx) };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    oq.u[0] as u16
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_oid_format(oid: u32) -> u16 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_oid_format(oid, false, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_oid_engine(oid: u32) -> u16 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_col_oid_format(oid, true, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rekey(
    idx: *mut c_void,
    attno: c_int,
    from: *const c_char,
    to: *const c_char,
) -> bool {
    unsafe {
        pg_rs_call_out(idx, false, |out, eb| {
            sift_rs_col_rekey(idx, attno, from, to, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_stale(oid: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            let mut idx = ptr::null_mut();
            let st = sift_cpg_index_open(oid, ACCESS_SHARE_LOCK, &mut idx, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            if sift_col_is_index(idx) {
                let info = cm_rel_info(idx);
                let mut rel = info.p[3];
                if rel.is_null() {
                    let st = sift_rs_col_build_rel(idx, info.p[5].cast(), &mut rel, eb);
                    if st != SiftStatus::Ok {
                        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                        return st;
                    }
                    let mut sc = CpgCall::default();
                    sc.p[0] = idx;
                    sc.p[2] = rel;
                    cm_q(21, &mut sc);
                }
                *out = (*(rel.cast::<CSiftColRel>())).stale;
            }
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_file_view(
    idx: *mut c_void,
    loc: *const c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            let mut c = CpgCall::default();
            c.i[0] = 9;
            c.p[0] = idx;
            c.p[1] = loc as *mut c_void;
            c.b[0] = false;
            let st = cm_op(16, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.p[2];
            }
            st
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_file_view_close(v: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut c = CpgCall::default();
            c.i[0] = 9;
            c.p[0] = v;
            c.b[0] = true;
            cm_op(16, &mut c, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_rowcxt(r_ptr: *mut c_void) -> *mut c_void {
    let r = unsafe { &mut *(r_ptr.cast::<CSiftColRel>()) };
    if r.rowcxt.is_null() {
        let mut q = CpgCall::default();
        q.p[0] = r_ptr;
        unsafe { crate::r3_col_ffi::gran_host::sift_cm_gran_q(17, &mut q) };
        let parent = q.p[1];
        r.rowcxt = unsafe {
            pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
                sift_cpg_mcxt_create(parent, c"sift cache col insert".as_ptr(), true, out, eb)
            })
        };
    }
    r.rowcxt
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_rel_private(idx: *mut c_void, cx: *mut c_void) -> *mut c_void {
    let r = unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            sift_rs_col_build_rel(idx, cx.cast(), out, eb)
        })
    };
    #[cfg(feature = "testing")]
    unsafe {
        crate::r3_col_ffi::pg_prim::sift_col_test_inval(idx);
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_peer_open(oid: u32) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut oc = CpgCall::default();
            oc.i[0] = 10;
            oc.u[0] = oid as u64;
            oc.b[0] = false;
            let st = cm_op(16, &mut oc, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            if oc.p[1].is_null() {
                let msg = std::ffi::CString::new(std::format!(
                    "sift: index {oid} of a locked table does not exist"
                ))
                .unwrap();
                return sift_r3_raise_err_try(0, msg.as_ptr(), ptr::null(), ptr::null(), eb);
            }
            *out = oc.p[1];
            SiftStatus::Ok
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_peer_close(p: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut oc = CpgCall::default();
            oc.i[0] = 10;
            oc.p[0] = p;
            oc.b[0] = true;
            cm_op(16, &mut oc, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_defs(idx: *mut c_void) -> *const CSiftColIndexMeta {
    let r = unsafe { &mut *(sift_col_rel(idx).cast::<CSiftColRel>()) };
    let info = unsafe { cm_rel_info(idx) };
    let mut pq = CpgCall::default();
    pq.p[0] = idx;
    pq.i[0] = -1;
    unsafe { cm_q(21, &mut pq) };
    r.meta.valid = info.b[1] && info.b[2];
    r.meta.partial = pq.b[0];
    &r.meta
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_leaf_name(
    idx: *mut c_void,
    def: *const SiftColDef,
) -> *const c_char {
    let d = unsafe { &*def };
    if !d.path.is_null() && unsafe { *d.path } != 0 {
        return d.path;
    }
    let info = unsafe { cm_rel_info(idx) };
    let mut aq = CpgCall::default();
    aq.p[0] = info.p[1];
    aq.i[0] = d.attno as i64;
    unsafe { cm_q(20, &mut aq) };
    aq.p[2].cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_att_expr(idx: *mut c_void, attno: c_int) -> *mut c_void {
    let info = unsafe { cm_rel_info(idx) };
    let indkeys = info.p[2].cast::<i16>();
    let ha = unsafe { *indkeys.add((attno - 1) as usize) };
    #[cfg(feature = "testing")]
    unsafe {
        crate::r3_col_ffi::pg_prim::sift_col_test_inval(idx);
    }
    let mut c = CpgCall::default();
    c.i[0] = 14;
    if ha != 0 {
        let mut aq = CpgCall::default();
        aq.p[0] = info.p[1];
        aq.i[0] = attno as i64;
        unsafe { cm_q(20, &mut aq) };
        c.b[0] = true;
        c.i[1] = ha as i64;
        c.u[0] = aq.u[0];
        c.i[2] = aq.i[2];
        c.u[1] = aq.u[1];
    } else {
        let mut k = 0i64;
        for i in 0..(attno - 1) as usize {
            if unsafe { *indkeys.add(i) } == 0 {
                k += 1;
            }
        }
        c.b[0] = false;
        c.p[0] = idx;
        c.i[1] = k;
    }
    unsafe {
        pg_rs_call_out(idx, ptr::null_mut(), |out, eb| {
            let st = cm_op(15, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.p[1];
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_end(started: bool) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_plan_end(started, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_cache_memo(epoch: *mut u64) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut cx = ptr::null_mut();
            let st = sift_rs_col_plan_cache_memo(epoch, &mut cx, eb);
            if st == SiftStatus::Ok {
                *out = cx.cast();
            }
            st
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_plan_rel(idx: *mut c_void) -> *const c_void {
    unsafe {
        pg_rs_call_out(idx, ptr::null(), |out, eb| {
            sift_rs_col_plan_rel(idx, out, eb)
        })
    }
}

// ---- Predicates & connections trampolines ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn key_value(at: u32, tm: i32, d: usize, v: *mut SiftColValue) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_key_value(at, tm, d, v.cast(), eb)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_or_consts(
    q: *const c_void,
    opno: *mut u32,
    vals: *mut *mut usize,
    nvals: *mut c_int,
) -> *const c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_col_or_consts(q, opno, vals, nvals, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_handed_sel(
    root: *mut c_void,
    path: *const c_void,
    infix: bool,
) -> f64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 1.0, |out, eb| {
            sift_rs_col_handed_sel(root, path, infix, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_eq_pred(
    leaf: c_int,
    eq: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_eq_pred(leaf, eq, p.cast(), v.cast(), out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_preds(
    keys: *const c_void,
    nkeys: c_int,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_col_key_preds(keys, nkeys, k, preds.cast(), out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn scan_preds(
    scan: *mut c_void,
    k: *mut CColKeys,
    preds: *mut SiftColPred,
) -> bool {
    let mut q = CpgCall::default();
    q.p[0] = scan;
    unsafe { cm_q(25, &mut q) };
    unsafe { sift_col_key_preds(q.p[1], q.i[0] as c_int, k, preds) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_on(idx: *mut c_void) -> bool {
    unsafe { pg_rs_call_out(idx, false, |out, eb| sift_rs_jrnl_on(idx, out, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_covers_rows(h: *mut c_void, idx: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(idx, false, |out, eb| {
            sift_rs_jrnl_covers_rows(h, idx, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_take(
    h: *mut c_void,
    idx: *mut c_void,
    s: *mut c_void,
    st: *mut SiftConnStampC,
) -> c_int {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_jrnl_take(h, idx, s, st.cast(), out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_vouches(
    h: *mut c_void,
    idx: *mut c_void,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> c_int {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_jrnl_vouches(h, idx, st.cast(), s, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_journal_read_stamp(
    rel: *mut c_void,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> SiftConnStampC {
    unsafe {
        pg_rs_call_out(rel, SiftConnStampC::default(), |out, eb| {
            sift_rs_scope_journal_read_stamp(rel, st.cast(), s, ptr::from_mut(out).cast(), eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_inserted_rows(
    h: *mut c_void,
    idx: *mut c_void,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> u64 {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_jrnl_inserted_rows(h, idx, st.cast(), s, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_changed(
    h: *mut c_void,
    idx: *mut c_void,
    st: *const SiftConnStampC,
    s: *mut c_void,
    cap: u32,
    hr: bool,
    keys: *mut c_void,
) -> c_int {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_jrnl_changed(h, idx, st.cast(), s, cap, hr, keys, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_jrnl_unchanged(
    h: *mut c_void,
    idx: *mut c_void,
    st: *const SiftConnStampC,
    s: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(idx, false, |out, eb| {
            sift_rs_jrnl_unchanged(h, idx, st.cast(), s, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_serving_index(p: *mut c_void, k: i16, wm: u16) -> u32 {
    unsafe {
        pg_rs_call_out(p, 0, |out, eb| {
            sift_rs_conn_serving_index(p, k, wm, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_parents(
    h: *mut c_void,
    idx: *mut c_void,
    sp: *const CSiftConnSpecs,
    out_arr: *mut CSiftConnParent,
) -> c_int {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_conn_parents(h, idx, sp, out_arr, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_serving(
    h: *mut c_void,
    idx: *mut c_void,
    s: *const CSiftConnSpec,
    p: *mut *mut c_void,
) -> u32 {
    unsafe {
        pg_rs_call_out(idx, 0, |out, eb| {
            sift_rs_conn_route_serving(h, idx, s, p, out, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_route_format1(h: *mut c_void, idx: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(idx, false, |out, eb| {
            sift_rs_conn_route_format1(h, idx, out, eb)
        })
    }
}
