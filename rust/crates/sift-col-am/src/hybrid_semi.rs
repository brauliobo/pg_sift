//! Safe Rust tenant semi-join -> key-set hint planner rewrite (`src/agg/hybrid/semi_plan.c`).

use crate::agg_heavy::tree::TAG_QUERY;
pub use crate::pg::FIRST_NORMAL_OID;
use crate::pg::{TAG_OPEXPR, TAG_PARAM, TAG_SUBLINK, TAG_VAR};
use sift_host::SiftError;

pub(crate) const SUBLINK_EXISTS: u64 = 0;
pub(crate) const SUBLINK_ANY: u64 = 2;
pub(crate) const PARAM_SUBLINK: u64 = 2;

/// Abstract PG host over `Query` / `SubLink` / `OpExpr` / `Var` handles for `semi_plan.c`.
pub trait SemiPlanHost {
    fn and_list(&self, quals: u64) -> Result<u64, SiftError>;
    fn list_len(&self, list: u64) -> Result<usize, SiftError>;
    fn list_nth(&self, list: u64, idx: usize) -> Result<u64, SiftError>;

    #[inline]
    fn list_items(&self, list: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        let n = self.list_len(list)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for item in self.list_items(list)? {
            out.push(item);
        }
        Ok(out)
    }

    #[inline]
    fn list_pair(&self, list: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if self.list_len(list)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(list, 0)?, self.list_nth(list, 1)?)))
    }
    fn node_tag(&self, node: u64) -> Result<u64, SiftError>;
    fn peel(&self, node: u64) -> Result<u64, SiftError>;
    fn copy_node(&self, node: u64) -> Result<u64, SiftError>;
    fn query_flags(&self, q: u64) -> Result<u64, SiftError>;
    fn query_rtable(&self, q: u64) -> Result<u64, SiftError>;
    fn query_fromlist(&self, q: u64) -> Result<u64, SiftError>;
    fn query_quals(&self, q: u64) -> Result<u64, SiftError>;
    fn query_tlist(&self, q: u64) -> Result<u64, SiftError>;
    fn has_group_sort_distinct_or_limit(&self, q: u64) -> bool;
    fn rtr_index(&self, rtr: u64) -> Result<u32, SiftError>;
    fn rte_at(&self, q: u64, rti: u32) -> Result<u64, SiftError>;
    /// Returns `(rtekind, relkind, inh_has_subclass, has_sec_quals, has_tablesample, relid)`.
    fn rte_info(&self, rte: u64) -> Result<(u8, u8, bool, bool, bool, u32), SiftError>;
    fn sublink_info(&self, sl: u64) -> Result<(u64, u64, u64), SiftError>;
    fn op_info(&self, op: u64) -> Result<(u32, u64), SiftError>;
    fn var_info(&self, v: u64) -> Result<(u16, i16, u16, u32), SiftError>;
    fn param_info(&self, p: u64) -> Result<(u8, u16), SiftError>;
    fn te_info(&self, te: u64) -> Result<(u64, bool), SiftError>;
    fn expr_type(&self, e: u64) -> Result<u32, SiftError>;
    fn op_mergejoinable(&self, opno: u32, typid: u32) -> Result<bool, SiftError>;
    fn op_strict(&self, opno: u32) -> Result<bool, SiftError>;
    fn typlen(&self, typid: u32) -> Result<i16, SiftError>;
    fn has_match(&self, quals: u64) -> Result<bool, SiftError>;
    fn acl_push_max(&self, nquals: i32, width: i32) -> Result<i32, SiftError>;
    fn rest_outer_refs_and_quiet(&self, rest_nodes: &[u64]) -> Result<bool, SiftError>;
    fn col_key_indexed(&self, relid: u32, attno: i16) -> Result<bool, SiftError>;
    fn build_keyset_saop(
        &self,
        sub: u64,
        inner_var: u64,
        outer_var: u64,
        join_op: u64,
        inner_relid: u32,
        inner_attno: i16,
        cap: i32,
        rest_nodes: &[u64],
    ) -> Result<u64, SiftError>;
    fn install_alt_quals(
        &self,
        alt: u64,
        orig_quals: &[u64],
        keysets: &[u64],
    ) -> Result<(), SiftError>;
}

