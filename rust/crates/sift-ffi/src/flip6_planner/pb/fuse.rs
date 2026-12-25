//! Replaces section 1 (fuse lead-key spans, qual sets, gates, pass prep) and
//! section 3 (JSONB exception reading/raising) of `src/host_pg/plan_bridge_qual_fuse.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_host::SiftError;
use sift_planner::{fuse_finalize_spans, fuse_narrow_bound};

use super::{
    PBO_CAT_OID, PBO_DATUM_OP, PBO_EXPR_EXTRACT, PBO_MEM, PBO_QUAL_FUSE_PG, PBO_SIFT_PLAN_CALL,
    PBQ_CONST_INFO, PBQ_OP_FUNC_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_OPEXPR,
    TAG_SAOP, TAG_VAR, bms_is_member, list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid,
    pg_equal, pg_lappend, pg_list_op, pg_mcxt_delete, pg_mcxt_switch, pg_palloc, pg_pfree,
};

const INDEX_VAR: u32 = (-3i32) as u32;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;
const BT_EQUAL_STRAT: u64 = 3;
const SIFT_FUSE_MAX_SPANS: usize = 32;
const SAGG_JX_NULL: u32 = 0;
const SAGG_JX_VALUE: u32 = 1;
const SAGG_JX_RAISES: u32 = 2;

fn int_of_const(e: *const c_void) -> Option<i64> {
    if e.is_null() || node_tag(e) != TAG_CONST {
        return None;
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, e.cast_mut());
    if ci.u[1] != 0 {
        return None;
    }
    match ci.u[0] as u32 {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(ci.i[0]),
        _ => None,
    }
}

fn lead_var(n: *const c_void, att: i32) -> bool {
    if node_tag(n) != TAG_VAR {
        return false;
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, n.cast_mut());
    vi.u[0] == INDEX_VAR as u64 && vi.i[0] == att as i64
}

