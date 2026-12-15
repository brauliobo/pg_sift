#ifndef SIFT_COL_F2_TIER_CACHE_INT_H
#define SIFT_COL_F2_TIER_CACHE_INT_H

#include "col/f2/tier/int.h"
#ifndef SIFT_S49_STANDALONE
#include "col/f2/tier/filecache.h"
#endif

#define CHUNK_MAGIC 0x4B434653U
#define CACHE_FDS 64

typedef struct Chunk
{
	uint64		hash_hi;
	uint64		hash_lo;
	uint32		idx;
	uint32		bytes;			/* payload bytes: the file is bytes + 8 */
	uint32		seg_id;			/* 0: ephemeral .chk file; > 0: persistent NVMe segment */
	uint32		seg_off;
	uint32		payload_crc;
	struct Chunk *prev;			/* towards the most recently used */
	struct Chunk *next;			/* towards the least recently used */
	struct Chunk *hnext;
	struct timespec mtime;
	uint64		gen;			/* monotonic slot generation assigned on store/adopt; changes across eviction/refill */
	bool		fresh;			/* written by this backend and not opened since: its bytes are the ones it checksummed */
} Chunk;

typedef struct ChunkTrailer
{
	uint32		crc32c;
	uint32		magic;
} ChunkTrailer;

typedef struct ChunkFd
{
	Chunk	   *chunk;
	int			fd;
	uint64		used;
} ChunkFd;

typedef struct TierCacheCleanup
{
	MemoryContextCallback cb;
	SiftTierCache *cache;
} TierCacheCleanup;

struct SiftTierCache
{
	MemoryContext cx;			/* where the cache was opened: the index of chunks lives there, whatever statement reads */
	TierCacheCleanup *cleanup;
	char		dir[480];
	uint64		dir_hash;
	uint64		budget;
	uint32		chunk_bytes;
	Chunk	   *mru;
	Chunk	   *lru;
	Chunk	  **buckets;		/* a power of two of chains, doubled when a chain would average more than three quarters of a chunk */
	uint32		nbuckets;
	SiftTierCacheStats st;
	uint64		store_errors;
	uint64		unsynced_bytes;
	uint64		fd_clock;
	uint64		local_gen;
	uint32		nvme_active_seg;
	uint32		nvme_next_seg;
	uint64		chunk_gen_seq;	/* monotonic sequence for Chunk.gen */
	ChunkFd		fds[CACHE_FDS];
	uint8		shard;
	bool		use_shm;
	bool		persistent;
};

extern uint8 sift_tier_cache_chunk_shard(const Chunk *e);
extern Chunk *sift_tier_cache_find(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx);
extern void sift_tier_cache_drop(SiftTierCache *c, Chunk *e);
extern Chunk *sift_tier_cache_add(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes);
extern void sift_tier_cache_evict_for_quota(SiftTierCache *c, uint64 extra_bytes, bool allow_sync);
extern void sift_tier_cache_chunk_path(const SiftTierCache *c, const Chunk *e, char *out, size_t cap);
extern void sift_tier_cache_close_chunk_fd(ChunkFd *slot);
extern void sift_tier_cache_quota_add(const SiftTierCache *c, int64 delta);
#ifndef SIFT_S49_STANDALONE
extern void sift_tier_cache_publish(SiftTierCache *c, const Chunk *e);
extern void sift_tier_cache_fc_shm_unpin_unlink(uint64 dir_hash, uint64 hi, uint64 lo, uint32 idx);
#endif

extern void sift_tier_cache_touch(SiftTierCache *c, Chunk *e);
extern void sift_tier_cache_evict_down_to(SiftTierCache *c, uint64 bytes);
extern Chunk * sift_tier_cache_adopt_peer(SiftTierCache *c, uint64 hi, uint64 lo, uint32 idx, uint32 bytes);
extern void sift_tier_cache_fetched(SiftTierCache *c, uint64 bytes);

#endif
