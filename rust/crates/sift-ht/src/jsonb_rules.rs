//! Safe Rust JSONB leaf-readability, presence-test, guarded-vatt, and type-clash rules
//! (`src/agg/qual/jsonb.c`).

use std::collections::BTreeSet;

/// PG built-in OIDs used in JSONB qual classification.
pub const JQ_OID_BOOL: u32 = 16;
pub const JQ_OID_INT8: u32 = 20;
pub(crate) const JQ_OID_INT2: u32 = 21;
pub const JQ_OID_INT4: u32 = 23;
pub const JQ_OID_TEXT: u32 = 25;
pub(crate) const JQ_OID_FLOAT4: u32 = 700;
pub const JQ_OID_FLOAT8: u32 = 701;
pub(crate) const JQ_OID_TEXTARRAY: u32 = 1009;
pub(crate) const JQ_OID_NUMERIC: u32 = 1700;
pub const JQ_OID_JSONB: u32 = 3802;

/// Leaf / storage / tag constants matching `col/api/leaf.h` and `agg/vclass.h`.
pub const JQ_COLK_SCALAR: u8 = 1;
pub const JQ_COLS_INT: u8 = 1;
pub(crate) const JQ_COLS_F4: u8 = 2;
pub const JQ_COLS_F8: u8 = 3;
pub const JQ_COLS_STR: u8 = 4;
pub(crate) const JQ_COLT_BOOL: u8 = 1;
pub(crate) const JQ_COLT_INT2: u8 = 2;
pub const JQ_COLT_INT4: u8 = 3;
pub(crate) const JQ_COLT_INT8: u8 = 4;
pub(crate) const JQ_COLD_ASTEXT: u16 = 0x0002;

pub(crate) const JQ_TAG_STRING: u32 = 1;
pub(crate) const JQ_TAG_NUMBER: u32 = 2;
pub(crate) const JQ_TAG_BOOLEAN: u32 = 3;
pub(crate) const JQ_TAG_OBJECT: u32 = 4;
pub(crate) const JQ_TAG_ARRAY: u32 = 5;
pub(crate) const JQ_TAG_JNULL: u32 = 7;

pub const JQ_ALL_TYPE_MASK: u32 = (1 << JQ_TAG_STRING)
    | (1 << JQ_TAG_NUMBER)
    | (1 << JQ_TAG_BOOLEAN)
    | (1 << JQ_TAG_OBJECT)
    | (1 << JQ_TAG_ARRAY)
    | (1 << JQ_TAG_JNULL);

pub const JQ_IXPR_VATT: i32 = 1 << 13;
pub(crate) const JQ_JVIRT_VATT: i32 = 3 << 13;
pub(crate) const JQ_JVIRT_SPAN: i32 = 1024;
pub const JQ_JTYPE_VATT: i32 = JQ_JVIRT_VATT;
pub(crate) const JQ_JTEXT_VATT: i32 = JQ_JVIRT_VATT + JQ_JVIRT_SPAN;
pub const JQ_JF8_VATT: i32 = JQ_JVIRT_VATT + 2 * JQ_JVIRT_SPAN;
pub const JQ_JPRES_VATT: i32 = JQ_JVIRT_VATT + 4 * JQ_JVIRT_SPAN;
pub(crate) const JQ_JINT_VATT: i32 = JQ_JVIRT_VATT + 6 * JQ_JVIRT_SPAN;
pub const JQ_JMEMBER_VATT: i32 = JQ_JVIRT_VATT + 7 * JQ_JVIRT_SPAN;

/// PG `BoolTestType` & `NullTestType` discriminants.
pub(crate) const JQ_BT_IS_TRUE: u8 = 0;
pub(crate) const JQ_BT_IS_NOT_TRUE: u8 = 1;
pub const JQ_BT_IS_FALSE: u8 = 2;
pub const JQ_BT_IS_NOT_FALSE: u8 = 3;
pub const JQ_BT_IS_UNKNOWN: u8 = 4;
pub(crate) const JQ_BT_IS_NOT_UNKNOWN: u8 = 5;
pub(crate) const JQ_NT_IS_NOT_NULL: u8 = 1;

