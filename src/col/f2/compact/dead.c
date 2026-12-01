#include "postgres.h"

#include "col/f2/compact/dead.h"
#include "col/f2/del/delvec.h"
#include "core/horizon.h"

/* Sets the bits of the dead rows of dg; settle: the rows whose deleter committed before the horizon are dead plain (raising *stripped), those whose deleter aborted are alive, and a
 * deleter that is not settled stops it (false) */
static bool
gran_bits(const SiftDvGran *dg, DeadBits bits, const uint16 *grows, bool settle, SiftXidHorizonCache *hc, FullTransactionId *stripped)
{
	for (int r = 0; r < dg->ndead; r++)
	{
		TransactionId x = dg->xmax[r].xmax;

		if (settle && TransactionIdIsValid(x))
		{
			if (!sift_xid_horizon_older(hc, x))
				return false;
			switch (sift_xid_horizon_status(hc, x))
			{
				case SIFT_H_COMMITTED_OLD:
					*stripped = sift_fxid_max(*stripped, sift_xid_fxid_at(hc->next, x));
					break;
				case SIFT_H_ABORTED:
					continue;
				default:
					return false;
			}
		}
		if (bits[dg->granule_id] == NULL)	/* check-memory: allow one bit for each row of one granule, at most 8192 rows */
			bits[dg->granule_id] = palloc0(((grows[dg->granule_id] + 63) / 64) * sizeof(uint64));
		bits[dg->granule_id][dg->rows[r] >> 6] |= UINT64CONST(1) << (dg->rows[r] & 63);
	}
	return true;
}

/* The bits of the vector of part d read a granule at a time: its stream and one granule are held (measured in mem, may be NULL), not its rows; *unsettled: a deleter stopped it */
DeadBits
sift_compact_bits_of(Relation rel, const SiftPartDesc *d, uint32 ngranules, const uint16 *grows, bool settle, SiftXidHorizonCache *hc, FullTransactionId *stripped, bool *unsettled,
		SiftMemTracker *mem)
{
	DeadBits	bits = palloc0(Max(ngranules, 1) * sizeof(uint64 *));
	SiftDvWalk	w;
	SiftDvGran	dg;
	bool		settled = true;

	sift_dv_walk_begin(&w, rel, d, grows);
	while (settled && sift_dv_walk_next(&w, &dg))
	{
		settled = gran_bits(&dg, bits, grows, settle, hc, stripped);
		if (mem != NULL)
			(void) sift_mem_used(mem);
		sift_dv_gran_free(&dg);
	}
	sift_dv_walk_end(&w);
	if (!settled)
		*unsettled = true;
	return bits;
}
