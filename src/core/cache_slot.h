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

typedef struct SiftCachePin
{
	MemoryContextCallback cb;
	void		(*release) (void *arg);
	void	   *arg;
} SiftCachePin;

static inline bool
sift_cache_slot_live(const SiftCacheSlot *s)
{
	return s->in_use && !s->stale;
}

/* frees the entry, or when it is pinned marks it stale for its last unpin */
extern void sift_pin_cache_drop(SiftPinCache *c, SiftCacheSlot *s);

/* the least recently used entry nobody pins, NULL when there is none */
extern SiftCacheSlot *sift_pin_cache_victim(SiftPinCache *c);
extern uint64 sift_pin_cache_oldest(void *ctx);
extern bool sift_pin_cache_evict_one(void *ctx);
extern void sift_pin_cache_drop_all(void *ctx);
extern void sift_pin_cache_drop_if(SiftPinCache *c, bool (*hit) (const SiftCacheSlot *s, const void *arg), const void *arg);
extern Size sift_pin_cache_bytes(void *ctx);

#define SIFT_PIN_CACHE_KIND(kind_name, pool_ptr, counts_ptr) {(kind_name), sift_pin_cache_oldest, sift_pin_cache_evict_one, sift_pin_cache_drop_all, (counts_ptr), sift_pin_cache_bytes, (pool_ptr)}

/* a vacant entry, the oldest one nobody pins dropped when every entry is in use; NULL when all are pinned */
extern SiftCacheSlot *sift_pin_cache_claim(SiftPinCache *c);

/* sift_pin_cache_claim for an entry that replaces the entries same finds for key */
extern SiftCacheSlot *sift_pin_cache_replace(SiftPinCache *c, bool (*same) (const SiftCacheSlot *s, const void *key), const void *key);

/* stamps a filled entry in use, after its context was adopted by the budget */
extern void sift_pin_cache_touch(SiftPinCache *c, SiftCacheSlot *s);
extern void sift_pin_cache_fill(SiftPinCache *c, SiftCacheSlot *s, MemoryContext cx);

extern SiftCachePin *sift_pin_cache_pin(SiftPinCache *c, SiftCacheSlot *s, MemoryContext reader);
extern void sift_cache_pin_register(SiftCachePin *pin, MemoryContext reader, void (*release) (void *), void *arg);
extern void sift_pin_cache_unpin(SiftCachePin *pin);

typedef struct SiftRegistry
{
	HTAB	   *table;
	Size		offset;
} SiftRegistry;

typedef struct SiftRegistryLink
{
	dlist_node	node;
	void	   *value;
} SiftRegistryLink;

extern void sift_registry_add(SiftRegistry *reg, const void *key, Size keysize, SiftRegistryLink *link, void *value);
extern void *sift_registry_find(SiftRegistry *reg, const void *key);
extern void sift_registry_remove(SiftRegistry *reg, const void *key, SiftRegistryLink *link);

#endif
