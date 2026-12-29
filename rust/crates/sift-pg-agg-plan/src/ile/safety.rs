use super::bounds::{int_const_in_impl, iso_date_cast_bounds_impl};
use super::native;
use crate::abi::consts::RTE_RELATION;
use crate::hooks::pg_fields;
use crate::hooks::{
    agg_fn_raises, sift_rs_agg_float8_widened_fn, sift_rs_agg_winfunc_always_safe,
    sift_rs_rls_memo_evict, sift_rs_rls_memo_get, sift_rs_rls_memo_put,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_FUNCEXPR, TAG_RANGETBLREF, TAG_VAR, expr_type, list_append, list_len, list_nth, node_tag,
    u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::host::client;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{DATEOID, FIRST_NORMAL_OID, TEXTOID, VARHDRSZ};
use sift_agg_vexpr::agg_root::agg_json_value_type_safe as json_value_type_safe;
use sift_col_am::agg_heavy::tree::query_has_rls;
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
const FRAMEOPTION_RANGE: u32 = 0x0000_0002;
const TYPTYPE_BASE: u64 = b'b' as u64;
const TYPTYPE_RANGE: u64 = b'r' as u64;
use crate::abi::consts::RLS_ENABLED;
const RLS_NONE: u64 = 0;
use crate::plan::consts::{
    F_AVG_FLOAT4, F_AVG_FLOAT8, F_SUM_FLOAT8_OID as F_SUM_FLOAT8, F_SUM_NUMERIC,
};
const F_AVG_NUMERIC: u32 = 2103;
const F_JSON_AGG: u32 = 3175;
const F_JSON_AGG_STRICT: u32 = 6276;
/* ---- 1. sort_raises ---- */
pub fn window_frame_raises_impl(
    fo: i32,
    s: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let is_range = ((fo as u32) & FRAMEOPTION_RANGE) != 0;
    if !s.is_null() && (is_range || !int_const_in_impl(s.cast_mut(), 0, i64::MAX, false)?) {
        return Ok(true);
    }
    if !e.is_null() && (is_range || !int_const_in_impl(e.cast_mut(), 0, i64::MAX, false)?) {
        return Ok(true);
    }
    Ok(false)
}
pub unsafe extern "C" fn agg_window_frame_raises(
    fo: c_int,
    s: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(true, { window_frame_raises_impl(fo, s, e) })
}
fn builtin_scalar(typid: u32) -> Result<bool, SiftError> {
    let mut t = native_ast::base_type(u32::from(typid))? as u32;
    if t < FIRST_NORMAL_OID && leaf::type_kind(t)? == TYPTYPE_RANGE {
        t = leaf::range_subtype(t)? as u32;
    }
    Ok(t < FIRST_NORMAL_OID
        && leaf::type_kind(t)? == TYPTYPE_BASE
        && (native_ast::type_flags(u32::from(t))? & 1) == 0)
}
fn cmp_raises(t: u32, sgc: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let w = fields::sort_group((sgc.cast_mut()).cast());
    Ok(!builtin_scalar(t)?
        || (w[0] as u32) >= FIRST_NORMAL_OID
        || (w[1] as u32) >= FIRST_NORMAL_OID)
}
pub fn cast_raises_impl(c: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let w = native::coercion_raw(c as *mut _)?;
    let res_t = w[1] as u32;
    if res_t == DATEOID && iso_date_cast_bounds_impl(c)?.is_some() {
        return Ok(false);
    }
    Ok(res_t != TEXTOID || !builtin_scalar(expr_type(u64_ptr(w[0]))?)?)
}
pub fn sort_raises_impl(clauses: *mut PgList, tlist: *mut PgList) -> Result<bool, SiftError> {
    for sgc in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((clauses).cast()) }
    {
        let ex = u64_ptr::<sift_abi::PgNode>(native_ast::sort_expr(sgc.cast(), tlist.cast())?);
        if cmp_raises(expr_type(ex.cast_const().cast())?, sgc)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn agg_sort_raises(clauses: *mut PgList, tlist: *mut PgList) -> bool {
    ile_pg_entry!(true, { sort_raises_impl(clauses, tlist) })
}
fn set_op_sorts_raise(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() || node_tag(n) == TAG_RANGETBLREF {
        return Ok(false);
    }
    let w = fields::set_columns((n.cast_mut()).cast());
    let ct = u64_ptr::<c_void>(w[0]);
    let gc = u64_ptr::<c_void>(w[1]);
    let nitems = list_len(ct.cast_const().cast()).min(list_len(gc.cast_const().cast()));
    for i in 0..nitems {
        let oid = client::list_oid(ct.cast(), i as i64) as u32;
        if cmp_raises(oid, list_nth(gc.cast_const().cast(), i))? {
            return Ok(true);
        }
    }
    Ok(set_op_sorts_raise(u64_ptr(w[2]))? || set_op_sorts_raise(u64_ptr(w[3]))?)
}
pub fn query_sorts_raise_impl(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let tl = pg_fields::targets(q.cast());
    let wcs = pg_fields::windows(q.cast());
    for wc in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(wcs.cast()) } {
        let w = fields::window_clause((wc).cast());
        if window_frame_raises_impl(w[0] as u32 as i32, u64_ptr(w[1]), u64_ptr(w[2]))?
            || sort_raises_impl(u64_ptr(w[3]), tl.cast())?
            || sort_raises_impl(u64_ptr(w[4]), tl.cast())?
        {
            return Ok(true);
        }
    }
    let grp = pg_fields::groups(q.cast());
    let dst = pg_fields::distinct(q.cast());
    let srt = pg_fields::sort(q.cast()).cast::<sift_abi::PgNode>();
    let sop = u64_ptr::<sift_abi::PgNode>(fields::query((q.cast_mut()).cast())[4]);
    Ok(sort_raises_impl(grp, tl.cast())?
        || sort_raises_impl(dst.cast(), tl.cast())?
        || sort_raises_impl(srt.cast(), tl.cast())?
        || set_op_sorts_raise(sop.cast_const().cast())?)
}
pub fn aggref_raises_impl(a: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let a0 = pg_fields::agg_info(a.cast());
    let fnoid = a0 as u32;
    let flags = native_ast::agg_flags(a.cast());
    let kind = flags & 0xff;
    let star = ((flags >> 8) & 1) != 0;
    let variadic = ((flags >> 9) & 1) != 0;
    let aw = fields::aggregate((a.cast_mut()).cast());
    let args = u64_ptr::<c_void>(aw[3]);
    let arg = if list_len(args.cast_const().cast()) == 1 {
        pg_fields::target_expr((list_nth(args.cast_const().cast(), 0)) as *const _)
            .cast::<sift_abi::PgNode>()
    } else {
        ptr::null_mut()
    };
    if (kind != AGGKIND_NORMAL && aw[0] != 0)
        || sort_raises_impl(u64_ptr(aw[1]), args.cast())?
        || sort_raises_impl(u64_ptr(aw[2]), args.cast())?
    {
        return Ok(true);
    }
    if fnoid == F_AVG_FLOAT4 {
        return Ok(false);
    }
    if (fnoid == F_AVG_FLOAT8 || fnoid == F_SUM_FLOAT8)
        && !arg.is_null()
        && node_tag(arg) == TAG_FUNCEXPR
        && sift_rs_agg_float8_widened_fn(pg_fields::function(arg.cast()) as u32)
    {
        return Ok(false);
    }
    if fnoid == F_SUM_NUMERIC || fnoid == F_AVG_NUMERIC {
        return Ok(arg.is_null()
            || node_tag(arg) != TAG_VAR
            || (native_ast::typmod(arg.cast())? as i64 as i32) < VARHDRSZ);
    }
    if (fnoid == F_JSON_AGG || fnoid == F_JSON_AGG_STRICT) && !variadic && !star && !args.is_null()
    {
        let n = list_len(args.cast_const().cast());
        let te0 = list_nth(args.cast_const().cast(), 0);
        let mut one = (pg_fields::target_info(te0.cast()) & 1) == 0;
        for i in 1..n {
            one &= (pg_fields::target_info((list_nth(args.cast_const().cast(), i)) as *const _)
                & 1)
                != 0;
        }
        let ex0 = pg_fields::target_expr(te0.cast()).cast::<sift_abi::PgNode>();
        return Ok(!one || !json_value_type_safe(expr_type(ex0)?, false));
    }
    Ok(agg_fn_raises(fnoid))
}
pub unsafe extern "C" fn agg_aggref_raises(a: *const sift_abi::PgNode) -> bool {
    ile_pg_entry!(true, { aggref_raises_impl(a) })
}
pub unsafe fn agg_aggref_trans_raises(
    a: *const sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let fnoid = pg_fields::agg_info(a.cast()) as u32;
    if fnoid != F_SUM_NUMERIC && fnoid != F_AVG_NUMERIC {
        return aggref_raises_impl(a);
    }
    let kind = native_ast::agg_flags(a.cast()) & 0xff;
    let aw = fields::aggregate((a.cast_mut()).cast());
    let args = u64_ptr::<c_void>(aw[3]);
    Ok(kind != AGGKIND_NORMAL
        || sort_raises_impl(u64_ptr(aw[1]), args.cast())?
        || sort_raises_impl(u64_ptr(aw[2]), args.cast())?)
}
pub fn winfunc_raises_impl(w: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ww = fields::window_func((w.cast_mut()).cast());
    let fid = ww[0] as u32;
    if sift_rs_agg_winfunc_always_safe(fid) {
        return Ok(false);
    }
    let args = u64_ptr::<c_void>(ww[2]);
    if (fid == F_JSON_AGG || fid == F_JSON_AGG_STRICT)
        && ww[1] == 0
        && list_len(args.cast_const().cast()) == 1
    {
        return Ok(!json_value_type_safe(
            expr_type(list_nth(args.cast_const().cast(), 0))?,
            false,
        ));
    }
    Ok(agg_fn_raises(fid))
}
/* ---- 2. safety_rls ---- */
struct RlsPlanCache {
    depth: u32,
    len: usize,
    entries: [(u32, u32, u8); 64],
}

impl RlsPlanCache {
    const fn new() -> Self {
        Self {
            depth: 0,
            len: 0,
            entries: [(0, 0, 0); 64],
        }
    }

    #[inline]
    fn get(&self, rid: u32, uid: u32) -> Option<bool> {
        if self.depth == 0 {
            return None;
        }
        for &(r, u, v) in &self.entries[..self.len] {
            if r == rid && u == uid {
                return Some(v == 2);
            }
        }
        None
    }

    #[inline]
    fn put(&mut self, rid: u32, uid: u32, enabled: bool) {
        if self.depth == 0 || self.len >= self.entries.len() {
            return;
        }
        self.entries[self.len] = (rid, uid, if enabled { 2 } else { 1 });
        self.len += 1;
    }
}

sift_pg_base::pg_backend_local! {
    static RLS_PLAN_CACHE: core::cell::RefCell<RlsPlanCache> =
        const { core::cell::RefCell::new(RlsPlanCache::new()) };
}

pub(crate) struct RlsPlanScope;

impl RlsPlanScope {
    #[inline]
    pub(crate) fn enter() -> Self {
        RLS_PLAN_CACHE.with_borrow_mut(|c| {
            if c.depth == 0 {
                c.len = 0;
            }
            c.depth += 1;
        });
        Self
    }
}

impl Drop for RlsPlanScope {
    #[inline]
    fn drop(&mut self) {
        RLS_PLAN_CACHE.with_borrow_mut(|c| {
            c.depth = c.depth.saturating_sub(1);
            if c.depth == 0 {
                c.len = 0;
            }
        });
    }
}

#[inline]
fn row_security_enabled_cached(rid: u32, uid: u32) -> Result<bool, SiftError> {
    if let Some(hit) = RLS_PLAN_CACHE.with_borrow(|c| c.get(rid, uid)) {
        return Ok(hit);
    }
    let enabled = leaf::row_security(u64::from(rid), u64::from(uid))? == RLS_ENABLED as u64;
    RLS_PLAN_CACHE.with_borrow_mut(|c| c.put(rid, uid, enabled));
    Ok(enabled)
}

unsafe extern "C" fn rls_memo_cb(arg: *mut sift_abi::PgNode) {
    sift_rs_rls_memo_evict(arg.cast_const().cast());
}
pub(crate) fn rte_has_rls_cached(
    q: *const sift_abi::PgNode,
    rte: *const sift_abi::PgNode,
    invoker_too: bool,
    safe_cache: &mut [(u32, u32); 16],
    safe_len: &mut usize,
) -> Result<bool, SiftError> {
    use crate::plan::host::client::{fd_get, list_length, list_node, read};
    use crate::plan::host::fields::FD_RTEPERMISSIONINFO_CHECKASUSER;
    if rte.is_null() {
        return Ok(true);
    }
    if read::rte_security_barrier(rte) != 0 || !read::rte_security_quals(rte).is_null() {
        return Ok(true);
    }
    if read::rte_kind(rte) != u64::from(RTE_RELATION) {
        return Ok(false);
    }
    let relid = read::rte_relid(rte) as u32;
    let perm_idx = read::rte_perminfoindex(rte) as i64;
    let perms = read::query_rteperminfos(q);
    let owner = if perm_idx > 0 && (perm_idx as u64) <= list_length(perms) {
        let pi = list_node(perms, perm_idx - 1).cast::<sift_abi::PgNode>();
        fd_get(pi, FD_RTEPERMISSIONINFO_CHECKASUSER) as u32
    } else {
        0
    };
    let mut check_pair = |rid: u32, uid: u32| -> Result<bool, SiftError> {
        if safe_cache[..*safe_len].contains(&(rid, uid)) {
            return Ok(false);
        }
        if row_security_enabled_cached(rid, uid)? {
            return Ok(true);
        }
        if *safe_len < safe_cache.len() {
            safe_cache[*safe_len] = (rid, uid);
            *safe_len += 1;
        }
        Ok(false)
    };
    if check_pair(relid, owner)? {
        return Ok(true);
    }
    Ok(invoker_too && owner != 0 && check_pair(relid, 0)?)
}
pub fn rte_has_rls_impl(
    q: *const sift_abi::PgNode,
    rte: *const sift_abi::PgNode,
    invoker_too: bool,
) -> Result<bool, SiftError> {
    let mut cache = [(0u32, 0u32); 16];
    let mut len = 0usize;
    rte_has_rls_cached(q, rte, invoker_too, &mut cache, &mut len)
}
pub fn root_rte_has_rls_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if root.is_null() {
        return Ok(true);
    }
    let parse = u64_ptr::<sift_abi::PgNode>(fields::planner((root).cast())[1]);
    if parse.is_null() {
        return Ok(true);
    }
    rte_has_rls_impl(parse.cast_const().cast(), rte, true)
}
pub unsafe extern "C" fn agg_rte_has_rls(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *const sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(true, { root_rte_has_rls_impl(root, rte) })
}
pub fn rel_security_ok_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rel_id = native::rel_info_raw(rel as *mut _)?[0];
    let rte = native::rte_ptr(root as *mut _, rel_id)?;
    let qsl = fields::planner((root).cast())[5];
    if root_rte_has_rls_impl(root, rte)? || qsl > 0 {
        return Ok(false);
    }
    let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((br).cast()) } {
        if fields::restriction((item).cast())[0] > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
pub unsafe extern "C" fn agg_rel_security_ok(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    ile_pg_entry!(false, { rel_security_ok_impl(root, rel) })
}
pub fn query_has_rls_root_impl(root: *mut sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    if root.is_null() {
        return Ok(true);
    }
    let parse = u64_ptr::<sift_abi::PgNode>(fields::planner((root).cast())[1]);
    if parse.is_null() {
        return Ok(true);
    }
    let mut has = false;
    if unsafe { sift_rs_rls_memo_get(root.cast(), parse.cast(), &mut has) } {
        return Ok(has);
    }
    let host = super::safety_host::RlsSafetyHost::new();
    has = query_has_rls(&host, parse as usize as u64)?;
    leaf::memoize_rls(root, (rls_memo_cb as *const ()).cast_mut().cast())?;
    sift_rs_rls_memo_put(root.cast(), parse.cast(), has);
    Ok(has)
}
pub unsafe extern "C" fn agg_query_has_rls(root: *mut sift_abi::HostPlannerInfo) -> bool {
    ile_pg_entry!(true, { query_has_rls_root_impl(root) })
}
#[inline]
pub(super) fn memo_hash(a: u64, b: u64, c: u64, d: u64) -> usize {
    let mut h = a.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ b.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ c.wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ d;
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (h ^ (h >> 27)) as usize
}

pub(super) struct PlanMemo<K: Copy + Eq, const N: usize> {
    slots: [(u64, K, bool); N],
}

impl<K: Copy + Eq, const N: usize> PlanMemo<K, N> {
    pub(super) const fn new(zero: K) -> Self {
        Self {
            slots: [(0, zero, false); N],
        }
    }

    #[inline]
    pub(super) fn get(&self, epoch: u64, hash: usize, key: K) -> Option<bool> {
        let (e, k, v) = self.slots[hash & (N - 1)];
        (e == epoch && k == key).then_some(v)
    }

    #[inline]
    pub(super) fn put(&mut self, epoch: u64, hash: usize, key: K, val: bool) {
        self.slots[hash & (N - 1)] = (epoch, key, val);
    }
}

pub(crate) fn query_reads_rls_impl(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if q.is_null() {
        return Ok(false);
    }
    let epoch = crate::plan::host::snapshot::ast_memo_gen();
    let q_u = u64_p(q.cast_mut());
    let key = (q_u, u64_p(crate::plan::host::client::read::query_rtable(q)));
    sift_pg_base::pg_backend_local! {
        static QUERY_RLS_MEMO: core::cell::RefCell<PlanMemo<(u64, u64), 128>> =
            const { core::cell::RefCell::new(PlanMemo::new((0, 0))) };
    }
    let hash = memo_hash(key.0, key.1, 0, 0);
    if epoch != 0 {
        if let Some(v) = QUERY_RLS_MEMO.with(|m| m.borrow().get(epoch, hash, key)) {
            return Ok(v);
        }
    }
    let host = super::safety_host::RlsSafetyHost::new();
    let res = query_has_rls(&host, q_u)?;
    if epoch != 0 {
        QUERY_RLS_MEMO.with(|m| m.borrow_mut().put(epoch, hash, key, res));
    }
    Ok(res)
}
pub unsafe extern "C" fn agg_relid_has_rls(relid: u32) -> bool {
    ile_pg_entry!(true, { relid_has_rls_impl(relid) })
}
/* ---- 3. safety_expr & safety primitives ---- */
pub fn rinfos_may_raise_impl(rinfos: *const PgList) -> Result<bool, SiftError> {
    let mut r = false;
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((rinfos).cast()) }
    {
        let riw = native::restriction_raw(item)?;
        if (riw[6] & 1) == 0 && node_may_raise_impl(u64_ptr(riw[0]))? {
            r = true;
        }
    }
    Ok(r)
}
pub unsafe extern "C" fn agg_rinfos_may_raise(rinfos: *const PgList) -> bool {
    ile_pg_entry!(true, { rinfos_may_raise_impl(rinfos) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_planned_qual_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    n: *mut sift_abi::PgNode,
) -> bool {
    ile_pg_entry!(true, {
        planned_expr_may_raise_after_impl(root, n, ptr::null_mut())
    })
}
pub(crate) fn planned_rinfos_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: *const PgList,
) -> Result<bool, SiftError> {
    let n = list_len(rinfos.cast());
    if n == 0 {
        return Ok(false);
    }
    let mut cl: *mut PgList = ptr::null_mut();
    for i in 0..n {
        let riw = native::restriction_raw(list_nth(rinfos.cast(), i))?;
        if (riw[6] & 1) == 0 {
            cl = list_append(cl, u64_ptr(riw[0]))?;
        }
    }
    Ok(!cl.is_null() && planned_expr_may_raise_after_impl(root, cl.cast(), ptr::null_mut())?)
}
pub unsafe extern "C" fn agg_planned_rinfos_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: *const PgList,
) -> bool {
    ile_pg_entry!(true, { planned_rinfos_may_raise_impl(root, rinfos) })
}
pub fn initplan_of_impl(
    root: *mut sift_abi::HostPlannerInfo,
    prm: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let inits = u64_ptr::<sift_abi::PgNode>(fields::planner((root).cast())[3]);
    let pid = ((native_ast::param(prm.cast()) >> 8) & 0xffff) as i16 as i32;
    for sp in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((inits).cast()) } {
        let set_p = fields::subplan((sp).cast())[7] as usize as *mut sift_abi::PgNode;
        if native::expression_bool(set_p, 9, pid as i64 as u64)? {
            return Ok(sp);
        }
    }
    Ok(ptr::null_mut())
}
pub use super::safety_pred::*;
use crate::abi::consts::AGGKIND_NORMAL;
pub fn agg_query_reads_rls(q: *const sift_abi::PgNode) -> bool {
    ile_pg_entry!(true, { query_reads_rls_impl(q) })
}
pub(crate) fn relid_has_rls_impl(relid: u32) -> Result<bool, SiftError> {
    Ok(leaf::row_security(u64::from(relid), 0)? != RLS_NONE)
}
