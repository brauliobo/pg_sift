//! Pure Rust Format 1 table layout, schema cache, compression policy, preagg spec,
//! seal writer flush, and paths/DDL checks (replacing `table_f1_seg_load_pg.c`).

use crate::abi::consts::{RELATION_RELATION_ID, SIFT_FORMAT_MAJOR};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLT_BYTEA, SIFT_COLT_OTHER, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::codec_policy::sift_cc_policy_for_columns;
use crate::col::shred::pg::sift_shred_array_elem_ok;
use crate::dml::c_prims::{
    MemoryContextSwitchTo, col_off, mcxt_create_small, mcxt_delete, rd_at, rel_off, wr_at,
};
use crate::dml::core_orch::tbl_rel_impl;
use crate::dml::gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::dml::leaf::{
    CSiftTblLayout, SIFT_COL_FORMAT_VERS, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_VERS,
    SIFT_TBL_LOOKUP_PCT, SIFT_TBL_OPT_COMPRESSION, SIFT_TBL_OPT_DICT_LOOKUP,
    SIFT_TBL_OPT_KEY_TABLE,
};
use crate::host::sift_col_shred_leaf;
use crate::host::sift_col_type_of_oid;
use crate::pagg::opt::{sift_cpagg_spec_calendar, sift_cpagg_spec_default};
use crate::store::store_entry::sift_store_new_gen;
use crate::table::am::am_leaf::sift_cat_oid_rs;
use crate::table::am::opts_leaf::{f1_opt_bool_rs, f1_opt_str_rs};
use crate::table::am::router::sift_tbl_is_f2;
use crate::table::am::wal::{sift_tbl_decoded, sift_tbl_published};
use crate::table::col::runs::sift_crun_leaf_ok;
use crate::table::common::{
    INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_INVALID_PARAM,
    TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, TABLE_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in,
    raise_pg_err, tbl_pg_void,
};
use crate::table::f2::leaf::{
    Q_REL_NAME, Q_REL_OID, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_OID, Q_UTIL_LIST_NTH_PTR, list_free,
    sift_tbl_is_table, tbl_q, tbl_q_cstr,
};
use sift_pg_col::host::types::SiftColShredAdapter;

pub(crate) use crate::dml::seg_maint::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs,
    group_live_rows_rs, merge_rs,
};

use crate::abi::bm::SIFT_COL_FORMAT_CALENDAR;

use crate::dml::common::sift_col_format_minor;
pub(crate) use crate::dml::leaf::CSealWriter;

