//! PostgreSQL version-specific planner helpers.
#![cfg(feature = "host-pg")]
#![allow(dead_code)]

use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use sift_host::SiftError;

use crate::plan::host::client::{
    SiftApArgs, fd_addr, fd_batch, fd_get, fd_set, list_length, list_ptr, node_tags, read,
    struct_size,
};
use crate::plan::host::fields::*;

macro_rules! pack {
    ($args:ident, $($field:ident $([$offset:literal])? = $values:expr),+ $(,)?) => {{
        $({
            let values = $values;
            $args.$field $([$offset..])? [..values.len()].copy_from_slice(&values);
        })+
    }};
}
pub(crate) use pack;

macro_rules! host_op {
    ($args:ident, $op:ident, $($slots:tt)+) => {{
        $crate::plan::host::inlines::pack!($args, $($slots)+);
        $crate::plan::host::operations::$op(&mut $args)
    }};
}
pub(crate) use host_op;

#[inline]
fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

use crate::pg::p2u;

use sift_pg_agg_abi::externs::MemoryContextReset;
use sift_pg_agg_abi::externs::get_collation_isdeterministic;
use sift_pg_agg_abi::externs::getBaseType;

pub fn pgstat_count_index_scan(rel: *mut c_void) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_pgstat_count_index_scan(
            rel: *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    // SAFETY: the host receives live planner arguments for this call.
    unsafe { host_result!(sift_ap_pgstat_count_index_scan(rel)) }?;
    Ok(())
}

