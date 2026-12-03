/*
 * test/unit/col/f2/vis_snapshots.c - what a snapshot that is not MVCC sees of the rows of a part (col/f2/part/vis.c), with and without the cache of the transactions: SnapshotSelf sees the
 * inserts and the deletes of its own transaction and not the inserts of a writer that runs, SnapshotDirty those of a writer that runs too, SnapshotAny every insert and no delete (R2-B4-10).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "col/f2/part/vis.c"
#include "core/xid_cache.c"

#define RUNNING_XID 1100
#define ABORTED_XID 1101
#define OWN_XID 1102
#define COMMITTED_XID 1000

bool
TransactionIdIsInProgress(TransactionId xid)
{
	return xid == RUNNING_XID || xid == OWN_XID;
}

bool
TransactionIdDidCommit(TransactionId xid)
{
	return xid == COMMITTED_XID;
}

bool
TransactionIdDidAbort(TransactionId xid)
{
	return xid == ABORTED_XID;
}

bool
TransactionIdIsCurrentTransactionId(TransactionId xid)
{
	return xid == OWN_XID;
}

FullTransactionId
GetTopFullTransactionIdIfAny(void)
{
	return FullTransactionIdFromEpochAndXid(0, OWN_XID);
}

typedef struct SeesCase
{
	SnapshotType type;
	TransactionId xid;
	bool		inserted;
	bool		deleted;
} SeesCase;

int
main(void)
{
	static const SeesCase cases[] = {
		{SNAPSHOT_SELF, OWN_XID, true, true}, {SNAPSHOT_SELF, RUNNING_XID, false, false}, {SNAPSHOT_SELF, COMMITTED_XID, true, true},
		{SNAPSHOT_SELF, ABORTED_XID, false, false},
		{SNAPSHOT_DIRTY, OWN_XID, true, true}, {SNAPSHOT_DIRTY, RUNNING_XID, true, false}, {SNAPSHOT_DIRTY, COMMITTED_XID, true, true},
		{SNAPSHOT_DIRTY, ABORTED_XID, false, false},
		{SNAPSHOT_ANY, OWN_XID, true, false}, {SNAPSHOT_ANY, RUNNING_XID, true, false}, {SNAPSHOT_ANY, COMMITTED_XID, true, false},
		{SNAPSHOT_ANY, ABORTED_XID, false, false},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		const SeesCase *c = &cases[i];
		SnapshotData snap = {.snapshot_type = c->type};
		SiftXidCache xc;

		sift_xid_cache_init(&xc, &snap);
		SIFT_CHECKF(sift_vis_inserted(c->xid, 0, &snap) == c->inserted && sift_vis_inserted_cached(&xc, c->xid, 0) == c->inserted,
					"snapshot type %d, xid %u: the insert seen %d, want %d", (int) c->type, c->xid, sift_vis_inserted(c->xid, 0, &snap), c->inserted);
		SIFT_CHECKF(sift_vis_deleted(c->xid, 0, &snap) == c->deleted && sift_vis_deleted_cached(&xc, c->xid, 0) == c->deleted,
					"snapshot type %d, xid %u: the delete seen %d, want %d", (int) c->type, c->xid, sift_vis_deleted(c->xid, 0, &snap), c->deleted);
	}
	return sift_check_summary();
}
