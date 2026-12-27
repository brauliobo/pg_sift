//! Safe Rust `vars_mutator` & `presence_of` / `presence_test` rewrite driver
//! (`src/agg/qual/jsonb.c`).

use sift_host::SiftError;

use crate::jsonb_qual::{
    JQ_MODE_PRESENCE_EXPR, JQ_MODE_PRESENCE_MEMBER, JQ_MODE_READ, JQ_MODE_TYPEOF_LEAF,
    JQ_RES_EXISTS_ALL, JQ_RES_EXISTS_ANY, JqHost, JqNodeId, jq_eval,
};
use crate::jsonb_rules::{
    JQ_BT_IS_FALSE, JQ_BT_IS_NOT_TRUE, JQ_BT_IS_TRUE, JQ_JMEMBER_VATT, JQ_JTYPE_VATT, JQ_OID_BOOL,
    JQ_OID_TEXT, JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL, JQ_PRES_ACT_CONST_FALSE,
    JQ_PRES_ACT_CONST_TRUE, JQ_PRES_ACT_DOC_IS_NOT_NULL, JQ_PRES_ACT_DOC_IS_NULL,
    JQ_PRES_ACT_OR_DOC_IS_NULL, JQ_PRES_ACT_RETURN_PRES, jsonb_presence_action, jsonb_vars_vatt_ok,
};

/// Mutator state passed by value across each node step.
#[derive(Copy, Clone, Debug, Default)]
pub struct JqVarsFlags {
    pub values: bool,
    pub truth: bool,
    pub presence: bool,
    pub guarded: bool,
    pub has_member: bool,
}

/// Inspected mutator-level node summary.
#[derive(Copy, Clone, Debug, Default)]
pub struct JqMutNodeInfo {
    pub is_booltest: bool,
    pub bt_type: u8,
    pub is_not: bool,
    pub is_case: bool,
    pub is_coalesce: bool,
    pub is_truth_container: bool,
    pub child0: JqNodeId,
}

