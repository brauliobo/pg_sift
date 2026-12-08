/*
 * core/shm/lease_int.h - the shared memory layout of the leases (core/shm/lease.c): a slot of a relation file, its pool of pages, and the vblock leases of the backends.
 */
#ifndef SIFT_SHM_LEASE_INT_H
#define SIFT_SHM_LEASE_INT_H

#include "postgres.h"

#include "storage/lwlock.h"
#include "storage/relfilelocator.h"

#include "core/shm/lease.h"
#include "core/shm/lease_retired.h"
#include "core/shm/manifest_int.h"

#define LEASE_NAME		"sift_shm_lease_3"
#define LEASE_TRANCHE	"sift_shm_lease"
#define LEASE_EVICTING PG_UINT32_MAX
#define SIFT_LEASE_SCALE_CAP	32768U
#define SIFT_LEASE_CLAIM_SHARDS	64U
#define SIFT_TID_SHARDS			128
#define SIFT_TID_PER_SHARD		(SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS)
#define SIFT_UNLEASED_CAP		1024

StaticAssertDecl(SIFT_SHM_TID_LEASES == SIFT_TID_SHARDS * SIFT_TID_PER_SHARD, "TID leases divide evenly into shards");

typedef struct SiftUnleasedEntry
{
	RelFileLocator locator;
	uint32		count;
} SiftUnleasedEntry;

typedef struct SiftTidLeaseIdx
{
	pg_atomic_uint32 overflow[SIFT_TID_SHARDS];
	pg_atomic_uint32 home_shard[SIFT_SHM_TID_LEASES]; /* 0 = in home shard, else home_shard + 1 */
	LWLock		unleased_lock;
	pg_atomic_uint32 unleased_total;
	pg_atomic_uint32 unleased_overflow;
	uint32		unleased_used;	/* entries in unleased[], at most SIFT_UNLEASED_CAP - 1 so a probe always ends on an empty one */
	SiftUnleasedEntry unleased[SIFT_UNLEASED_CAP];
} SiftTidLeaseIdx;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMetaPagePool
{
	pg_atomic_uint64 word;		/* the claim of the slot (16 bits), the fillings since the slot was claimed, 0 for none and from 1 again after 65535 (16 bits), the pages that are in the pool (32 bits, one for each of page[]) */
	pg_atomic_uint32 filling;	/* the claim of the slot (16 bits) and 1 in the lowest bit while a backend takes pages for the pool, else 0 */
	pg_atomic_uint32 page[SIFT_LEASE_PAGES];
} SiftMetaPagePool;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMetaLeaseSlot
{
	pg_atomic_uint64 seq;		/* even: the slot is of the relation file of locator; odd: it is being claimed */
	RelFileLocator locator;
	uint32		live;
	LWLock		lock;
	pg_atomic_uint64 gen_cur pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 gen_end;
	pg_atomic_uint64 vb_cur pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 vb_end;
	SiftMetaPagePool pool;
	pg_atomic_uint64 tick pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* when the slot last asked Block 0 for a chunk or took a page: the one the claim of a full probe window gives up is the oldest */
} SiftMetaLeaseSlot;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftLeaseClaimShard
{
	LWLock		lock;
} SiftLeaseClaimShard;

typedef struct SiftMetaLeaseTable
{
	int			tranche;
	uint32		nslots;			/* power of two >= SIFT_LEASE_SLOTS */
	LWLock		claim_lock;		/* kept in line 0 for layout compatibility; real claims use claim[] shards */
	SiftMetaLeaseSlot slot[SIFT_LEASE_SLOTS];
	SiftLeaseClaimShard claim[SIFT_LEASE_CLAIM_SHARDS];
	SiftRetiredPools retired;
	SiftTidLeaseIdx tid_idx;
	SiftMetaLeaseSlot extra[FLEXIBLE_ARRAY_MEMBER];
} SiftMetaLeaseTable;

#define POOL_MASK(w)	((uint32) (w))
#define POOL_CLAIM(w)	((uint32) ((w) >> 48))
#define POOL_FILLS(w)	((uint16) ((w) >> 32))
#define POOL_FILLS_NEXT(w)	(POOL_FILLS(w) == PG_UINT16_MAX ? 1 : POOL_FILLS(w) + 1)
#define POOL_WORD(claim, count, mask)	(((uint64) (uint16) (claim) << 48) | ((uint64) (uint16) (count) << 32) | (mask))
#define SEQ_CLAIM(seq)	((uint16) ((seq) >> 1))

#endif
