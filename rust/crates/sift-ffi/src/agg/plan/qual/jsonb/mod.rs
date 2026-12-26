//! Full Rust implementation of `src/agg/qual/jsonb.c` (`agg_plan_qual_jsonb.c` 762 LOC),
//! backed by `sift_ht::{jsonb_qual,jsonb_rules,jsonb_vars}`.

#[cfg(feature = "host-pg")]
pub(crate) mod eval;

use core::ffi::{CStr, c_char, c_int};

pub(crate) use crate::agg::plan::consts::TAG_VAR;
use crate::agg::plan::consts::{
    AND_EXPR, F_JSONB_EXISTS, F_JSONB_OBJECT_FIELD_TEXT, F_TEXTEQ, OR_EXPR, SIFT_AGG_JVIRT_SPAN,
    SIFT_AGG_JVIRT_VATT, TAG_BOOLEXPR, TAG_SAOP, TEXTARRAYOID,
};
pub(crate) use crate::agg::plan::consts::{
    F_JSONB_OBJECT_FIELD, IS_NULL_TEST, TAG_BOOLTEST, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST,
    TAG_OPEXPR,
};
use crate::agg::plan::consts::{F_JSONB_TYPEOF, TAG_PARAM};
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;

use crate::agg::plan::s1::host::{
    S1Io, pg_list_op, pg_make_const, pg_make_node, s1_ast_6, s1_ast_q, s1_bms, s1_exec_q,
    s1_special_vars, s1_tree_mut,
};
use crate::agg_core::exec::expr_str::CSiftAggCol;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::unnest_leaf_ffi::{CSiftColDef, CSiftColSchema};
use crate::r3_core_ffi::host_cb::{pg_bool, pg_children, pg_op, pg_slice};

use crate::agg::plan::qual::contains::{contains_quals, map_contains, null_test_folded};
use crate::agg::plan::qual::jsonb_vars::{
    JqEvalOut, JqHost, JqLeafMeta, JqMutNodeInfo, JqNodeId, JqNodeView, JqVarsFlags, JqVarsHost,
    jq_eval, jq_vars_step, jsonb_doc_att, jsonb_spec_type_clash, jsonb_text_unambiguous,
};

pub(crate) const TAG_CASEEXPR: u64 = 10;
pub(crate) const TAG_COALESCE: u64 = 11;
pub(crate) const TAG_COERCEVIAIO: u64 = 30;
use crate::agg::plan::consts::TAG_LIST;

pub(crate) const IS_NOT_NULL_TEST: u64 = 1;
pub(crate) const BOOL_IS_FALSE: u64 = 2;
pub(crate) const BOOL_IS_NOT_TRUE: u64 = 1;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::C_COLLATION_OID;
pub(crate) use crate::agg::plan::consts::DEFAULT_COLLATION_OID;
pub(crate) const COERCE_EXPLICIT_CALL: i64 = 0;

const F_JSONB_EXTRACT_PATH: u32 = 3217;
use crate::agg::plan::consts::F_FLOAT4_JSONB;
use crate::agg::plan::consts::F_FLOAT8_JSONB;
use crate::agg::plan::consts::F_INT2_JSONB;
use crate::agg::plan::consts::F_INT4_JSONB;
use crate::agg::plan::consts::F_INT8_JSONB;
pub(crate) use crate::agg::plan::consts::F_JSONB_CONTAINED;
pub(crate) use crate::agg::plan::consts::F_JSONB_CONTAINS;
pub(crate) use crate::agg::plan::consts::F_JSONB_EQ;
use crate::agg::plan::consts::F_JSONB_EXISTS_ALL;
use crate::agg::plan::consts::F_JSONB_EXISTS_ANY;
use crate::agg::plan::consts::F_JSONB_EXTRACT_PATH_TEXT;
use crate::agg::plan::consts::F_NUMERIC_JSONB;
const F_BOOL_JSONB: u32 = 3556;
pub(crate) use crate::agg::plan::consts::F_JSONB_PATH_EXISTS;
pub(crate) use crate::agg::plan::consts::F_JSONB_PATH_EXISTS_OPR;

pub(crate) const SIFT_AGG_IXPR_VATT: i32 = 1 << 13;
const SIFT_AGG_JLEAF_VATT: i32 = 1 << 14;
pub(crate) const SIFT_AGG_JTYPE_VATT: i32 = SIFT_AGG_JVIRT_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JB_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JF8_VATT;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_JHELD_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JINT_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JPRES_VATT;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_JTEXT_VATT;
use crate::agg::plan::consts::SIFT_AGG_PGX_INTS;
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
pub(crate) fn col_def_has_kinds(d: &CSiftColDef) -> bool {
    d.store != SIFT_COLS_VAR
        && !cstr_from_u64(d.path as usize as u64).is_empty()
        && d.lane == 0
        && (d.flags & SIFT_COLD_DERIVED) == 0
}

#[inline]
pub(crate) fn col_def_is_present(d: &CSiftColDef) -> bool {
    let s = cstr_from_u64(d.path as usize as u64);
    s.len() > 8 && s.ends_with("#present")
}

#[inline]
pub(crate) fn rel_leaves_schema(rel: u64) -> Result<*const CSiftColSchema, SiftError> {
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
        if c.typid == BOOLOID {
            SIFT_AGG_JPRES_VATT
        } else {
            SIFT_AGG_JTYPE_VATT
        }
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
pub(crate) struct VarsState {
    pub(crate) rel: u64,
    values: bool,
    truth: bool,
    presence: bool,
    guarded: bool,
    pub(crate) member_fn: u64,
    pub(crate) member_arg: u64,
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

pub(crate) fn doc_of(rel: u64, e: u64) -> Result<Option<c_int>, SiftError> {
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

pub(crate) fn cstr_from_u64<'a>(p: u64) -> &'a str {
    if p == 0 {
        return "";
    }
    // SAFETY: caller ensures `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p as usize as *const c_char) }
        .to_str()
        .unwrap_or("")
}

pub(crate) fn cstring_text_datum(s: &[u8]) -> Result<u64, SiftError> {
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
                    v.text = Some(
                        unsafe { opt_slice(s[0] as usize as *const u8, s[1] as usize) }.to_vec(),
                    );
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
                    (
                        pg_op(12, e, 0, 3)? as u32,
                        pg_op(12, e, 0, 1)?,
                        pg_op(12, e, 0, 2)? as u32,
                    )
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

    fn leaf_meta(
        &mut self,
        doc: JqNodeId,
        keys: &[Vec<u8>],
        member: bool,
    ) -> Result<JqLeafMeta, SiftError> {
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
        let out = s1_ast_6(
            31,
            [self.rel, path, u64::from(member), 0, 0, 0],
            12,
            i64::from(att),
        )?;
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

pub(crate) fn jq_run(
    mode: u8,
    flags: u8,
    rel: u64,
    e: u64,
) -> Result<Option<(JqEvalOut, CSiftAggCol)>, SiftError> {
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

pub(crate) use crate::agg::plan::qual::jsonb::eval::dispatch;
