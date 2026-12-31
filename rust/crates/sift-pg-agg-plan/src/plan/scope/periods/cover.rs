use super::is_int_type;
use crate::guard::opt_slice;
use crate::plan::abi::scope::{CSiftScopeLeg, CSiftScopeSemi, ScopePlan};
use crate::plan::consts::JOIN_INNER;
use crate::plan::host::scope::summary;
use crate::plan::scope::keys_cube::keys::key_bound;
use crate::plan::scope::match_driver::folded_semi;
use crate::plan::scope::matching::pairs::{match_is_semi_or_written, member_equality, plain_relation};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, exec, nodes};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, bms_copy, bms_count, bms_del, bms_free, bms_intersect, bms_is_empty,
    bms_is_member, bms_overlap, bms_union, expr_type_mod_coll, list_first, list_len, list_nth, list_ptrs, p2u, pg_free,
    rel_at, rte_fetch, strip_relabel, tag, u2p,
};
use crate::plan::scope::plan_path::{fact_ok, index_col, opfamily};
use crate::plan::scope::route_plan::route_keys_eval;
use crate::plan::scope::union_probe::sift_agg_scope_match_union_probe;
use core::cmp::Ordering;
use core::ptr;
use sift_host::SiftError;
use sift_host::pg_consts::JOIN_SEMI;
use sift_pg_base::pg::ast::list_iter_oid;
use sift_pg_base::zero::FromZeros;
use sift_scope_plan::periods::TimeType;
use sift_scope_plan::window::BOUND_UTC_ONLY;
use sift_vec::scope_plan::{BT_EQUAL, BT_LESS_EQUAL, ST_CONST, ST_SCALAR_ARRAY_OP, ST_VAR};

