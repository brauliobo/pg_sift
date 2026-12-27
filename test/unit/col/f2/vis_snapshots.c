/*
 * test/unit/col/f2/vis_snapshots.c - what a snapshot that is not MVCC sees of the rows of a part (col/f2/part/vis.c), with and without the cache of the transactions: SnapshotSelf sees the
 * inserts and the deletes of its own transaction and not the inserts of a writer that runs, SnapshotDirty those of a writer that runs too, SnapshotAny every insert and no delete (R2-B4-10).
 * SnapshotNonVacuumable keeps the insert of a writer that runs or committed, never one that crashed (neither committed nor aborted in the log); a frozen xmax is a settled delete that
 * never asks the log; SnapshotAny keeps the rows of a settled deletion vector.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "col/f2/part/ffi.h"
#include "core/runtime.h"
#include "col/f2/del/delvec_delta.h"

#define RUNNING_XID 1100
#define ABORTED_XID 1101
#define OWN_XID 1102
#define COMMITTED_XID 1000
#define CRASHED_XID 1103

bool
TransactionIdIsInProgress(TransactionId xid)
{
	return xid == RUNNING_XID || xid == OWN_XID;
}

bool
TransactionIdDidCommit(TransactionId xid)
{
	SIFT_CHECKF(TransactionIdIsNormal(xid), "the log was asked of the special xid %u", xid);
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

#if PG_VERSION_NUM >= 190000
bool
GlobalVisTestIsRemovableXid(GlobalVisState *state, TransactionId xid, bool allow_update)
#else
bool
GlobalVisTestIsRemovableXid(GlobalVisState *state, TransactionId xid)
#endif
{
	return true;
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

/* The dead rows of a settled vector (no deleter kept) are dead to every snapshot but SnapshotAny, which takes every row a VACUUM did not remove */
static void
check_settled_dv(void)
{
	static const SnapshotType types[] = {SNAPSHOT_MVCC, SNAPSHOT_SELF, SNAPSHOT_DIRTY, SNAPSHOT_NON_VACUUMABLE, SNAPSHOT_ANY};
	uint16		rows[] = {1, 70, 300};
	SiftDvGran	g = {.granule_rows = 512,.ndead = lengthof(rows),.rows = rows};
	uint64		dead[SIFT_DV_MASK_WORDS];

	for (size_t i = 0; i < lengthof(types); i++)
	{
		SnapshotData snap = {.snapshot_type = types[i]};
		uint16		want = types[i] == SNAPSHOT_ANY ? 0 : lengthof(rows);
		uint16		got = sift_dv_mask64(&g, &snap, dead);

		SIFT_CHECKF(got == want && (dead[1] != 0) == (want != 0), "snapshot type %d: %u rows of a settled vector dead, want %u", (int) types[i], got, want);
	}
}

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
		{SNAPSHOT_NON_VACUUMABLE, OWN_XID, true, false}, {SNAPSHOT_NON_VACUUMABLE, RUNNING_XID, true, false},
		{SNAPSHOT_NON_VACUUMABLE, COMMITTED_XID, true, true}, {SNAPSHOT_NON_VACUUMABLE, ABORTED_XID, false, false},
		{SNAPSHOT_NON_VACUUMABLE, CRASHED_XID, false, false},
		{SNAPSHOT_SELF, FrozenTransactionId, true, true}, {SNAPSHOT_DIRTY, FrozenTransactionId, true, true},
		{SNAPSHOT_MVCC, FrozenTransactionId, true, true}, {SNAPSHOT_ANY, FrozenTransactionId, true, false},
		{SNAPSHOT_ANY, InvalidTransactionId, true, false},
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
	check_settled_dv();
	return sift_check_summary();
}