/// Presence-test rewrite actions.
pub const JQ_PRES_ACT_NONE: u8 = 0;
pub const JQ_PRES_ACT_RETURN_PRES: u8 = 1;
pub const JQ_PRES_ACT_CONST_FALSE: u8 = 2;
pub(crate) const JQ_PRES_ACT_CONST_TRUE: u8 = 3;
pub const JQ_PRES_ACT_DOC_IS_NULL: u8 = 4;
pub(crate) const JQ_PRES_ACT_DOC_IS_NOT_NULL: u8 = 5;
pub const JQ_PRES_ACT_OR_DOC_IS_NULL: u8 = 6;
pub const JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL: u8 = 7;

/// Compact column IR for `jsonb_type_clash`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JsonbColIr {
    pub jleaf: i32,
    pub jmember: i32,
    pub typid: u32,
    pub jtype: bool,
    pub jint: bool,
}

/// Output of leaf validation.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JsonbLeafCheckOut {
    pub ok: bool,
    pub clear_path: bool,
    pub jint: bool,
}

/// Metadata of a resolved JSONB document leaf returned by the host.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JqLeafMeta {
    pub att: i32,
    pub leaf: i32,
    pub varattno: i32,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub col_flags: u16,
    pub is_table: bool,
    pub has_jsonb: bool,
    pub exact_values: bool,
    pub path_casts: bool,
    pub key_exists: bool,
    pub key_presence: bool,
    pub numeric_paths: bool,
    pub int_casts: bool,
    pub has_kinds: bool,
}

#[inline]
pub(crate) const fn jq_oid_is_int(typid: u32) -> bool {
    matches!(typid, JQ_OID_INT2 | JQ_OID_INT4 | JQ_OID_INT8)
}

#[inline]
pub(crate) const fn jq_coerce_typid_ok(typid: u32, allow_bool: bool) -> bool {
    matches!(
        typid,
        JQ_OID_FLOAT4 | JQ_OID_FLOAT8 | JQ_OID_NUMERIC | JQ_OID_INT2 | JQ_OID_INT4 | JQ_OID_INT8
    ) || (allow_bool && typid == JQ_OID_BOOL)
}

/// Resolves the 1-based shredded JSONB document attribute number (0 if not shredded).
pub fn jsonb_doc_att(
    is_table: bool,
    varattno: i32,
    att_nleaves: &[i32],
    indexkeys: &[i32],
    json_flags: &[bool],
) -> i32 {
    if is_table {
        if varattno > 0 {
            let idx = varattno as usize;
            if idx < att_nleaves.len() && att_nleaves[idx] > 1 {
                return varattno;
            }
        }
        return 0;
    }
    let expr_att = varattno - JQ_IXPR_VATT;
    if expr_att > 0 && (expr_att as usize) <= indexkeys.len() {
        let idx = expr_att as usize;
        if idx < json_flags.len() && json_flags[idx] {
            return expr_att;
        }
        return 0;
    }
    for (i, &key) in indexkeys.iter().enumerate() {
        if key == varattno {
            let idx = i + 1;
            if idx < json_flags.len() && json_flags[idx] {
                return idx as i32;
            }
            return 0;
        }
    }
    0
}

/// Returns true if `key` is strictly an object key (cannot be parsed as a JSON array index).
pub fn jsonb_object_key(key: &[u8]) -> bool {
    let first = key
        .iter()
        .copied()
        .find(|&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c));
    match first {
        None => false,
        Some(b) => !matches!(b, b' ' | b'+' | b'-' | b'0'..=b'9'),
    }
}

/// Maps a PostgreSQL `jsonb_typeof` name to its tag bit (0 for unknown names).
pub fn jsonb_type_bit(name: &[u8]) -> u32 {
    match name {
        b"string" => 1 << JQ_TAG_STRING,
        b"number" => 1 << JQ_TAG_NUMBER,
        b"boolean" => 1 << JQ_TAG_BOOLEAN,
        b"object" => 1 << JQ_TAG_OBJECT,
        b"array" => 1 << JQ_TAG_ARRAY,
        b"null" => 1 << JQ_TAG_JNULL,
        _ => 0,
    }
}

/// Returns true if a text constant cannot be the `->>` text representation of a
/// JSON number, boolean, null, object, or array.
pub fn jsonb_text_unambiguous(s: &[u8]) -> bool {
    let Some(&first) = s.first() else {
        return false;
    };
    if matches!(first, b'0'..=b'9' | b'+' | b'-' | b'.' | b'{' | b'[') {
        return false;
    }
    if s == b"true" || s == b"false" || s == b"null" {
        return false;
    }
    !(s.eq_ignore_ascii_case(b"nan") || s.eq_ignore_ascii_case(b"infinity"))
}

