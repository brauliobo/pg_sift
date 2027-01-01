#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, PlanRelOpt, PlanRootOpt, planner_node};
use crate::plan::fields::child;
use crate::plan::host::invoke::caught;

use crate::hooks;
use crate::plan::abi::rewrite::{self, CAggPlan};
use crate::plan::bridge::support;
use crate::plan::host::client::read;
use crate::plan::host::{invoke, pg, snapshot};
use crate::plan::scope::route_cache;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_agg_exec::shared::exec::CSiftAggBudget;
use sift_pg_base::abi::agg_types::CSiftAggSpec;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{ast, externs, pg_try_call};
use sift_pg_base::{guard, host_result};
use sift_pg_sys::pg as pg_type;
unsafe extern "C" {
    static sift_ap_hyb_index_text: sift_pg_agg_exec::abi::spec::HybridIndexTextFn;
    fn sift_ap_pgstat_count_index_scan(rel: *mut c_void, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    fn sift_ap_index_beginscan(
        hp: *mut c_void,
        ix: *mut c_void,
        snap: *mut sift_abi::HostSnap,
        nkeys: c_int,
        out: *mut *mut c_void,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub(super) fn sift_ap_table_beginscan(
        hp: *mut c_void,
        snap: *mut sift_abi::HostSnap,
        nkeys: c_int,
        keys: *mut c_void,
        out: *mut *mut c_void,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    pub(super) fn sift_ap_index_scan_set_instrument(sc: *mut c_void, ps: *mut c_void) -> ();
    fn sift_ap_rel_unique_bound(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut sift_abi::HostRelOptInfo,
        out: *mut bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_btree_strategies(
        opno: u32,
        out: *mut *mut PgList,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_numeric_int8(
        num: *mut c_void,
        failed: *mut bool,
        out: *mut i64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_att_notnull_validated(
        relid: u32,
        att: i16,
        out: *mut bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_pg_catalog_opname(
        opno: u32,
        opfuncid: u32,
        out: *mut *mut c_void,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_budget_check(
        bytes: u64,
        limit_kb: c_int,
        what: *const c_char,
        setting: *const c_char,
        hint: *const c_char,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_ap_stat_add(stat: c_int, n: i64) -> ();
    fn sift_ap_merge_outer_presorted(m: *const c_void) -> u64;
}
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
pub fn pgstat_count_index_scan(rel: Option<PgRef<'_, sift_abi::HostRel>>) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ap_pgstat_count_index_scan(rel.as_ptr().cast())) }?;
    Ok(())
}
pub fn sift_index_beginscan(
    hp: *mut PgNode,
    ix: *mut PgNode,
    snap: *mut sift_abi::HostSnap,
    nkeys: i64,
) -> Result<*mut PgNode, SiftError> {
    let mut out = Default::default();
    unsafe {
        sift_pg_base::host_result!(sift_ap_index_beginscan(hp.cast(), ix.cast(), snap, nkeys as _, &raw mut out))
    }?;
    Ok(out.cast())
}
pub fn sift_rel_unique_bound(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<bool, SiftError> {
    let mut out = Default::default();
    unsafe { host_result!(sift_ap_rel_unique_bound(root.as_ptr(), rel.as_ptr(), &raw mut out)) }?;
    Ok(out)
}
pub fn sift_op_strategies<'pg>(opno: u64) -> Result<PgIntList<'pg>, SiftError> {
    let mut out = Default::default();
    unsafe { host_result!(sift_ap_btree_strategies(opno as _, &raw mut out)) }?;
    Ok(unsafe { PgIntList::from_raw(out.cast()) })
}
pub fn sift_numeric_int8(num: Option<PgRef<'_, sift_pg_sys::pg::NumericData>>) -> Result<(i64, bool), SiftError> {
    let (mut failed, mut out) = (false, Default::default());
    unsafe { host_result!(sift_ap_numeric_int8(num.as_ptr().cast(), &raw mut failed, &raw mut out)) }?;
    Ok((out, failed))
}
pub fn sift_att_notnull_validated(relid: u64, att: i64) -> Result<bool, SiftError> {
    guard::host_out(false, |out, err| unsafe { sift_ap_att_notnull_validated(relid as _, att as _, out, err) })
}
pub fn sift_pg_catalog_opname<'pg>(opno: u64, opfuncid: u64) -> Result<Option<PgRef<'pg, c_char>>, SiftError> {
    guard::host_out(ptr::null_mut::<c_void>(), |out, err| unsafe {
        sift_ap_pg_catalog_opname(opno as _, opfuncid as _, out, err)
    })
    .map(|p| unsafe { PgRef::from_raw(p.cast()) })
}
pub fn sift_budget_check(
    bytes: u64,
    limit_kb: i64,
    what: &core::ffi::CStr,
    setting: &core::ffi::CStr,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ap_budget_check(
            bytes,
            limit_kb as _,
            what.as_ptr(),
            setting.as_ptr(),
            ptr::null()
        ))
    }
}
pub fn sift_stat_add(stat: u64, n: i64) -> Result<(), SiftError> {
    Ok(unsafe { sift_ap_stat_add(stat as _, n) })
}
/* ---- Pure Rust implementations of header-only `static inline` helpers ---- */
pub fn reset_expr_context(ec: *mut PgNode) -> Result<(), SiftError> {
    let ptm = crate::pg::required_node::<pg_type::ExprContext>(&ec)?.ecxt_per_tuple_memory();
    // SAFETY: `ptm` is the live per-tuple memory context of `ec`.
    unsafe { externs::MemoryContextReset(ptm.cast()) };
    Ok(())
}
pub(crate) use pg::custom_rescan as sift_cscan_rescan;
#[inline]
pub fn agg_coll_det(coll: u64) -> Result<bool, SiftError> {
    if matches!(coll as u32, 0 | 950 | 951) {
        return Ok(true);
    }
    Ok(pg::deterministic(coll as u32)? != 0)
}
pub fn agg_refused_at(p: NodeOpt<'_>, why: u64, e: NodeOpt<'_>) -> bool {
    p.is_some_and(|p| rewrite::agg_refused_at(unsafe { &mut *p.as_ptr().cast::<CAggPlan>() }, why as u32, e))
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
pub fn sift_agg_col_input_attno(c: Option<PgRef<'_, sift_pg_agg_abi::core_expr_str::CSiftAggCol>>) -> i64 {
    i64::from(crate::plan::qual::jsonb::col_input_attno(unsafe { &*c.as_ptr().cast() }))
}
pub fn sift_agg_col_same(a: NodeOpt<'_>, b: NodeOpt<'_>) -> bool {
    unsafe { sift_pg_agg_exec::abi::spec::agg_col_same(&*a.as_ptr().cast(), &*b.as_ptr().cast()) }
}
pub fn sift_agg_ext_piped(x: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggExt>>) -> bool {
    rewrite::agg_ext_piped(invoke::live!(x.as_ptr().cast::<sift_pg_agg_abi::agg::CSiftAggExt>()))
}
pub fn sift_agg_spec_free(spec: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggSpec>>) -> Result<(), SiftError> {
    if spec.is_none() {
        return Ok(());
    }
    let s = crate::plan::host::invoke::need(
        crate::plan::host::invoke::live!(spec.as_ptr().cast::<CSiftAggSpec>()),
        "missing CSiftAggSpec",
    )?;
    let ext = s.ext.cast::<PgNode>();
    let route = s.route;
    if !ext.is_null() {
        let _ = pg::free(ext)?;
    }
    if !route.is_null() {
        caught!(route_cache::sift_agg_scope_route_free, route.cast())?;
    }
    let _ = pg::free(spec.as_ptr().cast::<PgNode>())?;
    Ok(())
}
pub fn sift_agg_spec_reads_score(s: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggSpec>>) -> bool {
    let Some(spec) = invoke::live!(s.as_ptr().cast::<CSiftAggSpec>()) else { return false };
    spec.keys.iter().any(|key| key.attno == -1)
        || spec.calls.iter().any(|call| !matches!(call.kind, 0 | 7) && call.arg.attno == -1)
}
pub fn sift_agg_arg_list(expr: NodeOpt<'_>) -> Result<PgListRef<'_, sift_pg_sys::pg::TargetEntry>, SiftError> {
    let node = pg::target_entry(expr.as_ptr(), 1, core::ptr::null_mut(), 0, 0)?;
    let list = pg::list1(node)?;
    // SAFETY: the list contains the target entry allocated for this expression.
    Ok(unsafe { PgListRef::from_raw(list.cast()) })
}
pub fn sift_agg_tlist_add<'pg>(
    list: &mut PgListRef<'pg, pg_type::TargetEntry>,
    expr: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let entry = pg::target_entry(expr.as_ptr(), list.len() as i64 + 1, ptr::null_mut(), 0, 0)?;
    let head = pg::append(list.as_ptr().cast(), entry)?;
    *list = unsafe { PgListRef::from_raw(head.cast()) };
    Ok(())
}
pub fn sift_agg_budget_room(b: NodeOpt<'_>, self_bytes: u64) -> u64 {
    invoke::live!(b.as_ptr().cast::<CSiftAggBudget>()).map_or(u64::MAX, |b| b.room(self_bytes))
}
pub fn sift_agg_budget_update(b: NodeOpt<'_>, comp: c_int, tracked: &mut u64, new_bytes: u64) {
    let b = b.as_ptr();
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
pub fn sift_agg_join_keeps_side(jt: u64, outer: bool) -> bool {
    if outer {
        matches!(jt, 1 | 2 | 5)
    } else {
        jt == 3 || jt == 2 || jt == sift_pg_sys::pg_layout().join_right_anti as u64
    }
}
pub fn sift_agg_join_hash_outer_first(h: Option<PgRef<'_, pg_type::HashPath>>) -> bool {
    let Some(path) = invoke::live!(h.as_ptr().cast::<pg_type::HashPath>()) else { return false };
    let join = &path.jpath;
    let jt = u64::from(join.jointype.0);
    if sift_agg_join_keeps_side(jt, false) || join.path.parallel_aware {
        return false;
    }
    if sift_agg_join_keeps_side(jt, true) {
        return true;
    }
    f64::from_bits(read::path_startup(planner_node(&join.outerjoinpath.cast())))
        < f64::from_bits(read::path_total(planner_node(&join.innerjoinpath.cast())))
}
pub fn sift_agg_join_merge_sorts_outer(m: Option<PgRef<'_, pg_type::MergePath>>) -> Result<bool, SiftError> {
    if child!(crate::pg::opt_abi(m), MergePath, outersortkeys).is_none() {
        return Ok(false);
    }
    Ok(unsafe { sift_ap_merge_outer_presorted(m.as_ptr().cast()) } == 0)
}
pub fn sift_agg_join_rels_of<'pg>(p: Option<PgRef<'_, pg_type::Path>>) -> Option<PgRef<'pg, sift_abi::PgBitmapset>> {
    unsafe {
        PgRef::from_raw(
            ({
                let par = read::path_parent(planner_node(&p.as_ptr().cast::<PgNode>()));
                let rk = planner_node::<pg_type::RelOptInfo>(&par.cast()).map_or(0, |v| v.reloptkind().0 as u64);
                let top = child!(&par.cast(), RelOptInfo, top_parent_relids).as_ptr();
                let rids = child!(&par.cast(), RelOptInfo, relids).as_ptr();
                let src = if matches!(rk, 2 | 3 | 5) { top } else { rids };
                src
            })
            .cast(),
        )
    }
}
pub(crate) fn stored_relation(kind: u64, relkind: u64) -> bool {
    kind == 0 && matches!(relkind as u8, b'r' | b'm')
}
pub(crate) fn sift_agg_rte_stored(entry: crate::plan::host::join::complex::tail::Entry<'_>) -> bool {
    entry.is_some_and(|r| stored_relation(u64::from(r.rtekind().0), r.relkind() as u64))
}
pub fn sift_base_type(typid: u64) -> Result<u64, SiftError> {
    if typid < 10_000 { Ok(typid) } else { pg::type_base(typid as u32) }
}
#[repr(C)]
struct SiftBytesRaw {
    cx: *mut PgNode,
    buf: *mut u8,
    len: u32,
    cap: u32,
}
pub fn sift_bytes_put(b: NodeOpt<'_>, p: NodeOpt<'_>, n: u32) -> Result<(), SiftError> {
    let br = unsafe { &mut *b.as_ptr().cast::<SiftBytesRaw>() };
    if n > 0 {
        let need = u64::from(br.len) + u64::from(n);
        if need > u64::from(br.cap) {
            const MAX_ALLOC: u64 = 0x3FFF_FFFF;
            if need > MAX_ALLOC {
                pg::report_error(0x2015_0000, c"a key is over 1 GB".as_ptr() as *mut PgNode)?;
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
            sift_pg_base::guard::copy_opt(p.as_ptr().cast::<u8>(), br.buf.add(br.len as usize), n as usize);
        }
    }
    br.len += n;
    Ok(())
}
pub fn sift_card_col<'pg>(
    s: Option<PgRef<'_, sift_pg_agg_exec::abi::win_topn::CSiftCardStatsView>>,
    col: u64,
) -> Result<Option<PgRef<'pg, sift_pg_agg_exec::abi::win_topn::CSiftColCardStats>>, SiftError> {
    if s.is_none() {
        return Ok(None);
    }
    let view = crate::plan::host::invoke::need(
        crate::plan::host::invoke::live!(s.as_ptr().cast::<sift_pg_agg_exec::abi::win_topn::CSiftCardStatsView>()),
        "missing CSiftCardStatsView",
    )?;
    let (ncols, cols) = (u64::from(view.ncols), view.cols);
    if col >= ncols {
        return Ok(None);
    }
    crate::plan::host::pg::ensure_col(s.as_ptr().cast::<PgNode>(), col as u32)?;
    Ok(unsafe { PgRef::from_raw((cols.wrapping_add(col as usize)).cast()) })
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
pub fn sift_plan_disabled(plan: Option<PgRef<'_, pg_type::Plan>>) -> (i64, f64) {
    let Some(plan) = plan else {
        return (0, 0.0);
    };
    let (dis, cost) = support::sift_plan_disabled_rs(plan);
    (i64::from(dis), cost)
}
pub fn sift_rank_verify_doc(
    vis: *mut PgNode,
    slot: *mut PgNode,
    tid: *mut PgNode,
    want_doc: bool,
    doc_out: *mut *mut PgNode,
    read_doc: *mut PgNode,
    arg: *mut PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        if !want_doc {
            if !doc_out.is_null() {
                *doc_out = ptr::null_mut();
            }
            return Ok(true);
        }
        if pg_try_call(|| u64::from(hooks::sift_vis_fetch(vis.cast(), tid.cast(), slot.cast())))? == 0 {
            return Ok(false);
        }
        let _ = read_doc;
        let read = sift_ap_hyb_index_text;
        let d = invoke::caught!(read, arg.cast())?;
        *doc_out = d.cast();
        Ok(!d.is_null())
    }
}
pub fn sift_star_dense_shape(sh: NodeOpt<'_>) -> bool {
    let Some(sh) = invoke::live!(sh.as_ptr().cast::<CSiftStarShape>()) else { return false };
    !sh.sparse
        && !matches!(sh.mode, 5..=12)
        && sh.nkeys == 1
        && sh.kcls[0] == 0
        && sh.null_safe == 0
        && sh.date_to_ts_mask == 0
        && sh.dim_date_to_ts_mask == 0
}
pub fn sift_star_dim_peak_extra(d: NodeOpt<'_>) -> u64 {
    let Some(d) = invoke::live!(d.as_ptr().cast::<CSiftStarDim>()) else { return 0 };
    d.peak_bytes.saturating_sub(d.bytes)
}
pub fn sift_strip_relabel_const(n: NodeOpt<'_>) -> NodeOpt<'_> {
    unsafe { PgRef::from_raw(ast::strip_relabel(n.as_ptr().cast()).cast()) }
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
pub(crate) use pg::duplicate as copy_string;
pub(crate) fn new_node<'pg, const N: usize>(tag: u64, fields: [(u16, u64); N]) -> Result<NodeOpt<'pg>, SiftError> {
    const {
        assert!(N <= 4);
    }
    let node = pg::make_or_copy(tag, ptr::null_mut())?;
    super::client::fd_set_batch(node, fields);
    Ok(unsafe { PgRef::from_raw(node.cast()) })
}
pub(crate) fn scalar_array<'pg>(
    left: Option<PgRef<'_, pg_type::Expr>>,
    right: Option<PgRef<'_, pg_type::Expr>>,
    operator: u64,
    function: u64,
    collation: u64,
) -> Result<Option<PgRef<'pg, pg_type::ScalarArrayOpExpr>>, SiftError> {
    let args = pg::list2(left.as_ptr().cast::<PgNode>(), right.as_ptr().cast::<PgNode>())?;
    let expr = pg::make_node::<pg_type::ScalarArrayOpExpr>(18)?;
    crate::plan::fields::write_fields!(
        expr,
        opno = operator as _,
        opfuncid = function as _,
        useOr = true,
        inputcollid = collation as _,
        args = args.cast(),
        location = -1
    );
    Ok(Some(expr))
}
pub(crate) fn extern_param<'pg>(id: u64, typ: u64, typmod: u64, coll: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let node = pg::make_node::<pg_type::Param>(8)?;
    crate::plan::fields::write_fields!(
        node,
        paramkind = pg_type::ParamKind(0),
        paramid = id as _,
        paramtype = typ as _,
        paramtypmod = typmod as _,
        paramcollid = coll as _,
        location = -1
    );
    Ok(crate::pg::opt_abi(Some(node)))
}
pub fn sift_collate_is_c(oid: u64) -> Result<bool, SiftError> {
    pg::collate_is_c(oid as u32)
}
pub fn sift_ctype_is_c(oid: u64) -> Result<bool, SiftError> {
    pg::ctype_is_c(oid as u32)
}
pub fn sift_relid_is_sift_table(oid: u64) -> Result<bool, SiftError> {
    pg::relid_is_sift_table(oid as u32)
}
pub fn sift_agg_kind_distinct(kind: u64) -> bool {
    matches!(kind, 6 | 18 | 19)
}
pub fn sift_agg_vatt_is_json(attno: i64) -> bool {
    attno >= (3 << 13)
}
pub fn sift_agg_par_two_stage_cap(workers: u32) -> u32 {
    65536u32.min(262_144u32 / workers)
}
pub fn sift_int_pair(a: u64, b: u64) -> bool {
    matches!(a, 21 | 23 | 20) && matches!(b, 21 | 23 | 20)
}
pub fn is_parallel_worker() -> Result<bool, SiftError> {
    Ok(unsafe { sift_pg_base::pg::externs::sift_pg_is_parallel_worker() })
}
