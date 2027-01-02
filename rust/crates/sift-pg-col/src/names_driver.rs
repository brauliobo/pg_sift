use crate::host::sys::{
    sift_names_renamed_option, sift_names_renamed_options, sift_rs_names_before_clear, sift_rs_names_before_get,
    sift_rs_names_before_set,
};
use crate::host::types::{SiftNameChange, SiftNameKind};
use crate::leaves::access;
use crate::names;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, RelFields};
use sift_pg_sys::pg::get_attnum;
use std::ffi::CString;

const SQL_REFERRING_INDEXES: &CStr = c"SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_am a ON a.oid = c.relam AND a.amname IN ('sift_col', 'sift_scope', 'sift_preagg', 'sift_proj') WHERE c.relkind IN ('i', 'I') AND EXISTS (SELECT 1 FROM unnest(c.reloptions) o WHERE o ~ '^(connect|scope|pairs|list_lookup)=') ORDER BY c.oid";
const SQL_DDL_COMMANDS: &CStr = c"SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands() WHERE classid = 'pg_catalog.pg_class'::pg_catalog.regclass";
const SQL_TABLE_OPT_UPDATE: &CStr =
    c"UPDATE sift.table_option_values SET value = $1 WHERE rel::pg_catalog.oid = $2 AND name = $3";
const SQL_SCHEMA_PROJECTIONS: &CStr = c"UPDATE sift.projections SET source = pg_catalog.quote_ident($2) || '.' || pg_catalog.quote_ident((pg_catalog.parse_ident(source))[2]) WHERE pg_catalog.cardinality(pg_catalog.parse_ident(source)) = 2 AND (pg_catalog.parse_ident(source))[1] = $1";
const SQL_TABLE_PROJECTIONS: &CStr = c"UPDATE sift.projections SET source = $3 WHERE source = $2";
const SQL_COL_SCOPE_FOLLOWS: &CStr = c"UPDATE sift.scope_follows SET source_column = CASE WHEN source::oid = $1 AND source_column = $2 THEN $3 ELSE source_column END, source_member = CASE WHEN source::oid = $1 AND source_member = $2 THEN $3 ELSE source_member END, expires = CASE WHEN source::oid = $1 AND expires = $2 THEN $3 ELSE expires END, member_column = CASE WHEN pairs::oid = $1 AND member_column = $2 THEN $3 ELSE member_column END, key_column = CASE WHEN pairs::oid = $1 AND key_column = $2 THEN $3 ELSE key_column END WHERE (source::oid = $1 AND $2 IN (source_column, source_member, expires)) OR (pairs::oid = $1 AND $2 IN (member_column, key_column))";
const SQL_COL_PROJECTIONS: &CStr = c"UPDATE sift.projections p SET leaves = sift._names_exprs(p.leaves, $2, $3), canonical = sift._names_exprs(p.canonical, $2, $3), rollups = sift._names_option('rollup_columns', p.rollups, $2, $3), filter = sift._names_expr(p.filter, $2, $3), canonical_filter = sift._names_expr(p.canonical_filter, $2, $3), options = COALESCE((SELECT jsonb_object_agg(o.key, sift._names_option(o.key, o.value, $2, $3)) FROM jsonb_each_text(p.options) o), p.options) WHERE p.source = sift.scope_qualified($1::pg_catalog.regclass)";
const SQL_COL_TABLE_PATHS: &CStr = c"UPDATE sift.table_paths SET spec = sift._names_option('paths', spec, $2, $3), attname = $3 WHERE relid::pg_catalog.oid = $1 AND attname = $2";
const SQL_COL_TABLE_OPTS: &CStr = c"UPDATE sift.table_option_values SET value = sift._names_option(name, value, $2, $3) WHERE rel::pg_catalog.oid = $1 AND sift._names_option(name, value, $2, $3) IS DISTINCT FROM value";
const SQL_COL_TTL: &CStr = c"UPDATE sift.ttl_policies SET col = $3 WHERE relid::pg_catalog.oid = $1 AND col = $2";

#[derive(Clone, Debug)]
struct NameChange {
    kind: SiftNameKind,
    relid: u32,
    from_schema: Option<CString>,
    from: Option<CString>,
    to_schema: Option<CString>,
    to: Option<CString>,
}

impl NameChange {
    fn as_c(&self) -> SiftNameChange {
        let ptr = |s: &Option<CString>| s.as_deref().map_or(ptr::null(), CStr::as_ptr);
        SiftNameChange {
            kind: self.kind,
            relid: self.relid,
            from_schema: ptr(&self.from_schema),
            from: ptr(&self.from),
            to_schema: ptr(&self.to_schema),
            to: ptr(&self.to),
        }
    }

