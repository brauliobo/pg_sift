//! Safe Rust JSONB AST-pattern compiler & leaf-resolution engine (`src/agg/qual/jsonb.c`).

use sift_host::SiftError;

use crate::jsonb_rules::{
    JQ_ALL_TYPE_MASK, JQ_COLK_SCALAR, JQ_COLS_F8, JQ_IXPR_VATT, JQ_JPRES_VATT, JQ_NT_IS_NOT_NULL,
    JQ_OID_BOOL, JQ_OID_JSONB, JQ_OID_NUMERIC, JQ_OID_TEXT, JQ_OID_TEXTARRAY, JqLeafMeta,
    JsonbMemberLeafCheckArgs, jq_coerce_typid_ok, jq_oid_is_int, jsonb_group_ok, jsonb_leaf_reads,
    jsonb_member_leaf_check, jsonb_object_key, jsonb_text_unambiguous, jsonb_type_bit,
};

/// Opaque PG AST node handle (`0` = null).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct JqNodeId(pub u64);

pub const JQN_VAR: u8 = 1;
pub const JQN_CONST: u8 = 2;
pub const JQN_OP: u8 = 3;
pub(crate) const JQN_FUNC: u8 = 4;
pub(crate) const JQN_COERCE_IO: u8 = 5;
pub(crate) const JQN_SUBSCRIPT: u8 = 6;
pub(crate) const JQN_ARRAY: u8 = 7;
pub(crate) const JQN_NULLTEST: u8 = 8;
pub(crate) const JQN_SAOP: u8 = 9;

pub const JQF_OBJ_FIELD: u8 = 1;
pub const JQF_OBJ_FIELD_TEXT: u8 = 2;
pub(crate) const JQF_EXT_PATH: u8 = 3;
pub(crate) const JQF_EXT_PATH_TEXT: u8 = 4;
pub const JQF_EXISTS: u8 = 5;
pub(crate) const JQF_EXISTS_ANY: u8 = 6;
pub(crate) const JQF_EXISTS_ALL: u8 = 7;
pub const JQF_TYPEOF: u8 = 8;
pub(crate) const JQF_JSONB_EQ: u8 = 9;
pub const JQF_TEXTEQ: u8 = 10;
pub(crate) const JQF_CAST_JSONB: u8 = 11;

/// Bit flags on `JqNodeView.flags`.
pub(crate) const JQNF_ISNULL: u8 = 1 << 0;
pub(crate) const JQNF_ARGISROW: u8 = 1 << 1;
pub(crate) const JQNF_USE_OR: u8 = 1 << 2;
pub const JQNF_COLL_DET: u8 = 1 << 3;
pub(crate) const JQNF_BYTES_EQ: u8 = 1 << 4;
pub(crate) const JQNF_SUB_BAD: u8 = 1 << 5;
pub(crate) const JQNF_NUM_SCALAR: u8 = 1 << 6;
pub(crate) const JQNF_NUM_EXACT: u8 = 1 << 7;

pub const JQ_RES_EXISTS: u8 = 1;
pub const JQ_RES_TYPE: u8 = 2;
pub const JQ_RES_MEMBER: u8 = 3;
pub(crate) const JQ_RES_NUMERIC_EQ: u8 = 4;
pub(crate) const JQ_RES_EXISTS_ANY: u8 = 5;
pub(crate) const JQ_RES_EXISTS_ALL: u8 = 6;

/// Evaluation modes for `jq_eval`.
pub(crate) const JQ_MODE_MEMBER_JSONB: u8 = 0;
pub const JQ_MODE_MEMBER_TEXT: u8 = 1;
pub const JQ_MODE_CHAIN: u8 = 2;
pub const JQ_MODE_QUAL: u8 = 3;
pub(crate) const JQ_MODE_PRESENCE_VATT: u8 = 4;
pub(crate) const JQ_MODE_GROUP: u8 = 5;
pub const JQ_MODE_READ: u8 = 6;
pub(crate) const JQ_MODE_MAP_MEMBER: u8 = 7;
pub(crate) const JQ_MODE_TEXT_QUAL: u8 = 8;
pub(crate) const JQ_MODE_PRESENCE_EXPR: u8 = 9;
pub(crate) const JQ_MODE_PRESENCE_MEMBER: u8 = 10;
pub(crate) const JQ_MODE_TYPEOF_LEAF: u8 = 11;

