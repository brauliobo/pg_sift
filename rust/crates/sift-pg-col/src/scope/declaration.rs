//! Scope declaration and relation validation.
use super::ffi;

use crate::am::relation_access::attribute_info;
use crate::leaves::access;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;

use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, cm_rel_info, sift_cpg_get_attnum, sift_cpg_pfree,
    sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
    sift_r3_proj_quote_ident, sift_r3_raise_err_try,
};
use crate::am::tramps::sift_col_is_index;
use crate::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
use crate::host::f1::sift_conn_integer_type;
use crate::pg_prim::{sift_cpg_ereport_msg, sift_cpg_get_attname};
use crate::pg_rs_call;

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
    eb: *mut SiftErrBuf,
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
    pub cols_list: *mut c_void,
    pub max_mult: f64,
    pub has_joined: bool,
    pub has_cols: bool,
}

pub(super) unsafe fn read_spec(spec: *const c_void, hop: i64) -> SpecView {
    let mut view = SpecView::default();
    unsafe { ffi::sift_sc_spec_view(spec, hop as i32, &mut view) };
    view
}
pub(super) unsafe fn relation_column(
    rel: *mut HostRel,
    sv: &SpecView,
    col_name: *const c_char,
    via: bool,
    key: bool,
    eb: *mut SiftErrBuf,
) -> Result<i16, SiftStatus> {
    let rid = unsafe { sift_cpg_rel_oid(rel) };
    let att = unsafe { sift_cpg_get_attnum(rid, col_name) };
    let (kn, rn, cn) = unsafe {
        (
            cstr_lossy(sv.key_name),
            cstr_lossy(sv.name),
            cstr_lossy(col_name),
        )
    };
    if att == 0 {
        return Err(unsafe {
            raise(
                5,
                &format!("scope \"{kn}\": relation \"{rn}\" has no column \"{cn}\""),
                None,
                None,
                eb,
            )
        });
    }
    let mut rc = ffi::ScopeColumn::default();
    let st = unsafe { ffi::sift_sc_column(rel, att, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if rc.is_virtual {
        return Err(unsafe {
            raise(
                2,
                &format!(
                    "scope \"{kn}\": column \"{cn}\" of \"{rn}\" is a virtual generated column"
                ),
                None,
                Some(
                    "A virtual column stores nothing for the scope to read: name a stored column.",
                ),
                eb,
            )
        });
    }
    let typid = rc.typid;
    let why: *const c_char = if key && sift_scope_word_type(typid) {
        ptr::null()
    } else {
        rc.refusal
    };
    if !why.is_null() {
        let ws = unsafe { cstr_lossy(why) };
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" {ws}"),
                None,
                Some(
                    "The member and scope key columns are int2, int4, int8, text, varchar or uuid columns.",
                ),
                eb,
            )
        });
    }
    if via && !sift_conn_integer_type(typid) {
        let ty = unsafe { cstr_lossy(rc.label) };
        return Err(unsafe {
            raise(
                2,
                &format!(
                    "scope \"{kn}\": the group column \"{cn}\" of \"{rn}\" is of type {ty}, which a scope of two paths does not take as a group"
                ),
                None,
                Some(
                    "The group column that joins the two relations of the second path is an int2, int4 or int8 column; the member and the scope key may be text, varchar or uuid.",
                ),
                eb,
            )
        });
    }
    let rinfo = unsafe { cm_rel_info(rel) };
    let aq = unsafe { attribute_info(rinfo.desc, att) };
    if !aq.not_null && !sv.has_joined {
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": column \"{cn}\" of \"{rn}\" is nullable"),
                None,
                Some("Declare the member and scope key columns NOT NULL: a pair has both keys."),
                eb,
            )
        });
    }
    Ok(att)
}

