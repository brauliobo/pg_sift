/*
 * col/f2/scope/over_px.c - the granules of a part that may hold a pending delete, and the read mask the partitions of a summary read are loaded under. The bloom of a granule's
 * SEC_TID_INDEX entry tells nothing when the part is in the order of the key and not of the addresses: each granule then has rows in most heap blocks. The granules of the
 * addresses of px are named by the memo of the part (col/f2/scope/tid_memo.c) instead, so a read of the part reads the addresses of those granules only.
 */
#include "postgres.h"

#include "col/f2/del/pend.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"

/* The addresses of px and of its parents, a palloc'd array of *n */
static uint64 *
px_tids(const SiftPendDelIndex *px, uint32 *n)
{
	uint32		cap = 0;
	uint64	   *out;

	for (const SiftPendDelIndex *x = px; x != NULL; x = x->parent)
		cap += x->n;
	out = palloc(Max(cap, 1) * sizeof(uint64));
	*n = 0;
	for (; px != NULL; px = px->parent)
		for (uint32 slot = 0; slot <= px->mask; slot++)
			if (px->htab[slot] != 0)
				out[(*n)++] = px->htab[slot];
	return out;
}

static void
build_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	uint32		n;
	uint64	   *tids;
	MemoryContext old;

	s->px_gran_built = true;
	if (s->d.ext_flags & SIFT_PART_EXT_SLAB)
		return;
	tids = px_tids(s->px, &n);
	old = MemoryContextSwitchTo(GetMemoryChunkContext(p));
	s->px_ngran = sift_f2s_tid_granules(p, s, tids, n, &s->px_gran);
	MemoryContextSwitchTo(old);
	pfree(tids);
}

bool
sift_f2s_px_may_hit(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftTidIndexEntry *tix)
{
	if (!sift_pdel_idx_may_hit_granule(s->px, tix))
		return false;
	if (!s->px_gran_built)
		build_granules(p, s);
	return s->px_gran == NULL || bsearch(&g, s->px_gran, s->px_ngran, sizeof(uint32), sift_cmp_u32) != NULL;
}

bool
sift_f2s_pend_need_mask(const SiftF2ScopeParts *p, const SiftManifestRead *mr)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);

	for (int k = 0; k < mr->n; k++)
		if (mr->entries[k].pend_del_blk != InvalidBlockNumber)
			return true;
	for (int i = 0; i < p->n; i++)
		if (!sift_vis_part_inserts_settled(&p->s[i].d, xmin))
			return true;
	return false;
}

void
sift_f2s_paths_mask(SiftF2ScopeParts *p, const SiftScopeMeta *m, SiftScopeReadMask *mask)
{
	const SiftScopeSpan all = {.all = true};

	if (p->open_mask.want != NULL && p->nchanged == 0 && p->added_span.all)
		*mask = p->open_mask;
	else
	{
		if (p->open_mask.want != NULL)
			pfree(p->open_mask.want);
		sift_f2s_read_mask(p, m, p->fkeys, p->nfkeys, p->changed, p->nchanged, &all, mask);
	}
	p->open_mask = (SiftScopeReadMask) {0};
}
