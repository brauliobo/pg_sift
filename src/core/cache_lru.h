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
	const char *htab_name;		/* hash table context name; NULL reuses name */
	Size		keysize;
	Size		entrysize;
	Size		node_off;		/* where the SiftCacheLruNode of an entry is */
	void		(*drop) (void *entry);	/* frees what an entry owns; NULL: nothing */
	const SiftCacheKind *kind;
	MemoryContext cx;
	HTAB	   *htab;
	dlist_head	lru;			/* least recently used first */
} SiftCacheLru;

#define SIFT_CACHE_LRU(cname, key_t, entry_t, cnode, cdrop, ckind) \
	{.name = (cname), .keysize = sizeof(key_t), .entrysize = sizeof(entry_t), \
	 .node_off = offsetof(entry_t, cnode), .drop = (cdrop), .kind = (ckind)}

/* The entry of key, NULL when there is none; sift_cache_lru_touch marks it used */
extern void *sift_cache_lru_find(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_touch(SiftCacheLru *c, void *entry);

/* The context of the cache, made at its first use: what an entry owns is allocated there before the entry is entered */
extern MemoryContext sift_cache_lru_context(SiftCacheLru *c);

/* The entry of key, the newest: an entry that was there is dropped first and its key kept, a new one has only its key. The caller asked sift_cache_room for it */
extern void *sift_cache_lru_enter(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_remove(SiftCacheLru *c, void *entry);

/* What the budget asks of the cache (SiftCacheKind) */
extern uint64 sift_cache_lru_oldest(void *ctx);
extern bool sift_cache_lru_evict(void *ctx);
extern void sift_cache_lru_clear(void *ctx);

#define SIFT_CACHE_LRU_KIND(kind_name, lru_ptr) {(kind_name), sift_cache_lru_oldest, sift_cache_lru_evict, sift_cache_lru_clear, NULL, NULL, (lru_ptr)}

#endif							/* SIFT_CORE_CACHE_LRU_H */