/// Single inspected PG AST node (RelabelType already stripped).
#[derive(Clone, Debug, Default)]
pub struct JqNodeView {
    pub raw: JqNodeId,
    pub kind: u8,
    pub fn_kind: u8,
    pub sub_kind: u8,
    pub flags: u8,
    pub typid: u32,
    pub varno: i32,
    pub varattno: i32,
    pub arg0: JqNodeId,
    pub arg1: JqNodeId,
    pub list: JqNodeId,
    pub list_len: usize,
    pub text: Option<Vec<u8>>,
    pub num_val: i64,
}

/// Unified result of `jq_eval`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JqEvalOut {
    pub kind: u8,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub empty_keys: bool,
    pub clear_path: bool,
    pub att: i32,
    pub leaf: i32,
    pub vatt: i32,
    pub doc: JqNodeId,
    pub aux: JqNodeId,
    pub typid: u32,
    pub mask: u32,
    pub num_val: i64,
    pub keys: Vec<Vec<u8>>,
}

/// Safe host trait for on-demand PG AST node & leaf inspection.
pub trait JqHost {
    fn inspect(&mut self, id: JqNodeId) -> Result<JqNodeView, SiftError>;
    fn list_node(&mut self, list: JqNodeId, idx: usize) -> Result<JqNodeId, SiftError>;
    fn array_text(&mut self, arr: JqNodeId, idx: usize) -> Result<Option<Vec<u8>>, SiftError>;
    fn leaf_meta(
        &mut self,
        doc: JqNodeId,
        keys: &[Vec<u8>],
        member: bool,
    ) -> Result<JqLeafMeta, SiftError>;
}

fn text_const<H: JqHost>(h: &mut H, id: JqNodeId) -> Result<Option<Vec<u8>>, SiftError> {
    if id.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(id)?;
    if n.kind == JQN_CONST && (n.flags & JQNF_ISNULL) == 0 && n.typid == JQ_OID_TEXT {
        Ok(n.text)
    } else {
        Ok(None)
    }
}

fn path_key<H: JqHost>(h: &mut H, id: JqNodeId) -> Result<Option<Vec<u8>>, SiftError> {
    if id.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(id)?;
    if n.kind == JQN_ARRAY && n.list_len == 1 {
        let e0 = h.list_node(n.list, 0)?;
        return text_const(h, e0);
    }
    if n.kind == JQN_CONST
        && (n.flags & JQNF_ISNULL) == 0
        && n.typid == JQ_OID_TEXTARRAY
        && n.varno == 1
        && n.list_len == 1
    {
        return h.array_text(n.raw, 0);
    }
    Ok(None)
}

fn subscript_keys<H: JqHost>(h: &mut H, n: &JqNodeView) -> Result<Option<Vec<Vec<u8>>>, SiftError> {
    if n.typid != JQ_OID_JSONB || (n.flags & JQNF_SUB_BAD) != 0 || n.list_len == 0 {
        return Ok(None);
    }
    let mut keys = Vec::with_capacity(n.list_len);
    for i in 0..n.list_len {
        let elem = h.list_node(n.list, i)?;
        let Some(k) = text_const(h, elem)? else {
            return Ok(None);
        };
        if !jsonb_object_key(&k) {
            return Ok(None);
        }
        keys.push(k);
    }
    Ok(Some(keys))
}

fn path_member<H: JqHost>(
    h: &mut H,
    n: &JqNodeView,
    as_text: bool,
) -> Result<Option<(JqNodeId, Vec<u8>)>, SiftError> {
    let want_fn = if as_text {
        JQF_EXT_PATH_TEXT
    } else {
        JQF_EXT_PATH
    };
    if (n.kind != JQN_OP && n.kind != JQN_FUNC) || n.fn_kind != want_fn || n.list_len != 2 {
        return Ok(None);
    }
    let Some(key) = path_key(h, n.arg1)? else {
        return Ok(None);
    };
    if !jsonb_object_key(&key) {
        return Ok(None);
    }
    let doc = h.inspect(n.arg0)?;
    Ok((doc.kind == JQN_VAR).then_some((doc.raw, key)))
}

