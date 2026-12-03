/*
 * col/scope/memo.c - see memo.h
 */
#include "core/cachebudget.h"
#include "postgres.h"

#include "col/scope/memo.h"

void
sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx)
{
	sift_cache_adopt(cx);
	if (slot->cx != NULL)
		sift_cache_delete_context(slot->cx);
	slot->cx = cx;
	slot->used = sift_cache_tick();
	(void) sift_cache_commit();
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
sift_scope_memo_oldest(const void *ring, Size stride, int n)
{
	const SiftScopeMemoSlot *s = oldest_slot((void *) ring, stride, n);

	return s == NULL ? UINT64_MAX : s->used;
}

bool
sift_scope_memo_evict_oldest(void *ring, Size stride, int n)
{
	SiftScopeMemoSlot *s = oldest_slot(ring, stride, n);

	if (s == NULL)
		return false;
	sift_cache_delete_context(s->cx);
	memset(s, 0, stride);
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
