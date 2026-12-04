/*
 * col/f2/compact/wide.c - the wide values a compaction lets go (compact.h). A row the compaction keeps takes its references along; the extents of those of the rows it drops and of the
 * columns dropped since the part was written go to the release list of its manifest edit, as the blocks of its inputs do (SiftF2HostOps.release_wide_ref: none on sift_col).
 */
#include "core/host.h"

#include "utils/rel.h"

#include "col/api/leaf.h"
#include "col/f2/compact/wide.h"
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
	const SiftF2HostOps *host = wide_host(rel);

	if (host == NULL)
		return;
	for (int c = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c) && rb->tag[c] != NULL && rb->xpay[c] != NULL && rb->tag[c][r] == SIFT_COLTAG_WIDE_BLOB && rb->xpay[c][r] != NULL)
			host->release_wide_ref(rel, rb->xpay[c][r], rb->xplen[c][r], v);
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
	if (ev.ext != NULL)
		pfree(ev.ext);
	pfree(tag);
	pfree(kept);
}