/// Parses `doc -> 'k'`, `doc ->> 'k'`, `doc['k']`, `doc #> '{k}'`, `doc #>> '{k}'`,
/// `jsonb_extract_path[_text]`, and `(doc -> 'k') #>> '{}'`.
pub(crate) fn jq_parse_member<H: JqHost>(
    h: &mut H,
    root: JqNodeId,
    mut as_text: bool,
) -> Result<Option<(JqNodeId, Vec<u8>)>, SiftError> {
    if root.0 == 0 {
        return Ok(None);
    }
    let mut n = h.inspect(root)?;
    if let Some(hit) = path_member(h, &n, as_text)? {
        return Ok(Some(hit));
    }
    if as_text
        && (n.kind == JQN_OP || n.kind == JQN_FUNC)
        && n.fn_kind == JQF_EXT_PATH_TEXT
        && n.list_len == 2
        && n.arg1.0 != 0
    {
        let a1 = h.inspect(n.arg1)?;
        if a1.kind == JQN_CONST
            && (a1.flags & JQNF_ISNULL) == 0
            && a1.typid == JQ_OID_TEXTARRAY
            && a1.varno == 0
        {
            if n.arg0.0 == 0 {
                return Ok(None);
            }
            n = h.inspect(n.arg0)?;
            as_text = false;
        }
    }
    if n.kind == JQN_SUBSCRIPT {
        if as_text {
            return Ok(None);
        }
        let Some(mut keys) = subscript_keys(h, &n)? else {
            return Ok(None);
        };
        if keys.len() != 1 || n.arg0.0 == 0 {
            return Ok(None);
        }
        let doc = h.inspect(n.arg0)?;
        return Ok((doc.kind == JQN_VAR).then_some((doc.raw, keys.swap_remove(0))));
    }
    let want_fn = if as_text {
        JQF_OBJ_FIELD_TEXT
    } else {
        JQF_OBJ_FIELD
    };
    if (n.kind != JQN_OP && n.kind != JQN_FUNC)
        || n.fn_kind != want_fn
        || n.list_len != 2
        || n.arg0.0 == 0
    {
        return Ok(None);
    }
    let doc = h.inspect(n.arg0)?;
    let Some(key) = text_const(h, n.arg1)? else {
        return Ok(None);
    };
    Ok((doc.kind == JQN_VAR).then_some((doc.raw, key)))
}

/// Parses a chain of `->`, `->>`, `#>`, `#>>`, and `['k']` subscripts down to a JSONB `Var`.
pub(crate) fn jq_parse_chain<H: JqHost>(
    h: &mut H,
    mut cur: JqNodeId,
) -> Result<Option<(JqNodeId, Vec<Vec<u8>>)>, SiftError> {
    if cur.0 == 0 {
        return Ok(None);
    }
    let mut rev_chunks: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut n = h.inspect(cur)?;
    loop {
        if n.kind == JQN_SUBSCRIPT {
            let Some(keys) = subscript_keys(h, &n)? else {
                return Ok(None);
            };
            rev_chunks.push(keys);
            cur = n.arg0;
            if cur.0 == 0 {
                return Ok(None);
            }
            n = h.inspect(cur)?;
            continue;
        }
        let is_link = (n.kind == JQN_OP || n.kind == JQN_FUNC)
            && n.list_len == 2
            && matches!(
                n.fn_kind,
                JQF_OBJ_FIELD | JQF_OBJ_FIELD_TEXT | JQF_EXT_PATH | JQF_EXT_PATH_TEXT
            );
        if !is_link {
            break;
        }
        let key = if n.fn_kind == JQF_OBJ_FIELD || n.fn_kind == JQF_OBJ_FIELD_TEXT {
            text_const(h, n.arg1)?
        } else {
            path_key(h, n.arg1)?.filter(|k| jsonb_object_key(k))
        };
        let Some(k) = key else {
            return Ok(None);
        };
        rev_chunks.push(vec![k]);
        cur = n.arg0;
        if cur.0 == 0 {
            return Ok(None);
        }
        n = h.inspect(cur)?;
    }
    if n.kind != JQN_VAR || n.typid != JQ_OID_JSONB {
        return Ok(None);
    }
    let mut path = Vec::new();
    for chunk in rev_chunks.into_iter().rev() {
        path.extend(chunk);
    }
    Ok(Some((n.raw, path)))
}