pub(super) unsafe fn open_table_and_cols(
    heap: *mut HostRel,
    spec: *const c_void,
    hop: i64,
    eb: *mut SiftErrBuf,
) -> Result<(*mut HostRel, i16, i16), SiftStatus> {
    let sv = unsafe { read_spec(spec, hop) };
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let roid = unsafe {
        crate::common::resolve_scope_rel(hoid, sv.schema, sv.name, ACCESS_SHARE_LOCK, false, eb)
    }?;
    let (kn, rn) = unsafe { (cstr_lossy(sv.key_name), cstr_lossy(sv.name)) };
    if roid == hoid {
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": the scope relation is the table of the index"),
                None,
                Some("Name the table of (member, scope key) pairs."),
                eb,
            )
        });
    }
    let mut rel = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !unsafe { cm_rel_info(rel) }.plain_heap {
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": \"{rn}\" is not a plain heap table"),
                None,
                Some(
                    "The scope relation is a heap table that is not partitioned: a view or a partitioned table is not supported.",
                ),
                eb,
            )
        });
    }
    let mut rc = ffi::ScopeColumn::default();
    let st = unsafe { ffi::sift_sc_column(rel, 0, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut hc = ffi::ScopeColumn::default();
    let st = unsafe { ffi::sift_sc_column(heap, 0, &mut hc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if rc.temporary && !hc.temporary {
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": \"{rn}\" is a temporary table"),
                Some(
                    "The index depends on the btree and the journal of the scope relation, so it would be dropped with the table when the session ends.",
                ),
                Some("Name a permanent table of pairs."),
                eb,
            )
        });
    }
    let a = unsafe { relation_column(rel, &sv, sv.a, hop != 0, false, eb) }?;
    let b = unsafe { relation_column(rel, &sv, sv.b, false, hop == 0, eb) }?;
    if a == b {
        return Err(unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": the member and scope key columns are the same column"),
                None,
                Some("A scope relation has two columns: the member key and the scope key."),
                eb,
            )
        });
    }
    Ok((rel, a, b))
}

pub(super) unsafe fn check_select(
    spec: *const c_void,
    rel: *mut HostRel,
    att: i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rc = ffi::ScopeColumn::default();
    let st = unsafe { ffi::sift_sc_column(rel, att, &mut rc, eb) };
    if st != SiftStatus::Ok || rc.selectable {
        return st;
    }
    let sv = unsafe { read_spec(spec, 0) };
    let mut uc = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(rel, 0, &mut uc, eb) });
    let mut col = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_get_attname(sift_cpg_rel_oid(rel), att, &mut col, eb) });
    let mut qcol = ptr::null();
    crate::try_status!(unsafe { sift_r3_proj_quote_ident(col, &mut qcol, eb) });
    let mut qrole = ptr::null();
    crate::try_status!(unsafe { sift_r3_proj_quote_ident(uc.label, &mut qrole, eb) });
    let mut qtbl = ptr::null_mut();
    crate::try_status!(unsafe {
        crate::am::relation_access::sift_r3_proj_source_qualname(
            sift_cpg_rel_oid(rel),
            &mut qtbl,
            eb,
        )
    });
    let (kn, rname, cs, qcs) = unsafe {
        (
            cstr_lossy(sv.key_name),
            cstr_lossy(sift_cpg_rel_name(rel)),
            cstr_lossy(col),
            cstr_lossy(qcol),
        )
    };
    let (qts, qrs) = unsafe { (cstr_lossy(qtbl), cstr_lossy(qrole)) };
    unsafe {
        raise(
            17,
            &format!("scope \"{kn}\": permission denied for column \"{cs}\" of table \"{rname}\""),
            Some(&format!(
                "A scope index reads the pairs of \"{rname}\" when it is built (CREATE INDEX, REINDEX): the role that builds it needs SELECT on the columns the scope reads."
            )),
            Some(&format!("GRANT SELECT ({qcs}) ON {qts} TO {qrs}.")),
            eb,
        )
    }
}

