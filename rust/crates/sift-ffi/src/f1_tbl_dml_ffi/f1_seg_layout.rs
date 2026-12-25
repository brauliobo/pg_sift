//! Pure Rust Format 1 table layout, schema cache, compression policy, preagg spec,
//! seal writer flush, and paths/DDL checks (replacing `table_f1_seg_load_pg.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLT_BYTEA, SIFT_COLT_OTHER, SIFT_COLT_TIMESTAMP,
    SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;

use crate::am_table_ffi::f1_runs::sift_crun_leaf_ok;
use crate::codec_policy::sift_cc_policy_for_columns;
use crate::f1_tbl_dml_ffi::f1_c_prims::{
    MemoryContextSwitchTo, col_off, f1_stor_b, f1_tup, f1_xact, mcxt_create_small, mcxt_delete,
    rd_at, rel_off, wr_at,
};
use crate::f1_tbl_dml_ffi::f1_core_orch::tbl_rel_impl;
use crate::f1_tbl_dml_ffi::f1_gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::f1_tbl_dml_ffi::f1_leaf::{
    CSiftTblLayout, Q_F1_DIR_FIELDS, SIFT_COL_FORMAT_VERS, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE,
    SIFT_SEG_VERS, SIFT_TBL_LOOKUP_PCT, SIFT_TBL_OPT_COMPRESSION, SIFT_TBL_OPT_DICT_LOOKUP,
    SIFT_TBL_OPT_KEY_TABLE,
};
use crate::flip2_f1::pagg_opt::{sift_cpagg_spec_calendar, sift_cpagg_spec_default};
use crate::flip4_table_f2::tbl_wal::{sift_tbl_decoded, sift_tbl_published};
use crate::flip7_core_root::col_jsonb::{sift_col_shred_leaf, sift_col_shred_nleaves};
use crate::flip7_core_root::col_types::sift_col_type_of_oid;
use crate::r3_col_ffi::shred_pg::sift_shred_array_elem_ok;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_store_new_gen;
use crate::r3_tbl2_ffi::table_am_router::sift_tbl_is_f2;
use crate::r3_tbl2_ffi::tbl_am_leaf::sift_cat_oid_rs;
use crate::r3_tbl2_ffi::tbl_leaf::{
    OP_CHECK_REQ, Q_REL_NAME, Q_REL_OID, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_OID, Q_UTIL_LIST_NTH_PTR,
    list_free, sift_tbl_is_table, syscat, syscat_ptr, tbl_call, tbl_q, tbl_q_cstr,
};
use crate::r3_tbl2_ffi::tbl_opts_leaf::{f1_opt_bool_rs, f1_opt_str_rs};
use crate::r3_tbl2_ffi::{
    INVALID_OID, R3_ERR_FEATURE_NOT_SUPPORTED, R3_ERR_INVALID_PARAM, R3_ERR_PROGRAM_LIMIT_EXCEEDED,
    R3_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_void,
};

pub(crate) use crate::f1_tbl_dml_ffi::f1_seg_maint::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs,
    group_live_rows_rs, merge_rs,
};

const SIFT_COL_FORMAT_CALENDAR: c_int = 8;
const SIFT_FORMAT_MAJOR: u64 = 1;
const RELATION_RELATION_ID: u64 = 1259;

unsafe extern "C" {
    static sift_col_format_minor: c_int;
}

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
        && ((flags & SIFT_SEG_VERS) != 0 || (format < SIFT_COL_FORMAT_VERS && reserved != 0))
}

