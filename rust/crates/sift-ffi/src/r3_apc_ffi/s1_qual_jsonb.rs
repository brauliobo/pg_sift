//! Full Rust implementation of `src/agg/qual/jsonb.c` (`agg_plan_qual_jsonb.c` 762 LOC),
//! backed by `sift_ht::{jsonb_qual,jsonb_rules,jsonb_vars}`.

use core::ffi::{CStr, c_char, c_int};

use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT8OID, JSONBOID, TEXTOID};
const TEXTARRAYOID: u32 = 1009;
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::unnest_leaf_ffi::{CSiftColDef, CSiftColSchema};
use crate::r3_apv_ffi::s1_host::{
    S1Io, pg_list_op, pg_make_const, pg_make_node, s1_ast_6, s1_ast_q, s1_bms, s1_exec_q,
    s1_special_vars, s1_tree_mut,
};
use crate::r3_core_ffi::host_cb::{pg_bool, pg_children, pg_op, pg_slice};

use super::jsonb_qual_ffi::{
    JqEvalOut, JqHost, JqLeafMeta, JqMutNodeInfo, JqNodeId, JqNodeView, JqVarsFlags, JqVarsHost,
    jq_eval, jq_vars_step, jsonb_doc_att, jsonb_spec_type_clash, jsonb_text_unambiguous,
};
use super::s1_qual_contains::{contains_quals, map_contains, null_test_folded};

pub(super) const TAG_VAR: u64 = 1;
pub(super) const TAG_CONST: u64 = 2;
const TAG_PARAM: u64 = 3;
pub(super) const TAG_OPEXPR: u64 = 4;
pub(super) const TAG_FUNCEXPR: u64 = 5;
const TAG_BOOLEXPR: u64 = 6;
pub(super) const TAG_NULLTEST: u64 = 7;
pub(super) const TAG_BOOLTEST: u64 = 8;
const TAG_SAOP: u64 = 9;
const TAG_CASEEXPR: u64 = 10;
const TAG_COALESCE: u64 = 11;
const TAG_COERCEVIAIO: u64 = 30;
const TAG_LIST: u64 = 38;
const AND_EXPR: u64 = 0;
const OR_EXPR: u64 = 1;

pub(super) const IS_NULL_TEST: u64 = 0;
pub(super) const IS_NOT_NULL_TEST: u64 = 1;
pub(super) const BOOL_IS_TRUE: u64 = 0;
pub(super) const BOOL_IS_FALSE: u64 = 2;
pub(super) const BOOL_IS_NOT_TRUE: u64 = 1;

pub(super) const C_COLLATION_OID: u32 = 950;
pub(super) const DEFAULT_COLLATION_OID: u32 = 100;
pub(super) const COERCE_EXPLICIT_CALL: i64 = 0;

pub(super) const F_JSONB_OBJECT_FIELD: u32 = 3478;
const F_JSONB_OBJECT_FIELD_TEXT: u32 = 3214;
const F_JSONB_EXTRACT_PATH: u32 = 3217;
const F_JSONB_EXTRACT_PATH_TEXT: u32 = 3940;
const F_JSONB_EXISTS: u32 = 4047;
const F_JSONB_EXISTS_ANY: u32 = 4048;
const F_JSONB_EXISTS_ALL: u32 = 4049;
const F_JSONB_TYPEOF: u32 = 3210;
pub(super) const F_JSONB_CONTAINS: u32 = 4046;
pub(super) const F_JSONB_CONTAINED: u32 = 4050;
pub(super) const F_JSONB_EQ: u32 = 4043;
const F_TEXTEQ: u32 = 67;
const F_FLOAT4_JSONB: u32 = 3453;
const F_FLOAT8_JSONB: u32 = 2580;
const F_NUMERIC_JSONB: u32 = 3449;
const F_INT2_JSONB: u32 = 3450;
const F_INT4_JSONB: u32 = 3451;
const F_INT8_JSONB: u32 = 3452;
const F_BOOL_JSONB: u32 = 3556;
pub(super) const F_JSONB_PATH_EXISTS: u32 = 4005;
pub(super) const F_JSONB_PATH_EXISTS_OPR: u32 = 4010;

pub(super) const SIFT_AGG_IXPR_VATT: i32 = 1 << 13;
const SIFT_AGG_JLEAF_VATT: i32 = 1 << 14;
const SIFT_AGG_JVIRT_VATT: i32 = 3 << 13;
const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
pub(super) const SIFT_AGG_JTYPE_VATT: i32 = SIFT_AGG_JVIRT_VATT;
pub(super) const SIFT_AGG_JTEXT_VATT: i32 = SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JF8_VATT: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JB_VATT: i32 = SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JPRES_VATT: i32 = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
pub(super) const SIFT_AGG_JHELD_VATT: i32 = SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JINT_VATT: i32 = SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JMEMBER_VATT: i32 = SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_PGX_INTS: i64 = 5;
const JQ_EXISTS: i64 = 1;
const JQ_TYPE: i64 = 2;
const JQ_LENGTH: i64 = 3;
const MAX_TUPLE_ATTR: i16 = 1664;

#[inline]
fn jq_fn_tag(fnoid: u32) -> u8 {
    match fnoid {
        F_JSONB_OBJECT_FIELD => 1,
        F_JSONB_OBJECT_FIELD_TEXT => 2,
        F_JSONB_EXTRACT_PATH => 3,
        F_JSONB_EXTRACT_PATH_TEXT => 4,
        F_JSONB_EXISTS => 5,
        F_JSONB_EXISTS_ANY => 6,
        F_JSONB_EXISTS_ALL => 7,
        F_JSONB_TYPEOF => 8,
        F_JSONB_EQ => 9,
        F_TEXTEQ => 10,
        F_FLOAT4_JSONB | F_FLOAT8_JSONB | F_NUMERIC_JSONB | F_INT2_JSONB | F_INT4_JSONB
        | F_INT8_JSONB | F_BOOL_JSONB => 11,
        _ => 0,
    }
}