#[inline]
fn col_def_needs_wide(d: &CSiftColDefRaw) -> bool {
    let is_image = matches!(d.type_, 19..=22) || (d.store == 4 && matches!(d.type_, 9 | 13));
    d._pad2[0] > 0 || d._pad2[1] > 0 || matches!(d.type_, 15..=18) || is_image
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftColDefRaw {
    id: i16,
    parent: i16,
    kind: u8,
    store: u8,
    _pad0: [u8; 2],
    attno: i16,
    type_: u8,
    _pad1: [u8; 5],
    path: *const c_char,
    scale: u8,
    _pad2: [u8; 7],
    name: *const c_char,
}

impl Default for CSiftColDefRaw {
    fn default() -> Self {
        Self {
            id: 0,
            parent: -1,
            kind: 0,
            store: 0,
            _pad0: [0; 2],
            attno: 0,
            type_: 0,
            _pad1: [0; 5],
            path: c"".as_ptr(),
            scale: 0,
            _pad2: [0; 7],
            name: ptr::null(),
        }
    }
}

pub(crate) fn tbl_col_format_rs(vers: bool) -> c_int {
    let minor = unsafe { sift_col_format_minor };
    if vers {
        minor.max(SIFT_COL_FORMAT_VERS as c_int)
    } else {
        minor
    }
}

#[inline]
pub(crate) fn seg_is_unfrozen(kind: u32, flags: u32, format: u32, reserved: u32) -> bool {
    kind == u32::from(SIFT_SEG_IMMUTABLE)
        && ((flags & SIFT_SEG_VERS as u32) != 0
            || (format < SIFT_COL_FORMAT_VERS as u32 && reserved != 0))
}

pub(crate) fn declared_paths_rs(
    rel: *mut HostRel,
    skip: i16,
    extra: *const c_char,
) -> Result<Option<std::ffi::CString>, SiftError> {
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let natts = crate::table::f2::leaf_fast::natts(desc)? as usize;
    let mut specs: Vec<Option<String>> = vec![None; natts];
    let reloid = sift_cat_oid_rs(c"table_paths")?;
    if reloid != INVALID_OID {
        let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0);
        let pr = crate::table::f2::pg::open_table(reloid, 1)?;
        let snap_raw = crate::table::f2::pg::transaction_snapshot()?;
        let snap = crate::table::f2::pg::register_snapshot(snap_raw.cast())?;
        let scan = crate::table::f2::pg::paths_scan(pr, snap.cast(), relid as u32)?;
        let res = (|| -> Result<(), SiftError> {
            loop {
                let row = crate::table::f2::pg::paths_next(pr, scan)?;
                if !row.ok {
                    break;
                }
                let col_name = unsafe { cstr_str(row.name.cast()) };
                let path_val = unsafe { cstr_str(row.path.cast()) }.to_owned();
                for a in 1..=natts {
                    if a as i16 == skip {
                        continue;
                    }
                    let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, desc)?;
                    if ai.dropped == 0
                        && (ai.typid as u32) == JSONBOID
                        && unsafe { cstr_str(ai.name.cast()) } == col_name
                    {
                        specs[a - 1] = Some(path_val.clone());
                    }
                }
            }
            Ok(())
        })();
        let _ = crate::table::f2::pg::end_scan(scan);
        let _ = crate::table::f2::pg::unregister_snapshot(snap.cast());
        let _ = crate::table::f2::pg::close_table(pr, 1);
        res?;
    }
    if !extra.is_null() {
        let es = unsafe { cstr_str(extra) };
        if !es.is_empty() && skip >= 1 && (skip as usize) <= natts {
            specs[(skip - 1) as usize] = Some(es.to_owned());
        }
    }
    let joined: Vec<&str> = specs
        .iter()
        .filter_map(|s| s.as_deref())
        .filter(|s| !s.is_empty())
        .collect();
    if joined.is_empty() {
        return Ok(None);
    }
    Ok(std::ffi::CString::new(joined.join(", ")).ok())
}

