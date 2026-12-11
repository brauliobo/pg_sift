/*
 * core/shm/dhash.h - reusable 64-shard dynamically-growing DSA hash table for multi-tenant SHM registries.
 *
 * Eliminates fixed cluster-wide slot ceilings (manifest combiners, L0 hot slots, retired pools, etc.):
 * 64 cache-line-aligned shards each own an independent LWLock and a dynamically doubled DSA bucket array
 * (64..65,536 buckets/shard) with DSA-allocated entry chains. Safe to embed in any DSM control segment.
 *
 * Raw DSA pointers are never returned unlocked: callers either read/mutate/take under the shard lock
 * (lookup_copy / mutate / take) or acquire a refcounted pin (pin_or_insert / unpin) so concurrent
 * delete/delete_if cannot free memory out from under active users.
 */
#ifndef SIFT_SHM_DHASH_H
#define SIFT_SHM_DHASH_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "core/shm/dsa_attach.h"

#define SIFT_DHASH_SHARDS			64U
#define SIFT_DHASH_INIT_BUCKETS		64U
#define SIFT_DHASH_MAX_BUCKETS		65536U

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmDHashShard
{
	LWLock		lock;
	dsa_pointer buckets_dp;		/* dsa_pointer[nbuckets] in DSA */
	uint32		nbuckets;
	uint32		entries;
} SiftShmDHashShard;

typedef struct SiftShmDHashCtrl
{
	int			tranche;
	uint32		key_size;
	uint32		val_size;
	SiftShmDsa	dsa pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftShmDHashShard shard[SIFT_DHASH_SHARDS];
} SiftShmDHashCtrl;

typedef struct SiftShmDHashLocal
{
	SiftShmDHashCtrl *ctrl;
	dsa_area   *area;
	MemoryContext area_cx;
	bool		exit_registered;
} SiftShmDHashLocal;

typedef struct SiftShmDHashPin
{
	dsa_pointer node_dp;
	void	   *val;
} SiftShmDHashPin;

typedef void (*SiftShmDHashInitValFn) (void *val, void *arg);
typedef void (*SiftShmDHashMutateFn) (void *val, bool created, void *arg);
typedef void (*SiftShmDHashVisitFn) (void *val, void *arg);
typedef bool (*SiftShmDHashMatchFn) (const void *key, const void *val, void *arg);

/* Initialize embedded control table inside a DSM init callback */
extern void sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size);

/* Attach (or lazily create) the DSA backing area for this backend */
extern bool sift_shm_dhash_attach(SiftShmDHashLocal *loc, SiftShmDHashCtrl *ctrl, bool create, const char *ctx_name);

/* Copy entry value into out_val under shared shard lock; returns true if found */
extern bool sift_shm_dhash_lookup_copy(SiftShmDHashLocal *loc, const void *key, uint64 hash, void *out_val);

/* Run visit_fn(val, arg) under the shared shard lock, which keeps the entry: it changes the value only through atomics; returns true if found */
extern bool sift_shm_dhash_visit(SiftShmDHashLocal *loc, const void *key, uint64 hash, SiftShmDHashVisitFn visit_fn, void *arg);

/* Execute mutate_fn(val, created, arg) strictly under exclusive shard lock; inserts if missing when insert_if_missing is true */
extern bool sift_shm_dhash_mutate(SiftShmDHashLocal *loc, const void *key, uint64 hash, bool insert_if_missing,
								  SiftShmDHashMutateFn mutate_fn, void *arg, bool *created);

/* As mutate with an insert, for a cache whose dropped entry only costs work: a shard that holds shard_cap entries drops one of them to take the key */
extern bool sift_shm_dhash_insert_capped(SiftShmDHashLocal *loc, const void *key, uint64 hash, uint32 shard_cap, SiftShmDHashMutateFn mutate_fn, void *arg);

/* Atomically copy value into out_val (if non-NULL) and remove entry under exclusive shard lock; returns true if removed */
extern bool sift_shm_dhash_take(SiftShmDHashLocal *loc, const void *key, uint64 hash, void *out_val);

/* Refcount-pinned lookup or insert for embedded sync values; caller must release via sift_shm_dhash_unpin() */
extern bool sift_shm_dhash_pin_or_insert(SiftShmDHashLocal *loc, const void *key, uint64 hash,
										 SiftShmDHashInitValFn init_fn, void *init_arg,
										 SiftShmDHashPin *pin, bool *created);

/* Release a previously pinned entry, freeing its DSA storage if already deleted from the table */
extern void sift_shm_dhash_unpin(SiftShmDHashLocal *loc, SiftShmDHashPin *pin);

/* Remove entry matching key; returns true if removed */
extern bool sift_shm_dhash_delete(SiftShmDHashLocal *loc, const void *key, uint64 hash);

/* Remove all entries for which match_fn(key, val, arg) returns true across all 64 shards */
extern uint64 sift_shm_dhash_delete_if(SiftShmDHashLocal *loc, SiftShmDHashMatchFn match_fn, void *arg);

/* Detach backend from DSA area (automatically invoked via before_shmem_exit when attached) */
extern void sift_shm_dhash_detach(SiftShmDHashLocal *loc);

#endif
