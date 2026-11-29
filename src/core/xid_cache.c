/*
 * core/xid_cache.c - the cache of what the transaction log says of a transaction id (core/xid_cache.h).
 */
#include "core/xid_cache.h"

/* The slot of an id: the one that holds it, else the first free among the probes of its hash, else the first of them (which the id replaces) */
static SiftXidSlot *
slot_of(SiftXidSlot *slots, TransactionId xid)
{
	uint32		h = (xid * UINT32_C(2654435761)) >> 26;

	for (uint32 p = 0; p < SIFT_XID_CACHE_PROBES; p++)
	{
		SiftXidSlot *s = &slots[(h + p) % SIFT_XID_CACHE_SIZE];

		if (s->xid == xid || s->xid == InvalidTransactionId)
			return s;
	}
	return &slots[h];
}

/* MEM[MEM-CORE-09]: stack/scan embedded SiftXidCache (544 B per scan; no heap alloc) */
void
sift_xid_cache_init(SiftXidCache *c, Snapshot snap)
{
	memset(c, 0, sizeof(*c));
	c->snap = snap;
	c->is_mvcc = snap != NULL && snap->snapshot_type == SNAPSHOT_MVCC;
	c->has_own_xid = FullTransactionIdIsValid(GetTopFullTransactionIdIfAny());
}

static inline SiftXidSlot *
resolve(SiftXidCache *c, TransactionId xid)
{
	SiftXidSlot *s = slot_of(c->slots, xid);

	if (s->xid != xid)
		*s = (SiftXidSlot) {xid, sift_xid_mvcc_status(xid, c->snap, c->has_own_xid)};
	return s;
}

SiftXidStatus
sift_xid_cache_status(SiftXidCache *c, TransactionId xid)
{
	Assert(c->is_mvcc && TransactionIdIsNormal(xid));
	if (xid != c->last_xid)
	{
		c->last_status = resolve(c, xid)->status;
		c->last_xid = xid;
	}
	return (SiftXidStatus) c->last_status;
}

void
sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon)
{
	memset(c, 0, sizeof(*c));
	c->next = ReadNextFullTransactionId();
	c->horizon = horizon;
}

SiftHorizonStatus
sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid)
{
	SiftXidSlot *s;

	if (!TransactionIdIsNormal(xid))
	{
		Assert(TransactionIdIsValid(xid));
		return SIFT_H_COMMITTED_OLD;
	}
	s = slot_of(c->slots, xid);
	if (s->xid != xid)
	{
		SiftXidStatus status = sift_xid_foreign_status(xid);
		SiftHorizonStatus st = SIFT_H_ABORTED;

		if (status == SIFT_XSTAT_RUNNING)
			st = SIFT_H_RUNNING;
		else if (status == SIFT_XSTAT_COMMITTED)
			st = sift_xid_horizon_older(c, xid) ? SIFT_H_COMMITTED_OLD : SIFT_H_COMMITTED_NEW;
		*s = (SiftXidSlot) {xid, st};
	}
	return (SiftHorizonStatus) s->status;
}