#[inline]
const fn int_leaf_fits(store: u8, col_type: u8, typid: u32) -> bool {
    let width = match typid {
        JQ_OID_INT2 => JQ_COLT_INT2,
        JQ_OID_INT4 => JQ_COLT_INT4,
        _ => JQ_COLT_INT8,
    };
    store == JQ_COLS_INT && col_type >= JQ_COLT_INT2 && col_type <= width
}

#[inline]
pub const fn jsonb_leaf_reads(
    store: u8,
    col_type: u8,
    exact_values: bool,
    numeric_paths: bool,
    int_casts: bool,
    typid: u32,
) -> bool {
    let bool_leaf = store == JQ_COLS_INT && col_type == JQ_COLT_BOOL && exact_values;
    match typid {
        JQ_OID_FLOAT4 => store == JQ_COLS_F4,
        JQ_OID_FLOAT8 => store == JQ_COLS_F8,
        JQ_OID_BOOL => bool_leaf,
        JQ_OID_NUMERIC => numeric_paths && int_casts && int_leaf_fits(store, col_type, JQ_OID_INT8),
        JQ_OID_INT2 | JQ_OID_INT4 | JQ_OID_INT8 => {
            int_casts && int_leaf_fits(store, col_type, typid)
        }
        _ => store == JQ_COLS_STR || bool_leaf,
    }
}

#[inline]
pub const fn jsonb_group_ok(
    kind: u8,
    store: u8,
    flags: u16,
    exact_values: bool,
    has_kinds: bool,
) -> bool {
    kind == JQ_COLK_SCALAR
        && exact_values
        && store == JQ_COLS_STR
        && has_kinds
        && (flags & JQ_COLD_ASTEXT) == 0
}

#[derive(Debug)]
pub struct JsonbMemberLeafCheckArgs {
    pub is_table: bool,
    pub exact_values: bool,
    pub path_casts: bool,
    pub numeric_paths: bool,
    pub int_casts: bool,
    pub parent: i16,
    pub store: u8,
    pub col_type: u8,
    pub typid: u32,
    pub jsonb_cast: bool,
    pub varattno: i32,
}
pub const fn jsonb_member_leaf_check(
    JsonbMemberLeafCheckArgs {
        is_table,
        exact_values,
        path_casts,
        numeric_paths,
        int_casts,
        parent,
        store,
        col_type,
        typid,
        jsonb_cast,
        varattno,
    }: JsonbMemberLeafCheckArgs,
) -> JsonbLeafCheckOut {
    let f8 = typid == JQ_OID_FLOAT8 || (jq_oid_is_int(typid) && store == JQ_COLS_F8);
    let cast = !jsonb_cast
        || exact_values
        || (path_casts
            && if parent < 0 {
                f8 == (store == JQ_COLS_F8)
            } else {
                f8 && store == JQ_COLS_F8
            });
    let reads = if typid == JQ_OID_JSONB || (typid == JQ_OID_BOOL && !jsonb_cast) {
        parent >= 0 && exact_values
    } else if typid == JQ_OID_TEXT && parent >= 0 && store != JQ_COLS_INT && exact_values {
        true
    } else if typid == JQ_OID_BOOL || typid == JQ_OID_TEXT {
        cast && if typid == JQ_OID_BOOL {
            store == JQ_COLS_INT && col_type == JQ_COLT_BOOL
        } else {
            store == JQ_COLS_STR
        }
    } else if typid == JQ_OID_FLOAT4 || typid == JQ_OID_NUMERIC {
        cast && jsonb_leaf_reads(
            store,
            col_type,
            exact_values,
            numeric_paths,
            int_casts,
            typid,
        )
    } else {
        cast && (store == JQ_COLS_F8
            || (jq_oid_is_int(typid) && int_leaf_fits(store, col_type, typid)))
    };
    let text_int = jq_oid_is_int(typid) && !jsonb_cast;
    let map_int = !is_table && exact_values && parent >= 0 && store == JQ_COLS_INT;
    if !reads
        || (text_int
            && (varattno >= JQ_IXPR_VATT
                || (!map_int
                    && ((!exact_values && !path_casts)
                        || (is_table && exact_values)
                        || store != JQ_COLS_F8
                        || parent >= 0))))
    {
        return JsonbLeafCheckOut {
            ok: false,
            clear_path: false,
            jint: false,
        };
    }
    JsonbLeafCheckOut {
        ok: true,
        clear_path: parent < 0 && !jsonb_cast && !text_int,
        jint: typid == JQ_OID_NUMERIC,
    }
}

