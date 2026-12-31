use crate::abi::F1SchemaView;
use crate::abi::bm::SIFT_COL_FORMAT_CALENDAR;
use crate::abi::consts::{RELATION_RELATION_ID, SIFT_FORMAT_MAJOR};
use crate::abi::src::SiftDirSnapshotC;
use crate::codec_policy::sift_cc_policy_for_columns;
use crate::col::shred::pg::sift_shred_array_elem_ok;
use crate::dml::c_prims::{mcxt_create_small_here, mcxt_delete};
use crate::dml::common::sift_col_format_minor;
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::gscan_exec::schema_of_rs as gscan_schema_of_rs;
use crate::dml::leaf::{
    CSiftTblLayout, SIFT_COL_FORMAT_VERS, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_VERS, SIFT_TBL_LOOKUP_PCT,
    SIFT_TBL_OPT_COMPRESSION, SIFT_TBL_OPT_DICT_LOOKUP, SIFT_TBL_OPT_KEY_TABLE,
};
pub(crate) use crate::dml::seg_maint::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs, group_live_rows_rs, merge_rs,
};
use crate::host::{sift_col_shred_leaf, sift_col_type_of_oid};
use crate::pagg::opt::{sift_cpagg_spec_calendar, sift_cpagg_spec_default};
use crate::pagg::types::SiftCPaggSpecC;
use crate::store::types::CSiftSegEntry;
use crate::table::am::leaf::sift_cat_oid_rs;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_str_rs};
use crate::table::am::router::sift_tbl_is_f2;
use crate::table::am::wal::{sift_tbl_decoded, sift_tbl_published};
use crate::table::col::api::{SiftColDef, SiftColSchema, def_needs_wide};
use crate::table::col::runs::sift_crun_leaf_ok;
use crate::table::common::{
    INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_INVALID_PARAM, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
    TABLE_ERR_UNDEFINED_COLUMN, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, list_free, sift_tbl_is_table, tbl_q, tbl_q_cstr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLT_BYTEA, SIFT_COLT_OTHER, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_col::host::types::SiftColShredAdapter;
pub(crate) fn tbl_col_format_rs(vers: bool) -> c_int {
    // SAFETY: `sift_col_format_minor` is a plain `c_int` global.
    let minor = unsafe { sift_col_format_minor };
    if vers { minor.max(i32::from(SIFT_COL_FORMAT_VERS)) } else { minor }
}
#[inline]
pub(crate) fn seg_is_unfrozen(kind: u32, flags: u32, format: u32, reserved: u32) -> bool {
    kind == u32::from(SIFT_SEG_IMMUTABLE)
        && ((flags & SIFT_SEG_VERS as u32) != 0 || (format < SIFT_COL_FORMAT_VERS as u32 && reserved != 0))
}
pub(crate) fn declared_paths_rs(
    rel: *mut HostRel,
    skip: i16,
    extra: Option<&str>,
) -> Result<Option<std::ffi::CString>, SiftError> {
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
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
                // SAFETY: `paths_next` returns valid C strings for `name` and `path`.
                let (col_name, path_val) = unsafe { (cstr_str(row.name.cast()), cstr_str(row.path.cast()).to_owned()) };
                for a in 1..=natts {
                    if a as i16 == skip {
                        continue;
                    }
                    let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, desc.cast())?;
                    // SAFETY: `ai.name` is a live attribute name C string.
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
    if let Some(es) = extra {
        if !es.is_empty() && skip >= 1 && (skip as usize) <= natts {
            specs[(skip - 1) as usize] = Some(es.to_owned());
        }
    }
    let joined: Vec<&str> = specs.iter().filter_map(|s| s.as_deref()).filter(|s| !s.is_empty()).collect();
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
    let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
    let l = pg_alloc_in(cxt, size_of::<CSiftTblLayout>(), true)?.cast::<CSiftTblLayout>();
    let leaf = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), false)?.cast::<c_int>();
    let first = pg_alloc_in(cxt, (natts + 1) * size_of::<c_int>(), true)?.cast::<c_int>();
    // SAFETY: `leaf` and `first` were just allocated for `natts + 1` `c_int` entries.
    let (leaf_sl, first_sl) = unsafe { (opt_slice_mut(leaf, natts + 1), opt_slice_mut(first, natts + 1)) };
    let shred = if let Some(p) = paths {
        crate::table::f2::pg::shred_create(cxt.cast(), desc.cast(), p.as_ptr().cast_mut(), natts as i32)?
    } else {
        ptr::null_mut()
    };
    let mut npath = 0usize;
    if !shred.is_null() {
        // SAFETY: `shred` is a live `SiftColShredAdapter` with `natts + 1` attr slots.
        let adapter = unsafe { &*shred.cast::<SiftColShredAdapter>() };
        for a in 1..=natts {
            npath += shred_leaf_count(adapter, a);
        }
    }
    let mut defs = vec![SiftColDef { parent: -1, path: c"".as_ptr(), ..SiftColDef::default() }; natts + npath + 1];
    let mut n = 0usize;
    let mut att_names: Vec<*const c_char> = vec![ptr::null(); natts + 1];
    for a in 1..=natts {
        leaf_sl[a] = -1;
        let ai = crate::table::f2::leaf_fast::tuple_attr(a as i64, desc.cast())?;
        att_names[a] = ai.name.cast();
        if ai.dropped != 0 {
            continue;
        }
        let base_oid = crate::table::f2::pg::base_type(ai.typid as u32)?;
        let (store, scale) = crate::dml::datum_io::att_store_rs(ai.attr, base_oid, ai.byval != 0, ai.length as i16);
        let ty = sift_col_type_of_oid(base_oid);
        leaf_sl[a] = n as i32;
        defs[n] = SiftColDef {
            id: n as i16,
            parent: -1,
            kind: SIFT_COLK_SCALAR,
            store,
            attno: a as i16,
            col_type: ty,
            path: c"".as_ptr(),
            scale,
            name: att_names[a],
            ..SiftColDef::default()
        };
        if def_needs_wide(&defs[n]) {
            defs[n].col_type = SIFT_COLT_OTHER;
        }
        n += 1;
    }
    if !shred.is_null() {
        // SAFETY: `shred` is a live `SiftColShredAdapter`.
        let adapter = unsafe { &*shred.cast::<SiftColShredAdapter>() };
        for a in 1..=natts {
            let k = shred_leaf_count(adapter, a);
            first_sl[a] = n as i32;
            for i in 0..k {
                let d = &mut defs[n + i];
                // SAFETY: `shred` is live and `d` is writable `SiftColDef`.
                unsafe { sift_col_shred_leaf(shred.cast(), a as i32, i as i32, ptr::from_mut(d).cast()) };
                d.id = (n + i) as i16;
                d.attno = a as i16;
                d.name = att_names[a];
                d.parent = if d.parent < 0 { -1 } else { (n as i16) + d.parent };
            }
            n += k;
        }
    }
    let exc = n as i32;
    defs[n] = SiftColDef {
        id: n as i16,
        parent: -1,
        kind: SIFT_COLK_SCALAR,
        store: SIFT_COLS_VAR,
        attno: 0,
        col_type: SIFT_COLT_BYTEA,
        path: c"exceptions".as_ptr(),
        ..SiftColDef::default()
    };
    n += 1;
    // SAFETY: C string literal.
    let lim = unsafe { crate::c::sift_host_limit_get(c"col_leaves".as_ptr(), SIFT_COL_MAX_COLS as i64) } as usize;
    if n > lim {
        // SAFETY: `rel` is open.
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
        let extra_msg = if npath > 0 { " and its declared paths hold the rest" } else { "" };
        return Err(raise_pg_err(
            TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
            &format!("a sift_table holds at most {} columns", lim - 1),
            Some(&format!("Table \"{rname}\" has {}{extra_msg}.", n - 1 - npath)),
            None,
        ));
    }
    let schema = crate::table::f2::pg::schema_create(cxt.cast(), defs.as_mut_ptr().cast(), n as i32)?;
    // SAFETY: `l` was just palloc'd for `CSiftTblLayout`.
    unsafe {
        *l = CSiftTblLayout {
            schema: schema.cast(),
            natts: natts as i32,
            _pad0: 0,
            leaf,
            exc,
            _pad1: 0,
            shred: shred.cast(),
            first,
        };
    }
    Ok(l)
}
pub(crate) fn layout_policy_rs(rel: *mut HostRel, l: *const c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: `rel` is open and `l` is a live `CSiftTblLayout` with its `SiftColSchema`.
    let (st, layout, sv) = unsafe {
        let layout = &*l.cast::<CSiftTblLayout>();
        (tbl_rel(&*rel)?, layout, F1SchemaView::from_ref(&*layout.schema.cast::<SiftColSchema>()))
    };
    let cols = sv.cols();
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let pol = pg_alloc_in(ptr::null_mut(), cols.len().max(1) * 8, false)?;
    let mut names: Vec<*const c_char> = Vec::with_capacity(cols.len().max(1));
    for (i, def) in cols.iter().enumerate() {
        // SAFETY: `def.path` is null or a live C string from `SiftColSchema`.
        let has_path = !def.path.is_null() && unsafe { *def.path != 0 };
        let nm = if i as i32 == layout.exc {
            c"exceptions".as_ptr()
        } else if has_path {
            def.path
        } else {
            crate::table::f2::leaf_fast::tuple_attr(i64::from(def.attno), desc.cast())?.name.cast()
        };
        names.push(nm);
    }
    let spec = f1_opt_str_rs(st.opts.get(), SIFT_TBL_OPT_COMPRESSION);
    // SAFETY: `spec`, `names`, and `pol` are valid for `cols.len()` entries.
    let err =
        unsafe { sift_cc_policy_for_columns(spec, names.as_ptr(), cols.len() as i32, pol.cast(), ptr::null_mut()) };
    if !err.is_null() {
        // SAFETY: `spec` and `err` are C strings.
        let (sp_s, err_s) = unsafe { (cstr_str(spec), cstr_str(err)) };
        return Err(raise_pg_err(
            TABLE_ERR_INVALID_PARAM,
            &format!("invalid compression option \"{sp_s}\": {err_s}"),
            None,
            None,
        ));
    }
    Ok(pol.cast())
}
pub(crate) fn pagg_spec(rel: &HostRel, schema: &SiftColSchema, spec: &mut SiftCPaggSpecC) -> Result<(), SiftError> {
    let st = tbl_rel(rel)?;
    let rel_ptr = ptr::from_ref(rel).cast_mut();
    let opts = st.opts.get();
    // SAFETY: `schema` and `spec` are live references.
    let sv = unsafe {
        sift_cpagg_spec_default(schema, spec);
        F1SchemaView::from_ref(schema)
    };
    let cols = sv.cols();
    let lookup_on = f1_opt_bool_rs(opts, SIFT_TBL_OPT_DICT_LOOKUP);
    spec.table = true;
    spec.minmax = true;
    for slot in &mut spec.lookup[..cols.len()] {
        *slot = lookup_on;
    }
    spec.lookup_pct = SIFT_TBL_LOOKUP_PCT as u8;
    // SAFETY: `sift_col_format_minor` is a plain `c_int` global; `schema` and `spec` are live.
    if unsafe { sift_col_format_minor } >= SIFT_COL_FORMAT_CALENDAR as i32 && !schema.kinds {
        unsafe { sift_cpagg_spec_calendar(schema, spec) };
    }
    for d in &mut spec.dim[..spec.ndims.max(0) as usize] {
        d.no_minmax = d.cal;
    }
    if schema.kinds {
        return Ok(());
    }
    spec.keyauto = true;
    spec.key_table = f1_opt_bool_rs(opts, SIFT_TBL_OPT_KEY_TABLE);
    for (c, def) in cols.iter().enumerate() {
        // SAFETY: `def.path` is null or a live C string from `schema`.
        if def.attno <= 0 || (!def.path.is_null() && unsafe { *def.path != 0 }) {
            continue;
        }
        let is_key = crate::dml::stor_direct::col_key_attr(
            rel_ptr,
            def.attno,
            ptr::from_ref(schema).cast(),
            ptr::from_ref(def).cast(),
        )?;
        let is_run = (def.col_type == SIFT_COLT_TIMESTAMP || def.col_type == SIFT_COLT_TIMESTAMPTZ)
            // SAFETY: `schema` and `def` are live.
            && unsafe { sift_crun_leaf_ok(schema, def) };
        spec.set[c] = is_key;
        spec.pres[c] = is_key;
        spec.run[c] = is_run;
    }
    Ok(())
}
pub(crate) fn layout_of_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<*const CSiftTblLayout, SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st = unsafe { F1TblRel::from_host(st) };
    let cur = st.layout.get();
    if !cur.is_null() {
        return Ok(cur);
    }
    let paths = declared_paths_rs(rel, 0, None)?;
    let l = layout_build_rs(rel, st.cxt.get(), paths.as_deref())?;
    st.layout.set(l);
    Ok(l)
}
pub(crate) fn layout_adopt_rs(rel: *mut HostRel, st: *mut c_void, from: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: caller passes the live state of `rel`.
    let st = unsafe { F1TblRel::from_host(st.cast()) };
    if st.layout.get().is_null() {
        let paths = declared_paths_rs(from.cast(), 0, None)?;
        let l = layout_build_rs(rel, st.cxt.get(), paths.as_deref())?;
        st.layout.set(l);
    }
    Ok(())
}
pub(crate) fn layout_ready_rs(rel: *mut HostRel, st: *mut HostTableState) -> Result<(), SiftError> {
    let _ = layout_of_rs(rel, st)?;
    Ok(())
}
pub(crate) fn layout_check_rs(rel: *mut HostRel) -> Result<(), SiftError> {
    let cx = mcxt_create_small_here(c"sift_table layout check")?;
    let paths = declared_paths_rs(rel, 0, None)?;
    let r = layout_build_rs(rel, cx, paths.as_deref()).map(|_| ());
    let _ = mcxt_delete(cx);
    r
}
pub(crate) fn schema_of_rs(
    rel: *mut HostRel,
    st: *mut HostTableState,
    dir: *const c_void,
    seg_idx: usize,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `dir` is a live `SiftDirSnapshotC` followed by `nsegs` `CSiftSegEntry` items (`seg_idx < nsegs`).
    let entry = unsafe {
        let d = dir.cast::<SiftDirSnapshotC>();
        let segs: *const CSiftSegEntry = d.add(1).cast();
        &opt_slice(segs, (*d).nsegs.max(0) as usize)[seg_idx]
    };
    Ok(gscan_schema_of_rs(rel, st, entry)?.cast_mut())
}
pub unsafe extern "C" fn sift_tbl_f1_paths_check(rel: *mut HostRel, attno: i16, spec: *const c_char) {
    // SAFETY: caller passes an open relation and either null or a valid C string in `spec`.
    unsafe {
        tbl_pg_void(rel, || {
            let cx = mcxt_create_small_here(c"sift_table paths layout")?;
            let extra = (!spec.is_null()).then(|| cstr_str(spec));
            let paths = declared_paths_rs(rel, attno, extra)?;
            let r = layout_build_rs(rel, cx, paths.as_deref()).map(|_| ());
            let _ = mcxt_delete(cx);
            r
        });
    }
}
pub unsafe extern "C" fn sift_table_paths_check_rs(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: PostgreSQL SQL function entry point.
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
                crate::table::f2::pg::acl_error(ptr::null_mut(), relid, rk as i8, 2)?;
            }
            let r = crate::table::f2::pg::open_table(relid, 8)?;
            let res = (|| -> Result<(), SiftError> {
                crate::table::f2::pg::require_table(r)?;
                let attno = crate::table::f2::pg::attnum(col_p.cast(), relid)?;
                let desc = crate::table::f2::leaf_fast::relation_desc(r.cast());
                let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
                let typid = if attno > 0 {
                    crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc.cast())?.typid as u32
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
                    let cx = mcxt_create_small_here(c"sift_table paths check")?;
                    let r2 = (|| -> Result<(), SiftError> {
                        let ad = crate::table::f2::pg::shred_create(
                            cx.cast(),
                            desc.cast(),
                            spec_p.cast_mut(),
                            natts as i32,
                        )?;
                        let adapter = &*ad.cast::<SiftColShredAdapter>();
                        for i in 1..=natts {
                            if (shred_leaf_count(adapter, i) > 0) != (i as i16 == attno) {
                                return Err(raise_pg_err(
                                    TABLE_ERR_INVALID_PARAM,
                                    &format!("the paths of \"{col_s}\" must all start with that column's name"),
                                    None,
                                    None,
                                ));
                            }
                        }
                        crate::table::f2::pg::paths_check(r, spec_p.cast_mut(), attno)?;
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
pub unsafe extern "C" fn sift_table_ddl_check_rs(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: PostgreSQL event-trigger SQL entry point.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let ev = crate::table::f2::leaf_fast::ddl_event(fcinfo.cast())?;
            let (kind, altered) = (ev.kind, ev.at_end != 0);
            let mut rv = ptr::null_mut();
            if altered && kind == 1 {
                for cmd in sift_pg_base::pg::ast::list_iter_ptr(ev.commands.cast()) {
                    let ck = crate::table::f2::leaf_fast::ddl_command(cmd)?;
                    match ck.kind {
                        1 => rv = ev.relation,
                        2 => {
                            let id = u64::from(crate::table::f2::pg::range_oid(ck.partition.cast())?);
                            crate::dml::stor_direct::col_track_rechain(id)?;
                        }
                        3 => {
                            let id = u64::from(crate::table::f2::pg::range_oid(ev.relation.cast())?);
                            crate::dml::stor_direct::col_track_rechain(id)?;
                        }
                        _ => {}
                    }
                }
            } else if altered && kind == 2 {
                rv = ev.relation;
            } else if kind == 3 {
                let rid = crate::table::f2::pg::range_oid(ev.relation.cast())?;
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
                let rid = crate::table::f2::pg::range_oid(rv.cast())?;
                if rid != INVALID_OID {
                    let inh = crate::table::f2::pg::inheritors(rid, 0)?;
                    let ids: Vec<_> = sift_pg_base::pg::ast::list_iter_oid(inh.cast()).collect();
                    list_free(inh);
                    for oid in ids {
                        let r = crate::table::f2::pg::open_relation(oid, 0)?;
                        let chk = if sift_tbl_is_table(r)
                            && crate::table::f2::tuple::resolve_major(r)? == u64::from(SIFT_FORMAT_MAJOR)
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
pub(crate) fn load_row_work_unsafe_in_parallel_mode_rs(rel: *mut HostRel) -> Result<bool, SiftError> {
    Ok(crate::table::f2::tuple::load_restrictions(rel.cast(), true)? != 0)
}
pub(crate) fn bulk_refusal_rs(rel: *mut HostRel) -> Result<*const c_char, SiftError> {
    if crate::table::f2::tuple::has_triggers(rel.cast())? != 0 {
        return Ok(c"a trigger or a foreign key can read the table".as_ptr());
    }
    // SAFETY: `rel` is open.
    if unsafe { sift_tbl_published(rel) } {
        return Ok(c"the table is published for logical decoding".as_ptr());
    }
    // SAFETY: `rel` is open.
    if unsafe { sift_tbl_decoded(rel) } {
        return Ok(c"a logical slot of the database decodes every table".as_ptr());
    }
    Ok(match crate::table::f2::tuple::load_restrictions(rel.cast(), false)? {
        1 => c"a default, a check or a domain of the table calls a function of the user".as_ptr(),
        2 => c"a unique index checks the rows of the load".as_ptr(),
        3 => c"an exclusion constraint checks the rows of the load".as_ptr(),
        4 => c"an index expression or predicate calls a function of the user".as_ptr(),
        _ => ptr::null(),
    })
}
fn shred_leaf_count(adapter: &SiftColShredAdapter, attno: usize) -> usize {
    // SAFETY: `adapter.attr` has `natts + 1` initialized attribute slots.
    unsafe { (*adapter.attr.add(attno)).n.max(0) as usize }
}
