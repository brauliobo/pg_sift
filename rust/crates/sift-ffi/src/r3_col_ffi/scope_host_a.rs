//! Scope declaration Rust host dispatcher (`sift_cpg_sd_op`) and `sift_scope_relation`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;

use crate::agg2_planner_ffi::col_scope_keys::{
    sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type,
};
use crate::flip7_core_root::col_abi::SiftColDef;
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, cm_op, cm_peek_format, cm_q, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_cpg_table_open, sift_r3_lock_rel_name_try, sift_r3_proj_quote_ident,
    sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_tramps::sift_col_is_index;
use crate::r3_col_ffi::ks_host::{ks_cat_act, ks_dep_scan};
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_ereport_msg, sift_cpg_get_attname};
use crate::r3_col_ffi::scope_tramps::{sift_scope_fact_oid, sift_scope_is_journal};
use crate::r3_col_ffi::track_swap::sift_rs_col_swap_origin;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_integer_type;
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_row_key_on;
use crate::r3_f2_pc_ffi::pg_rs_call;

use sift_abi::col::{
    SIFT_COLD_CODED, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT8,
};

pub(super) const NOTICE_ELEVEL: c_int = 18;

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
    pub(crate) fn sift_cm_scope_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) static sift_scope_max_multiplicity: f64;
}

#[inline]
pub(crate) unsafe fn sc_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_scope_op(op, c, err) }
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

