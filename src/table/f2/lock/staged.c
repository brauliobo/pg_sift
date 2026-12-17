/*
 * table/f2/lock/staged.c - what the entry of a row says of an insert staged in its backend (table/f2/spec.h) and of its last holders: a unique check of another transaction finds the
 * row there until the stage writes it to a part, where the check finds it on disk, so the mark of a row that is written goes.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "storage/procarray.h"

#include "col/f2/l0/stage.h"
#include "core/xid_cache.h"
#include "table/f2/lock/esc.h"
#include "table/f2/lock/int.h"
#include "table/f2/spec.h"

bool
sift_tbl_rowlock_spec_done(Relation rel, uint64 tid, bool succeeded)
{
	int			si;
	uint8	   *tag = NULL;
	SiftRowLockEntry *e = sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &si, &tag);
	bool		need_flush = false;

	if (e == NULL)
		return false;
	if (succeeded)
		need_flush = sift_spec_succeeded(e);
	else
	{
		TransactionId inserter = XidFromFullTransactionId(e->updater_fxid);

		sift_spec_aborted(e);
		sift_tbl_rowlock_drop_idle(si, e, tag, inserter);
	}
	sift_tbl_rowlock_unlock(si);
	return need_flush;
}

void
sift_tbl_rowlock_staged_flushed(Relation rel, uint64 tid)
{
	int			si;
	SiftRowLockEntry *e = sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &si, NULL);

	if (e == NULL)
		return;
	sift_spec_flushed(e);
	sift_tbl_rowlock_unlock(si);
}

/* The mark of a row the stage wrote goes, and the entry with it when it holds nothing else (the inserter is this transaction or a subtransaction of it that was released); a speculative insert keeps its token until it completes */
static void
forget_written(SiftRowLockTable *table, const RelFileLocator *loc, const uint64 *tids, const bool *held, uint32 n)
{
	uint32		head[SIFT_ROWLOCK_PARTITIONS] = {0};
	uint32	   *next = palloc(n * sizeof(uint32));

	for (uint32 i = 0; i < n; i++)
		if (!held[i])
		{
			SiftRowLockKey k = {.locator = *loc,.tid = tids[i]};
			int			si = sift_rowlock_stripe_of(&k);

			next[i] = head[si];
			head[si] = i + 1;
		}
	for (int si = 0; si < SIFT_ROWLOCK_PARTITIONS; si++)
		if (head[si] != 0)
		{
			sift_rowlock_stripe_acquire(table, si, LW_EXCLUSIVE);
			for (uint32 at = head[si]; at != 0; at = next[at - 1])
			{
				SiftRowLockKey k = {.locator = *loc,.tid = tids[at - 1]};
				uint8	   *tag = NULL;
				SiftRowLockEntry *e = sift_rowlock_find_tagged(table, si, &k, &tag);

				if (e != NULL && (e->flags & (SIFT_ROWLOCK_STAGED_INSERT | SIFT_ROWLOCK_SPECULATIVE)) == SIFT_ROWLOCK_STAGED_INSERT &&
					TransactionIdIsCurrentTransactionId(XidFromFullTransactionId(e->updater_fxid)))
				{
					TransactionId inserter = XidFromFullTransactionId(e->updater_fxid);

					sift_spec_flushed(e);
					sift_tbl_rowlock_drop_idle(si, e, tag, inserter);
				}
			}
			sift_tbl_rowlock_unlock(si);
		}
	pfree(next);
}

void
sift_tbl_rowlock_staged_written(Relation rel)
{
	uint32		n = 0,
				ntouched = sift_touched_count();
	uint64	   *tids;
	bool	   *held;

	if (sift_touched_staged_count() == 0)
		return;
	tids = palloc(sizeof(uint64) * ntouched);
	for (uint32 i = 0; i < ntouched; i++)
	{
		const SiftTouched t = sift_touched_at(i);

		if (t.part_id == SIFT_ESC_PART_ALL && RelFileLocatorEquals(t.key.locator, rel->rd_locator))
			tids[n++] = t.key.tid;
	}
	if (n > 0)
	{
		SiftRowLockTable *table = sift_tbl_rowlock_map();

		held = palloc0(sizeof(bool) * n);
		sift_stage_rows_among(rel, tids, (int) n, held);
		forget_written(table, &rel->rd_locator, tids, held, n);
		pfree(held);
		sift_touched_trim();
	}
	pfree(tids);
}

