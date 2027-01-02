use crate::pg::{node_ptr, planner_list, planner_node, u64_const};
use crate::plan::abi::rewrite::CSiftAggRel;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::mcxt::with_current;
#[cfg(feature = "host-pg")]
pub mod eval;
use crate::guard::opt_slice;
use crate::hooks::{pg_children_iter, pg_fields, pg_node_list};
use crate::pg::NodeOpt;
pub use crate::plan::consts::TAG_VAR;
use crate::plan::consts::{
    AND_EXPR, F_FLOAT4_JSONB, F_FLOAT8_JSONB, F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_JSONB_EXISTS,
    F_JSONB_EXISTS_ALL, F_JSONB_EXISTS_ANY, F_JSONB_EXTRACT_PATH_TEXT, F_JSONB_OBJECT_FIELD_TEXT, F_JSONB_TYPEOF,
    F_NUMERIC_JSONB, F_TEXTEQ, OR_EXPR, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT, SIFT_AGG_PGX_INTS, TAG_BOOLEXPR,
    TAG_LIST, TAG_PARAM, TAG_SAOP, TEXTARRAYOID,
};
pub use crate::plan::consts::{
    F_JSONB_OBJECT_FIELD, IS_NULL_TEST, TAG_BOOLTEST, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR,
};
use crate::plan::qual::contains::{contains_quals, map_contains, null_test_folded};
use crate::plan::qual::jsonb_vars::{
    JqEvalOut, JqHost, JqLeafMeta, JqMutNodeInfo, JqNodeId, JqNodeView, JqVarsFlags, JqVarsHost, jq_eval, jq_vars_step,
    jsonb_doc_att, jsonb_spec_type_clash, jsonb_text_unambiguous,
};
use crate::plan::s1::host::{S1Io, pg_make_const, s1_special_vars};
use crate::plan::s1::qual::jsonb;
use core::ffi::{CStr, c_char, c_int};
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLS_STR, SIFT_COLS_VAR};
use sift_abi::ffi::CSiftColDef;
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftColSchema;
pub use sift_pg_agg_exec::shared::plan::qual_jsonb::{TAG_CASEEXPR, TAG_COALESCE, TAG_COERCEVIAIO};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub const IS_NOT_NULL_TEST: u64 = 1;
pub const BOOL_IS_FALSE: u64 = 2;
pub const BOOL_IS_NOT_TRUE: u64 = 1;
pub use crate::abi::consts::C_COLLATION_OID;
pub use crate::plan::consts::DEFAULT_COLLATION_OID;
pub const COERCE_EXPLICIT_CALL: i64 = 0;
pub(crate) const F_JSONB_EXTRACT_PATH: u32 = 3217;
pub use crate::plan::consts::{F_JSONB_CONTAINED, F_JSONB_CONTAINS, F_JSONB_EQ};
const F_BOOL_JSONB: u32 = 3556;
pub use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub use crate::abi::consts::SIFT_AGG_JTEXT_VATT;
use crate::abi::consts::{SIFT_AGG_JB_VATT, SIFT_AGG_JF8_VATT};
use crate::abi::consts::{SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JPRES_VATT};
pub use crate::plan::consts::{F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR};
pub use crate::plan::consts::{SIFT_AGG_IXPR_VATT_INT as SIFT_AGG_IXPR_VATT, SIFT_AGG_JTYPE_VATT};
use sift_abi::agg::JSON_LEAF_VIRTUAL_ATT as SIFT_AGG_JLEAF_VATT;
const JQ_EXISTS: i64 = 1;
const JQ_TYPE: i64 = 2;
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
        F_FLOAT4_JSONB | F_FLOAT8_JSONB | F_NUMERIC_JSONB | F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB
        | F_BOOL_JSONB => 11,
        _ => 0,
    }
}
#[inline]
pub(crate) fn col_input_attno(c: &CSiftAggCol) -> i32 {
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
#[derive(Default, Debug)]
pub struct VarsState<'pg> {
    pub rel: Option<&'pg CSiftAggRel>,
    values: bool,
    truth: bool,
    presence: bool,
    guarded: bool,
    pub member_plan: NodeOpt<'pg>,
    unguarded_members: u64,
}
impl VarsState<'_> {
    pub(crate) fn resolve_member(&self, expr: NodeOpt<'_>) -> Result<(i32, u32), SiftError> {
        crate::plan::cte::cols_api::member_vatt_rs(self.member_plan, expr)
    }
}
fn expr_has_jsonb_rec(mut n: u64, depth: u32) -> Result<bool, SiftError> {
    loop {
        if n == 0 {
            return Ok(false);
        }
        let tag = pg_fields::tag(planner_node(&node_ptr(n)));
        if tag == TAG_VAR {
            let att = ((pg_fields::var_info(planner_node(&node_ptr(n))) >> 16) & 0xffff) as i16;
            let vt = pg_fields::var_type(planner_node(&node_ptr(n))) as u32;
            return Ok(vt == JSONBOID || att > MAX_TUPLE_ATTR || att < 0);
        } else if tag == TAG_CONST {
            return Ok((pg_fields::const_info(planner_node(&node_ptr(n))) as u32) == JSONBOID);
        } else if tag == TAG_PARAM {
            return Ok(((native_ast::param(n as *const _) >> 32) as u32) == JSONBOID);
        } else if tag == TAG_FUNCEXPR {
            if (pg_fields::result_type(planner_node(&node_ptr(n))) as u32) == JSONBOID {
                return Ok(true);
            }
        } else if tag == 54 && jsonb::subscriptingref_refcontainertype(n)? != 0 {
            return Ok(true);
        }
        if depth >= 64 {
            return expr_has_jsonb_iter(n);
        }
        let mut found = false;
        let mut single: u64 = 0;
        let mut count = 0u32;
        if let Some(stopped) =
            crate::plan::host::client::try_visit_expr_children::<SiftError>(node_ptr(n), false, |ch| {
                let c = crate::plan::join::pg::u64_p(ch);
                if count == 0 {
                    single = c;
                    count = 1;
                    return Ok(false);
                }
                if count == 1 {
                    if expr_has_jsonb_rec(single, depth + 1)? {
                        found = true;
                        return Ok(true);
                    }
                    count = 2;
                }
                if expr_has_jsonb_rec(c, depth + 1)? {
                    found = true;
                    return Ok(true);
                }
                Ok(false)
            })?
        {
            if stopped || found {
                return Ok(true);
            }
            if count == 1 {
                n = single;
                continue;
            }
            return Ok(false);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            if expr_has_jsonb_rec(ch, depth + 1)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
}
#[cold]
fn expr_has_jsonb_iter(root: u64) -> Result<bool, SiftError> {
    let mut stack = sift_host::StackVec::<u64, 32>::new();
    stack.push(root);
    while let Some(n) = stack.pop() {
        let tag = pg_fields::tag(planner_node(&node_ptr(n)));
        if tag == TAG_VAR {
            let att = ((pg_fields::var_info(planner_node(&node_ptr(n))) >> 16) & 0xffff) as i16;
            let vt = pg_fields::var_type(planner_node(&node_ptr(n))) as u32;
            if vt == JSONBOID || att > MAX_TUPLE_ATTR || att < 0 {
                return Ok(true);
            }
            continue;
        } else if tag == TAG_CONST {
            if (pg_fields::const_info(planner_node(&node_ptr(n))) as u32) == JSONBOID {
                return Ok(true);
            }
            continue;
        } else if tag == TAG_PARAM {
            if ((native_ast::param(n as *const _) >> 32) as u32) == JSONBOID {
                return Ok(true);
            }
            continue;
        } else if tag == TAG_FUNCEXPR {
            if (pg_fields::result_type(planner_node(&node_ptr(n))) as u32) == JSONBOID {
                return Ok(true);
            }
        } else if tag == 54 && jsonb::subscriptingref_refcontainertype(n)? != 0 {
            return Ok(true);
        }
        if crate::plan::host::client::try_visit_expr_children::<core::convert::Infallible>(node_ptr(n), false, |ch| {
            stack.push(crate::plan::join::pg::u64_p(ch));
            Ok(false)
        })
        .is_ok_and(|res| res.is_some())
        {
            continue;
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}
pub fn doc_of(rel: Option<&CSiftAggRel>, e: NodeOpt<'_>) -> Result<Option<c_int>, SiftError> {
    let v = pg_fields::strip(planner_node(&e.as_ptr().cast())).as_ptr().cast::<PgNode>();
    if v.is_null() || pg_fields::tag(planner_node(&v.cast())) != TAG_VAR {
        return Ok(None);
    }
    let Some(rel) = rel else { return Ok(None) };
    let vp = pg_fields::var_info(planner_node(&v.cast()));
    let vno = (vp & 0xffff) as u32;
    let vatt = ((vp >> 16) & 0xffff) as i16;
    let vls = (vp >> 32) & 0xffff;
    let vt = pg_fields::var_type(planner_node(&v.cast())) as u32;
    if vno != rel.relid || vls != 0 || vt != JSONBOID {
        return Ok(None);
    }
    let att_info = jsonb::aggrel_relid_fields(rel)?;
    let is_table = !rel.table.is_null();
    let res = unsafe {
        if is_table {
            let nleaves = opt_slice(u64_const::<c_int>(att_info.0), att_info.1 as usize);
            jsonb_doc_att(true, c_int::from(vatt), nleaves, &[], &[])
        } else {
            let keys = opt_slice(u64_const::<c_int>(att_info.0), att_info.1 as usize);
            let jf = opt_slice(u64_const::<bool>(att_info.2), att_info.3 as usize);
            jsonb_doc_att(false, c_int::from(vatt), &[], keys, jf)
        }
    };
    Ok((res > 0).then_some(res))
}
pub fn cstr_opt_ref<'a>(p: Option<PgRef<'a, c_char>>) -> &'a str {
    let Some(ptr) = p else {
        return "";
    };
    // SAFETY: `ptr` points to a live NUL-terminated C string from schema metadata.
    unsafe { CStr::from_ptr(ptr.as_ptr()) }.to_str().unwrap_or("")
}
struct S1JqHost<'a, 'pg> {
    rel: Option<&'pg CSiftAggRel>,
    vs: Option<&'a mut VarsState<'pg>>,
}
impl JqHost for S1JqHost<'_, '_> {
    fn inspect(&mut self, id: JqNodeId) -> Result<JqNodeView, SiftError> {
        let e = pg_fields::strip(planner_node(&node_ptr(id.0))).as_ptr().cast::<PgNode>();
        let mut v = JqNodeView {
            raw: JqNodeId((e) as usize as u64),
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
        if e.is_null() {
            return Ok(v);
        }
        match pg_fields::tag(planner_node(&e.cast())) {
            TAG_VAR => {
                let vp = pg_fields::var_info(planner_node(&e.cast()));
                v.kind = 1;
                v.typid = pg_fields::var_type(planner_node(&e.cast())) as u32;
                v.varno = (vp & 0xffff) as i32;
                v.varattno = ((vp >> 16) & 0xffff) as i16 as i32;
            }
            TAG_CONST => {
                let ci = pg_fields::const_info(planner_node(&e.cast()));
                v.kind = 2;
                v.typid = ci as u32;
                if (ci >> 32) != 0 {
                    v.flags = 1;
                } else if v.typid == TEXTOID {
                    let s = jsonb::text_cstring(unsafe { PgRef::from_raw(e.cast()) })?;
                    v.text = Some(unsafe { opt_slice(u64_const::<u8>(s.0), s.1 as usize) }.to_vec());
                } else if v.typid == TEXTARRAYOID {
                    let a = jsonb::text_cstring(unsafe { PgRef::from_raw(e.cast()) })?;
                    v.varno = a.0 as u32 as i32;
                    v.list_len = a.1 as usize;
                } else if v.typid == JSONBOID {
                    let j = jsonb::text_cstring(unsafe { PgRef::from_raw(e.cast()) })?;
                    if j.0 != 0 {
                        v.flags = 64 | if j.1 != 0 { 128 } else { 0 };
                        v.num_val = j.2 as i64;
                    }
                }
            }
            TAG_OPEXPR | TAG_FUNCEXPR => {
                let is_op = pg_fields::tag(planner_node(&e.cast())) == TAG_OPEXPR;
                let (fnoid, args, coll) = if is_op {
                    (
                        native_ast::opcode(e.cast_const())? as u32,
                        pg_fields::op_args(crate::pg::planner_operator(&e.cast())).as_ptr().cast::<sift_abi::PgList>(),
                        pg_fields::op_collation(crate::pg::planner_operator(&e.cast())) as u32,
                    )
                } else {
                    (
                        pg_fields::function(planner_node(&e.cast())) as u32,
                        pg_fields::func_args(planner_node(&e.cast())).as_ptr().cast::<PgList>(),
                        0,
                    )
                };
                v.kind = if is_op { 3 } else { 4 };
                v.fn_kind = jq_fn_tag(fnoid);
                v.typid = native_ast::expr_type(e.cast_const())? as u32;
                v.list_len = planner_list(&args.cast()).len();
                if v.list_len >= 1 {
                    v.arg0 = JqNodeId(native_ast::nth(args.cast_const(), 0));
                }
                if v.list_len >= 2 {
                    v.arg1 = JqNodeId(native_ast::nth(args.cast_const(), 1));
                }
                if is_op && fnoid == F_TEXTEQ {
                    let det = jsonb::coll_det(u64::from(coll))? != 0;
                    let beq = native_ast::byte_equal(u32::from(coll))? != 0;
                    v.flags = if det { 8 } else { 0 } | if beq { 16 } else { 0 };
                }
            }
            TAG_COERCEVIAIO => {
                v.kind = 5;
                v.typid = native_ast::expr_type(e.cast_const())? as u32;
                v.arg0 = JqNodeId(jsonb::jsonb_list_ptr(unsafe { PgRef::from_raw(e.cast()) })?);
            }
            TAG_NULLTEST => {
                let nf = native_ast::null_test(e.cast_const());
                v.kind = 8;
                v.sub_kind = (nf & 0xff) as u8;
                v.flags = if ((nf >> 8) & 1) != 0 { 2 } else { 0 };
                v.arg0 = JqNodeId(native_ast::null_arg(e.cast_const()));
            }
            TAG_SAOP => {
                let sp = native_ast::scalar_op(e.cast_const());
                let opno = (sp & 0xffff_ffff) as u32;
                let use_or = (sp >> 32) != 0;
                let args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(e.cast_const()));
                let coll = native_ast::scalar_collation(e.cast_const()) as u32;
                v.kind = 9;
                v.fn_kind = jq_fn_tag(jsonb::operator_info(u64::from(opno))? as u32);
                let det = jsonb::coll_det(u64::from(coll))? != 0;
                v.flags = if use_or { 4 } else { 0 } | if det { 8 } else { 0 };
                v.list_len = planner_list(&args.cast()).len();
                if v.list_len >= 1 {
                    v.arg0 = JqNodeId(native_ast::nth(args.cast_const(), 0));
                }
                if v.list_len >= 2 {
                    v.arg1 = JqNodeId(native_ast::nth(args.cast_const(), 1));
                }
            }
            _ => {
                let ex = jsonb::subscriptingref_refexpr_fields(unsafe { PgRef::from_raw(e.cast()) })?;
                let tag = ex.0 >> 32;
                if tag == 1 {
                    v.kind = 6;
                    v.typid = ex.0 as u32;
                    v.flags = if ex.3 != 0 { 32 } else { 0 };
                    v.arg0 = JqNodeId(ex.1);
                    v.list = JqNodeId(ex.2);
                    v.list_len = planner_list(&node_ptr(ex.2)).len();
                } else if tag == 2 {
                    v.kind = 7;
                    v.list = JqNodeId(ex.2);
                    v.list_len = planner_list(&node_ptr(ex.2)).len();
                }
            }
        }
        Ok(v)
    }
    fn list_node(&mut self, list: JqNodeId, idx: usize) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(native_ast::nth(list.0 as *const _, idx as i64)))
    }
    fn array_text(&mut self, arr: JqNodeId, idx: usize) -> Result<Option<Vec<u8>>, SiftError> {
        let out = jsonb::const_value(unsafe { PgRef::from_raw(node_ptr(arr.0)) }, idx as i64)?;
        if out.0 == 0 {
            Ok(None)
        } else {
            Ok(Some(unsafe { opt_slice(u64_const::<u8>(out.1), out.2 as usize) }.to_vec()))
        }
    }
    fn leaf_meta(&mut self, doc: JqNodeId, keys: &[Vec<u8>], member: bool) -> Result<JqLeafMeta, SiftError> {
        let mut path_nodes = Vec::with_capacity(keys.len());
        for k in keys {
            path_nodes.push(make_pg_string(k)?);
        }
        let path = if path_nodes.is_empty() { 0 } else { pg_node_list(&path_nodes, false)? };
        let Some(att) = doc_of(self.rel, crate::pg::opt_abi(planner_node::<sift_pg_sys::pg::Node>(&node_ptr(doc.0))))?
        else {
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
        let vatt = ((pg_fields::var_info(planner_node(&node_ptr(doc.0))) >> 16) & 0xffff) as i16 as i32;
        let out = jsonb::json_path_leaf(self.rel, path, u64::from(member), i64::from(att))?;
        let leaf = (out.0 & 0xffff_ffff) as i32;
        let b = out.1;
        let cinfo = out.2;
        let parent = (out.0 >> 32) as i16;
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
pub fn jq_run(
    mode: u8,
    flags: u8,
    rel: Option<&CSiftAggRel>,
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
pub fn col_def_has_kinds(d: &CSiftColDef) -> bool {
    d.store != SIFT_COLS_VAR
        && !cstr_opt_ref(unsafe { PgRef::from_raw(d.path) }).is_empty()
        && d.lane == 0
        && (d.flags & SIFT_COLD_DERIVED) == 0
}
pub(super) fn leaf_columns(schema: &CSiftColSchema) -> &[CSiftColDef] {
    schema.cols()
}
pub fn rel_leaves_schema(rel: Option<&CSiftAggRel>) -> Result<Option<&CSiftColSchema>, SiftError> {
    let Some(rel) = rel else { return Ok(None) };
    Ok(unsafe { u64_const::<CSiftColSchema>(jsonb::features(Some(rel))?.3).as_ref() })
}
pub(crate) fn expr_has_jsonb(root: u64) -> Result<bool, SiftError> {
    expr_has_jsonb_rec(root, 0)
}
pub fn cstring_text_datum(s: &[u8]) -> Result<u64, SiftError> {
    with_current(|memory| jsonb::text_with_len(memory, s).map(|node| crate::pg::p2u(node.as_ptr())))
}
fn make_pg_string(s: &[u8]) -> Result<u64, SiftError> {
    with_current(|memory| jsonb::duplicate_n(memory, s).map(|node| crate::pg::p2u(node.as_ptr())))
}
fn make_pg_int(v: i64) -> Result<u64, SiftError> {
    Ok((jsonb::make_integer(v)?) as usize as u64)
}
