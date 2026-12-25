//! Safe-Rust aggregate FILTER clause compiler for `src/agg/plan/filter.c`.

use super::host::*;

/// Extension ops in `filter.c`.
pub const FL_EXT_PLAN_OP: u32 = 1;

pub const FL_OP_FILTER_QUAL: i32 = 2;
pub const FL_OP_BOOL_COMPARE_JSON: i32 = 3;
pub const FL_OP_UNNEST_TEST_QUAL: i32 = 4;
pub const FL_OP_MEMBERS_QUAL_PARTS: i32 = 5;
pub const FL_OP_DERIVED_QUAL: i32 = 6;
pub const FL_OP_INDEX_QUAL: i32 = 7;
pub const FL_OP_SET_IN_FILTER: i32 = 8;
pub const FL_OP_VATT_FLAGS: i32 = 9;
pub const FL_OP_HAS_TESTS: i32 = 10;
pub const FL_OP_SNAP_SAVE: i32 = 11;
pub const FL_OP_SNAP_RESTORE: i32 = 12;

fn bool_compare<H: PlanTailHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    let isn = h.pg(PT_OP_EXPR, c, 0, 0, PT_EX_IS_NOT)?;
    let negated = isn[0] != 0;
    let mut arg = if negated { isn[1] } else { c };
    if h.expr_type_info(arg)?.0 == PT_OID_BOOL
        && h.tag(arg)? != PT_TAG_VAR
        && h.ext(FL_EXT_PLAN_OP, arg, 0, 0, FL_OP_UNNEST_TEST_QUAL, &[], &[])?[0] == 0
    {
        arg = h.ext(FL_EXT_PLAN_OP, arg, 0, 0, FL_OP_BOOL_COMPARE_JSON, &[], &[])?[0];
    }
    if h.tag(arg)? != PT_TAG_VAR || h.var_info(arg)?.vartype != PT_OID_BOOL {
        return Ok(c);
    }
    let bconst = h.pg(PT_OP_BUILD, u64::from(!negated), 0, 0, PT_BLD_CONST_BOOL)?[0];
    Ok(h.pg(PT_OP_BUILD, PT_OID_BOOL_EQ_OP, arg, bconst, PT_BLD_OPCLAUSE)?[0])
}

fn truth_compare<H: PlanTailHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    if h.tag(c)? != PT_TAG_BOOLTEST {
        return Ok(c);
    }
    let bt = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_BOOLTEST)?;
    let (btype, op_node) = (bt[0], bt[1]);
    if h.tag(op_node)? != PT_TAG_OP {
        return Ok(c);
    }
    let op = h.op_info(op_node)?;
    if h.list_len(op.args)? != 2 || h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_PROPS)?[0] == 0 {
        return Ok(c);
    }
    let has = btype == PT_BT_IS_TRUE || btype == PT_BT_IS_NOT_FALSE;
    let negator = if has {
        PT_OID_INVALID
    } else {
        h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[0]
    };
    if !has && negator == PT_OID_INVALID {
        return Ok(c);
    }
    let a0 = h.list_nth(op.args, 0)?;
    let a1 = h.list_nth(op.args, 1)?;
    let (x, k) = if h.tag(a0)? == PT_TAG_CONST {
        (a1, a0)
    } else {
        (a0, a1)
    };
    if h.tag(x)? != PT_TAG_VAR || h.tag(k)? != PT_TAG_CONST || h.const_info(k)?.isnull {
        return Ok(c);
    }
    let xv = h.var_info(x)?;
    if xv.varattno <= 0
        || h.ext(
            FL_EXT_PLAN_OP,
            xv.varattno as u64,
            0,
            0,
            FL_OP_VATT_FLAGS,
            &[],
            &[],
        )?[0]
            != 0
    {
        return Ok(c);
    }
    let test = if has {
        op_node
    } else {
        h.pg(
            PT_OP_BUILD,
            (negator & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32),
            a0,
            a1,
            PT_BLD_OPCLAUSE,
        )?[0]
    };
    if btype == PT_BT_IS_TRUE || btype == PT_BT_IS_FALSE {
        return Ok(test);
    }
    let null = h.pg(PT_OP_BUILD, PT_NT_IS_NULL, x, 0, PT_BLD_NULLTEST)?[0];
    let pair = h.list_make2(test, null)?;
    Ok(h.pg(PT_OP_BUILD, PT_BOOL_OR, pair, 0, PT_BLD_BOOL)?[0])
}