void
sift_tbl_rowlock_dirty_probe(Relation rel, uint64 tid, const SiftPartitionEntry *entry, Snapshot snap)
{
	int			si;
	SiftRowLockEntry *e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &si, NULL);
	TransactionId updater = InvalidTransactionId;

	snap->speculativeToken = 0;
	if (e != NULL)
	{
		if ((e->flags & SIFT_ROWLOCK_SPECULATIVE) != 0)
			snap->speculativeToken = e->spec_token;
		if ((e->flags & (SIFT_ROWLOCK_DELETED | SIFT_ROWLOCK_UPDATE_CHAIN)) != 0 && (e->flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0)
			updater = XidFromFullTransactionId(e->updater_fxid);
		sift_tbl_rowlock_unlock(si);
	}
	if (!TransactionIdIsValid(updater))
		updater = sift_esc_find_conflicting_xid(&rel->rd_locator, entry != NULL ? entry->part_id : SIFT_ESC_PART_ALL, LockTupleKeyShare);
	if (!TransactionIdIsValid(snap->xmax) && TransactionIdIsNormal(updater) && !TransactionIdIsCurrentTransactionId(updater) &&
		sift_xid_dirty_status(updater) == SIFT_XSTAT_RUNNING)
		snap->xmax = updater;
}

SiftRowLockPeek
sift_tbl_rowlock_peek(Relation rel, uint64 tid)
{
	int			si;
	SiftRowLockEntry *e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &si, NULL);
	SiftRowLockPeek p = {0};

	if (e == NULL)
		return p;
	if ((e->flags & SIFT_ROWLOCK_COL_DELTA) != 0 && (e->flags & SIFT_ROWLOCK_COMMITTED_UPD) == 0)
		p = (SiftRowLockPeek) {.delta_xid = XidFromFullTransactionId(e->updater_fxid),.delta_cid = e->updater_cid};
	else if ((e->flags & SIFT_ROWLOCK_COL_DELTA) == 0 && !sift_rowlock_unheld(e))
		p.locker = sift_rowlock_first_locker(e);
	else if ((e->flags & SIFT_ROWLOCK_LAST_LOCKER) != 0)
		p.locker = XidFromFullTransactionId(e->updater_fxid);
	sift_tbl_rowlock_unlock(si);
	return p;
}

static SiftSpecProbe
probe_staged(Relation rel, uint64 key, OffsetNumber off, TransactionId *xmin, uint32 *token)
{
	SiftRowLockKey k = (SiftRowLockKey) {.locator = rel->rd_locator,.tid = key};
	int			si = sift_rowlock_stripe_of(&k);
	SiftRowLockEntry *e;
	SiftSpecProbe r = SIFT_SPEC_NONE;
	FullTransactionId inserter = InvalidFullTransactionId,
				now;
	bool		running = false;
	SiftRowLockTable *table = sift_tbl_rowlock_map();

	if (table == NULL || sift_rowlock_stripe_empty(table, si))
		return r;
	for (;;)
	{
		sift_rowlock_stripe_acquire(table, si, running ? LW_EXCLUSIVE : LW_SHARED);
		e = sift_rowlock_find(table, si, &k);
		if (e != NULL && off != InvalidOffsetNumber && (off < (e->updated_tid >> 16) || off > (e->updated_tid & PG_UINT16_MAX)))
			e = NULL;
		now = e != NULL && (e->flags & SIFT_ROWLOCK_STAGED_INSERT) != 0 ? e->updater_fxid : InvalidFullTransactionId;
		if (FullTransactionIdEquals(now, inserter))
			break;
		sift_tbl_rowlock_unlock(si);
		CHECK_FOR_INTERRUPTS();
		inserter = now;
		running = FullTransactionIdIsValid(inserter) && TransactionIdIsInProgress(XidFromFullTransactionId(inserter));
	}
	if (e != NULL)
		r = sift_spec_probe(e, running, xmin, token);
	sift_tbl_rowlock_unlock(si);
	return r;
}

SiftSpecProbe
sift_tbl_rowlock_probe_staged(Relation rel, uint64 tid, TransactionId *xmin, uint32 *token)
{
	SiftSpecProbe result = probe_staged(rel, tid, InvalidOffsetNumber, xmin, token);

	return result == SIFT_SPEC_NONE ? probe_staged(rel, sift_spec_range_key(tid), (OffsetNumber) tid, xmin, token) : result;
}

uint64
sift_rowlock_range_bounds(uint64 lo, uint64 hi)
{
	return (lo & PG_UINT16_MAX) << 16 | (hi & PG_UINT16_MAX);
}

/* Widens the staged-insert range of e by bounds, false when e holds another transaction's stage or a range it does not extend */
bool
sift_rowlock_stage_range(SiftRowLockEntry *e, FullTransactionId xid, uint64 bounds)
{
	uint16		lo = (uint16) (bounds >> 16), hi = (uint16) (bounds & PG_UINT16_MAX);
	uint16		old_lo = (uint16) (e->updated_tid >> 16), old_hi = (uint16) (e->updated_tid & PG_UINT16_MAX);

	if ((e->flags & SIFT_ROWLOCK_STAGED_INSERT) == 0)
		return (e->updated_tid = bounds), true;
	if (!FullTransactionIdEquals(e->updater_fxid, xid) || (e->flags & SIFT_ROWLOCK_NEED_FLUSH) != 0 || lo < old_lo || lo > old_hi + 1)
		return false;
	e->updated_tid = sift_rowlock_range_bounds(old_lo, Max(old_hi, hi));
	return true;
}
