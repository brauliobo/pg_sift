/*
 * col/scope/memo.h - the rings of memos of the scopes (legs, specs, groups) in the budget of core/cachebudget.h: each entry starts with a SiftScopeMemoSlot, the context of what it keeps and
 * when it was last used, and a ring is a SiftCacheKind that gives its oldest entry that no statement of the transaction used back, whole.
 */
#ifndef SIFT_SCOPE_MEMO_H
#define SIFT_SCOPE_MEMO_H

#include "utils/memutils.h"

#include "core/cachebudget.h"

typedef struct SiftScopeMemoSlot
{
	MemoryContext cx;			/* NULL: the slot was never filled */
	uint64		used;
} SiftScopeMemoSlot;

typedef struct SiftScopeMemoRing
{
	void	   *ring;
	Size		stride;
	int			n;
} SiftScopeMemoRing;

#define SIFT_SCOPE_MEMO_RING(arr) {(arr), sizeof((arr)[0]), lengthof(arr)}
#define SIFT_SCOPE_MEMO_KIND(kind_name, ring_ptr) {(kind_name), sift_scope_memo_oldest, sift_scope_memo_evict_oldest, NULL, NULL, NULL, (ring_ptr)}

/* The slot keeps cx, filled under the statement (sift_cache_create_context_in), in place of what it kept; returns true if kept, false if adopted in TopTransactionContext and slot cleared */
extern bool sift_scope_memo_publish(SiftScopeMemoSlot *slot, MemoryContext cx);
extern uint64 sift_scope_memo_oldest(void *ctx);
extern bool sift_scope_memo_evict_oldest(void *ctx);
extern void sift_scope_memo_register(bool *registered, const SiftCacheKind *kind);

#endif
