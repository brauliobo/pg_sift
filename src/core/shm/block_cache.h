/*
 * core/shm/block_cache.h - unified DSA-backed shared columnar block, mark, zone-map,
 * part-header, and dictionary cache across all backends of a PostgreSQL cluster.
 *
 * Immutable compressed or decoded column chunks, wide-part headers, granule marks,
 * zone maps, and parsed dictionaries of all sizes live in a single sharded DSA-backed
 * cache governed by sift.shared_cache_kb and sift.max_server_memory_usage. Readers pin
 * entries zero-copy in place and unpin via ResourceOwner (or session lifetime hooks).
 */
#ifndef SIFT_SHM_BLOCK_CACHE_H
#define SIFT_SHM_BLOCK_CACHE_H

#include "postgres.h"

#include "storage/relfilelocator.h"
#include "utils/dsa.h"

struct ResourceOwnerData;

typedef enum SiftShmBlockKind
{
	SIFT_SHM_BLK_CHUNK = 0,		/* immutable compressed or decoded column chunk */
	SIFT_SHM_BLK_PART_HDR = 1,	/* part header / wide-part descriptor */
	SIFT_SHM_BLK_ZONE_MAP = 2,	/* granule zone map / leaf summary */
	SIFT_SHM_BLK_MARKS = 3,		/* primary-index granule marks */
	SIFT_SHM_BLK_DICT = 4,		/* parsed or raw column dictionary (all sizes) */
	SIFT_SHM_BLK_RAW = 5,		/* generic immutable shared payload */
	SIFT_SHM_BLK_NKINDS
} SiftShmBlockKind;

#define SIFT_SHM_BLK_F_COMPRESSED	(1U << 0)
#define SIFT_SHM_BLK_F_DECODED		(1U << 1)
#define SIFT_SHM_BLK_F_F21			(1U << 2)

/* Fixed-width zero-padded cache key (32 bytes). Always initialize via sift_shm_block_key_init*(). */
typedef struct SiftShmBlockKey
{
	RelFileLocator locator;
	uint32		block_id;		/* header_blk, column id, or block number */
	uint64		part_gen;		/* immutable part / segment generation or stamp */
	uint32		sub_id;			/* granule, unit, stream, section tag, or sub-block id */
	uint8		kind;			/* SiftShmBlockKind */
	uint8		fork_num;		/* ForkNumber (MAIN_FORKNUM = 0, FSM, VM, INIT) */
	uint16		flags;			/* SIFT_SHM_BLK_F_* */
} SiftShmBlockKey;

StaticAssertDecl(sizeof(SiftShmBlockKey) == 32, "SiftShmBlockKey must have no padding");

static inline void
sift_shm_block_key_init_fork(SiftShmBlockKey *key, const RelFileLocator *loc,
							 uint64 part_gen, uint32 block_id, uint32 sub_id,
							 SiftShmBlockKind kind, uint8 fork_num, uint16 flags)
{
	memset(key, 0, sizeof(*key));
	key->locator = *loc;
	key->part_gen = part_gen;
	key->block_id = block_id;
	key->sub_id = sub_id;
	key->kind = (uint8) kind;
	key->fork_num = fork_num;
	key->flags = flags;
}

static inline void
sift_shm_block_key_init(SiftShmBlockKey *key, const RelFileLocator *loc,
						uint64 part_gen, uint32 block_id, uint32 sub_id,
						SiftShmBlockKind kind, uint16 flags)
{
	sift_shm_block_key_init_fork(key, loc, part_gen, block_id, sub_id, kind, 0, flags);
}

/* Zero-copy handle to a pinned block in shared DSA memory. */
typedef struct SiftShmBlockPin
{
	const void *data;			/* read-only pointer into shared DSA payload */
	uint32		bytes;			/* payload size in bytes */
	uint32		codec_tag;		/* caller-defined codec / format tag */
	uint32		aux_meta;		/* caller-defined auxiliary metadata */
	dsa_pointer entry_dp;		/* opaque DSA pointer of entry */
	uint32		shard;			/* shard index (0 .. SIFT_BC_SHARDS - 1) */
	bool		session_pin;	/* true: tracked by session exit list, not ResourceOwner */
	struct ResourceOwnerData *owner;	/* ResourceOwner that remembers this pin when !session_pin */
} SiftShmBlockPin;

typedef struct SiftShmBlockCacheStats
{
	uint64		live_entries;
	uint64		live_bytes;
	uint64		pinned_entries;
	uint64		hits;
	uint64		misses;
	uint64		evictions;
	uint64		kind_entries[SIFT_SHM_BLK_NKINDS];
	uint64		kind_bytes[SIFT_SHM_BLK_NKINDS];
	uint64		area_bytes;
	uint32		area_users;
} SiftShmBlockCacheStats;

/* Register DROP/TRUNCATE/REINDEX/DROP DATABASE invalidators at library load (_PG_init). */
extern void sift_shm_block_cache_init(void);

/* True when shared caching is enabled (sift.shared_cache_kb > 0). */
extern bool sift_shm_block_cache_enabled(void);

/* Ensure the shared block cache and DSA area are attached before entering parallel mode. */
extern bool sift_shm_block_cache_prepare(void);

/* Look up and pin a block zero-copy in CurrentResourceOwner. Returns false on miss. */
extern bool sift_shm_block_cache_get(const SiftShmBlockKey *key, SiftShmBlockPin *pin);

/* Explicit pin alias for get (zero-copy pin registered with CurrentResourceOwner). */
extern bool sift_shm_block_cache_pin(const SiftShmBlockKey *key, SiftShmBlockPin *pin);

/* Pin a block with session lifetime (not bound to CurrentResourceOwner; unpin explicitly or via MemoryContextCallback). */
extern bool sift_shm_block_cache_pin_session(const SiftShmBlockKey *key, SiftShmBlockPin *pin);

/* Release a previously acquired pin (safe to call on a zeroed/already-unpinned handle). */
extern void sift_shm_block_cache_unpin(SiftShmBlockPin *pin);

/*
 * Insert an immutable block into the unified shared cache. Evicts cold unpinned entries
 * across shards if the shared budget is tight. If out_pin != NULL, returns a ResourceOwner-
 * tracked pin to the stored (or already-present) block; returns true if cached (or already present).
 */
extern bool sift_shm_block_cache_put(const SiftShmBlockKey *key, const void *data, uint32 bytes,
									 uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin);

/* Single-flight helper: returns existing pinned entry if already cached, else inserts and pins it. */
extern bool sift_shm_block_cache_put_or_get(const SiftShmBlockKey *key, const void *data, uint32 bytes,
											uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin);

/* Insert and optionally return a session-lifetime pin. */
extern bool sift_shm_block_cache_put_session(const SiftShmBlockKey *key, const void *data, uint32 bytes,
											 uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin);

/* Invalidate all cached blocks of a dropped/reindexed/truncated relation or database. */
extern void sift_shm_block_cache_invalidate_rel(const RelFileLocator *locator);
extern void sift_shm_block_cache_invalidate_db(Oid db);

/* Evict at least target_bytes of cold unpinned entries across shards; returns bytes reclaimed. */
extern Size sift_shm_block_cache_evict_bytes(Size target_bytes);

/* Snapshot cluster-wide block cache statistics. */
extern void sift_shm_block_cache_stats(SiftShmBlockCacheStats *stats);

#endif							/* SIFT_SHM_BLOCK_CACHE_H */
