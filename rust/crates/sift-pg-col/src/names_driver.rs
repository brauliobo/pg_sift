//! Rust DDL name-tracking orchestration (replaces `follow_ddl`, `follow_column`,
//! `follow_attribute`, `follow_references`, `follow_table_options`, `follow_catalogs_column`,
//! `change_of`, and `sift_col_names_before` in `src/host_pg/col_names.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::{
    host::sys::sift_names_renamed_option, host::sys::sift_names_renamed_options,
    host::types::SiftNameChange, host::types::SiftNameKind,
};
use crate::{
    host::sys::sift_rs_names_before_clear, host::sys::sift_rs_names_before_get,
    host::sys::sift_rs_names_before_set,
};
use crate::{pg_prim::CpgCall, pg_prim::cpg_call};

#[allow(unused_imports)]
use crate::abi::consts::LOCK_ACCESS_SHARE;
#[allow(unused_imports)]
use crate::abi::consts::LOCK_NO;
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

use crate::names_host::sift_cpg_names_op;

fn nm_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_names_op, op, c)
}

fn spi_oids(sql: &CStr, err_msg: &CStr) -> Result<Vec<u32>, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = sql.as_ptr().cast_mut().cast();
    c.p[1] = err_msg.as_ptr().cast_mut().cast();
    nm_op(8, &mut c)?;
    let n = c.i[0].max(0) as usize;
    // SAFETY: `c.p[2]` holds `n` OIDs allocated by op 8.
    let sl = unsafe { crate::guard::opt_slice::<'_, _>(c.p[2].cast::<u32>(), n) };
    Ok(sl.to_vec())
}

fn catalog_exists(name: &CStr) -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = name.as_ptr().cast_mut().cast();
    nm_op(10, &mut c)?;
    Ok(c.b[0])
}

fn update_oid_text_text(
    sql: &CStr,
    relid: u32,
    a: *const c_char,
    b: *const c_char,
) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.u[0] = u64::from(relid);
    c.p[0] = sql.as_ptr().cast_mut().cast();
    c.p[1] = a.cast_mut().cast();
    c.p[2] = b.cast_mut().cast();
    nm_op(11, &mut c)
}

fn update_text_oid_text(
    sql: &CStr,
    a: *const c_char,
    relid: u32,
    b: *const c_char,
) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.u[0] = u64::from(relid);
    c.p[0] = sql.as_ptr().cast_mut().cast();
    c.p[1] = a.cast_mut().cast();
    c.p[2] = b.cast_mut().cast();
    nm_op(11, &mut c)
}

fn update_text_text(sql: &CStr, a: *const c_char, b: *const c_char) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = sql.as_ptr().cast_mut().cast();
    c.p[1] = a.cast_mut().cast();
    c.p[2] = b.cast_mut().cast();
    nm_op(11, &mut c)
}

fn open_rel(is_index: bool, oid: u32, lock: i64) -> Result<*mut c_void, SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = if is_index { 2 } else { 0 };
    c.u[0] = u64::from(oid);
    c.i[1] = lock;
    nm_op(13, &mut c)?;
    Ok(c.p[0])
}

fn close_rel(is_index: bool, rel: *mut c_void, lock: i64) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = if is_index { 3 } else { 1 };
    c.p[0] = rel;
    c.i[1] = lock;
    nm_op(13, &mut c)
}

fn cci() -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    nm_op(13, &mut c)
}

fn set_options(index: *mut c_void, renamed: *mut c_void) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = index;
    c.p[1] = renamed;
    nm_op(15, &mut c)
}

fn capture_derived(heap: *mut c_void, index: *mut c_void) -> Result<Option<(u32, u32)>, SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = heap;
    c.p[1] = index;
    nm_op(15, &mut c)?;
    Ok(c.b[0].then_some((c.u[0] as u32, c.u[1] as u32)))
}