fn parse_typeof_test<H: JqHost>(
    h: &mut H,
    n: &JqNodeView,
) -> Result<Option<(JqNodeId, u32)>, SiftError> {
    if n.kind == JQN_NULLTEST && n.sub_kind == JQ_NT_IS_NOT_NULL && (n.flags & JQNF_ARGISROW) == 0 {
        return Ok((n.arg0.0 != 0).then_some((n.arg0, JQ_ALL_TYPE_MASK)));
    }
    if n.kind == JQN_OP
        && n.fn_kind == JQF_TEXTEQ
        && n.list_len == 2
        && (n.flags & JQNF_COLL_DET) != 0
    {
        if let Some(name) = text_const(h, n.arg1)? {
            return Ok(Some((n.arg0, jsonb_type_bit(&name))));
        }
        if let Some(name) = text_const(h, n.arg0)? {
            return Ok(Some((n.arg1, jsonb_type_bit(&name))));
        }
        return Ok(None);
    }
    if n.kind == JQN_SAOP
        && (n.flags & JQNF_USE_OR) != 0
        && n.fn_kind == JQF_TEXTEQ
        && (n.flags & JQNF_COLL_DET) != 0
        && n.list_len == 2
        && n.arg1.0 != 0
    {
        let arr = h.inspect(n.arg1)?;
        if arr.kind != JQN_CONST || (arr.flags & JQNF_ISNULL) != 0 || arr.typid != JQ_OID_TEXTARRAY
        {
            return Ok(None);
        }
        let mut mask = 0u32;
        for i in 0..arr.list_len {
            if let Some(name) = h.array_text(arr.raw, i)? {
                mask |= jsonb_type_bit(&name);
            }
        }
        return Ok(Some((n.arg0, mask)));
    }
    Ok(None)
}

fn eval_read<H: JqHost>(h: &mut H, root: JqNodeId) -> Result<Option<JqEvalOut>, SiftError> {
    if root.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(root)?;
    let (inner, typid) = if n.kind == JQN_COERCE_IO {
        if !jq_coerce_typid_ok(n.typid, true) {
            return Ok(None);
        }
        (n.arg0, n.typid)
    } else {
        (n.raw, JQ_OID_TEXT)
    };
    let (doc, keys) = if let Some((doc, k)) = jq_parse_member(h, inner, true)? {
        (doc, vec![k])
    } else if inner.0 != 0 && h.inspect(inner)?.typid == JQ_OID_TEXT {
        let Some((doc, path)) = jq_parse_chain(h, inner)? else {
            return Ok(None);
        };
        if path.len() < 2 {
            return Ok(None);
        }
        (doc, path)
    } else {
        return Ok(None);
    };
    let m = h.leaf_meta(doc, &keys, false)?;
    if m.att <= 0
        || m.leaf < 0
        || m.kind != JQ_COLK_SCALAR
        || !m.has_jsonb
        || !jsonb_leaf_reads(
            m.store,
            m.col_type,
            m.exact_values,
            m.numeric_paths,
            m.int_casts,
            typid,
        )
    {
        return Ok(None);
    }
    Ok(Some(JqEvalOut {
        kind: JQ_RES_MEMBER,
        jint: jq_oid_is_int(typid) || typid == JQ_OID_NUMERIC,
        att: m.att,
        leaf: m.leaf,
        doc,
        typid,
        keys,
        ..JqEvalOut::default()
    }))
}