pub(super) unsafe fn check_same_type(
    spec: *const c_void,
    role: &str,
    x: *mut c_void,
    xa: i16,
    y: *mut c_void,
    ya: i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut xc = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(x.cast(), xa, &mut xc, eb) });
    let mut yc = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(y.cast(), ya, &mut yc, eb) });
    if xc.typid == yc.typid {
        return SiftStatus::Ok;
    }
    let sv = unsafe { read_spec(spec, 0) };
    let (mut xan, mut yan) = (ptr::null_mut(), ptr::null_mut());
    crate::try_status!(unsafe {
        sift_cpg_get_attname(sift_cpg_rel_oid(x.cast()), xa, &mut xan, eb)
    });
    crate::try_status!(unsafe {
        sift_cpg_get_attname(sift_cpg_rel_oid(y.cast()), ya, &mut yan, eb)
    });
    let (kn, xs, xn, xt) = unsafe {
        (
            cstr_lossy(sv.key_name),
            cstr_lossy(xan),
            cstr_lossy(sift_cpg_rel_name(x.cast())),
            cstr_lossy(xc.label),
        )
    };
    let (ys, yn, yt) = unsafe {
        (
            cstr_lossy(yan),
            cstr_lossy(sift_cpg_rel_name(y.cast())),
            cstr_lossy(yc.label),
        )
    };
    unsafe {
        raise(
            14,
            &format!(
                "scope \"{kn}\": the {role} columns \"{xs}\" of \"{xn}\" ({xt}) and \"{ys}\" of \"{yn}\" ({yt}) differ in type"
            ),
            None,
            Some("The columns a scope joins are of one type: change a column or the declaration."),
            eb,
        )
    }
}

