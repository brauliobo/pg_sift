/*
 * col/f2/preagg/delta_rows.c - pending, dead, unseen, and excluded row
 * set helpers split from col/f2/preagg/delta.c.
 */
#include <math.h>
#include "core/host.h"
#include "core/bounds.h"
#include "common/hashfn.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/part/format.h"
#include "col/f2/part/vis.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/int128.h"
#include "core/memtrack.h"


/* The rows of the granule a pending delete names: their number, or cap + 1 when they are more */
static uint16
pending_rows(const SiftF2GranOffer *o, uint16 *rows, uint16 cap)
{
	uint64	   *tids;
	uint16		n = 0;

	const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;

	if (o->px == NULL || (!o->pend_hit && !sift_cdi_gran_remaps(gm)))
		return 0;
	tids = sift_cdi_read_tids(o->rel, o->part, o->gd - o->g, o->g, gm);
	for (uint16 r = 0; r < o->gd->nrows && n <= cap; r++)
		if (sift_pdel_idx_has(o->px, tids[r]))
		{
			if (n < cap)
				rows[n] = r;
			n++;
		}
	pfree(tids);
	return n;
}

bool
sift_preagg_has_pending_row(const SiftF2GranOffer *o)
{
	const SiftColDeltaGranMap *gm = o->vis == SIFT_GVIS_HEAP ? o->patch : NULL;

	if (!o->pend_hit && !(o->px != NULL && sift_cdi_gran_remaps(gm)))
		return false;
	if (o->gd == NULL || o->px == NULL)
		return true;
	return pending_rows(o, NULL, 0) != 0;
}

bool
sift_preagg_pending_mask(const SiftF2GranOffer *o, uint64 *dead)
{
	uint16 rows[SIFT_PREAGG_DEAD_MAX];
	const uint16 n = pending_rows(o, rows, SIFT_PREAGG_DEAD_MAX);

	sift_phase_visit(sift_resource_id(col_preagg_overlay, pending_mask_visits, count));
	if (n > SIFT_PREAGG_DEAD_MAX)
		return false;
	for (int i = 0; i < n; i++)
		dead[rows[i] >> 6] |= UINT64_C(1) << (rows[i] & 63);
	return true;
}

int
sift_preagg_dead_rows(const SiftF2GranOffer *o, uint16 *dead)
{
	uint16		dv[SIFT_PREAGG_DEAD_MAX],
				pend[SIFT_PREAGG_DEAD_MAX],
				ndv,
				npend,
				n;

	if (o->gd == NULL)
		return 0;
	ndv = o->dead != NULL ? sift_dv_visible_rows(o->dead, o->snap, dv, SIFT_PREAGG_DEAD_MAX) : 0;
	npend = ndv > SIFT_PREAGG_DEAD_MAX ? 0 : pending_rows(o, pend, SIFT_PREAGG_DEAD_MAX);

	if (ndv > SIFT_PREAGG_DEAD_MAX || npend > SIFT_PREAGG_DEAD_MAX)
		return -1;
	n = sift_excl_union_u16(dv, ndv, pend, npend, dead, SIFT_PREAGG_DEAD_MAX);
	return n <= SIFT_PREAGG_DEAD_MAX && sift_preagg_delta_ok(o->gd->nrows, n) ? n : -1;
}

static int
unseen_rows(const SiftF2GranOffer *o, uint16 *unseen)
{
	const uint16 cap = (uint16) Min(SIFT_PREAGG_DEAD_MAX, o->gd->nrows * SIFT_PREAGG_DEAD_PCT / 100);
	SiftRowVer *vers;
	SiftXidCache xc;
	int			n = 0;

	if (o->gd->flags & SIFT_GDESC_ALL_FROZEN)
		return 0;
	if (o->gd->flags & SIFT_GDESC_SINGLE_XACT)
		return sift_vis_inserted(XidFromFullTransactionId(o->gd->min_xid), o->gd->single_cmin, o->snap) ? 0 : -1;
	vers = sift_part_read_vers(o->rel, o->part, o->gd - o->g, o->g);
	if (vers == NULL)
		return 0;
	sift_xid_cache_init(&xc, o->snap);
	for (uint16 r = 0; r < o->gd->nrows; r++)
		if (!sift_vis_inserted_cached(&xc, vers[r].xmin, vers[r].cmin))
		{
			if (n >= cap)
			{
				pfree(vers);
				return -1;
			}
			unseen[n++] = r;
		}
	pfree(vers);
	return n;
}

int
sift_preagg_excl_rows(const SiftF2GranOffer *o, uint16 *excl)
{
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	uint16		unseen[SIFT_PREAGG_DEAD_MAX];
	int			ndead = sift_preagg_dead_rows(o, dead),
				nunseen;
	uint16		n;

	if (ndead < 0)
		return -1;
	if (o->vis != SIFT_GVIS_PER_ROW)
	{
		if (ndead > 0)
			memcpy(excl, dead, (Size) ndead * sizeof(uint16));
		return ndead;
	}
	nunseen = unseen_rows(o, unseen);
	if (nunseen < 0)
		return -1;
	n = sift_excl_union_u16(dead, (uint16) ndead, unseen, (uint16) nunseen, excl, SIFT_PREAGG_DEAD_MAX);
	return n <= SIFT_PREAGG_DEAD_MAX && sift_preagg_delta_ok(o->gd->nrows, n) ? (int) n : -1;
}

