/*
 * core/horizon.h - the xid horizon of the table of an index: what a change may strip or reuse once no snapshot can still see it. Format-neutral: both formats ask it.
 */
#ifndef SIFT_HORIZON_H
#define SIFT_HORIZON_H

#include "core/host.h"

/* The GlobalVis horizon is the heap's: it asserts a table, not the index. A sift_table is its own table */
extern bool sift_horizon_removable(Relation index, FullTransactionId xid);

/*
 * The horizon computed anew: the one GlobalVis caches only moves when this backend takes a snapshot, so a backend without one (the maintenance worker, or a merge that takes long) would
 * not see the extents it freed become reusable. Records before it are reusable.
 */
extern FullTransactionId sift_horizon(Relation index);

/*
 * A VACUUM is left out of every horizon (PROC_IN_VACUUM): the extents a writer releases while the VACUUM reads the manifest of an index would be reusable the moment the writer commits, under
 * the feet of the reader. Between begin and end of the read, the extents released stay in the quarantine of the allocator (sift_horizon_vacuum_reading); the writers never wait.
 */
extern void sift_horizon_vacuum_read_begin(Relation index);
/* Read-only pin for readers guarding already-existing blocks (zero horizon lookup; blocks self-reclaim while held) */
extern void sift_horizon_vacuum_read_pin(Relation index);
extern void sift_horizon_vacuum_read_end(Relation index);
extern void sift_horizon_vacuum_read_end_lockrel(LockRelId lock_rel);
extern bool sift_horizon_vacuum_reading(Relation index);
/* True when another backend (or an unfenced/bridge pin in this backend) blocks reclaim; false when safe to reclaim up to *self_fence (invalid if unheld) */
extern bool sift_horizon_vacuum_reading_other(Relation index, FullTransactionId *self_fence);
/* The guard of a read only where the xmin of this backend leaves the horizon (PROC_XMIN_FLAGS: a VACUUM, a safe concurrent build) or it has no snapshot; true when taken, for unguard */
extern bool sift_horizon_read_guard(Relation index);
extern void sift_horizon_read_unguard(Relation index, bool guarded);

extern XLogRecPtr sift_standby_replay_floor(void);
extern FullTransactionId sift_standby_feedback_horizon(void);

#endif
