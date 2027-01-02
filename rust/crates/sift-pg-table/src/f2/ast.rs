use crate::common::cstr_str;
use crate::types::rd_at;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::Node;
unsafe extern "C" {
    static default_table_access_method: *const c_char;
}
#[inline]
fn node_field<T: Copy>(node: PgRef<'_, Node>, offset: usize) -> T {
    // SAFETY: `node` is a valid PostgreSQL `Node` of the expected tag for `offset`.
    unsafe { rd_at(node.as_ptr(), offset) }
}
#[derive(Debug, Default)]
pub struct DropIndex {
    pub objects: *mut sift_abi::PgList,
    pub eligible: u64,
    pub concurrent: u64,
}
pub fn drop_index(node: PgRef<'_, Node>) -> Result<DropIndex, SiftError> {
    unsafe {
        let mut output: DropIndex = Default::default();
        let n = node.as_ptr();
        let objects: *mut sift_abi::PgList = rd_at(n, pg_layout().drop_objects);
        let rtype: c_int = rd_at(n, pg_layout().drop_type);
        let behav: c_int = rd_at(n, pg_layout().drop_behavior);
        let conc: bool = rd_at(n, pg_layout().drop_concurrent);
        let len = if objects.is_null() { 0 } else { rd_at::<c_int>(objects, pg_layout().list_length) };
        output.concurrent = u64::from(conc);
        output.objects = objects;
        output.eligible =
            u64::from(rtype == pg_layout().object_index && (!conc || (behav == pg_layout().drop_restrict && len == 1)));
        Ok(output)
    }
}
pub fn alter_commands(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    Ok(node_field::<usize>(node, pg_layout().alter_cmds) as u64)
}
#[derive(Debug, Default)]
pub struct AlterCommand {
    pub definition: *mut sift_abi::PgList,
    pub name: *mut core::ffi::c_char,
    pub partition: *mut c_void,
    pub kind: u64,
    pub is_sift: u64,
}
pub fn alter_command(node: PgRef<'_, Node>) -> Result<AlterCommand, SiftError> {
    unsafe {
        let mut output: AlterCommand = Default::default();
        let n = node.as_ptr();
        let st: c_int = rd_at(n, pg_layout().cmd_type);
        let nm: *const c_char = rd_at(n, pg_layout().cmd_name);
        let def: *mut sift_abi::PgList = rd_at(n, pg_layout().cmd_def);
        let eff = if !nm.is_null() { nm } else { default_table_access_method };
        output.is_sift = u64::from(st == pg_layout().at_setaccessmethod && cstr_str(eff) == "sift_table");
        output.definition = def;
        output.name = nm as *mut _;
        output.partition =
            if st == pg_layout().at_attachpartition { rd_at(def, pg_layout().partition_name) } else { ptr::null_mut() };
        let layout = pg_layout();
        output.kind = [
            layout.at_addcolumn,
            layout.at_dropcolumn,
            layout.at_altercolumntype,
            layout.at_dropnotnull,
            layout.at_dropconstraint,
            layout.at_setreloptions,
            layout.at_resetreloptions,
            layout.at_setaccessmethod,
            layout.at_attachpartition,
        ]
        .iter()
        .position(|&kind| kind == st)
        .map_or(0, |i| i as u64 + 1);
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct IndexStmt {
    pub relation: *mut sift_abi::HostRel,
    pub name: *mut core::ffi::c_char,
    pub brin: u64,
    pub oid: u64,
    pub inherit: u64,
}
pub fn index_stmt(node: PgRef<'_, Node>) -> Result<IndexStmt, SiftError> {
    unsafe {
        let mut output: IndexStmt = Default::default();
        let n = node.as_ptr();
        let rel: *mut sift_abi::HostRel = rd_at(n, pg_layout().index_relation);
        let am: *const c_char = rd_at(n, pg_layout().index_method);
        let brin = !am.is_null() && cstr_str(am) == "brin";
        output.relation = rel.cast();
        output.name = rd_at(rel, pg_layout().range_name);
        output.inherit = u64::from(rd_at::<bool>(rel, pg_layout().range_inh));
        output.oid = if brin {
            match crate::f2::pg::range_oid(rel.cast()).map(|value| value as u64) {
                Ok(v) => v,
                Err(e) => return Err(e),
            }
        } else {
            0
        };
        output.brin = u64::from(brin);
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct AlterStmt {
    pub lock: i64,
    pub relation: *mut sift_abi::HostRel,
    pub name: *mut core::ffi::c_char,
    pub commands: *mut sift_abi::PgList,
    pub is_table: u64,
    pub inherit: u64,
}
pub fn alter_stmt(node: PgRef<'_, Node>) -> Result<AlterStmt, SiftError> {
    unsafe {
        let mut output: AlterStmt = Default::default();
        let n = node.as_ptr();
        let rel: *mut sift_abi::HostRel = rd_at(n, pg_layout().alter_relation);
        let cmds: *mut sift_abi::PgList = rd_at(n, pg_layout().alter_cmds);
        let is_tbl = rd_at::<c_int>(n, pg_layout().alter_type) == pg_layout().object_table;
        let lock = if is_tbl {
            match crate::f2::pg::alter_lock(n.cast()) {
                Ok(r) => i64::from(r),
                Err(e) => return Err(e),
            }
        } else {
            8
        };
        output.inherit = u64::from(rd_at::<bool>(rel, pg_layout().range_inh));
        output.relation = rel.cast();
        output.name = rd_at(rel, pg_layout().range_name);
        output.commands = cmds;
        output.lock = lock;
        output.is_table = u64::from(is_tbl);
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct SchemaStmt {
    pub relation: *mut sift_abi::HostRel,
    pub is_table: u64,
    pub inherit: u64,
}
pub fn schema_stmt(node: PgRef<'_, Node>) -> Result<SchemaStmt, SiftError> {
    unsafe {
        let mut output: SchemaStmt = Default::default();
        let n = node.as_ptr();
        let rel: *mut sift_abi::HostRel = rd_at(n, pg_layout().schema_relation);
        output.inherit = u64::from(!rel.is_null() && rd_at::<bool>(rel, pg_layout().range_inh));
        output.relation = rel.cast();
        output.is_table = u64::from(rd_at::<c_int>(n, pg_layout().schema_type) == pg_layout().object_table);
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct ReindexStmt {
    pub params: *mut sift_abi::PgList,
    pub other: u64,
}
pub fn reindex_stmt(node: PgRef<'_, Node>) -> Result<ReindexStmt, SiftError> {
    let layout = pg_layout();
    Ok(ReindexStmt {
        params: node_field(node, layout.reindex_params),
        other: u64::from(node_field::<c_int>(node, layout.reindex_kind) != layout.reindex_object_index),
    })
}
#[derive(Debug, Default)]
pub struct DropStmt {
    pub is_index: u64,
    pub immediate: u64,
}
pub fn drop_stmt(node: PgRef<'_, Node>) -> Result<DropStmt, SiftError> {
    let layout = pg_layout();
    let conc: bool = node_field(node, layout.drop_concurrent);
    Ok(DropStmt {
        immediate: u64::from(!conc),
        is_index: u64::from(conc && node_field::<c_int>(node, layout.drop_type) == layout.object_index),
    })
}
pub fn vacuum_options(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    Ok(node_field::<usize>(node, pg_layout().vacuum_options) as u64)
}
pub fn discard_all(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    let layout = pg_layout();
    Ok(u64::from(node_field::<c_int>(node, layout.discard_target) == layout.discard_all))
}
pub fn create_partition(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    let layout = pg_layout();
    let pb: *mut c_void = node_field(node, layout.create_bound);
    Ok(if pb.is_null() { 0 } else { node_field::<usize>(node, layout.create_relation) as u64 })
}
pub fn def_name(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    Ok(node_field::<usize>(node, pg_layout().def_name) as u64)
}
pub fn alter_relation(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    Ok(node_field::<usize>(node, pg_layout().alter_relation) as u64)
}
pub fn rename_index(node: PgRef<'_, Node>) -> Result<u64, SiftError> {
    let layout = pg_layout();
    if node_field::<c_int>(node, layout.rename_type) != layout.object_index {
        return Ok(0);
    }
    let rel: *mut sift_abi::HostRel = node_field(node, layout.rename_relation);
    crate::f2::pg::range_oid(rel.cast()).map(u64::from)
}
#[derive(Debug, Default)]
pub struct IndexFlags {
    pub flags: u64,
    pub am: u64,
}
pub fn index_flags(node: PgRef<'_, Node>) -> Result<IndexFlags, SiftError> {
    unsafe {
        let mut output: IndexFlags = Default::default();
        {
            let n = node.as_ptr();
            let rel: *mut sift_abi::HostRel = rd_at(n, pg_layout().index_relation);
            let am: *mut c_void = rd_at(n, pg_layout().index_method);
            let conc = rd_at::<bool>(n, pg_layout().index_stmt_concurrent);
            let inh = rd_at::<bool>(rel, pg_layout().range_inh);
            crate::f2::pg::index_am_oid(am.cast()).map(|value| value as u64).map(|oid| {
                output.am = oid;
                output.flags = (if conc { 4 } else { 0 }) | (if inh { 8 } else { 0 });
            })
        }?;
        Ok(output)
    }
}
