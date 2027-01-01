use crate::plan::abi::{join::CSiftAggJoinDim, star::SIFT_STAR_MAX_PAY};
use crate::plan::bridge::ast_helpers::plain_var;
use crate::plan::host::join;
use crate::plan::pb::{cost::cte_root_rs, host_ref, sys_ref};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID};
use sift_col_api::agg_join::{
    common::dense_span,
    host::{star_period, star_preserves_dim},
};
use sift_host::SiftError;
use sift_pg_base::pg::{borrow::PgRef, exprs};
use sift_pg_sys::pg as sys;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Var<'a> = PgRef<'a, sys::Var>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;

fn same(a: Var<'_>, b: Var<'_>) -> bool {
    a.varno() == b.varno() && a.varattno() == b.varattno()
}
pub(crate) fn in_target(rel: Rel<'_>, v: Var<'_>) -> bool {
    rel.reltarget()
        .is_some_and(|target| target.exprs().iter().flatten().filter_map(plain_var).any(|other| same(v, other)))
}
fn source<'a>(mut root: Root<'a>, mut v: Var<'a>) -> Option<(Root<'a>, Var<'a>)> {
    for _ in 0..8 {
        if v.varattno() <= 0 || root.simple_rte_array().is_null() {
            return None;
        }
        let id = v.varno() as u32;
        let entry = root.rte(id)?;
        root = match entry.rtekind() {
            sys::RTEKind::RTE_RELATION => return Some((root, v)),
            sys::RTEKind::RTE_CTE if !entry.self_reference() => {
                sys_ref(cte_root_rs(host_ref(Some(root)), Some(entry)))?
            }
            sys::RTEKind::RTE_SUBQUERY => root.rel(id)?.subroot()?,
            _ => return None,
        };
        let q = root.parse()?;
        if q.set_operations().is_some() {
            return None;
        }
        let target = q.target_list().of::<sys::TargetEntry>().find(|t| t.resno() == v.varattno())?;
        if target.resjunk() {
            return None;
        }
        v = plain_var(target.expr()?).filter(|next| next.vartype() == v.vartype())?;
    }
    None
}
pub(super) fn estimate(
    root: Root<'_>,
    rel: Rel<'_>,
    d: &CSiftAggJoinDim,
    key: Var<'_>,
    ftype: u32,
    budget: u64,
) -> Result<(f64, bool), SiftError> {
    if d.lateral
        || d.nkeys != 1
        || !d.kexpr[0].is_null()
        || d.null_safe[0]
        || star_period(d.mode)
        || star_preserves_dim(d.mode)
        || !matches!(rel.reloptkind(), sys::RelOptKind::RELOPT_BASEREL | sys::RelOptKind::RELOPT_JOINREL)
        || ftype != key.vartype()
        || !matches!(ftype, INT2OID | INT4OID | INT8OID | DATEOID)
    {
        return Ok((0., false));
    }
    let Some((owner, v)) = source(root, key) else { return Ok((0., false)) };
    let Some((lo, hi, _, _)) =
        crate::plan::pb::cost_share::stat_int_span_rs(host_ref(Some(owner)), crate::pg::opt_abi(Some(v)), true)?
    else {
        return Ok((0., false));
    };
    let span = (hi as f64 - lo as f64 + 1.).max(rel.rows());
    if span <= 0. {
        return Ok((span, false));
    }
    let target = rel.reltarget().ok_or_else(|| SiftError::invariant("dimension requires a relation target"))?;
    let mut types = [0; SIFT_STAR_MAX_PAY];
    let mut count = 0;
    for expr in target
        .exprs()
        .iter()
        .flatten()
        .filter(|e| !e.cast::<sys::Var>().is_some_and(|v| same(v, key)))
        .take(types.len())
    {
        types[count] = exprs::type_of(Some(expr))?;
        count += 1;
    }
    let bytes = f64::from_bits(join::ext::star_dim_bytes(
        d.mode,
        ftype,
        &types[..count],
        rel.rows(),
        target.width(),
        span,
        budget,
    )?);
    Ok(dense_span(rel.rows(), target.width(), span, bytes))
}
