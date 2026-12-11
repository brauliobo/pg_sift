#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "access/transam.h"
#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "fmgr.h"
#include "storage/procarray.h"
#include "utils/rel.h"

#include "core/inspect.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/sql/sql.h"
#include "table/f2/vm/vm.h"

PG_FUNCTION_INFO_V1(sift_test_maint_budgeted_vm);

Datum
sift_test_maint_budgeted_vm(PG_FUNCTION_ARGS)
{
	Relation	rel = sift_open_target(PG_GETARG_OID(0), ShareUpdateExclusiveLock, ACL_MAINTAIN);
	const uint64 cap = sift_f2_step_budget();
	const uint64 seed = cap - Min(cap, (uint64) PG_GETARG_INT32(1));
	FullTransactionId oldest = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel));
	Relation   *indexes;
	IndexBulkDeleteResult **stats;
	int			nindexes;
	int64		removed = 0;
	Datum		result[2];
	bool		nulls[2] = {0};

	vac_open_indexes(rel, RowExclusiveLock, &nindexes, &indexes);
	stats = palloc0(sizeof(*stats) * nindexes);
	(void) sift_maint_step_begin();
	pgWalUsage.wal_bytes += seed;
	PG_TRY();
	{
		result[0] = BoolGetDatum(!sift_tbl_vm_vacuum_opts(rel, oldest, oldest, indexes, nindexes, stats, NULL, false, (SiftVmOrphanSeen) {0}, false));
		for (int i = 0; i < nindexes; i++)
			if (stats[i] != NULL)
				removed += stats[i]->tuples_removed;
	}
	PG_FINALLY();
	{
		sift_maint_step_end();
		pgWalUsage.wal_bytes -= seed;
	}
	PG_END_TRY();
	vac_close_indexes(nindexes, indexes, NoLock);
	relation_close(rel, NoLock);
	result[1] = Int64GetDatum(removed);
	return sift_result_row(fcinfo, result, nulls);
}

#endif