pub fn sift_index_beginscan(
    hp: *mut c_void,
    ix: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    nkeys: i64,
) -> Result<*mut c_void, SiftError> {
    unsafe extern "C" {
        fn sift_ap_index_beginscan(
            hp: *mut c_void,
            ix: *mut c_void,
            snap: *mut sift_abi::HostSnap,
            nkeys: c_int,
            out: *mut *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut out = Default::default();
    // SAFETY: the host receives live planner arguments for this call.
    unsafe {
        sift_pg_base::host_result!(sift_ap_index_beginscan(
            hp,
            ix,
            snap,
            nkeys as _,
            &raw mut out
        ))
    }?;
    Ok(out)
}

pub fn sift_table_beginscan(
    hp: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    nkeys: i64,
    keys: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe extern "C" {
        fn sift_ap_table_beginscan(
            hp: *mut c_void,
            snap: *mut sift_abi::HostSnap,
            nkeys: c_int,
            keys: *mut c_void,
            out: *mut *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut out = Default::default();
    // SAFETY: the host receives live planner arguments for this call.
    unsafe {
        sift_pg_base::host_result!(sift_ap_table_beginscan(
            hp,
            snap,
            nkeys as _,
            keys,
            &raw mut out
        ))
    }?;
    Ok(out)
}

pub fn sift_index_scan_set_instrument(sc: *mut c_void, ps: *mut c_void) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_index_scan_set_instrument(sc: *mut c_void, ps: *mut c_void) -> ();
    }
    // SAFETY: the host receives live planner arguments for this call.
    Ok(unsafe { sift_ap_index_scan_set_instrument(sc, ps) })
}

pub fn sift_tupdesc_finalize(td: *mut sift_abi::PgTupleDesc) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_tupdesc_finalize(
            td: *mut sift_abi::PgTupleDesc,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    // SAFETY: the host receives live planner arguments for this call.
    unsafe { host_result!(sift_ap_tupdesc_finalize(td)) }?;
    Ok(())
}

pub fn sift_rel_unique_bound(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    unsafe extern "C" {
        fn sift_ap_rel_unique_bound(
            root: *mut sift_abi::HostPlannerInfo,
            rel: *mut sift_abi::HostRelOptInfo,
            out: *mut bool,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut out = Default::default();
    // SAFETY: the host receives live planner arguments for this call.
    unsafe { host_result!(sift_ap_rel_unique_bound(root, rel, &raw mut out)) }?;
    Ok(out)
}

pub fn sift_collate_is_c(oid: u64) -> Result<bool, SiftError> {
    pg_leaf::collate_is_c(oid as u32)
}

pub fn sift_ctype_is_c(oid: u64) -> Result<bool, SiftError> {
    pg_leaf::ctype_is_c(oid as u32)
}

pub fn sift_op_strategies(opno: u64) -> Result<*mut c_void, SiftError> {
    unsafe extern "C" {
        fn sift_ap_btree_strategies(
            opno: u32,
            out: *mut *mut sift_abi::PgList,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut out = Default::default();
    // SAFETY: the host receives live planner arguments for this call.
    unsafe { host_result!(sift_ap_btree_strategies(opno as _, &raw mut out)) }?;
    Ok(out.cast())
}

pub fn sift_numeric_int8(num: *mut c_void) -> Result<(i64, bool), SiftError> {
    unsafe extern "C" {
        fn sift_ap_numeric_int8(
            num: *mut c_void,
            failed: *mut bool,
            out: *mut i64,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut failed = false;
    let mut out = Default::default();
    // SAFETY: the host receives live planner arguments for this call.
    unsafe { host_result!(sift_ap_numeric_int8(num, &raw mut failed, &raw mut out)) }?;
    Ok((out, failed))
}

pub fn sift_att_notnull_validated(relid: u64, att: i64) -> Result<bool, SiftError> {
    unsafe extern "C" {
        fn sift_ap_att_notnull_validated(
            relid: u32,
            att: i16,
            out: *mut bool,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    sift_pg_base::guard::host_out(false, |out, err| unsafe {
        sift_ap_att_notnull_validated(relid as _, att as _, out, err)
    })
}

pub fn sift_pg_catalog_opname(opno: u64, opfuncid: u64) -> Result<*mut c_void, SiftError> {
    unsafe extern "C" {
        fn sift_ap_pg_catalog_opname(
            opno: u32,
            opfuncid: u32,
            out: *mut *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    sift_pg_base::guard::host_out(ptr::null_mut(), |out, err| unsafe {
        sift_ap_pg_catalog_opname(opno as _, opfuncid as _, out, err)
    })
}

pub fn sift_budget_check(
    bytes: u64,
    limit_kb: i64,
    what: *const c_char,
    setting: *const c_char,
    hint: *const c_char,
) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_budget_check(
            bytes: u64,
            limit_kb: c_int,
            what: *const c_char,
            setting: *const c_char,
            hint: *const c_char,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    // SAFETY: the host receives live planner arguments for this call.
    unsafe {
        sift_pg_base::host_result!(sift_ap_budget_check(
            bytes,
            limit_kb as _,
            what,
            setting,
            hint
        ))
    }?;
    Ok(())
}

pub fn sift_stat_add(stat: u64, n: i64) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_stat_add(stat: c_int, n: i64) -> ();
    }
    // SAFETY: the host receives live planner arguments for this call.
    Ok(unsafe { sift_ap_stat_add(stat as _, n) })
}

pub fn sift_relid_is_sift_table(oid: u64) -> Result<bool, SiftError> {
    pg_leaf::relid_is_sift_table(oid as u32)
}

pub fn is_parallel_worker() -> Result<bool, SiftError> {
    unsafe extern "C" {
        #[link_name = "sift_pg_is_parallel_worker"]
        fn sift_ap_is_parallel_worker() -> bool;
    }
    // SAFETY: the host receives live planner arguments for this call.
    Ok(unsafe { sift_ap_is_parallel_worker() })
}

pub fn sift_merge_outer_presorted(m: *const c_void) -> Result<u64, SiftError> {
    unsafe extern "C" {
        fn sift_ap_merge_outer_presorted(m: *const c_void) -> u64;
    }
    // SAFETY: the host receives live planner arguments for this call.
    Ok(unsafe { sift_ap_merge_outer_presorted(m) })
}

/* ---- Pure Rust implementations of header-only `static inline` helpers ---- */

pub fn reset_expr_context(ec: *mut c_void) -> Result<(), SiftError> {
    let ptm = fd_get(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
    invoke::call!(MemoryContextReset, void_ptr, ptm)?;
    Ok(())
}

pub fn sift_cscan_rescan(cs: *mut c_void) -> Result<(), SiftError> {
    pg_leaf::custom_rescan(cs)
}

pub fn agg_coll_det(coll: u64) -> Result<bool, SiftError> {
    if coll == 0 {
        return Ok(true);
    }
    Ok(invoke::call!(get_collation_isdeterministic, bool_u32, coll)? != 0)
}

pub fn agg_refused_at(p: *mut c_void, why: u64, e: *mut c_void) -> bool {
    if fd_get(p, FD_AGGPLAN_WHY) == 0 {
        fd_set(p, FD_AGGPLAN_WHY, why);
        fd_set(p, FD_AGGPLAN_WHY_AT, p2u(e));
    }
    false
}

pub fn sift_agg_class(typid: u64) -> u64 {
    match typid {
        21 | 23 | 1082 => 1,
        20 | 1114 | 1184 | 1700 => 2,
        700 | 701 => 3,
        16 => 4,
        25 | 1043 => 5,
        _ => 0,
    }
}

pub fn sift_agg_arg_val_type(typid: u64) -> bool {
    let c = sift_agg_class(typid);
    (c == 1 || c == 2) && typid != 1700
}

pub fn sift_agg_kind_distinct(kind: u64) -> bool {
    matches!(kind, 6 | 18 | 19)
}

pub fn sift_agg_vatt_is_json(attno: i64) -> bool {
    attno >= (3 << 13)
}

pub fn sift_agg_col_input_attno(c: *const c_void) -> i64 {
    let [attno, typid, jleaf, jmember, jtype, jcast, jint] = fd_batch(
        c,
        [
            FD_SIFTAGGCOL_ATTNO,
            FD_SIFTAGGCOL_TYPID,
            FD_SIFTAGGCOL_JLEAF,
            FD_SIFTAGGCOL_JMEMBER,
            FD_SIFTAGGCOL_JTYPE,
            FD_SIFTAGGCOL_JSONB_CAST,
            FD_SIFTAGGCOL_JINT,
        ],
    );
    let jm = jmember as i64;
    if jm > 0 {
        return (3 << 13) + 7 * 1024 + 2 * (jm - 1) + i64::from(jcast != 0);
    }
    let jl = jleaf as i64;
    if jl == 0 {
        return attno as i64;
    }
    let base: i64 = if jtype != 0 {
        if typid == 16 {
            (3 << 13) + 4 * 1024
        } else {
            3 << 13
        }
    } else if jint != 0 {
        (3 << 13) + 6 * 1024
    } else if typid == 701 || typid == 700 {
        (3 << 13) + 2 * 1024
    } else if typid == 16 {
        (3 << 13) + 3 * 1024
    } else if typid == 20 {
        (3 << 13) + 5 * 1024
    } else {
        (3 << 13) + 1024
    };
    base + jl - 1
}

pub fn sift_agg_col_same(a: *const c_void, b: *const c_void) -> bool {
    const FDS1: [u16; 8] = [
        FD_SIFTAGGCOL_ATTNO,
        FD_SIFTAGGCOL_TYPID,
        FD_SIFTAGGCOL_JLEAF,
        FD_SIFTAGGCOL_JMEMBER,
        FD_SIFTAGGCOL_JTYPE,
        FD_SIFTAGGCOL_JSONB_CAST,
        FD_SIFTAGGCOL_JINT,
        FD_SIFTAGGCOL_SRC,
    ];
    const FDS2: [u16; 3] = [FD_SIFTAGGCOL_DIM, FD_SIFTAGGCOL_SLOT, FD_SIFTAGGCOL_DERIVE];
    fd_batch(a, FDS1) == fd_batch(b, FDS1) && fd_batch(a, FDS2) == fd_batch(b, FDS2)
}

pub fn sift_agg_ext_piped(x: *const c_void) -> bool {
    if x.is_null() {
        return false;
    }
    let [nd, slo] = fd_batch(x, [FD_SIFTAGGEXT_NDIMS, FD_SIFTAGGEXT_SERIES_LO]);
    (nd as i64) > 0 || (slo as i64) > 0
}

pub fn sift_agg_spec_free(spec: *mut c_void) -> Result<(), SiftError> {
    if spec.is_null() {
        return Ok(());
    }
    let [ext, route] = fd_batch(spec, [FD_SIFTAGGSPEC_EXT, FD_SIFTAGGSPEC_ROUTE]);
    if ext != 0 {
        let _ = pg_leaf::free(u2p(ext))?;
    }
    if route != 0 {
        invoke::call!(
            crate::plan::scope::route_cache::sift_agg_scope_route_free,
            void_ptr,
            route
        )?;
    }
    let _ = pg_leaf::free(spec)?;
    Ok(())
}

pub fn sift_agg_spec_reads_score(s: *const c_void) -> bool {
    let [nk, na] = fd_batch(s, [FD_SIFTAGGSPEC_NKEYS, FD_SIFTAGGSPEC_NAGGS]);
    let kbase = fd_get(s, FD_SIFTAGGSPEC_KEY);
    let ksz = struct_size(SZ_SIFTAGGCOL);
    for i in 0..(nk as i64).max(0) as u64 {
        if (fd_get(u2p(kbase + i * ksz), FD_SIFTAGGCOL_ATTNO) as i64) == -1 {
            return true;
        }
    }
    let abase = fd_get(s, FD_SIFTAGGSPEC_AGG);
    let asz = struct_size(SZ_SIFTAGGCALL);
    for j in 0..(na as i64).max(0) as u64 {
        let ag = u2p(abase + j * asz);
        let [kd, att] = fd_batch(ag, [FD_SIFTAGGCALL_KIND, FD_SIFTAGGCALL_ARG_ATTNO]);
        if kd != 0 && kd != 7 && (att as i64) == -1 {
            return true;
        }
    }
    false
}

pub fn sift_agg_arg_list(expr: *mut c_void) -> Result<*mut c_void, SiftError> {
    let node = pg_leaf::target_entry(expr, 1, core::ptr::null_mut(), 0, 0)?;
    Ok(pg_leaf::list1(node)?)
}

pub fn sift_agg_tlist_add(
    tlist_pp: *mut *mut c_void,
    expr: *mut c_void,
    name: *mut c_void,
    resjunk: bool,
) -> Result<*mut c_void, SiftError> {
    let cur = unsafe { *tlist_pp };
    let len = list_length(cur.cast()) as i64;
    let node = pg_leaf::target_entry(expr, len + 1, name, 0, i64::from(resjunk))?;
    let nl = pg_leaf::append(cur, node)?;
    unsafe { *tlist_pp = nl };
    Ok(node)
}

pub fn sift_agg_budget_room(b: *const c_void, self_bytes: u64) -> u64 {
    if b.is_null() {
        return u64::MAX;
    }
    let [total, reserved] = fd_batch(b, [FD_SIFTAGGBUDGET_TOTAL, FD_SIFTAGGBUDGET_RESERVED]);
    if total == u64::MAX {
        return u64::MAX;
    }
    let other = reserved.saturating_sub(self_bytes);
    total.saturating_sub(other)
}

pub fn sift_agg_budget_update(b: *mut c_void, comp: c_int, tracked: *mut u64, new_bytes: u64) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let old = *tracked;
        *tracked = new_bytes;
        if b.is_null() || new_bytes == old {
            return;
        }
        if new_bytes > old {
            crate::hooks::sift_agg_budget_reserve_force(b, comp, new_bytes - old);
        } else {
            crate::hooks::sift_agg_budget_release(b, comp, old - new_bytes);
        }
    }
}

pub fn sift_work_budget() -> u64 {
    let settings = crate::plan::host::snapshot::planner_settings();
    (settings.work_mem.max(1) as u64) * 1024
}

pub fn sift_hash_budget() -> Result<u64, SiftError> {
    // SAFETY: `sift_r3_dist_hash_budget` reads PostgreSQL hash memory budget without throwing.
    Ok(unsafe { crate::hooks::sift_r3_dist_hash_budget() })
}

pub fn sift_agg_par_two_stage_cap(workers: u32) -> u32 {
    65536u32.min(262_144u32 / workers)
}

pub fn sift_agg_join_keeps_side(jt: u64, outer: bool) -> bool {
    if outer {
        matches!(jt, 1 | 2 | 5)
    } else {
        jt == 3 || jt == 2 || jt == sift_pg_sys::pg_layout().join_right_anti as u64
    }
}

pub fn sift_agg_join_hash_outer_first(h: *const c_void) -> bool {
    let [jt, par, op, ip] = fd_batch(
        h,
        [
            FD_HASHPATH_JPATH_JOINTYPE,
            FD_HASHPATH_JPATH_PATH_PARALLEL_AWARE,
            FD_HASHPATH_JPATH_OUTERJOINPATH,
            FD_HASHPATH_JPATH_INNERJOINPATH,
        ],
    );
    if sift_agg_join_keeps_side(jt, false) || par != 0 {
        return false;
    }
    if sift_agg_join_keeps_side(jt, true) {
        return true;
    }
    f64::from_bits(read::path_startup(op)) < f64::from_bits(read::path_total(ip))
}

pub fn sift_agg_join_merge_sorts_outer(m: *const c_void) -> Result<bool, SiftError> {
    if fd_get(m, FD_MERGEPATH_OUTERSORTKEYS) == 0 {
        return Ok(false);
    }
    Ok(sift_merge_outer_presorted(m)? == 0)
}

pub fn sift_agg_join_rels_of(p: *const c_void) -> *mut c_void {
    let par = u2p(read::path_parent(p as u64));
    let [rk, top, rids] = fd_batch(
        par,
        [
            FD_RELOPTINFO_RELOPTKIND,
            FD_RELOPTINFO_ROOT_PARENT_RELIDS,
            FD_RELOPTINFO_RELIDS,
        ],
    );
    let src = if matches!(rk, 2 | 3 | 5) { top } else { rids };
    u2p(src)
}

pub fn sift_agg_rte_stored(rte: *const c_void) -> bool {
    let [rk, rkd] = fd_batch(rte, [FD_RANGETBLENTRY_RTEKIND, FD_RANGETBLENTRY_RELKIND]);
    rk == 0 && (rkd as u8 == b'r' || rkd as u8 == b'm')
}

pub fn sift_base_type(typid: u64) -> Result<u64, SiftError> {
    if typid < 10_000 {
        Ok(typid)
    } else {
        invoke::call!(getBaseType, u32_u32, typid)
    }
}

#[repr(C)]
struct SiftBytesRaw {
    cx: *mut c_void,
    buf: *mut u8,
    len: u32,
    cap: u32,
}

pub fn sift_bytes_put(b: *mut c_void, p: *const c_void, n: u32) -> Result<(), SiftError> {
    let br = unsafe { &mut *b.cast::<SiftBytesRaw>() };
    if n > 0 {
        let need = u64::from(br.len) + u64::from(n);
        if need > u64::from(br.cap) {
            const MAX_ALLOC: u64 = 0x3FFF_FFFF;
            if need > MAX_ALLOC {
                pg_leaf::report_error(
                    0x2015_0000,
                    c"a key is over 1 GB".as_ptr().cast_mut().cast(),
                )?;
            }
            let ncap = (u64::from(br.cap) * 2).max(need).max(64).min(MAX_ALLOC) as u32;
            br.cap = ncap;
            br.buf = if br.buf.is_null() {
                pg_leaf::context_alloc(br.cx, u64::from(ncap))?.cast()
            } else {
                pg_leaf::resize(br.buf.cast(), u64::from(ncap))?.cast()
            };
        }
        unsafe {
            ptr::copy_nonoverlapping(p.cast::<u8>(), br.buf.add(br.len as usize), n as usize);
        }
    }
    br.len += n;
    Ok(())
}

pub fn sift_card_col(s: *const c_void, col: u64) -> Result<*const c_void, SiftError> {
    if s.is_null() {
        return Ok(ptr::null());
    }
    let [ncols, cols, ens] = fd_batch(
        s,
        [
            FD_SIFTCARDSTATSVIEW_NCOLS,
            FD_SIFTCARDSTATSVIEW_COLS,
            FD_SIFTCARDSTATSVIEW_ENSURE_COL,
        ],
    );
    if col >= ncols {
        return Ok(ptr::null());
    }
    if ens != 0 {
        invoke::void_ptr_u32(u2p(ens), p2u(s), col)?;
    }
    Ok(u2p(cols + col * struct_size(SZ_SIFTCOLCARDSTATS)))
}

pub fn sift_hyb_acl_push_max(nquals: i64, width: i64) -> i64 {
    let denom = 4u64 * (nquals.max(1) as u64) * (64 + width.max(4) as u64);
    let settings = crate::plan::host::snapshot::planner_settings();
    let cap = ((settings.work_mem as u64) * 1024) / denom;
    cap.min((i32::MAX - 1) as u64) as i64
}

pub fn sift_int_key(ty: u64, v: u64) -> i64 {
    match ty {
        16 => i64::from((v & 0xFF) != 0),
        21 => i64::from(v as i16),
        23 | 1082 => i64::from(v as i32),
        _ => v as i64,
    }
}

pub fn sift_int_key_datum(ty: u64, v: i64) -> u64 {
    match ty {
        16 => u64::from(v != 0),
        21 => v as i16 as u16 as u64,
        23 | 1082 => v as i32 as u32 as u64,
        _ => v as u64,
    }
}

pub fn sift_int_pair(a: u64, b: u64) -> bool {
    matches!(a, 21 | 23 | 20) && matches!(b, 21 | 23 | 20)
}

pub fn sift_plan_disabled(plan: *const c_void) -> (i64, f64) {
    let (dis, cost) = crate::plan::bridge::pg_common::sift_plan_disabled_rs(plan);
    (i64::from(dis), cost)
}

pub fn sift_rank_verify_doc(
    vis: *mut c_void,
    slot: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc_out: *mut *mut c_void,
    read_doc: *mut c_void,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    if !want_doc {
        if !doc_out.is_null() {
            unsafe { *doc_out = ptr::null_mut() };
        }
        return Ok(true);
    }
    if invoke::call!(
        crate::hooks::sift_vis_fetch,
        bool_ptr_ptr_ptr,
        p2u(vis),
        p2u(tid),
        p2u(slot)
    )? == 0
    {
        return Ok(false);
    }
    let d = u2p(invoke::ptr_ptr(read_doc, p2u(arg))?);
    unsafe { *doc_out = d };
    Ok(!d.is_null())
}

#[repr(C)]
struct SiftRsRtiSpan {
    off: u32,
    len: u32,
}

#[repr(C)]
struct SiftRsSpecialJoin {
    jointype: c_int,
    ojrelid: u32,
    min_lh: SiftRsRtiSpan,
    syn_lh: SiftRsRtiSpan,
    min_rh: SiftRsRtiSpan,
    syn_rh: SiftRsRtiSpan,
}

#[repr(C)]
struct SiftScopeRtiPool {
    data: *mut u32,
    len: c_int,
    cap: c_int,
}

fn rti_pool_add(
    pool: *mut SiftScopeRtiPool,
    bms: *const sift_abi::PgBitmapset,
) -> Result<SiftRsRtiSpan, SiftError> {
    let p = unsafe { &mut *pool };
    let mut sp = SiftRsRtiSpan {
        off: p.len as u32,
        len: 0,
    };
    let mut r: i64 = -1;
    loop {
        r = crate::plan::host::client::bitmap(bms).next((r) as i32) as u64 as i64;
        if r < 0 {
            break;
        }
        if p.len == p.cap {
            p.cap = if p.cap == 0 { 32 } else { p.cap * 2 };
            let bytes = (p.cap as u64) * 4;
            p.data = if p.data.is_null() {
                pg_leaf::alloc(bytes)?.cast()
            } else {
                pg_leaf::resize(p.data.cast(), bytes)?.cast()
            };
        }
        unsafe { *p.data.add(p.len as usize) = r as u32 };
        p.len += 1;
        sp.len += 1;
    }
    Ok(sp)
}

pub fn sift_scope_pack_sjs(
    list: *const sift_abi::PgList,
    pool: *mut c_void,
    nsjs_out: *mut c_int,
) -> Result<*mut c_void, SiftError> {
    let n = list_length(list) as i64;
    let sjs = if n > 0 {
        pg_leaf::alloc((n as u64) * struct_size(SZ_SIFTRSSPECIALJOIN))?.cast::<SiftRsSpecialJoin>()
    } else {
        ptr::null_mut()
    };
    let pp = pool.cast::<SiftScopeRtiPool>();
    for i in 0..n {
        let sj = u2p(list_ptr(list, i));
        let [jt, oj, mlh, slh, mrh, srh] = fd_batch(
            sj,
            [
                FD_SPECIALJOININFO_JOINTYPE,
                FD_SPECIALJOININFO_OJRELID,
                FD_SPECIALJOININFO_MIN_LEFTHAND,
                FD_SPECIALJOININFO_SYN_LEFTHAND,
                FD_SPECIALJOININFO_MIN_RIGHTHAND,
                FD_SPECIALJOININFO_SYN_RIGHTHAND,
            ],
        );
        let entry = SiftRsSpecialJoin {
            jointype: jt as c_int,
            ojrelid: oj as u32,
            min_lh: rti_pool_add(pp, u2p(mlh).cast())?,
            syn_lh: rti_pool_add(pp, u2p(slh).cast())?,
            min_rh: rti_pool_add(pp, u2p(mrh).cast())?,
            syn_rh: rti_pool_add(pp, u2p(srh).cast())?,
        };
        unsafe { *sjs.add(i as usize) = entry };
    }
    unsafe { *nsjs_out = n as c_int };
    Ok(sjs.cast())
}

pub fn sift_star_dense_shape(sh: *const c_void) -> bool {
    let [sp, md, nk, ns, d1, d2] = fd_batch(
        sh,
        [
            FD_SIFTSTARSHAPE_SPARSE,
            FD_SIFTSTARSHAPE_MODE,
            FD_SIFTSTARSHAPE_NKEYS,
            FD_SIFTSTARSHAPE_NULL_SAFE,
            FD_SIFTSTARSHAPE_DATE_TO_TS_MASK,
            FD_SIFTSTARSHAPE_DIM_DATE_TO_TS_MASK,
        ],
    );
    let period = matches!(md, 5 | 8 | 9 | 10 | 12);
    let preserves = matches!(md, 6 | 7 | 10 | 11);
    let kcls0 = unsafe { *fd_addr(sh.cast_mut(), FD_SIFTSTARSHAPE_KCLS).cast::<u32>() };
    sp == 0 && !period && !preserves && nk == 1 && kcls0 == 0 && ns == 0 && d1 == 0 && d2 == 0
}

pub fn sift_star_dim_peak_extra(d: *const c_void) -> u64 {
    let [b, pb] = fd_batch(d, [FD_SIFTSTARDIM_BYTES, FD_SIFTSTARDIM_PEAK_BYTES]);
    pb.saturating_sub(b)
}

pub fn sift_strip_relabel_const(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_tags(n, false).0 == 16 {
        n = u2p(fd_get(n, FD_RELABELTYPE_ARG));
    }
    n
}

pub fn sift_vec_cell_size(t: u64) -> u64 {
    match t {
        0 => 1,
        1 | 8 => 4,
        2 | 3 | 4 | 10 => 8,
        11 => 32,
        _ => 16,
    }
}

pub fn sift_vn_rewrite_aggs(e: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        crate::plan::s1::exports::sift_vn_rewrite_aggs_opts,
        ptr_ptr_bool,
        p2u(e),
        1
    )?))
}

pub fn sift_vn_rewrite_tlist(tl: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(u2p(invoke::call!(
        crate::plan::s1::exports::sift_vn_rewrite_tlist_opts,
        ptr_ptr_bool,
        p2u(tl),
        1
    )?))
}

macro_rules! read_fields {
    ($node:expr, $($name:ident = $id:expr),+ $(,)?) => {
        let [$($name),+] = $crate::plan::host::client::fd_batch($node, [$($id),+]);
    };
}
pub(crate) use read_fields;

pub(crate) fn scalar_op(
    op: crate::plan::host::operations::Operation,
    values: &[u64],
) -> Result<SiftApArgs, SiftError> {
    let mut args = SiftApArgs::default().with_u(values);
    op(&mut args)?;
    Ok(args)
}

pub(crate) fn pointer_op<const N: usize>(
    op: crate::plan::host::operations::Operation,
    sub: u64,
    pointers: &[u64; N],
) -> Result<u64, SiftError> {
    pointer_call(op, sub, pointers, &[])
}

pub(crate) fn pointer_call<const N: usize>(
    op: crate::plan::host::operations::Operation,
    sub: u64,
    pointers: &[u64; N],
    costs: &[f64],
) -> Result<u64, SiftError> {
    let mut args = SiftApArgs::default().with_u(&[sub]).with_d(costs);
    args.p[..N].copy_from_slice(&pointers.map(u2p));
    op(&mut args)?;
    Ok(p2u(args.p[0]))
}

pub(crate) fn set_pointers<const N: usize>(node: *mut c_void, fields: [(u16, *mut c_void); N]) {
    const {
        assert!(N <= 4);
    }
    super::client::fd_set_batch(node, fields.map(|(id, ptr)| (id, p2u(ptr))));
}

pub(crate) fn copy_string(src: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::duplicate(src)
}

pub(crate) fn array_elements(
    array: *mut c_void,
    ty: u64,
) -> Result<pg_leaf::ApArrayValues, SiftError> {
    let info = pg_leaf::type_layout(ty as u32)?;
    pg_leaf::array_values(array, ty, info.len, info.byval as i64, info.align as i64)
}

pub(crate) fn new_node<const N: usize>(
    tag: u64,
    fields: [(u16, u64); N],
) -> Result<*mut c_void, SiftError> {
    const {
        assert!(N <= 4);
    }
    let node = pg_leaf::make_or_copy(tag, ptr::null_mut())?;
    super::client::fd_set_batch(node, fields);
    Ok(node)
}

pub(crate) fn scalar_array(
    left: *mut c_void,
    right: *mut c_void,
    operator: u64,
    function: u64,
    collation: u64,
) -> Result<*mut c_void, SiftError> {
    let args = pg_leaf::list2(left, right)?;
    let expr = new_node(
        18,
        [
            (FD_SCALARARRAYOPEXPR_OPNO, operator),
            (FD_SCALARARRAYOPEXPR_OPFUNCID, function),
            (FD_SCALARARRAYOPEXPR_USEOR, 1),
            (FD_SCALARARRAYOPEXPR_INPUTCOLLID, collation),
        ],
    )?;
    fd_set(expr, FD_SCALARARRAYOPEXPR_ARGS, p2u(args));
    fd_set(expr, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    Ok(expr)
}

pub(crate) fn extern_param(
    id: u64,
    typ: u64,
    typmod: u64,
    coll: u64,
) -> Result<*mut c_void, SiftError> {
    let node = new_node(
        8,
        [
            (FD_PARAM_PARAMKIND, 0),
            (FD_PARAM_PARAMID, id),
            (FD_PARAM_PARAMTYPE, typ),
            (FD_PARAM_PARAMTYPMOD, typmod),
        ],
    )?;
    super::client::fd_set_batch(
        node,
        [
            (FD_PARAM_PARAMCOLLID, coll),
            (FD_PARAM_LOCATION, (-1i64) as u64),
        ],
    );
    Ok(node)
}
