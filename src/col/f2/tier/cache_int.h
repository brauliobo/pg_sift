#ifndef SIFT_COL_F2_TIER_CACHE_INT_H
#define SIFT_COL_F2_TIER_CACHE_INT_H

#include "col/f2/tier/int.h"
#ifndef SIFT_S49_STANDALONE
#include "col/f2/tier/filecache.h"
#endif

typedef struct TierCacheCleanup
{
	MemoryContextCallback cb;
	SiftTierCache *cache;
} TierCacheCleanup;

struct SiftTierCache
{
	MemoryContext cx;
	TierCacheCleanup *cleanup;
	void	   *engine;
	char		dir[480];
	uint64		dir_hash;
	uint64		budget;
	uint32		chunk_bytes;
	uint32		nvme_active_seg;
	uint32		nvme_next_seg;
	bool		use_shm;
	bool		persistent;
	uint8		pad[2];
	SiftTierCacheStats st;
};

extern void sift_tier_phase_visit(int which);
extern uint64 sift_tier_quota_total(const SiftTierCache *c);
extern void sift_tier_cache_quota_add(const SiftTierCache *c, int64 delta);
extern void sift_tier_quota_recalibrate(const SiftTierCache *c, uint64 bytes);

#endif