fn rekey_derived(
    heap: *mut c_void,
    index: *mut c_void,
    bhash: u32,
    shash: u32,
) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = heap;
    c.p[1] = index;
    c.u[0] = u64::from(bhash);
    c.u[1] = u64::from(shash);
    nm_op(15, &mut c)
}

fn follow_attribute(indexoid: u32, pos: i32, ch: &SiftNameChange) -> Result<(), SiftError> {
    let index = open_rel(true, indexoid, LOCK_ACCESS_EXCLUSIVE)?;
    let mut info = CpgCall::default();
    info.i[0] = 2;
    info.p[0] = index;
    nm_op(14, &mut info)?;
    let built = info.b[0];
    // SAFETY: `index` is an open Relation and `ch` is valid.
    let renamed = unsafe { sift_names_renamed_options(index, ch) };
    close_rel(true, index, LOCK_NO)?;

    let mut ren = CpgCall::default();
    ren.u[0] = u64::from(indexoid);
    ren.i[0] = i64::from(pos);
    ren.p[0] = ch.to.cast_mut().cast();
    nm_op(17, &mut ren)?;

    let index2 = open_rel(true, indexoid, LOCK_ACCESS_SHARE)?;
    set_options(index2, renamed)?;
    if built {
        let mut rk = CpgCall::default();
        rk.i[0] = 3;
        rk.p[0] = index2;
        rk.i[1] = i64::from(pos + 1);
        rk.p[1] = ch.from.cast_mut().cast();
        rk.p[2] = ch.to.cast_mut().cast();
        nm_op(15, &mut rk)?;
    }
    cci()?;
    close_rel(true, index2, LOCK_NO)
}

