//! The store and the open relations that a scope plan reads.
use crate::hooks::{sift_derived_plan_base_oid, sift_store_ops_may_own, store_ops_for_oid};
use crate::plan::abi::scope::ScopePlan;
use crate::plan::consts::{AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE};
use crate::plan::cost::scope::sift_rs_scope_readiness_refusal;
use crate::plan::host::pg as host;
use crate::plan::pb::backend::query::catalog_oids;
use crate::plan::pb::refuse::{arm_candidate_refused_rs, arms_noted};
use crate::plan::rewrites::partition::index_as_parent;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, PgNode};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, TableRel, guard};
use sift_pg_sys::pg::{
    ActiveSnapshotSet, GetActiveSnapshot, IndexOptInfo, Node, NullTest, NullTestType, RelOptInfo, Var,
};

type Index<'p> = PgRef<'p, IndexOptInfo>;

const READ: LockMode = LockMode::ACCESS_SHARE;

fn refused(index: Index<'_>, why: u32) -> Result<bool, SiftError> {
    if arms_noted() {
        let name = host::relation_name(u64::from(index.indexoid()))?;
        // SAFETY: the name of a relation is null or ends with a zero byte.
        let name = unsafe { crate::plan::pb::cstr_opt(name.cast()) };
        arm_candidate_refused_rs("sift_scope", index.indexoid(), index.relam(), -1, -1.0, -1.0, why, name, false)?;
    }
    Ok(false)
}

fn proven(index: Index<'_>) -> bool {
    index.indpred().is_empty() || index.pred_ok()
}

fn is_null_column(clause: Option<PgRef<'_, Node>>) -> bool {
    clause.and_then(|clause| clause.cast::<NullTest>()).is_some_and(|test| {
        test.nulltesttype() == NullTestType::IS_NULL
            && !test.argisrow()
            && test.arg().is_some_and(|arg| arg.cast::<Var>().is_some())
    })
}

#[derive(Debug)]
pub struct OpenScopeRelations {
    summary: Option<OpenRel<IndexRel>>,
    base: OpenRel,
}

impl<'p> ScopePlan<'p> {
    fn source(&self) -> Result<&OpenScopeRelations, SiftError> {
        self.opened.as_deref().ok_or_else(|| SiftError::invariant("scope source is not open"))
    }

    pub fn base_relation(&self) -> Result<&HostRel, SiftError> {
        Ok(&self.source()?.base)
    }

    pub fn owner(&self) -> Result<&HostRel, SiftError> {
        let source = self.source()?;
        Ok(match &source.summary {
            Some(index) => index,
            None => &source.base,
        })
    }

    pub fn ring_col(&self, col: i32) -> Result<bool, SiftError> {
        let Some(ring) = self.scope.ring_col else { return Ok(false) };
        let rel = self.base_relation()?.as_ptr();
        Ok(guard(|| unsafe { ring(rel, col) })?)
    }

    /// The store operations as the host functions take them; null when no store is bound.
    pub fn store_node(&self) -> *mut PgNode {
        self.ops.map_or(ptr::null_mut(), |ops| ptr::from_ref(ops).cast_mut().cast())
    }