pub fn table_col_is_unique(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let rel = cat::table_open(u64::from(relid))?;
    let ixlist = cat::tail::relation_indexes(rel)? as usize as u64;
    let mut found = false;
    for i_item in unsafe { list_iter_oid(crate::pg::u64_const(ixlist)) } {
        let ixoid = i_item;
        let r = cat::tail::lookup_index(u64::from(ixoid))?;
        if r.0 != 0 && r.1 as i16 == attno {
            found = true;
            break;
        }
    }
    let _ = cat::table_close(rel, PG_LOCK_NO_LOCK)?;
    Ok(found)
}
pub fn rel_has_scope_pairs_index(
    root: *mut sift_abi::HostPlannerInfo,
    rels: u64,
    cand_varno: i32,
) -> Result<bool, SiftError> {
    let scope_am = cat::tail::catalog_state()?.0 as u32;
    if scope_am == 0 {
        return Ok(false);
    }
    let cand_relid = scope_pg::range_relation(rte_fetch(root.cast(), cand_varno as u32)?)?.0 as u32;
    if cand_relid == 0 {
        return Ok(false);
    }
    for rti in crate::plan::scope::pg_leaf::bms_members(rels) {
        if rti != cand_varno {
            let frel = rel_at(root.cast(), rti)?;
            if !frel.is_null() && fact_ok(root, frel.cast())? {
                let ixs = scope_pg::relation_size(frel)?[2];
                for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
                    let ixinfo = crate::pg::node_ptr(item);
                    let info = nodes::indexoptinfo_indexoid_fields(ixinfo)?;
                    if info.1 as u32 != scope_am {
                        continue;
                    }
                    let ix = cat::index_open(info.0)?;
                    let ix_meta = cat::tail::relation_shape(ix)?;
                    let mut found = false;
                    if (ix_meta.2 & 1) != 0 {
                        let nspecs = summary::spec_count(ix)? as i32;
                        let mut legs: [CSiftScopeLeg; 2] = FromZeros::new_zeroed();
                        for ord in 0..nspecs {
                            let nlegs = summary::scope_legs(ix, ord as u64, legs.as_mut_ptr().cast())? as i32;
                            for leg in legs.iter().take(nlegs.max(0) as usize) {
                                if leg.rel == cand_relid {
                                    found = true;
                                }
                            }
                            if found {
                                break;
                            }
                        }
                    }
                    let _ = cat::index_close(ix, PG_LOCK_ACCESS_SHARE)?;
                    if found {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}
pub fn cover_semi_rel_ok(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if plain_relation(root, rel.cast())? {
        return Ok(nodes::rel_security_ok(root.cast(), rel)? != 0);
    }
    let relid = scope_pg::relation_base(rel)?.0 as u32;
    let rte = rte_fetch(root.cast(), relid)?;
    let r0 = scope_pg::range_entry(rte)?;
    let r3 = scope_pg::relation_shape(rel)?;
    let r0_info = scope_pg::relation_base(rel)?;
    if (r0.0 & 0xF) != 2 || (r0.0 & (256 | 32)) != 0 || (r3.0 & 1) == 0 || r0_info.2 != 0 || r3.2 != 0 || r0.1 == 0 {
        return Ok(false);
    }
    let subroot = crate::pg::node_ptr(scope_pg::relation_size(rel)?[3]);
    let sub = if !subroot.is_null() { scope_pg::planner_query(subroot)?.0 } else { crate::pg::node_ptr(r0.1) };
    if sub.is_null() {
        return Ok(false);
    }
    let q2 = scope_pg::query_features(sub)?.0;
    Ok((q2 & (8 | 4)) == 0
        && nodes::query_reads_rls(sub)? == 0
        && nodes::volatile(sub)? == 0
        && nodes::vars_at_level(sub)? == 0
        && nodes::rel_security_ok(root.cast(), rel)? != 0
        && nodes::volatile(crate::pg::node_ptr(r0_info.1))? == 0)
}
fn scope_key_op(p: &ScopePlan<'_>, op: u64, keys: &[i64], extra: [u64; 2]) -> Result<[u64; 4], SiftError> {
    let args = [
        u64::from(p.spec.relid),
        u64::from(p.spec.summary_oid),
        p.spec.ord as u64,
        p2u(keys.as_ptr()),
        keys.len() as u64,
        extra[0],
        extra[1],
    ];
    exec::host_operation(exec::HostOperation::Scope, p.scope_node(), op, args)
}
/// The distinct keys of an integer or integer array constant in order, none for NULL and for other types.
fn constant_keys(value: u64) -> Result<Vec<i64>, SiftError> {
    let [null, typid, datum, _] = scope_pg::constant(value, 0)?;
    if null != 0 {
        return Ok(Vec::new());
    }
    let mut stack = [0i64; 64];
    let (count, keys) = route_keys_eval(typid as u32, datum, &mut stack)?;
    // SAFETY: route_keys_eval returns `count` keys.
    let all = unsafe { opt_slice(keys, count.max(0) as usize) }.to_vec();
    if keys != stack.as_mut_ptr() {
        pg_free(keys.cast())?;
    }
    Ok(all)
}
/// Takes `member = ANY (integers)` as the members that the scan of a scope key covers.
pub fn compile_member_cover(p: &mut ScopePlan<'_>, clause: u64) -> Result<bool, SiftError> {
    if tag(clause)? != ST_SCALAR_ARRAY_OP
        || p.spec.topk
        || p.spec.scan
        || p.spec.by_key
        || p.spec.by_member
        || !p.spec.key_given
        || p.spec.key_array
        || !p.member_cover_expr.is_null()
        || p.spec.has_member_rel
        || p.spec.has_cover_probe
    {
        return Ok(false);
    }
    let (args, operator, use_or, _) = nodes::scalar_array_op_fields(clause)?;
    if use_or == 0 || list_len(args)? != 2 {
        return Ok(false);
    }
    let (kind, member) = strip_relabel(list_first(args)?)?;
    let col = p.layout.member_col;
    if kind != ST_VAR
        || index_col(p, u2p(member))? != col
        || !is_int_type(expr_type_mod_coll(member)?.0)
        || nodes::operator_strategy(operator, u64::from(opfamily(p, col)?))? != BT_EQUAL as u64
    {
        return Ok(false);
    }
    let members = list_nth(args, 1)?;
    let node = u2p(members);
    if !is_int_type(nodes::type_element(u64::from(expr_type_mod_coll(members)?.0))? as u32)
        || nodes::has_vars(node)? != 0
        || nodes::volatile(node)? != 0
        || nodes::subplans(node)? != 0
        || (tag(members)? == ST_CONST && !covers_constant(p, &constant_keys(members)?)?)
    {
        return Ok(false);
    }
    p.member_cover_expr = u2p(members);
    p.spec.has_member_cover = true;
    Ok(true)
}
/// The summary can read the listed members of the scope key. Unknown keys are checked during execution.
fn covers_constant(p: &ScopePlan<'_>, members: &[i64]) -> Result<bool, SiftError> {
    if members.is_empty() {
        return Ok(false);
    }
    let key = p2u(p.key_expr);
    if tag(key)? != ST_CONST {
        return Ok(true);
    }
    let [null, typid, datum, _] = scope_pg::constant(key, 0)?;
    if null != 0 || !is_int_type(typid as u32) {
        return Ok(true);
    }
    let args = [
        u64::from(p.spec.relid),
        u64::from(p.spec.summary_oid),
        p.spec.ord as u64,
        cat::tail::integer_key(typid, datum)?,
        p2u(members.as_ptr()),
        members.len() as u64,
    ];
    Ok(exec::host_operation(exec::HostOperation::Scope, p.scope_node(), 0, args)?[0] != 0)
}
/// The newest rows of the scope key reach the constant upper bounds of the query within its limit.
pub fn topk_in_reach(p: &ScopePlan<'_>) -> Result<bool, SiftError> {
    let key = p2u(p.key_expr);
    if !p.spec.ranged
        || p.spec.nhi <= 0
        || tag(key)? != ST_CONST
        || exec::host_operation(exec::HostOperation::Scope, p.scope_node(), 1, [])?[0] == 2
    {
        return Ok(true);
    }
    let keys = constant_keys(key)?;
    let (Some(time), false) = (TimeType::from_oid(p.spec.time_type), keys.is_empty()) else {
        return Ok(true);
    };
    let mut last = None;
    for (bound, &strategy) in list_ptrs(p2u(p.hi_exprs)).zip(p.spec.bounds().1) {
        if tag(bound)? != ST_CONST {
            continue;
        }
        let [null, typid, datum, _] = scope_pg::constant(bound, 0)?;
        if null == 0 && typid as u32 == time.oid() {
            let inclusive = strategy & !BOUND_UTC_ONLY == BT_LESS_EQUAL;
            let value = if time == TimeType::Date { i64::from(datum as i32) } else { datum as i64 };
            last = last.into_iter().chain(time.last_micros(value, inclusive)).min();
        }
    }
    let Some(last) = last else { return Ok(true) };
    let limit = p.spec.limit.max(1) + p.spec.offset.max(0);
    Ok(scope_key_op(p, 1, &keys, [last as u64, limit as u64])?[0] != 0)
}
/// A relation that only repeats the members which the join already has.
#[derive(Clone, Copy, Debug)]
struct Cover {
    varno: u32,
    att: i16,
    rows: f64,
    indexed: bool,
}
impl Cover {
    /// First the relations without a scope index on their pairs, then the larger ones.
    fn rank(&self, other: &Self) -> Ordering {
        self.indexed.cmp(&other.indexed).then(other.rows.total_cmp(&self.rows))
    }
}
struct Joins {
    root: *mut sift_abi::HostPlannerInfo,
    rels: u64,
    used: u64,
    classes: u64,
    special: u64,
}
impl Joins {
    fn new(root: *mut sift_abi::HostPlannerInfo, rels: u64) -> Result<Self, SiftError> {
        let parse = scope_pg::planner_query(root.cast())?.0;
        let outputs = nodes::varnos(root.cast(), scope_pg::query_shape(parse)?[3])?;
        let used = bms_union(outputs, nodes::varnos(root.cast(), p2u(scope_pg::query_clauses(parse)?.2))?)?;
        let (classes, special) = scope_pg::planner_join_info(root.cast())?;
        Ok(Self { root, rels, used, classes, special })
    }
    fn cover(&self) -> Result<Option<Cover>, SiftError> {
        let mut best: Option<Cover> = None;
        for class in list_ptrs(self.classes) {
            if let Some(cover) = self.class_cover(class)?
                && best.is_none_or(|best| cover.rank(&best).is_lt())
            {
                best = Some(cover);
            }
        }
        Ok(best)
    }
    fn class_cover(&self, class: u64) -> Result<Option<Cover>, SiftError> {
        let [flags, members, ..] = scope_pg::equivalence(class, 0)?;
        if flags & 7 != 0 || list_len(members)? < 3 {
            return Ok(None);
        }
        let mut best: Option<Cover> = None;
        let (mut covers, mut others) = (0, 0);
        for member in list_ptrs(members) {
            let var = nodes::plain_var(u2p(scope_pg::equivalence(member, 2)?[0]))?;
            if var == 0 {
                return Ok(None);
            }
            let [varno, att, _, nulling] = scope_pg::variable(var, 0)?;
            if !bms_is_empty(nulling)? || !bms_is_member(varno as i32, self.rels)? {
                return Ok(None);
            }
            let Some(rows) = self.repeated_rows(class, varno as i32, scope_pg::variable(var, 1)?[0] as u32)? else {
                others += 1;
                continue;
            };
            covers += 1;
            let indexed = rel_has_scope_pairs_index(self.root, self.rels, varno as i32)?;
            let cover = Cover { varno: varno as u32, att: att as i16, rows, indexed };
            if best.is_none_or(|best| cover.rank(&best).then(cover.varno.cmp(&best.varno)).is_lt()) {
                best = Some(cover);
            }
        }
        Ok(best.filter(|_| covers >= 2 && others >= 1))
    }
    /// The rows of relation `varno` when the query reads nothing of it but the member that `class` joins.
    fn repeated_rows(&self, class: u64, varno: i32, typid: u32) -> Result<Option<f64>, SiftError> {
        if bms_is_member(varno, self.used)? || !is_int_type(typid) {
            return Ok(None);
        }
        let rel = rel_at(self.root.cast(), varno)?;
        if rel.is_null()
            || !cover_semi_rel_ok(self.root, rel)?
            || scope_pg::relation_shape(rel)?.3 == 0
            || !match_is_semi_or_written(self.root.cast(), varno as u32)?
            || !member_equality(class, typid)?
        {
            return Ok(None);
        }
        let relids = scope_pg::relation_shape(rel)?.1;
        for other in list_ptrs(self.classes).filter(|&other| other != class) {
            let [flags, _, joined, _] = scope_pg::equivalence(other, 0)?;
            if flags & 3 != 2 && bms_overlap(joined, relids)? {
                return Ok(None);
            }
        }
        for join in list_ptrs(self.special) {
            let (kind, right, _) = nodes::specialjoininfo_jointype_fields(join)?;
            if bms_is_member(varno, right)? && (kind != JOIN_SEMI || bms_count(right)? != 1) {
                return Ok(None);
            }
        }
        Ok(Some(f64::from_bits(scope_pg::relation_size(rel)?[0])))
    }
}
/// The relation among `base` that only filters the members, and its member column when the join repeats it.
pub fn folded_rel(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    base: u64,
) -> Result<(u32, i16), SiftError> {
    let folded = folded_semi(root, u2p(base))?;
    if folded != 0 || exec::host_operation(exec::HostOperation::Scope, scope.cast_mut(), 4, [])?[0] == 0 {
        return Ok((folded, 0));
    }
    let joins = Joins::new(root, base)?;
    let cover = joins.cover()?;
    bms_free(joins.used)?;
    Ok(cover.map_or((0, 0), |cover| (cover.varno, cover.att)))
}
pub fn key_state(
    p: &ScopePlan<'_>,
    published: &mut bool,
    dirty_members: &mut i32,
    dirty_lookup_pages: &mut f64,
) -> Result<bool, SiftError> {
    let pl = p;
    if pl.summary_index.is_none() || !pl.spec.key_given || pl.key_expr.is_null() {
        return Ok(false);
    }
    if tag((pl.key_expr) as usize as u64)? != 2 {
        return Ok(false);
    }
    let keys = constant_keys(p2u(pl.key_expr))?;
    if keys.is_empty() {
        return Ok(false);
    }
    let r = scope_key_op(pl, 2, &keys, [0, 0])?;
    if r[0] != 0 {
        *published = r[1] != 0;
        *dirty_members = r[2] as i64 as i32;
        *dirty_lookup_pages = f64::from_bits(r[3]);
    }
    Ok(r[0] != 0)
}
pub fn resolve_semi(
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *const sift_abi::HostRelOptInfo,
) -> Result<CSiftScopeSemi, SiftError> {
    let base = bms_intersect(
        scope_pg::relation_shape(input_rel as *mut sift_abi::PgNode)?.1,
        scope_pg::planner_query(root.cast())?.1,
    )?;
    let (folded, folded_att) = folded_rel(scope, root, base)?;
    let rels = crate::pg::node_ptr(bms_del(bms_copy(base)?, folded as i32)?);
    Ok(CSiftScopeSemi { base: u2p(base), rels: rels.cast(), folded, folded_att })
}
pub fn attach_cover_semi(pl: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    unsafe {
        if pl.folded == 0 || pl.folded_member_att == 0 {
            return Ok(true);
        }
        let crel = rel_at(pl.root.as_ptr().cast(), pl.folded as i32)?;
        if pl.spec.has_member_rel || pl.spec.has_cover_probe || crel.is_null() || scope_pg::relation_shape(crel)?.3 == 0
        {
            return Ok(false);
        }
        let crte = rte_fetch(pl.root.as_ptr().cast(), pl.folded)?;
        let r0 = scope_pg::range_entry(crte)?;
        let (mt, mtm, mco) = if (r0.0 & 0xF) == 2 {
            let subroot = crate::pg::node_ptr(scope_pg::relation_size(crel)?[3]);
            let sub = if !subroot.is_null() { scope_pg::planner_query(subroot)?.0 } else { crate::pg::node_ptr(r0.1) };
            let te = if !sub.is_null() {
                let tl = crate::pg::node_ptr(scope_pg::query_shape(sub)?[3]);
                cat::tle_by_resno(tl, pl.folded_member_att as u64)?
            } else {
                core::ptr::null_mut()
            };
            if te.is_null() {
                return Ok(false);
            }
            let br = scope_pg::relation_base(crel)?.1;
            if br == 0 && pl.folded_member_att == 1 {
                let (mut cix, mut ckt) = (0u32, 0u32);
                let (mut cord, mut ckey) = (0i32, 0i64);
                if sift_agg_scope_match_union_probe(sub, &mut cix, &mut cord, &mut ckey, &mut ckt, ptr::null_mut()) {
                    pl.spec.has_cover_probe = true;
                    pl.spec.has_member_subset = true;
                    pl.spec.cover_scope_ix = cix;
                    pl.spec.cover_scope_ord = cord;
                    pl.spec.cover_key = ckey;
                    return Ok(true);
                }
            }
            let te_expr = nodes::target_entry_fields((te) as usize as u64)?.0;
            expr_type_mod_coll(te_expr)?
        } else {
            let cr_oid = scope_pg::range_relation(crte)?.0;
            let r = cat::tail::attribute_layout(cr_oid, pl.folded_member_att as u64)?;
            (r.0 as u32, r.1 as i64 as i32, r.2 as u32)
        };
        let pt = cat::empty_target()?;
        let mv = cat::make_var(
            u64::from(pl.folded),
            u64::from(mt),
            mtm as i64 as u64,
            u64::from(mco),
            pl.folded_member_att as u64,
        )?;
        let _ = cat::add_column(pt, mv)?;
        let _ = cat::cost_target(pl.root.as_ptr().cast(), pt)?;
        let c_ch = scope_pg::relation_shape(crel)?.3;
        pl.member_cover_path = cat::project_path(pl.root.as_ptr().cast(), crel, c_ch, pt)?.cast();
        pl.spec.has_member_rel = true;
        pl.spec.has_member_subset = true;
        Ok(true)
    }
}
pub fn outer_join(root: *const sift_abi::HostPlannerInfo) -> Result<bool, SiftError> {
    for join in list_ptrs(scope_pg::planner_join_info(root as *mut sift_abi::PgNode)?.1) {
        if !matches!(nodes::specialjoininfo_jointype_fields(join)?.0, JOIN_INNER | JOIN_SEMI) {
            return Ok(true);
        }
    }
    Ok(false)
}
/// A plan that counts each pair once needs its scope key bound, and to one key unless it lists the rows.
pub fn semi_ok(p: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    Ok(!(p.semi || p.once) || (key_bound(p)? && (!p.spec.key_array || p.spec.scan || p.spec.topk) && !p.spec.by_key))
}
pub fn reads_rel(n: *mut sift_abi::PgNode, rel: u32) -> Result<bool, SiftError> {
    Ok(cat::cat_ap_reads_rel_cb(n, u64::from(rel))? != 0)
}
