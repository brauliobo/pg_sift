use super::ffi;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, attribute_info, cm_rel_info, sift_cpg_get_attnum, sift_cpg_pfree,
    sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_open, sift_r3_proj_quote_ident,
    sift_r3_raise_err_try,
};
use crate::am::tramps::sift_col_is_index;
use crate::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
use crate::host::f1::sift_conn_integer_type;
use crate::leaves::access;
use crate::pg_prim::{sift_cpg_ereport_msg, sift_cpg_get_attname};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use std::ffi::CString;
use std::format;
pub const NOTICE_ELEVEL: c_int = 18;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct PairBtreeCand {
    pub(super) oid: u32,
    pub(super) ok: bool,
    pub(super) named: bool,
    pub(super) has_pred: bool,
    pub(super) is_unique: bool,
}
unsafe extern "C" {
    pub(super) static sift_scope_max_multiplicity: f64;
}
pub(super) unsafe fn cstr_lossy(p: *const c_char) -> std::borrow::Cow<'static, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed("")
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}
pub(super) unsafe fn raise(
    tag: c_int,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let m = CString::new(msg).unwrap();
    let d = detail.map(|s| CString::new(s).unwrap());
    let h = hint.map(|s| CString::new(s).unwrap());
    unsafe {
        sift_r3_raise_err_try(
            tag,
            m.as_ptr(),
            d.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            h.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            eb,
        )
    }
}
pub(super) unsafe fn notice(
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let m = CString::new(msg).unwrap();
    let d = detail.map(|s| CString::new(s).unwrap());
    let h = hint.map(|s| CString::new(s).unwrap());
    unsafe {
        sift_cpg_ereport_msg(
            NOTICE_ELEVEL,
            m.as_ptr(),
            d.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            h.as_ref().map_or(ptr::null(), |x| x.as_ptr()),
            eb,
        )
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
pub(super) unsafe fn read_spec(spec: *const sift_abi::handles::SiftAggSpec, hop: i64) -> SpecView {
    let mut view = SpecView::default();
    unsafe { ffi::sift_sc_spec_view(spec.cast(), hop as i32, &mut view) };
    view
}
pub(super) unsafe fn raise_err(
    tag: c_int,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    unsafe { host_result!(raise(tag, msg, detail, hint)) }
}
pub(super) unsafe fn relation_column(
    rel: *mut HostRel,
    sv: &SpecView,
    col_name: *const c_char,
    via: bool,
    key: bool,
) -> Result<i16, SiftError> {
    unsafe {
        let rid = sift_cpg_rel_oid(rel);
        let att = sift_cpg_get_attnum(rid, col_name);
        let (kn, rn, cn) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(col_name),
        );
        if att == 0 {
            raise_err(
                5,
                &format!("scope \"{kn}\": relation \"{rn}\" has no column \"{cn}\""),
                None,
                None,
            )?;
        }
        let mut rc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel, att, &mut rc))?;
        if rc.is_virtual {
            raise_err(
                2,
                &format!(
                    "scope \"{kn}\": column \"{cn}\" of \"{rn}\" is a virtual generated column"
                ),
                None,
                Some(
                    "A virtual column stores nothing for the scope to read: name a stored column.",
                ),
            )?;
        }
        let typid = rc.typid;
        let why: *const c_char = if key && sift_scope_word_type(typid) {
            ptr::null()
        } else {
            rc.refusal
        };
        if !why.is_null() {
            let ws = cstr_lossy(why);
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" {ws}"),
                None,
                Some(
                    "The member and scope key columns are int2, int4, int8, text, varchar or uuid columns.",
                ),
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
        let aq = attribute_info(cm_rel_info(rel).desc, att);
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
pub(super) unsafe fn open_table_and_cols(
    heap: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    hop: i64,
) -> Result<(*mut HostRel, i16, i16), SiftError> {
    unsafe {
        let sv = read_spec(spec, hop);
        let hoid = sift_cpg_rel_oid(heap);
        let mut eb = SiftErrBuf::default();
        let roid = crate::common::resolve_scope_rel(
            hoid,
            sv.schema,
            sv.name,
            ACCESS_SHARE_LOCK,
            false,
            &mut eb,
        )
        .map_err(|s| SiftError::from_err_buf(s, &eb))?;
        let (kn, rn) = (cstr_lossy(sv.key_name), cstr_lossy(sv.name));
        if roid == hoid {
            raise_err(
                2,
                &format!("scope \"{kn}\": the scope relation is the table of the index"),
                None,
                Some("Name the table of (member, scope key) pairs."),
            )?;
        }
        let rel = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, o, eb)
        })?;
        if !cm_rel_info(rel).plain_heap {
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
        host_result!(ffi::sift_sc_column(rel, 0, &mut rc))?;
        host_result!(ffi::sift_sc_column(heap, 0, &mut hc))?;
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
        let a = relation_column(rel, &sv, sv.a, hop != 0, false)?;
        let b = relation_column(rel, &sv, sv.b, false, hop == 0)?;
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
pub(super) unsafe fn check_select(
    spec: *const sift_abi::handles::SiftAggSpec,
    rel: *mut HostRel,
    att: i16,
) -> Result<(), SiftError> {
    unsafe {
        let mut rc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel, att, &mut rc))?;
        if rc.selectable {
            return Ok(());
        }
        let sv = read_spec(spec, 0);
        let mut uc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel, 0, &mut uc))?;
        let oid = sift_cpg_rel_oid(rel);
        let col = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(oid, att, o, eb)
        })?;
        let qcol = host_out(ptr::null(), |o, eb| sift_r3_proj_quote_ident(col, o, eb))?;
        let qrole = host_out(ptr::null(), |o, eb| {
            sift_r3_proj_quote_ident(uc.label, o, eb)
        })?;
        let qtbl = host_out(ptr::null_mut(), |o, eb| {
            crate::am::relation_access::sift_r3_proj_source_qualname(oid, o, eb)
        })?;
        let (kn, rname, cs, qcs) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(sift_cpg_rel_name(rel)),
            cstr_lossy(col),
            cstr_lossy(qcol),
        );
        let (qts, qrs) = (cstr_lossy(qtbl), cstr_lossy(qrole));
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
pub(super) unsafe fn check_same_type(
    spec: *const sift_abi::handles::SiftAggSpec,
    role: &str,
    x: *mut c_void,
    xa: i16,
    y: *mut c_void,
    ya: i16,
) -> Result<(), SiftError> {
    unsafe {
        let (mut xc, mut yc) = (ffi::ScopeColumn::default(), ffi::ScopeColumn::default());
        host_result!(ffi::sift_sc_column(x.cast(), xa, &mut xc))?;
        host_result!(ffi::sift_sc_column(y.cast(), ya, &mut yc))?;
        if xc.typid == yc.typid {
            return Ok(());
        }
        let sv = read_spec(spec, 0);
        let xan = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(sift_cpg_rel_oid(x.cast()), xa, o, eb)
        })?;
        let yan = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(sift_cpg_rel_oid(y.cast()), ya, o, eb)
        })?;
        let (kn, xs, xn, xt) = (
            cstr_lossy(sv.key_name),
            cstr_lossy(xan),
            cstr_lossy(sift_cpg_rel_name(x.cast())),
            cstr_lossy(xc.label),
        );
        let (ys, yn, yt) = (
            cstr_lossy(yan),
            cstr_lossy(sift_cpg_rel_name(y.cast())),
            cstr_lossy(yc.label),
        );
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
pub unsafe fn scope_relation_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> Result<(*mut HostRel, i16, i16), SiftError> {
    unsafe {
        let sv = read_spec(spec, 0);
        let hoid = sift_cpg_rel_oid(heap);
        let (kn, fks) = (cstr_lossy(sv.key_name), cstr_lossy(sv.fk));
        let fk = sift_cpg_get_attnum(hoid, sv.fk);
        let fk_ix = if fk != 0 {
            let mut ic_res = i64::from(fk);
            host_result!(access::sift_cm_index_column(index.cast(), &mut ic_res))?;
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
        host_result!(ffi::sift_sc_column(heap, fk, &mut hc))?;
        if !hc.refusal.is_null() {
            let ws = cstr_lossy(hc.refusal);
            raise_err(
                2,
                &format!("scope \"{kn}\": column \"{fks}\" {ws}"),
                None,
                Some("The member key is an int2, int4, int8, text, varchar or uuid column."),
            )?;
        }
        let named = sift_cpg_get_attnum(hoid, sv.key_name);
        if sift_col_is_index(index) && named != 0 {
            let mut ic_res = i64::from(named);
            host_result!(access::sift_cm_index_column(index.cast(), &mut ic_res))?;
            if ic_res != 0 {
                raise_err(
                    13,
                    &format!(
                        "scope \"{kn}\": the name of the derived key is a column of this index"
                    ),
                    None,
                    Some(
                        "Give the derived key a name that no column of the index has: key_order names a column or a derived key.",
                    ),
                )?;
            }
        }
        let (rel, member, scope_key) = open_table_and_cols(heap, spec, 0)?;
        if sv.has_cols {
            let (mut names, mut count) = (ptr::null_mut(), 0);
            host_result!(ffi::sift_sc_names(
                sv.cols_list.cast(),
                &mut names,
                &mut count
            ))?;
            let check = (|| -> Result<(), SiftError> {
                let iinfo = cm_rel_info(index);
                let natts = iinfo.natts as usize;
                let mut seen = std::vec![false; natts.max(1)];
                let mut seen_key = false;
                for i in 0..count as usize {
                    let nm = *names.add(i);
                    let nms = cstr_lossy(nm);
                    if core::ffi::CStr::from_ptr(nm).to_bytes()
                        == core::ffi::CStr::from_ptr(sv.key_name).to_bytes()
                    {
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
                        core::ffi::CStr::from_ptr(attribute_info(iinfo.desc, a as i16).name)
                            .to_bytes()
                            == core::ffi::CStr::from_ptr(nm).to_bytes()
                    });
                    let Some(a) = found else {
                        return raise_err(
                            5,
                            &format!(
                                "scope \"{kn}\": cols(..) names \"{nms}\", which is not a column of this index"
                            ),
                            None,
                            Some(
                                "Name columns of the index: the scope segments keep those, the member key and the column the units are cut by.",
                            ),
                        );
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
                Ok(())
            })();
            if !names.is_null() {
                sift_cpg_pfree(names.cast());
            }
            check?;
        }
        let mut mc = ffi::ScopeColumn::default();
        host_result!(ffi::sift_sc_column(rel, member, &mut mc))?;
        if !sift_keymap_same_kind(hc.typid, mc.typid) {
            let msg = format!(
                "scope \"{kn}\": the member column \"{}\" of \"{}\" ({}) and the column \"{fks}\" of the index ({}) are not of one kind",
                cstr_lossy(sv.a),
                cstr_lossy(sv.name),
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
pub unsafe extern "C" fn sift_scope_relation(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const sift_abi::handles::SiftScopeSpec,
    rel: *mut *mut HostRel,
    member: *mut i16,
    scope_key: *mut i16,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            let (r, m, k) = scope_relation_rs(heap, index, s.cast())?;
            *rel = r;
            *member = m;
            *scope_key = k;
            Ok(())
        });
    }
}
pub(super) unsafe fn col_is_text(
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    key: bool,
    eb: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let sv = unsafe { read_spec(spec, 0) };
    let hoid = unsafe { cm_rel_info(index) }.heap_oid;
    let roid =
        unsafe { crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, NO_LOCK, true, eb) }?;
    if roid == 0 {
        return Ok(false);
    }
    let att = unsafe { sift_cpg_get_attnum(roid, if key { sv.b } else { sv.a }) };
    if att == 0 {
        return Ok(false);
    }
    Ok(sift_keymap_type(unsafe {
        crate::pg_prim::sift_cpg_get_atttype(roid, att)
    }))
}