const TAG_RTR: u64 = 15;
const RTE_RELATION: u8 = 0;
const RELKIND_RELATION: u8 = b'r';

fn simple_subquery(
    host: &impl SemiPlanHost,
    sub: u64,
    need_quals: bool,
) -> Result<bool, SiftError> {
    let fl = host.query_flags(sub)?;
    let forbid = (1 << 2)
        | (1 << 3)
        | (1 << 4)
        | (1 << 5)
        | (1 << 7)
        | (1 << 9)
        | (1 << 10)
        | (1 << 11)
        | (1 << 12)
        | (1 << 13)
        | (1 << 14);
    if (fl & 1) == 0 || (fl & forbid) != 0 || host.has_group_sort_distinct_or_limit(sub) {
        return Ok(false);
    }
    let rt = host.query_rtable(sub)?;
    let from = host.query_fromlist(sub)?;
    let quals = host.query_quals(sub)?;
    Ok(host.list_len(rt)? == 1
        && (!need_quals || quals != 0)
        && host.list_len(from)? == 1
        && host.node_tag(host.list_nth(from, 0)?)? == TAG_RTR)
}

fn join_clause(host: &impl SemiPlanHost, quals: u64) -> Result<Option<(u64, u64, u64)>, SiftError> {
    for q in host.list_items(quals)? {
        if host.node_tag(q)? != TAG_OPEXPR {
            continue;
        }
        let (opno, args) = host.op_info(q)?;
        if host.list_len(args)? != 2 || opno >= FIRST_NORMAL_OID {
            continue;
        }
        let l = host.peel(host.list_nth(args, 0)?)?;
        let r = host.peel(host.list_nth(args, 1)?)?;
        if host.node_tag(l)? != TAG_VAR || host.node_tag(r)? != TAG_VAR {
            continue;
        }
        let lt = host.expr_type(l)?;
        if lt != host.expr_type(r)? || !host.op_mergejoinable(opno, lt)? {
            continue;
        }
        let (_, _, ll, _) = host.var_info(l)?;
        let (_, _, rl, _) = host.var_info(r)?;
        if ll == 0 && rl == 1 {
            return Ok(Some((q, l, r)));
        }
        if rl == 0 && ll == 1 {
            return Ok(Some((q, r, l)));
        }
    }
    Ok(None)
}

fn any_clause(
    host: &impl SemiPlanHost,
    testexpr: u64,
    sub: u64,
) -> Result<Option<(u64, u64, u64)>, SiftError> {
    if host.node_tag(testexpr)? != TAG_OPEXPR {
        return Ok(None);
    }
    let (opno, args) = host.op_info(testexpr)?;
    if host.list_len(args)? != 2 || opno >= FIRST_NORMAL_OID {
        return Ok(None);
    }
    let l = host.peel(host.list_nth(args, 0)?)?;
    let r = host.peel(host.list_nth(args, 1)?)?;
    if host.node_tag(l)? != TAG_VAR || host.node_tag(r)? != TAG_PARAM {
        return Ok(None);
    }
    let (_, _, ll, _) = host.var_info(l)?;
    let (pk, pid) = host.param_info(r)?;
    if ll != 0 || u64::from(pk) != PARAM_SUBLINK || pid != 1 {
        return Ok(None);
    }
    let tlist = host.query_tlist(sub)?;
    let mut found = 0u64;
    let mut count = 0usize;
    for te in host.list_items(tlist)? {
        let (ex, junk) = host.te_info(te)?;
        if junk {
            continue;
        }
        count += 1;
        if count > 1 {
            return Ok(None);
        }
        found = host.peel(ex)?;
    }
    if count != 1 || host.node_tag(found)? != TAG_VAR {
        return Ok(None);
    }
    let (_, _, fl, _) = host.var_info(found)?;
    let lt = host.expr_type(l)?;
    if fl != 0 || lt != host.expr_type(found)? || !host.op_mergejoinable(opno, lt)? {
        return Ok(None);
    }
    Ok(Some((testexpr, found, l)))
}