    fn from_cstr(&self) -> &CStr {
        self.from.as_deref().unwrap_or(c"")
    }

    fn to_cstr(&self) -> &CStr {
        self.to.as_deref().unwrap_or(c"")
    }

    fn from_schema_cstr(&self) -> &CStr {
        self.from_schema.as_deref().unwrap_or(c"")
    }

    fn to_schema_cstr(&self) -> &CStr {
        self.to_schema.as_deref().unwrap_or(c"")
    }
}

unsafe fn opt_cstring(p: *const c_char) -> Option<CString> {
    // SAFETY: caller guarantees `p` is null or a valid NUL-terminated C string.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_owned())
}

fn spi_oids(sql: &CStr, err_msg: &CStr) -> Result<Vec<u32>, SiftError> {
    let (mut ptr, mut n) = (ptr::null_mut(), 0i64);
    // SAFETY: `sql` and `err_msg` are static C strings; `ptr` has `n` OIDs.
    unsafe {
        host_result!(access::sift_cm_names_spi_oids(
            sql.as_ptr().cast_mut().cast(),
            err_msg.as_ptr().cast_mut().cast(),
            &mut ptr,
            &mut n
        ))?;
        let oids: *const u32 = ptr.cast();
        Ok(opt_slice(oids, n.max(0) as usize).to_vec())
    }
}

fn catalog_exists(name: &CStr) -> Result<bool, SiftError> {
    // SAFETY: `name` is a static C string.
    host_out(false, |c_res, eb| unsafe {
        access::sift_cm_names_catalog_exists(name.as_ptr().cast_mut().cast(), c_res, eb)
    })
}