fn follow_column(heapoid: u32, attno: i16, ch: &SiftNameChange) -> Result<(), SiftError> {
    let heap = open_rel(false, heapoid, LOCK_NO)?;
    let mut idx_list = CpgCall::default();
    idx_list.i[0] = 0;
    idx_list.p[0] = heap;
    nm_op(14, &mut idx_list)?;
    let colam = idx_list.u[0] as u32;
    let n = idx_list.i[1].max(0) as usize;
    // SAFETY: `idx_list.p[1]` holds `n` index OIDs.
    let indexes =
        unsafe { crate::guard::opt_slice::<'_, _>(idx_list.p[1].cast::<u32>(), n) }.to_vec();

    let mut derived: Vec<(u32, u32, u32)> = Vec::new();
    for &indexoid in &indexes {
        let mut am = CpgCall::default();
        am.i[0] = 1;
        am.u[0] = u64::from(indexoid);
        nm_op(14, &mut am)?;
        if !am.b[0] {
            continue;
        }
        let index = open_rel(true, indexoid, LOCK_SHARE_UPDATE_EXCLUSIVE)?;
        if let Some((bhash, shash)) = capture_derived(heap, index)? {
            derived.push((indexoid, bhash, shash));
        }
        // SAFETY: `index` is open and `ch` is valid.
        let renamed = unsafe { sift_names_renamed_options(index, ch) };
        if !renamed.is_null() {
            set_options(index, renamed)?;
        }
        close_rel(true, index, LOCK_NO)?;
    }
    for &indexoid in &indexes {
        let mut am = CpgCall::default();
        am.i[0] = 1;
        am.u[0] = u64::from(indexoid);
        nm_op(14, &mut am)?;
        if (am.u[1] as u32) != colam {
            continue;
        }
        let mut pc = CpgCall::default();
        pc.u[0] = u64::from(indexoid);
        pc.i[0] = i64::from(attno);
        pc.p[0] = ch.to.cast_mut().cast();
        nm_op(16, &mut pc)?;
        let np = pc.i[1].max(0) as usize;
        // SAFETY: `pc.p[1]` holds `np` positions.
        let positions =
            unsafe { crate::guard::opt_slice::<'_, _>(pc.p[1].cast::<c_int>(), np) }.to_vec();
        for pos in positions {
            follow_attribute(indexoid, pos, ch)?;
        }
    }
    if !derived.is_empty() {
        cci()?;
        for (oid, bhash, shash) in derived {
            let index = open_rel(true, oid, LOCK_NO)?;
            rekey_derived(heap, index, bhash, shash)?;
            close_rel(true, index, LOCK_NO)?;
        }
    }
    close_rel(false, heap, LOCK_NO)
}

fn follow_references(ch: &SiftNameChange) -> Result<(), SiftError> {
    let oids = spi_oids(SQL_REFERRING_INDEXES, c"sift: referring indexes failed")?;
    for indexoid in oids {
        let index = open_rel(true, indexoid, LOCK_ACCESS_SHARE)?;
        // SAFETY: `index` is open and `ch` is valid.
        let named = !unsafe { sift_names_renamed_options(index, ch) }.is_null();
        close_rel(true, index, LOCK_ACCESS_SHARE)?;
        if !named {
            continue;
        }
        let mut index = open_rel(true, indexoid, LOCK_SHARE_UPDATE_EXCLUSIVE)?;
        // SAFETY: `index` is open and `ch` is valid.
        let renamed = unsafe { sift_names_renamed_options(index, ch) };
        if !renamed.is_null() {
            let mut info = CpgCall::default();
            info.i[0] = 3;
            info.p[0] = index;
            nm_op(14, &mut info)?;
            let mut heap = ptr::null_mut();
            let mut identity = None;
            if info.b[0] {
                heap = open_rel(false, info.u[0] as u32, LOCK_ACCESS_SHARE)?;
                identity = capture_derived(heap, index)?;
            }
            set_options(index, renamed)?;
            if let Some((bhash, shash)) = identity {
                cci()?;
                close_rel(true, index, LOCK_NO)?;
                index = open_rel(true, indexoid, LOCK_NO)?;
                rekey_derived(heap, index, bhash, shash)?;
            }
            if !heap.is_null() {
                close_rel(false, heap, LOCK_ACCESS_SHARE)?;
            }
        }
        close_rel(true, index, LOCK_NO)?;
    }
    Ok(())
}

fn follow_table_options(ch: &SiftNameChange) -> Result<(), SiftError> {
    if !catalog_exists(c"table_option_values")? {
        return Ok(());
    }
    let mut c = CpgCall::default();
    nm_op(9, &mut c)?;
    let n = c.i[0].max(0) as usize;
    // SAFETY: op 9 returned parallel arrays of length `n`.
    let (rels, names, vals) = unsafe {
        (
            crate::guard::opt_slice::<'_, _>(c.p[0].cast::<u32>(), n).to_vec(),
            crate::guard::opt_slice::<'_, _>(c.p[1].cast::<*const c_char>(), n).to_vec(),
            crate::guard::opt_slice::<'_, _>(c.p[2].cast::<*const c_char>(), n).to_vec(),
        )
    };
    for i in 0..n {
        // SAFETY: `names[i]`, `vals[i]`, and `ch` are valid C strings/pointers.
        let text = unsafe { sift_names_renamed_option(names[i], vals[i], rels[i], ch) };
        if !text.is_null() {
            update_text_oid_text(SQL_TABLE_OPT_UPDATE, text, rels[i], names[i])?;
        }
    }
    Ok(())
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
    let mut st = CpgCall::default();
    st.p[0] = stmt;
    st.u[0] = u64::from(relid);
    nm_op(6, &mut st)?;
    let schema = st.p[1].cast::<c_char>();
    let mut ch = SiftNameChange {
        kind: SiftNameKind::Column,
        relid,
        from_schema: schema,
        from: ptr::null(),
        to_schema: schema,
        to: ptr::null(),
    };
    match st.i[0] {
        2..=4 => {
            ch.kind = match st.i[0] {
                2 => SiftNameKind::Column,
                3 => SiftNameKind::Table,
                _ => {
                    ch.relid = st.u[1] as u32;
                    SiftNameKind::Index
                }
            };
            ch.from = st.p[2].cast();
            ch.to = st.p[3].cast();
        }
        5 => {
            let mut bschema: *mut c_char = ptr::null_mut();
            let mut bname: *mut c_char = ptr::null_mut();
            // SAFETY: reads pre-SET SCHEMA state into `CurrentMemoryContext`.
            if !unsafe { sift_rs_names_before_get(relid, &mut bschema, &mut bname) } {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "sift: the schema of table {relid} before SET SCHEMA is not known"
                    ),
                });
            }
            ch.kind = SiftNameKind::Table;
            ch.from_schema = bschema;
            ch.from = bname;
            ch.to = bname;
            ch.to_schema = st.p[3].cast();
        }
        _ => return Ok(None),
    }
    Ok(Some(ch))
}