#[inline]
pub(super) fn col_def_has_kinds(d: &CSiftColDef) -> bool {
    d.store != SIFT_COLS_VAR
        && !cstr_from_u64(d.path as usize as u64).is_empty()
        && d.lane == 0
        && (d.flags & SIFT_COLD_DERIVED) == 0
}

#[inline]
pub(super) fn col_def_is_present(d: &CSiftColDef) -> bool {
    let s = cstr_from_u64(d.path as usize as u64);
    s.len() > 8 && s.ends_with("#present")
}

#[inline]
pub(super) fn rel_leaves_schema(rel: u64) -> Result<*const CSiftColSchema, SiftError> {
    Ok(s1_ast_q(31, rel, 0, 0, 0, 1)?[3] as usize as *const CSiftColSchema)
}

#[inline]
fn col_input_attno(c: &CSiftAggCol) -> i32 {
    if c.jmember > 0 {
        return SIFT_AGG_JMEMBER_VATT + 2 * (c.jmember - 1) + i32::from(c.jsonb_cast);
    }
    if c.jleaf == 0 {
        return c.attno;
    }
    let base = if c.jtype {
        if c.typid == BOOLOID { SIFT_AGG_JPRES_VATT } else { SIFT_AGG_JTYPE_VATT }
    } else if c.jint {
        SIFT_AGG_JINT_VATT
    } else if c.typid == FLOAT8OID || c.typid == FLOAT4OID {
        SIFT_AGG_JF8_VATT
    } else if c.typid == BOOLOID {
        SIFT_AGG_JB_VATT
    } else if c.typid == INT8OID {
        SIFT_AGG_JHELD_VATT
    } else {
        SIFT_AGG_JTEXT_VATT
    };
    base + c.jleaf - 1
}

#[derive(Default)]
pub(super) struct VarsState {
    pub(super) rel: u64,
    values: bool,
    truth: bool,
    presence: bool,
    guarded: bool,
    pub(super) member_fn: u64,
    pub(super) member_arg: u64,
    unguarded_members: u64,
}