fn eval_map_member<H: JqHost>(
    h: &mut H,
    root: JqNodeId,
    is_table: bool,
    null_cast_raises: bool,
) -> Result<Option<JqEvalOut>, SiftError> {
    if root.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(root)?;
    if !is_table
        && (n.kind == JQN_OP || n.kind == JQN_FUNC)
        && n.fn_kind == JQF_JSONB_EQ
        && n.list_len == 2
        && n.arg1.0 != 0
    {
        let rhs = h.inspect(n.arg1)?;
        if rhs.kind == JQN_CONST
            && (rhs.flags & JQNF_ISNULL) == 0
            && rhs.typid == JQ_OID_JSONB
            && (rhs.flags & JQNF_NUM_SCALAR) != 0
            && (rhs.flags & JQNF_NUM_EXACT) != 0
            && (-(1i64 << 53)..=(1i64 << 53)).contains(&rhs.num_val)
            && let Some((doc, path)) = jq_parse_chain(h, n.arg0)?
            && !path.is_empty()
        {
            let m = h.leaf_meta(doc, &path, true)?;
            if m.att > 0
                && m.leaf >= 0
                && m.varattno < JQ_IXPR_VATT
                && m.store == JQ_COLS_F8
                && m.kind == JQ_COLK_SCALAR
            {
                return Ok(Some(JqEvalOut {
                    kind: JQ_RES_NUMERIC_EQ,
                    att: m.att,
                    leaf: m.leaf,
                    doc,
                    typid: JQ_OID_BOOL,
                    num_val: rhs.num_val,
                    keys: path,
                    ..JqEvalOut::default()
                }));
            }
        }
    }
    let (doc, path, typid, jsonb_cast) = if n.kind == JQN_FUNC
        && n.fn_kind == JQF_CAST_JSONB
        && n.list_len == 1
        && !null_cast_raises
    {
        let Some((doc, path)) = jq_parse_chain(h, n.arg0)? else {
            return Ok(None);
        };
        (doc, path, n.typid, true)
    } else if (n.kind == JQN_OP || n.kind == JQN_FUNC)
        && n.fn_kind == JQF_EXISTS
        && n.list_len == 2
        && n.arg0.0 != 0
    {
        let doc = h.inspect(n.arg0)?;
        let Some(key) = text_const(h, n.arg1)? else {
            return Ok(None);
        };
        if doc.kind != JQN_VAR {
            return Ok(None);
        }
        (doc.raw, vec![key], JQ_OID_BOOL, false)
    } else {
        let mut typid = if (n.kind == JQN_OP || n.kind == JQN_FUNC) && n.fn_kind == JQF_OBJ_FIELD {
            JQ_OID_JSONB
        } else {
            JQ_OID_TEXT
        };
        let cur = if n.kind == JQN_COERCE_IO {
            typid = n.typid;
            if !jq_coerce_typid_ok(typid, false) {
                return Ok(None);
            }
            n.arg0
        } else {
            n.raw
        };
        if cur.0 == 0 {
            return Ok(None);
        }
        let cn = h.inspect(cur)?;
        if (cn.kind != JQN_OP && cn.kind != JQN_FUNC)
            || (cn.typid != JQ_OID_TEXT && typid != JQ_OID_JSONB)
        {
            return Ok(None);
        }
        let Some((doc, path)) = jq_parse_chain(h, cur)? else {
            return Ok(None);
        };
        (doc, path, typid, false)
    };
    if path.is_empty() {
        return Ok(None);
    }
    let m = h.leaf_meta(doc, &path, true)?;
    if m.att <= 0 || m.leaf < 0 {
        return Ok(None);
    }
    let chk = jsonb_member_leaf_check(JsonbMemberLeafCheckArgs {
        is_table: m.is_table,
        exact_values: m.exact_values,
        path_casts: m.path_casts,
        numeric_paths: m.numeric_paths,
        int_casts: m.int_casts,
        parent: m.parent,
        store: m.store,
        col_type: m.col_type,
        typid,
        jsonb_cast,
        varattno: m.varattno,
    });
    if !chk.ok {
        return Ok(None);
    }
    Ok(Some(JqEvalOut {
        kind: JQ_RES_MEMBER,
        jsonb_cast,
        jint: chk.jint,
        clear_path: chk.clear_path,
        att: m.att,
        leaf: m.leaf,
        doc,
        typid,
        keys: if chk.clear_path { Vec::new() } else { path },
        ..JqEvalOut::default()
    }))
}

