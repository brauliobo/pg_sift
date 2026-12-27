#[repr(C)]
struct ScopeSpecs {
    n: i32,
    items: [*const ScopeHead; 0],
}
#[repr(C)]
struct ScopeHead {
    name: *const c_char,
    fk: *const c_char,
}
#[repr(C)]
struct SkipPolicy {
    source: *mut c_void,
    decl: *mut u8,
}
#[repr(C)]
struct PathPolicy {
    source: *mut c_void,
    automatic: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct StoreStats {
    live_rows: f64,
    stored_bytes: u64,
    allvis_frac: f64,
    row_frac: f64,
    addr_frac: f64,
}
use crate::common::{get_rel_relkind, pfree, sift_col_index_stale};
use crate::consts::{
    ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_UNDEFINED_COLUMN, RELKIND_INDEX, RELKIND_MATVIEW,
    RELKIND_RELATION, SIFT_CCM_LAYER, SIFT_CCM_NONE, SIFT_CHINT_NUM64, SIFT_FORMAT2_MAJOR,
};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_attr_info, f2_cur_mcxt, f2_mcxt_switch, f2_op_err, f2_palloc_in, f2_pstrdup,
    f2_rel_close, f2_rel_fields, f2_rel_open, f2_type_oid, sift_f2as_attr_info,
    sift_f2as_attr_number, sift_f2as_col_type, sift_f2as_detoast, sift_f2as_family_member,
    sift_f2as_key_numeric, sift_f2as_kll, sift_f2as_numeric_datum, sift_f2as_numeric_leaf,
    sift_f2as_parse_scope, sift_f2as_policy, sift_f2as_raise_error, sift_f2as_schema_create,
    sift_f2as_skip_decl, sift_f2as_type_oid,
};
pub use crate::proj::am::*;
pub use crate::proj::qual::*;
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::source::store_schema::{sift_f2_attr_lossless_str, sift_f2_store_attr_leaves};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLTAG_UNSURE,
};
use sift_abi::pg::{BLCKSZ, FLOAT4OID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::root::rel::rel::{sift_f2_def_hint, sift_f2_def_kind};
use sift_pg_f2_storage::storage::store::sift_f2_leaf_is_path;
use sift_pg_table::am::router::sift_tbl_is_f2_oid;
use sift_pg_table::types::CSiftF2Store;
use std::ffi::CString;
/* ---- store/schema.c direct PG functions ---- */
pub unsafe extern "C" fn sift_f2_num64_cell(
    d: usize,
    sc: u8,
    cx: *mut HostMemCtx,
    c: *mut CSiftCell,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let old = f2_mcxt_switch(cx);
            let mut nr = SiftF2AsPgReq::default().u64v(0, d as u64);
            if sift_f2as_numeric_datum(&mut nr, eb) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return crate::common::err_status(eb);
            }
            let num_d = nr.u64s[0];
            let mut kr = SiftF2AsPgReq::default()
                .i(1, i32::from(sc))
                .u64v(0, d as u64);
            if sift_f2as_numeric_leaf(&mut kr, eb) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return crate::common::err_status(eb);
            }
            if kr.b[0] {
                (*c).i = kr.i64s[0];
            } else {
                let mut vr = SiftF2AsPgReq::default().u64v(0, num_d);
                let _ = sift_f2as_detoast(&mut vr, eb);
                (*c).xp = num_d as usize as *const c_char;
                (*c).xplen = vr.u32s[1];
                (*c).isnull = true;
                (*c).tag = SIFT_COLTAG_UNSURE;
            }
            let _ = f2_mcxt_switch(old);
            crate::common::err_status(eb)
        });
    }
}
pub unsafe fn sift_r3_pg_store_num64_datum(k: i64, sc: u8, err: *mut SiftErrBuf) -> u64 {
    let mut r = SiftF2AsPgReq::default().i(1, i32::from(sc)).i64v(0, k);
    if unsafe { sift_f2as_key_numeric(&mut r, err) } != SiftStatus::Ok {
        return 0;
    }
    r.u64s[0]
}
pub unsafe extern "C" fn sift_f2_num64_datum(k: i64, sc: u8) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            out = sift_r3_pg_store_num64_datum(k, sc, eb) as usize;
            crate::common::err_status(eb)
        });
    }
    out
}
pub unsafe fn sift_r3_rs_num64_exc_datum_inner(
    p: *const c_char,
    len: u32,
    cx: *mut HostMemCtx,
    out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dst = f2_palloc_in(cx, len as usize, false, eb);
        if !crate::common::err_failed(eb) {
            if len > 0 {
                ptr::copy_nonoverlapping(p.cast::<u8>(), dst.cast::<u8>(), len as usize);
            }
            sift_pg_base::guard::write_opt(out, dst as usize as u64);
        }
        crate::common::err_status(eb)
    }
}
pub unsafe extern "C" fn sift_f2_num64_exception_datum(
    p: *const c_char,
    len: u32,
    cx: *mut HostMemCtx,
) -> usize {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_num64_exc_datum_inner(p, len, cx, &mut out, eb)
        });
    }
    out as usize
}
pub unsafe fn sift_r3_rs_store_scopes_inner(
    rel: *mut HostRel,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rfr = SiftF2AsPgReq::sub(3).p(0, rel);
        if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let relid = rfr.u32s[0];
        let rname = CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_string_lossy();
        let store = s.cast::<CSiftF2Store>();
        let scope_opt = (*store).opts.scope;
        let mut pr = SiftF2AsPgReq::default().p(0, scope_opt);
        if sift_f2as_parse_scope(&mut pr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let all = pr.p[2];
        if all.is_null() {
            let serr = if !pr.p[1].is_null() {
                CStr::from_ptr(pr.p[1].cast::<c_char>()).to_string_lossy()
            } else {
                std::borrow::Cow::Borrowed("invalid scope")
            };
            let msg =
                CString::new(format!("scope of table \"{rname}\": {serr}")).unwrap_or_default();
            let mut er = SiftF2AsPgReq::default()
                .i(1, ERRCODE_INVALID_PARAMETER_VALUE as i32)
                .p(0, msg.as_ptr().cast_mut());
            return sift_f2as_raise_error(&mut er, eb);
        }
        let specs = all.cast::<ScopeSpecs>();
        let n = (*specs).n;
        let cx: *mut HostMemCtx = (*store).cx;
        let scopes = f2_palloc_in(cx, n.max(1) as usize * 16, true, eb);
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        (*store).scopes = scopes;
        let natts: c_int = (*store).natts;
        let att_first: *const c_int = (*store).att_first;
        let tc0: i16 = (*store).spec.time_cols[0] as i16;
        for i in 0..n.max(0) as usize {
            let sp = (*specs).items.as_ptr().add(i).read();
            let fk: *const c_char = (*sp).fk;
            let att = if fk.is_null() {
                0
            } else {
                let mut ar = SiftF2AsPgReq::default().u(0, relid).p(0, fk.cast_mut());
                let _ = sift_f2as_attr_number(&mut ar, eb);
                ar.i32s[1]
            };
            let member = if att > 0 && att <= natts {
                *att_first.add(att as usize)
            } else {
                -1
            };
            if member < 0 {
                let fks = if fk.is_null() {
                    std::borrow::Cow::Borrowed("")
                } else {
                    CStr::from_ptr(fk).to_string_lossy()
                };
                let msg = CString::new(format!(
                    "scope of table \"{rname}\" names the column \"{fks}\", which it does not have"
                ))
                .unwrap_or_default();
                return crate::leaf::pg_req::f2_err_msg(ERRCODE_UNDEFINED_COLUMN, &msg, eb);
            }
            scopes
                .cast::<sift_pg_table::common::CScopeDecl>()
                .add(i)
                .write(sift_pg_table::common::CScopeDecl {
                    spec: sp.cast(),
                    member_leaf: member,
                    time_leaf: i32::from(tc0) - 1,
                });
        }
        (*store).nscopes = n;
        crate::common::err_status(eb)
    }
}
pub unsafe fn sift_r3_rs_store_hydrate_inner(
    rel: *mut HostRel,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rfr = SiftF2AsPgReq::sub(3).p(0, rel);
        if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let desc = rfr.p[1];
        let rname = CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_string_lossy();
        let store = s.cast::<CSiftF2Store>();
        let ncols = (*store).ncols;
        let natts: c_int = (*store).natts;
        let cx: *mut HostMemCtx = (*store).cx;
        let defs = f2_palloc_in(
            ptr::null_mut(),
            ncols.max(1) as usize * size_of::<CColDef>(),
            true,
            eb,
        )
        .cast::<CColDef>();
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        let path_def: *const CColDef = (*store).path_def;
        let leaf_attno: *const i16 = (*store).leaf_attno;
        let hints: *const u8 = (*store).hints;
        let kinds: *const c_int = (*store).kinds;
        let scales: *const u8 = (*store).scales;
        for c in 0..ncols.max(0) as usize {
            if sift_f2_leaf_is_path(s.cast(), c as c_int) {
                *defs.add(c) = *path_def.add(c);
                continue;
            }
            let la = *leaf_attno.add(c);
            let mut ar = SiftF2AsPgReq::default().i(1, i32::from(la) - 1).p(0, desc);
            if sift_f2as_attr_info(&mut ar, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut typ = if *hints.add(c) == SIFT_CHINT_NUM64 {
                SIFT_COLT_NUMERIC
            } else {
                let br_oid = f2_type_oid(0, ar.u32s[0], ptr::null_mut(), eb);
                let mut br = SiftF2AsPgReq::default();
                br.u32s[1] = br_oid;
                let mut tr = SiftF2AsPgReq::default().u(0, br.u32s[1]);
                let _ = sift_f2as_col_type(&mut tr, eb);
                tr.u32s[1] as u8
            };
            let kc = *kinds.add(c) as u32;
            if kc != SIFT_CELL_F8 && (typ == SIFT_COLT_FLOAT4 || typ == SIFT_COLT_FLOAT8) {
                typ = SIFT_COLT_OTHER;
            }
            let st = if kc == SIFT_CELL_INT {
                SIFT_COLS_INT
            } else if kc == SIFT_CELL_F8 {
                if ar.u32s[0] == FLOAT4OID {
                    SIFT_COLS_F4
                } else {
                    SIFT_COLS_F8
                }
            } else {
                SIFT_COLS_STR
            };
            let sr_p = f2_pstrdup(ptr::null_mut(), ar.p[1], eb);
            let mut sr = SiftF2AsPgReq::default();
            sr.p[1] = sr_p;
            let flags = if kc == SIFT_CELL_STR && !sift_f2_attr_lossless_str(s, ar.p[2]) {
                SIFT_COLD_LOSSY
            } else {
                0
            };
            *defs.add(c) = CColDef {
                id: c as i16,
                parent: -1,
                kind: SIFT_COLK_SCALAR,
                store: st,
                flags,
                attno: la,
                r#type: typ,
                _pad0: [0; 5],
                path: c"".as_ptr(),
                scale: *scales.add(c),
                lanes: 0,
                lane: 0,
                _pad1: [0; 5],
                name: sr.p[1].cast(),
            };
        }
        let mut scr = SiftF2AsPgReq::default().i(1, ncols).p(0, cx).p(1, defs);
        if sift_f2as_schema_create(&mut scr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let schema = scr.p[2].cast::<CSiftColSchema>();
        (*store).schema = schema;
        let cp = f2_palloc_in(cx, 8, true, eb);
        let pol = f2_palloc_in(cx, ncols.max(1) as usize * 8, false, eb);
        let names = f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 8, false, eb)
            .cast::<*const c_char>();
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        cp.cast::<*mut c_void>().write(pol);
        for c in 0..ncols.max(0) as usize {
            *names.add(c) = (*(*schema).cols.add(c)).name;
        }
        let mut cc_def = [0u8; 8];
        let mut ccr = SiftF2AsPgReq::default()
            .i(1, ncols)
            .p(0, (*store).opts.compression)
            .p(1, names)
            .p(2, pol)
            .p(3, cc_def.as_mut_ptr());
        let st_cc = sift_f2as_policy(&mut ccr, eb);
        pfree(names.cast());
        if st_cc != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        if !ccr.p[4].is_null() {
            let cerr = CStr::from_ptr(ccr.p[4].cast::<c_char>()).to_string_lossy();
            let msg = CString::new(format!("compression of table \"{rname}\": {cerr}"))
                .unwrap_or_default();
            let mut er = SiftF2AsPgReq::default()
                .i(1, ERRCODE_INVALID_PARAMETER_VALUE as i32)
                .p(0, msg.as_ptr().cast_mut());
            return sift_f2as_raise_error(&mut er, eb);
        }
        (*store).comp_policy = cp;
        let mode = cc_def[0];
        let alg = cc_def[1];
        let calg: i8 = if mode == SIFT_CCM_NONE {
            -1
        } else if mode == SIFT_CCM_LAYER {
            alg as i8
        } else {
            0
        };
        (*store).spec.compress_alg = i32::from(calg);
        let sk_opt: *const c_char = (*store).opts.sketches;
        if !sk_opt.is_null() && *sk_opt != 0 {
            let sp = f2_palloc_in(cx, 2052, true, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let mut kr = SiftF2AsPgReq::default()
                .p(0, rel)
                .p(1, (*store).att_first)
                .p(2, sk_opt.cast_mut())
                .p(3, sp);
            if sift_f2as_kll(&mut kr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            (*store).sketch_policy = sp;
            (*store).spec.kll = sp;
        }
        let skip_opt: *const c_char = (*store).opts.skip_index;
        if !skip_opt.is_null() && *skip_opt != 0 {
            let sp = f2_palloc_in(cx, 16, true, eb);
            let decl = f2_palloc_in(cx, ncols.max(1) as usize, true, eb).cast::<u8>();
            let mut sdr = SiftF2AsPgReq::sub(8).p(0, cx).p(2, skip_opt.cast_mut());
            let _ = f2_op_err(0, &mut sdr, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            sp.cast::<SkipPolicy>().write(SkipPolicy {
                source: sdr.p[1],
                decl,
            });
            let att_first: *const c_int = (*store).att_first;
            let mut p = skip_opt.cast::<u8>();
            let mut any = false;
            while *p != 0 {
                while (*p).is_ascii_whitespace() || *p == b',' {
                    p = p.add(1);
                }
                if *p == 0 {
                    break;
                }
                let (ns, nl) = if *p == b'"' {
                    p = p.add(1);
                    let start = p;
                    while *p != 0 && *p != b'"' {
                        p = p.add(1);
                    }
                    let len = p.offset_from(start) as usize;
                    if *p == b'"' {
                        p = p.add(1);
                    }
                    (start, len)
                } else {
                    let start = p;
                    while *p != 0 && *p != b':' && *p != b',' && !(*p).is_ascii_whitespace() {
                        p = p.add(1);
                    }
                    (start, p.offset_from(start) as usize)
                };
                let mut p_mut = p.cast::<c_char>();
                let mut tr = SiftF2AsPgReq::default().p(0, (&raw mut p_mut));
                let _ = sift_f2as_skip_decl(&mut tr, eb);
                p = p_mut.cast::<u8>();
                let fl = tr.u32s[0] as u8;
                if fl == 0 || nl == 0 {
                    continue;
                }
                let needle = core::slice::from_raw_parts(ns, nl);
                let mut td_n = 0;
                if natts > 0 {
                    let (_, ar0) = f2_attr_info(desc, 0, eb);
                    td_n = ar0.i32s[5];
                }
                for a in 1..=td_n {
                    let (_, ar) = f2_attr_info(desc, a - 1, eb);
                    if !ar.b[1] && *att_first.add(a as usize) >= 0 {
                        let an = CStr::from_ptr(ar.p[1].cast::<c_char>()).to_bytes();
                        if an == needle {
                            *decl.add(*att_first.add(a as usize) as usize) |= fl;
                            any = true;
                            break;
                        }
                    }
                }
            }
            (*store).skip_policy = sp;
            if any {
                (*store).spec.skip_decl = decl;
            }
        }
        let paths_opt: *const c_char = (*store).opts.paths;
        if !paths_opt.is_null() && *paths_opt != 0 {
            let sh = f2_palloc_in(cx, 16, true, eb);
            let mut sdr = SiftF2AsPgReq::sub(8).p(0, cx).p(2, paths_opt.cast_mut());
            let _ = f2_op_err(0, &mut sdr, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            sh.cast::<PathPolicy>().write(PathPolicy {
                source: sdr.p[1],
                automatic: CStr::from_ptr(paths_opt).to_bytes() == b"auto",
            });
            (*store).shred = sh;
        }
        let opf = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
        let eq = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        (*store).opfamily = opf;
        (*store).eq_opno = eq;
        let att_first: *const c_int = (*store).att_first;
        for a in 1..=natts.max(0) as usize {
            if *att_first.add(a) < 0 {
                continue;
            }
            let (_, ar) = f2_attr_info(desc, (a - 1) as c_int, eb);
            let mut ocr = SiftF2AsPgReq::default().i(1, 8).u(0, ar.u32s[0]);
            let _ = sift_f2as_type_oid(&mut ocr, eb);
            let oc = ocr.u32s[1];
            if oc != 0 {
                ocr.i32s[1] = 5; // get_opclass_family
                ocr.u32s[0] = oc;
                let _ = sift_f2as_type_oid(&mut ocr, eb);
                let fam = ocr.u32s[1];
                ocr.i32s[1] = 6; // get_opclass_input_type
                ocr.u32s[0] = oc;
                let _ = sift_f2as_type_oid(&mut ocr, eb);
                let inp = ocr.u32s[1];
                let mut mr = SiftF2AsPgReq::default()
                    .u(0, fam)
                    .u(1, inp)
                    .u(2, inp)
                    .i(1, 3);
                let _ = sift_f2as_family_member(&mut mr, eb);
                *opf.add(a) = fam;
                *eq.add(a) = mr.u32s[3];
            }
        }
        crate::common::err_status(eb)
    }
}
/* ---- SiftStoreOps vtable Rust implementations ---- */
pub unsafe extern "C" fn sift_r3_rs_f2_owns_rel(relid: u32, is_table: bool) -> bool {
    unsafe {
        let rk = get_rel_relkind(relid);
        if is_table {
            (rk == RELKIND_RELATION as core::ffi::c_char
                || rk == RELKIND_MATVIEW as core::ffi::c_char)
                && sift_tbl_is_f2_oid(relid)
        } else if rk == RELKIND_INDEX as core::ffi::c_char {
            let mut r = SiftF2AsPgReq::sub(8).u(0, relid);
            pg_rs_call(ptr::null_mut(), |eb| f2_op_err(3, &mut r, eb));
            r.i32s[1] == SIFT_FORMAT2_MAJOR && !sift_col_index_stale(relid)
        } else {
            false
        }
    }
}
pub unsafe extern "C" fn sift_r3_rs_f2_schema(
    relid: u32,
    is_table: bool,
    out: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let Some((rel, st)) = crate::leaf::pg_req::f2_open_and_op3(relid, 2, eb) else {
                return crate::common::err_status(eb);
            };
            let store = st.cast::<CSiftF2Store>();
            let paths_ptr = (*store).paths;
            let paths = if !is_table || paths_ptr.is_null() {
                true
            } else {
                let mut pr = SiftF2AsPgReq::sub(9).ptrs((rel, st));
                let _ = f2_op_err(3, &mut pr, eb);
                pr.b[0]
            };
            let schema: *const CSiftColSchema = (*store).schema;
            let ncols = (*schema).ncols;
            let st_ncols: c_int = (*store).ncols;
            let natts: c_int = (*store).natts;
            let nleaves =
                f2_palloc_in(ptr::null_mut(), (natts as usize + 1) * 4, true, eb).cast::<c_int>();
            let kinds =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 4, false, eb).cast::<c_int>();
            let hints =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize, false, eb).cast::<u8>();
            let mut cr = SiftF2AsPgReq::sub(1).i(1, 0).i(2, 0).p(0, rel);
            let _ = f2_op_err(2, &mut cr, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let path_first: *const c_int = (*store).path_first;
            for a in 1..=natts.max(0) as usize {
                *nleaves.add(a) = if !paths && *path_first.add(a) >= 0 {
                    1
                } else {
                    sift_f2_store_attr_leaves(st, a as c_int)
                };
            }
            let st_kinds: *const c_int = (*store).kinds;
            let st_hints: *const u8 = (*store).hints;
            for c in 0..ncols.max(0) as usize {
                let cd = (*schema).cols.add(c);
                *kinds.add(c) = if (c as c_int) < st_ncols {
                    *st_kinds.add(c)
                } else {
                    sift_f2_def_kind(cd.cast())
                };
                *hints.add(c) = if (c as c_int) < st_ncols {
                    *st_hints.add(c)
                } else {
                    sift_f2_def_hint(cd.cast())
                };
            }
            let af_src: *const u8 = (*store).att_first.cast();
            let af_bytes = (natts as usize + 1) * 4;
            let af_dst = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            ptr::copy_nonoverlapping(af_src, af_dst.cast::<u8>(), af_bytes);
            let opf_src: *const u8 = (*store).opfamily.cast();
            let opf_dst = if !opf_src.is_null() {
                let d = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
                if !crate::common::err_failed(eb) {
                    ptr::copy_nonoverlapping(opf_src, d.cast::<u8>(), af_bytes);
                }
                d
            } else {
                ptr::null_mut()
            };
            out.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema>()
                .write(sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema {
                    natts,
                    is_table,
                    has_jsonb: (*store).has_jsonb,
                    _pad: [0; 2],
                    atts: ptr::null_mut(),
                    leaves: schema.cast(),
                    att_first: af_dst.cast(),
                    att_nleaves: nleaves,
                    att_opfamily: opf_dst.cast(),
                    leaf_kinds: kinds.cast(),
                    leaf_hints: hints,
                });
            crate::common::err_status(eb)
        });
    }
    true
}
pub unsafe extern "C" fn sift_r3_rs_f2_card_leaf(relid: u32, col: c_int) -> c_int {
    let mut lf = -1;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut mr = SiftF2AsPgReq::sub(10).u(0, relid);
            if f2_op_err(3, &mut mr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let ir = f2_rel_open(1, mr.u32s[0], 1, eb);
            if ir.is_null() {
                return crate::common::err_status(eb);
            }
            let mut cr = SiftF2AsPgReq::sub(1).p(0, ir);
            if f2_op_err(3, &mut cr, eb) == SiftStatus::Ok {
                let r_rel = cr.p[1];
                let natts: c_int =
                    (*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).natts;
                if col >= 0 && col < natts {
                    let first: *const c_int = (*r_rel.cast::<CSiftColRelPrefix>()).first;
                    lf = *first.add((col + 1) as usize);
                }
            }
            f2_rel_close(1, ir, 0, eb)
        });
    }
    lf
}
#[repr(C)]
#[derive(Copy, Clone)]
struct F2AsStatsMemo {
    key: u64,
    inval: u64,
    cid: u32,
    _pad: u32,
    stats: StoreStats,
}
pub unsafe extern "C" fn sift_r3_rs_f2_stats(relid: u32, is_table: bool, out: *mut c_void) -> bool {
    let store_stats = out.cast::<StoreStats>();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut hr = SiftF2AsPgReq::sub(13).u64v(0, size_of::<F2AsStatsMemo>() as u64);
            if f2_op_err(4, &mut hr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let cx = hr.p[0];
            let ht = hr.p[1];
            let (mut inval, mut cid) = (0u64, 0u32);
            if !ht.is_null() {
                let mut fr = SiftF2AsPgReq::sub(14).p(0, ht).u(0, relid).b(0, is_table);
                if f2_op_err(4, &mut fr, eb) != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                inval = fr.u64s[0];
                cid = fr.u32s[1];
                if !fr.p[1].is_null() {
                    let e = &*fr.p[1].cast::<F2AsStatsMemo>();
                    if e.inval == inval && e.cid == cid {
                        store_stats.write(e.stats);
                        return SiftStatus::Ok;
                    }
                }
            }
            let rel = f2_rel_open(0, relid, 1, eb);
            if rel.is_null() {
                return crate::common::err_status(eb);
            }
            let mut synr = SiftF2AsPgReq::sub(12).p(0, rel);
            if f2_op_err(4, &mut synr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut af = 0.0f64;
            let live = if synr.b[0] {
                synr.u64s[0] as f64
            } else {
                let mut pr = SiftF2AsPgReq::sub(5).i(1, 1).p(0, rel);
                if f2_op_err(4, &mut pr, eb) != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                let mut pl = pr.p[3];
                if !is_table {
                    let mut tr = SiftF2AsPgReq::sub(8).ptrs((
                        rel,
                        &raw mut pl,
                        if !cx.is_null() {
                            cx
                        } else {
                            f2_cur_mcxt().cast()
                        },
                    ));
                    let _ = f2_op_err(4, &mut tr, eb);
                    af = tr.f64s[0];
                }
                let plan = pl.cast::<sift_pg_table::types::CPlanSnapshot>();
                let tr = (*plan).total_rows;
                let td = (*plan).total_dead;
                (tr - td.min(tr)) as f64
            };
            let mut rfr = SiftF2AsPgReq::sub(3).b(0, true).p(0, rel);
            let _ = f2_op_err(2, &mut rfr, eb);
            let mut av = 1.0f64;
            if !is_table {
                let mut hor = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 0).u(0, rfr.u32s[1]);
                if f2_op_err(2, &mut hor, eb) == SiftStatus::Ok {
                    let hr_rel = hor.p[0];
                    let (_, hrf) = f2_rel_fields(hr_rel.cast(), false, eb);
                    av = if hrf.u32s[2] > 0 {
                        (f64::from(hrf.u32s[3]) / f64::from(hrf.u32s[2])).min(1.0)
                    } else {
                        0.0
                    };
                    let _ = f2_rel_close(0, hr_rel.cast(), 1, eb);
                }
            }
            let stats = StoreStats {
                live_rows: live,
                stored_bytes: rfr.u64s[0] * BLCKSZ as u64,
                allvis_frac: av,
                row_frac: 0.0,
                addr_frac: af,
            };
            store_stats.write(stats);
            let _ = f2_rel_close(0, rel, 1, eb);
            if !ht.is_null() {
                let mut mk = 0u64;
                let mut er = SiftF2AsPgReq::sub(15)
                    .p(0, ht)
                    .u(0, relid)
                    .b(0, is_table)
                    .p(2, &raw mut mk);
                if f2_op_err(4, &mut er, eb) == SiftStatus::Ok && !er.p[1].is_null() {
                    let e = &mut *er.p[1].cast::<F2AsStatsMemo>();
                    e.key = mk;
                    e.inval = inval;
                    e.cid = cid;
                    e.stats = stats;
                }
            }
            crate::common::err_status(eb)
        });
    }
    true
}
pub unsafe extern "C" fn sift_r3_rs_f2_open(
    es: *mut c_void,
    in_p: *const c_void,
    q: *const c_void,
    s: bool,
) -> *mut c_void {
    unsafe {
        let is_table: bool =
            (*in_p.cast::<sift_pg_agg_plan::plan::expr::lower::CSiftAggInput>()).is_table;
        let mut r =
            SiftF2AsPgReq::sub(13)
                .b(0, is_table)
                .b(1, s)
                .ptrs((es, in_p.cast_mut(), q.cast_mut()));
        pg_rs_call(ptr::null_mut(), |eb| f2_op_err(11, &mut r, eb));
        r.p[3]
    }
}
pub unsafe extern "C" fn sift_r3_rs_f2_cached_open(relid: u32) -> bool {
    let mut c = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let rel = f2_rel_open(0, relid, 1, eb);
            if rel.is_null() {
                return crate::common::err_status(eb);
            }
            let mut cr = SiftF2AsPgReq::sub(9).p(0, rel);
            if f2_op_err(4, &mut cr, eb) == SiftStatus::Ok {
                c = cr.b[0];
            }
            f2_rel_close(0, rel, 1, eb)
        });
    }
    c
}
