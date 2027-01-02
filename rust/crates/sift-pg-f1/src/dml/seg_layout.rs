use crate::abi::F1SchemaView;
use crate::abi::bm::SIFT_COL_FORMAT_CALENDAR;
use crate::abi::consts::{RELATION_RELATION_ID, SIFT_FORMAT_MAJOR};
use crate::codec_policy::sift_cc_policy_for_columns;
use crate::col::shred::pg::sift_shred_array_elem_ok;
use crate::dml::c_prims::{mcxt_create_small_here, mcxt_delete, small_mcxt};
use crate::dml::common::sift_col_format_minor;
use crate::dml::core_orch::{F1TblRel, tbl_rel};
use crate::dml::leaf::{
    SIFT_COL_FORMAT_VERS, SIFT_COL_MAX_COLS, SIFT_SEG_IMMUTABLE, SIFT_SEG_VERS, SIFT_TBL_LOOKUP_PCT,
    SIFT_TBL_OPT_COMPRESSION, SIFT_TBL_OPT_DICT_LOOKUP, SIFT_TBL_OPT_KEY_TABLE,
};
pub(crate) use crate::dml::seg_maint::{
    aborted_runs_rs, drop_dead_groups_rs, freeze_groups_rs, group_bulkdelete_rs, group_live_rows_rs, merge_rs,
};
use crate::host::{sift_col_shred_leaf, sift_col_type_of_oid};
use crate::pagg::opt::{sift_cpagg_spec_calendar, sift_cpagg_spec_default};
use crate::pagg::types::SiftCPaggSpecC;
use crate::table::am::leaf::sift_cat_oid_rs;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_str_rs};
use crate::table::am::router::sift_tbl_is_f2;
use crate::table::am::wal::{sift_tbl_decoded, sift_tbl_published};
use crate::table::col::api::{SiftColDef, def_needs_wide};
use crate::table::col::dict_ser::SiftCcPolicyC;
use crate::table::col::runs::sift_crun_leaf_ok;
use crate::table::common::{
    INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_INVALID_PARAM, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
    TABLE_ERR_UNDEFINED_COLUMN, cstr_str, raise_pg_err,
};
use crate::table::f2::leaf::{list_free, sift_tbl_is_table};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_VAR, SIFT_COLT_BYTEA, SIFT_COLT_OTHER, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::pg::JSONBOID;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::host::types::{ShredAttr, SiftColSchema, SiftColShredAdapter};
pub(crate) fn tbl_col_format_rs(vers: bool) -> c_int {
    let minor = sift_col_format_minor;
    if vers { minor.max(i32::from(SIFT_COL_FORMAT_VERS)) } else { minor }
}
#[inline]
pub(crate) fn seg_is_unfrozen(kind: u32, flags: u32, format: u32, reserved: u32) -> bool {
    kind == u32::from(SIFT_SEG_IMMUTABLE)
        && ((flags & SIFT_SEG_VERS as u32) != 0 || (format < SIFT_COL_FORMAT_VERS as u32 && reserved != 0))
}
pub(crate) fn declared_paths_rs(
    rel: &HostRel,
    skip: i16,
    extra: Option<&str>,
) -> Result<Option<std::ffi::CString>, SiftError> {
    let descriptor = super::seal::descriptor(rel);
    let natts = crate::table::f2::leaf_fast::natts(descriptor);
    let mut specs: Vec<Option<String>> = vec![None; natts];
    let reloid = sift_cat_oid_rs(c"table_paths")?;
    if reloid != INVALID_OID {
        let relid = u64::from(crate::table::leaf::rel_id(rel));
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
                    let ai = super::datum_io::attribute(descriptor, a)?;

                    if !ai.dropped && (ai.typid) == JSONBOID && ai.name.to_str().unwrap_or("") == col_name {
                        specs[a - 1] = Some(path_val.clone());
                    }
                }
            }
            Ok(())
        })();
        let end_r = crate::table::f2::pg::end_scan(scan);
        let _ = crate::table::f2::pg::unregister_snapshot(snap.cast());
        let _ = crate::table::f2::pg::close_table(pr, 1);
        res.and(end_r)?;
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
/// Only the layout builder can install the schema and both attribute maps.
#[derive(Debug)]
pub(crate) struct TableLayout {
    schema: NonNull<SiftColSchema>,
    leaf: NonNull<[c_int]>,
    first: NonNull<[c_int]>,
    shred: Option<NonNull<sift_abi::handles::SiftColShredAdapter>>,
    exc: usize,
}
/// # Safety
/// The adapter must come from shred_create and remain live for the borrow.
fn attributes(adapter: &SiftColShredAdapter, natts: usize) -> Result<&[ShredAttr], SiftError> {
    if adapter.natts != natts as c_int || adapter.attr.is_null() {
        return Err(SiftError::invariant("shred adapter does not match the descriptor"));
    }
    // SAFETY: shred_create reserves slot zero before the descriptor attributes.
    Ok(unsafe { opt_slice(adapter.attr, natts + 1) })
}
pub(crate) struct LayoutView<'a> {
    pub schema: F1SchemaView<'a>,
    pub leaf: &'a [c_int],
    pub first: &'a [c_int],
    pub shred: Option<&'a sift_abi::handles::SiftColShredAdapter>,
    pub exc: usize,
}
impl TableLayout {
    pub(crate) fn view(&self) -> LayoutView<'_> {
        // SAFETY: the layout context owns the schema, adapter and both initialized maps.
        unsafe {
            LayoutView {
                schema: F1SchemaView::from_ref(self.schema.as_ref()),
                leaf: self.leaf.as_ref(),
                first: self.first.as_ref(),
                shred: self.shred.map(|adapter| adapter.as_ref()),
                exc: self.exc,
            }
        }
    }
}
pub(crate) fn layout_build_rs<'a>(
    rel: &HostRel,
    cxt: &'a HostMemCtx,
    paths: Option<&CStr>,
) -> Result<&'a TableLayout, SiftError> {
    unsafe {
        let cxt_ptr = cxt.as_ptr();
        let descriptor = super::seal::descriptor(rel);
        let natts = crate::table::f2::leaf_fast::natts(descriptor);
        // SAFETY: all layout storage is borrowed from cxt and returned with its lifetime.
        let cx = McxtRef::from_raw(cxt_ptr);
        let leaf_sl = cx.alloc_zeroed_slice::<c_int>(natts + 1)?;
        let first_sl = cx.alloc_zeroed_slice::<c_int>(natts + 1)?;
        let shred = if let Some(p) = paths {
            crate::table::f2::pg::shred_create(
                cxt_ptr.cast(),
                ptr::from_ref(descriptor).cast_mut().cast(),
                p.as_ptr().cast_mut(),
                natts as i32,
            )?
        } else {
            ptr::null_mut()
        };
        // SAFETY: the new adapter belongs to cxt and is used only during layout construction.
        let attrs = {
            match shred.cast::<SiftColShredAdapter>().as_ref() {
                Some(ad) => attributes(ad, natts)?,
                None => &[],
            }
        };
        let npath: usize = attrs.iter().skip(1).map(|attr| attr.n.max(0) as usize).sum();
        let mut def0 = SiftColDef::default().with_path_cstr(c"");
        def0.parent = -1;
        let mut defs = vec![def0; natts + npath + 1];
        let mut n = 0usize;
        for a in 1..=natts {
            leaf_sl[a] = -1;
            let ai = super::datum_io::attribute(descriptor, a)?;
            if ai.dropped {
                continue;
            }
            let base_oid = crate::table::f2::pg::base_type(ai.typid)?;

            let (store, scale) = crate::dml::datum_io::att_store_rs(ai.form, base_oid, ai.byval, ai.length);
            let ty = sift_col_type_of_oid(base_oid);
            leaf_sl[a] = n as i32;
            let mut d = SiftColDef::default().with_path_cstr(c"");
            d.id = n as i16;
            d.parent = -1;
            d.kind = SIFT_COLK_SCALAR;
            d.store = store;
            d.attno = a as i16;
            d.col_type = ty;
            d.scale = scale;
            d.set_name(core::ptr::NonNull::new(ai.name.as_ptr().cast_mut()));
            defs[n] = d;
            if def_needs_wide(&defs[n]) {
                defs[n].col_type = SIFT_COLT_OTHER;
            }
            n += 1;
        }
        for (a, attr) in attrs.iter().enumerate().skip(1) {
            let k = attr.n.max(0) as usize;
            first_sl[a] = n as i32;
            if k == 0 {
                continue;
            }
            let name = super::datum_io::attribute(descriptor, a)?.name;
            for (i, def) in defs[n..n + k].iter_mut().enumerate() {
                let mut path = *def;
                // SAFETY: the adapter owns k path definitions for this attribute.
                sift_col_shred_leaf(&*shred.cast(), a as i32, i as i32, &mut *ptr::from_mut(&mut path).cast());
                let mut d = path;
                d.id = (n + i) as i16;
                d.attno = a as i16;
                d.set_name(core::ptr::NonNull::new(name.as_ptr().cast_mut()));
                d.parent = if path.parent < 0 { -1 } else { (n as i16) + path.parent };
                *def = d;
            }
            n += k;
        }
        let exc = n as i32;
        let mut exc_def = SiftColDef::default().with_path_cstr(c"exceptions");
        exc_def.id = n as i16;
        exc_def.parent = -1;
        exc_def.kind = SIFT_COLK_SCALAR;
        exc_def.store = SIFT_COLS_VAR;
        exc_def.attno = 0;
        exc_def.col_type = SIFT_COLT_BYTEA;
        defs[n] = exc_def;
        n += 1;
        let lim = sift_pg_base::c::limit_of(c"col_leaves", SIFT_COL_MAX_COLS as i64) as usize;
        if n > lim {
            let rname = crate::table::f2::leaf_fast::relation_name(rel);
            let extra_msg = if npath > 0 { " and its declared paths hold the rest" } else { "" };
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("a sift_table holds at most {} columns", lim - 1),
                Some(&format!("Table \"{rname}\" has {}{extra_msg}.", n - 1 - npath)),
                None,
            ));
        }
        let schema = crate::table::f2::pg::schema_create(cxt_ptr.cast(), defs.as_mut_ptr().cast(), n as i32)?;
        Ok(cx.alloc(TableLayout {
            schema: NonNull::new(schema.cast()).ok_or_else(|| SiftError::invariant("missing layout schema"))?,
            leaf: NonNull::from(leaf_sl),
            first: NonNull::from(first_sl),
            exc: exc as usize,
            shred: NonNull::new(shred.cast()),
        })?)
    }
}
pub(crate) fn layout_policy_rs(rel: &HostRel, layout: &LayoutView<'_>) -> Result<Vec<SiftCcPolicyC>, SiftError> {
    unsafe {
        let st = tbl_rel(rel)?;
        let cols = layout.schema.cols();
        let desc = super::seal::descriptor(rel);
        let mut pol = vec![SiftCcPolicyC::default(); cols.len()];
        let mut names: Vec<*const c_char> = Vec::with_capacity(cols.len().max(1));
        for (i, def) in cols.iter().enumerate() {
            let nm = if i == layout.exc {
                c"exceptions".as_ptr()
            } else if let Some(path) = layout.schema.path(i) {
                path.as_ptr()
            } else {
                super::datum_io::attribute(desc, def.attno as usize)?.name.as_ptr()
            };
            names.push(nm);
        }
        let spec = f1_opt_str_rs(st.options(), SIFT_TBL_OPT_COMPRESSION);
        // SAFETY: `spec`, `names`, and `pol` are valid for `cols.len()` entries.
        let err = {
            sift_cc_policy_for_columns(
                spec.as_ptr(),
                names.as_ptr(),
                cols.len() as i32,
                pol.as_mut_ptr().cast(),
                ptr::null_mut(),
            )
        };
        if !err.is_null() {
            // SAFETY: `spec` and `err` are C strings.
            let (sp_s, err_s) = (cstr_str(spec.as_ptr()), cstr_str(err));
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
pub(crate) fn pagg_spec(rel: &HostRel, sv: F1SchemaView<'_>, spec: &mut SiftCPaggSpecC) -> Result<(), SiftError> {
    let st = tbl_rel(rel)?;
    let opts = st.options();
    // SAFETY: `schema` and `spec` are live references.
    let schema = sv.raw();
    sift_cpagg_spec_default(Some(sv), spec);
    let cols = sv.cols();
    let lookup_on = f1_opt_bool_rs(opts, SIFT_TBL_OPT_DICT_LOOKUP);
    spec.table = true;
    spec.minmax = true;
    for slot in &mut spec.lookup[..cols.len()] {
        *slot = lookup_on;
    }
    spec.lookup_pct = SIFT_TBL_LOOKUP_PCT as u8;
    if sift_col_format_minor >= SIFT_COL_FORMAT_CALENDAR as i32 && !schema.kinds {
        sift_cpagg_spec_calendar(sv, spec);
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
        if def.attno <= 0 || sv.path(c).is_some() {
            continue;
        }
        let is_key = crate::dml::stor_direct::col_key_attr(rel, def.attno, schema, def)?;
        let is_run = (def.col_type == SIFT_COLT_TIMESTAMP || def.col_type == SIFT_COLT_TIMESTAMPTZ)
            // SAFETY: `schema` and `def` are live.
            && sift_crun_leaf_ok(def);
        spec.set[c] = is_key;
        spec.pres[c] = is_key;
        spec.run[c] = is_run;
    }
    Ok(())
}
pub(crate) fn layout_of_rs<'a>(rel: &HostRel, st: &'a F1TblRel) -> Result<&'a TableLayout, SiftError> {
    st.cached_layout(rel, rel)
}
pub(crate) fn layout_adopt_rs(rel: &HostRel, st: &F1TblRel, from: &HostRel) -> Result<(), SiftError> {
    st.cached_layout(rel, from).map(|_| ())
}
pub(crate) fn layout_ready_rs(rel: &HostRel, st: &F1TblRel) -> Result<(), SiftError> {
    let _ = layout_of_rs(rel, st)?;
    Ok(())
}
pub(crate) fn layout_check_rs(rel: &HostRel) -> Result<(), SiftError> {
    let cx = small_mcxt(c"sift_table layout check")?;
    let paths = declared_paths_rs(rel, 0, None)?;
    layout_build_rs(rel, cx.mcxt(), paths.as_deref()).map(|_| ())
}
pub extern "C" fn sift_tbl_f1_paths_check(rel: &HostRel, attno: i16, spec: Option<core::ptr::NonNull<c_char>>) {
    // SAFETY: caller passes an open relation and either null or a valid C string in `spec`.
    unsafe {
        crate::dml::common::dml_void(Some(rel), || {
            let cx = mcxt_create_small_here(c"sift_table paths layout")?;
            let extra = spec.map(|s| cstr_str(s.as_ptr()));
            let paths = declared_paths_rs(rel, attno, extra)?;
            let r = layout_build_rs(rel, &*cx, paths.as_deref()).map(|_| ());
            let del = mcxt_delete(cx);
            r?;
            del
        });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_table_paths_check_rs(fcinfo: &sift_abi::HostCallInfo) {
    // SAFETY: PostgreSQL SQL function entry point.
    unsafe {
        crate::dml::common::dml_void(None, || {
            let args = crate::table::f2::pg::paths_args(fcinfo.as_ptr())?;
            let raw_oid = args.relid;
            let col_p: *const c_char = args.column.cast();
            let spec_p: *const c_char = args.path.cast();
            let relid = crate::table::f2::pg::require_relation(raw_oid)?;
            if !crate::table::f2::pg::owner_check(relid, RELATION_RELATION_ID, sift_pg_sys::pg::GetOuterUserId())? {
                let rk = u64::from(crate::table::f2::pg::rel_kind(relid)?);
                crate::table::f2::pg::acl_error(ptr::null_mut(), relid, rk as i8, 2)?;
            }
            let r = crate::table::f2::pg::open_table(relid, 8)?;
            let res = (|| -> Result<(), SiftError> {
                crate::table::f2::pg::require_table(r)?;
                let attno = crate::table::f2::pg::attnum(col_p.cast(), relid)?;
                let desc = crate::table::f2::leaf_fast::relation_desc(&*r);
                let natts = crate::table::f2::leaf_fast::natts(desc);
                let typid = if attno > 0 {
                    crate::table::f2::leaf_fast::tuple_attr(i64::from(attno), desc)?.typid as u32
                } else {
                    INVALID_OID
                };
                let arr_ok = sift_tbl_is_f2(&*r)
                    && typid != INVALID_OID
                    && sift_shred_array_elem_ok(crate::table::f2::pg::element_type(typid)?);
                let col_s = cstr_str(col_p);
                if attno <= 0 || (typid != JSONBOID && !arr_ok) {
                    let rname = crate::table::f2::leaf_fast::relation_name(&*r);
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
                            ptr::from_ref(desc).cast_mut().cast(),
                            spec_p.cast_mut(),
                            natts as i32,
                        )?;
                        let adapter = &*ad.cast::<SiftColShredAdapter>();
                        for (i, attr) in attributes(adapter, natts)?.iter().enumerate().skip(1) {
                            if (attr.n > 0) != (i as i16 == attno) {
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
                    let del = mcxt_delete(cx);
                    r2?;
                    del?;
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
pub extern "C" fn sift_table_ddl_check_rs(fcinfo: &sift_abi::HostCallInfo) {
    // SAFETY: PostgreSQL event-trigger SQL entry point.
    unsafe {
        crate::dml::common::dml_void(None, || {
            let ev = crate::table::f2::leaf_fast::ddl_event(fcinfo)?;
            let (kind, altered) = (ev.kind, ev.at_end != 0);
            let mut rv = ptr::null_mut();
            if altered && kind == 1 {
                for cmd in sift_pg_base::pg::ast::list_iter_ptr(ev.commands.cast()) {
                    let ck = crate::table::f2::leaf_fast::ddl_command(&*cmd);
                    match ck.kind {
                        1 => rv = ev.relation,
                        2 => {
                            let id = crate::table::f2::pg::range_oid(ck.partition.cast())?;
                            crate::track::track::sift_rs_col_track_rechain(id)?;
                        }
                        3 => {
                            let id = crate::table::f2::pg::range_oid(ev.relation.cast())?;
                            crate::track::track::sift_rs_col_track_rechain(id)?;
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
                        crate::table::f2::leaf_fast::relation_name(&*r).to_owned()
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
                            && crate::table::f2::tuple::resolve_major(&*r)? == u64::from(SIFT_FORMAT_MAJOR)
                        {
                            layout_check_rs(&*r)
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
pub(crate) fn load_row_work_unsafe_in_parallel_mode_rs(rel: &HostRel) -> Result<bool, SiftError> {
    Ok(crate::table::f2::tuple::load_restrictions(rel, true)? != 0)
}
pub(crate) fn bulk_refusal_rs(rel: &HostRel) -> Result<Option<&'static CStr>, SiftError> {
    if crate::table::f2::tuple::has_triggers(rel)? != 0 {
        return Ok(Some(c"a trigger or a foreign key can read the table"));
    }
    if sift_tbl_published(rel) {
        return Ok(Some(c"the table is published for logical decoding"));
    }
    if sift_tbl_decoded(rel) {
        return Ok(Some(c"a logical slot of the database decodes every table"));
    }
    Ok(match crate::table::f2::tuple::load_restrictions(rel, false)? {
        1 => Some(c"a default, a check or a domain of the table calls a function of the user"),
        2 => Some(c"a unique index checks the rows of the load"),
        3 => Some(c"an exclusion constraint checks the rows of the load"),
        4 => Some(c"an index expression or predicate calls a function of the user"),
        _ => None,
    })
}