fn expr_has_jsonb(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let tag = pg_op(9, n, 0, 0)?;
        if tag == TAG_VAR {
            let att = ((pg_op(10, n, 0, 0)? >> 16) & 0xffff) as i16;
            let vt = pg_op(10, n, 0, 1)? as u32;
            if vt == JSONBOID || att > MAX_TUPLE_ATTR || att < 0 {
                return Ok(true);
            }
        } else if tag == TAG_CONST {
            if (pg_op(11, n, 0, 0)? as u32) == JSONBOID {
                return Ok(true);
            }
        } else if tag == TAG_PARAM {
            if ((pg_op(19, n, 0, 0)? >> 32) as u32) == JSONBOID {
                return Ok(true);
            }
        } else if tag == TAG_FUNCEXPR {
            if (pg_op(13, n, 0, 3)? as u32) == JSONBOID {
                return Ok(true);
            }
        } else if s1_ast_q(31, n, 0, 0, 0, 0)?[0] != 0 {
            return Ok(true);
        }
        for ch in pg_children(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

pub(super) fn doc_of(rel: u64, e: u64) -> Result<Option<c_int>, SiftError> {
    let v = pg_op(5, e, 0, 0)?;
    if v == 0 || pg_op(9, v, 0, 0)? != TAG_VAR {
        return Ok(None);
    }
    let ri = s1_ast_q(31, rel, 0, 0, 0, 1)?;
    let vp = pg_op(10, v, 0, 0)?;
    let vno = (vp & 0xffff) as u32;
    let vatt = ((vp >> 16) & 0xffff) as i16;
    let vls = (vp >> 32) & 0xffff;
    let vt = pg_op(10, v, 0, 1)? as u32;
    if vno != (ri[0] as u32) || vls != 0 || vt != JSONBOID {
        return Ok(None);
    }
    let att_info = s1_ast_6(31, [rel, 0, 0, 0, 0, 0], 1, 1)?;
    let is_table = ((ri[0] >> 32) & 1) != 0;
    // SAFETY: slices returned by leaf op 31/2 are valid for their lengths.
    let res = unsafe {
        if is_table {
            let nleaves = opt_slice(att_info[0] as usize as *const c_int, att_info[1] as usize);
            jsonb_doc_att(true, c_int::from(vatt), nleaves, &[], &[])
        } else {
            let keys = opt_slice(att_info[0] as usize as *const c_int, att_info[1] as usize);
            let jf = opt_slice(att_info[2] as usize as *const bool, att_info[3] as usize);
            jsonb_doc_att(false, c_int::from(vatt), &[], keys, jf)
        }
    };
    Ok((res > 0).then_some(res))
}

pub(super) fn cstr_from_u64<'a>(p: u64) -> &'a str {
    if p == 0 {
        return "";
    }
    // SAFETY: caller ensures `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p as usize as *const c_char) }
        .to_str()
        .unwrap_or("")
}

pub(super) fn cstring_text_datum(s: &[u8]) -> Result<u64, SiftError> {
    Ok(s1_ast_q(31, s.as_ptr() as usize as u64, s.len() as u64, 0, 0, 3)?[0])
}

fn make_pg_string(s: &[u8]) -> Result<u64, SiftError> {
    Ok(s1_ast_q(31, s.as_ptr() as usize as u64, s.len() as u64, 0, 0, 4)?[0])
}

fn make_pg_int(v: i64) -> Result<u64, SiftError> {
    Ok(s1_ast_6(31, [0; 6], 5, v)?[0])
}

struct S1JqHost<'a> {
    rel: u64,
    vs: Option<&'a mut VarsState>,
}

impl JqHost for S1JqHost<'_> {
    fn inspect(&mut self, id: JqNodeId) -> Result<JqNodeView, SiftError> {
        let e = pg_op(5, id.0, 0, 0)?;
        let mut v = JqNodeView {
            raw: JqNodeId(e),
            kind: 0,
            fn_kind: 0,
            sub_kind: 0,
            flags: 0,
            typid: 0,
            varno: 0,
            varattno: 0,
            arg0: JqNodeId(0),
            arg1: JqNodeId(0),
            list: JqNodeId(0),
            list_len: 0,
            text: None,
            num_val: 0,
        };
        if e == 0 {
            return Ok(v);
        }
        match pg_op(9, e, 0, 0)? {
            TAG_VAR => {
                let vp = pg_op(10, e, 0, 0)?;
                v.kind = 1;
                v.typid = pg_op(10, e, 0, 1)? as u32;
                v.varno = (vp & 0xffff) as i32;
                v.varattno = ((vp >> 16) & 0xffff) as i16 as i32;
            }
            TAG_CONST => {
                let ci = pg_op(11, e, 0, 0)?;
                v.kind = 2;
                v.typid = ci as u32;
                if (ci >> 32) != 0 {
                    v.flags = 1;
                } else if v.typid == TEXTOID {
                    let s = s1_ast_q(31, e, 0, 0, 0, 8)?;
                    // SAFETY: leaf returned readable C string pointer and length.
                    v.text = Some(unsafe { opt_slice(s[0] as usize as *const u8, s[1] as usize) }.to_vec());
                } else if v.typid == TEXTARRAYOID {
                    let a = s1_ast_q(31, e, 0, 0, 0, 8)?;
                    v.varno = a[0] as u32 as i32;
                    v.list_len = a[1] as usize;
                } else if v.typid == JSONBOID {
                    let j = s1_ast_q(31, e, 0, 0, 0, 8)?;
                    if j[0] != 0 {
                        v.flags = 64 | if j[1] != 0 { 128 } else { 0 };
                        v.num_val = j[2] as i64;
                    }
                }
            }
            TAG_OPEXPR | TAG_FUNCEXPR => {
                let is_op = pg_op(9, e, 0, 0)? == TAG_OPEXPR;
                let (fnoid, args, coll) = if is_op {
                    (pg_op(12, e, 0, 3)? as u32, pg_op(12, e, 0, 1)?, pg_op(12, e, 0, 2)? as u32)
                } else {
                    (pg_op(13, e, 0, 0)? as u32, pg_op(13, e, 0, 1)?, 0)
                };
                v.kind = if is_op { 3 } else { 4 };
                v.fn_kind = jq_fn_tag(fnoid);
                v.typid = pg_op(6, e, 0, 0)? as u32;
                v.list_len = pg_op(1, args, 0, 0)? as usize;
                if v.list_len >= 1 {
                    v.arg0 = JqNodeId(pg_op(2, args, 0, 0)?);
                }
                if v.list_len >= 2 {
                    v.arg1 = JqNodeId(pg_op(2, args, 0, 1)?);
                }
                if is_op && fnoid == F_TEXTEQ {
                    let det = s1_ast_q(31, u64::from(coll), 0, 0, 0, 9)?[0] != 0;
                    let beq = pg_bool(25, u64::from(coll), 0, 8)?;
                    v.flags = if det { 8 } else { 0 } | if beq { 16 } else { 0 };
                }
            }
            TAG_COERCEVIAIO => {
                v.kind = 5;
                v.typid = pg_op(6, e, 0, 0)? as u32;
                v.arg0 = JqNodeId(s1_ast_q(31, e, 0, 0, 0, 31)?[0]);
            }
            TAG_NULLTEST => {
                let nf = pg_op(15, e, 0, 0)?;
                v.kind = 8;
                v.sub_kind = (nf & 0xff) as u8;
                v.flags = if ((nf >> 8) & 1) != 0 { 2 } else { 0 };
                v.arg0 = JqNodeId(pg_op(15, e, 0, 1)?);
            }
            TAG_SAOP => {
                let sp = pg_op(27, e, 0, 0)?;
                let opno = (sp & 0xffff_ffff) as u32;
                let use_or = (sp >> 32) != 0;
                let args = pg_op(27, e, 0, 1)?;
                let coll = pg_op(27, e, 0, 2)? as u32;
                v.kind = 9;
                v.fn_kind = jq_fn_tag(s1_ast_q(31, u64::from(opno), 0, 0, 0, 10)?[0] as u32);
                let det = s1_ast_q(31, u64::from(coll), 0, 0, 0, 9)?[0] != 0;
                v.flags = if use_or { 4 } else { 0 } | if det { 8 } else { 0 };
                v.list_len = pg_op(1, args, 0, 0)? as usize;
                if v.list_len >= 1 {
                    v.arg0 = JqNodeId(pg_op(2, args, 0, 0)?);
                }
                if v.list_len >= 2 {
                    v.arg1 = JqNodeId(pg_op(2, args, 0, 1)?);
                }
            }
            _ => {
                let ex = s1_ast_q(31, e, 0, 0, 0, 7)?;
                let tag = ex[0] >> 32;
                if tag == 1 {
                    v.kind = 6;
                    v.typid = ex[0] as u32;
                    v.flags = if ex[3] != 0 { 32 } else { 0 };
                    v.arg0 = JqNodeId(ex[1]);
                    v.list = JqNodeId(ex[2]);
                    v.list_len = pg_op(1, ex[2], 0, 0)? as usize;
                } else if tag == 2 {
                    v.kind = 7;
                    v.list = JqNodeId(ex[2]);
                    v.list_len = pg_op(1, ex[2], 0, 0)? as usize;
                }
            }
        }
        Ok(v)
    }

    fn list_node(&mut self, list: JqNodeId, idx: usize) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(pg_op(2, list.0, 0, idx as i64)?))
    }

    fn array_text(&mut self, arr: JqNodeId, idx: usize) -> Result<Option<Vec<u8>>, SiftError> {
        let out = s1_ast_6(31, [arr.0, 0, 0, 0, 0, 0], 11, idx as i64)?;
        if out[0] == 0 {
            Ok(None)
        } else {
            // SAFETY: leaf returned readable C string pointer and length.
            Ok(Some(
                unsafe { opt_slice(out[1] as usize as *const u8, out[2] as usize) }.to_vec(),
            ))
        }
    }

    fn leaf_meta(&mut self, doc: JqNodeId, keys: &[Vec<u8>], member: bool) -> Result<JqLeafMeta, SiftError> {
        let mut path_nodes = Vec::with_capacity(keys.len());
        for k in keys {
            path_nodes.push(make_pg_string(k)?);
        }
        let path = if path_nodes.is_empty() {
            0
        } else {
            pg_slice(1, 0, 0, 0, &path_nodes, &[])?
        };
        let Some(att) = doc_of(self.rel, doc.0)? else {
            return Ok(JqLeafMeta {
                att: 0,
                leaf: -1,
                varattno: 0,
                parent: -1,
                kind: 0,
                store: 0,
                col_type: 0,
                col_flags: 0,
                is_table: false,
                has_jsonb: false,
                exact_values: false,
                path_casts: false,
                key_exists: false,
                key_presence: false,
                numeric_paths: false,
                int_casts: false,
                has_kinds: false,
            });
        };
        let vatt = ((pg_op(10, doc.0, 0, 0)? >> 16) & 0xffff) as i16 as i32;
        let out = s1_ast_6(31, [self.rel, path, u64::from(member), 0, 0, 0], 12, i64::from(att))?;
        let leaf = (out[0] & 0xffff_ffff) as i32;
        let b = out[1];
        let cinfo = out[2];
        let parent = (out[0] >> 32) as i16;
        Ok(JqLeafMeta {
            att,
            leaf,
            varattno: vatt,
            parent,
            kind: (cinfo & 0xff) as u8,
            store: ((cinfo >> 8) & 0xff) as u8,
            col_type: ((cinfo >> 16) & 0xff) as u8,
            col_flags: (cinfo >> 32) as u16,
            is_table: (b & 1) != 0,
            has_jsonb: (b & 2) != 0,
            exact_values: (b & 4) != 0,
            path_casts: (b & 8) != 0,
            key_exists: (b & 16) != 0,
            key_presence: (b & 32) != 0,
            numeric_paths: (b & 64) != 0,
            int_casts: (b & 128) != 0,
            has_kinds: (b & 256) != 0,
        })
    }
}

