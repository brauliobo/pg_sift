#ifndef SIFT_UNIQ_FILTER_H
#define SIFT_UNIQ_FILTER_H

#include "core/cache_lru.h"

typedef struct FilterKey
{
	uint64		part_id;
	RelFileLocator locator;
} FilterKey;

typedef struct FilterEntry
{
	FilterKey	key;
	void	   *filter;
	SiftCacheLruNode node;
} FilterEntry;

static inline void
sift_uniq_filter_forget(SiftCacheLru *cache, const RelFileLocator *locator)
{
	dlist_mutable_iter iter;

	if (cache->htab == NULL)
		return;
	dlist_foreach_modify(iter, &cache->lru)
	{
		FilterEntry *e = dlist_container(FilterEntry, node.lru, iter.cur);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			sift_cache_lru_remove(cache, e);
	}
}

#endif
