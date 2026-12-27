//! Replaces section 1 (fuse lead-key spans, qual sets, gates, pass prep) and
//! section 3 (JSONB exception reading/raising) of `src/host_pg/plan_bridge_qual_fuse.c`.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_host::SiftError;
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};

use super::{
    PB_TAG_SAOP as TAG_SAOP, bms_is_member, list_len, list_nth, node_tag, pg_equal, pg_lappend,
    pg_mcxt_delete, pg_mcxt_switch,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::BT_EQUAL_STRAT;
use crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::plan::consts::INDEX_VAR;
use sift_pg_agg_abi::plan_consts::SIFT_FUSE_MAX_SPANS;
fn int_of_const(e: *const c_void) -> Option<i64> {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return None;
    }
    let ci = query::const_info(e.cast_mut());
    if ci.is_null != 0 {
        return None;
    }
    match ci.typid as u32 {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(ci.integer),
        _ => None,
    }
}

fn lead_var(n: *const c_void, att: i32) -> bool {
    if node_tag(n) != TAG_VAR {
        return false;
    }
    let vi = query::var_info(n.cast_mut());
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
        let tag = node_tag(q);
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
            if !lead_var(a0, att) {
                return Ok(None);
            }
            let tp = backend::sift_range::index_paths::compatible_types(a0, a1)?;
            if tp == 0 {
                return Ok(None);
            }
            let strat = pg_leaf::operator_strategy(oi.op_or_result_type, family as u64)? as i32;
            if !fuse_narrow_bound(strat, v, &mut lo, &mut hi) {
                return Ok(None);
            }
        } else if !has_array && tag == TAG_SAOP {
            let oi = query::tail::op_func_info(q);
            if oi.use_or == 0
                || !lead_var(list_nth(oi.args, 0), att)
                || pg_leaf::operator_strategy(oi.op_or_result_type, family as u64)?
                    != BT_EQUAL_STRAT
            {
                return Ok(None);
            }
            let arr = list_nth(oi.args, 1);
            if node_tag(arr) != TAG_CONST {
                return Ok(None);
            }
            let Some(values) =
                backend::core_ops::tail::constant_array(arr, Some(list_nth(oi.args, 0)))?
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
    pub ents: Vec<(u64, *const c_void)>,
}

impl QualSet {
    fn build(quals: *const sift_abi::PgList) -> Result<Self, SiftError> {
        let n = list_len(quals.cast()) as usize;
        let mut ents = Vec::with_capacity(n);
        for i in 0..n {
            let q = list_nth(quals.cast(), i as i32);
            let h = backend::sift_range::index_paths::node_hash(q)?;
            ents.push((h, q.cast_const()));
        }
        ents.sort_by_key(|&(hash, _)| hash);
        Ok(Self { ents })
    }

    fn has(&self, hash: u64, q: *const c_void) -> Result<bool, SiftError> {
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

pub fn may_union_rs(a_arm: *const c_void, b_arm: *const c_void) -> Result<bool, SiftError> {
    let mut info = backend::jstar_fuse::fuse::FuseArm {
        arm: a_arm.cast_mut(),
        spec: b_arm.cast_mut(),
        ..Default::default()
    };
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
    arm: *mut c_void,
    rel: *mut c_void,
    is_table: bool,
    spec: *const c_void,
) -> Result<(), SiftError> {
    let mut init = backend::jstar_fuse::fuse::ArmKeys::default();

    init.arm = arm;
    init.relation = rel;
    init.spec = spec.cast_mut();
    init.table = u64::from(is_table);
    init.execute()?;
    let lead_att = init.count as i32;
    let indexqual = init.arm;
    let opf = init.valid as u32;
    if lead_att <= 0 || opf == 0 {
        return Ok(());
    }
    let mut lead: *mut c_void = ptr::null_mut();
    for i in 0..list_len(indexqual) {
        let q = list_nth(indexqual, i);
        let ex = pg_leaf::ast_varattnos(q, INDEX_VAR as u64)?;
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

fn common_quals_from_sets(qsets: &[QualSet]) -> Result<*mut c_void, SiftError> {
    if qsets.is_empty() {
        return Ok(ptr::null_mut());
    }
    let mut common: *mut c_void = ptr::null_mut();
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

fn own_quals_from_sets(qset: &QualSet, shared: &QualSet) -> Result<*mut c_void, SiftError> {
    let mut own: *mut c_void = ptr::null_mut();
    for &(h, q) in &qset.ents {
        if !shared.has(h, q)? {
            own = pg_lappend(own, q.cast_mut())?;
        }
    }
    Ok(own)
}

pub fn fuse_gates_fit_rs(c: *const c_void) -> Result<bool, SiftError> {
    let mut ci = backend::jstar_fuse::fuse::GateContext {
        cohort: c.cast_mut(),
        ..Default::default()
    };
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
            let mut cm = backend::jstar_fuse::fuse::GateClause {
                root: cx,
                arm: own,
                clause: specs[i],
                ..Default::default()
            };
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
    c: *mut c_void,
    arms: *mut c_void,
    ps: *mut c_void,
    cx: *mut c_void,
    src: *const c_void,
    is_part: bool,
    nkeys_out: *mut i32,
) -> Result<*mut c_void, SiftError> {
    let mut ci = backend::jstar_fuse::fuse::CohortInfo {
        cohort: c,
        ..Default::default()
    };
    ci.execute()?;
    let narms = ci.count as usize;
    let same_keys = (ci.same_keys & 1) != 0;

    let mut qsets = Vec::with_capacity(narms);
    let mut common: *mut c_void = ptr::null_mut();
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
                relation: src.cast_mut(),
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
        root: ps,
        relation: cx,
        spec: src.cast_mut(),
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
            cohort: cx,
            arm: arms,
            gate: own,
            index: i as i64,
        }
        .execute()?;
    }
    Ok(keys)
}

pub fn json_exc_read_rs(
    typid: u32,
    jsonb_cast: bool,
    payload: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut c_void,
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
