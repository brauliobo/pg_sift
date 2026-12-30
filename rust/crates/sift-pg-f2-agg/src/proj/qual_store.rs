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
#[derive(Clone, Copy)]
#[repr(C)]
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
    expr, f2_attr_info, f2_cur_mcxt, f2_err_msg, f2_palloc_in, f2_pstrdup, f2_rel_close,
    f2_rel_fields, f2_rel_open, f2_type_oid, scan, sift_f2as_attr_number, sift_f2as_col_type,
    sift_f2as_detoast, sift_f2as_family_member, sift_f2as_key_numeric, sift_f2as_kll,
    sift_f2as_numeric_datum, sift_f2as_numeric_leaf, sift_f2as_parse_scope, sift_f2as_policy,
    sift_f2as_schema_create, sift_f2as_skip_decl,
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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
        let cell = &mut *c;
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()));
            let mut nr = expr::F2AsNumericDatum { datum: d as u64 };
            if sift_f2as_numeric_datum(&mut nr, eb) != SiftStatus::Ok {
                drop(_old_mcxt.take());
                return crate::common::err_status(eb);
            }
            let num_d = nr.datum;
            let mut kr = expr::F2AsNumericLeaf {
                scale: i32::from(sc),
                datum: d as u64,
                ..Default::default()
            };
            if sift_f2as_numeric_leaf(&mut kr, eb) != SiftStatus::Ok {
                drop(_old_mcxt.take());
                return crate::common::err_status(eb);
            }
            if kr.fits {
                cell.i = kr.key;
            } else {
                let mut vr = expr::F2AsDetoast {
                    datum: num_d,
                    ..Default::default()
                };
                let _ = sift_f2as_detoast(&mut vr, eb);
                cell.xp = core::ptr::with_exposed_provenance::<c_char>(num_d as usize);
                cell.xplen = vr.size;
                cell.isnull = true;
                cell.tag = SIFT_COLTAG_UNSURE;
            }
            drop(_old_mcxt.take());
            crate::common::err_status(eb)
        });
    }
}
pub unsafe fn sift_r3_pg_store_num64_datum(k: i64, sc: u8, err: *mut SiftErrBuf) -> u64 {
    let mut r = expr::F2AsKeyNumeric {
        scale: i32::from(sc),
        key: k,
        ..Default::default()
    };
    if unsafe { sift_f2as_key_numeric(&mut r, err) } != SiftStatus::Ok {
        return 0;
    }
    r.datum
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
                sift_pg_base::guard::copy_opt(p.cast::<u8>(), dst.cast::<u8>(), len as usize);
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
        let (status, rfr_fields) = f2_rel_fields(rel.cast(), false, eb);
        if status != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let relid = rfr_fields.oid;
        let rname = sift_pg_base::cstr::cstr_lossy(rfr_fields.name.cast::<c_char>());
        let store = &mut *s.cast::<CSiftF2Store>();
        let mut pr = expr::F2AsParseScope {
            input: store.opts.scope.cast(),
            ..Default::default()
        };
        if sift_f2as_parse_scope(&mut pr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let Some(specs) = pr.scope.cast::<ScopeSpecs>().as_ref() else {
            let serr = if !pr.error.is_null() {
                CStr::from_ptr(pr.error.cast::<c_char>()).to_string_lossy()
            } else {
                std::borrow::Cow::Borrowed("invalid scope")
            };
            let msg =
                CString::new(format!("scope of table \"{rname}\": {serr}")).unwrap_or_default();
            return f2_err_msg(ERRCODE_INVALID_PARAMETER_VALUE as i32, &msg, eb);
        };
        let n = specs.n;
        let scopes = f2_palloc_in(store.cx, n.max(1) as usize * 16, true, eb);
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        store.scopes = scopes;
        let natts = store.natts;
        let att_first = opt_slice(store.att_first, natts.max(0) as usize + 1);
        let tc0 = store.spec.time_cols[0] as i16;
        for i in 0..n.max(0) as usize {
            let sp = specs.items.as_ptr().add(i).read();
            let fk: *const c_char = (&*sp).fk;
            let att = if fk.is_null() {
                0
            } else {
                let fk_m = fk.cast_mut();
                let mut ar = expr::F2AsAttrNumber {
                    relation: relid,
                    name: fk_m.cast(),
                    ..Default::default()
                };
                let _ = sift_f2as_attr_number(&mut ar, eb);
                ar.number
            };
            let member = if att > 0 && att <= natts {
                att_first[att as usize]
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
                return f2_err_msg(ERRCODE_UNDEFINED_COLUMN, &msg, eb);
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
        store.nscopes = n;
        crate::common::err_status(eb)
    }
}
pub unsafe fn sift_r3_rs_store_hydrate_inner(
    rel: *mut HostRel,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (status, rfr_fields) = f2_rel_fields(rel.cast(), false, eb);
        if status != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let desc = rfr_fields.descriptor;
        let rname = sift_pg_base::cstr::cstr_lossy(rfr_fields.name.cast::<c_char>());
        let store = &mut *s.cast::<CSiftF2Store>();
        let ncols = store.ncols;
        let natts = store.natts;
        let cx = store.cx;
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
        let ncu = ncols.max(0) as usize;
        let defs_sl = opt_slice_mut(defs, ncu);
        let path_def = opt_slice(store.path_def, ncu);
        let leaf_attno = opt_slice(store.leaf_attno, ncu);
        let hints = opt_slice(store.hints, ncu);
        let kinds = opt_slice(store.kinds, ncu);
        let scales = opt_slice(store.scales, ncu);
        for c in 0..ncu {
            if sift_f2_leaf_is_path(s.cast(), c as c_int) {
                defs_sl[c] = path_def[c];
                continue;
            }
            let la = leaf_attno[c];
            let (st, ar) = f2_attr_info(desc.cast(), i32::from(la) - 1, eb);
            if st != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut typ = if hints[c] == SIFT_CHINT_NUM64 {
                SIFT_COLT_NUMERIC
            } else {
                let br_oid = f2_type_oid(0, ar.type_id, ptr::null_mut(), eb);
                let mut tr = expr::F2AsColType {
                    type_id: br_oid,
                    ..Default::default()
                };
                let _ = sift_f2as_col_type(&mut tr, eb);
                tr.column_type as u8
            };
            let kc = kinds[c] as u32;
            if kc != SIFT_CELL_F8 && (typ == SIFT_COLT_FLOAT4 || typ == SIFT_COLT_FLOAT8) {
                typ = SIFT_COLT_OTHER;
            }
            let st = if kc == SIFT_CELL_INT {
                SIFT_COLS_INT
            } else if kc == SIFT_CELL_F8 {
                if ar.type_id == FLOAT4OID {
                    SIFT_COLS_F4
                } else {
                    SIFT_COLS_F8
                }
            } else {
                SIFT_COLS_STR
            };
            let sr_p = f2_pstrdup(ptr::null_mut(), ar.name.cast(), eb);
            let flags = if kc == SIFT_CELL_STR && !sift_f2_attr_lossless_str(s, ar.attribute.cast())
            {
                SIFT_COLD_LOSSY
            } else {
                0
            };
            defs_sl[c] = CColDef {
                id: c as i16,
                parent: -1,
                kind: SIFT_COLK_SCALAR,
                store: st,
                flags,
                attno: la,
                r#type: typ,
                _pad0: [0; 5],
                path: c"".as_ptr(),
                scale: scales[c],
                lanes: 0,
                lane: 0,
                _pad1: [0; 5],
                name: sr_p.cast(),
            };
        }
        let mut scr = expr::F2AsSchemaCreate {
            count: ncols,
            relation: cx.cast(),
            options: defs.cast(),
            ..Default::default()
        };
        if sift_f2as_schema_create(&mut scr, eb) != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        let schema_ptr = scr.schema.cast::<CSiftColSchema>();
        store.schema = schema_ptr;
        let schema = &*schema_ptr;
        let cp = f2_palloc_in(cx, 8, true, eb);
        let pol = f2_palloc_in(cx, ncols.max(1) as usize * 8, false, eb);
        let names = f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 8, false, eb)
            .cast::<*const c_char>();
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        cp.cast::<*mut c_void>().write(pol);
        let names_sl = opt_slice_mut(names, ncu);
        let sch_cols = opt_slice(schema.cols, ncu);
        for (dst, col) in names_sl.iter_mut().zip(sch_cols.iter()) {
            *dst = col.name;
        }
        let mut cc_def = [0u8; 8];
        let mut ccr = expr::F2AsPolicy {
            count: ncols,
            relation: store.opts.compression.cast(),
            schema: names.cast(),
            keys: pol.cast(),
            options: cc_def.as_mut_ptr().cast(),
            ..Default::default()
        };
        let st_cc = sift_f2as_policy(&mut ccr, eb);
        pfree(names.cast());
        if st_cc != SiftStatus::Ok {
            return crate::common::err_status(eb);
        }
        if !ccr.policy.is_null() {
            let cerr = CStr::from_ptr(ccr.policy.cast::<c_char>()).to_string_lossy();
            let msg = CString::new(format!("compression of table \"{rname}\": {cerr}"))
                .unwrap_or_default();
            return f2_err_msg(ERRCODE_INVALID_PARAMETER_VALUE as i32, &msg, eb);
        }
        store.comp_policy = cp;
        let calg: i8 = if cc_def[0] == SIFT_CCM_NONE {
            -1
        } else if cc_def[0] == SIFT_CCM_LAYER {
            cc_def[1] as i8
        } else {
            0
        };
        store.spec.compress_alg = i32::from(calg);
        let sk_opt = store.opts.sketches;
        if !sk_opt.is_null() && *sk_opt != 0 {
            let sp = f2_palloc_in(cx, 2052, true, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let mut kr = expr::F2AsKll {
                relation: rel.cast(),
                options: store.att_first.cast(),
                columns: sk_opt.cast(),
                settings: sp.cast(),
            };
            if sift_f2as_kll(&mut kr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            store.sketch_policy = sp;
            store.spec.kll = sp;
        }
        let skip_opt = store.opts.skip_index;
        if !skip_opt.is_null() && *skip_opt != 0 {
            let sp = f2_palloc_in(cx, 16, true, eb);
            let decl = f2_palloc_in(cx, ncols.max(1) as usize, true, eb).cast::<u8>();
            let option = f2_pstrdup(cx.cast(), skip_opt.cast(), eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            sp.cast::<SkipPolicy>().write(SkipPolicy {
                source: option.cast(),
                decl,
            });
            let att_first = store.att_first;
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
                let mut tr = expr::F2AsSkipDecl {
                    declaration: (&raw mut p_mut).cast(),
                    ..Default::default()
                };
                let _ = sift_f2as_skip_decl(&mut tr, eb);
                p = p_mut.cast::<u8>();
                let fl = tr.count as u8;
                if fl == 0 || nl == 0 {
                    continue;
                }
                let needle = sift_pg_base::guard::opt_slice(ns, nl);
                let td_n = if natts > 0 {
                    f2_attr_info(desc.cast(), 0, eb).1.columns
                } else {
                    0
                };
                let att_sl = opt_slice(att_first, td_n.max(0) as usize + 1);
                let decl_sl = opt_slice_mut(decl, ncu);
                for a in 1..=td_n {
                    let (_, ar) = f2_attr_info(desc.cast(), a - 1, eb);
                    let af = att_sl[a as usize];
                    if !ar.dropped && af >= 0 {
                        let an = sift_pg_base::cstr::cstr_bytes(ar.name.cast::<c_char>());
                        if an == needle {
                            decl_sl[af as usize] |= fl;
                            any = true;
                            break;
                        }
                    }
                }
            }
            store.skip_policy = sp;
            if any {
                store.spec.skip_decl = decl;
            }
        }
        let paths_opt = store.opts.paths;
        if !paths_opt.is_null() && *paths_opt != 0 {
            let sh = f2_palloc_in(cx, 16, true, eb);
            let option = f2_pstrdup(cx.cast(), paths_opt.cast(), eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            sh.cast::<PathPolicy>().write(PathPolicy {
                source: option.cast(),
                automatic: sift_pg_base::cstr::cstr_bytes(paths_opt) == b"auto",
            });
            store.shred = sh;
        }
        let opf = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
        let eq = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
        if crate::common::err_failed(eb) {
            return crate::common::err_status(eb);
        }
        store.opfamily = opf;
        store.eq_opno = eq;
        let natts_u = natts.max(0) as usize;
        let att_first = opt_slice(store.att_first, natts_u + 1);
        let opf_sl = opt_slice_mut(opf, natts_u + 1);
        let eq_sl = opt_slice_mut(eq, natts_u + 1);
        for a in 1..=natts_u {
            if att_first[a] < 0 {
                continue;
            }
            let (_, ar) = f2_attr_info(desc.cast(), (a - 1) as c_int, eb);
            let oc = f2_type_oid(8, ar.type_id, ptr::null_mut(), eb);
            if oc != 0 {
                let fam = f2_type_oid(5, oc, ptr::null_mut(), eb);
                let inp = f2_type_oid(6, oc, ptr::null_mut(), eb);
                let mut mr = expr::F2AsFamilyMember {
                    family: fam,
                    left_type: inp,
                    right_type: inp,
                    strategy: 3,
                    ..Default::default()
                };
                let _ = sift_f2as_family_member(&mut mr, eb);
                opf_sl[a] = fam;
                eq_sl[a] = mr.operator;
            }
        }
        crate::common::err_status(eb)
    }
}
/* ---- SiftStoreOps vtable Rust implementations ---- */
pub unsafe extern "C" fn sift_r3_rs_f2_owns_rel(relid: u32, is_table: bool) -> bool {
    let rk = unsafe { get_rel_relkind(relid) };
    if is_table {
        (rk == RELKIND_RELATION as core::ffi::c_char || rk == RELKIND_MATVIEW as core::ffi::c_char)
            && unsafe { sift_tbl_is_f2_oid(relid) }
    } else if rk == RELKIND_INDEX as core::ffi::c_char {
        let mut r_index1: i32 = Default::default();
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                scan::sift_pg_f2scan_col_index_oid_engine(relid, &raw mut r_index1, eb)
            })
        };
        r_index1 == SIFT_FORMAT2_MAJOR && !unsafe { sift_col_index_stale(relid) }
    } else {
        false
    }
}
pub unsafe extern "C" fn sift_r3_rs_f2_schema(
    relid: u32,
    is_table: bool,
    out: *mut sift_abi::handles::SiftStoreSchema,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let Some((rel, st)) = crate::leaf::pg_req::f2_open_relation_with(
                relid,
                scan::sift_pg_f2scan_f2_store_open,
                eb,
            ) else {
                return crate::common::err_status(eb);
            };
            let store = &*st.cast::<CSiftF2Store>();
            let paths = if !is_table || store.paths.is_null() {
                true
            } else {
                let mut pr_flag0: bool = Default::default();
                let _ = scan::sift_pg_f2scan_tbl_f2_paths_ready(
                    rel.cast(),
                    st.cast(),
                    &raw mut pr_flag0,
                    eb,
                );
                pr_flag0
            };
            let schema_ptr = store.schema;
            let schema = &*schema_ptr;
            let ncols = schema.ncols;
            let st_ncols = store.ncols;
            let natts = store.natts;
            let nleaves =
                f2_palloc_in(ptr::null_mut(), (natts as usize + 1) * 4, true, eb).cast::<c_int>();
            let kinds =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 4, false, eb).cast::<c_int>();
            let hints =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize, false, eb).cast::<u8>();
            let _ = f2_rel_close(0, rel.cast(), 0, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let natts_u = natts.max(0) as usize;
            let ncu = ncols.max(0) as usize;
            let path_first = opt_slice(store.path_first, natts_u + 1);
            let nleaves_sl = opt_slice_mut(nleaves, natts_u + 1);
            for a in 1..=natts_u {
                nleaves_sl[a] = if !paths && path_first[a] >= 0 {
                    1
                } else {
                    sift_f2_store_attr_leaves(st.cast(), a as c_int)
                };
            }
            let st_ncu = st_ncols.max(0) as usize;
            let st_kinds = opt_slice(store.kinds, st_ncu);
            let st_hints = opt_slice(store.hints, st_ncu);
            let kinds_sl = opt_slice_mut(kinds, ncu);
            let hints_sl = opt_slice_mut(hints, ncu);
            for c in 0..ncu {
                let cd = schema.cols.add(c);
                kinds_sl[c] = if c < st_ncu {
                    st_kinds[c]
                } else {
                    sift_f2_def_kind(cd.cast())
                };
                hints_sl[c] = if c < st_ncu {
                    st_hints[c]
                } else {
                    sift_f2_def_hint(cd.cast())
                };
            }
            let af_src: *const u8 = store.att_first.cast();
            let af_bytes = (natts as usize + 1) * 4;
            let af_dst = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            sift_pg_base::guard::copy_opt(af_src, af_dst.cast::<u8>(), af_bytes);
            let opf_src: *const u8 = store.opfamily.cast();
            let opf_dst = if !opf_src.is_null() {
                let d = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
                if !crate::common::err_failed(eb) {
                    sift_pg_base::guard::copy_opt(opf_src, d.cast::<u8>(), af_bytes);
                }
                d
            } else {
                ptr::null_mut()
            };
            out.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema>()
                .write(sift_pg_agg_exec::abi::win_topn::CSiftStoreSchema {
                    natts,
                    is_table,
                    has_jsonb: store.has_jsonb,
                    _pad: [0; 2],
                    atts: ptr::null_mut(),
                    leaves: schema_ptr.cast(),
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
            let mut mr_oid0: u32 = relid;
            if scan::sift_pg_f2scan_rel_must_exist(&raw mut mr_oid0, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let ir = f2_rel_open(1, mr_oid0, 1, eb);
            if ir.is_null() {
                return crate::common::err_status(eb);
            }
            let mut cr_ptr1: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_col_rel_private(
                ir.cast(),
                (&raw mut cr_ptr1).cast(),
                Default::default(),
                Default::default(),
                eb,
            ) == SiftStatus::Ok
            {
                let r_rel = cr_ptr1;
                let natts: c_int =
                    (&*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).natts;
                if col >= 0 && col < natts {
                    let first: *const c_int = (&*r_rel.cast::<CSiftColRelPrefix>()).first;
                    let idx = (col + 1) as usize;
                    lf = opt_slice(first, idx + 1)[idx];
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
pub unsafe extern "C" fn sift_r3_rs_f2_stats(
    relid: u32,
    is_table: bool,
    out: *mut sift_abi::handles::SiftStoreStats,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut hr_ptr0: *mut u8 = core::ptr::null_mut();
            let mut hr_ptr1: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_col_plan_memo(
                (&raw mut hr_ptr0).cast(),
                (&raw mut hr_ptr1).cast(),
                size_of::<F2AsStatsMemo>() as u64,
                eb,
            ) != SiftStatus::Ok
            {
                return crate::common::err_status(eb);
            }
            let cx = hr_ptr0;
            let ht = hr_ptr1;
            let mut inval = 0u64;
            let mut cid = 0u32;
            if !ht.is_null() {
                let mut fr_ptr1 = core::ptr::null_mut();
                let mut fr_oid1: u32 = Default::default();
                let mut fr_value0: u64 = Default::default();
                if scan::sift_pg_f2scan_col_plan_memo_find_rel(
                    ht.cast(),
                    &raw mut fr_ptr1,
                    is_table,
                    relid,
                    &raw mut fr_oid1,
                    &raw mut fr_value0,
                    eb,
                ) != SiftStatus::Ok
                {
                    return crate::common::err_status(eb);
                }
                inval = fr_value0;
                cid = fr_oid1;
                if !fr_ptr1.is_null() {
                    let e = &*fr_ptr1.cast::<F2AsStatsMemo>();
                    if e.inval == inval && e.cid == cid {
                        out.cast::<StoreStats>().write(e.stats);
                        return SiftStatus::Ok;
                    }
                }
            }
            let rel = f2_rel_open(0, relid, 1, eb);
            if rel.is_null() {
                return crate::common::err_status(eb);
            }
            let mut synr_value0: u64 = 0;
            let (st, syn_out) = crate::leaf::pg_req::try_pg_err(eb, || {
                crate::stats::synopsis::sift_col_plan_synopsis_stats(rel, &raw mut synr_value0)
            });
            let (SiftStatus::Ok, Some(synr_flag0)) = (st, syn_out) else {
                return crate::common::err_status(eb);
            };
            let mut af = 0.0f64;
            let live = if synr_flag0 {
                synr_value0 as f64
            } else {
                let mut pr_ptr3: *mut u8 = core::ptr::null_mut();
                if scan::sift_pg_f2scan_plan_cache_get_plan(
                    rel.cast(),
                    (&raw mut pr_ptr3).cast(),
                    eb,
                ) != SiftStatus::Ok
                {
                    return crate::common::err_status(eb);
                }
                let mut pl = pr_ptr3;
                if !is_table {
                    let mut tr_float0: f64 = Default::default();
                    let _ = scan::sift_pg_f2scan_plan_tail_stats(
                        rel.cast(),
                        (&raw mut pl).cast(),
                        if !cx.is_null() {
                            cx.cast()
                        } else {
                            f2_cur_mcxt().cast()
                        },
                        &raw mut tr_float0,
                        eb,
                    );
                    af = tr_float0;
                }
                let plan = &*pl.cast::<sift_pg_table::types::CPlanSnapshot>();
                plan.total_rows.saturating_sub(plan.total_dead) as f64
            };
            let (_, rfr_fields) = crate::leaf::pg_req::f2_rel_fields(rel.cast(), true, eb);
            let mut av = 1.0f64;
            if !is_table {
                let hr_rel = crate::leaf::pg_req::f2_rel_open(0, rfr_fields.heap_oid, 1, eb);
                if !hr_rel.is_null() {
                    let (_, hrf) = f2_rel_fields(hr_rel, false, eb);
                    av = if hrf.pages > 0 {
                        (f64::from(hrf.visible_pages) / f64::from(hrf.pages)).min(1.0)
                    } else {
                        0.0
                    };
                    let _ = f2_rel_close(0, hr_rel, 1, eb);
                }
            }
            let stats = StoreStats {
                live_rows: live,
                stored_bytes: rfr_fields.blocks * BLCKSZ as u64,
                allvis_frac: av,
                row_frac: 0.0,
                addr_frac: af,
            };
            out.cast::<StoreStats>().write(stats);
            let _ = f2_rel_close(0, rel, 1, eb);
            if !ht.is_null() {
                let mut mk = 0u64;
                let mut er_ptr1 = core::ptr::null_mut();
                let mut er_ptr2: *mut core::ffi::c_void = (&raw mut mk).cast();
                if scan::sift_pg_f2scan_col_plan_rel_key(
                    ht.cast(),
                    &raw mut er_ptr1,
                    (&raw mut er_ptr2).cast(),
                    is_table,
                    relid,
                    eb,
                ) == SiftStatus::Ok
                    && !er_ptr1.is_null()
                {
                    let e = &mut *er_ptr1.cast::<F2AsStatsMemo>();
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
    es: *mut sift_abi::PgExecutorState,
    in_p: *const sift_abi::handles::SiftAggInput,
    q: *const sift_abi::handles::SiftAggVexpr,
    s: bool,
) -> *mut c_void {
    let is_table: bool = unsafe {
        (*in_p.cast::<sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput>()).is_table
    };
    let mut r_ptr3: *mut u8 = core::ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan::sift_pg_f2scan_value_11_13(
                es.cast(),
                crate::common::host_arg(in_p),
                crate::common::host_arg(q),
                (&raw mut r_ptr3).cast(),
                is_table,
                s,
                eb,
            )
        })
    };
    r_ptr3.cast()
}
pub unsafe extern "C" fn sift_r3_rs_f2_cached_open(relid: u32) -> bool {
    let mut c = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let rel = f2_rel_open(0, relid, 1, eb);
            if rel.is_null() {
                return crate::common::err_status(eb);
            }
            let mut cr_flag0: bool = Default::default();
            if scan::sift_pg_f2scan_plan_cache_open_cached(rel.cast(), &raw mut cr_flag0, eb)
                == SiftStatus::Ok
            {
                c = cr_flag0;
            }
            f2_rel_close(0, rel, 1, eb)
        });
    }
    c
}