pub(super) fn jq_run(mode: u8, flags: u8, rel: u64, e: u64) -> Result<Option<(JqEvalOut, CSiftAggCol)>, SiftError> {
    if e == 0 || !expr_has_jsonb(e)? {
        return Ok(None);
    }
    let mut host = S1JqHost { rel, vs: None };
    let Some(p) = jq_eval(&mut host, mode, flags, JqNodeId(e))? else {
        return Ok(None);
    };
    let col = CSiftAggCol {
        attno: p.att,
        typid: p.typid,
        scale: 0,
        jleaf: p.leaf + 1,
        jmember: 0,
        jtype: false,
        jsonb_cast: p.jsonb_cast,
        jint: p.jint,
        src: 0,
        dim: 0,
        slot: 0,
        derive: 0,
        collid: 0,
    };
    Ok(Some((p, col)))
}

pub(super) fn keys_to_pg_list(keys: &[Vec<u8>]) -> Result<u64, SiftError> {
    let mut nodes = Vec::with_capacity(keys.len());
    for k in keys {
        nodes.push(make_pg_string(k)?);
    }
    if nodes.is_empty() {
        Ok(0)
    } else {
        pg_slice(1, 0, 0, 0, &nodes, &[])
    }
}

impl JqVarsHost for S1JqHost<'_> {
    fn mut_info(&mut self, n: JqNodeId) -> Result<JqMutNodeInfo, SiftError> {
        let tag = pg_op(9, n.0, 0, 0)?;
        let is_booltest = tag == TAG_BOOLTEST;
        let not_arg = if is_booltest { 0 } else { s1_ast_q(31, n.0, 0, 0, 0, 25)?[0] };
        let (bt_type, child0) = if is_booltest {
            let bt = s1_ast_q(7, n.0, 0, 0, 0, 0)?;
            (bt[0] as u8, bt[1])
        } else {
            (0, not_arg)
        };
        let is_truth_container = tag == TAG_LIST
            || (tag == TAG_BOOLEXPR && matches!(pg_op(14, n.0, 0, 0)?, AND_EXPR | OR_EXPR));
        Ok(JqMutNodeInfo {
            is_booltest,
            bt_type,
            is_not: not_arg != 0,
            is_case: tag == TAG_CASEEXPR,
            is_coalesce: tag == TAG_COALESCE,
            is_truth_container,
            child0: JqNodeId(child0),
        })
    }
    fn read_vatt_col(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError> {
        let Some((_, col)) = jq_run(6, 0, self.rel, n.0)? else {
            return Ok(None);
        };
        Ok(Some((col_input_attno(&col), col.typid)))
    }
    fn member_vatt(&mut self, n: JqNodeId) -> Result<Option<(i32, u32)>, SiftError> {
        let vs = self.vs.as_ref().expect("vs");
        let mv = s1_ast_6(31, [vs.member_fn, vs.member_arg, n.0, 0, 0, 0], 27, 0)?;
        let va = mv[0] as i64 as i32;
        Ok((va != 0).then_some((va, mv[1] as u32)))
    }
    fn has_unguarded_member(&mut self, id: i32) -> Result<bool, SiftError> {
        let vs = self.vs.as_ref().expect("vs");
        Ok(s1_bms(0, vs.unguarded_members, 0, i64::from(id))? != 0)
    }
    fn mark_unguarded_member(&mut self, id: i32) -> Result<(), SiftError> {
        let vs = self.vs.as_mut().expect("vs");
        vs.unguarded_members = s1_bms(1, vs.unguarded_members, 0, i64::from(id))?;
        Ok(())
    }
    fn make_var(&mut self, vatt: i32, typid: u32, orig: JqNodeId) -> Result<JqNodeId, SiftError> {
        let relid = s1_ast_q(31, self.rel, 0, 0, 0, 1)?[0] & 0xffff_ffff;
        let coll = pg_op(6, orig.0, 0, 2)?;
        Ok(JqNodeId(s1_ast_6(101, [relid, u64::from(typid), coll, 0, 0, 0], i64::from(vatt), -1)?[0]))
    }
    fn unhandled_map_cast(&mut self, n: JqNodeId) -> Result<bool, SiftError> {
        let arg = s1_ast_q(31, n.0, 0, 0, 0, 31)?[0];
        if arg == 0 {
            return Ok(false);
        }
        let fl = ((s1_ast_q(31, self.rel, 0, 0, 0, 1)?[0] >> 32) & 3) as u8;
        let Some((p, col)) = jq_run(7, fl, self.rel, arg)? else {
            return Ok(false);
        };
        if col.typid == JSONBOID {
            return Ok(true);
        }
        if col.typid == TEXTOID && !p.keys.is_empty() {
            let sch = rel_leaves_schema(self.rel)?;
            // SAFETY: `sch` valid and `col.jleaf - 1 < (*sch).ncols`.
            let store = unsafe { (*(*sch).cols.add((col.jleaf - 1) as usize)).store };
            return Ok(store != SIFT_COLS_STR);
        }
        Ok(false)
    }
    fn copy_node(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(pg_op(4, n.0, 0, 0)?))
    }
    fn null_test_folded(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(null_test_folded(self.rel, n.0)?))
    }
    fn negate_copy(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let cp = pg_op(4, n.0, 0, 0)?;
        Ok(JqNodeId(pg_list_op(10, [cp, 2, 0, 0, 0, 0])?))
    }
    fn doc_nullable(&mut self, doc: JqNodeId) -> Result<bool, SiftError> {
        let vatt = ((pg_op(10, doc.0, 0, 0)? >> 16) & 0xffff) as i16;
        Ok(s1_ast_6(31, [self.rel, 0, 0, 0, 0, 0], 23, i64::from(vatt))?[0] == 0)
    }
    fn build_presence_keys(
        &mut self,
        doc: JqNodeId,
        keys: &[Vec<u8>],
        kind: u8,
        use_member: bool,
        empty: bool,
    ) -> Result<(JqNodeId, bool, bool), SiftError> {
        let vs = self.vs.as_ref().expect("vs");
        let ri = s1_ast_q(31, self.rel, 0, 0, 0, 1)?;
        let relid = ri[0] & 0xffff_ffff;
        let pres = if empty {
            if !use_member && ((ri[0] >> 32) & 1) == 0 && (ri[2] & 1) != 0 && doc_of(self.rel, doc.0)?.is_some() {
                pg_make_const(BOOLOID, u64::from(kind == 2), -1, 1, false, true, 0, false)?
            } else {
                0
            }
        } else {
            let mut tests = Vec::new();
            let mut ok = true;
            for k in keys {
                let kc = pg_make_const(TEXTOID, cstring_text_datum(k)?, -1, -1, false, false, DEFAULT_COLLATION_OID, false)?;
                let f = pg_make_node(
                    7,
                    [u64::from(F_JSONB_EXISTS), u64::from(BOOLOID), pg_list_op(2, [doc.0, kc, 0, 0, 0, 0])?, 0, 0, 0],
                    COERCE_EXPLICIT_CALL,
                )?;
                let (va, ty) = if use_member {
                    let mv = s1_ast_6(31, [vs.member_fn, vs.member_arg, f, 0, 0, 0], 27, 0)?;
                    (mv[0] as i64 as i32, mv[1] as u32)
                } else {
                    let va = jq_run(4, 0, self.rel, f)?.map_or(0, |(p, _)| p.vatt);
                    (va, BOOLOID)
                };
                if va == 0 || ty != BOOLOID {
                    ok = false;
                    break;
                }
                tests.push(s1_ast_6(101, [relid, u64::from(BOOLOID), 0, 0, 0, 0], i64::from(va), -1)?[0]);
            }
            if !ok || tests.is_empty() {
                0
            } else if tests.len() == 1 {
                tests[0]
            } else {
                let tl = pg_slice(1, 0, 0, 0, &tests, &[])?;
                if kind == 1 {
                    pg_list_op(10, [tl, 0, 0, 0, 0, 0])?
                } else {
                    pg_op(7, tl, 0, 1)?
                }
            }
        };
        let is_const = pres != 0 && pg_op(9, pres, 0, 0)? == TAG_CONST;
        let const_true = is_const && (s1_ast_q(5, pres, 0, 0, 0, 0)?[0] & 0xff) != 0;
        Ok((JqNodeId(pres), is_const, const_true))
    }
    fn build_presence_act(&mut self, act: u8, pres: JqNodeId, doc: JqNodeId) -> Result<JqNodeId, SiftError> {
        let out = match act {
            1 => pres.0,
            2 | 3 => pg_make_const(BOOLOID, u64::from(act == 3), -1, 1, false, true, 0, false)?,
            4 | 5 => pg_make_node(5, [pg_op(4, doc.0, 0, 0)?, if act == 4 { IS_NULL_TEST } else { IS_NOT_NULL_TEST }, 0, 0, 0, 0], 0)?,
            6 => {
                let nt = pg_make_node(5, [pg_op(4, doc.0, 0, 0)?, IS_NULL_TEST, 0, 0, 0, 0], 0)?;
                pg_list_op(10, [pg_list_op(2, [pres.0, nt, 0, 0, 0, 0])?, 0, 0, 0, 0, 0])?
            }
            _ => {
                let notp = pg_list_op(10, [pres.0, 1, 0, 0, 0, 0])?;
                let nt = pg_make_node(5, [pg_op(4, doc.0, 0, 0)?, IS_NOT_NULL_TEST, 0, 0, 0, 0], 0)?;
                pg_op(7, notp, nt, 2)?
            }
        };
        Ok(JqNodeId(out))
    }
    fn try_contains(&mut self, n: JqNodeId) -> Result<JqNodeId, SiftError> {
        let tests = contains_quals(self.rel, n.0)?;
        if tests != 0 {
            return Ok(JqNodeId(pg_op(7, tests, 0, 1)?));
        }
        Ok(JqNodeId(map_contains(self.vs.as_ref().expect("vs"), n.0)?))
    }
    fn mutate_case(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let carg0 = pg_op(17, n.0, 0, 0)?;
        let cargs = pg_op(17, n.0, 0, 1)?;
        let cdef0 = pg_op(17, n.0, 0, 2)?;
        let ctc = pg_op(17, n.0, 0, 3)?;
        let carg = if carg0 != 0 {
            vs.truth = false;
            vs.guarded = fl.guarded;
            vars_step(carg0, vs)?
        } else {
            0
        };
        let nw = pg_op(1, cargs, 0, 0)? as i64;
        let mut out_whens = Vec::with_capacity(nw as usize);
        for i in 0..nw {
            let w = pg_op(2, cargs, 0, i)?;
            let we = pg_op(17, w, 0, 4)?;
            let wr = pg_op(17, w, 0, 5)?;
            let pg = if carg0 == 0 && i == 0 {
                let phexpr = s1_ast_q(31, we, 0, 0, 0, 33)?[0];
                if phexpr != 0 && pg_op(9, phexpr, 0, 0)? == TAG_CONST {
                    let ci = pg_op(11, phexpr, 0, 0)?;
                    (ci as u32) == BOOLOID && (ci >> 32) == 0 && (s1_ast_q(5, phexpr, 0, 0, 0, 0)?[0] & 0xff) != 0
                } else {
                    false
                }
            } else {
                false
            };
            vs.truth = carg0 == 0;
            vs.guarded = fl.guarded || carg0 != 0 || i > 0;
            let nwe = vars_step(we, vs)?;
            vs.truth = false;
            vs.guarded = if pg { fl.guarded } else { true };
            let nwr = vars_step(wr, vs)?;
            out_whens.push(pg_make_node(1, [nwe, nwr, 0, 0, 0, 0], -1)?);
        }
        vs.truth = false;
        vs.guarded = true;
        let cdef = if cdef0 != 0 { vars_step(cdef0, vs)? } else { 0 };
        vs.truth = old_t;
        vs.guarded = old_g;
        let wlist = if out_whens.is_empty() { 0 } else { pg_slice(1, 0, 0, 0, &out_whens, &[])? };
        Ok(JqNodeId(pg_make_node(
            2,
            [ctc & 0xffff_ffff, ctc >> 32, wlist, cdef, carg, 0],
            -1,
        )?))
    }
    fn mutate_coalesce(&mut self, n: JqNodeId, fl: JqVarsFlags) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (old_t, old_g) = (vs.truth, vs.guarded);
        let args = pg_op(26, n.0, 0, 0)?;
        let cty = pg_op(26, n.0, 0, 1)?;
        let ccoll = pg_op(6, n.0, 0, 2)?;
        let na = pg_op(1, args, 0, 0)? as i64;
        let mut out_args = Vec::with_capacity(na as usize);
        for i in 0..na {
            vs.truth = false;
            vs.guarded = fl.guarded || i > 0;
            out_args.push(vars_step(pg_op(2, args, 0, i)?, vs)?);
        }
        vs.truth = old_t;
        vs.guarded = old_g;
        let alist = if out_args.is_empty() { 0 } else { pg_slice(1, 0, 0, 0, &out_args, &[])? };
        Ok(JqNodeId(pg_make_node(3, [cty, alist, ccoll, 0, 0, 0], -1)?))
    }
    fn mutate_children(&mut self, n: JqNodeId, child_truth: bool, guarded: bool) -> Result<JqNodeId, SiftError> {
        let vs: &mut VarsState = self.vs.as_deref_mut().expect("vs");
        let (wt, wg) = (vs.truth, vs.guarded);
        vs.truth = child_truth;
        vs.guarded = guarded;
        let res = s1_tree_mut(n.0, 139, (vs as *mut VarsState) as usize as u64, -1)?;
        vs.truth = wt;
        vs.guarded = wg;
        Ok(JqNodeId(res))
    }
}

