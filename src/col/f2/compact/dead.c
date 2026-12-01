#include "postgres.h"

#include "col/f2/compact/dead.h"
#include "col/f2/del/delvec.h"
#include "core/horizon.h"

static uint64 *
gran_bits(const SiftDvGran *g, uint16 rows)
{
	/* check-memory: allow one bit per row of a granule, at most 8192 rows */
	uint64 *bits = palloc0(((rows + 63) / 64) * sizeof(uint64));

	for (int i = 0; i < g->ndead; i++)
		bits[g->rows[i] >> 6] |= UINT64CONST(1) << (g->rows[i] & 63);
	return bits;
}

static uint64 *
settled_bits(SiftCompactDead *dead, const SiftDvGran *g, uint16 rows, uint64 *all, SiftXidHorizonCache *hc)
{
	uint64 *bits = all;

	for (int i = 0; i < g->ndead; i++)
	{
		TransactionId x = g->xmax[i].xmax;
		SiftHorizonStatus status;

		if (!TransactionIdIsValid(x))
			continue;
		status = sift_xid_horizon_older(hc, x) ? sift_xid_horizon_status(hc, x) : SIFT_H_COMMITTED_NEW;
		if (status == SIFT_H_COMMITTED_OLD)
			dead->stripped = sift_fxid_max(dead->stripped, sift_xid_fxid_at(hc->next, x));
		else if (status == SIFT_H_ABORTED)
		{
			if (bits == all)
			{
				Size bytes = ((rows + 63) / 64) * sizeof(uint64);

				bits = memcpy(palloc(bytes), all, bytes);
			}
			bits[g->rows[i] >> 6] &= ~(UINT64CONST(1) << (g->rows[i] & 63));
		}
		else
		{
			dead->unsettled = true;
			break;
		}
	}
	return bits;
}

/* Capture the delete vectors before a rewrite can allocate any of its output. */
SiftCompactDead
sift_compact_bits_of(Relation rel, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows, SiftXidHorizonCache *hc)
{
	SiftCompactDead dead = {0};
	SiftDvWalk w;
	SiftDvGran g;
	bool sealed = (d->flags & SIFT_PART_FLAG_DV_SETTLED) != 0 && FullTransactionIdPrecedes(d->dv_max_xid, hc->horizon);

	if (d->dv_blk == InvalidBlockNumber)
		return dead;
	dead.all = palloc0(Max(ngranules, 1) * sizeof(uint64 *));
	dead.settled = sealed ? dead.all : palloc0(Max(ngranules, 1) * sizeof(uint64 *));
	if (sealed)
		dead.stripped = d->dv_max_xid;
	sift_dv_walk_begin(&w, rel, d, grows);
	dead.stream_len = w.len;
	while (sift_dv_walk_next(&w, &g))
	{
		uint32 id = g.granule_id;

		dead.all[id] = gran_bits(&g, grows[id]);
		if (!sealed && !dead.unsettled)
			dead.settled[id] = settled_bits(&dead, &g, grows[id], dead.all[id], hc);
		sift_dv_gran_free(&g);
	}
	sift_dv_walk_end(&w);
	return dead;
}