pub(crate) fn declared_paths_rs(
    rel: *mut c_void,
    skip: i16,
    extra: *const c_char,
) -> Result<Option<std::ffi::CString>, SiftError> {
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
    let mut specs: Vec<Option<String>> = vec![None; natts];
    let reloid = sift_cat_oid_rs(c"table_paths")?;
    if reloid != INVALID_OID {
        let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0);
        let pr = syscat_ptr(36, &[], &[u64::from(reloid)], 1)?;
        let snap_raw = f1_xact(17, &[], &[], 0)?.u[0] as usize as *mut c_void;
        let snap = f1_xact(18, &[snap_raw], &[], 0)?.u[0] as usize as *mut c_void;
        let scan = f1_tup(25, &[pr, snap], &[relid], 0, 0)?.u[0] as usize as *mut c_void;
        let res = (|| -> Result<(), SiftError> {
            loop {
                let row = f1_tup(26, &[pr, scan], &[], 0, 0)?;
                if row.u[0] == 0 {
                    break;
                }
                let col_name = unsafe { cstr_str(row.p[1].cast()) };
                let path_val = unsafe { cstr_str(row.p[2].cast()) }.to_owned();
                for a in 1..=natts {
                    if a as i16 == skip {
                        continue;
                    }
                    let ai = f1_tup(13, &[desc], &[], a as i64, 0)?;
                    if ai.u[1] == 0
                        && (ai.u[2] as u32) == JSONBOID
                        && unsafe { cstr_str(ai.p[0].cast()) } == col_name
                    {
                        specs[a - 1] = Some(path_val.clone());
                    }
                }
            }
            Ok(())
        })();
        let _ = f1_tup(27, &[scan], &[], 0, 0);
        let _ = f1_xact(19, &[snap], &[], 0);
        let _ = syscat(41, &[pr], &[], 1, 0);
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
    rel: *mut c_void,
    cxt: *mut HostMemCtx,
    paths: Option<&CStr>,
) -> Result<*mut CSiftTblLayout, SiftError> {
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
    let l = pg_alloc_in(cxt, 48, true)?.cast::<c_void>();
    let leaf = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), false)?.cast::<c_int>();
    let first = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), true)?.cast::<c_int>();
    let shred = if let Some(p) = paths {
        f1_stor_b(
            50,
            &[cxt.cast(), desc, p.as_ptr().cast_mut().cast()],
            &[],
            natts as i64,
        )?
        .u[0] as usize as *mut c_void
    } else {
        ptr::null_mut()
    };
    let mut npath = 0usize;
    if !shred.is_null() {
        for a in 1..=natts {
            npath += unsafe { sift_col_shred_nleaves(shred.cast(), a as c_int).max(0) as usize };
        }
    }
    let mut defs = vec![CSiftColDefRaw::default(); natts + npath + 1];
    let mut n = 0usize;
    let mut att_names: Vec<*const c_char> = vec![ptr::null(); natts + 1];
    for a in 1..=natts {
        unsafe { *leaf.add(a) = -1 };
        let ai = f1_tup(13, &[desc], &[], a as i64, 0)?;
        att_names[a] = ai.p[0].cast();
        if ai.u[1] != 0 {
            continue;
        }
        let base_oid = ai.u[5] as u32;
        let (store, scale) = crate::f1_tbl_dml_ffi::f1_datum_io::att_store_rs(
            ai.p[1],
            base_oid,
            ai.u[4] != 0,
            ai.u[3] as i16,
        );
        let ty = unsafe { sift_col_type_of_oid(base_oid) };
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
            let k = unsafe { sift_col_shred_nleaves(shred.cast(), a as c_int).max(0) as usize };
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
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
        let extra_msg = if npath > 0 {
            " and its declared paths hold the rest"
        } else {
            ""
        };
        return Err(raise_pg_err(
            R3_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("a sift_table holds at most {} columns", lim - 1),
            Some(&format!(
                "Table \"{rname}\" has {}{extra_msg}.",
                n - 1 - npath
            )),
            None,
        ));
    }
    let schema = f1_stor_b(0, &[cxt.cast(), defs.as_mut_ptr().cast()], &[], n as i64)?.u[0] as usize
        as *mut c_void;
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
    rel: *mut c_void,
    l: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let st = tbl_rel_impl(rel)?;
    let schema: *const c_void = unsafe { rd_at(l, 0) };
    let exc: c_int = unsafe { rd_at(l, 24) };
    let ncols: usize = unsafe { rd_at::<c_int>(schema, col_off::SCHEMA_NCOLS).max(0) as usize };
    let cols_p: *const u8 = unsafe { rd_at(schema, col_off::SCHEMA_COLS) };
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let pol = pg_alloc_in(ptr::null_mut(), ncols.max(1) * 8, false)?;
    let mut names: Vec<*const c_char> = Vec::with_capacity(ncols.max(1));
    for i in 0..ncols {
        let def = unsafe { cols_p.add(i * col_off::DEF_SIZE) };
        let path_p: *const c_char = unsafe { rd_at(def.cast(), col_off::DEF_PATH) };
        let attno: i16 = unsafe { rd_at(def.cast(), col_off::DEF_ATTNO) };
        let nm = if i as c_int == exc {
            c"exceptions".as_ptr()
        } else if !path_p.is_null() && unsafe { *path_p != 0 } {
            path_p
        } else {
            f1_tup(13, &[desc], &[], i64::from(attno), 0)?.p[0].cast()
        };
        names.push(nm);
    }
    let opts: *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs =
        unsafe { rd_at(st, rel_off::OPTS) };
    let spec = f1_opt_str_rs(opts, SIFT_TBL_OPT_COMPRESSION);
    let err = unsafe {
        sift_cc_policy_for_columns(
            spec,
            names.as_ptr(),
            ncols as c_int,
            pol.cast(),
            ptr::null_mut(),
        )
    };
    if !err.is_null() {
        let sp_s = unsafe { cstr_str(spec) };
        let err_s = unsafe { cstr_str(err) };
        return Err(raise_pg_err(
            R3_ERR_INVALID_PARAM,
            &format!("invalid compression option \"{sp_s}\": {err_s}"),
            None,
            None,
        ));
    }
    Ok(pol)
}