pub(crate) fn layout_build_rs(
    rel: *mut HostRel,
    cxt: *mut HostMemCtx,
    paths: Option<&CStr>,
) -> Result<*mut CSiftTblLayout, SiftError> {
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let natts = crate::table::f2::leaf_fast::natts(desc)? as usize;
    let l = pg_alloc_in(cxt, 48, true)?;
    let leaf = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), false)?.cast::<c_int>();
    let first = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), true)?.cast::<c_int>();
    let shred = if let Some(p) = paths {
        crate::table::f2::pg::shred_create(
            cxt.cast(),
            desc,
            p.as_ptr().cast_mut().cast(),
            natts as i32,
        )?
    } else {
        ptr::null_mut()
    };
    let mut npath = 0usize;
    if !shred.is_null() {
        for a in 1..=natts {
            npath += unsafe { shred_leaf_count(&*(shred.cast()), a) };
        }
    }
    let mut defs = vec![CSiftColDefRaw::default(); natts + npath + 1];
    let mut n = 0usize;
    let mut att_names: Vec<*const c_char> = vec![ptr::null(); natts + 1];
    for a in 1..=natts {
        unsafe { *leaf.add(a) = -1 };
        let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, desc)?;
        att_names[a] = ai.name.cast();
        if ai.dropped != 0 {
            continue;
        }
        let base_oid = ai.base as u32;
        let (store, scale) =
            crate::dml::datum_io::att_store_rs(ai.attr, base_oid, ai.byval != 0, ai.length as i16);
        let ty = sift_col_type_of_oid(base_oid);
        unsafe { *leaf.add(a) = n as c_int };
        defs[n] = CSiftColDefRaw {
            id: n as i16,
            parent: -1,
            kind: SIFT_COLK_SCALAR,
            store,
            _pad0: [0; 2],
            attno: a as i16,
            type_: ty,
            _pad1: [0; 5],
            path: c"".as_ptr(),
            scale,
            _pad2: [0; 7],
            name: att_names[a],
        };
        if col_def_needs_wide(&defs[n]) {
            defs[n].type_ = SIFT_COLT_OTHER;
        }
        n += 1;
    }
    if !shred.is_null() {
        for a in 1..=natts {
            let k = unsafe { shred_leaf_count(&*(shred.cast()), a) };
            unsafe { *first.add(a) = n as c_int };
            for i in 0..k {
                let d = &mut defs[n + i];
                unsafe {
                    sift_col_shred_leaf(
                        shred.cast(),
                        a as c_int,
                        i as c_int,
                        (d as *mut CSiftColDefRaw).cast(),
                    )
                };
                d.id = (n + i) as i16;
                d.attno = a as i16;
                d.name = att_names[a];
                d.parent = if d.parent < 0 {
                    -1
                } else {
                    (n as i16) + d.parent
                };
            }
            n += k;
        }
    }
    let exc = n as c_int;
    defs[n] = CSiftColDefRaw {
        id: n as i16,
        parent: -1,
        kind: SIFT_COLK_SCALAR,
        store: SIFT_COLS_VAR,
        _pad0: [0; 2],
        attno: 0,
        type_: SIFT_COLT_BYTEA,
        _pad1: [0; 5],
        path: c"exceptions".as_ptr(),
        scale: 0,
        _pad2: [0; 7],
        name: ptr::null(),
    };
    n += 1;
    let lim = unsafe {
        crate::c_host::sift_host_limit_get(c"col_leaves".as_ptr(), SIFT_COL_MAX_COLS as i64)
    } as usize;
    if n > lim {
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
        let extra_msg = if npath > 0 {
            " and its declared paths hold the rest"
        } else {
            ""
        };
        return Err(raise_pg_err(
            TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("a sift_table holds at most {} columns", lim - 1),
            Some(&format!(
                "Table \"{rname}\" has {}{extra_msg}.",
                n - 1 - npath
            )),
            None,
        ));
    }
    let schema =
        crate::table::f2::pg::schema_create(cxt.cast(), defs.as_mut_ptr().cast(), n as i32)?;
    unsafe {
        wr_at(l, 0, schema);
        wr_at(l, 8, natts as c_int);
        wr_at(l, 16, leaf);
        wr_at(l, 24, exc);
        wr_at(l, 32, shred);
        wr_at(l, 40, first);
    }
    Ok(l.cast())
}

pub(crate) fn layout_policy_rs(
    rel: *mut HostRel,
    l: *const c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let st = tbl_rel_impl(rel)?;
        let schema: *const c_void = rd_at(l, 0);
        let exc: c_int = rd_at(l, 24);
        let ncols: usize = rd_at::<c_int>(schema, col_off::SCHEMA_NCOLS).max(0) as usize;
        let cols_p: *const u8 = rd_at(schema, col_off::SCHEMA_COLS);
        let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
        let pol = pg_alloc_in(ptr::null_mut(), ncols.max(1) * 8, false)?;
        let mut names: Vec<*const c_char> = Vec::with_capacity(ncols.max(1));
        for i in 0..ncols {
            let def = cols_p.add(i * col_off::DEF_SIZE);
            let path_p: *const c_char = rd_at(def, col_off::DEF_PATH);
            let attno: i16 = rd_at(def, col_off::DEF_ATTNO);
            let nm = if i as c_int == exc {
                c"exceptions".as_ptr()
            } else if !path_p.is_null() && *path_p != 0 {
                path_p
            } else {
                crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?
                    .name
                    .cast()
            };
            names.push(nm);
        }
        let opts: *const crate::table::am::opts_leaf::SiftTblOptsRs = rd_at(st, rel_off::OPTS);
        let spec = f1_opt_str_rs(opts, SIFT_TBL_OPT_COMPRESSION);
        let err = sift_cc_policy_for_columns(
            spec,
            names.as_ptr(),
            ncols as c_int,
            pol.cast(),
            ptr::null_mut(),
        );
        if !err.is_null() {
            let (sp_s, err_s) = (cstr_str(spec), cstr_str(err));
            return Err(raise_pg_err(
                TABLE_ERR_INVALID_PARAM,
                &format!("invalid compression option \"{sp_s}\": {err_s}"),
                None,
                None,
            ));
        }
        Ok(pol)
    }
}