fn bounded_keys_rs(
    quals: *const c_void,
    att: i32,
    family: u32,
) -> Result<Option<Vec<(i64, i64)>>, SiftError> {
    let mut lo = i64::MIN;
    let mut hi = i64::MAX;
    let mut slo = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut shi = [0i64; SIFT_FUSE_MAX_SPANS];
    let mut sn = 0usize;
    let mut has_array = false;

    for i in 0..list_len(quals) {
        let q = list_nth(quals, i);
        let tag = node_tag(q);
        if tag == TAG_OPEXPR {
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, q);
            if list_len(oi.p[0]) != 2 {
                return Ok(None);
            }
            let a0 = list_nth(oi.p[0], 0);
            let a1 = list_nth(oi.p[0], 1);
            let Some(v) = int_of_const(a1) else {
                return Ok(None);
            };
            if !lead_var(a0, att) {
                return Ok(None);
            }
            let tp = super::pb_op2(PBO_SIFT_PLAN_CALL, 65, a0, a1)?;
            if tp.u[0] == 0 {
                return Ok(None);
            }
            let strat = pg_cat_oid(2, oi.u[0], family as u64, 0, 0)? as i32;
            if !fuse_narrow_bound(strat, v, &mut lo, &mut hi) {
                return Ok(None);
            }
        } else if !has_array && tag == TAG_SAOP {
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, q);
            if oi.u[3] == 0
                || !lead_var(list_nth(oi.p[0], 0), att)
                || pg_cat_oid(2, oi.u[0], family as u64, 0, 0)? != BT_EQUAL_STRAT
            {
                return Ok(None);
            }
            let arr = list_nth(oi.p[0], 1);
            if node_tag(arr) != TAG_CONST {
                return Ok(None);
            }
            let mut da = SiftPbLeafArgs::default();
            da.u[0] = 7; // extract fuse array int64 values matching exprType(a0)
            da.p[0] = list_nth(oi.p[0], 0);
            da.p[1] = arr;
            da.p[2] = slo.as_mut_ptr().cast();
            da.p[3] = shi.as_mut_ptr().cast();
            da.u[1] = sn as u64;
            pb_op(PBO_DATUM_OP, &mut da)?;
            if da.u[0] == 0 {
                return Ok(None);
            }
            sn = da.u[1] as usize;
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

#[derive(Clone)]
pub(crate) struct QualSet {
    pub ents: Vec<(u64, *const c_void)>,
}

impl QualSet {
    fn build(quals: *const c_void) -> Result<Self, SiftError> {
        let n = list_len(quals) as usize;
        let mut ents = Vec::with_capacity(n);
        for i in 0..n {
            let q = list_nth(quals, i as i32);
            let h = super::pb_op1(PBO_SIFT_PLAN_CALL, 66, q)?;
            ents.push((h.u[0], q.cast_const()));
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

pub(crate) fn may_union_rs(a_arm: *const c_void, b_arm: *const c_void) -> Result<bool, SiftError> {
    let info = super::pb_op2(PBO_QUAL_FUSE_PG, 0, a_arm.cast_mut(), b_arm.cast_mut())?;
    if (info.u[0] & 3) == 3 {
        return Ok(true); // both look up
    }
    if info.i[0] > 0 && info.i[0] == info.i[1] && info.i[2] > 0 && info.i[3] > 0 {
        return Ok(true);
    }
    let qa = QualSet::build(info.p[0])?;
    let qb = QualSet::build(info.p[1])?;
    for &(h, q) in &qa.ents {
        if qb.has(h, q)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn fuse_describe_rs(
    arm: *mut c_void,
    rel: *mut c_void,
    is_table: bool,
    spec: *const c_void,
) -> Result<(), SiftError> {
    let mut init = SiftPbLeafArgs::default();
    init.u[0] = 1; // set arm->spec, lead_att, quals, jsonqual, may_union=pb_may_union; return (lead_att, indexqual, opf)
    init.p[0] = arm;
    init.p[1] = rel;
    init.p[2] = spec.cast_mut();
    init.u[1] = u64::from(is_table);
    pb_op(PBO_QUAL_FUSE_PG, &mut init)?;
    let lead_att = init.i[0] as i32;
    let indexqual = init.p[0];
    let opf = init.u[0] as u32;
    if lead_att <= 0 || opf == 0 {
        return Ok(());
    }
    let mut lead: *mut c_void = ptr::null_mut();
    for i in 0..list_len(indexqual) {
        let q = list_nth(indexqual, i);
        let mut ex = SiftPbLeafArgs::default();
        ex.u[0] = 1; // pull_varattnos(q, INDEX_VAR, &atts)
        ex.p[0] = q;
        ex.u[1] = INDEX_VAR as u64;
        pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
        if bms_is_member(lead_att - FIRST_LOW_INVALID_HEAP_ATT, ex.p[0]) {
            lead = pg_lappend(lead, q)?;
        }
    }
    if !lead.is_null()
        && let Some(spans) = bounded_keys_rs(lead, lead_att, opf)?
    {
        let mut lo_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let mut hi_v = [0i64; SIFT_FUSE_MAX_SPANS];
        let n = spans.len().min(SIFT_FUSE_MAX_SPANS);
        for (i, &(l, h)) in spans.iter().take(n).enumerate() {
            lo_v[i] = l;
            hi_v[i] = h;
        }
        let mut wr = SiftPbLeafArgs::default();
        wr.u[0] = 2; // write arm->key_set
        wr.p[0] = arm;
        wr.p[1] = lo_v.as_ptr().cast_mut().cast();
        wr.p[2] = hi_v.as_ptr().cast_mut().cast();
        wr.i[0] = n as i64;
        pb_op(PBO_QUAL_FUSE_PG, &mut wr)?;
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

pub(crate) fn fuse_gates_fit_rs(c: *const c_void) -> Result<bool, SiftError> {
    let ci = super::pb_op1(PBO_QUAL_FUSE_PG, 11, c.cast_mut())?;
    let cx = ci.p[0];
    let old = pg_mcxt_switch(cx)?;
    let narms = ci.i[0] as usize;
    let same_keys = (ci.u[0] & 1) != 0;
    let union_n = ci.i[1] as usize;

    let res = (|| -> Result<bool, SiftError> {
        let mut qsets = Vec::with_capacity(narms);
        let mut specs = Vec::with_capacity(narms);
        let mut all_lookup = true;
        for i in 0..narms {
            let mut ai = SiftPbLeafArgs::default();
            ai.u[0] = 12; // read cohort->arms[i]: (spec, indexqual, looks_up)
            ai.p[0] = c.cast_mut();
            ai.i[0] = i as i64;
            pb_op(PBO_QUAL_FUSE_PG, &mut ai)?;
            all_lookup &= ai.u[0] != 0;
            specs.push(ai.p[0]);
            qsets.push(QualSet::build(ai.p[1])?);
        }
        let common = common_quals_from_sets(&qsets)?;
        if narms > 1 && !same_keys && union_n == 0 && common.is_null() && !all_lookup {
            return Ok(false);
        }
        let shared = QualSet::build(common)?;
        for i in 0..narms {
            let own = own_quals_from_sets(&qsets[i], &shared)?;
            let cm = super::pb_op3(PBO_QUAL_FUSE_PG, 13, cx, own, specs[i])?;
            if cm.u[0] == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    let _ = pg_mcxt_switch(old);
    let _ = pg_mcxt_delete(cx);
    res
}

pub(crate) fn fuse_prep_pass_rs(
    c: *mut c_void,
    arms: *mut c_void,
    ps: *mut c_void,
    cx: *mut c_void,
    src: *const c_void,
    is_part: bool,
    nkeys_out: *mut i32,
) -> Result<*mut c_void, SiftError> {
    let ci = super::pb_op1(PBO_QUAL_FUSE_PG, 14, c)?;
    let narms = ci.i[0] as usize;
    let same_keys = (ci.u[0] & 1) != 0;

    let mut qsets = Vec::with_capacity(narms);
    let mut common: *mut c_void = ptr::null_mut();
    let mut quals: *mut c_void = ptr::null_mut();
    if !same_keys {
        for i in 0..narms {
            let mut qi = SiftPbLeafArgs::default();
            qi.u[0] = 15; // read indexqual of cohort->arms[i] or arms[i].spec
            qi.p[0] = c;
            qi.p[1] = arms;
            qi.i[0] = i as i64;
            qi.u[1] = u64::from(is_part);
            pb_op(PBO_QUAL_FUSE_PG, &mut qi)?;
            qsets.push(QualSet::build(qi.p[0])?);
        }
        common = common_quals_from_sets(&qsets)?;
        if !is_part {
            let uq = super::pb_op3(PBO_QUAL_FUSE_PG, 16, c, src.cast_mut(), common)?;
            quals = uq.p[0];
        } else {
            quals = common;
        }
    }
    let ks = super::pb_op_run(
        PBO_QUAL_FUSE_PG,
        SiftPbLeafArgs {
            u: [17, u64::from(same_keys), 0, 0, 0, 0, 0, 0],
            p: [
                ps,
                cx,
                src.cast_mut(),
                quals,
                nkeys_out.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            ..Default::default()
        },
    )?;
    let keys = ks.p[0];

    let shared = if !same_keys {
        Some(QualSet::build(common)?)
    } else {
        None
    };
    for i in 0..narms {
        let own = if let Some(ref sh) = shared {
            own_quals_from_sets(&qsets[i], sh)?
        } else {
            ptr::null_mut()
        };
        let _bg = super::pb_op_run(
            PBO_QUAL_FUSE_PG,
            SiftPbLeafArgs {
                u: [18, 0, 0, 0, 0, 0, 0, 0],
                p: [
                    cx,
                    arms,
                    own,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [i as i64, 0, 0, 0],
                ..Default::default()
            },
        )?;
    }
    Ok(keys)
}

pub(crate) fn json_exc_read_rs(
    typid: u32,
    jsonb_cast: bool,
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
    out: *mut c_void,
) -> Result<u32, SiftError> {
    let old = pg_mcxt_switch(cx)?;
    let res = (|| -> Result<u32, SiftError> {
        let mut cls_a = SiftPbLeafArgs::default();
        cls_a.u[0] = 21;
        cls_a.u[1] = typid as u64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut cls_a)?;
        let cls = cls_a.u[0] as u32;
        let mut ja = SiftPbLeafArgs::default();
        ja.u[0] = 8; // jsonb_exc_read_leaf(typid, cls, jsonb_cast, payload, len, out)
        ja.u[1] = typid as u64;
        ja.u[2] = (cls as u64) | (u64::from(jsonb_cast) << 8);
        ja.u[3] = len as u64;
        ja.p[0] = payload.cast_mut().cast();
        ja.p[1] = out;
        pb_op(PBO_QUAL_FUSE_PG, &mut ja)?;
        Ok(ja.u[0] as u32)
    })();
    let _ = pg_mcxt_switch(old);
    res
}