fn exists_key_set(
    host: &impl SemiPlanHost,
    parse: u64,
    sl: u64,
    nquals: i32,
) -> Result<u64, SiftError> {
    let (sl_type, sub, testexpr) = host.sublink_info(sl)?;
    let is_exists = sl_type == SUBLINK_EXISTS;
    if (!is_exists && sl_type != SUBLINK_ANY)
        || host.node_tag(sub)? != TAG_QUERY
        || !simple_subquery(host, sub, is_exists)?
    {
        return Ok(0);
    }
    let rte = host.rte_at(sub, 1)?;
    let (rkind, relk, inh_sub, has_sec, has_ts, inner_relid) = host.rte_info(rte)?;
    if rkind != RTE_RELATION || relk != RELKIND_RELATION || inh_sub || has_sec || has_ts {
        return Ok(0);
    }
    let sub_quals = host.and_list(host.query_quals(sub)?)?;
    let pair = if is_exists {
        join_clause(host, sub_quals)?
    } else {
        any_clause(host, testexpr, sub)?
    };
    let Some((join_op, inner, outer)) = pair else {
        return Ok(0);
    };
    let (join_opno, _) = host.op_info(join_op)?;
    if !host.op_strict(join_opno)? {
        return Ok(0);
    }
    let (_, inner_attno, _, inner_typid) = host.var_info(inner)?;
    let width = i32::from(host.typlen(inner_typid)?);
    if width < 1 {
        return Ok(0);
    }
    let cap = host.acl_push_max(nquals, width)?;
    if cap < 1 {
        return Ok(0);
    }
    let rest: Vec<_> = (host.list_items(sub_quals)?)
        .into_iter()
        .filter_map(|q| (!is_exists || q != join_op).then(|| q))
        .collect();
    let (outer_varno, outer_attno, outer_lsup, _) = host.var_info(outer)?;
    if outer_lsup != u16::from(is_exists) || !host.rest_outer_refs_and_quiet(&rest)? {
        return Ok(0);
    }
    let orte = host.rte_at(parse, u32::from(outer_varno))?;
    let (orkind, _, _, osec, _, orelid) = host.rte_info(orte)?;
    if orkind != RTE_RELATION || osec || !host.col_key_indexed(orelid, outer_attno)? {
        return Ok(0);
    }
    host.build_keyset_saop(
        sub,
        inner,
        outer,
        join_op,
        inner_relid,
        inner_attno,
        cap,
        &rest,
    )
}

/// Safe Rust entrypoint for `exists_as_arrays` in `src/agg/hybrid/semi_plan.c`.
/// Returns rewritten `Query *` handle or `0` if unchanged.
pub fn run_exists_as_arrays(host: &impl SemiPlanHost, parse: u64) -> Result<u64, SiftError> {
    let raw_quals = host.query_quals(parse)?;
    let quals = host.and_list(raw_quals)?;
    let mut has_sl = false;
    for q in host.list_items(quals)? {
        if host.node_tag(q)? == TAG_SUBLINK {
            let (st, _, _) = host.sublink_info(q)?;
            if st == SUBLINK_EXISTS || st == SUBLINK_ANY {
                has_sl = true;
                break;
            }
        }
    }
    if !has_sl {
        return Ok(0);
    }
    let from = host.query_fromlist(parse)?;
    if host.list_len(from)? != 1 {
        return Ok(0);
    }
    let f0 = host.list_nth(from, 0)?;
    if host.node_tag(f0)? != TAG_RTR {
        return Ok(0);
    }
    let rti = host.rtr_index(f0)?;
    let rte = host.rte_at(parse, rti)?;
    let (rk, relk, inh_sub, _, _, _) = host.rte_info(rte)?;
    if rk != RTE_RELATION || relk != RELKIND_RELATION || inh_sub || !host.has_match(quals)? {
        return Ok(0);
    }
    let alt = host.copy_node(parse)?;
    let aquals = host.and_list(host.query_quals(alt)?)?;
    let naq = host.list_len(aquals)?;
    let mut orig_vec = Vec::with_capacity(naq);
    let mut set_vec = Vec::with_capacity(naq);
    let mut changed = false;
    for q in host.list_items(aquals)? {
        let set = if host.node_tag(q)? == TAG_SUBLINK {
            exists_key_set(host, alt, q, naq as i32)?
        } else {
            0
        };
        changed |= set != 0;
        orig_vec.push(q);
        set_vec.push(set);
    }
    if !changed {
        return Ok(0);
    }
    host.install_alt_quals(alt, &orig_vec, &set_vec)?;
    Ok(alt)
}
