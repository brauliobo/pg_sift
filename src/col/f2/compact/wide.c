/*
 * col/f2/compact/wide.c - the wide values a compaction lets go (compact.h). A row the compaction keeps takes its references along; the extents of those of the rows it drops and of the
 * columns dropped since the part was written go to the release list of its manifest edit, as the blocks of its inputs do (SiftF2HostOps.release_wide_ref: none on sift_col).
 */
#include "core/host.h"

#include "utils/rel.h"

#include "col/f2/compact/wide.h"
#include "col/f2/drop/parts.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "core/extent.h"

static const SiftF2HostOps *
wide_host(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX ? NULL : sift_f2_store_open(rel)->host;
}

void
sift_compact_drop_row_wide(Relation rel, const SiftRowBuf *rb, int r, SiftExtVec *v)
{
	for (int c = 0; c < rb->ncols; c++)
		if (rb->tag[c] != NULL && rb->tag[c][r] == SIFT_COLTAG_WIDE_BLOB && rb->xpay[c][r] != NULL)
			wide_host(rel)->release_wide_ref(rel, rb->xpay[c][r], rb->xplen[c][r], v);
}

void
sift_compact_drop_cols_wide(Relation rel, const SiftGranuleView *v, const SiftColRemap *remap, int r0, int r1, SiftExtent **rel_ext, int *nrel)
{
	int			ncols = v->hdr->nchunks - 1;
	bool	   *kept = palloc0(Max(ncols, 1) * sizeof(bool));
	uint8	   *tag = palloc(v->hdr->nrows);
	SiftExtVec	ev = {0};

	for (int c = 0; c < remap->ncols; c++)
		if (remap->phys[c] >= 0)
			kept[remap->phys[c]] = true;
	for (int c = 0; c < ncols; c++)
	{
		if (kept[c] || (v->hdr->chunks[c + 1].flags & SIFT_CHUNK_ELEMS))
			continue;
		sift_granule_tags(v, c, tag);
		for (int r = r0; r < r1; r++)
			if (tag[r] == SIFT_COLTAG_WIDE_BLOB)
			{
				uint32		len;
				const char *ref = sift_granule_exc_payload(v, c, r, &len);

				wide_host(rel)->release_wide_ref(rel, ref, len, &ev);
			}
	}
	sift_ext_vec_drain(&ev, rel_ext, nrel);
	pfree(tag);
	pfree(kept);
}

typedef struct ParGoes
{
	DeadBits	dead;
	SiftXidHorizonCache *hc;
} ParGoes;

/* The rows the participants dropped: the dead, and those whose inserter aborted (compact.c, row_goes) */
static bool
par_row_goes(const SiftF2GranuleBuf *gb, uint16 row, void *arg)
{
	const ParGoes *g = arg;
	TransactionId xmin = gb->vers != NULL ? gb->vers[row].xmin : gb->single_xmin;

	return sift_compact_bits_dead(g->dead, gb->granule_id, row) ||
		(TransactionIdIsNormal(xmin) && sift_xid_horizon_status(g->hc, xmin) == SIFT_H_ABORTED);
}

void
sift_compact_par_drop_wide(Relation rel, uint32 part_id, const SiftPartDesc *d, DeadBits dead, SiftXidHorizonCache *hc, SiftExtent **rel_ext, int *nrel)
{
	SiftF2Store *store;
	SiftF2PartPin *pin;
	ParGoes		g = {dead, hc};
	SiftExtVec	v = {0};

	if (wide_host(rel) == NULL || wide_host(rel)->release_wide_ref == NULL)
		return;
	store = sift_f2_store_open(rel);
	pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, d, part_id));
	sift_part_wide_extents_if(rel, store, pin, par_row_goes, &g, &v);
	sift_f2_pin_unhold(pin);
	sift_ext_vec_drain(&v, rel_ext, nrel);
}
