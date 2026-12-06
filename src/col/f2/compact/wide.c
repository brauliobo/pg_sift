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

typedef struct WideDropCtx
{
	Relation	rel;
	const SiftF2HostOps *host;
	SiftExtVec *v;
} WideDropCtx;

static void
drop_row_wide_cb(const SiftRowBuf *rb, int col, int row, void *arg)
{
	WideDropCtx *ctx = arg;

	if (rb->xpay != NULL && rb->xpay[col] != NULL && rb->xpay[col][row] != NULL)
		ctx->host->release_wide_ref(ctx->rel, rb->xpay[col][row], rb->xplen[col][row], ctx->v);
}

void
sift_compact_drop_row_wide(Relation rel, const SiftRowBuf *rb, int r, SiftExtVec *v)
{
	const SiftF2HostOps *host = wide_host(rel);
	WideDropCtx ctx = {.rel = rel,.host = host,.v = v};

	if (host == NULL || host->release_wide_ref == NULL)
		return;
	sift_rowbuf_visit_top_tag(rb, SIFT_COLTAG_WIDE_BLOB, r, r + 1, drop_row_wide_cb, &ctx);
}

static bool
drop_cols_wide_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(),
				  const char *ref, uint32 len, void *arg)
{
	WideDropCtx *ctx = arg;

	ctx->host->release_wide_ref(ctx->rel, ref, len, ctx->v);
	return false;
}

void
sift_compact_drop_cols_wide(Relation rel, const SiftGranuleView *v, const SiftColRemap *remap, int r0, int r1, SiftExtent **rel_ext, int *nrel)
{
	const SiftF2HostOps *host = wide_host(rel);
	int			ncols = v->hdr->nchunks - 1;
	bool	   *drop;
	SiftExtVec	ev = {0};
	WideDropCtx ctx = {.rel = rel,.host = host,.v = &ev};

	if (host == NULL || host->release_wide_ref == NULL)
		return;
	drop = palloc(Max(ncols, 1) * sizeof(bool));
	memset(drop, 1, Max(ncols, 1) * sizeof(bool));
	for (int c = 0; c < remap->ncols; c++)
		if (remap->phys[c] >= 0 && remap->phys[c] < ncols)
			drop[remap->phys[c]] = false;
	(void) sift_granule_visit_wide(v, 0, ncols, drop, r0, r1, drop_cols_wide_cb, &ctx);
	sift_ext_vec_drain(&ev, rel_ext, nrel);
	if (ev.ext != NULL)
		pfree(ev.ext);
	pfree(drop);
}