pub(crate) fn pagg_spec_rs(
    rel: *mut c_void,
    schema: *const c_void,
    spec: *mut c_void,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let opts: *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs =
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
        if sift_col_format_minor >= SIFT_COL_FORMAT_CALENDAR && !kinds {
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
        let attno: i16 = unsafe { rd_at(d.cast(), col_off::DEF_ATTNO) };
        let path_p: *const c_char = unsafe { rd_at(d.cast(), col_off::DEF_PATH) };
        if attno <= 0 || (!path_p.is_null() && unsafe { *path_p != 0 }) {
            continue;
        }
        let is_key = f1_stor_b(
            52,
            &[rel, schema.cast_mut(), d.cast_mut().cast()],
            &[],
            i64::from(attno),
        )?
        .u[0]
            != 0;
        let ty: u8 = unsafe { rd_at(d.cast(), 10) };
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

/// C-ABI `SealWriter` mirror matching `src/table/f1/seg_int.h`.
#[repr(C)]
pub(crate) struct CSealWriter {
    pub rel: *mut c_void,
    pub l: *const c_void,
    pub policy: *const c_void,
    pub cxt: *mut c_void,
    pub batch: *mut c_void,
    pub wt: *mut c_void,
    pub w: *mut c_void,
    pub expect: u64,
    pub format: c_int,
    pub _pad: u32,
    pub budget: usize,
}

pub(crate) fn seal_flush_rs(sw: &mut CSealWriter) -> Result<(), SiftError> {
    let old = unsafe { MemoryContextSwitchTo(sw.cxt) };
    let res = (|| -> Result<(), SiftError> {
        let nrows: u32 = unsafe { rd_at(sw.batch, col_off::BATCH_NROWS) };
        if nrows > 0 {
            if sw.w.is_null() {
                let schema: *const c_void = unsafe { rd_at(sw.l, 0) };
                let wt = f1_stor_b(7, &[sw.rel], &[], 1)?.u[0] as usize as *mut c_void;
                let _ = f1_stor_b(8, &[wt], &[sw.expect], 0)?;
                let gen_id = unsafe { sift_store_new_gen(sw.rel) };
                let w = f1_stor_b(
                    3,
                    &[wt, schema.cast_mut(), sw.policy.cast_mut(), sw.cxt],
                    &[gen_id, sw.budget as u64],
                    i64::from(sw.format),
                )?
                .u[0] as usize as *mut c_void;
                let mut sp = vec![0u8; 3512];
                pagg_spec_rs(sw.rel, schema, sp.as_mut_ptr().cast())?;
                let _ = f1_stor_b(6, &[w, sp.as_mut_ptr().cast()], &[], 0)?;
                sw.wt = wt;
                sw.w = w;
            }
            let _ = f1_stor_b(4, &[sw.w, sw.batch], &[], 0)?;
        }
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    res
}

pub(crate) fn layout_of_rs(
    rel: *mut c_void,
    st: *mut c_void,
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
    rel: *mut c_void,
    st: *mut c_void,
    from: *mut c_void,
) -> Result<(), SiftError> {
    let cur: *const c_void = unsafe { rd_at(st, rel_off::LAYOUT) };
    if cur.is_null() {
        let st_cxt: *mut HostMemCtx = unsafe { rd_at(st, rel_off::CXT) };
        let paths = declared_paths_rs(from, 0, ptr::null())?;
        let l = layout_build_rs(rel, st_cxt, paths.as_deref())?;
        unsafe { wr_at(st, rel_off::LAYOUT, l) };
    }
    Ok(())
}

pub(crate) fn layout_ready_rs(rel: *mut c_void, st: *mut c_void) -> Result<(), SiftError> {
    let _ = layout_of_rs(rel, st)?;
    Ok(())
}

pub(crate) fn layout_check_rs(rel: *mut c_void) -> Result<(), SiftError> {
    let cx = mcxt_create_small(ptr::null_mut(), c"sift_table layout check")?;
    let paths = declared_paths_rs(rel, 0, ptr::null())?;
    let r = layout_build_rs(rel, cx.cast(), paths.as_deref()).map(|_| ());
    let _ = mcxt_delete(cx);
    r
}

pub(crate) fn schema_of_rs(
    rel: *mut c_void,
    st: *mut c_void,
    dir: *const c_void,
    seg_idx: usize,
) -> Result<*mut c_void, SiftError> {
    let segs: *const crate::r3_f1_ct_ffi::CSiftSegEntry = unsafe {
        crate::f1_tbl_dml_ffi::f1_c_prims::ptr_at(
            dir.cast_mut(),
            crate::f1_tbl_dml_ffi::f1_c_prims::dir_off::SEGS,
        )
        .cast()
    };
    Ok(gscan_schema_of_rs(rel, st, unsafe { segs.add(seg_idx) })?.cast_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_paths_check(
    rel: *mut c_void,
    attno: i16,
    spec: *const c_char,
) {
    // SAFETY: validates declared jsonb paths layout inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            let cx = mcxt_create_small(ptr::null_mut(), c"sift_table paths layout")?;
            let paths = declared_paths_rs(rel, attno, spec)?;
            let r = layout_build_rs(rel, cx.cast(), paths.as_deref()).map(|_| ());
            let _ = mcxt_delete(cx);
            r
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_paths_check_rs(fcinfo: *mut c_void) {
    // SAFETY: runs paths check SQL function inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let args = f1_tup(28, &[fcinfo], &[], 0, 0)?;
            let raw_oid = args.u[0] as u32;
            let col_p: *const c_char = args.p[0].cast();
            let spec_p: *const c_char = args.p[1].cast();
            let relid = syscat(18, &[], &[u64::from(raw_oid)], 0, 0)? as u32;
            let uid = f1_tup(23, &[], &[], 0, 0)?.u[0];
            if syscat(
                15,
                &[],
                &[u64::from(relid), RELATION_RELATION_ID, uid],
                0,
                0,
            )? == 0
            {
                let rk = syscat(1, &[], &[u64::from(relid)], 0, 0)?;
                let _ = tbl_call(OP_CHECK_REQ, &[], &[u64::from(relid), rk], &[4, 2])?;
            }
            let r = syscat_ptr(36, &[], &[u64::from(relid)], 8)?;
            let res = (|| -> Result<(), SiftError> {
                let _ = tbl_call(OP_CHECK_REQ, &[r], &[], &[2])?;
                let attno =
                    syscat(16, &[col_p.cast_mut().cast()], &[u64::from(relid)], 0, 0)? as i16;
                let desc = f1_tup(19, &[r], &[], 0, 0)?.u[0] as usize as *mut c_void;
                let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
                let typid = if attno > 0 {
                    f1_tup(13, &[desc], &[], i64::from(attno), 0)?.u[2] as u32
                } else {
                    INVALID_OID
                };
                let arr_ok = sift_tbl_is_f2(r)
                    && typid != INVALID_OID
                    && sift_shred_array_elem_ok(
                        f1_tup(22, &[], &[u64::from(typid)], 0, 0)?.u[0] as u32,
                    );
                let col_s = cstr_str(col_p);
                if attno <= 0 || (typid != JSONBOID && !arr_ok) {
                    let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, r, ptr::null(), 0));
                    return Err(raise_pg_err(
                        R3_ERR_UNDEFINED_COLUMN,
                        &format!("\"{col_s}\" is not a jsonb column of \"{rname}\""),
                        None,
                        None,
                    ));
                }
                if !spec_p.is_null() && *spec_p != 0 {
                    let cx = mcxt_create_small(ptr::null_mut(), c"sift_table paths check")?;
                    let r2 = (|| -> Result<(), SiftError> {
                        let ad = f1_stor_b(
                            50,
                            &[cx, desc, spec_p.cast_mut().cast()],
                            &[],
                            natts as i64,
                        )?
                        .u[0] as usize as *mut c_void;
                        for i in 1..=natts {
                            if (sift_col_shred_nleaves(ad.cast(), i as c_int) > 0)
                                != (i as i16 == attno)
                            {
                                return Err(raise_pg_err(
                                    R3_ERR_INVALID_PARAM,
                                    &format!(
                                        "the paths of \"{col_s}\" must all start with that column's name"
                                    ),
                                    None,
                                    None,
                                ));
                            }
                        }
                        let _ =
                            f1_tup(31, &[r, spec_p.cast_mut().cast()], &[], i64::from(attno), 0)?;
                        Ok(())
                    })();
                    let _ = mcxt_delete(cx);
                    r2?;
                }
                let _ = f1_tup(24, &[r], &[], 0, 0)?;
                Ok(())
            })();
            let _ = syscat(41, &[r], &[], 0, 0);
            res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_table_ddl_check_rs(fcinfo: *mut c_void) {
    // SAFETY: runs DDL check event trigger inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let ev = f1_tup(29, &[fcinfo], &[], 0, 0)?;
            let kind = ev.u[0];
            let altered = ev.u[1] != 0;
            let mut rv = ptr::null_mut();
            if altered && kind == 1 {
                let cmds = ev.p[2];
                let n = tbl_q(Q_UTIL_LIST_LEN, cmds, ptr::null(), 0) as i64;
                for i in 0..n {
                    let cmd =
                        tbl_q(Q_UTIL_LIST_NTH_PTR, cmds, ptr::null(), i) as usize as *mut c_void;
                    let ck = f1_tup(30, &[cmd], &[], 0, 0)?;
                    match ck.u[0] {
                        1 => rv = ev.p[1],
                        2 => {
                            let id = syscat(29, &[ck.p[0]], &[], 0, 0)?;
                            let _ = f1_stor_b(51, &[], &[id], 0)?;
                        }
                        3 => {
                            let id = syscat(29, &[ev.p[1]], &[], 0, 0)?;
                            let _ = f1_stor_b(51, &[], &[id], 0)?;
                        }
                        _ => {}
                    }
                }
            } else if altered && kind == 2 {
                rv = ev.p[1];
            } else if kind == 3 {
                let rid = syscat(29, &[ev.p[1]], &[], 0, 0)? as u32;
                if rid != INVALID_OID {
                    let r = syscat_ptr(35, &[], &[u64::from(rid)], 1)?;
                    let is_ours = sift_tbl_is_table(r);
                    let rname = if is_ours {
                        cstr_str(tbl_q_cstr(Q_REL_NAME, r, ptr::null(), 0)).to_owned()
                    } else {
                        String::new()
                    };
                    let _ = syscat(40, &[r], &[], 0, 0);
                    if is_ours {
                        return Err(raise_pg_err(
                            R3_ERR_FEATURE_NOT_SUPPORTED,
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
                let rid = syscat(29, &[rv], &[], 0, 0)? as u32;
                if rid != INVALID_OID {
                    let inh = syscat_ptr(24, &[], &[u64::from(rid)], 0)?;
                    let n = tbl_q(Q_UTIL_LIST_LEN, inh, ptr::null(), 0) as i64;
                    let mut ids = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        ids.push(tbl_q(Q_UTIL_LIST_NTH_OID, inh, ptr::null(), i) as u32);
                    }
                    list_free(inh);
                    for oid in ids {
                        let r = syscat_ptr(35, &[], &[u64::from(oid)], 0)?;
                        let chk = if sift_tbl_is_table(r)
                            && syscat(19, &[r], &[], 0, 0)? == SIFT_FORMAT_MAJOR
                        {
                            layout_check_rs(r)
                        } else {
                            Ok(())
                        };
                        let _ = syscat(40, &[r], &[], 0, 0);
                        chk?;
                    }
                }
            }
            Ok(())
        });
    }
}

pub(crate) fn load_row_work_unsafe_in_parallel_mode_rs(
    rel: *mut c_void,
) -> Result<bool, SiftError> {
    Ok(f1_tup(55, &[rel], &[], 0, 0)?.u[0] != 0)
}

pub(crate) fn bulk_refusal_rs(rel: *mut c_void) -> Result<*const c_char, SiftError> {
    if f1_tup(55, &[rel], &[], 1, 0)?.u[0] != 0 {
        return Ok(c"a trigger or a foreign key can read the table".as_ptr());
    }
    if unsafe { sift_tbl_published(rel) } {
        return Ok(c"the table is published for logical decoding".as_ptr());
    }
    if unsafe { sift_tbl_decoded(rel) } {
        return Ok(c"a logical slot of the database decodes every table".as_ptr());
    }
    Ok(match f1_tup(55, &[rel], &[], 2, 0)?.u[0] {
        1 => c"a default, a check or a domain of the table calls a function of the user".as_ptr(),
        2 => c"a unique index checks the rows of the load".as_ptr(),
        3 => c"an exclusion constraint checks the rows of the load".as_ptr(),
        4 => c"an index expression or predicate calls a function of the user".as_ptr(),
        _ => ptr::null(),
    })
}

#[allow(dead_code)]
fn _keep_layout_refs() {
    let _ = Q_F1_DIR_FIELDS;
}
