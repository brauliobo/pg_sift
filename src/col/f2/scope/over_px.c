/*
 * col/f2/scope/over_px.c - the granules of a part that may hold a pending delete, and the read masks of the keys of a summary read, one read of the summary per span. The bloom of a granule's
 * SEC_TID_INDEX entry tells nothing when the part is in the order of the key and not of the addresses: each granule then has rows in most heap blocks. The granules of the
 * addresses of px are named by the memo of the part (col/f2/scope/tid_memo.c) instead, so a read of the part reads the addresses of those granules only; when naming them costs
 * more than the granules, each granule the read visits is asked for its own addresses.
 */
#include "postgres.h"

#include "col/f2/del/pend.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"

const SiftPendDelIndex *
sift_f2s_slot_pending(SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, const SiftPendDelIndex *pending)
{
	const SiftPendDelIndex *bridge = s->bridge_dead;
	SiftPendDelIndex *both;

	if (bridge == NULL)
		return pending;
	if (pending == NULL)
		return bridge;
	both = MemoryContextAlloc(GetMemoryChunkContext(p), sizeof(*both));
	*both = *bridge;
	both->parent = pending;
	both->tid_min = Min(bridge->tid_min, pending->tid_min);
	both->tid_max = Max(bridge->tid_max, pending->tid_max);
	both->blk_bloom |= pending->blk_bloom;
	return both;
}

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
		for (Size slot = 0; slot < (Size) px->mask + 1; slot++)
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
	(void) sift_f2s_tid_granules(p, s, tids, n, &s->px_gran, &s->px_ngran);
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
	{
		const SiftPartTailView *tv = sift_f2s_tail(p, k);

		if ((tv != NULL ? tv->pd_head : sift_part_pd_head(p->rel, &mr->entries[k])) != InvalidBlockNumber)
			return true;
	}
	for (int i = 0; i < p->n; i++)
		if (!sift_vis_part_inserts_settled(&p->s[i].d, xmin))
			return true;
	return false;
}

static bool
span_same(SiftScopeSpan a, SiftScopeSpan b)
{
	return a.all == b.all && (a.all || (a.lo == b.lo && a.hi_open == b.hi_open && (a.hi_open || a.hi == b.hi)));
}

const SiftScopeReadMask *
sift_f2s_keys_mask(SiftF2ScopeParts *p, const SiftScopeSpan *span)
{
	SiftF2ScopeSpanMask *k;
	MemoryContext old;

	for (int i = 0; i < lengthof(p->keys_mask); i++)
		if (p->keys_mask[i].mask.want != NULL && span_same(p->keys_mask[i].span, *span))
			return &p->keys_mask[i].mask;
	k = &p->keys_mask[p->keys_mask_next++ % lengthof(p->keys_mask)];
	if (k->mask.want != NULL)
		pfree(k->mask.want);
	k->mask = (SiftScopeReadMask) {0};
	k->span = *span;
	old = MemoryContextSwitchTo(GetMemoryChunkContext(p));
	sift_f2s_read_mask(p, p->meta, p->fkeys, p->nfkeys, p->changed, p->nchanged, span, &k->mask);
	MemoryContextSwitchTo(old);
	return &k->mask;
}