fn update_oid_text_text(sql: &CStr, relid: u32, a: &CStr, b: &CStr) -> Result<(), SiftError> {
    // SAFETY: `sql`, `a`, and `b` are valid NUL-terminated C strings.
    unsafe {
        host_result!(access::sift_cm_names_update_oid_text_text(
            u64::from(relid),
            a.as_ptr().cast_mut().cast(),
            b.as_ptr().cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}

fn update_text_oid_text(sql: &CStr, a: &CStr, relid: u32, b: &CStr) -> Result<(), SiftError> {
    // SAFETY: `sql`, `a`, and `b` are valid NUL-terminated C strings.
    unsafe {
        host_result!(access::sift_cm_names_update_text_oid_text(
            a.as_ptr().cast_mut().cast(),
            u64::from(relid),
            b.as_ptr().cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}

fn update_text_text(sql: &CStr, a: &CStr, b: &CStr) -> Result<(), SiftError> {
    // SAFETY: `sql`, `a`, and `b` are valid NUL-terminated C strings.
    unsafe {
        host_result!(access::sift_cm_names_update_text_text(
            a.as_ptr().cast_mut().cast(),
            b.as_ptr().cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}

fn cci() -> Result<(), SiftError> {
    crate::ks::sift_ks_advance_command()
}

fn capture_derived(heap: &HostRel, index: &HostRel) -> Result<Option<(u32, u32)>, SiftError> {
    let (mut found, mut bhash, mut shash) = (false, 0u64, 0u64);
    // SAFETY: `heap` and `index` are open relations.
    unsafe {
        host_result!(access::sift_cm_names_capture_identity(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            &mut found,
            &mut bhash,
            &mut shash
        ))?;
    }
    Ok(found.then_some((bhash as u32, shash as u32)))
}

fn rekey_derived(heap: &HostRel, index: &HostRel, bhash: u32, shash: u32) -> Result<(), SiftError> {
    // SAFETY: `heap` and `index` are open relations.
    unsafe {
        host_result!(access::sift_cm_names_rekey(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            u64::from(bhash),
            u64::from(shash)
        ))
    }
}

fn derived_am(oid: u32) -> Result<(u64, bool), SiftError> {
    let (mut am, mut derived) = (0u64, false);
    // SAFETY: `oid` is a plain relation OID.
    unsafe { host_result!(access::sift_cm_derived_am(u64::from(oid), &mut am, &mut derived))? };
    Ok((am, derived))
}

fn follow_attribute(indexoid: u32, pos: i32, ch: &NameChange) -> Result<(), SiftError> {
    let ch_c = ch.as_c();
    let index = OpenRel::<IndexRel>::open(indexoid, LockMode::ACCESS_EXCLUSIVE)?;
    let built = index.kind() == b'i';
    // SAFETY: `index` is open and `ch_c` borrows owned NUL-terminated C strings.
    let renamed = unsafe { sift_names_renamed_options(&index, &ch_c) };
    index.keep_lock();
    // SAFETY: `ch.to_cstr()` is a valid NUL-terminated C string.
    unsafe {
        host_result!(access::sift_cm_names_rename_attribute(
            u64::from(indexoid),
            i64::from(pos),
            ch.to_cstr().as_ptr().cast_mut().cast()
        ))?;
    }
    let index2 = OpenRel::<IndexRel>::open(indexoid, LockMode::ACCESS_SHARE)?;
    // SAFETY: `index2` is open and `renamed` was allocated in the current context by `sift_names_renamed_options`.
    unsafe { host_result!(access::sift_cm_names_set_options(index2.as_ptr().cast(), renamed.cast()))? };
    if built {
        names::sift_cm_names_rekey_attribute(&index2, i64::from(pos + 1), ch.from_cstr(), ch.to_cstr())?;
    }
    cci()?;
    index2.keep_lock();
    Ok(())
}

fn follow_column(heapoid: u32, attno: i16, ch: &NameChange) -> Result<(), SiftError> {
    let ch_c = ch.as_c();
    let heap = OpenRel::<HostRel>::open(heapoid, LockMode::NO_LOCK)?;
    let (indexes, colam) = {
        let (mut oids, mut count) = (ptr::null_mut(), 0i64);
        // SAFETY: `heap` is an open table relation; `sift_col_am_oid` returns the cached AM OID.
        unsafe {
            host_result!(access::sift_cm_index_oids(heap.as_ptr().cast(), &mut oids, &mut count))?;
            let oids_p: *const u32 = oids.cast();
            (opt_slice(oids_p, count.max(0) as usize).to_vec(), crate::am::tramps::sift_col_am_oid())
        }
    };
    let mut derived: Vec<(u32, u32, u32)> = Vec::new();
    for &indexoid in &indexes {
        if !derived_am(indexoid)?.1 {
            continue;
        }
        let index = OpenRel::<IndexRel>::open(indexoid, LockMode::SHARE_UPDATE_EXCLUSIVE)?;
        if let Some((bhash, shash)) = capture_derived(&heap, &index)? {
            derived.push((indexoid, bhash, shash));
        }
        // SAFETY: `index` is open and `ch_c` borrows owned NUL-terminated C strings.
        unsafe {
            let renamed = sift_names_renamed_options(&index, &ch_c);
            if !renamed.is_null() {
                host_result!(access::sift_cm_names_set_options(index.as_ptr().cast(), renamed.cast()))?;
            }
        }
        index.keep_lock();
    }
    for &indexoid in &indexes {
        if (derived_am(indexoid)?.0 as u32) != colam {
            continue;
        }
        let positions = {
            let (mut ptr, mut n) = (ptr::null_mut(), 0i64);
            // SAFETY: `ch.to_cstr()` is a valid NUL-terminated C string.
            unsafe {
                host_result!(access::sift_cm_names_positions(
                    u64::from(indexoid),
                    i64::from(attno),
                    ch.to_cstr().as_ptr().cast_mut().cast(),
                    &mut ptr,
                    &mut n
                ))?;
                let pos_p: *const c_int = ptr.cast();
                opt_slice(pos_p, n.max(0) as usize).to_vec()
            }
        };
        for pos in positions {
            follow_attribute(indexoid, pos, ch)?;
        }
    }
    if !derived.is_empty() {
        cci()?;
        for (oid, bhash, shash) in derived {
            let index = OpenRel::<IndexRel>::open(oid, LockMode::NO_LOCK)?;
            rekey_derived(&heap, &index, bhash, shash)?;
            index.keep_lock();
        }
    }
    heap.keep_lock();
    Ok(())
}

fn follow_references(ch: &NameChange) -> Result<(), SiftError> {
    let ch_c = ch.as_c();
    for indexoid in spi_oids(SQL_REFERRING_INDEXES, c"sift: referring indexes failed")? {
        let named = {
            let index = OpenRel::<IndexRel>::open(indexoid, LockMode::ACCESS_SHARE)?;
            // SAFETY: `index` is open and `ch_c` borrows owned NUL-terminated C strings.
            !unsafe { sift_names_renamed_options(&index, &ch_c) }.is_null()
        };
        if !named {
            continue;
        }
        let mut index = OpenRel::<IndexRel>::open(indexoid, LockMode::SHARE_UPDATE_EXCLUSIVE)?;
        // SAFETY: `index` is open and `ch_c` borrows owned NUL-terminated C strings.
        let renamed = unsafe { sift_names_renamed_options(&index, &ch_c) };
        if !renamed.is_null() {
            let is_derived = derived_am(indexoid)?.1;
            let (mut heap, mut identity) = (None, None);
            if is_derived {
                // SAFETY: `index` is open.
                let heap_oid = unsafe { crate::am::relation_access::cm_rel_info(index.as_ptr().cast()) }.heap_oid;
                let h = OpenRel::<HostRel>::open(heap_oid, LockMode::ACCESS_SHARE)?;
                identity = capture_derived(&h, &index)?;
                heap = Some(h);
            }
            // SAFETY: `index` is open and `renamed` was returned by `sift_names_renamed_options`.
            unsafe { host_result!(access::sift_cm_names_set_options(index.as_ptr().cast(), renamed.cast()))? };
            if let (Some((bhash, shash)), Some(h)) = (identity, &heap) {
                cci()?;
                index.keep_lock();
                index = OpenRel::<IndexRel>::open(indexoid, LockMode::NO_LOCK)?;
                rekey_derived(h, &index, bhash, shash)?;
            }
        }
        index.keep_lock();
    }
    Ok(())
}

fn follow_table_options(ch: &NameChange) -> Result<(), SiftError> {
    if !catalog_exists(c"table_option_values")? {
        return Ok(());
    }
    let ch_c = ch.as_c();
    // SAFETY: `sift_cm_names_table_options` returns parallel arrays of length `n` in the current context.
    let rows: Vec<(u32, CString, CString)> = unsafe {
        let (mut p0, mut p1, mut p2, mut n) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0i64);
        host_result!(access::sift_cm_names_table_options(&mut p0, &mut p1, &mut p2, &mut n))?;
        let n = n.max(0) as usize;
        let rel_p: *const u32 = p0.cast();
        let name_p: *const *const c_char = p1.cast();
        let val_p: *const *const c_char = p2.cast();
        let rels = opt_slice(rel_p, n);
        let names = opt_slice(name_p, n);
        let vals = opt_slice(val_p, n);
        (0..n)
            .map(|i| (rels[i], opt_cstring(names[i]).unwrap_or_default(), opt_cstring(vals[i]).unwrap_or_default()))
            .collect()
    };
    for (rel, name, val) in &rows {
        // SAFETY: `name`, `val`, and `ch_c` are valid NUL-terminated C strings.
        let rewritten = unsafe { opt_cstring(sift_names_renamed_option(name.as_ptr(), val.as_ptr(), *rel, &ch_c)) };
        if let Some(text) = rewritten {
            update_text_oid_text(SQL_TABLE_OPT_UPDATE, &text, *rel, name)?;
        }
    }
    Ok(())
}

fn follow_catalogs_column(heapoid: u32, ch: &NameChange) -> Result<(), SiftError> {
    const TABLES: [(&CStr, &CStr); 5] = [
        (c"scope_follows", SQL_COL_SCOPE_FOLLOWS),
        (c"projections", SQL_COL_PROJECTIONS),
        (c"table_paths", SQL_COL_TABLE_PATHS),
        (c"table_option_values", SQL_COL_TABLE_OPTS),
        (c"ttl_policies", SQL_COL_TTL),
    ];
    for (cat, sql) in TABLES {
        if catalog_exists(cat)? {
            update_oid_text_text(sql, heapoid, ch.from_cstr(), ch.to_cstr())?;
        }
    }
    Ok(())
}

fn change_of(stmt: &sift_pg_sys::pg::Node, relid: u32) -> Result<Option<NameChange>, SiftError> {
    // SAFETY: caller guarantees `stmt` is a valid DDL command `Node *`.
    unsafe {
        let (mut st_i0, mut st_p1, mut st_p2, mut st_p3, mut st_u1) =
            (0i64, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0u64);
        host_result!(access::sift_cm_names_change_info(
            ptr::from_ref(stmt),
            u64::from(relid),
            &mut st_i0,
            &mut st_p1,
            &mut st_p2,
            &mut st_p3,
            &mut st_u1
        ))?;
        let schema = opt_cstring(st_p1.cast());
        let ch = match st_i0 {
            2..=4 => NameChange {
                kind: match st_i0 {
                    2 => SiftNameKind::Column,
                    3 => SiftNameKind::Table,
                    _ => SiftNameKind::Index,
                },
                relid: if st_i0 == 4 { st_u1 as u32 } else { relid },
                from_schema: schema.clone(),
                from: opt_cstring(st_p2.cast()),
                to_schema: schema,
                to: opt_cstring(st_p3.cast()),
            },
            5 => {
                let (mut bschema, mut bname) = (ptr::null_mut(), ptr::null_mut());
                if !sift_rs_names_before_get(relid, &mut bschema, &mut bname) {
                    return Err(SiftError::invariant(format!(
                        "sift: the schema of table {relid} before SET SCHEMA is not known"
                    )));
                }
                let name = opt_cstring(bname);
                NameChange {
                    kind: SiftNameKind::Table,
                    relid,
                    from_schema: opt_cstring(bschema),
                    from: name.clone(),
                    to_schema: opt_cstring(st_p3.cast()),
                    to: name,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(ch))
    }
}

pub fn sift_rs_col_names_before(fcinfo: &HostCallInfo) -> Result<(), SiftError> {
    // SAFETY: `fcinfo` is a valid event trigger call.
    unsafe {
        let (mut c_u0, mut c_p1, mut c_p2) = (0u64, ptr::null_mut(), ptr::null_mut());
        host_result!(access::sift_cm_names_before_ddl(fcinfo.as_ptr().cast(), &mut c_u0, &mut c_p1, &mut c_p2))?;
        sift_rs_names_before_clear();
        let relid = c_u0 as u32;
        if relid != 0 {
            sift_rs_names_before_set(relid, c_p1.cast(), c_p2.cast());
        }
    }
    Ok(())
}

pub unsafe extern "C" fn sift_rs_col_names_follow_ddl(stmt: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: C event-trigger caller guarantees `stmt` and `eb` are valid for this call.
    unsafe {
        crate::guard::run_ffi(eb, || {
            let (mut st_i0, mut st_p1, mut st_p2, mut st_p3, mut st_u1) =
                (0i64, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0u64);
            host_result!(access::sift_cm_names_change_info(
                stmt.cast(),
                0,
                &mut st_i0,
                &mut st_p1,
                &mut st_p2,
                &mut st_p3,
                &mut st_u1
            ))?;
            if st_i0 == 1 {
                let ch = NameChange {
                    kind: SiftNameKind::Schema,
                    relid: 0,
                    from_schema: opt_cstring(st_p2.cast()),
                    from: None,
                    to_schema: opt_cstring(st_p3.cast()),
                    to: None,
                };
                follow_references(&ch)?;
                follow_table_options(&ch)?;
                if catalog_exists(c"projections")? {
                    update_text_text(SQL_SCHEMA_PROJECTIONS, ch.from_schema_cstr(), ch.to_schema_cstr())?;
                }
                return Ok(());
            }
            for relid in spi_oids(SQL_DDL_COMMANDS, c"sift: pg_event_trigger_ddl_commands failed")? {
                let Some(ch) = change_of(&*stmt.cast(), relid)? else { return Ok(()) };
                if ch.kind == SiftNameKind::Column {
                    let (mut inh_i1, mut inh_p0) = (0i64, ptr::null_mut());
                    host_result!(access::sift_cm_names_inheritors(u64::from(relid), &mut inh_p0, &mut inh_i1))?;
                    let inh_p: *const u32 = inh_p0.cast();
                    for child in opt_slice(inh_p, inh_i1.max(0) as usize).to_vec() {
                        let mut cc = ch.clone();
                        cc.relid = child;
                        let attno = get_attnum(child, cc.to_cstr().as_ptr());
                        follow_column(child, attno, &cc)?;
                        follow_table_options(&cc)?;
                        follow_catalogs_column(child, &cc)?;
                        follow_references(&cc)?;
                    }
                } else {
                    if ch.kind == SiftNameKind::Table {
                        crate::host::f1::sift_rs_ks_follow_names(ch.relid)?;
                        if catalog_exists(c"projections")? {
                            let (mut q_p4, mut q_p5) = (ptr::null_mut(), ptr::null_mut());
                            host_result!(access::sift_cm_names_qualified_names(
                                ch.from_schema_cstr().as_ptr().cast_mut().cast(),
                                ch.from_cstr().as_ptr().cast_mut().cast(),
                                ch.to_schema_cstr().as_ptr().cast_mut().cast(),
                                ch.to_cstr().as_ptr().cast_mut().cast(),
                                &mut q_p4,
                                &mut q_p5
                            ))?;
                            if let (Some(q4), Some(q5)) = (opt_cstring(q_p4.cast()), opt_cstring(q_p5.cast())) {
                                update_oid_text_text(SQL_TABLE_PROJECTIONS, ch.relid, &q4, &q5)?;
                            }
                        }
                    }
                    follow_references(&ch)?;
                    follow_table_options(&ch)?;
                }
            }
            Ok(())
        })
    }
}
