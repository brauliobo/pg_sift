#include "postgres.h"
#include "core/bounds.h"
#include "access/attmap.h"
#include "access/genam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/objectaccess.h"
#include "catalog/partition.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "executor/instrument.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "postmaster/autovacuum.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/varlena.h"
#include "col/ffi.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/proj/proj.h"
#include "col/f2/vacuum/ffi.h"
#include "col/scope/ffi.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/f2/ffi.h"
#include "core/f2/fsm/ffi.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/maint/ffi.h"
#include "core/page_io.h"
#include "core/par/portable.h"
#include "core/quarantine/ffi.h"
#include "core/sift.h"
#include "core/sql/inspect_ops.h"
#include "host_pg/ffi_pg.h"
#include "table/utility/ffi.h"

extern uint64 sift_pdl_vacuum_info(const void *p0, const void *p1);
uint64
sift_pdl_vacuum_info(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	const IndexVacuumInfo *vi = p0;

	memcpy(o,
		   (uint64[3]){(uintptr_t) vi->index, (uintptr_t) vi->heaprel,
					   (vi->report_progress ? 1U : 0U) | (vi->analyze_only ? 2U : 0U)},
		   24);
	return 0;
}
extern uint64 sift_pdl_vacuum_result(const void *p0, const void *p1);
uint64
sift_pdl_vacuum_result(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	IndexBulkDeleteResult *st = (IndexBulkDeleteResult *) p0;

	st->num_pages = (BlockNumber) o[0];
	st->num_index_tuples = (double) o[1];
	st->estimated_count = true;
	return 0;
}
extern uint64 sift_pdl_build_result(const void *p0, uintptr_t p1);
uint64 sift_pdl_build_result(const void *p0, uintptr_t p1) { ((IndexBuildResult *) p0)->heap_tuples = -1.0;
	((IndexBuildResult *) p0)->index_tuples = (double) p1;
	return 0;
}
extern uint64 sift_pdl_ddl_stmt(const void *p0, const void *p1);
uint64
sift_pdl_ddl_stmt(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	const Node *n = p0;

	if (IsA(n, CreateStmt) && ((const CreateStmt *) n)->partbound != NULL)
	{
		o[0] = (uintptr_t) ((const CreateStmt *) n)->relation;
		return 1;
	}
	if (IsA(n, AlterTableStmt))
	{
		const AlterTableStmt *al = (const AlterTableStmt *) n;

		memcpy(o, (uint64[3]){(uintptr_t) al->cmds, (uintptr_t) al->relation, al->objtype == OBJECT_INDEX}, 24);
		return 2;
	}
	return 0;
}
extern uint64 sift_pdl_partition_cmd(const void *p0, const void *p1);
uint64
sift_pdl_partition_cmd(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	const AlterTableCmd *c = p0;

	if (c->subtype == AT_AttachPartition || c->subtype == AT_DetachPartition ||
		c->subtype == AT_DetachPartitionFinalize)
	{
		o[0] = (uintptr_t) castNode(PartitionCmd, c->def)->name;
		return c->subtype == AT_AttachPartition ? 1 : 2;
	}
	return 0;
}
extern int32 sift_pdl_error_code(const void *p0);
int32 sift_pdl_error_code(const void *p0) { return ((const ErrorData *) p0)->sqlerrcode; }
extern uint64 sift_pdl_check_lag(const void *p0);
uint64 sift_pdl_check_lag(const void *p0) { return ((const StatusRow *) p0)->check_derived_lag; }
extern uint64 sift_pdl_leader(const void *p0, const void *p1);
uint64
sift_pdl_leader(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	const SiftParLeader *l = p0;

	memcpy(o,
		   (uint64[5]){(uintptr_t) l->shared, (uintptr_t) l->parts, (uintptr_t) l->pcxt,
					   (uintptr_t) (l->pcxt ? l->pcxt->seg : NULL),
					   l->pcxt ? (uint64) l->pcxt->nworkers_launched : 0},
		   40);
	return 0;
}
extern uint64 sift_pdl_worker(const void *p0, const void *p1);
uint64
sift_pdl_worker(const void *p0, const void *p1)
{
	uint64 *o = (uint64 *) p1;
	const SiftParWorker *w = p0;

	memcpy(o,
		   (uint64[6]){(uintptr_t) w->shared, (uintptr_t) w->parts, (uintptr_t) w->heap, (uintptr_t) w->index,
					   (uintptr_t) w->snapshot, w->restored},
		   48);
	return 0;
}
extern uint64 sift_pdl_worker_heap(const void *p0, const void *p1);
uint64 sift_pdl_worker_heap(const void *p0, const void *p1) { ((SiftParWorker *) p0)->heaplock = AccessShareLock;
	((SiftParWorker *) p0)->heap = (Relation) p1;
	return 0;
}
extern int32 sift_pdl_store_natts(const void *p0);
int32 sift_pdl_store_natts(const void *p0) { return ((const SiftF2Store *) p0)->natts; }
extern const int32 * sift_pdl_store_first(const void *p0);
const int32 * sift_pdl_store_first(const void *p0) { return ((const SiftF2Store *) p0)->att_first; }
extern uint64 sift_pdl_store_ncols(const void *p0);
uint64 sift_pdl_store_ncols(const void *p0) { return (uint64) (int64) ((const SiftF2Store *) p0)->ncols; }
extern int32 sift_pdl_store_nkey(const void *p0);
int32 sift_pdl_store_nkey(const void *p0) { return ((const SiftF2Store *) p0)->nkey; }
extern const uint8 * sift_pdl_store_sort(const void *p0);
const uint8 * sift_pdl_store_sort(const void *p0) { return ((const SiftF2Store *) p0)->spec.sort_flags; }
extern const uint16 * sift_pdl_store_keys(const void *p0);
const uint16 * sift_pdl_store_keys(const void *p0) { return ((const SiftF2Store *) p0)->key_cols; }
extern uint32 sift_pdl_schema_hash(const void *p0);
uint32 sift_pdl_schema_hash(const void *p0) { return ((const SiftF2Store *) p0)->schema_hash; }
extern uint64 sift_pdl_schema(const void *p0);
uint64 sift_pdl_schema(const void *p0) { return (uintptr_t) ((const SiftF2Store *) p0)->schema; }
extern size_t sift_pdl_worker_size(void);
size_t sift_pdl_worker_size(void) { return sizeof(SiftParWorker); }