    /// The table that is read: one partition, or the table of the query.
    pub fn table(&self) -> PgRef<'p, RelOptInfo> {
        self.leaf.unwrap_or(self.fact)
    }

    pub fn has_exec(&self) -> bool {
        !self.scope.exec.is_null()
    }

    /// Whether the scopes find keys of type `key` by values of type `typid`.
    pub fn finds_key(&self, key: u32, typid: u32) -> Result<bool, SiftError> {
        // SAFETY: the function takes any two types.
        Ok(self.scope.key_codes.map_or(Ok(false), |known| guard(|| unsafe { known(key, typid) }))?)
    }

    /// Whether scope `ord` leaves out the rows in which `column` is not null.
    pub fn excludes(&self, column: c_int) -> Result<bool, SiftError> {
        // SAFETY: `open` has opened the relation.
        let base = self.base_relation()?.as_ptr();
        Ok(self.scope.excl_ok.map_or(Ok(false), |ok| guard(|| unsafe { ok(base, self.spec.ord, column) }))?)
    }

    pub fn read_layout(&mut self, ord: c_int) -> Result<bool, SiftError> {
        let layout = &raw mut self.layout;
        let source = self.source()?;
        let irel = source.base.as_ptr();
        let (base, derived) = (self.scope.layout, self.scope.derived_layout);
        // SAFETY: `open` has opened the relations, and `layout` takes what they hold.
        Ok(guard(|| unsafe {
            if let Some(summary) = &source.summary {
                derived.is_some_and(|read| read(irel, summary.as_ptr(), layout))
            } else {
                base.is_some_and(|read| read(irel, ord, layout))
            }
        })?)
    }

    fn table_oid(&self) -> Result<u32, SiftError> {
        let entry = self.root.rte(self.table().relid());
        entry.map(|entry| entry.relid()).ok_or_else(|| SiftError::invariant("a scope plan has no table"))
    }

    fn bind_store(&mut self, oid: u32, table: bool) -> Result<bool, SiftError> {
        // SAFETY: the function takes any relation, and the operations of a store are static.
        self.ops = unsafe { store_ops_for_oid(oid, table)?.cast::<CSiftStoreOps>().as_ref() };
        Ok(self.ops.is_some_and(|ops| ptr::eq(ops.scope.cast(), self.scope)))
    }

    fn readable(&self, rel: &HostRel) -> Result<bool, SiftError> {
        // SAFETY: the relation is open.
        Ok(guard(|| unsafe { (self.scope.readable)(rel.as_ptr()) })?)
    }

    /// Whether the table itself stores scopes that this server can read.
    pub fn table_usable(&mut self) -> Result<bool, SiftError> {
        let oid = self.table_oid()?;
        if !self.bind_store(oid, true)? {
            return Ok(false);
        }
        let table = OpenRel::<TableRel>::open(oid, READ)?;
        let ok = self.readable(&table)?;
        table.keep_lock();
        Ok(ok)
    }

    pub fn index_usable(&mut self, index: Index<'_>) -> Result<bool, SiftError> {
        if !(proven(index)
            && !index.hypothetical()
            && sift_store_ops_may_own(index.relam(), false)
            && self.bind_store(index.indexoid(), false)?
            && index.indpred().iter().all(is_null_column))
        {
            return Ok(false);
        }
        let rel = OpenRel::<IndexRel>::open(index.indexoid(), READ)?;
        let ok = self.readable(&rel)?;
        rel.keep_lock();
        Ok(ok)
    }

    /// Takes `index` of `rel` as the source of the plan. False when it holds no scopes that the query can read.
    pub fn take_index(&mut self, rel: PgRef<'p, RelOptInfo>, index: Index<'p>) -> Result<bool, SiftError> {
        if u64::from(index.relam()) == catalog_oids().scope_am {
            return self.take_summary(rel, index);
        }
        Ok(self.index_usable(index)? && self.select(Some(index), None)?)
    }

    fn take_summary(&mut self, rel: PgRef<'p, RelOptInfo>, summary: Index<'p>) -> Result<bool, SiftError> {
        let table_oid = self.table_oid()?;
        self.summary_index = None;
        if self.scope.derived_layout.is_none() || summary.hypothetical() {
            return Ok(false);
        }
        if !proven(summary) {
            return refused(summary, AGG_REFUSE_PREDICATE);
        }
        let table = OpenRel::<TableRel>::open(table_oid, READ)?;
        // SAFETY: the table is open.
        let base = guard(|| unsafe { sift_derived_plan_base_oid(table.as_ptr(), summary.indexoid()) })?;
        table.keep_lock();
        if base == 0 {
            return refused(summary, AGG_REFUSE_DETACHED);
        }
        let mut indexes = rel.indexlist().of::<IndexOptInfo>();
        let index = indexes.find(|index| index.indexoid() == base && proven(*index));
        if base != table_oid && index.is_none() {
            return refused(summary, AGG_REFUSE_PREDICATE);
        }
        if !self.bind_store(base, index.is_none())? {
            return Ok(false);
        }
        match sift_rs_scope_readiness_refusal(self.readiness(base, summary.indexoid())? as u8) {
            AGG_REFUSE_NONE => self.select(index, Some(summary)),
            why => refused(summary, why),
        }
    }

    fn readiness(&self, base: u32, summary: u32) -> Result<u32, SiftError> {
        let base = OpenRel::<HostRel>::open(base, READ)?;
        let derived = self.scope.derived_readiness;
        let summary = derived.map(|_| OpenRel::<IndexRel>::open(summary, READ)).transpose()?;
        let (base_rel, summary_rel) = (base.as_ptr(), summary.as_ref().map_or(ptr::null_mut(), |rel| rel.as_ptr()));
        // SAFETY: the relations are open, and the active snapshot stays active during the call.
        let readiness = guard(|| unsafe {
            let snapshot = if ActiveSnapshotSet() { GetActiveSnapshot().cast() } else { ptr::null_mut() };
            derived.map_or_else(
                || (self.scope.readiness)(base_rel, snapshot),
                |readiness| readiness(base_rel, summary_rel, snapshot),
            )
        })?;
        base.keep_lock();
        if let Some(summary) = summary {
            summary.keep_lock();
        }
        Ok(readiness)
    }

    /// `index` with the columns of the table of the query.
    fn on_fact(&self, index: Option<Index<'p>>) -> Result<Option<Index<'p>>, SiftError> {
        match (index, self.leaf) {
            (Some(index), Some(leaf)) => index_as_parent(self.root, leaf, self.fact.relid(), index),
            _ => Ok(index),
        }
    }

    fn select(&mut self, index: Option<Index<'p>>, summary: Option<Index<'p>>) -> Result<bool, SiftError> {
        self.summary_index = self.on_fact(summary)?;
        if self.summary_index.is_some() != summary.is_some() {
            return Ok(false);
        }
        self.leaf_index = index;
        self.index = self.on_fact(index)?;
        Ok(self.index.is_some() == index.is_some())
    }

    pub fn open(&mut self) -> Result<(), SiftError> {
        let oid = self.index.map_or_else(|| self.table_oid(), |index| Ok(index.indexoid()))?;
        if self.index.is_none()
            && self.table_opfamily.is_empty()
            && let Some(schema) = self.table_schema(oid)?
        {
            // SAFETY: store arrays use one-based attribute numbers and include slot zero.
            self.table_opfamily =
                unsafe { crate::guard::opt_slice(schema.att_opfamily, schema.natts.max(0) as usize + 1) };
        }
        let base = OpenRel::<HostRel>::open(oid, READ)?.locked_to_commit();
        let summary = self
            .summary_index
            .map(|index| OpenRel::<IndexRel>::open(index.indexoid(), READ).map(OpenRel::locked_to_commit))
            .transpose()?;
        self.opened = Some(std::rc::Rc::new(OpenScopeRelations { base, summary }));
        Ok(())
    }

    pub fn scopes(&self) -> Result<c_int, SiftError> {
        let source = self.source()?;
        if source.summary.is_some() {
            return Ok(1);
        }
        // SAFETY: the source owns the open relation.
        Ok(guard(|| unsafe { (self.scope.nscopes)(source.base.as_ptr()) })?)
    }
}
