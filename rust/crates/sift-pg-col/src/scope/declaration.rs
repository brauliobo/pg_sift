use super::ffi;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, attribute_info, sift_r3_proj_quote_ident, sift_r3_raise_err_try,
};
use crate::am::tramps::sift_col_is_index;
use crate::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
use crate::host::f1::sift_conn_integer_type;
use crate::leaves::access;
use crate::pg_prim::{sift_cpg_ereport_msg, sift_cpg_get_attname};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::SiftScopeSpec;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::externs::get_atttype;
use sift_pg_base::pg::{OpenRel, RelFields};
use sift_pg_sys::pg::get_attnum;
use std::format;
pub const NOTICE_ELEVEL: c_int = 18;
unsafe extern "C" {
    pub(super) static sift_scope_max_multiplicity: f64;
}
pub(super) use crate::common::cstr_lossy;
pub(super) fn raise_err(tag: c_int, msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    let m = sift_pg_base::cstr::cstring_lossy(msg);
    let d = detail.map(|s| sift_pg_base::cstr::cstring_lossy(s));
    let h = hint.map(|s| sift_pg_base::cstr::cstring_lossy(s));
    unsafe {
        host_result!(sift_r3_raise_err_try(
            tag,
            m.as_ptr(),
            d.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            h.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
        ))
    }
}
pub(super) fn notice_err(msg: &str, detail: Option<&str>, hint: Option<&str>) -> Result<(), SiftError> {
    let m = sift_pg_base::cstr::cstring_lossy(msg);
    let d = detail.map(|s| sift_pg_base::cstr::cstring_lossy(s));
    let h = hint.map(|s| sift_pg_base::cstr::cstring_lossy(s));
    unsafe {
        host_result!(sift_cpg_ereport_msg(
            NOTICE_ELEVEL,
            m.as_ptr(),
            d.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            h.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
        ))
    }
}
#[repr(C)]
#[derive(Debug, Default)]
pub struct SpecView {
    pub key_name: *const c_char,
    pub fk: *const c_char,
    pub schema: *const c_char,
    pub name: *const c_char,
    pub a: *const c_char,
    pub b: *const c_char,
    pub index_name: *const c_char,
    pub text: *const c_char,
    pub cols_list: *mut sift_abi::PgList,
    pub max_mult: f64,
    pub has_joined: bool,
    pub has_cols: bool,
}
pub(super) struct Declaration<'a> {
    pub key_name: &'a CStr,
    pub fk: &'a CStr,
    pub schema: Option<&'a CStr>,
    pub name: &'a CStr,
    pub a: &'a CStr,
    pub b: &'a CStr,
    pub index_name: Option<&'a CStr>,
    pub text: &'a CStr,
    cols: Option<&'a sift_abi::PgList>,
    pub max_mult: f64,
    pub has_joined: bool,
}
impl Declaration<'_> {
    pub(super) fn columns(&self) -> Option<impl Iterator<Item = &CStr>> {
        // SAFETY: the declaration owns a List of column names for this borrow.
        self.cols.map(|cols| unsafe {
            sift_pg_base::pg::list_iter::<c_char>(cols)
                .map(|name| if name.is_null() { c"" } else { CStr::from_ptr(name) })
        })
    }
}
pub(super) fn read_spec(spec: &SiftScopeSpec, hop: i64) -> Declaration<'_> {
    let mut v = SpecView::default();
    // SAFETY: all strings and the column list belong to the live declaration.
    unsafe {
        ffi::sift_sc_spec_view(spec, hop as i32, &mut v);
        let text = |p: *const c_char| (!p.is_null()).then(|| CStr::from_ptr(p));
        Declaration {
            key_name: text(v.key_name).unwrap_or(c""),
            fk: text(v.fk).unwrap_or(c""),
            schema: text(v.schema),
            name: text(v.name).unwrap_or(c""),
            a: text(v.a).unwrap_or(c""),
            b: text(v.b).unwrap_or(c""),
            index_name: text(v.index_name),
            text: text(v.text).unwrap_or(c""),
            cols: v.cols_list.as_ref(),
            max_mult: v.max_mult,
            has_joined: v.has_joined,
        }
    }
}
pub(super) fn relation_column(
    rel: &HostRel,
    sv: &Declaration<'_>,
    col_name: &CStr,
    via: bool,
    key: bool,
) -> Result<i16, SiftError> {
    unsafe {
        let rid = rel.oid();
        let att = get_attnum(rid, col_name.as_ptr());
        let (kn, rn, cn) = (sv.key_name.to_string_lossy(), sv.name.to_string_lossy(), col_name.to_string_lossy());
        if att == 0 {
            raise_err(5, &format!("scope \"{kn}\": relation \"{rn}\" has no column \"{cn}\""), None, None)?;
        }
        let mut rc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel.as_ptr(), att, &mut rc))?;
        if rc.is_virtual {
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" is a virtual generated column"),
                None,
                Some("A virtual column stores nothing for the scope to read: name a stored column."),
            )?;
        }
        let typid = rc.typid;
        let why: *const c_char = if key && sift_scope_word_type(typid) { ptr::null() } else { rc.refusal };
        if !why.is_null() {
            let ws = cstr_lossy(why);
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" {ws}"),
                None,
                Some("The member and scope key columns are int2, int4, int8, text, varchar or uuid columns."),
            )?;
        }
        if via && !sift_conn_integer_type(typid) {
            let ty = cstr_lossy(rc.label);
            raise_err(
                2,
                &format!(
                    "scope \"{kn}\": the group column \"{cn}\" of \"{rn}\" is of type {ty}, which a scope of two paths does not take as a group"
                ),
                None,
                Some(
                    "The group column that joins the two relations of the second path is an int2, int4 or int8 column; the member and the scope key may be text, varchar or uuid.",
                ),
            )?;
        }
        let aq = attribute_info(crate::am::relation_access::rel_info(rel).desc, att);
        if !aq.not_null && !sv.has_joined {
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" is nullable"),
                None,
                Some("Declare the member and scope key columns NOT NULL: a pair has both keys."),
            )?;
        }
        Ok(att)
    }
}
pub(super) fn open_table_and_cols(
    heap: &HostRel,
    spec: &SiftScopeSpec,
    hop: i64,
) -> Result<(OpenRel, i16, i16), SiftError> {
    unsafe {
        let sv = read_spec(spec, hop);
        let hoid = heap.oid();
        let roid = crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, ACCESS_SHARE_LOCK, false)?;
        let (kn, rn) = (sv.key_name.to_string_lossy(), sv.name.to_string_lossy());
        if roid == hoid {
            raise_err(
                2,
                &format!("scope \"{kn}\": the scope relation is the table of the index"),
                None,
                Some("Name the table of (member, scope key) pairs."),
            )?;
        }
        let rel = super::decl::open_scope_table(roid)?;
        if !crate::am::relation_access::cm_rel_info(rel.as_ptr().cast()).plain_heap {
            raise_err(
                2,
                &format!("scope \"{kn}\": \"{rn}\" is not a plain heap table"),
                None,
                Some(
                    "The scope relation is a heap table that is not partitioned: a view or a partitioned table is not supported.",
                ),
            )?;
        }
        let (mut rc, mut hc) = (ffi::ScopeColumn::default(), ffi::ScopeColumn::default());
        host_result!(ffi::sift_sc_column(rel.as_ptr(), 0, &mut rc))?;
        host_result!(ffi::sift_sc_column(heap.as_ptr(), 0, &mut hc))?;
        if rc.temporary && !hc.temporary {
            raise_err(
                2,
                &format!("scope \"{kn}\": \"{rn}\" is a temporary table"),
                Some(
                    "The index depends on the btree and the journal of the scope relation, so it would be dropped with the table when the session ends.",
                ),
                Some("Name a permanent table of pairs."),
            )?;
        }
        let a = relation_column(&rel, &sv, sv.a, hop != 0, false)?;
        let b = relation_column(&rel, &sv, sv.b, false, hop == 0)?;
        if a == b {
            raise_err(
                2,
                &format!("scope \"{kn}\": the member and scope key columns are the same column"),
                None,
                Some("A scope relation has two columns: the member key and the scope key."),
            )?;
        }
        Ok((rel, a, b))
    }
}
pub(super) fn check_select(spec: &SiftScopeSpec, rel: &HostRel, att: i16) -> Result<(), SiftError> {
    unsafe {
        let mut rc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel.as_ptr(), att, &mut rc))?;
        if rc.selectable {
            return Ok(());
        }
        let sv = read_spec(spec, 0);
        let mut uc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel.as_ptr(), 0, &mut uc))?;
        let oid = rel.oid();
        let col = sift_cpg_get_attname(oid, att)?;
        let qcol = sift_r3_proj_quote_ident(&col)?;
        let qrole = sift_r3_proj_quote_ident(core::ffi::CStr::from_ptr(uc.label))?;
        let qtbl = crate::am::relation_access::sift_r3_proj_source_qualname(oid)?;
        let (kn, rname, cs, qcs) =
            (sv.key_name.to_string_lossy(), rel.name(), col.to_string_lossy(), qcol.to_string_lossy());
        let (qts, qrs) = (qtbl, qrole.to_string_lossy());
        raise_err(
            17,
            &format!("scope \"{kn}\": permission denied for column \"{cs}\" of table \"{rname}\""),
            Some(&format!(
                "A scope index reads the pairs of \"{rname}\" when it is built (CREATE INDEX, REINDEX): the role that builds it needs SELECT on the columns the scope reads."
            )),
            Some(&format!("GRANT SELECT ({qcs}) ON {qts} TO {qrs}.")),
        )
    }
}
pub(super) fn check_same_type(
    spec: &SiftScopeSpec,
    role: &str,
    x: &HostRel,
    xa: i16,
    y: &HostRel,
    ya: i16,
) -> Result<(), SiftError> {
    unsafe {
        let (mut xc, mut yc) = (ffi::ScopeColumn::default(), ffi::ScopeColumn::default());
        host_result!(ffi::sift_sc_column(x.as_ptr().cast(), xa, &mut xc))?;
        host_result!(ffi::sift_sc_column(y.as_ptr().cast(), ya, &mut yc))?;
        if xc.typid == yc.typid {
            return Ok(());
        }
        let sv = read_spec(spec, 0);
        let xan = sift_cpg_get_attname(x.oid(), xa)?;
        let yan = sift_cpg_get_attname(y.oid(), ya)?;
        let (kn, xs, xn, xt) = (sv.key_name.to_string_lossy(), xan.to_string_lossy(), x.name(), cstr_lossy(xc.label));
        let (ys, yn, yt) = (yan.to_string_lossy(), y.name(), cstr_lossy(yc.label));
        raise_err(
            14,
            &format!(
                "scope \"{kn}\": the {role} columns \"{xs}\" of \"{xn}\" ({xt}) and \"{ys}\" of \"{yn}\" ({yt}) differ in type"
            ),
            None,
            Some("The columns a scope joins are of one type: change a column or the declaration."),
        )
    }
}
pub fn scope_relation_rs(
    heap: &HostRel,
    index: &HostRel,
    spec: &SiftScopeSpec,
) -> Result<(OpenRel, i16, i16), SiftError> {
    unsafe {
        let sv = read_spec(spec, 0);
        let hoid = heap.oid();
        let (kn, fks) = (sv.key_name.to_string_lossy(), sv.fk.to_string_lossy());
        let fk = get_attnum(hoid, sv.fk.as_ptr());
        let fk_ix = if fk != 0 {
            let mut ic_res = i64::from(fk);
            host_result!(access::sift_cm_index_column(index.as_ptr().cast(), &mut ic_res))?;
            ic_res as i16
        } else {
            0
        };
        if fk == 0 || fk_ix == 0 {
            raise_err(
                5,
                &format!("scope \"{kn}\": \"{fks}\" is not a column of this index"),
                None,
                Some("Name the column of the index that holds the member key."),
            )?;
        }
        let mut hc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(heap.as_ptr(), fk, &mut hc))?;
        if !hc.refusal.is_null() {
            let ws = cstr_lossy(hc.refusal);
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{fks}\" {ws}"),
                None,
                Some("The member key is an int2, int4, int8, text, varchar or uuid column."),
            )?;
        }
        let named = get_attnum(hoid, sv.key_name.as_ptr());
        if sift_col_is_index(index.as_ptr()) && named != 0 {
            let mut ic_res = i64::from(named);
            host_result!(access::sift_cm_index_column(index.as_ptr().cast(), &mut ic_res))?;
            if ic_res != 0 {
                raise_err(
                    13,
                    &format!("scope \"{kn}\": the name of the derived key is a column of this index"),
                    None,
                    Some(
                        "Give the derived key a name that no column of the index has: key_order names a column or a derived key.",
                    ),
                )?;
            }
        }
        let (rel, member, scope_key) = open_table_and_cols(heap, spec, 0)?;
        if let Some(names) = sv.columns() {
            let iinfo = crate::am::relation_access::rel_info(index);
            let natts = iinfo.natts as usize;
            let mut seen = std::vec![false; natts.max(1)];
            let mut seen_key = false;
            for nm in names {
                let nms = nm.to_string_lossy();
                if nm == sv.key_name {
                    if seen_key {
                        raise_err(
                            13,
                            &format!("scope \"{kn}\": cols(..) names \"{nms}\" twice"),
                            None,
                            Some("Name each column once."),
                        )?;
                    }
                    seen_key = true;
                    continue;
                }
                let found = (1..=natts).find(|&a| {
                    sift_pg_base::cstr::cstr_bytes(attribute_info(iinfo.desc, a as i16).name) == nm.to_bytes()
                });
                let Some(a) = found else {
                    raise_err(
                        5,
                        &format!("scope \"{kn}\": cols(..) names \"{nms}\", which is not a column of this index"),
                        None,
                        Some(
                            "Name columns of the index: the scope segments keep those, the member key and the column the units are cut by.",
                        ),
                    )?;
                    return Err(SiftError::invariant("missing scope column"));
                };
                if seen[a - 1] {
                    raise_err(
                        13,
                        &format!("scope \"{kn}\": cols(..) names \"{nms}\" twice"),
                        None,
                        Some("Name each column once."),
                    )?;
                }
                seen[a - 1] = true;
            }
        }
        let mut mc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel.as_ptr(), member, &mut mc))?;
        if !sift_keymap_same_kind(hc.typid, mc.typid) {
            let msg = format!(
                "scope \"{kn}\": the member column \"{}\" of \"{}\" ({}) and the column \"{fks}\" of the index ({}) are not of one kind",
                sv.a.to_string_lossy(),
                sv.name.to_string_lossy(),
                cstr_lossy(mc.label),
                cstr_lossy(hc.label),
            );
            raise_err(
                14,
                &msg,
                None,
                Some(
                    "Both are integers, both text or varchar, or both uuid: their values are equal when their bytes are.",
                ),
            )?;
        }
        Ok((rel, member, scope_key))
    }
}
pub extern "C" fn sift_scope_relation(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    s: Option<&sift_abi::handles::SiftScopeSpec>,
    rel: Option<&mut *mut HostRel>,
    member: Option<&mut i16>,
    scope_key: Option<&mut i16>,
) {
    let (Some(heap), Some(index), Some(s), Some(rel), Some(member), Some(scope_key)) =
        (heap, index, s, rel, member, scope_key)
    else {
        return;
    };
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            let (r, m, k) = scope_relation_rs(heap, index, s)?;
            *rel = r.into_raw();
            *member = m;
            *scope_key = k;
            Ok(())
        });
    }
}
pub(super) fn col_is_text(index: &HostRel, spec: &SiftScopeSpec, key: bool) -> Result<bool, SiftError> {
    let sv = read_spec(spec, 0);
    let hoid = crate::am::relation_access::rel_info(index).heap_oid;
    let roid = crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, NO_LOCK, true)?;
    if roid == 0 {
        return Ok(false);
    }
    let att = unsafe { get_attnum(roid, if key { sv.b.as_ptr() } else { sv.a.as_ptr() }) };
    if att == 0 {
        return Ok(false);
    }
    Ok(sift_keymap_type(unsafe { get_atttype(roid, att) }))
}
