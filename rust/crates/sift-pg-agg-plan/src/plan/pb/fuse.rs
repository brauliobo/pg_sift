use super::backend::query;
use super::{PB_TAG_SAOP as TAG_SAOP, backend};
use super::{bms_is_member, list_first, list_len, list_nth, node_tag, pg_equal, pg_lappend, pg_mcxt_delete};
use crate::plan::consts::{BT_EQUAL_STRAT, FIRST_LOW_INVALID_HEAP_ATT, INDEX_VAR, TAG_CONST, TAG_OPEXPR, TAG_VAR};
use crate::plan::host::pg;
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_sys::pg::Node;
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};
fn int_of_const(e: *const sift_abi::PgNode) -> Option<i64> {
    if e.is_null() || node_tag(e.cast()) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(e.cast());
    if ci.is_null != 0 {
        return None;
    }
    match ci.typid as u32 {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(ci.integer),
        _ => None,
    }
}
fn lead_var(n: *const sift_abi::PgNode, att: i32) -> bool {
    if node_tag(n.cast()) != TAG_VAR {
        return false;
    }
    let vi = query::var_info(n.cast());
    vi.varno == INDEX_VAR as u64 && vi.attno == att as i64
}
fn bounded_keys_rs(quals: PgListRef<'_, Node>, att: i32, family: u32) -> Result<Option<Vec<(i64, i64)>>, SiftError> {
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;
    let mut slo = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut shi = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut sn = 0usize;
    let mut has_array = false;
    for q in quals.iter().flatten() {
        let q: *mut sift_abi::PgNode = q.as_ptr().cast();
        let tag = node_tag(q.cast());
        if tag == TAG_OPEXPR {
            let oi = query::tail::op_func_info(q);
            if list_len(oi.args) != 2 {
                return Ok(None);
            }
            let a0 = list_first(oi.args);
            let a1 = list_nth(oi.args, 1);
            let Some(v) = int_of_const(a1) else {
                return Ok(None);
            };
            if !lead_var(a0.cast(), att) {
                return Ok(None);
            }
            let tp = backend::sift_range::index_paths::compatible_types(a0, a1)?;
            if tp == 0 {
                return Ok(None);
            }
            let strat = pg::operator_strategy(oi.op_or_result_type, family as u64)? as i32;
            if !fuse_narrow_bound(strat, v, &mut lo, &mut hi) {
                return Ok(None);
            }
        } else if !has_array && tag == TAG_SAOP {
            let oi = query::tail::op_func_info(q);
            if oi.use_or == 0
                || !lead_var(list_first(oi.args).cast(), att)
                || pg::operator_strategy(oi.op_or_result_type, family as u64)? != BT_EQUAL_STRAT
            {
                return Ok(None);
            }
            let arr = list_nth(oi.args, 1);
            if node_tag(arr.cast()) != TAG_CONST {
                return Ok(None);
            }
            let Some(values) = backend::run::constant_array(arr, Some(list_first(oi.args)))? else {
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
pub struct QualSet {
    pub ents: Vec<(u64, *const sift_abi::PgNode)>,
}
impl QualSet {
    fn build(quals: PgListRef<'_, Node>) -> Result<Self, SiftError> {
        let mut ents = Vec::with_capacity(quals.len());
        for q in quals.iter().flatten() {
            let q: *mut sift_abi::PgNode = q.as_ptr().cast();
            let h = backend::sift_range::index_paths::node_hash(q)?;
            ents.push((h, q.cast_const()));
        }
        sift_host::sort::sort_by_key(&mut ents[..], |&(hash, _)| hash);
        Ok(Self { ents })
    }
    fn has(&self, hash: u64, q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
        let lo = self.ents.partition_point(|&(h, _)| h < hash);
        for &(_, node) in self.ents[lo..].iter().take_while(|&&(h, _)| h == hash) {
            if pg_equal(node, q)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn may_union_rs(a_arm: *const sift_abi::PgNode, b_arm: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let info = backend::jstar_fuse::fuse::fuse_arm(a_arm.cast_mut(), b_arm.cast_mut());
    if (info.flags & 3) == 3 {
        return Ok(true); // both look up
    }
    if info.lead_a > 0 && info.lead_a == info.lead_b && info.keys_a > 0 && info.keys_b > 0 {
        return Ok(true);
    }
    let (qa_l, qb_l) = unsafe { (PgListRef::from_raw(info.quals_a.cast()), PgListRef::from_raw(info.quals_b.cast())) };
    let qa = QualSet::build(qa_l)?;
    let qb = QualSet::build(qb_l)?;
    for &(h, q) in &qa.ents {
        if qb.has(h, q)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn fuse_describe_rs(
    arm: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRel,
    is_table: bool,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> Result<(), SiftError> {
    let (lead_att, indexqual, opf) =
        backend::jstar_fuse::fuse::arm_keys(arm, rel.cast(), spec as *mut sift_abi::PgNode, is_table)?;
    if lead_att <= 0 || opf == 0 {
        return Ok(());
    }
    let mut lead: *mut sift_abi::PgNode = ptr::null_mut();
    for q in unsafe { list_iter_ptr::<sift_abi::PgNode>((indexqual).cast()) } {
        let ex = pg::ast_varattnos(q, INDEX_VAR as u64)?;
        if bms_is_member(lead_att - FIRST_LOW_INVALID_HEAP_ATT, ex.cast()) {
            lead = pg_lappend(lead, q)?;
        }
    }
    if !lead.is_null()
        && let Some(spans) = bounded_keys_rs(unsafe { PgListRef::from_raw(lead.cast()) }, lead_att, opf)?
    {
        let mut lo_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let mut hi_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let n = spans.len().min(SIFT_FUSE_MAX_SPANS);
        for (i, &(l, h)) in spans.iter().take(n).enumerate() {
            lo_v[i] = l;
            hi_v[i] = h;
        }
        crate::plan::host::exec::bridge::tail::set_key_spans(
            arm,
            lo_v.as_ptr() as *mut sift_abi::PgNode,
            hi_v.as_ptr() as *mut sift_abi::PgNode,
            n as i64,
        )?;
    }
    Ok(())
}
fn common_quals_from_sets(qsets: &[QualSet]) -> Result<*mut sift_abi::PgNode, SiftError> {
    if qsets.is_empty() {
        return Ok(ptr::null_mut());
    }
    let mut common: *mut sift_abi::PgNode = ptr::null_mut();
    for &(h, q) in &qsets[0].ents {
        let mut all = true;
        for qs in &qsets[1..] {
            if !qs.has(h, q)? {
                all = false;
                break;
            }
        }
        if all {
            common = pg_lappend(common, q.cast_mut())?;
        }
    }
    Ok(common)
}
fn own_quals_from_sets(qset: &QualSet, shared: &QualSet) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut own: *mut sift_abi::PgNode = ptr::null_mut();
    for &(h, q) in &qset.ents {
        if !shared.has(h, q)? {
            own = pg_lappend(own, q.cast_mut())?;
        }
    }
    Ok(own)
}
pub fn fuse_gates_fit_rs(c: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let (cx, same_keys, narms, union_n) = backend::jstar_fuse::fuse::gate_context(c.cast_mut())?;
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let res = (|| -> Result<bool, SiftError> {
        let mut qsets = Vec::with_capacity(narms);
        let mut specs = Vec::with_capacity(narms);
        let mut all_lookup = true;
        for i in 0..narms {
            let (spec, quals, piped) = backend::jstar_fuse::fuse::cohort_arm(c.cast_mut(), i);
            all_lookup &= piped;
            specs.push(spec);
            qsets.push(QualSet::build(unsafe { PgListRef::from_raw(quals.cast()) })?);
        }
        let common = common_quals_from_sets(&qsets)?;
        if narms > 1 && !same_keys && union_n == 0 && common.is_null() && !all_lookup {
            return Ok(false);
        }
        let shared = QualSet::build(unsafe { PgListRef::from_raw(common.cast()) })?;
        for i in 0..narms {
            let own = own_quals_from_sets(&qsets[i], &shared)?;
            if crate::plan::host::exec::bridge::make_clause(cx.cast(), own, specs[i].cast())? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    drop(_old_mcxt);
    let _ = pg_mcxt_delete(cx.cast());
    res
}
pub fn fuse_prep_pass_rs(
    c: *mut sift_abi::PgNode,
    arms: *mut sift_abi::PgNode,
    ps: *mut sift_pg_sys::pg::PlanState,
    cx: *mut sift_abi::HostMemCtx,
    src: *const u8,
    is_part: bool,
    nkeys_out: *mut i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (narms, same_keys) = backend::jstar_fuse::fuse::cohort_info(c);
    let mut qsets = Vec::with_capacity(narms);
    let mut common: *mut sift_abi::PgNode = ptr::null_mut();
    let mut quals: *mut sift_abi::PgList = ptr::null_mut();
    if !same_keys {
        for i in 0..narms {
            let iq = backend::jstar_fuse::fuse::fuse_scan_arm(c, arms, i, is_part);
            qsets.push(QualSet::build(unsafe { PgListRef::from_raw(iq.cast()) })?);
        }
        common = common_quals_from_sets(&qsets)?;
        quals = if !is_part {
            backend::jstar_fuse::fuse::arm_quals(c, src as *mut sift_abi::PgNode, common.cast())?
        } else {
            common.cast()
        };
    }
    let keys = crate::plan::host::exec::bridge::scan_keys(
        ps.cast(),
        cx.cast(),
        src as *mut sift_abi::PgNode,
        quals,
        nkeys_out.cast(),
        u64::from(same_keys),
    )?;
    let shared = if !same_keys { Some(QualSet::build(unsafe { PgListRef::from_raw(common.cast()) })?) } else { None };
    for i in 0..narms {
        let own = if let Some(ref sh) = shared { own_quals_from_sets(&qsets[i], sh)? } else { ptr::null_mut() };
        crate::plan::host::exec::bridge::set_arm_gate(cx.cast(), arms, own, i as i64)?;
    }
    Ok(keys.cast())
}
pub(super) fn json_exc_read_rs(
    typid: u32,
    jsonb_cast: bool,
    payload: &[u8],
    cx: McxtRef<'_>,
    out: *mut sift_abi::PgNode,
) -> Result<u32, SiftError> {
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr()) };
    let res = (|| -> Result<u32, SiftError> {
        let cls_a = backend::sift_range::type_features(None, typid as u64)?;
        let cls = cls_a.class as u32;
        let v = crate::plan::host::exec::bridge::extract_json(
            payload.as_ptr() as *mut sift_abi::PgNode,
            out,
            typid as u64,
            (cls as u64) | (u64::from(jsonb_cast) << 8),
            payload.len() as u64,
        )?;
        Ok(v as u32)
    })();
    drop(_old_mcxt);
    res
}
