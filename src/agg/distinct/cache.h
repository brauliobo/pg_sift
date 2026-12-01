#ifndef SIFT_AGG_DISTINCT_CACHE_H
#define SIFT_AGG_DISTINCT_CACHE_H

#include "core/host.h"

#define SIFT_DIST_CACHE_SLOTS	256
#define SIFT_DIST_CACHE_BYTES	64

typedef struct SiftDistCache
{
	uint64		hash;
	uint32		tag;
	uint32		len1;
	uint8		bytes[SIFT_DIST_CACHE_BYTES];
} SiftDistCache;

static inline bool
sift_dist_cache_seen(SiftDistCache *cache, uint64 hash, uint32 tag, const void *bytes, uint32 len)
{
	SiftDistCache *e = &cache[(uint32) hash & (SIFT_DIST_CACHE_SLOTS - 1)];

	if (len > sizeof(e->bytes))
		return false;
	if (e->len1 == len + 1 && e->hash == hash && e->tag == tag && (len == 0 || memcmp(e->bytes, bytes, len) == 0))
		return true;
	e->hash = hash;
	e->tag = tag;
	e->len1 = len + 1;
	if (len != 0)
		memcpy(e->bytes, bytes, len);
	return false;
}

#endif