fn eval_qual<H: JqHost>(
    h: &mut H,
    root: JqNodeId,
    presence_only: bool,
) -> Result<Option<JqEvalOut>, SiftError> {
    if root.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(root)?;
    if (n.kind == JQN_OP || n.kind == JQN_FUNC)
        && n.fn_kind == JQF_EXISTS
        && n.list_len == 2
        && n.arg0.0 != 0
    {
        let Some(key) = text_const(h, n.arg1)? else {
            return Ok(None);
        };
        let doc = h.inspect(n.arg0)?;
        if doc.kind != JQN_VAR {
            return Ok(None);
        }
        let keys = vec![key];
        let m = h.leaf_meta(doc.raw, &keys, false)?;
        let ok = m.att > 0
            && m.leaf >= 0
            && !m.is_table
            && m.has_jsonb
            && m.key_exists
            && (!presence_only || m.key_presence);
        if !ok {
            return Ok(None);
        }
        return Ok(Some(JqEvalOut {
            kind: JQ_RES_EXISTS,
            att: m.att,
            leaf: m.leaf,
            vatt: JQ_JPRES_VATT + m.leaf,
            doc: doc.raw,
            keys,
            ..JqEvalOut::default()
        }));
    }
    if presence_only {
        return Ok(None);
    }
    let Some((call_id, mask)) = parse_typeof_test(h, &n)? else {
        return Ok(None);
    };
    if call_id.0 == 0 {
        return Ok(None);
    }
    let call = h.inspect(call_id)?;
    if (call.kind != JQN_OP && call.kind != JQN_FUNC)
        || call.fn_kind != JQF_TYPEOF
        || call.list_len != 1
    {
        return Ok(None);
    }
    let Some((doc, key)) = jq_parse_member(h, call.arg0, false)? else {
        return Ok(None);
    };
    let keys = vec![key];
    let m = h.leaf_meta(doc, &keys, false)?;
    if m.att <= 0 || m.leaf < 0 || m.kind != JQ_COLK_SCALAR {
        return Ok(None);
    }
    Ok(Some(JqEvalOut {
        kind: JQ_RES_TYPE,
        att: m.att,
        leaf: m.leaf,
        doc,
        mask,
        keys,
        ..JqEvalOut::default()
    }))
}

fn eval_presence_expr<H: JqHost>(
    h: &mut H,
    root: JqNodeId,
    use_member: bool,
) -> Result<Option<JqEvalOut>, SiftError> {
    if root.0 == 0 {
        return Ok(None);
    }
    let n = h.inspect(root)?;
    if (n.kind != JQN_OP && n.kind != JQN_FUNC) || n.list_len != 2 || n.arg0.0 == 0 {
        return Ok(None);
    }
    let kind = match n.fn_kind {
        JQF_EXISTS if !use_member => JQ_RES_EXISTS,
        JQF_EXISTS_ANY => JQ_RES_EXISTS_ANY,
        JQF_EXISTS_ALL => JQ_RES_EXISTS_ALL,
        _ => return Ok(None),
    };
    let doc = h.inspect(n.arg0)?;
    if doc.kind != JQN_VAR {
        return Ok(None);
    }
    let mut keys = Vec::new();
    if n.fn_kind == JQF_EXISTS {
        let Some(k) = text_const(h, n.arg1)? else {
            return Ok(None);
        };
        keys.push(k);
    } else {
        if n.arg1.0 == 0 {
            return Ok(None);
        }
        let arr = h.inspect(n.arg1)?;
        if arr.kind != JQN_CONST || (arr.flags & JQNF_ISNULL) != 0 || arr.typid != JQ_OID_TEXTARRAY
        {
            return Ok(None);
        }
        for i in 0..arr.list_len {
            if let Some(k) = h.array_text(arr.raw, i)? {
                keys.push(k);
            }
        }
    }
    Ok(Some(JqEvalOut {
        kind,
        empty_keys: keys.is_empty(),
        doc: doc.raw,
        keys,
        ..JqEvalOut::default()
    }))
}

