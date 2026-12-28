use super::PB_TAG_SAOP as TAG_SAOP;
use super::backend;
use super::backend::query;
use super::{
    bms_is_member, list_len, list_nth, node_tag, pg_equal, pg_lappend, pg_mcxt_delete,
    pg_mcxt_switch,
};
use crate::plan::consts::{
    BT_EQUAL_STRAT, FIRST_LOW_INVALID_HEAP_ATT, INDEX_VAR, TAG_CONST, TAG_OPEXPR, TAG_VAR,
};
use crate::plan::host::pg;
use core::ffi::c_char;
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};
fn int_of_const(e: *const sift_abi::PgNode) -> Option<i64> {
    if e.is_null() || node_tag(e.cast()) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(e.cast_mut().cast());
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
    let vi = query::var_info(n.cast_mut().cast());
    vi.varno == INDEX_VAR as u64 && vi.attno == att as i64
}
fn bounded_keys_rs(
    quals: *const sift_abi::PgList,
    att: i32,
    family: u32,
) -> Result<Option<Vec<(i64, i64)>>, SiftError> {
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;
    let mut slo = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut shi = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut sn = 0usize;
    let mut has_array = false;
    for i in 0..list_len(quals.cast()) {
        let q = list_nth(quals.cast(), i);
        let tag = node_tag(q.cast());
        if tag == TAG_OPEXPR {
            let oi = query::tail::op_func_info(q);
            if list_len(oi.args) != 2 {
                return Ok(None);
            }
            let a0 = list_nth(oi.args, 0);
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
                || !lead_var(list_nth(oi.args, 0).cast(), att)
                || pg::operator_strategy(oi.op_or_result_type, family as u64)? != BT_EQUAL_STRAT
            {
                return Ok(None);
            }
            let arr = list_nth(oi.args, 1);
            if node_tag(arr.cast()) != TAG_CONST {
                return Ok(None);
            }
            let Some(values) = backend::run::tail::constant_array(arr, Some(list_nth(oi.args, 0)))?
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
pub struct QualSet {
    pub ents: Vec<(u64, *const sift_abi::PgNode)>,
}
impl QualSet {
    fn build(quals: *const sift_abi::PgList) -> Result<Self, SiftError> {
        let n = list_len(quals.cast()) as usize;
        let mut ents = Vec::with_capacity(n);
        for i in 0..n {
            let q = list_nth(quals.cast(), i as i32);
            let h = backend::sift_range::index_paths::node_hash(q.cast())?;
            ents.push((h, q.cast_const()));
        }
        sift_host::sort::sort_by_key(&mut ents[..], |&(hash, _)| hash);
        Ok(Self { ents })
    }
    fn has(&self, hash: u64, q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
        let mut lo = self.ents.partition_point(|&(h, _)| h < hash);
        while lo < self.ents.len() && self.ents[lo].0 == hash {
            if pg_equal(self.ents[lo].1, q)? {
                return Ok(true);
            }
            lo += 1;
        }
        Ok(false)
    }
}
pub fn may_union_rs(
    a_arm: *const sift_abi::PgNode,
    b_arm: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut info = sift_pg_base::req!(backend::jstar_fuse::fuse::FuseArm; arm: a_arm.cast_mut(), spec: b_arm.cast_mut());
    info.execute()?;
    if (info.flags & 3) == 3 {
        return Ok(true); // both look up
    }
    if info.count > 0 && info.count == info.keys && info.columns > 0 && info.groups > 0 {
        return Ok(true);
    }
    let qa = QualSet::build(info.arm.cast())?;
    let qb = QualSet::build(info.spec.cast())?;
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
    let mut init = backend::jstar_fuse::fuse::ArmKeys::default();
    init.arm = arm;
    init.relation = rel.cast();
    init.spec = spec.cast_mut().cast();
    init.table = u64::from(is_table);
    init.execute()?;
    let lead_att = init.count as i32;
    let indexqual = init.arm;
    let opf = init.valid as u32;
    if lead_att <= 0 || opf == 0 {
        return Ok(());
    }
    let mut lead: *mut sift_abi::PgNode = ptr::null_mut();
    for i in 0..list_len(indexqual.cast()) {
        let q = list_nth(indexqual.cast(), i);
        let ex = pg::ast_varattnos(q, INDEX_VAR as u64)?;
        if bms_is_member(lead_att - FIRST_LOW_INVALID_HEAP_ATT, ex.cast()) {
            lead = pg_lappend(lead, q)?;
        }
    }
    if !lead.is_null()
        && let Some(spans) = bounded_keys_rs(lead.cast(), lead_att, opf)?
    {
        let mut lo_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let mut hi_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let n = spans.len().min(SIFT_FUSE_MAX_SPANS);
        for (i, &(l, h)) in spans.iter().take(n).enumerate() {
            lo_v[i] = l;
            hi_v[i] = h;
        }
        let mut wr = backend::jstar_fuse::fuse::KeySpans::default();
        wr.arm = arm;
        wr.keys = lo_v.as_ptr().cast_mut().cast();
        wr.spans = hi_v.as_ptr().cast_mut().cast();
        wr.count = n as i64;
        wr.execute()?;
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
fn own_quals_from_sets(
    qset: &QualSet,
    shared: &QualSet,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut own: *mut sift_abi::PgNode = ptr::null_mut();
    for &(h, q) in &qset.ents {
        if !shared.has(h, q)? {
            own = pg_lappend(own, q.cast_mut())?;
        }
    }
    Ok(own)
}
pub fn fuse_gates_fit_rs(c: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let mut ci = sift_pg_base::req!(backend::jstar_fuse::fuse::GateContext; cohort: c.cast_mut());
    ci.execute()?;
    let cx = ci.cohort;
    let old = pg_mcxt_switch(cx.cast())?;
    let narms = ci.count as usize;
    let same_keys = (ci.same_keys & 1) != 0;
    let union_n = ci.keys as usize;
    let res = (|| -> Result<bool, SiftError> {
        let mut qsets = Vec::with_capacity(narms);
        let mut specs = Vec::with_capacity(narms);
        let mut all_lookup = true;
        for i in 0..narms {
            let mut ai = backend::jstar_fuse::fuse::CohortArm::default();
            ai.cohort = c.cast_mut();
            ai.index = i as i64;
            ai.execute()?;
            all_lookup &= ai.flags != 0;
            specs.push(ai.cohort);
            qsets.push(QualSet::build(ai.quals)?);
        }
        let common = common_quals_from_sets(&qsets)?;
        if narms > 1 && !same_keys && union_n == 0 && common.is_null() && !all_lookup {
            return Ok(false);
        }
        let shared = QualSet::build(common.cast())?;
        for i in 0..narms {
            let own = own_quals_from_sets(&qsets[i], &shared)?;
            let mut cm = sift_pg_base::req!(backend::jstar_fuse::fuse::GateClause; root: cx.cast(), arm: own, clause: specs[i].cast());
            cm.execute()?;
            if cm.accepted == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    let _ = pg_mcxt_switch(old);
    let _ = pg_mcxt_delete(cx.cast());
    res
}
pub fn fuse_prep_pass_rs(
    c: *mut sift_abi::PgNode,
    arms: *mut sift_abi::PgNode,
    ps: *mut sift_abi::handles::PlanState,
    cx: *mut sift_abi::HostMemCtx,
    src: *const u8,
    is_part: bool,
    nkeys_out: *mut i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ci = sift_pg_base::req!(backend::jstar_fuse::fuse::CohortInfo; cohort: c);
    ci.execute()?;
    let narms = ci.count as usize;
    let same_keys = (ci.same_keys & 1) != 0;
    let mut qsets = Vec::with_capacity(narms);
    let mut common: *mut sift_abi::PgNode = ptr::null_mut();
    let mut quals: *mut sift_abi::PgList = ptr::null_mut();
    if !same_keys {
        for i in 0..narms {
            let mut qi = backend::jstar_fuse::fuse::FuseScanArm::default();
            qi.arm = c;
            qi.spec = arms;
            qi.index = i as i64;
            qi.scan = u64::from(is_part);
            qi.execute()?;
            qsets.push(QualSet::build(qi.arm.cast())?);
        }
        common = common_quals_from_sets(&qsets)?;
        if !is_part {
            let mut uq = backend::jstar_fuse::fuse::ArmQuals {
                cohort: c,
                relation: src.cast_mut().cast(),
                quals: common.cast(),
            };
            uq.execute()?;
            quals = uq.cohort.cast();
        } else {
            quals = common.cast();
        }
    }
    let mut ks = backend::jstar_fuse::fuse::ScanKeys {
        same_keys: u64::from(same_keys),
        root: ps.cast(),
        relation: cx.cast(),
        spec: src.cast_mut().cast(),
        keys: quals,
        quals: nkeys_out.cast(),
    };
    ks.execute()?;
    let keys = ks.root;
    let shared = if !same_keys {
        Some(QualSet::build(common.cast())?)
    } else {
        None
    };
    for i in 0..narms {
        let own = if let Some(ref sh) = shared {
            own_quals_from_sets(&qsets[i], sh)?
        } else {
            ptr::null_mut()
        };
        backend::jstar_fuse::fuse::ArmGate {
            cohort: cx.cast(),
            arm: arms,
            gate: own,
            index: i as i64,
        }
        .execute()?;
    }
    Ok(keys.cast())
}
pub fn json_exc_read_rs(
    typid: u32,
    jsonb_cast: bool,
    payload: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut sift_abi::PgNode,
) -> Result<u32, SiftError> {
    let old = pg_mcxt_switch(cx)?;
    let res = (|| -> Result<u32, SiftError> {
        let cls_a = backend::sift_range::type_features(None, typid as u64)?;
        let cls = cls_a.class as u32;
        let mut ja = backend::jstar_fuse::fuse::ExtractJson::default();
        ja.type_id = typid as u64;
        ja.column = (cls as u64) | (u64::from(jsonb_cast) << 8);
        ja.flags = len as u64;
        ja.source = payload.cast_mut().cast();
        ja.output = out;
        ja.execute()?;
        Ok(ja.value as u32)
    })();
    let _ = pg_mcxt_switch(old);
    res
}