fn vars_step(n: u64, vs: &mut VarsState) -> Result<u64, SiftError> {
    let fl = JqVarsFlags {
        values: vs.values,
        truth: vs.truth,
        presence: vs.presence,
        guarded: vs.guarded,
        has_member: vs.member_fn != 0,
    };
    let rel = vs.rel;
    let mut host = S1JqHost { rel, vs: Some(vs) };
    Ok(jq_vars_step(&mut host, JqNodeId(n), fl)?.0)
}

fn collect_vatt_tree(root: u64, out: &mut Vec<i32>) -> Result<(), SiftError> {
    if root == 0 {
        return Ok(());
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if pg_op(9, n, 0, 0)? == TAG_VAR {
            let att = ((pg_op(10, n, 0, 0)? >> 16) & 0xffff) as i16 as i32;
            if att >= SIFT_AGG_JLEAF_VATT {
                out.push(att);
            }
        }
        for ch in pg_children(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(())
}

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        120 => r.out[0] = contains_quals(r.a[0], r.a[1])?,
        121 => {
            let (payload, len, keys, cx) = (r.a[0], r.a[1], r.a[2], r.a[3]);
            let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
            let mut jb = s1_exec_q(1, cx, len.max(1), 0, 0, 0)?[0];
            let mut jlen = len;
            // SAFETY: copy `len` bytes from `payload` to freshly allocated `jb`.
            unsafe {
                core::ptr::copy_nonoverlapping(payload as usize as *const u8, jb as usize as *mut u8, len as usize);
            }
            let nk = pg_op(1, keys, 0, 0)? as i64;
            for i in 0..nk {
                let step = s1_ast_q(31, jb, pg_op(2, keys, 0, i)?, 0, 0, 34)?;
                jb = step[0];
                jlen = step[1];
                if jb == 0 {
                    break;
                }
            }
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            r.out[0] = u64::from(jb != 0);
            r.out[1] = jb;
            r.out[2] = jlen;
        }
        122 => r.out[0] = rel_leaves_schema(r.a[0])? as usize as u64,
        123 => {
            if let Some(att) = doc_of(r.a[0], r.a[1])? {
                r.out[0] = 1;
                r.out[1] = att as u32 as u64;
            }
        }
        124 => r.out[0] = u64::from(expr_has_jsonb(r.a[0])?),
        125 => {
            if let Some((p, _)) = jq_run(u8::from(r.i[0] != 0), 0, 0, r.a[0])? {
                let snode = make_pg_string(&p.keys[0])?;
                r.out[0] = 1;
                r.out[1] = p.doc.0;
                r.out[2] = s1_ast_q(31, snode, 0, 0, 0, 6)?[0];
            }
        }
        126 => {
            if let Some((p, _)) = jq_run(2, 0, 0, r.a[0])? {
                r.out[0] = p.doc.0;
                r.out[1] = keys_to_pg_list(&p.keys)?;
            }
        }
        127 => {
            if let Some((p, _)) = jq_run(3, 0, r.a[0], r.a[1])? {
                let nodes = [
                    make_pg_int(if p.kind == 1 { JQ_EXISTS } else { JQ_TYPE })?,
                    make_pg_int(i64::from(p.att))?,
                    make_pg_string(&p.keys[0])?,
                    make_pg_int(i64::from(p.mask as i32))?,
                ];
                r.out[0] = pg_slice(1, 0, 0, 0, &nodes, &[])?;
            }
        }
        128 => {
            r.out[0] = jq_run(4, 0, r.a[0], r.a[1])?.map_or(0, |(p, _)| p.vatt as i64 as u64);
        }
        129 => r.out[0] = u64::from(s1_ast_q(31, r.a[0], 0, 0, 0, 1)?[1] != 0),
        130 | 131 => {
            let mode = if entry == 130 { 5 } else { 6 };
            if let Some((_, col)) = jq_run(mode, 0, r.a[0], r.a[1])? {
                // SAFETY: caller provides valid writable `CSiftAggCol*`.
                unsafe { *(r.a[2] as usize as *mut CSiftAggCol) = col };
                r.out[0] = 1;
            }
        }
        132 => {
            let fl = ((s1_ast_q(31, r.a[0], 0, 0, 0, 1)?[0] >> 32) & 3) as u8;
            if let Some((p, col)) = jq_run(7, fl, r.a[0], r.a[1])? {
                let mut pl = keys_to_pg_list(&p.keys)?;
                if p.kind == 4 {
                    let c = pg_make_const(INT8OID, p.num_val as u64, -1, 8, false, true, 0, false)?;
                    pl = pg_list_op(3, [pl, c, 0, 0, 0, 0])?;
                }
                // SAFETY: caller provides writable `CSiftAggCol*`.
                unsafe { *(r.a[2] as usize as *mut CSiftAggCol) = col };
                r.out[0] = 1;
                r.out[1] = pl;
            }
        }
        133 => {
            let (rel, e, mfn, marg) = (r.a[0], r.a[1], r.a[2], r.a[3]);
            if e == 0 || !expr_has_jsonb(e)? {
                r.out[0] = pg_op(4, e, 0, 0)?;
                return Ok(());
            }
            let mut vs = VarsState {
                rel,
                values: (r.i[0] & 1) != 0,
                truth: (r.i[0] & 2) != 0,
                presence: false,
                guarded: false,
                member_fn: mfn,
                member_arg: marg,
                unguarded_members: 0,
            };
            let out = vars_step(e, &mut vs)?;
            if vs.unguarded_members != 0 {
                let _ = s1_bms(2, vs.unguarded_members, 0, 0)?;
            }
            r.out[0] = out;
        }
        134 => {
            let (rel, v, out_ptr) = (r.a[0], r.a[1], r.a[2]);
            let vatt = ((pg_op(10, v, 0, 0)? >> 16) & 0xffff) as i16 as i32;
            let vt = pg_op(10, v, 0, 1)? as u32;
            let sch = rel_leaves_schema(rel)?;
            let leaf = (vatt - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
            if !sch.is_null() && leaf >= 0 && leaf < unsafe { (*sch).ncols } {
                // SAFETY: `sch` is valid and `leaf < (*sch).ncols`.
                let att = unsafe { i32::from((*(*sch).cols.add(leaf as usize)).attno) };
                let is_type = (vatt >= SIFT_AGG_JTYPE_VATT && vatt < SIFT_AGG_JTEXT_VATT)
                    || (vatt >= SIFT_AGG_JPRES_VATT && vatt < SIFT_AGG_JPRES_VATT + SIFT_AGG_JVIRT_SPAN);
                let is_int = vatt >= SIFT_AGG_JINT_VATT && vatt < SIFT_AGG_JINT_VATT + SIFT_AGG_JVIRT_SPAN;
                // SAFETY: caller provides writable `CSiftAggCol*`.
                unsafe {
                    *(out_ptr as usize as *mut CSiftAggCol) = CSiftAggCol {
                        attno: att,
                        typid: vt,
                        scale: 0,
                        jleaf: leaf + 1,
                        jmember: 0,
                        jtype: is_type,
                        jsonb_cast: false,
                        jint: is_int,
                        src: 0,
                        dim: 0,
                        slot: 0,
                        derive: 0,
                        collid: 0,
                    };
                }
                r.out[0] = 1;
            }
        }
        135 => {
            // SAFETY: valid `CSiftAggSpec`.
            let s = unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) };
            let mut vatts = Vec::new();
            let pgl = s.pgexpr as usize as u64;
            for i in 0..(pg_op(1, pgl, 0, 0)? as i64) {
                let ints = pg_op(2, pg_op(2, pgl, 0, i)?, 0, 1)?;
                let ilen = pg_op(1, ints, 0, 0)? as i64;
                let mut at = 1i64;
                while at < ilen {
                    let va = s1_ast_q(2, ints, 0, 0, 0, at)?[0] as i32;
                    if va >= SIFT_AGG_JLEAF_VATT {
                        vatts.push(va);
                    }
                    at += SIFT_AGG_PGX_INTS;
                }
            }
            let vql = s.vqual as usize as u64;
            for i in 0..(pg_op(1, vql, 0, 0)? as i64) {
                collect_vatt_tree(pg_op(2, vql, 0, i)?, &mut vatts)?;
            }
            // SAFETY: `s` is valid.
            r.out[0] = u64::from(unsafe { jsonb_spec_type_clash(s, &vatts) });
        }
        136 => {
            let p = r.a[0] as usize as *const c_char;
            r.out[0] = u64::from(if p.is_null() {
                false
            } else {
                // SAFETY: caller guarantees valid C string.
                jsonb_text_unambiguous(unsafe { CStr::from_ptr(p) }.to_bytes())
            });
        }
        137 => {
            let (rel, op) = (r.a[0], r.a[1]);
            if let Some((p, _)) = jq_run(8, 0, rel, op)? {
                let coll = pg_op(12, op, 0, 2)?;
                let (_, _, index_v) = s1_special_vars()?;
                let v = s1_ast_6(101, [u64::from(index_v), u64::from(TEXTOID), coll, 0, 0, 0], i64::from(SIFT_AGG_JTEXT_VATT + p.leaf), -1)?[0];
                let rhs = pg_op(4, p.aux.0, 0, 0)?;
                let cp = pg_op(4, op, 0, 0)?;
                r.out[0] = s1_ast_6(31, [cp, pg_list_op(2, [v, rhs, 0, 0, 0, 0])?, 0, 0, 0, 0], 36, 0)?[0];
            }
        }
        138 => {
            let (jsonqual, reloid, keys, nkeys_ptr) = (r.a[0], r.a[1], r.a[2], r.a[3]);
            if jsonqual == 0 {
                return Ok(());
            }
            let is_table = r.i[0] != 0;
            let n = pg_op(1, jsonqual, 0, 0)? as i64;
            for i in 0..n {
                let q = pg_op(2, jsonqual, 0, i)?;
                let _ = s1_ast_6(
                    31,
                    [q, reloid, u64::from(is_table), keys, nkeys_ptr, 0],
                    37,
                    JQ_LENGTH,
                )?;
            }
        }
        139 => {
            // Internal callback from C `s1_vars_mut` / `mutate_case` / `mutate_coalesce`
            // SAFETY: `r.a[1]` is `&mut VarsState` on our Rust stack.
            let vs = unsafe { &mut *(r.a[1] as usize as *mut VarsState) };
            let (old_t, old_g) = (vs.truth, vs.guarded);
            if r.i[0] >= 0 {
                vs.truth = (r.i[0] & 1) != 0;
                vs.guarded = (r.i[0] & 2) != 0;
            }
            let res = vars_step(r.a[0], vs);
            if r.i[0] >= 0 {
                vs.truth = old_t;
                vs.guarded = old_g;
            }
            r.out[0] = res?;
        }
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_qual_jsonb: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