fn truth_distribute<H: PlanTailHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    if h.tag(c)? != PT_TAG_BOOLTEST {
        return Ok(c);
    }
    let bt = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_BOOLTEST)?;
    let (btype, arg) = (bt[0], bt[1]);
    if btype == PT_BT_IS_UNKNOWN || btype == PT_BT_IS_NOT_UNKNOWN || h.tag(arg)? != PT_TAG_BOOL {
        return Ok(c);
    }
    let bi = h.pg(PT_OP_NODE_GET, arg, 0, 0, PT_NG_BOOL)?;
    if bi[0] != PT_BOOL_AND && bi[0] != PT_BOOL_OR {
        return Ok(c);
    }
    let swaps = btype == PT_BT_IS_NOT_TRUE || btype == PT_BT_IS_FALSE;
    let mut arms = 0u64;
    for arm in h.list_collect(bi[1])? {
        let t = h.pg(PT_OP_BUILD, btype, arm, 0, PT_BLD_BOOLTEST)?[0];
        let dt = truth_distribute(h, t)?;
        arms = h.lappend(arms, dt)?;
    }
    let out_op = if (bi[0] == PT_BOOL_AND) != swaps {
        PT_BOOL_AND
    } else {
        PT_BOOL_OR
    };
    Ok(h.pg(PT_OP_BUILD, out_op, arms, 0, PT_BLD_BOOL)?[0])
}

fn case_const_compare<H: PlanTailHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    if h.tag(c)? != PT_TAG_OP {
        return Ok(c);
    }
    let op = h.op_info(c)?;
    if h.list_len(op.args)? != 2
        || op.resulttype != PT_OID_BOOL
        || h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_PROPS)?[0] == 0
    {
        return Ok(c);
    }
    let a0 = h.list_nth(op.args, 0)?;
    let a1 = h.list_nth(op.args, 1)?;
    let (ce, k, swapped) = if h.tag(a0)? == PT_TAG_CASE && h.tag(a1)? == PT_TAG_CONST {
        (a0, a1, false)
    } else if h.tag(a0)? == PT_TAG_CONST && h.tag(a1)? == PT_TAG_CASE {
        (a1, a0, true)
    } else {
        return Ok(c);
    };
    let ki = h.const_info(k)?;
    let ci = h.pg(PT_OP_NODE_GET, ce, 0, 0, PT_NG_CASE)?;
    if ki.isnull || ci[0] != 0 || h.list_len(ci[1])? != 1 {
        return Ok(c);
    }
    let cw = h.pg(PT_OP_NODE_GET, h.list_nth(ci[1], 0)?, 0, 0, PT_NG_CASEWHEN)?;
    if h.tag(cw[1])? != PT_TAG_CONST {
        return Ok(c);
    }
    let cthen = h.const_info(cw[1])?;
    if cthen.isnull || (ci[2] != 0 && h.tag(ci[2])? != PT_TAG_CONST) {
        return Ok(c);
    }
    let funcid = if op.opfuncid != PT_OID_INVALID {
        op.opfuncid
    } else {
        h.pg(PT_OP_EXPR, op.opno, 0, 0, PT_EX_OP_META)?[2]
    };
    if funcid == PT_OID_INVALID {
        return Ok(c);
    }
    let fp = h.pg(PT_OP_EXPR, funcid, 0, 0, PT_EX_FUNC_PROPS)?;
    if fp[0] != 1 || fp[1] == 0 {
        return Ok(c);
    }
    let fc_pack = (funcid & 0xFFFF_FFFF) | ((op.inputcollid & 0xFFFF_FFFF) << 32);
    let (lt, rt) = if swapped {
        (ki.value, cthen.value)
    } else {
        (cthen.value, ki.value)
    };
    if h.pg(PT_OP_EXPR, fc_pack, lt, rt, PT_EX_CALL2_BOOL)?[0] == 0 {
        return Ok(c);
    }
    if ci[2] != 0 {
        let celse = h.const_info(ci[2])?;
        if !celse.isnull {
            let (le, re) = if swapped {
                (ki.value, celse.value)
            } else {
                (celse.value, ki.value)
            };
            if h.pg(PT_OP_EXPR, fc_pack, le, re, PT_EX_CALL2_BOOL)?[0] != 0 {
                return Ok(c);
            }
        }
    }
    Ok(cw[0])
}

fn members_qual<H: PlanTailHost>(h: &H, c: u64) -> Result<u64, H::Error> {
    let r = h.ext(FL_EXT_PLAN_OP, c, 0, 0, FL_OP_MEMBERS_QUAL_PARTS, &[], &[])?;
    let (mut quals, rest, tests) = (r[0], r[1], r[2]);
    if quals == 0 || (rest != 0 && tests == 0) {
        return Ok(0);
    }
    for t in h.list_collect(tests)? {
        let q = h.ext(FL_EXT_PLAN_OP, t, 0, 0, FL_OP_FILTER_QUAL, &[], &[])?[0];
        if q == 0 {
            return Ok(0);
        }
        quals = h.lappend(quals, q)?;
    }
    h.ands_explicit(quals)
}

fn bool_qual<H: PlanTailHost>(h: &H, b: u64) -> Result<u64, H::Error> {
    let bi = h.pg(PT_OP_NODE_GET, b, 0, 0, PT_NG_BOOL)?;
    let mut arms = 0u64;
    for arm in h.list_collect(bi[1])? {
        let q = conjunct_qual(h, arm)?;
        if q == 0 {
            return Ok(0);
        }
        arms = h.lappend(arms, q)?;
    }
    Ok(h.pg(PT_OP_BUILD, bi[0], arms, 0, PT_BLD_BOOL)?[0])
}

