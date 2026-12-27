/*
 * core/cache_slot.h - the entries of a backend cache (core/cachebudget.h) that a reader holds while it runs.
 *
 * An entry begins with a SiftCacheSlot. A reader that keeps a pointer into an entry past a call that may make room in the budget pins it (sift_pin_cache_pin) to a context of
 * its own: no eviction picks it, a drop only marks it stale (no lookup finds it again), and the last unpin drops it, at sift_pin_cache_unpin or when that context is reset or
 * deleted, an error included. A cache whose readers copy what they find out at once takes no pins and uses the same calls. A SiftPinCache is the fixed array of entries
 * of one cache, with what the budget asks of it: its oldest entry nobody pins, the eviction of that entry, the drop of all of them and their bytes.
 */
#ifndef SIFT_CORE_CACHE_SLOT_H
#define SIFT_CORE_CACHE_SLOT_H

#include "core/cache_lru.h"

#ifdef SIFT_TESTING
extern uint64 sift_test_victim_visits;
#endif

typedef struct SiftCacheSlot
{
	dlist_node	node;
	MemoryContext cx;			/* the bytes of the entry, adopted by the budget; NULL for an entry that keeps none */
	uint64		used;			/* sift_cache_tick() of its last use */
	uint32		pins;
	bool		in_use;
	bool		stale;			/* dropped while pinned: no lookup finds it, the last unpin drops it */
} SiftCacheSlot;

typedef struct SiftPinCache
{
	void	   *slots;			/* n entries of stride bytes, each beginning with its SiftCacheSlot; NULL for a cache that indexes its entries itself */
	Size		stride;
	int			n;
	void		(*release) (SiftCacheSlot *s);	/* frees what an entry nobody pins owns beyond its context and forgets it; NULL: the context goes, the entry is zeroed */
	SiftPinLru	lru;
} SiftPinCache;

#define SIFT_PIN_CACHE(arr, release) {(arr), sizeof((arr)[0]), lengthof(arr), (release)}

/* the least recently used entry nobody pins, NULL when there is none */
extern uint64 sift_pin_cache_oldest(void *ctx);
extern bool sift_pin_cache_evict_one(void *ctx);
extern void sift_pin_cache_drop_if(SiftPinCache *c, bool (*hit) (const SiftCacheSlot *s, const void *arg), const void *arg);

#endif
