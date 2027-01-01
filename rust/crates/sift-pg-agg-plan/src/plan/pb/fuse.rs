use super::backend;
use super::backend::query;
use super::{bms_is_member, pg_equal, pg_lappend, pg_mcxt_delete};
use crate::plan::consts::{BT_EQUAL_STRAT, FIRST_LOW_INVALID_HEAP_ATT, INDEX_VAR};
use crate::plan::host::pg;
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_sys::pg as sys;
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

fn int_of_const(e: Option<PgRef<'_, sys::Node>>) -> Option<i64> {
    let c = e.and_then(PgRef::cast::<sys::Const>)?;
    if c.constisnull() {
        return None;
    }
    let ci = query::const_info(c.as_ptr().cast());
    match c.consttype() {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(ci.integer),
        _ => None,
    }
}
fn lead_var(n: Option<PgRef<'_, sys::Node>>, att: i32) -> bool {
    n.and_then(PgRef::cast::<sys::Var>).is_some_and(|v| v.varno() as u32 == INDEX_VAR && i32::from(v.varattno()) == att)
}
fn bounded_keys_rs(
    quals: PgListRef<'_, sys::Node>,
    att: i32,
    family: u32,
) -> Result<Option<Vec<(i64, i64)>>, SiftError> {
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;
    let mut slo = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut shi = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut sn = 0usize;
    let mut has_array = false;
    for q in quals.iter().flatten() {
        if let Some((OperatorKind::Call, oe)) = q.operator() {
            let args = oe.args();
            if args.len() != 2 {
                return Ok(None);
            }
            let (a0, a1) = (args.get(0), args.get(1));
            let Some(v) = int_of_const(a1) else {
                return Ok(None);
            };
            if !lead_var(a0, att) {
                return Ok(None);
            }
            let tp = backend::sift_range::index_paths::compatible_types(ptr_of(a0).cast(), ptr_of(a1).cast())?;
            if tp == 0 {
                return Ok(None);
            }
            let strat = pg::operator_strategy(u64::from(oe.opno()), family as u64)? as i32;
            if !fuse_narrow_bound(strat, v, &mut lo, &mut hi) {
                return Ok(None);
            }
        } else if !has_array && let Some(saop) = q.cast::<sys::ScalarArrayOpExpr>() {
            let args = saop.args();
            if !saop.use_or()
                || !lead_var(args.get(0), att)
                || pg::operator_strategy(u64::from(saop.opno()), family as u64)? != BT_EQUAL_STRAT
            {
                return Ok(None);
            }
            let Some(arr) = args.get(1).and_then(PgRef::cast::<sys::Const>) else {
                return Ok(None);
            };
            let Some(values) =
                backend::run::constant_array(arr.as_ptr().cast(), args.get(0).map(|a| a.as_ptr().cast()))?
            else {
                return Ok(None);
            };
            for value in values {
                if sn >= slo.len() || value == i64::MAX {
                    return Ok(None);
                }
                slo[sn] = value;
                shi[sn] = value + 1;
                sn += 1;
            }
            has_array = true;
        } else {
            return Ok(None);
        }
    }
    let fn_cnt = fuse_finalize_spans(has_array, lo, hi, &mut slo, &mut shi, sn);
    let mut out = Vec::with_capacity(fn_cnt);
    for i in 0..fn_cnt {
        out.push((slo[i], shi[i]));
    }
    Ok(Some(out))
}
#[derive(Clone, Debug)]
pub struct QualSet<'a> {
    pub ents: Vec<(u64, PgRef<'a, sys::Node>)>,
}
impl<'a> QualSet<'a> {
    fn build(quals: PgListRef<'a, sys::Node>) -> Result<Self, SiftError> {
        let mut ents = Vec::with_capacity(quals.len());
        for q in quals.iter().flatten() {
            let h = backend::sift_range::index_paths::node_hash(q.as_ptr().cast())?;
            ents.push((h, q));
        }
        sift_host::sort::sort_by_key(&mut ents[..], |&(hash, _)| hash);
        Ok(Self { ents })
    }
    fn has(&self, hash: u64, q: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
        let lo = self.ents.partition_point(|&(h, _)| h < hash);
        for &(_, node) in self.ents[lo..].iter().take_while(|&&(h, _)| h == hash) {
            if pg_equal(node.as_ptr().cast(), q.as_ptr().cast())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn list_from<'b>(raw: *mut PgNode) -> PgListRef<'b, sys::Node> {
        // SAFETY: `raw` is NIL or a live PG `List`.
        unsafe { PgListRef::from_raw(raw.cast()) }
    }
}
pub fn may_union_rs(a_arm: NodeOpt<'_>, b_arm: NodeOpt<'_>) -> Result<bool, SiftError> {
    let info = backend::jstar_fuse::fuse::fuse_arm(a_arm, b_arm);
    if (info.flags & 3) == 3 {
        return Ok(true); // both look up
    }
    if info.lead_a > 0 && info.lead_a == info.lead_b && info.keys_a > 0 && info.keys_b > 0 {
        return Ok(true);
    }
    let qa = QualSet::build(info.quals_a)?;
    let qb = QualSet::build(info.quals_b)?;
    for &(h, q) in &qa.ents {
        if qb.has(h, q)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn fuse_describe_rs(
    arm: NodeOpt<'_>,
    rel: NodeOpt<'_>,
    is_table: bool,
    spec: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let (lead_att, indexqual, opf) = backend::jstar_fuse::fuse::arm_keys(arm, rel, spec, is_table)?;
    if lead_att <= 0 || opf == 0 {
        return Ok(());
    }
    let mut lead: *mut PgNode = ptr::null_mut();
    for q in indexqual.iter().flatten() {
        let qp = q.as_ptr().cast();
        let ex = pg::ast_varattnos(qp, INDEX_VAR as u64)?;
        if bms_is_member(lead_att - FIRST_LOW_INVALID_HEAP_ATT, ex.cast()) {
            lead = pg_lappend(lead, qp)?;
        }
    }
    if !lead.is_null()
        && let Some(spans) = bounded_keys_rs(QualSet::list_from(lead), lead_att, opf)?
    {
        let mut lo_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let mut hi_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let n = spans.len().min(SIFT_FUSE_MAX_SPANS);
        for (i, &(l, h)) in spans.iter().take(n).enumerate() {
            lo_v[i] = l;
            hi_v[i] = h;
        }
        crate::plan::host::exec::bridge::tail::set_key_spans(
            ptr_of(arm),
            lo_v.as_ptr() as *mut PgNode,
            hi_v.as_ptr() as *mut PgNode,
            n as i64,
        )?;
    }
    Ok(())
}
fn common_quals_from_sets<'a>(qsets: &[QualSet<'a>]) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    if qsets.is_empty() {
        return Ok(PgListRef::NIL);
    }
    let mut common: *mut PgNode = ptr::null_mut();
    for &(h, q) in &qsets[0].ents {
        let mut all = true;
        for qs in &qsets[1..] {
            if !qs.has(h, q)? {
                all = false;
                break;
            }
        }
        if all {
            common = pg_lappend(common, q.as_ptr().cast())?;
        }
    }
    Ok(QualSet::list_from(common))
}
fn own_quals_from_sets<'a>(qset: &QualSet<'a>, shared: &QualSet<'a>) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let mut own: *mut PgNode = ptr::null_mut();
    for &(h, q) in &qset.ents {
        if !shared.has(h, q)? {
            own = pg_lappend(own, q.as_ptr().cast())?;
        }
    }
    Ok(QualSet::list_from(own))
}
pub fn fuse_gates_fit_rs(c: NodeOpt<'_>) -> Result<bool, SiftError> {
    let (cx, same_keys, narms, union_n) = backend::jstar_fuse::fuse::gate_context(c)?;
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptr_of(cx)) };
    let res = (|| -> Result<bool, SiftError> {
        let mut qsets = Vec::with_capacity(narms);
        let mut specs = Vec::with_capacity(narms);
        let mut all_lookup = true;
        for i in 0..narms {
            let (spec, quals, piped) = backend::jstar_fuse::fuse::cohort_arm(c, i);
            all_lookup &= piped;
            specs.push(spec);
            qsets.push(QualSet::build(quals)?);
        }
        let common = common_quals_from_sets(&qsets)?;
        if narms > 1 && !same_keys && union_n == 0 && common.is_empty() && !all_lookup {
            return Ok(false);
        }
        let shared = QualSet::build(common)?;
        for i in 0..narms {
            let own = own_quals_from_sets(&qsets[i], &shared)?;
            if crate::plan::host::exec::bridge::make_clause(ptr_of(cx).cast(), own.as_ptr().cast(), ptr_of(specs[i]))?
                == 0
            {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    drop(_old_mcxt);
    let _ = pg_mcxt_delete(ptr_of(cx));
    res
}
pub fn fuse_prep_pass_rs<'a>(
    c: NodeOpt<'a>,
    arms: NodeOpt<'a>,
    ps: Option<PgRef<'a, sys::PlanState>>,
    cx: Option<PgRef<'a, HostMemCtx>>,
    src: NodeOpt<'a>,
    is_part: bool,
    nkeys_out: &mut i32,
) -> Result<Option<PgRef<'a, sys::ScanKeyData>>, SiftError> {
    let (narms, same_keys) = backend::jstar_fuse::fuse::cohort_info(c);
    let mut qsets = Vec::with_capacity(narms);
    let mut common = PgListRef::NIL;
    let mut quals = PgListRef::NIL;
    if !same_keys {
        for i in 0..narms {
            let iq = backend::jstar_fuse::fuse::fuse_scan_arm(c, arms, i, is_part);
            qsets.push(QualSet::build(iq)?);
        }
        common = common_quals_from_sets(&qsets)?;
        quals = if !is_part { backend::jstar_fuse::fuse::arm_quals(c, src, common)? } else { common };
    }
    let keys = crate::plan::host::exec::bridge::scan_keys(
        ptr_of(ps).cast(),
        ptr_of(cx).cast(),
        ptr_of(src),
        quals.as_ptr().cast(),
        ptr::from_mut(nkeys_out).cast(),
        u64::from(same_keys),
    )?;
    let shared = if !same_keys { Some(QualSet::build(common)?) } else { None };
    for i in 0..narms {
        let own = if let Some(ref sh) = shared { own_quals_from_sets(&qsets[i], sh)? } else { PgListRef::NIL };
        crate::plan::host::exec::bridge::set_arm_gate(ptr_of(cx).cast(), ptr_of(arms), own.as_ptr().cast(), i as i64)?;
    }
    // SAFETY: `keys` is null or a live `ScanKeyData` array returned by `scan_keys`.
    Ok(unsafe { PgRef::from_raw(keys.cast()) })
}
pub(super) fn json_exc_read_rs(
    typid: u32,
    jsonb_cast: bool,
    payload: &[u8],
    cx: McxtRef<'_>,
    out: NodeOpt<'_>,
) -> Result<u32, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
    let res = (|| -> Result<u32, SiftError> {
        let cls_a = backend::sift_range::type_features(None, typid as u64)?;
        let cls = cls_a.class as u32;
        let v = crate::plan::host::exec::bridge::extract_json(
            payload.as_ptr() as *mut PgNode,
            ptr_of(out),
            typid as u64,
            (cls as u64) | (u64::from(jsonb_cast) << 8),
            payload.len() as u64,
        )?;
        Ok(v as u32)
    })();
    drop(_old_mcxt);
    res
}
