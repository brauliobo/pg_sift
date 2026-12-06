/*
 * table/f2/row/state.h - what the disk and the stage of the transaction say of a row before it is locked: its inserter, its deleter and the version that replaced it, and the column
 * delta chain of its partition. The row locks (f2_lock.c) judge a request by this, once before they take the lock and again after every wait.
 */
#ifndef SIFT_TBL_F2_ROW_STATE_H
#define SIFT_TBL_F2_ROW_STATE_H

#include "postgres.h"

#include "access/tableam.h"
#include "utils/snapshot.h"

#include "col/f2/gbuf/gbuf.h"

typedef struct SiftRowState
{
	bool		found;
	TransactionId xmin;
	CommandId	cmin;
	TransactionId xmax;
	CommandId	cmax;
	bool		has_succ;
	uint64		succ;
	uint64		part_id;		/* the partition the row is in */
} SiftRowState;

#define SIFT_MOVED_PARTITIONS_TID	((UINT64CONST(0xFFFFFFFF) << 16) | 0xFFFD)

extern SiftRowState sift_row_state_read(Relation rel, uint64 tid);
extern SiftRowState sift_row_state_at(Relation rel, uint64 tid, const SiftF2Loc *loc);
extern SiftRowState sift_tbl_f2_row_raw_versions(Relation rel, uint64 tid, const SiftF2Loc *loc, uint64 manifest_ver, bool *retry);

/* What the system columns of the row say to the snapshot: its inserter (a row only staged included) or the writer of the newest column delta it sees, and its deleter, the writer of a newer column delta, or its last locker */
extern SiftRowState sift_row_sysattr_read(Relation rel, uint64 tid, Snapshot snap);

/* The row and the inserter of the version the snapshot sees: the writer of the newest column delta it sees, else the inserter of the row; the snapshot judges the deltas of this transaction too */
extern SiftRowState sift_row_version_at(Relation rel, uint64 tid, Snapshot snap, const SiftF2Loc *loc, SiftRowState base);

/*
 * The row is dead for every snapshot of vistest (*xmax: its deleter): a row on disk whose deleter committed before all of them. A row no part holds may be staged by a running
 * transaction of any backend, and the orphan an aborted one left is VACUUM's to reap
 */
extern bool sift_row_dead_to_all(Relation rel, struct GlobalVisState *vistest, uint64 tid, TransactionId *xmax);

/* TM_Ok for a row the statement may lock, else why not (the deleter and the successor in tmfd) */
extern TM_Result sift_row_state_result(const SiftRowState *rs, CommandId cid, TM_FailureData *tmfd, uint64 tid);

/* On TM_Ok, locked receives the row location with a resource-owner granule reference. */
extern TM_Result sift_row_locked_result(Relation rel, uint64 tid, CommandId cid, bool raised, Snapshot delta_snapshot, TM_FailureData *tmfd, SiftF2Loc *locked);
extern void sift_row_delta_ack(Relation rel, uint64 tid, CommandId cid);

/* The successor an update that the snapshot sees left on disk; false for a row that was not updated or whose update the snapshot does not see */
extern bool sift_row_visible_successor(Relation rel, uint64 tid, Snapshot snap, uint64 *succ);
extern uint32 sift_row_part_count(Relation rel);

#endif							/* SIFT_TBL_F2_ROW_STATE_H */
