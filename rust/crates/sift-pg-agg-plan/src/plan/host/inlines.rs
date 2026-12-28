#![cfg(feature = "host-pg")]
use crate::hooks;
use crate::plan::bridge::support;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{
    fd_addr, fd_batch, fd_get, fd_set, list_length, node_tags, read, struct_size,
};
use crate::plan::host::fields::*;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg;
use crate::plan::host::snapshot;
use crate::plan::s1::exports;
use crate::plan::scope::route_cache;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::host_result;
macro_rules! pack {
    ($args:ident, $($field:ident $([$offset:literal])? = $values:expr),+ $(,)?) => {{
        $($crate::plan::host::inlines::pack!(@one $args, $field $([$offset])?, $values);)+
    }};
    (@one $args:ident, p, $values:expr) => { $args.set_p_slice(0, &($values).map(|p| p.cast())); };
    (@one $args:ident, p[$offset:literal], $values:expr) => { $args.set_p_slice($offset, &($values).map(|p| p.cast())); };
    (@one $args:ident, ptrs, $values:expr) => {{
        let values = ($values).map(|p| p.cast());
        $args.ptrs[..values.len()].copy_from_slice(&values);
    }};
    (@one $args:ident, ptrs[$offset:literal], $values:expr) => {{
        let values = ($values).map(|p| p.cast());
        $args.ptrs[$offset..][..values.len()].copy_from_slice(&values);
    }};
    (@one $args:ident, u, $values:expr) => { $args.set_u_slice(0, &$values); };
    (@one $args:ident, u[$offset:literal], $values:expr) => { $args.set_u_slice($offset, &$values); };
    (@one $args:ident, i, $values:expr) => { $args.set_i_slice(0, &$values); };
    (@one $args:ident, i[$offset:literal], $values:expr) => { $args.set_i_slice($offset, &$values); };
    (@one $args:ident, d, $values:expr) => { $args.set_d_slice(0, &$values); };
    (@one $args:ident, d[$offset:literal], $values:expr) => { $args.set_d_slice($offset, &$values); };
    (@one $args:ident, $field:ident $([$offset:literal])?, $values:expr) => {{
        let values = $values;
        $args.$field $([$offset..])?[..values.len()].copy_from_slice(&values);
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
fn u2p(v: u64) -> *mut sift_abi::PgNode {
    v as usize as *mut sift_abi::PgNode
}
use sift_pg_agg_abi::externs::{MemoryContextReset, get_collation_isdeterministic, getBaseType};
pub fn pgstat_count_index_scan(rel: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_pgstat_count_index_scan(
            rel: *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    unsafe { host_result!(sift_ap_pgstat_count_index_scan(rel.cast())) }?;
    Ok(())
}
pub fn sift_index_beginscan(
    hp: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    snap: *mut sift_abi::HostSnap,
    nkeys: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
    unsafe {
        sift_pg_base::host_result!(sift_ap_index_beginscan(
            hp.cast(),
            ix.cast(),
            snap,
            nkeys as _,
            &raw mut out
        ))
    }?;
    Ok(out.cast())
}
pub fn sift_table_beginscan(
    hp: *mut sift_abi::PgNode,
    snap: *mut sift_abi::HostSnap,
    nkeys: i64,
    keys: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
    unsafe {
        sift_pg_base::host_result!(sift_ap_table_beginscan(
            hp.cast(),
            snap,
            nkeys as _,
            keys.cast(),
            &raw mut out
        ))
    }?;
    Ok(out.cast())
}
pub fn sift_index_scan_set_instrument(
    sc: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_index_scan_set_instrument(sc: *mut c_void, ps: *mut c_void) -> ();
    }
    Ok(unsafe { sift_ap_index_scan_set_instrument(sc.cast(), ps.cast()) })
}
pub fn sift_tupdesc_finalize(td: *mut sift_abi::PgTupleDesc) -> Result<(), SiftError> {
    unsafe extern "C" {
        fn sift_ap_tupdesc_finalize(
            td: *mut sift_abi::PgTupleDesc,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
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
    unsafe { host_result!(sift_ap_rel_unique_bound(root, rel, &raw mut out)) }?;
    Ok(out)
}
pub fn sift_collate_is_c(oid: u64) -> Result<bool, SiftError> {
    pg::collate_is_c(oid as u32)
}
pub fn sift_ctype_is_c(oid: u64) -> Result<bool, SiftError> {
    pg::ctype_is_c(oid as u32)
}
pub fn sift_op_strategies(opno: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe extern "C" {
        fn sift_ap_btree_strategies(
            opno: u32,
            out: *mut *mut PgList,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut out = Default::default();
    unsafe { host_result!(sift_ap_btree_strategies(opno as _, &raw mut out)) }?;
    Ok(out.cast())
}
pub fn sift_numeric_int8(num: *mut sift_abi::PgNode) -> Result<(i64, bool), SiftError> {
    unsafe extern "C" {
        fn sift_ap_numeric_int8(
            num: *mut c_void,
            failed: *mut bool,
            out: *mut i64,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let (mut failed, mut out) = (false, Default::default());
    unsafe {
        host_result!(sift_ap_numeric_int8(
            num.cast(),
            &raw mut failed,
            &raw mut out
        ))
    }?;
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
    guard::host_out(false, |out, err| unsafe {
        sift_ap_att_notnull_validated(relid as _, att as _, out, err)
    })
}
pub fn sift_pg_catalog_opname(
    opno: u64,
    opfuncid: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe extern "C" {
        fn sift_ap_pg_catalog_opname(
            opno: u32,
            opfuncid: u32,
            out: *mut *mut c_void,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    guard::host_out(ptr::null_mut::<c_void>(), |out, err| unsafe {
        sift_ap_pg_catalog_opname(opno as _, opfuncid as _, out, err)
    })
    .map(|p| p.cast())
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
    Ok(unsafe { sift_ap_stat_add(stat as _, n) })
}
pub fn sift_relid_is_sift_table(oid: u64) -> Result<bool, SiftError> {
    pg::relid_is_sift_table(oid as u32)
}
pub fn is_parallel_worker() -> Result<bool, SiftError> {
    Ok(unsafe { sift_pg_base::pg::externs::sift_pg_is_parallel_worker() })
}
pub fn sift_merge_outer_presorted(m: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    unsafe extern "C" {
        fn sift_ap_merge_outer_presorted(m: *const c_void) -> u64;
    }
    Ok(unsafe { sift_ap_merge_outer_presorted(m.cast()) })
}
/* ---- Pure Rust implementations of header-only `static inline` helpers ---- */
pub fn reset_expr_context(ec: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let ptm = fd_ptr(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
    invoke::void_ptr(MemoryContextReset as *mut sift_abi::PgNode, ptm)?;
    Ok(())
}
pub(crate) use pg::custom_rescan as sift_cscan_rescan;
#[inline]
pub fn agg_coll_det(coll: u64) -> Result<bool, SiftError> {
    if matches!(coll as u32, 0 | 950 | 951) {
        return Ok(true);
    }
    Ok(invoke::bool_u32(get_collation_isdeterministic as *mut sift_abi::PgNode, coll)? != 0)
}
pub fn agg_refused_at(p: *mut sift_abi::PgNode, why: u64, e: *mut sift_abi::PgNode) -> bool {
    if fd_get(p, FD_AGGPLAN_WHY) == 0 {
        fd_set(p, FD_AGGPLAN_WHY, why);
        fd_set_ptr(p, FD_AGGPLAN_WHY_AT, e);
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
pub fn sift_agg_col_input_attno(c: *const sift_abi::PgNode) -> i64 {
    let attno = fd_get(c, FD_SIFTAGGCOL_ATTNO);
    let typid = fd_get(c, FD_SIFTAGGCOL_TYPID);
    let jleaf = fd_get(c, FD_SIFTAGGCOL_JLEAF);
    let jmember = fd_get(c, FD_SIFTAGGCOL_JMEMBER);
    let jtype = fd_get(c, FD_SIFTAGGCOL_JTYPE);
    let jcast = fd_get(c, FD_SIFTAGGCOL_JSONB_CAST);
    let jint = fd_get(c, FD_SIFTAGGCOL_JINT);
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
pub fn sift_agg_col_same(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> bool {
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
pub fn sift_agg_ext_piped(x: *const sift_abi::PgNode) -> bool {
    if x.is_null() {
        return false;
    }
    let nd = fd_get(x, FD_SIFTAGGEXT_NDIMS);
    let slo = fd_get(x, FD_SIFTAGGEXT_SERIES_LO);
    (nd as i64) > 0 || (slo as i64) > 0
}
pub fn sift_agg_spec_free(spec: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    if spec.is_null() {
        return Ok(());
    }
    let ext = fd_ptr(spec, FD_SIFTAGGSPEC_EXT);
    let route = fd_ptr(spec, FD_SIFTAGGSPEC_ROUTE);
    if !ext.is_null() {
        let _ = pg::free(ext)?;
    }
    if !route.is_null() {
        invoke::void_ptr(
            route_cache::sift_agg_scope_route_free as *mut sift_abi::PgNode,
            route,
        )?;
    }
    let _ = pg::free(spec)?;
    Ok(())
}
pub fn sift_agg_spec_reads_score(s: *const sift_abi::PgNode) -> bool {
    let nk = fd_get(s, FD_SIFTAGGSPEC_NKEYS);
    let na = fd_get(s, FD_SIFTAGGSPEC_NAGGS);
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
        let kd = fd_get(ag, FD_SIFTAGGCALL_KIND);
        let att = fd_get(ag, FD_SIFTAGGCALL_ARG_ATTNO);
        if kd != 0 && kd != 7 && (att as i64) == -1 {
            return true;
        }
    }
    false
}
pub fn sift_agg_arg_list(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = pg::target_entry(expr, 1, core::ptr::null_mut(), 0, 0)?;
    Ok(pg::list1(node)?)
}
pub fn sift_agg_tlist_add(
    tlist_pp: &mut *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
    name: *mut sift_abi::PgNode,
    resjunk: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cur = *tlist_pp;
    let len = list_length(cur.cast()) as i64;
    let node = pg::target_entry(expr, len + 1, name, 0, i64::from(resjunk))?;
    let nl = pg::append(cur, node)?;
    *tlist_pp = nl;
    Ok(node)
}
pub fn sift_agg_budget_room(b: *const sift_abi::PgNode, self_bytes: u64) -> u64 {
    if b.is_null() {
        return u64::MAX;
    }
    let total = fd_get(b, FD_SIFTAGGBUDGET_TOTAL);
    let reserved = fd_get(b, FD_SIFTAGGBUDGET_RESERVED);
    if total == u64::MAX {
        return u64::MAX;
    }
    let other = reserved.saturating_sub(self_bytes);
    total.saturating_sub(other)
}
pub fn sift_agg_budget_update(
    b: *mut sift_abi::PgNode,
    comp: c_int,
    tracked: *mut u64,
    new_bytes: u64,
) {
    unsafe {
        let old = *tracked;
        *tracked = new_bytes;
        if b.is_null() || new_bytes == old {
            return;
        }
        if new_bytes > old {
            hooks::sift_agg_budget_reserve_force(b, comp, new_bytes - old);
        } else {
            hooks::sift_agg_budget_release(b, comp, old - new_bytes);
        }
    }
}
pub fn sift_work_budget() -> u64 {
    let settings = snapshot::planner_settings();
    (settings.work_mem.max(1) as u64) * 1024
}
pub fn sift_hash_budget() -> Result<u64, SiftError> {
    Ok(unsafe { hooks::sift_r3_dist_hash_budget() })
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
pub fn sift_agg_join_hash_outer_first(h: *const sift_abi::PgNode) -> bool {
    let jt = fd_get(h, FD_HASHPATH_JPATH_JOINTYPE);
    let par = fd_get(h, FD_HASHPATH_JPATH_PATH_PARALLEL_AWARE);
    let op = fd_ptr(h, FD_HASHPATH_JPATH_OUTERJOINPATH);
    let ip = fd_ptr(h, FD_HASHPATH_JPATH_INNERJOINPATH);
    if sift_agg_join_keeps_side(jt, false) || par != 0 {
        return false;
    }
    if sift_agg_join_keeps_side(jt, true) {
        return true;
    }
    f64::from_bits(read::path_startup(op)) < f64::from_bits(read::path_total(ip))
}
pub fn sift_agg_join_merge_sorts_outer(m: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if fd_get(m, FD_MERGEPATH_OUTERSORTKEYS) == 0 {
        return Ok(false);
    }
    Ok(sift_merge_outer_presorted(m)? == 0)
}
pub fn sift_agg_join_rels_of(p: *const sift_abi::PgNode) -> *mut sift_abi::PgNode {
    let par = read::path_parent(p.cast_mut());
    let rk = fd_get(par.cast_const().cast(), FD_RELOPTINFO_RELOPTKIND);
    let top = fd_ptr(par.cast_const().cast(), FD_RELOPTINFO_ROOT_PARENT_RELIDS);
    let rids = fd_ptr(par.cast_const().cast(), FD_RELOPTINFO_RELIDS);
    let src = if matches!(rk, 2 | 3 | 5) { top } else { rids };
    src
}
pub fn sift_agg_rte_stored(rte: *const sift_abi::PgNode) -> bool {
    let rk = fd_get(rte, FD_RANGETBLENTRY_RTEKIND);
    let rkd = fd_get(rte, FD_RANGETBLENTRY_RELKIND);
    rk == 0 && (rkd as u8 == b'r' || rkd as u8 == b'm')
}
pub fn sift_base_type(typid: u64) -> Result<u64, SiftError> {
    if typid < 10_000 {
        Ok(typid)
    } else {
        invoke::u32_u32(getBaseType as *mut sift_abi::PgNode, typid)
    }
}
#[repr(C)]
struct SiftBytesRaw {
    cx: *mut c_void,
    buf: *mut u8,
    len: u32,
    cap: u32,
}
pub fn sift_bytes_put(
    b: *mut sift_abi::PgNode,
    p: *const sift_abi::PgNode,
    n: u32,
) -> Result<(), SiftError> {
    let br = unsafe { &mut *b.cast::<SiftBytesRaw>() };
    if n > 0 {
        let need = u64::from(br.len) + u64::from(n);
        if need > u64::from(br.cap) {
            const MAX_ALLOC: u64 = 0x3FFF_FFFF;
            if need > MAX_ALLOC {
                pg::report_error(
                    0x2015_0000,
                    c"a key is over 1 GB".as_ptr().cast_mut().cast(),
                )?;
            }
            let ncap = (u64::from(br.cap) * 2).max(need).max(64).min(MAX_ALLOC) as u32;
            br.cap = ncap;
            br.buf = if br.buf.is_null() {
                pg::context_alloc(br.cx.cast(), u64::from(ncap))?.cast()
            } else {
                pg::resize(br.buf.cast(), u64::from(ncap))?.cast()
            };
        }
        unsafe {
            ptr::copy_nonoverlapping(p.cast::<u8>(), br.buf.add(br.len as usize), n as usize);
        }
    }
    br.len += n;
    Ok(())
}
pub fn sift_card_col(
    s: *const sift_abi::PgNode,
    col: u64,
) -> Result<*const sift_abi::PgNode, SiftError> {
    if s.is_null() {
        return Ok(ptr::null());
    }
    let ncols = fd_get(s, FD_SIFTCARDSTATSVIEW_NCOLS);
    let cols = fd_get(s, FD_SIFTCARDSTATSVIEW_COLS);
    let ens = fd_ptr(s, FD_SIFTCARDSTATSVIEW_ENSURE_COL);
    if col >= ncols {
        return Ok(ptr::null());
    }
    if !ens.is_null() {
        invoke::void_ptr_u32(ens, s.cast_mut(), col)?;
    }
    Ok(u2p(cols + col * struct_size(SZ_SIFTCOLCARDSTATS)))
}
pub fn sift_hyb_acl_push_max(nquals: i64, width: i64) -> i64 {
    let denom = 4u64 * (nquals.max(1) as u64) * (64 + width.max(4) as u64);
    let settings = snapshot::planner_settings();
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
pub fn sift_plan_disabled(plan: *const sift_abi::PgNode) -> (i64, f64) {
    let (dis, cost) = support::sift_plan_disabled_rs(plan);
    (i64::from(dis), cost)
}
pub fn sift_rank_verify_doc(
    vis: *mut sift_abi::PgNode,
    slot: *mut sift_abi::PgNode,
    tid: *mut sift_abi::PgNode,
    want_doc: bool,
    doc_out: *mut *mut sift_abi::PgNode,
    read_doc: *mut sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        if !want_doc {
            if !doc_out.is_null() {
                *doc_out = ptr::null_mut();
            }
            return Ok(true);
        }
        if invoke::bool_ptr_ptr_ptr(
            hooks::sift_vis_fetch as *mut sift_abi::PgNode,
            vis,
            tid,
            slot,
        )? == 0
        {
            return Ok(false);
        }
        let d = invoke::ptr_ptr(read_doc, arg)?;
        *doc_out = d;
        Ok(!d.is_null())
    }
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
                pg::alloc(bytes)?.cast()
            } else {
                pg::resize(p.data.cast(), bytes)?.cast()
            };
        }
        unsafe { *p.data.add(p.len as usize) = r as u32 };
        p.len += 1;
        sp.len += 1;
    }
    Ok(sp)
}
pub fn sift_scope_pack_sjs(
    list: *const PgList,
    pool: *mut sift_abi::PgNode,
    nsjs_out: &mut c_int,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let n = list_length(list) as i64;
    let sjs = if n > 0 {
        pg::alloc((n as u64) * struct_size(SZ_SIFTRSSPECIALJOIN))?.cast::<SiftRsSpecialJoin>()
    } else {
        ptr::null_mut()
    };
    let pp = pool.cast::<SiftScopeRtiPool>();
    for i in 0..n {
        let sj = list_node(list, i).cast();
        let jt = fd_get(sj, FD_SPECIALJOININFO_JOINTYPE);
        let oj = fd_get(sj, FD_SPECIALJOININFO_OJRELID);
        let mlh = fd_ptr(sj, FD_SPECIALJOININFO_MIN_LEFTHAND);
        let slh = fd_ptr(sj, FD_SPECIALJOININFO_SYN_LEFTHAND);
        let mrh = fd_ptr(sj, FD_SPECIALJOININFO_MIN_RIGHTHAND);
        let srh = fd_ptr(sj, FD_SPECIALJOININFO_SYN_RIGHTHAND);
        let entry = SiftRsSpecialJoin {
            jointype: jt as i32,
            ojrelid: oj as u32,
            min_lh: rti_pool_add(pp, mlh.cast())?,
            syn_lh: rti_pool_add(pp, slh.cast())?,
            min_rh: rti_pool_add(pp, mrh.cast())?,
            syn_rh: rti_pool_add(pp, srh.cast())?,
        };
        unsafe { *sjs.add(i as usize) = entry };
    }
    *nsjs_out = n as i32;
    Ok(sjs.cast())
}
pub fn sift_star_dense_shape(sh: *const sift_abi::PgNode) -> bool {
    let sp = fd_get(sh, FD_SIFTSTARSHAPE_SPARSE);
    let md = fd_get(sh, FD_SIFTSTARSHAPE_MODE);
    let nk = fd_get(sh, FD_SIFTSTARSHAPE_NKEYS);
    let ns = fd_get(sh, FD_SIFTSTARSHAPE_NULL_SAFE);
    let d1 = fd_get(sh, FD_SIFTSTARSHAPE_DATE_TO_TS_MASK);
    let d2 = fd_get(sh, FD_SIFTSTARSHAPE_DIM_DATE_TO_TS_MASK);
    let period = matches!(md, 5 | 8 | 9 | 10 | 12);
    let preserves = matches!(md, 6 | 7 | 10 | 11);
    let kcls0 = unsafe { *fd_addr(sh.cast_mut(), FD_SIFTSTARSHAPE_KCLS).cast::<u32>() };
    sp == 0 && !period && !preserves && nk == 1 && kcls0 == 0 && ns == 0 && d1 == 0 && d2 == 0
}
pub fn sift_star_dim_peak_extra(d: *const sift_abi::PgNode) -> u64 {
    let b = fd_get(d, FD_SIFTSTARDIM_BYTES);
    let pb = fd_get(d, FD_SIFTSTARDIM_PEAK_BYTES);
    pb.saturating_sub(b)
}
pub fn sift_strip_relabel_const(mut n: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    while !n.is_null() && node_tags(n, false).0 == 16 {
        n = field_pointer(n, FD_RELABELTYPE_ARG);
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
pub fn sift_vn_rewrite_aggs(e: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_bool(
        exports::sift_vn_rewrite_aggs_opts as *mut sift_abi::PgNode,
        e,
        1,
    )?)
}
pub fn sift_vn_rewrite_tlist(
    tl: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_bool(
        exports::sift_vn_rewrite_tlist_opts as *mut sift_abi::PgNode,
        tl,
        1,
    )?)
}
pub(crate) fn scalar_op(
    op: fn(&mut operations::ApJoinExec) -> Result<(), SiftError>,
    values: &[u64],
) -> Result<operations::ApJoinExec, SiftError> {
    let mut args = operations::ApJoinExec::default().with_u(values);
    op(&mut args)?;
    Ok(args)
}
pub(crate) fn pointer_op<const N: usize>(
    op: fn(&mut operations::ApJoinExec) -> Result<(), SiftError>,
    sub: u64,
    pointers: &[*mut sift_abi::PgNode; N],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pointer_call(op, sub, pointers, &[])
}
pub(crate) fn pointer_call<const N: usize>(
    op: fn(&mut operations::ApJoinExec) -> Result<(), SiftError>,
    sub: u64,
    pointers: &[*mut sift_abi::PgNode; N],
    costs: &[f64],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut args = operations::ApJoinExec::default()
        .with_u(&[sub])
        .with_d(costs);
    args.set_p_slice(0, pointers);
    op(&mut args)?;
    Ok(args.join.cast())
}
pub(crate) fn set_pointers<const N: usize>(
    node: *mut sift_abi::PgNode,
    fields: [(u16, *mut sift_abi::PgNode); N],
) {
    const {
        assert!(N <= 4);
    }
    super::client::fd_set_batch(node, fields.map(|(id, ptr)| (id, (ptr) as usize as u64)));
}
pub(crate) use pg::duplicate as copy_string;
pub(crate) fn array_elements(
    array: *mut sift_abi::PgNode,
    ty: u64,
) -> Result<pg::ApArrayValues, SiftError> {
    let info = pg::type_layout(ty as u32)?;
    pg::array_values(array, ty, info.len, info.byval as i64, info.align as i64)
}
pub(crate) fn new_node<const N: usize>(
    tag: u64,
    fields: [(u16, u64); N],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    const {
        assert!(N <= 4);
    }
    let node = pg::make_or_copy(tag, ptr::null_mut())?;
    super::client::fd_set_batch(node, fields);
    Ok(node)
}
pub(crate) fn scalar_array(
    left: *mut sift_abi::PgNode,
    right: *mut sift_abi::PgNode,
    operator: u64,
    function: u64,
    collation: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let args = pg::list2(left, right)?;
    let expr = new_node(
        18,
        [
            (FD_SCALARARRAYOPEXPR_OPNO, operator),
            (FD_SCALARARRAYOPEXPR_OPFUNCID, function),
            (FD_SCALARARRAYOPEXPR_USEOR, 1),
            (FD_SCALARARRAYOPEXPR_INPUTCOLLID, collation),
        ],
    )?;
    fd_set_ptr(expr, FD_SCALARARRAYOPEXPR_ARGS, args);
    fd_set(expr, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    Ok(expr)
}
pub(crate) fn extern_param(
    id: u64,
    typ: u64,
    typmod: u64,
    coll: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = new_node(
        8,
        [
            (FD_PARAM_PARAMKIND, 0),
            (FD_PARAM_PARAMID, id),
            (FD_PARAM_PARAMTYPE, typ),
            (FD_PARAM_PARAMTYPMOD, typmod),
        ],
    )?;
    super::client::fd_set(node, FD_PARAM_PARAMCOLLID, coll);
    super::client::fd_set(node, FD_PARAM_LOCATION, (-1i64) as u64);
    Ok(node)
}
