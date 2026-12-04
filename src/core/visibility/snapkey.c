/*
 * core/visibility/snapkey.c - the visibility key of an MVCC snapshot (core/visibility/snapkey.h).
 */
#include "postgres.h"

#include "core/visibility/snapkey.h"

static uint32
snap_nsub(Snapshot snap)
{
	return snap->suboverflowed && !snap->takenDuringRecovery ? 0 : (uint32) Max(snap->subxcnt, 0);
}

static bool
same_xids(const TransactionId *a, const TransactionId *b, uint32 n)
{
	return n == 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

Size
sift_snap_vis_bytes(Snapshot snap)
{
	return ((Size) snap->xcnt + snap_nsub(snap)) * sizeof(TransactionId);
}

SiftSnapVisKey
sift_snap_vis_copy(Snapshot snap, TransactionId *xids)
{
	const uint32 nsub = snap_nsub(snap);

	if (snap->xcnt > 0)
		memcpy(xids, snap->xip, snap->xcnt * sizeof(TransactionId));
	if (nsub > 0)
		memcpy(xids + snap->xcnt, snap->subxip, nsub * sizeof(TransactionId));
	return (SiftSnapVisKey) {.mvcc = snap->snapshot_type == SNAPSHOT_MVCC,.xmin = snap->xmin,.xmax = snap->xmax,.xcnt = snap->xcnt,.nsub = nsub,.suboverflowed = snap->suboverflowed,
	.recovery = snap->takenDuringRecovery,.xids = xids};
}

bool
sift_snap_vis_equal(const SiftSnapVisKey *k, Snapshot snap)
{
	return snap != NULL && k->mvcc && snap->snapshot_type == SNAPSHOT_MVCC && k->xmin == snap->xmin && k->xmax == snap->xmax && k->xcnt == snap->xcnt && k->nsub == snap_nsub(snap) &&
		k->suboverflowed == snap->suboverflowed && k->recovery == snap->takenDuringRecovery && same_xids(k->xids, snap->xip, k->xcnt) &&
		(k->nsub == 0 || same_xids(k->xids + k->xcnt, snap->subxip, k->nsub));
}