pub(crate) fn pagg_spec_rs(
    rel: *mut HostRel,
    schema: *const c_void,
    spec: *mut c_void,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let opts: *const crate::table::am::opts_leaf::SiftTblOptsRs =
        unsafe { rd_at(st, rel_off::OPTS) };
    unsafe { sift_cpagg_spec_default(schema.cast(), spec.cast()) };
    let ncols: usize = unsafe { rd_at::<c_int>(schema, col_off::SCHEMA_NCOLS).max(0) as usize };
    let kinds: bool = unsafe { rd_at(schema, col_off::SCHEMA_KINDS) };
    let lookup_on = f1_opt_bool_rs(opts, SIFT_TBL_OPT_DICT_LOOKUP);
    unsafe {
        wr_at::<bool>(spec, 18, true);
        wr_at::<bool>(spec, 20, true);
        for c in 0..ncols {
            wr_at::<bool>(spec, 928 + c, lookup_on);
        }
        wr_at::<u8>(spec, 1057, SIFT_TBL_LOOKUP_PCT as u8);
        if sift_col_format_minor >= SIFT_COL_FORMAT_CALENDAR as i32 && !kinds {
            sift_cpagg_spec_calendar(schema.cast(), spec.cast());
        }
        let ndims: usize = rd_at::<c_int>(spec, 2864).max(0) as usize;
        for d in 0..ndims {
            let cal: bool = rd_at(spec, 2868 + d * 22 + 3);
            wr_at::<bool>(spec, 2868 + d * 22 + 5, cal);
        }
    }
    if kinds {
        return Ok(());
    }
    let key_tbl = f1_opt_bool_rs(opts, SIFT_TBL_OPT_KEY_TABLE);
    unsafe {
        wr_at::<bool>(spec, 790, true);
        wr_at::<bool>(spec, 19, key_tbl);
    }
    let cols_p: *const u8 = unsafe { rd_at(schema, col_off::SCHEMA_COLS) };
    for c in 0..ncols {
        let d = unsafe { cols_p.add(c * col_off::DEF_SIZE) };
        let attno: i16 = unsafe { rd_at(d, col_off::DEF_ATTNO) };
        let path_p: *const c_char = unsafe { rd_at(d, col_off::DEF_PATH) };
        if attno <= 0 || (!path_p.is_null() && unsafe { *path_p != 0 }) {
            continue;
        }
        let is_key = crate::dml::stor_direct::col_key_attr(rel, attno, schema, d.cast())?;
        let ty: u8 = unsafe { rd_at(d, 10) };
        let is_run = (ty == SIFT_COLT_TIMESTAMP || ty == SIFT_COLT_TIMESTAMPTZ)
            && unsafe { sift_crun_leaf_ok(schema.cast(), d.cast()) };
        unsafe {
            wr_at::<bool>(spec, 21 + c, is_key);
            wr_at::<bool>(spec, 1058 + c, is_key);
            wr_at::<bool>(spec, 1186 + c, is_run);
        }
    }
    Ok(())
}