pub unsafe fn scope_relation_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const c_void,
    rel_out: *mut *mut HostRel,
    member_out: *mut i16,
    key_out: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { read_spec(spec, 0) };
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let (kn, fks) = unsafe { (cstr_lossy(sv.key_name), cstr_lossy(sv.fk)) };
    let fk = unsafe { sift_cpg_get_attnum(hoid, sv.fk) };
    let mut fk_ix = 0i16;
    if fk != 0 {
        let mut ic_res: i64 = fk as i64;
        crate::try_status!(unsafe { access::sift_cm_index_column(index.cast(), &mut ic_res, eb) });
        fk_ix = ic_res as i16;
    }
    if fk == 0 || fk_ix == 0 {
        return unsafe {
            raise(
                5,
                &format!("scope \"{kn}\": \"{fks}\" is not a column of this index"),
                None,
                Some("Name the column of the index that holds the member key."),
                eb,
            )
        };
    }
    let mut hc = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(heap, fk, &mut hc, eb) });
    if !hc.refusal.is_null() {
        let ws = unsafe { cstr_lossy(hc.refusal) };
        return unsafe {
            raise(
                2,
                &format!("scope \"{kn}\": column \"{fks}\" {ws}"),
                None,
                Some("The member key is an int2, int4, int8, text, varchar or uuid column."),
                eb,
            )
        };
    }
    let named = unsafe { sift_cpg_get_attnum(hoid, sv.key_name) };
    if unsafe { sift_col_is_index(index) } && named != 0 {
        let mut ic_res: i64 = named as i64;
        crate::try_status!(unsafe { access::sift_cm_index_column(index.cast(), &mut ic_res, eb) });
        if ic_res != 0 {
            return unsafe {
                raise(
                    13,
                    &format!(
                        "scope \"{kn}\": the name of the derived key is a column of this index"
                    ),
                    None,
                    Some(
                        "Give the derived key a name that no column of the index has: key_order names a column or a derived key.",
                    ),
                    eb,
                )
            };
        }
    }
    let (rel, member, scope_key) = match unsafe { open_table_and_cols(heap, spec, 0, eb) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    unsafe {
        *rel_out = rel;
        *member_out = member;
        *key_out = scope_key;
    }
    if sv.has_cols {
        let mut names = ptr::null_mut();
        let mut count = 0;
        crate::try_status!(unsafe { ffi::sift_sc_names(sv.cols_list, &mut names, &mut count, eb) });
        let ncols = count as usize;
        let iinfo = unsafe { cm_rel_info(index) };
        let natts = iinfo.natts as usize;
        let mut seen = std::vec![false; natts.max(1)];
        let mut seen_key = false;
        for i in 0..ncols {
            let nm = unsafe { *names.add(i) };
            let nms = unsafe { cstr_lossy(nm) };
            if unsafe {
                core::ffi::CStr::from_ptr(nm).to_bytes()
                    == core::ffi::CStr::from_ptr(sv.key_name).to_bytes()
            } {
                if seen_key {
                    unsafe { sift_cpg_pfree(names.cast()) };
                    return unsafe {
                        raise(
                            13,
                            &format!("scope \"{kn}\": cols(..) names \"{nms}\" twice"),
                            None,
                            Some("Name each column once."),
                            eb,
                        )
                    };
                }
                seen_key = true;
                continue;
            }
            let mut found: isize = -1;
            for a in 1..=natts {
                let aq = unsafe { attribute_info(iinfo.desc, a as i16) };
                if unsafe {
                    core::ffi::CStr::from_ptr(aq.name).to_bytes()
                        == core::ffi::CStr::from_ptr(nm).to_bytes()
                } {
                    found = (a - 1) as isize;
                    break;
                }
            }
            if found < 0 {
                unsafe { sift_cpg_pfree(names.cast()) };
                return unsafe {
                    raise(
                        5,
                        &format!(
                            "scope \"{kn}\": cols(..) names \"{nms}\", which is not a column of this index"
                        ),
                        None,
                        Some(
                            "Name columns of the index: the scope segments keep those, the member key and the column the units are cut by.",
                        ),
                        eb,
                    )
                };
            }
            if seen[found as usize] {
                unsafe { sift_cpg_pfree(names.cast()) };
                return unsafe {
                    raise(
                        13,
                        &format!("scope \"{kn}\": cols(..) names \"{nms}\" twice"),
                        None,
                        Some("Name each column once."),
                        eb,
                    )
                };
            }
            seen[found as usize] = true;
        }
        if !names.is_null() {
            unsafe { sift_cpg_pfree(names.cast()) };
        }
    }
    let mut mc = ffi::ScopeColumn::default();
    crate::try_status!(unsafe { ffi::sift_sc_column(rel, member, &mut mc, eb) });
    if !sift_keymap_same_kind(hc.typid, mc.typid) {
        let (ra, rn, mt, ft) = unsafe {
            (
                cstr_lossy(sv.a),
                cstr_lossy(sv.name),
                cstr_lossy(mc.label),
                cstr_lossy(hc.label),
            )
        };
        return unsafe {
            raise(
                14,
                &format!(
                    "scope \"{kn}\": the member column \"{ra}\" of \"{rn}\" ({mt}) and the column \"{fks}\" of the index ({ft}) are not of one kind"
                ),
                None,
                Some(
                    "Both are integers, both text or varchar, or both uuid: their values are equal when their bytes are.",
                ),
                eb,
            )
        };
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_relation(
    heap: *mut HostRel,
    index: *mut HostRel,
    s: *const c_void,
    rel: *mut *mut HostRel,
    member: *mut i16,
    scope_key: *mut i16,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            scope_relation_rs(heap, index, s, rel, member, scope_key, eb)
        })
    };
}

pub(super) unsafe fn col_is_text(
    index: *mut HostRel,
    spec: *const c_void,
    key: bool,
    eb: *mut SiftErrBuf,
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
    let mut rel = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let aq = unsafe { attribute_info(cm_rel_info(rel).desc, att) };
    unsafe { sift_cpg_table_close(rel, ACCESS_SHARE_LOCK) };
    Ok(sift_keymap_type(aq.type_oid))
}
