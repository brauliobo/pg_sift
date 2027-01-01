//! The columns that the source of a scope plan stores, and those that hold a key of a document.
use crate::hooks::sift_col_rel;
use crate::plan::abi::rewrite::CSiftAggRel;
use crate::plan::abi::scope::ScopePlan;
use crate::plan::qual::jsonb::{eval, rel_leaves_schema};
use core::ffi::CStr;
use core::ptr;
use sift_abi::ffi::CSiftColDef;
use sift_host::SiftError;
use sift_pg_agg_exec::abi::win_topn::{CSiftJsonbOps, CSiftStoreSchema};
use sift_pg_agg_exec::unnest::leaf::CSiftColSchema;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::guard;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_sys::pg::{Node, String as PgString};

#[derive(Clone, Copy, Debug)]
pub struct DocumentLeaf<'p> {
    pub attno: i32,
    pub leaf: i32,
    pub typid: u32,
    pub store: u32,
    /// The key of the map that holds the value.
    pub member: Option<&'p CStr>,
}

/// The path of a column in its document, or the empty string.
pub fn column_path(column: &CSiftColDef) -> &str {
    // SAFETY: the path of a column is null or ends with a zero byte, and lives as long as the column.
    unsafe { sift_pg_base::guard::cstr_or_empty(column.path) }
}

fn columns_of<'p>(schema: *const CSiftColSchema) -> &'p [CSiftColDef] {
    // SAFETY: a store keeps the schema of a relation while the relation is planned.
    unsafe { schema.as_ref().map_or(&[], CSiftColSchema::cols) }
}

impl<'p> ScopePlan<'p> {
    pub fn documents(&self) -> Option<&'p CSiftJsonbOps> {
        // SAFETY: the operations of a store are static.
        self.ops.and_then(|ops| unsafe { ops.jsonb.as_ref() })
    }

    pub fn table_schema(&self, oid: u32) -> Result<Option<CSiftStoreSchema>, SiftError> {
        let Some(read) = self.ops.and_then(|ops| ops.schema) else {
            return Ok(None);
        };
        let mut schema = CSiftStoreSchema::default();
        let into = &raw mut schema;
        // SAFETY: `into` takes the schema of the table.
        Ok(guard(|| unsafe { read(oid, true, into) })?.then_some(schema))
    }

    fn index_schema(&self) -> Result<*const CSiftColRel, SiftError> {
        let index = self.base_relation()?.as_ptr();
        // SAFETY: the plan holds its index open.
        Ok(guard(|| unsafe { sift_col_rel(index).cast_const().cast() })?)
    }

    pub fn columns(&self) -> Result<&'p [CSiftColDef], SiftError> {
        if self.index.is_none() {
            return Ok(self.table_schema(self.spec.relid)?.map_or(&[], |schema| columns_of(schema.leaves.cast())));
        }
        // SAFETY: the store describes an open index of its own.
        Ok(columns_of(unsafe { (*self.index_schema()?).schema.cast_const().cast() }))
    }

    /// The column that holds what `expr` reads of a document. With `maps`, also one member of a map.
    pub fn document_leaf(
        &self,
        expr: *const sift_abi::PgNode,
        maps: bool,
    ) -> Result<Option<DocumentLeaf<'p>>, SiftError> {
        let Some(documents) = self.documents().filter(|documents| documents.exact_values) else {
            return Ok(None);
        };
        let mut rel = CSiftAggRel {
            relid: self.fact.relid(),
            reloid: self.spec.relid,
            index: self.index.map_or(ptr::null_mut(), |index| index.as_ptr().cast()),
            colrel: ptr::null(),
            table: ptr::null(),
            ops: self.ops.map_or(ptr::null(), |ops| ptr::from_ref(ops).cast()),
            notnull: ptr::null(),
            numeric_paths: true,
            int_casts: documents.int_casts,
        };
        let schema = if self.index.is_none() { self.table_schema(self.spec.relid)? } else { None };
        match &schema {
            Some(schema) => rel.table = ptr::from_ref(schema).cast(),
            None if self.index.is_some() => rel.colrel = self.index_schema()?.cast(),
            None => return Ok(None),
        }
        let rel = Some(&rel);
        let expr = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(expr) };
        let (column, keys) = match eval::bind_json_column(6, rel, expr)? {
            Some(column) => (column, ptr::null_mut()),
            None if maps => match eval::json_map_member(rel, expr)? {
                Some((col, path)) => (col, sift_pg_base::pg::borrow::PgRefOpt::as_ptr(path)),
                None => return Ok(None),
            },
            None => return Ok(None),
        };
        let columns = columns_of(rel_leaves_schema(rel)?.map_or(ptr::null(), ptr::from_ref));
        let Some(stored) = columns.get(column.jleaf as usize - 1) else {
            return Err(SiftError::invariant("a document has no such column"));
        };
        // SAFETY: the keys are a list of the planner.
        let keys: PgListRef<'p, Node> = unsafe { PgListRef::from_raw(keys.cast()) };
        let member = keys.iter().last().filter(|_| stored.parent >= 0).and_then(|key| key?.cast::<PgString>());
        Ok(Some(DocumentLeaf {
            attno: column.attno,
            leaf: column.jleaf,
            typid: column.typid,
            store: stored.store.into(),
            member: member.and_then(PgRef::<PgString>::sval),
        }))
    }
}