/// Safe host trait for PG expression rewriting inside `sift_agg_json_vars`.
pub trait JqVarsHost: JqHost {
    fn mut_info(&mut self, n: JqNodeId) -> Result<JqMutNodeInfo, SiftError>;
    fn read_vatt_col(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError>;
    fn member_vatt(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError>;
    fn has_unguarded_member(&mut self, id: i32) -> Result<bool, SiftError>;
    fn mark_unguarded_member(&mut self, id: i32) -> Result<(), SiftError>;
    fn make_var(&mut self, vatt: i32, typid: u32, orig: JqNodeId) -> Result<JqNodeId, SiftError>;
    fn unhandled_map_cast(&mut self, n: JqNodeId) -> Result<bool, SiftError>;
    fn copy_node(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError>;
    fn null_test_folded(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError>;
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError>;
    fn doc_nullable(&mut self, doc: JqNodeId) -> Result<bool, SiftError>;
    fn build_presence_keys(
        &mut self,
        doc: JqNodeId,
        keys: &[Vec<u8>],
        kind: u8,
        use_member: bool,
        empty: bool,
    ) -> Result<(JqNodeId, bool, bool), SiftError>;
    fn build_presence_act(
        &mut self,
        act: u8,
        pres: JqNodeId,
        doc: JqNodeId,
    ) -> Result<JqNodeId, SiftError>;
    fn try_contains(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError>;
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError>;
    fn mutate_coalesce(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError>;
    fn mutate_children(
        &mut self,
        n: JqNodeId,
        child_truth: bool,
        guarded: bool,
    ) -> Result<JqNodeId, SiftError>;
}

fn try_presence_of<H: JqVarsHost>(
    h: &mut H,
    e: JqNodeId,
    use_member: bool,
) -> Result<Option<(JqNodeId, JqNodeId, bool, bool)>, SiftError> {
    let mode = if use_member {
        JQ_MODE_PRESENCE_MEMBER
    } else {
        JQ_MODE_PRESENCE_EXPR
    };
    let Some(p) = jq_eval(h, mode, 0, e)? else {
        return Ok(None);
    };
    let kind_tag = if p.kind == JQ_RES_EXISTS_ANY {
        1
    } else if p.kind == JQ_RES_EXISTS_ALL {
        2
    } else {
        0
    };
    let (node, is_const, const_val) =
        h.build_presence_keys(p.doc, &p.keys, kind_tag, use_member, p.empty_keys)?;
    if node.0 == 0 {
        return Ok(None);
    }
    Ok(Some((node, p.doc, is_const, const_val)))
}

/// Runs one step of `vars_mutator` in safe Rust.
pub fn jq_vars_step<H: JqVarsHost>(
    h: &mut H,
    n: JqNodeId,
    fl: JqVarsFlags,
) -> Result<JqNodeId, SiftError> {
    if n.0 == 0 {
        return Ok(JqNodeId(0));
    }
    if !fl.presence {
        let found = if let Some(tp) = jq_eval(h, JQ_MODE_TYPEOF_LEAF, 0, n)? {
            Some((JQ_JTYPE_VATT + tp.leaf, JQ_OID_TEXT))
        } else if fl.values {
            if let Some(rd) = jq_eval(h, JQ_MODE_READ, 0, n)? {
                let _ = rd;
                h.read_vatt_col(n)?
            } else {
                None
            }
        } else {
            None
        };
        if let Some((vatt, typid)) = found
            && jsonb_vars_vatt_ok(false, fl.guarded, vatt, typid, false)
        {
            return h.make_var(vatt, typid, n);
        }
    }
    if fl.values
        && fl.has_member
        && let Some((vatt, typid)) = h.member_vatt(n)?
    {
        let is_mem = vatt >= JQ_JMEMBER_VATT;
        let ung = if is_mem {
            h.has_unguarded_member(vatt - JQ_JMEMBER_VATT)?
        } else {
            false
        };
        if jsonb_vars_vatt_ok(true, fl.guarded, vatt, typid, ung) {
            if !fl.guarded && is_mem {
                h.mark_unguarded_member(vatt - JQ_JMEMBER_VATT)?;
            }
            return h.make_var(vatt, typid, n);
        }
    }
    if h.unhandled_map_cast(n)? {
        return h.copy_node(n);
    }
    let folded = h.null_test_folded(n)?;
    if folded.0 != 0 {
        return jq_vars_step(h, folded, fl);
    }
    let info = h.mut_info(n)?;
    if fl.truth
        && info.is_booltest
        && (info.bt_type == JQ_BT_IS_TRUE || info.bt_type == JQ_BT_IS_FALSE)
    {
        let next = if info.bt_type == JQ_BT_IS_TRUE {
            info.child0
        } else {
            h.negate_copy(info.child0)?
        };
        return jq_vars_step(h, next, fl);
    }
    let pres_arg = if info.is_booltest || info.is_not {
        info.child0
    } else {
        n
    };
    if let Some((pres, doc, is_const, const_val)) = try_presence_of(h, pres_arg, false)? {
        let nullable = h.doc_nullable(doc)?;
        let act = jsonb_presence_action(
            info.is_booltest,
            info.bt_type,
            info.is_not,
            is_const,
            const_val,
            nullable,
            fl.truth,
        );
        if matches!(
            act,
            JQ_PRES_ACT_RETURN_PRES
                | JQ_PRES_ACT_CONST_FALSE
                | JQ_PRES_ACT_CONST_TRUE
                | JQ_PRES_ACT_DOC_IS_NULL
                | JQ_PRES_ACT_DOC_IS_NOT_NULL
                | JQ_PRES_ACT_OR_DOC_IS_NULL
                | JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL
        ) {
            return h.build_presence_act(act, pres, doc);
        }
    }
    if !fl.presence
        && fl.values
        && fl.has_member
        && let Some((pres, _, _, _)) = try_presence_of(h, n, true)?
    {
        return Ok(pres);
    }
    if fl.truth && !fl.presence {
        let c = h.try_contains(n)?;
        if c.0 != 0 {
            return Ok(c);
        }
    }
    if info.is_case {
        return h.mutate_case(n, fl);
    }
    if info.is_coalesce {
        return h.mutate_coalesce(n, fl);
    }
    let child_truth = (fl.truth && info.is_truth_container)
        || (info.is_booltest
            && (info.bt_type == JQ_BT_IS_TRUE || info.bt_type == JQ_BT_IS_NOT_TRUE));
    let _ = JQ_OID_BOOL;
    h.mutate_children(n, child_truth, fl.guarded)
}