pub const fn jsonb_presence_action(
    has_bt: bool,
    bt_type: u8,
    negated: bool,
    pres_is_const: bool,
    const_val: bool,
    nullable: bool,
    truth: bool,
) -> u8 {
    if pres_is_const {
        if !truth || (has_bt && (bt_type == JQ_BT_IS_UNKNOWN || bt_type == JQ_BT_IS_NOT_UNKNOWN)) {
            return JQ_PRES_ACT_NONE;
        }
        let keep_null = has_bt && (bt_type == JQ_BT_IS_NOT_TRUE || bt_type == JQ_BT_IS_NOT_FALSE);
        let want = if !has_bt {
            if negated { !const_val } else { const_val }
        } else if bt_type == JQ_BT_IS_TRUE || bt_type == JQ_BT_IS_NOT_FALSE {
            const_val
        } else {
            !const_val
        };
        if !nullable || want == keep_null {
            return if want {
                JQ_PRES_ACT_CONST_TRUE
            } else {
                JQ_PRES_ACT_CONST_FALSE
            };
        }
        return if keep_null {
            JQ_PRES_ACT_DOC_IS_NULL
        } else {
            JQ_PRES_ACT_DOC_IS_NOT_NULL
        };
    }
    if !has_bt && !negated {
        return if !nullable || truth {
            JQ_PRES_ACT_RETURN_PRES
        } else {
            JQ_PRES_ACT_NONE
        };
    }
    if !nullable || !truth || (has_bt && bt_type != JQ_BT_IS_FALSE && bt_type != JQ_BT_IS_NOT_FALSE)
    {
        return JQ_PRES_ACT_NONE;
    }
    if has_bt && bt_type == JQ_BT_IS_NOT_FALSE {
        JQ_PRES_ACT_OR_DOC_IS_NULL
    } else {
        JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL
    }
}

#[inline]
const fn vatt_leaf(attno: i32) -> i32 {
    (attno - JQ_JVIRT_VATT) % JQ_JVIRT_SPAN
}

#[inline]
const fn vatt_is_presence(attno: i32) -> bool {
    attno >= JQ_JPRES_VATT && attno < JQ_JPRES_VATT + JQ_JVIRT_SPAN
}

#[inline]
const fn vatt_raises(attno: i32) -> bool {
    (attno >= JQ_JF8_VATT && attno < JQ_JPRES_VATT) || attno >= JQ_JINT_VATT
}

#[inline]
pub const fn jsonb_vars_vatt_ok(
    is_member: bool,
    guarded: bool,
    vatt: i32,
    typid: u32,
    already_unguarded: bool,
) -> bool {
    if is_member {
        !guarded
            || vatt < JQ_JMEMBER_VATT
            || typid == JQ_OID_TEXT
            || typid == JQ_OID_JSONB
            || already_unguarded
    } else {
        !guarded || !vatt_raises(vatt) || typid != JQ_OID_BOOL
    }
}

pub fn jsonb_type_clash(cols: &[JsonbColIr], vatts: &[i32]) -> bool {
    let mut val_leaves = BTreeSet::new();
    let mut typ_leaves = BTreeSet::new();
    for c in cols {
        if c.jleaf > 0 && c.jmember == 0 {
            let leaf = c.jleaf - 1;
            if c.jtype && c.typid != JQ_OID_BOOL {
                typ_leaves.insert(leaf);
            } else if !c.jtype
                && (c.typid == JQ_OID_FLOAT8
                    || c.typid == JQ_OID_FLOAT4
                    || c.typid == JQ_OID_BOOL
                    || c.jint)
            {
                val_leaves.insert(leaf);
            }
        }
    }
    for &attno in vatts {
        if attno < JQ_JVIRT_VATT {
            continue;
        }
        let leaf = vatt_leaf(attno);
        let is_type = (JQ_JTYPE_VATT..JQ_JTEXT_VATT).contains(&attno) || vatt_is_presence(attno);
        if is_type && !vatt_is_presence(attno) {
            typ_leaves.insert(leaf);
        } else if vatt_raises(attno) && attno < JQ_JMEMBER_VATT {
            val_leaves.insert(leaf);
        }
    }
    val_leaves.iter().any(|l| typ_leaves.contains(l))
}
