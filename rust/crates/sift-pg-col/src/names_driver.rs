use crate::abi::consts::LOCK_ACCESS_SHARE;
use crate::abi::consts::LOCK_NO;
use crate::leaves::access;
use crate::names;
use crate::{
    host::sys::sift_names_renamed_option, host::sys::sift_names_renamed_options,
    host::types::SiftNameChange, host::types::SiftNameKind,
};
use crate::{
    host::sys::sift_rs_names_before_clear, host::sys::sift_rs_names_before_get,
    host::sys::sift_rs_names_before_set,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
const LOCK_SHARE_UPDATE_EXCLUSIVE: i64 = 4;
const LOCK_ACCESS_EXCLUSIVE: i64 = 8;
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
const SQL_COL_TTL: &CStr =
    c"UPDATE sift.ttl_policies SET col = $3 WHERE relid::pg_catalog.oid = $1 AND col = $2";
fn spi_oids(sql: &CStr, err_msg: &CStr) -> Result<Vec<u32>, SiftError> {
    unsafe {
        let (c_p2, c_i0) = {
            let mut c_p2 = Default::default();
            let mut c_i0 = Default::default();
            host_result!(access::sift_cm_names_spi_oids(
                sql.as_ptr().cast_mut().cast(),
                err_msg.as_ptr().cast_mut().cast(),
                &mut c_p2,
                &mut c_i0
            ))
            .map(|()| (c_p2, c_i0))
        }?;
        let n = c_i0.max(0) as usize;
        let sl = crate::guard::opt_slice::<'_, _>(c_p2.cast::<u32>(), n);
        Ok(sl.to_vec())
    }
}
fn catalog_exists(name: &CStr) -> Result<bool, SiftError> {
    unsafe {
        host_out(Default::default(), |c_res, eb| {
            access::sift_cm_names_catalog_exists(name.as_ptr().cast_mut().cast(), c_res, eb)
        })
    }
}
fn update_oid_text_text(
    sql: &CStr,
    relid: u32,
    a: *const c_char,
    b: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_names_update_oid_text_text(
            u64::from(relid),
            a.cast_mut().cast(),
            b.cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}
fn update_text_oid_text(
    sql: &CStr,
    a: *const c_char,
    relid: u32,
    b: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_names_update_text_oid_text(
            a.cast_mut().cast(),
            u64::from(relid),
            b.cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}
fn update_text_text(sql: &CStr, a: *const c_char, b: *const c_char) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_names_update_text_text(
            a.cast_mut().cast(),
            b.cast_mut().cast(),
            sql.as_ptr().cast_mut().cast()
        ))
    }
}
fn open_rel(is_index: bool, oid: u32, lock: i64) -> Result<*mut c_void, SiftError> {
    let mut rel = ptr::null_mut();
    crate::guard::call_host(|eb| unsafe {
        if is_index {
            crate::pg_prim::sift_cpg_index_open(oid, lock as i32, &mut rel, eb)
        } else {
            crate::pg_prim::sift_cpg_table_open(oid, lock as i32, &mut rel, eb)
        }
    })?;
    Ok(rel.cast())
}
fn close_rel(is_index: bool, rel: *mut sift_abi::HostRel, lock: i64) -> Result<(), SiftError> {
    unsafe {
        if is_index {
            crate::pg_prim::sift_cpg_index_close(rel, lock as i32)
        } else {
            crate::pg_prim::sift_cpg_table_close(rel, lock as i32)
        }
    }
    Ok(())
}
fn cci() -> Result<(), SiftError> {
    unsafe { host_result!(crate::ks::sift_ks_advance_command()) }
}
fn set_options(index: *mut sift_abi::HostRel, renamed: *mut c_void) -> Result<(), SiftError> {
    unsafe { host_result!(access::sift_cm_names_set_options(index.cast(), renamed)) }
}
fn capture_derived(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> Result<Option<(u32, u32)>, SiftError> {
    let (c_b0, c_u0, c_u1) = unsafe {
        {
            let mut c_b0 = Default::default();
            let mut c_u0 = Default::default();
            let mut c_u1 = Default::default();
            host_result!(access::sift_cm_names_capture_identity(
                heap.cast(),
                index.cast(),
                &mut c_b0,
                &mut c_u0,
                &mut c_u1
            ))
            .map(|()| (c_b0, c_u0, c_u1))
        }
    }?;
    Ok(c_b0.then_some((c_u0 as u32, c_u1 as u32)))
}
fn rekey_derived(
    heap: *mut HostRel,
    index: *mut HostRel,
    bhash: u32,
    shash: u32,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_names_rekey(
            heap.cast(),
            index.cast(),
            u64::from(bhash),
            u64::from(shash)
        ))
    }
}
fn follow_attribute(indexoid: u32, pos: i32, ch: &SiftNameChange) -> Result<(), SiftError> {
    unsafe {
        let index = open_rel(true, indexoid, LOCK_ACCESS_EXCLUSIVE)?;
        let built = crate::pg_prim::sift_cpg_rel_kind(index.cast()) as u8 == b'i';
        let renamed = sift_names_renamed_options(index.cast(), ch);
        close_rel(true, index.cast(), LOCK_NO)?;
        host_result!(access::sift_cm_names_rename_attribute(
            u64::from(indexoid),
            i64::from(pos),
            ch.to.cast_mut().cast()
        ))?;
        let index2 = open_rel(true, indexoid, LOCK_ACCESS_SHARE)?;
        set_options(index2.cast(), renamed.cast())?;
        if built {
            names::sift_cm_names_rekey_attribute(
                index2,
                i64::from(pos + 1),
                ch.from.cast_mut().cast(),
                ch.to.cast_mut().cast(),
            )?;
        }
        cci()?;
        close_rel(true, index2.cast(), LOCK_NO)
    }
}
fn derived_am(oid: u32) -> Result<(u64, bool), SiftError> {
    unsafe {
        {
            let mut am = Default::default();
            let mut derived = Default::default();
            host_result!(access::sift_cm_derived_am(
                u64::from(oid),
                &mut am,
                &mut derived
            ))
            .map(|()| (am, derived))
        }
    }
}
fn follow_column(heapoid: u32, attno: i16, ch: &SiftNameChange) -> Result<(), SiftError> {
    unsafe {
        let heap = open_rel(false, heapoid, LOCK_NO)?;
        let (oids, count) = {
            let mut oids = Default::default();
            let mut count = Default::default();
            host_result!(access::sift_cm_index_oids(heap, &mut oids, &mut count))
                .map(|()| (oids, count))
        }?;
        let colam = crate::am::tramps::sift_col_am_oid();
        let indexes = crate::guard::opt_slice(oids.cast::<u32>(), count as usize).to_vec();
        let mut derived: Vec<(u32, u32, u32)> = Vec::new();
        for &indexoid in &indexes {
            let (_, am_b0) = derived_am(indexoid)?;
            if !am_b0 {
                continue;
            }
            let index = open_rel(true, indexoid, LOCK_SHARE_UPDATE_EXCLUSIVE)?;
            if let Some((bhash, shash)) = capture_derived(heap.cast(), index.cast())? {
                derived.push((indexoid, bhash, shash));
            }
            let renamed = sift_names_renamed_options(index.cast(), ch);
            if !renamed.is_null() {
                set_options(index.cast(), renamed.cast())?;
            }
            close_rel(true, index.cast(), LOCK_NO)?;
        }
        for &indexoid in &indexes {
            let (am_u1, _) = derived_am(indexoid)?;
            if (am_u1 as u32) != colam {
                continue;
            }
            let (pc_p1, pc_i1) = {
                let mut pc_p1 = Default::default();
                let mut pc_i1 = Default::default();
                host_result!(access::sift_cm_names_positions(
                    u64::from(indexoid),
                    i64::from(attno),
                    ch.to.cast_mut().cast(),
                    &mut pc_p1,
                    &mut pc_i1
                ))
                .map(|()| (pc_p1, pc_i1))
            }?;
            let np = pc_i1.max(0) as usize;
            let positions = (crate::guard::opt_slice::<'_, _>(pc_p1.cast::<c_int>(), np)).to_vec();
            for pos in positions {
                follow_attribute(indexoid, pos, ch)?;
            }
        }
        if !derived.is_empty() {
            cci()?;
            for (oid, bhash, shash) in derived {
                let index = open_rel(true, oid, LOCK_NO)?;
                rekey_derived(heap.cast(), index.cast(), bhash, shash)?;
                close_rel(true, index.cast(), LOCK_NO)?;
            }
        }
        close_rel(false, heap.cast(), LOCK_NO)
    }
}
fn follow_references(ch: &SiftNameChange) -> Result<(), SiftError> {
    unsafe {
        let oids = spi_oids(SQL_REFERRING_INDEXES, c"sift: referring indexes failed")?;
        for indexoid in oids {
            let index = open_rel(true, indexoid, LOCK_ACCESS_SHARE)?;
            let named = !sift_names_renamed_options(index.cast(), ch).is_null();
            close_rel(true, index.cast(), LOCK_ACCESS_SHARE)?;
            if !named {
                continue;
            }
            let mut index = open_rel(true, indexoid, LOCK_SHARE_UPDATE_EXCLUSIVE)?;
            let renamed = sift_names_renamed_options(index.cast(), ch);
            if !renamed.is_null() {
                let (_, is_derived) = derived_am(indexoid)?;
                let (mut heap, mut identity) = (ptr::null_mut(), None);
                if is_derived {
                    let info = crate::am::relation_access::cm_rel_info(index.cast());
                    heap = open_rel(false, info.heap_oid, LOCK_ACCESS_SHARE)?;
                    identity = capture_derived(heap.cast(), index.cast())?;
                }
                set_options(index.cast(), renamed.cast())?;
                if let Some((bhash, shash)) = identity {
                    cci()?;
                    close_rel(true, index.cast(), LOCK_NO)?;
                    index = open_rel(true, indexoid, LOCK_NO)?;
                    rekey_derived(heap.cast(), index.cast(), bhash, shash)?;
                }
                if !heap.is_null() {
                    close_rel(false, heap.cast(), LOCK_ACCESS_SHARE)?;
                }
            }
            close_rel(true, index.cast(), LOCK_NO)?;
        }
        Ok(())
    }
}
fn follow_table_options(ch: &SiftNameChange) -> Result<(), SiftError> {
    unsafe {
        if !catalog_exists(c"table_option_values")? {
            return Ok(());
        }
        let (c_p0, c_p1, c_p2, c_i0) = {
            let mut c_p0 = Default::default();
            let mut c_p1 = Default::default();
            let mut c_p2 = Default::default();
            let mut c_i0 = Default::default();
            host_result!(access::sift_cm_names_table_options(
                &mut c_p0, &mut c_p1, &mut c_p2, &mut c_i0
            ))
            .map(|()| (c_p0, c_p1, c_p2, c_i0))
        }?;
        let n = c_i0.max(0) as usize;
        let (rels, names, vals) = (
            crate::guard::opt_slice::<'_, _>(c_p0.cast::<u32>(), n).to_vec(),
            crate::guard::opt_slice::<'_, _>(c_p1.cast::<*const c_char>(), n).to_vec(),
            crate::guard::opt_slice::<'_, _>(c_p2.cast::<*const c_char>(), n).to_vec(),
        );
        for i in 0..n {
            let text = sift_names_renamed_option(names[i], vals[i], rels[i], ch);
            if !text.is_null() {
                update_text_oid_text(SQL_TABLE_OPT_UPDATE, text, rels[i], names[i])?;
            }
        }
        Ok(())
    }
}
fn follow_catalogs_column(heapoid: u32, ch: &SiftNameChange) -> Result<(), SiftError> {
    let tables: [(&CStr, &CStr); 5] = [
        (c"scope_follows", SQL_COL_SCOPE_FOLLOWS),
        (c"projections", SQL_COL_PROJECTIONS),
        (c"table_paths", SQL_COL_TABLE_PATHS),
        (c"table_option_values", SQL_COL_TABLE_OPTS),
        (c"ttl_policies", SQL_COL_TTL),
    ];
    for (cat, sql) in tables {
        if catalog_exists(cat)? {
            update_oid_text_text(sql, heapoid, ch.from, ch.to)?;
        }
    }
    Ok(())
}
fn change_of(stmt: *mut c_void, relid: u32) -> Result<Option<SiftNameChange>, SiftError> {
    unsafe {
        let (st_i0, st_p1, st_p2, st_p3, st_u1) = {
            let mut st_i0 = Default::default();
            let mut st_p1 = Default::default();
            let mut st_p2 = Default::default();
            let mut st_p3 = Default::default();
            let mut st_u1 = Default::default();
            host_result!(access::sift_cm_names_change_info(
                stmt,
                u64::from(relid),
                &mut st_i0,
                &mut st_p1,
                &mut st_p2,
                &mut st_p3,
                &mut st_u1
            ))
            .map(|()| (st_i0, st_p1, st_p2, st_p3, st_u1))
        }?;
        let schema = st_p1.cast::<c_char>();
        let mut ch = SiftNameChange {
            kind: SiftNameKind::Column,
            relid,
            from_schema: schema,
            from: ptr::null(),
            to_schema: schema,
            to: ptr::null(),
        };
        match st_i0 {
            2..=4 => {
                ch.kind = match st_i0 {
                    2 => SiftNameKind::Column,
                    3 => SiftNameKind::Table,
                    _ => {
                        ch.relid = st_u1 as u32;
                        SiftNameKind::Index
                    }
                };
                ch.from = st_p2.cast();
                ch.to = st_p3.cast();
            }
            5 => {
                let (mut bschema, mut bname) = (ptr::null_mut(), ptr::null_mut());
                if !sift_rs_names_before_get(relid, &mut bschema, &mut bname) {
                    return Err(SiftError::invariant(format!(
                        "sift: the schema of table {relid} before SET SCHEMA is not known"
                    )));
                }
                ch.kind = SiftNameKind::Table;
                ch.from_schema = bschema;
                ch.from = bname;
                ch.to = bname;
                ch.to_schema = st_p3.cast();
            }
            _ => return Ok(None),
        }
        Ok(Some(ch))
    }
}
pub unsafe fn sift_rs_col_names_before(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut c_p1, mut c_p2) = (ptr::null_mut(), ptr::null_mut());
        let mut c_u0 = 0u64;
        (host_result!(access::sift_cm_names_before_ddl(
            fcinfo.cast(),
            &mut c_u0,
            &mut c_p1,
            &mut c_p2
        )))?;
        sift_rs_names_before_clear();
        let relid = c_u0 as u32;
        if relid != 0 {
            sift_rs_names_before_set(relid, c_p1.cast(), c_p2.cast());
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_col_names_follow_ddl(
    stmt: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut st_i0 = 0i64;
            let (mut st_p1, mut st_p2, mut st_p3) =
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            let mut st_u1 = 0u64;
            host_result!(access::sift_cm_names_change_info(
                stmt, 0, &mut st_i0, &mut st_p1, &mut st_p2, &mut st_p3, &mut st_u1
            ))?;
            if st_i0 == 1 {
                let ch = SiftNameChange {
                    kind: SiftNameKind::Schema,
                    relid: 0,
                    from_schema: st_p2.cast(),
                    from: ptr::null(),
                    to_schema: st_p3.cast(),
                    to: ptr::null(),
                };
                follow_references(&ch)?;
                follow_table_options(&ch)?;
                if catalog_exists(c"projections")? {
                    update_text_text(SQL_SCHEMA_PROJECTIONS, ch.from_schema, ch.to_schema)?;
                }
                return Ok(());
            }
            let relids = spi_oids(
                SQL_DDL_COMMANDS,
                c"sift: pg_event_trigger_ddl_commands failed",
            )?;
            for relid in relids {
                let Some(ch) = change_of(stmt, relid)? else {
                    return Ok(());
                };
                if ch.kind == SiftNameKind::Column {
                    let (mut inh_i1, mut inh_p0) = (0i64, ptr::null_mut());
                    host_result!(access::sift_cm_names_inheritors(
                        u64::from(relid),
                        &mut inh_p0,
                        &mut inh_i1
                    ))?;
                    let nc = inh_i1.max(0) as usize;
                    let children =
                        (crate::guard::opt_slice::<'_, _>(inh_p0.cast::<u32>(), nc)).to_vec();
                    for child in children {
                        let mut cc = ch;
                        cc.relid = child;
                        let attno = crate::pg_prim::sift_cpg_get_attnum(child, ch.to);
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
                                ch.from_schema.cast_mut().cast(),
                                ch.from.cast_mut().cast(),
                                ch.to_schema.cast_mut().cast(),
                                ch.to.cast_mut().cast(),
                                &mut q_p4,
                                &mut q_p5
                            ))?;
                            update_oid_text_text(
                                SQL_TABLE_PROJECTIONS,
                                ch.relid,
                                q_p4.cast(),
                                q_p5.cast(),
                            )?;
                        }
                    }
                    follow_references(&ch)?;
                    follow_table_options(&ch)?;
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
