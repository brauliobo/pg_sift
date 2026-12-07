/*
 * col/scope/memo.c - see memo.h
 */
#include "core/cachebudget.h"
#include "postgres.h"

#include "col/scope/memo.h"

bool
sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx)
{
	if (sift_cache_limit_bytes() == 0 || !sift_cache_room(MemoryContextMemAllocated(cx, true)))
	{
		sift_cache_adopt_in(cx, TopTransactionContext);
		if (slot->cx != NULL)
			sift_cache_delete_context(slot->cx);
		slot->cx = NULL;
		return false;
	}
	sift_cache_adopt(cx);
	if (slot->cx != NULL)
		sift_cache_delete_context(slot->cx);
	slot->cx = cx;
	slot->used = sift_cache_tick();
	if (!sift_cache_commit())
	{
		sift_cache_adopt_in(cx, TopTransactionContext);
		slot->cx = NULL;
		return false;
	}
	return true;
}

static SiftScopeMemoSlot *
oldest_slot(void *ring, Size stride, int n)
{
	SiftScopeMemoSlot *victim = NULL;

	for (int i = 0; i < n; i++)
	{
		SiftScopeMemoSlot *s = (SiftScopeMemoSlot *) ((char *) ring + i * stride);

		if (s->cx != NULL && !sift_cache_used_in_xact(s->used) && (victim == NULL || s->used < victim->used))
			victim = s;
	}
	return victim;
}

uint64
sift_scope_memo_oldest(void *ctx)
{
	const SiftScopeMemoRing *r = ctx;
	const SiftScopeMemoSlot *s = oldest_slot(r->ring, r->stride, r->n);

	return s == NULL ? UINT64_MAX : s->used;
}

bool
sift_scope_memo_evict_oldest(void *ctx)
{
	const SiftScopeMemoRing *r = ctx;
	SiftScopeMemoSlot *s = oldest_slot(r->ring, r->stride, r->n);

	if (s == NULL)
		return false;
	sift_cache_delete_context(s->cx);
	memset(s, 0, r->stride);
	return true;
}

void
sift_scope_memo_register(bool *registered, const SiftCacheKind *kind)
{
	if (*registered)
		return;
	sift_cache_register(kind);
	*registered = true;
}