pub(crate) struct SpecView {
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

pub(crate) unsafe fn read_spec(
    spec: *const c_void,
    hop: i64,
    eb: *mut SiftErrBuf,
) -> Result<SpecView, SiftStatus> {
    let mut c1 = CpgCall::default()
        .p(1, spec as *mut c_void)
        .i(0, hop)
        .b(3, false);
    let st = unsafe { sc_op(1, &mut c1, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut c2 = CpgCall::default()
        .p(1, spec as *mut c_void)
        .i(0, hop)
        .b(3, true);
    let st = unsafe { sc_op(1, &mut c2, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(SpecView {
        key_name: c2.p[4].cast(),
        fk: c2.p[5].cast(),
        schema: c1.p[4].cast(),
        name: c1.p[5].cast(),
        a: c1.u[0] as usize as *const c_char,
        b: c1.u[1] as usize as *const c_char,
        index_name: c1.u[2] as usize as *const c_char,
        text: c1.u[3] as usize as *const c_char,
        cols_list: c1.u[4] as usize as *mut c_void,
        max_mult: c1.d[0],
        has_joined: c1.b[1],
        has_cols: c1.b[2],
    })
}

pub(super) unsafe fn relation_column(
    rel: *mut c_void,
    sv: &SpecView,
    col_name: *const c_char,
    via: bool,
    key: bool,
    eb: *mut SiftErrBuf,
) -> Result<i16, SiftStatus> {
    let rid = unsafe { sift_cpg_rel_oid(rel) };
    let att = unsafe { sift_cpg_get_attnum(rid, col_name) };
    let kn = unsafe { cstr_lossy(sv.key_name) };
    let rn = unsafe { cstr_lossy(sv.name) };
    let cn = unsafe { cstr_lossy(col_name) };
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
    let mut rc = CpgCall::default().p(0, rel).i(0, att as i64);
    let st = unsafe { sc_op(3, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if rc.b[0] {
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
    let typid = rc.u[0] as u32;
    let why: *const c_char = if key && sift_scope_word_type(typid) {
        ptr::null()
    } else {
        rc.p[1].cast()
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
        let ty = unsafe { cstr_lossy(rc.p[2].cast()) };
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
    let mut aq = CpgCall::default().p(0, rinfo.p[1]).i(0, att as i64);
    unsafe { cm_q(20, &mut aq) };
    if !aq.b[1] && !sv.has_joined {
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
    heap: *mut c_void,
    spec: *const c_void,
    hop: i64,
    eb: *mut SiftErrBuf,
) -> Result<(*mut c_void, i16, i16), SiftStatus> {
    let sv = unsafe { read_spec(spec, hop, eb) }?;
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let mut oc = CpgCall::default()
        .i(0, 18)
        .u(0, hoid as u64)
        .p(0, sv.schema as *mut c_void)
        .p(1, sv.name as *mut c_void)
        .i(1, ACCESS_SHARE_LOCK as i64)
        .b(0, false);
    let st = unsafe { cm_op(12, &mut oc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let roid = oc.u[1] as u32;
    let kn = unsafe { cstr_lossy(sv.key_name) };
    let rn = unsafe { cstr_lossy(sv.name) };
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
    if !unsafe { cm_rel_info(rel) }.b[0] {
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
    let mut rc = CpgCall::default();
    rc.p[0] = rel;
    let st = unsafe { sc_op(3, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut hc = CpgCall::default();
    hc.p[0] = heap;
    let st = unsafe { sc_op(3, &mut hc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if rc.b[3] && !hc.b[3] {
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
    rel: *mut c_void,
    att: i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rc = CpgCall::default().p(0, rel).i(0, att as i64);
    let st = unsafe { sc_op(3, &mut rc, eb) };
    if st != SiftStatus::Ok || rc.b[1] {
        return st;
    }
    let sv = match unsafe { read_spec(spec, 0, eb) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let mut uc = CpgCall::default();
    uc.p[0] = rel;
    let st = unsafe { sc_op(3, &mut uc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut col = ptr::null_mut();
    let st = unsafe { sift_cpg_get_attname(sift_cpg_rel_oid(rel), att, &mut col, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut qcol = ptr::null();
    let st = unsafe { sift_r3_proj_quote_ident(col, &mut qcol, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut qrole = ptr::null();
    let st = unsafe { sift_r3_proj_quote_ident(uc.p[2].cast(), &mut qrole, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut qtbl = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::am_host_a::sift_r3_proj_source_qualname(
            sift_cpg_rel_oid(rel),
            &mut qtbl,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let kn = unsafe { cstr_lossy(sv.key_name) };
    let rname = unsafe { cstr_lossy(sift_cpg_rel_name(rel)) };
    let cs = unsafe { cstr_lossy(col) };
    let qcs = unsafe { cstr_lossy(qcol) };
    let qts = unsafe { cstr_lossy(qtbl) };
    let qrs = unsafe { cstr_lossy(qrole) };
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
    let mut xc = CpgCall::default().p(0, x).i(0, xa as i64);
    let st = unsafe { sc_op(3, &mut xc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut yc = CpgCall::default().p(0, y).i(0, ya as i64);
    let st = unsafe { sc_op(3, &mut yc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if xc.u[0] == yc.u[0] {
        return SiftStatus::Ok;
    }
    let sv = match unsafe { read_spec(spec, 0, eb) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let (mut xan, mut yan) = (ptr::null_mut(), ptr::null_mut());
    let st = unsafe { sift_cpg_get_attname(sift_cpg_rel_oid(x), xa, &mut xan, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sift_cpg_get_attname(sift_cpg_rel_oid(y), ya, &mut yan, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let kn = unsafe { cstr_lossy(sv.key_name) };
    let xs = unsafe { cstr_lossy(xan) };
    let xn = unsafe { cstr_lossy(sift_cpg_rel_name(x)) };
    let xt = unsafe { cstr_lossy(xc.p[2].cast()) };
    let ys = unsafe { cstr_lossy(yan) };
    let yn = unsafe { cstr_lossy(sift_cpg_rel_name(y)) };
    let yt = unsafe { cstr_lossy(yc.p[2].cast()) };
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

pub(crate) unsafe fn scope_relation_rs(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    rel_out: *mut *mut c_void,
    member_out: *mut i16,
    key_out: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = match unsafe { read_spec(spec, 0, eb) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let kn = unsafe { cstr_lossy(sv.key_name) };
    let fks = unsafe { cstr_lossy(sv.fk) };
    let fk = unsafe { sift_cpg_get_attnum(hoid, sv.fk) };
    let mut fk_ix = 0i16;
    if fk != 0 {
        let mut ic = CpgCall::default().i(0, 4).p(0, index).i(1, fk as i64);
        let st = unsafe { cm_op(17, &mut ic, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        fk_ix = ic.i[1] as i16;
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
    let mut hc = CpgCall::default().p(0, heap).i(0, fk as i64);
    let st = unsafe { sc_op(3, &mut hc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !hc.p[1].is_null() {
        let ws = unsafe { cstr_lossy(hc.p[1].cast()) };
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
        let mut ic = CpgCall::default().i(0, 4).p(0, index).i(1, named as i64);
        let st = unsafe { cm_op(17, &mut ic, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if ic.i[1] != 0 {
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
        let mut lc = CpgCall::default().i(0, 8).p(0, sv.cols_list);
        let st = unsafe { sc_op(7, &mut lc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let ncols = lc.i[1] as usize;
        let names = lc.p[1].cast::<*const c_char>();
        let iinfo = unsafe { cm_rel_info(index) };
        let natts = iinfo.i[0] as usize;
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
                let mut aq = CpgCall::default().p(0, iinfo.p[1]).i(0, a as i64);
                unsafe { cm_q(20, &mut aq) };
                if unsafe {
                    core::ffi::CStr::from_ptr(aq.p[2].cast()).to_bytes()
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
    let mut mc = CpgCall::default().p(0, rel).i(0, member as i64);
    let st = unsafe { sc_op(3, &mut mc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !sift_keymap_same_kind(hc.u[0] as u32, mc.u[0] as u32) {
        let ra = unsafe { cstr_lossy(sv.a) };
        let rn = unsafe { cstr_lossy(sv.name) };
        let mt = unsafe { cstr_lossy(mc.p[2].cast()) };
        let ft = unsafe { cstr_lossy(hc.p[2].cast()) };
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
    heap: *mut c_void,
    index: *mut c_void,
    s: *const c_void,
    rel: *mut *mut c_void,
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
    index: *mut c_void,
    spec: *const c_void,
    key: bool,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let sv = unsafe { read_spec(spec, 0, eb) }?;
    let hoid = unsafe { cm_rel_info(index) }.u[1] as u32;
    let mut oc = CpgCall::default()
        .i(0, 18)
        .u(0, hoid as u64)
        .p(0, sv.schema as *mut c_void)
        .p(1, sv.name as *mut c_void)
        .i(1, NO_LOCK as i64)
        .b(0, true);
    let st = unsafe { cm_op(12, &mut oc, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let roid = oc.u[1] as u32;
    if roid == 0 {
        return Ok(false);
    }
    let att = unsafe { sift_cpg_get_attnum(roid, if key { sv.b } else { sv.a }) };
    if att == 0 {
        return Ok(false);
    }
    let mut rel = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(roid, NO_LOCK, &mut rel, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut aq = CpgCall::default()
        .p(0, unsafe { cm_rel_info(rel) }.p[1])
        .i(0, att as i64);
    unsafe { cm_q(20, &mut aq) };
    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
    Ok(sift_keymap_type(aq.u[0] as u32))
}

pub(crate) unsafe extern "C" fn sift_cpg_sd_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if op <= 12 {
        unsafe { super::scope_host_a2::sd_op_lo(op, c, eb) }
    } else {
        unsafe { super::scope_host_a3::sd_op_hi(op, c, eb) }
    }
}