/// Unified entrypoint for all JSONB qual / member / read / chain / typeof queries.
pub fn jq_eval<H: JqHost>(
    h: &mut H,
    mode: u8,
    flags: u8,
    root: JqNodeId,
) -> Result<Option<JqEvalOut>, SiftError> {
    match mode {
        JQ_MODE_MEMBER_JSONB | JQ_MODE_MEMBER_TEXT => Ok(jq_parse_member(
            h,
            root,
            mode == JQ_MODE_MEMBER_TEXT,
        )?
        .map(|(doc, key)| JqEvalOut {
            kind: JQ_RES_MEMBER,
            doc,
            keys: vec![key],
            ..JqEvalOut::default()
        })),
        JQ_MODE_CHAIN => Ok(jq_parse_chain(h, root)?.map(|(doc, keys)| JqEvalOut {
            kind: JQ_RES_MEMBER,
            doc,
            keys,
            ..JqEvalOut::default()
        })),
        JQ_MODE_QUAL => eval_qual(h, root, false),
        JQ_MODE_PRESENCE_VATT => eval_qual(h, root, true),
        JQ_MODE_GROUP => {
            let Some((doc, key)) = jq_parse_member(h, root, false)? else {
                return Ok(None);
            };
            let keys = vec![key];
            let m = h.leaf_meta(doc, &keys, false)?;
            if m.att <= 0
                || m.leaf < 0
                || !m.has_jsonb
                || !jsonb_group_ok(m.kind, m.store, m.col_flags, m.exact_values, m.has_kinds)
            {
                return Ok(None);
            }
            Ok(Some(JqEvalOut {
                kind: JQ_RES_MEMBER,
                att: m.att,
                leaf: m.leaf,
                doc,
                typid: JQ_OID_JSONB,
                ..JqEvalOut::default()
            }))
        }
        JQ_MODE_READ => eval_read(h, root),
        JQ_MODE_MAP_MEMBER => eval_map_member(h, root, (flags & 1) != 0, (flags & 2) != 0),
        JQ_MODE_TEXT_QUAL => {
            if root.0 == 0 {
                return Ok(None);
            }
            let n = h.inspect(root)?;
            if n.kind != JQN_OP
                || n.fn_kind != JQF_TEXTEQ
                || n.list_len != 2
                || (n.flags & JQNF_BYTES_EQ) == 0
                || n.arg0.0 == 0
                || n.arg1.0 == 0
            {
                return Ok(None);
            }
            let mut l = h.inspect(n.arg0)?;
            let mut r = h.inspect(n.arg1)?;
            if l.kind == JQN_CONST && r.kind != JQN_CONST {
                core::mem::swap(&mut l, &mut r);
            }
            if r.kind != JQN_CONST || (r.flags & JQNF_ISNULL) != 0 || r.typid != JQ_OID_TEXT {
                return Ok(None);
            }
            let Some(ctext) = r.text.as_deref() else {
                return Ok(None);
            };
            if !jsonb_text_unambiguous(ctext) {
                return Ok(None);
            }
            let Some(mut parsed) = eval_read(h, l.raw)? else {
                return Ok(None);
            };
            if parsed.typid != JQ_OID_TEXT {
                return Ok(None);
            }
            parsed.aux = r.raw;
            Ok(Some(parsed))
        }
        JQ_MODE_PRESENCE_EXPR | JQ_MODE_PRESENCE_MEMBER => {
            eval_presence_expr(h, root, mode == JQ_MODE_PRESENCE_MEMBER)
        }
        JQ_MODE_TYPEOF_LEAF => {
            if root.0 == 0 {
                return Ok(None);
            }
            let n = h.inspect(root)?;
            if n.kind != JQN_FUNC || n.fn_kind != JQF_TYPEOF || n.list_len != 1 {
                return Ok(None);
            }
            let Some((doc, key)) = jq_parse_member(h, n.arg0, false)? else {
                return Ok(None);
            };
            let keys = vec![key];
            let m = h.leaf_meta(doc, &keys, false)?;
            if m.att <= 0 || m.leaf < 0 || m.kind != JQ_COLK_SCALAR || !m.has_jsonb {
                return Ok(None);
            }
            Ok(Some(JqEvalOut {
                kind: JQ_RES_TYPE,
                att: m.att,
                leaf: m.leaf,
                doc,
                ..JqEvalOut::default()
            }))
        }
        _ => Ok(None),
    }
}