/// Rust entrypoint for `sift_col_names_before` event trigger.
///
/// # Safety
/// `fcinfo` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_names_before(
    fcinfo: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = fcinfo;
        nm_op(5, &mut c)?;
        sift_rs_names_before_clear();
        let relid = c.u[0] as u32;
        if relid != 0 {
            // SAFETY: `c.p[1]` and `c.p[2]` are valid NUL-terminated strings from op 5.
            unsafe { sift_rs_names_before_set(relid, c.p[1].cast(), c.p[2].cast()) };
        }
        Ok(())
    })
}

/// Rust entrypoint for `follow_ddl` inside `sift_col_names_follow`.
///
/// # Safety
/// `stmt` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_names_follow_ddl(
    stmt: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut st = CpgCall::default();
        st.p[0] = stmt;
        st.u[0] = 0;
        nm_op(6, &mut st)?;
        if st.i[0] == 1 {
            let ch = SiftNameChange {
                kind: SiftNameKind::Schema,
                relid: 0,
                from_schema: st.p[2].cast(),
                from: ptr::null(),
                to_schema: st.p[3].cast(),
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
                let mut inh = CpgCall::default();
                inh.i[0] = 0;
                inh.u[0] = u64::from(relid);
                nm_op(12, &mut inh)?;
                let nc = inh.i[1].max(0) as usize;
                // SAFETY: `inh.p[0]` holds `nc` child OIDs.
                let children =
                    unsafe { crate::guard::opt_slice::<'_, _>(inh.p[0].cast::<u32>(), nc) }
                        .to_vec();
                for child in children {
                    let mut cc = ch;
                    cc.relid = child;
                    let mut att = CpgCall::default();
                    att.i[0] = 1;
                    att.u[0] = u64::from(child);
                    att.p[0] = ch.to.cast_mut().cast();
                    nm_op(12, &mut att)?;
                    follow_column(child, att.i[1] as i16, &cc)?;
                    follow_table_options(&cc)?;
                    follow_catalogs_column(child, &cc)?;
                    follow_references(&cc)?;
                }
            } else {
                if ch.kind == SiftNameKind::Table {
                    let mut ks = CpgCall::default();
                    ks.i[0] = 4;
                    ks.u[0] = u64::from(ch.relid);
                    nm_op(15, &mut ks)?;
                    if catalog_exists(c"projections")? {
                        let mut q = CpgCall::default();
                        q.i[0] = 2;
                        q.p[0] = ch.from_schema.cast_mut().cast();
                        q.p[1] = ch.from.cast_mut().cast();
                        q.p[2] = ch.to_schema.cast_mut().cast();
                        q.p[3] = ch.to.cast_mut().cast();
                        nm_op(12, &mut q)?;
                        update_oid_text_text(
                            SQL_TABLE_PROJECTIONS,
                            ch.relid,
                            q.p[4].cast(),
                            q.p[5].cast(),
                        )?;
                    }
                }
                follow_references(&ch)?;
                follow_table_options(&ch)?;
            }
        }
        Ok(())
    })
}