fn conjunct_qual<H: PlanTailHost>(h: &H, conjunct: u64) -> Result<u64, H::Error> {
    let c0 = bool_compare(h, conjunct)?;
    let c1 = truth_compare(h, c0)?;
    let c = case_const_compare(h, c1)?;
    let q = h.ext(FL_EXT_PLAN_OP, c, 0, 0, FL_OP_UNNEST_TEST_QUAL, &[], &[])?[0];
    if q != 0 {
        return Ok(q);
    }
    let mq = members_qual(h, c)?;
    if mq != 0 {
        return Ok(mq);
    }
    if h.tag(c)? == PT_TAG_BOOL {
        let op = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_BOOL)?[0];
        if op == PT_BOOL_AND || op == PT_BOOL_OR {
            return bool_qual(h, c);
        }
    }
    Ok(h.ext(FL_EXT_PLAN_OP, c, 0, 0, FL_OP_FILTER_QUAL, &[], &[])?[0])
}

fn has_var_flag<H: PlanTailHost>(h: &H, n: u64, slot: usize) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(false);
    }
    if h.tag(n)? == PT_TAG_VAR {
        let v = h.var_info(n)?;
        return Ok(h.ext(
            FL_EXT_PLAN_OP,
            v.varattno as i64 as u64,
            v.varno as u64,
            0,
            FL_OP_VATT_FLAGS,
            &[],
            &[],
        )?[slot]
            != 0);
    }
    for k in h.walk_children(n, 0, 0)? {
        if has_var_flag(h, k, slot)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn flat_or_ok<H: PlanTailHost>(h: &H, n: u64, in_or: bool) -> Result<bool, H::Error> {
    if n == 0 || h.tag(n)? != PT_TAG_BOOL {
        return Ok(true);
    }
    let bi = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_BOOL)?;
    let mut ok = bi[0] == PT_BOOL_OR || (!in_or && bi[0] == PT_BOOL_AND);
    let next_or = in_or || bi[0] == PT_BOOL_OR;
    for arm in h.list_collect(bi[1])? {
        ok &= flat_or_ok(h, arm, next_or)?;
    }
    Ok(ok)
}

/// Entrypoint for `sift_agg_tests_bool_qual`.
pub fn run_tests_bool_qual<H: PlanTailHost>(h: &H, clause: u64) -> Result<u64, H::Error> {
    if h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_HAS_TESTS, &[], &[])?[0] == 0 {
        return Ok(0);
    }
    let c = truth_distribute(h, clause)?;
    if h.tag(c)? != PT_TAG_BOOL {
        return Ok(0);
    }
    let op = h.pg(PT_OP_NODE_GET, c, 0, 0, PT_NG_BOOL)?[0];
    if op != PT_BOOL_AND && op != PT_BOOL_OR {
        return Ok(0);
    }
    let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SNAP_SAVE, &[], &[])?;
    let _ = h.ext(FL_EXT_PLAN_OP, 1, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
    let q = bool_qual(h, c)?;
    let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
    if q == 0 || !has_var_flag(h, q, 2)? || !flat_or_ok(h, q, false)? {
        let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SNAP_RESTORE, &[], &[])?;
        return Ok(0);
    }
    Ok(q)
}

/// Entrypoint for `native_filter_quals`.
pub fn run_native_filter_quals<H: PlanTailHost>(h: &H, filter: u64) -> Result<u64, H::Error> {
    let _ = h.ext(FL_EXT_PLAN_OP, 1, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
    if h.tag(filter)? == PT_TAG_BOOL {
        let op = h.pg(PT_OP_NODE_GET, filter, 0, 0, PT_NG_BOOL)?[0];
        if op == PT_BOOL_AND || op == PT_BOOL_OR {
            let whole = h.ext(FL_EXT_PLAN_OP, filter, 0, 0, FL_OP_INDEX_QUAL, &[], &[])?[0];
            if whole != 0 {
                let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
                return h.list_make1(whole);
            }
        }
    }
    let mut quals = 0u64;
    let conjs = h.pg(PT_OP_EXPR, filter, 0, 0, PT_EX_CONJUNCTS)?[0];
    for conjunct in h.list_collect(conjs)? {
        let mut q = conjunct_qual(h, conjunct)?;
        let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
        if q == 0 {
            let leaked = h.pg(PT_OP_EXPR, conjunct, 0, 0, PT_EX_MISC_CONTAINS)?[0] != 0;
            if !leaked && !has_var_flag(h, conjunct, 1)? {
                q = h.ext(FL_EXT_PLAN_OP, conjunct, 0, 0, FL_OP_DERIVED_QUAL, &[], &[])?[0];
            }
        }
        let _ = h.ext(FL_EXT_PLAN_OP, 1, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
        if q == 0 {
            quals = 0;
            break;
        }
        let qc = h.pg(PT_OP_EXPR, q, 0, 0, PT_EX_CONJUNCTS)?[0];
        quals = h.list_concat(quals, qc)?;
    }
    let _ = h.ext(FL_EXT_PLAN_OP, 0, 0, 0, FL_OP_SET_IN_FILTER, &[], &[])?;
    Ok(quals)
}
