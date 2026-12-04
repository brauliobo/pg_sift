/*
 * core/cache_lru.h - a backend cache (core/cachebudget.h) of entries found by key in a hash table and dropped least recently used first. An entry is a struct that begins with
 * its key and holds a SiftCacheLruNode; the table and what the entries own live in the cache's own context, made at the first entry.
 */
#ifndef SIFT_CORE_CACHE_LRU_H
#define SIFT_CORE_CACHE_LRU_H

#include "core/host.h"

#include "lib/ilist.h"
#include "utils/hsearch.h"

#include "core/cachebudget.h"

typedef struct SiftCacheLruNode
{
	dlist_node	lru;
	uint64		used;			/* sift_cache_tick() of its last use */
} SiftCacheLruNode;

typedef struct SiftCacheLru
{
	const char *name;			/* the context, "sift cache ..." */
	Size		keysize;
	Size		entrysize;
	Size		node_off;		/* where the SiftCacheLruNode of an entry is */
	void		(*drop) (void *entry);	/* frees what an entry owns; NULL: nothing */
	const SiftCacheKind *kind;
	MemoryContext cx;
	HTAB	   *htab;
	dlist_head	lru;			/* least recently used first */
} SiftCacheLru;

#define SIFT_CACHE_LRU(name, key_t, entry_t, node, drop, kind) {(name), sizeof(key_t), sizeof(entry_t), offsetof(entry_t, node), (drop), (kind)}

/* The entry of key, NULL when there is none; sift_cache_lru_touch marks it used */
extern void *sift_cache_lru_find(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_touch(SiftCacheLru *c, void *entry);

/* The context of the cache, made at its first use: what an entry owns is allocated there before the entry is entered */
extern MemoryContext sift_cache_lru_context(SiftCacheLru *c);

/* The entry of key, the newest: an entry that was there is dropped first and its key kept, a new one has only its key. The caller asked sift_cache_room for it */
extern void *sift_cache_lru_enter(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_remove(SiftCacheLru *c, void *entry);

/* What the budget asks of the cache (SiftCacheKind) */
extern uint64 sift_cache_lru_oldest(SiftCacheLru *c);
extern bool sift_cache_lru_evict(SiftCacheLru *c);
extern void sift_cache_lru_clear(SiftCacheLru *c);

#endif							/* SIFT_CORE_CACHE_LRU_H */
