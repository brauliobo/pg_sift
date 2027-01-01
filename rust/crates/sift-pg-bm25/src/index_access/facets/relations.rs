use crate::bm25::sift_quarantine_require;
use crate::consts::SIFT_ANALYZER_KEYWORD;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::safe_requests::index_info;
use crate::index_access::sqlstate::{INVALID_PARAMETER_VALUE, OBJECT_NOT_IN_PREREQUISITE_STATE, WRONG_OBJECT_TYPE};
use crate::text_index::open_named;
use sift_abi::HostRel;
use sift_pg_base::pg::SqlState;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, PgError, RelFields, TableRel, guard};
use sift_pg_base::sys::pg;

/// The open relations of one search for facets, which this value owns.
pub(super) struct Relations {
    index: OpenRel<IndexRel>,
    values: OpenRel<IndexRel>,
    table: OpenRel<TableRel>,
}

struct FacetIndex {
    relation: OpenRel<IndexRel>,
    info: Bm25aIndexInfo,
}

impl FacetIndex {
    fn open(id: u32) -> Result<Self, PgError> {
        let relation = open_named(id, LockMode::ACCESS_SHARE)?;
        let info = index_info(&relation)?;
        let index = Self { relation, info };
        if !index.info.is_sift_am || index.info.relkind != b'i' {
            return Err(PgError::new(WRONG_OBJECT_TYPE, format!("\"{}\" is not a sift index", index.name())));
        }
        if !index.info.is_valid {
            let message = format!("index \"{}\" is not valid", index.name());
            return Err(PgError::new(OBJECT_NOT_IN_PREREQUISITE_STATE, message)
                .hint("Wait for its CREATE INDEX CONCURRENTLY to finish, or REINDEX it."));
        }
        Ok(index)
    }

    fn name(&self) -> String {
        self.relation.name()
    }

    /// Checks that every row of the table of `searched` has its one value in this index.
    fn require_values_of(&self, searched: &Self) -> Result<(), PgError> {
        let name = self.name();
        if self.info.heap_relid != searched.info.heap_relid {
            let message = format!("indexes \"{}\" and \"{name}\" are on different tables", searched.name());
            return Err(PgError::new(INVALID_PARAMETER_VALUE, message)
                .hint("Create the keyword index on the table of the main index."));
        }
        if self.info.analyzer_kind != SIFT_ANALYZER_KEYWORD {
            return Err(PgError::new(INVALID_PARAMETER_VALUE, format!("index \"{name}\" is not a keyword index"))
                .hint("Create it with WITH (analyzer = keyword)."));
        }
        if self.info.has_pred {
            return Err(PgError::new(SqlState::FEATURE_NOT_SUPPORTED, format!("index \"{name}\" is a partial index"))
                .detail("Rows outside its predicate would be counted as having no value.")
                .hint("Create the keyword index without a predicate and filter in the query."));
        }
        Ok(())
    }
}

impl Relations {
    /// Opens the index that is searched and the keyword index of the values that are counted.
    pub(super) fn open(index: u32, values: u32) -> Result<Self, PgError> {
        let (index, values) = (FacetIndex::open(index)?, FacetIndex::open(values)?);
        for index in [&index, &values] {
            // SAFETY: the index is open.
            guard(|| unsafe { sift_quarantine_require(index.relation.as_ptr(), c"sift.facets".as_ptr()) })?;
        }
        let table = OpenRel::<TableRel>::open(index.info.heap_relid, LockMode::ACCESS_SHARE)?;
        values.require_values_of(&index)?;
        // SAFETY: the table is open.
        guard(|| unsafe {
            let access = pg::pg_class_aclcheck(index.info.heap_relid, pg::GetUserId(), pg::ACL_SELECT as pg::AclMode);
            if access != pg::AclResult::ACLCHECK_OK {
                let kind = pg::get_relkind_objtype(table.kind() as _);
                pg::aclcheck_error(access, kind, pg::RelationGetRelationName(table.as_ptr().cast()));
            }
        })?;
        Ok(Self { index: index.relation, values: values.relation, table })
    }

    /// The index that is searched.
    pub(super) fn index(&self) -> &HostRel {
        &self.index
    }

    /// The keyword index of the values that are counted.
    pub(super) fn values(&self) -> &HostRel {
        &self.values
    }

    pub(super) fn table(&self) -> &HostRel {
        &self.table
    }

    /// Tells the serializable transactions that this one reads the whole table.
    pub(super) fn lock_reads(&self) -> Result<(), PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { pg::PredicateLockRelation(self.table.as_ptr().cast(), pg::GetActiveSnapshot()) })
    }

    /// Keeps the locks until the end of the transaction.
    pub(super) fn close(self) {
        self.table.keep_lock();
        self.values.keep_lock();
        self.index.keep_lock();
    }
}