pub(crate) fn seal_flush_rs(sw: &mut CSealWriter) -> Result<(), SiftError> {
    let old = unsafe { MemoryContextSwitchTo(sw.cxt) };
    let res = (|| -> Result<(), SiftError> {
        let nrows: u32 = unsafe { rd_at(sw.batch, col_off::BATCH_NROWS) };
        if nrows > 0 {
            if sw.w.is_null() {
                let schema: *const c_void = unsafe { rd_at(sw.l, 0) };
                let wt = crate::table::f2::pg::write_begin(sw.rel, 1)?;
                crate::table::f2::pg::write_expect(wt, sw.expect)?;
                let gen_id = unsafe { sift_store_new_gen(sw.rel) };
                let w = crate::dml::stor_direct::colw_begin(
                    i64::from(sw.format),
                    wt,
                    schema.cast_mut(),
                    sw.policy.cast_mut(),
                    sw.cxt,
                    gen_id,
                    sw.budget as u64,
                )? as usize as *mut c_void;
                let mut sp = vec![0u8; 3512];
                pagg_spec_rs(sw.rel, schema, sp.as_mut_ptr().cast())?;
                crate::dml::stor_direct::colw_set_preagg(w, sp.as_mut_ptr().cast())?;
                sw.wt = wt;
                sw.w = w;
            }
            crate::dml::stor_direct::colw_add(sw.w, sw.batch)?;
        }
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    res
}

pub(crate) fn layout_of_rs(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<*const CSiftTblLayout, SiftError> {
    let cur: *const CSiftTblLayout = unsafe { rd_at(st, rel_off::LAYOUT) };
    if !cur.is_null() {
        return Ok(cur);
    }
    let st_cxt: *mut HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
    let paths = declared_paths_rs(rel, 0, ptr::null())?;
    let l = layout_build_rs(rel, st_cxt, paths.as_deref())?;
    unsafe { wr_at(st, rel_off::LAYOUT, l) };
    Ok(l)
}

pub(crate) fn layout_adopt_rs(
    rel: *mut HostRel,
    st: *mut c_void,
    from: *mut c_void,
) -> Result<(), SiftError> {
    let cur: *const c_void = unsafe { rd_at(st, rel_off::LAYOUT) };
    if cur.is_null() {
        let st_cxt: *mut HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
        let paths = declared_paths_rs(from.cast(), 0, ptr::null())?;
        let l = layout_build_rs(rel, st_cxt, paths.as_deref())?;
        unsafe { wr_at(st, rel_off::LAYOUT, l) };
    }
    Ok(())
}

pub(crate) fn layout_ready_rs(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTableState,
) -> Result<(), SiftError> {
    let _ = layout_of_rs(rel, st)?;
    Ok(())
}

pub(crate) fn layout_check_rs(rel: *mut HostRel) -> Result<(), SiftError> {
    let cx = mcxt_create_small(ptr::null_mut(), c"sift_table layout check")?;
    let paths = declared_paths_rs(rel, 0, ptr::null())?;
    let r = layout_build_rs(rel, cx, paths.as_deref()).map(|_| ());
    let _ = mcxt_delete(cx);
    r
}

pub(crate) fn schema_of_rs(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTableState,
    dir: *const c_void,
    seg_idx: usize,
) -> Result<*mut c_void, SiftError> {
    let segs: *const crate::store::types::CSiftSegEntry = unsafe {
        crate::dml::c_prims::ptr_at(dir.cast_mut(), crate::dml::c_prims::dir_off::SEGS).cast()
    };
    Ok(gscan_schema_of_rs(rel, st, unsafe { segs.add(seg_idx) })?.cast_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_paths_check(
    rel: *mut HostRel,
    attno: i16,
    spec: *const c_char,
) {
    // SAFETY: validates declared jsonb paths layout inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            let cx = mcxt_create_small(ptr::null_mut(), c"sift_table paths layout")?;
            let paths = declared_paths_rs(rel, attno, spec)?;
            let r = layout_build_rs(rel, cx, paths.as_deref()).map(|_| ());
            let _ = mcxt_delete(cx);
            r
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_paths_check_rs(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: runs paths check SQL function inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let args = crate::table::f2::pg::paths_args(fcinfo)?;
            let raw_oid = args.relid;
            let col_p: *const c_char = args.column.cast();
            let spec_p: *const c_char = args.path.cast();
            let relid = crate::table::f2::pg::require_relation(raw_oid)?;
            let uid = crate::table::f2::leaf_fast::outer_user()?;
            if !crate::table::f2::pg::owner_check(relid, RELATION_RELATION_ID, uid as u32)? {
                let rk = u64::from(crate::table::f2::pg::rel_kind(relid)?);
                crate::table::f2::pg::acl_error(core::ptr::null_mut(), relid, rk as i8, 2)?;
            }
            let r = crate::table::f2::pg::open_table(relid, 8)?;
            let res = (|| -> Result<(), SiftError> {
                crate::table::f2::pg::require_table(r)?;
                let attno = crate::table::f2::pg::attnum(col_p.cast_mut().cast(), relid)?;
                let desc = crate::table::f2::leaf_fast::relation_desc(r.cast());
                let natts = crate::table::f2::leaf_fast::natts(desc)? as usize;
                let typid = if attno > 0 {
                    crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?.typid as u32
                } else {
                    INVALID_OID
                };
                let arr_ok = sift_tbl_is_f2(r)
                    && typid != INVALID_OID
                    && sift_shred_array_elem_ok(crate::table::f2::pg::element_type(typid)?);
                let col_s = cstr_str(col_p);
                if attno <= 0 || (typid != JSONBOID && !arr_ok) {
                    let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, r.cast(), ptr::null(), 0));
                    return Err(raise_pg_err(
                        TABLE_ERR_UNDEFINED_COLUMN,
                        &format!("\"{col_s}\" is not a jsonb column of \"{rname}\""),
                        None,
                        None,
                    ));
                }
                if !spec_p.is_null() && *spec_p != 0 {
                    let cx = mcxt_create_small(ptr::null_mut(), c"sift_table paths check")?;
                    let r2 = (|| -> Result<(), SiftError> {
                        let ad = crate::table::f2::pg::shred_create(
                            cx.cast(),
                            desc,
                            spec_p.cast_mut().cast(),
                            natts as i32,
                        )?;
                        for i in 1..=natts {
                            if (shred_leaf_count(&*(ad.cast()), i) > 0) != (i as i16 == attno) {
                                return Err(raise_pg_err(
                                    TABLE_ERR_INVALID_PARAM,
                                    &format!(
                                        "the paths of \"{col_s}\" must all start with that column's name"
                                    ),
                                    None,
                                    None,
                                ));
                            }
                        }
                        crate::table::f2::pg::paths_check(r, spec_p.cast_mut().cast(), attno)?;
                        Ok(())
                    })();
                    let _ = mcxt_delete(cx);
                    r2?;
                }
                crate::table::f2::pg::invalidate_relation(r)?;
                Ok(())
            })();
            let _ = crate::table::f2::pg::close_table(r, 0);
            res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_ddl_check_rs(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: runs DDL check event trigger inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let ev = crate::table::f2::leaf_fast::ddl_event(fcinfo.cast())?;
            let kind = ev.kind;
            let altered = ev.at_end != 0;
            let mut rv = ptr::null_mut();
            if altered && kind == 1 {
                let cmds = ev.commands;
                let n = tbl_q(Q_UTIL_LIST_LEN, cmds, ptr::null(), 0) as i64;
                for i in 0..n {
                    let cmd =
                        tbl_q(Q_UTIL_LIST_NTH_PTR, cmds, ptr::null(), i) as usize as *mut c_void;
                    let ck = crate::table::f2::leaf_fast::ddl_command(cmd)?;
                    match ck.kind {
                        1 => rv = ev.relation,
                        2 => {
                            let id = u64::from(crate::table::f2::pg::range_oid(ck.partition)?);
                            crate::dml::stor_direct::col_track_rechain(id)?;
                        }
                        3 => {
                            let id = u64::from(crate::table::f2::pg::range_oid(ev.relation)?);
                            crate::dml::stor_direct::col_track_rechain(id)?;
                        }
                        _ => {}
                    }
                }
            } else if altered && kind == 2 {
                rv = ev.relation;
            } else if kind == 3 {
                let rid = crate::table::f2::pg::range_oid(ev.relation)?;
                if rid != INVALID_OID {
                    let r = crate::table::f2::pg::open_relation(rid, 1)?;
                    let is_ours = sift_tbl_is_table(r);
                    let rname = if is_ours {
                        cstr_str(tbl_q_cstr(Q_REL_NAME, r.cast(), ptr::null(), 0)).to_owned()
                    } else {
                        String::new()
                    };
                    let _ = crate::table::f2::pg::close_relation(r, 0);
                    if is_ours {
                        return Err(raise_pg_err(
                            TABLE_ERR_FEATURE_NOT_SUPPORTED,
                            &format!("pg_repack cannot rewrite the sift_table \"{rname}\""),
                            Some(
                                "pg_repack copies the rows into a heap table and swaps the files, which would destroy the column segments.",
                            ),
                            Some(
                                "Use CLUSTER ... USING <index> or VACUUM FULL, which rewrite a sift_table; pg_repack --only-indexes is fine.",
                            ),
                        ));
                    }
                }
            }
            if !rv.is_null() {
                let rid = crate::table::f2::pg::range_oid(rv)?;
                if rid != INVALID_OID {
                    let inh = crate::table::f2::pg::inheritors(rid, 0)?;
                    let n = tbl_q(Q_UTIL_LIST_LEN, inh.cast(), ptr::null(), 0) as i64;
                    let mut ids = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        ids.push(tbl_q(Q_UTIL_LIST_NTH_OID, inh.cast(), ptr::null(), i) as u32);
                    }
                    list_free(inh);
                    for oid in ids {
                        let r = crate::table::f2::pg::open_relation(oid, 0)?;
                        let chk = if sift_tbl_is_table(r)
                            && crate::table::f2::tuple_ops::resolve_major(r)?
                                == u64::from(SIFT_FORMAT_MAJOR)
                        {
                            layout_check_rs(r)
                        } else {
                            Ok(())
                        };
                        let _ = crate::table::f2::pg::close_relation(r, 0);
                        chk?;
                    }
                }
            }
            Ok(())
        });
    }
}

pub(crate) fn load_row_work_unsafe_in_parallel_mode_rs(
    rel: *mut HostRel,
) -> Result<bool, SiftError> {
    Ok(crate::table::f2::tuple_ops::load_restrictions(rel.cast(), true)? != 0)
}

pub(crate) fn bulk_refusal_rs(rel: *mut HostRel) -> Result<*const c_char, SiftError> {
    if crate::table::f2::tuple_ops::has_triggers(rel.cast())? != 0 {
        return Ok(c"a trigger or a foreign key can read the table".as_ptr());
    }
    if unsafe { sift_tbl_published(rel) } {
        return Ok(c"the table is published for logical decoding".as_ptr());
    }
    if unsafe { sift_tbl_decoded(rel) } {
        return Ok(c"a logical slot of the database decodes every table".as_ptr());
    }
    Ok(
        match crate::table::f2::tuple_ops::load_restrictions(rel.cast(), false)? {
            1 => {
                c"a default, a check or a domain of the table calls a function of the user".as_ptr()
            }
            2 => c"a unique index checks the rows of the load".as_ptr(),
            3 => c"an exclusion constraint checks the rows of the load".as_ptr(),
            4 => c"an index expression or predicate calls a function of the user".as_ptr(),
            _ => ptr::null(),
        },
    )
}

fn shred_leaf_count(adapter: &SiftColShredAdapter, attno: usize) -> usize {
    unsafe { (*adapter.attr.add(attno)).n.max(0) as usize }
}
