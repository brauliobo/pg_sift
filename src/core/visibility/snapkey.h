/*
 * core/visibility/snapkey.h - what an MVCC snapshot sees, as a cache keeps it to answer a later snapshot that sees the same: its bounds, the xids in
 * progress at it and the subxids it lists. Outside recovery an overflowed snapshot lists no subxid worth keeping (pg_subtrans answers for them); in
 * recovery every xid in progress is in subxip, overflowed or not (GetSnapshotData, XidInMVCCSnapshot), so its subxids are kept.
 */
#ifndef SIFT_SNAPKEY_H
#define SIFT_SNAPKEY_H

#include "utils/snapshot.h"

typedef struct SiftSnapVisKey
{
	bool		mvcc;			/* a key of another kind of snapshot answers no snapshot */
	TransactionId xmin;
	TransactionId xmax;
	uint32		xcnt;
	uint32		nsub;
	bool		suboverflowed;
	bool		recovery;
	TransactionId *xids;		/* xip, then the nsub subxids */
} SiftSnapVisKey;

/* The bytes of the xids the key of snap keeps */
extern Size sift_snap_vis_bytes(Snapshot snap);
/* The key of snap, its xids copied into xids (sift_snap_vis_bytes of room; NULL when that is 0) */
extern SiftSnapVisKey sift_snap_vis_copy(Snapshot snap, TransactionId *xids);
/* Does snap see what the snapshot of k saw: both MVCC snapshots with the same bounds and xids */
extern bool sift_snap_vis_equal(const SiftSnapVisKey *k, Snapshot snap);

#endif							/* SIFT_SNAPKEY_H */
