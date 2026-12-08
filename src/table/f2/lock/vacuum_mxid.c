/*
 * table/f2/lock/vacuum_mxid.c - the oldest MultiXactId the row locks of a relation still name, for the cutoffs of its VACUUM (f2_lock_mxid.h): the overflows whose
 * members all ended are cleared on the way.
 */
#include "postgres.h"

#include "access/multixact.h"
#include "miscadmin.h"

#include "core/alloc_simd.h"
#include "table/f2/lock/int.h"
#include "table/f2/lock/mxid.h"

typedef struct OverflowRef
{
	SiftRowLockKey key;
	MultiXactId mx;
} OverflowRef;

typedef struct OverflowRefs
{
	const RelFileLocator *loc;
	OverflowRef *refs;
	int			n;
	int			cap;
} OverflowRefs;

static bool
collect_overflow(SiftRowLockEntry *e, void *arg)
{
	OverflowRefs *r = arg;

	if (!MultiXactIdIsValid(e->overflow_mxid) || !RelFileLocatorEquals(e->key.locator, *r->loc))
		return false;
	if (r->n == r->cap)
	{
		const int cap = Max(16, r->cap * 2);

		/* check-memory: allow the overflows of one stripe, the entries of a stripe and of its chunks that hold more holders than an entry has room for */
		sift_regrow_safe(CurrentMemoryContext, r->refs, r->cap, cap, sizeof(OverflowRef));
	}
	r->refs[r->n++] = (OverflowRef) {e->key, e->overflow_mxid};
	return false;
}

MultiXactId
sift_tbl_rowlock_vacuum_mxid(Relation rel, MultiXactId oldest_mxact)
{
	MultiXactId floor = oldest_mxact;
	OverflowRefs found = {.loc = &rel->rd_locator};
	SiftRowLockTable *rows = sift_tbl_rowlock_map();

	if (rows == NULL)
		return floor;
	for (int si = 0; si < SIFT_ROWLOCK_PARTITIONS; si++)
	{
		CHECK_FOR_INTERRUPTS();
		found.n = 0;
		if (sift_rowlock_stripe_empty(rows, si))
			continue;
		sift_rowlock_stripe_acquire(rows, si, LW_EXCLUSIVE);
		sift_rowlock_sweep(rows, si, collect_overflow, &found);
		sift_tbl_rowlock_unlock(si);
		for (int i = 0; i < found.n; i++)
		{
			SiftMxMembers members = SIFT_MX_NONE;

			sift_mx_read(&members, found.refs[i].mx);
			if (!sift_mx_live(&members, false))
				sift_tbl_rowlock_clear_overflow(&found.refs[i].key, found.refs[i].mx);
			else if (MultiXactIdPrecedes(found.refs[i].mx, floor))
				floor = found.refs[i].mx;
			sift_mx_free(&members);
		}
	}
	if (found.refs != NULL)
		pfree(found.refs);
	return floor;
}
