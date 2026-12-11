/*
 * core/shm/dhash.c - 64-shard dynamically-growing DSA hash table (core/shm/dhash.h).
 */
#include "postgres.h"

#include "access/xlog.h"
#include "miscadmin.h"
#include "storage/ipc.h"
#include "utils/memutils.h"

#include "core/cachebudget.h"
#include "core/shm/budget.h"
#include "core/shm/dsa_attach.h"
#include "core/shm/dhash.h"

typedef struct DHashNode
{
	dsa_pointer self_dp;
	dsa_pointer next_dp;
	uint64		hash;
	pg_atomic_uint32 refcount;	/* 1 for hash-table ownership + 1 per active SiftShmDHashPin */
	uint32		pad;
	/* Followed by MAXALIGN(key_size) bytes of key, then MAXALIGN(val_size) bytes of value */
} DHashNode;

static inline Size
dhash_key_off(void)
{
	return MAXALIGN(sizeof(DHashNode));
}

static inline Size
dhash_val_off(const SiftShmDHashCtrl *ctrl)
{
	return dhash_key_off() + MAXALIGN(ctrl->key_size);
}

static inline Size
dhash_node_bytes(const SiftShmDHashCtrl *ctrl)
{
	return dhash_val_off(ctrl) + MAXALIGN(ctrl->val_size);
}

static inline void *
dhash_node_key(DHashNode *n)
{
	return (char *) n + dhash_key_off();
}

static inline void *
dhash_node_val(const SiftShmDHashCtrl *ctrl, DHashNode *n)
{
	return (char *) n + dhash_val_off(ctrl);
}

static inline uint32
dhash_shard_idx(uint64 hash)
{
	return (uint32) (hash & (SIFT_DHASH_SHARDS - 1));
}

static inline uint32
dhash_bucket_idx(uint64 hash, uint32 nbuckets)
{
	return (uint32) ((hash >> 6) & (nbuckets - 1));
}

static inline void
dhash_node_decref(dsa_area *a, dsa_pointer dp, DHashNode *n)
{
	if (pg_atomic_sub_fetch_u32(&n->refcount, 1) == 0)
		dsa_free(a, dp);
}

void
sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size)
{
	memset(ctrl, 0, sizeof(*ctrl));
	ctrl->tranche = tranche;
	ctrl->key_size = key_size;
	ctrl->val_size = val_size;
	sift_shm_dsa_init(&ctrl->dsa, tranche);
	for (uint32 i = 0; i < SIFT_DHASH_SHARDS; i++)
	{
		LWLockInitialize(&ctrl->shard[i].lock, tranche);
		ctrl->shard[i].buckets_dp = InvalidDsaPointer;
	}
}

static void
dhash_exit_cb(int code, Datum arg)
{
	sift_shm_dhash_detach((SiftShmDHashLocal *) DatumGetPointer(arg));
}

bool
sift_shm_dhash_attach(SiftShmDHashLocal *loc, SiftShmDHashCtrl *ctrl, bool create, const char *ctx_name)
{
	if (loc->area != NULL)
		return true;
	if (ctrl == NULL || sift_shm_dsa_attach(&ctrl->dsa, ctrl->tranche, &loc->area, &loc->area_cx, &loc->exit_registered,
							   create && !IsInParallelMode(), true, ctx_name, NULL, dhash_exit_cb, PointerGetDatum(loc)) == NULL)
		return false;
	loc->ctrl = ctrl;
	return true;
}

static bool
dhash_shard_ensure_buckets(dsa_area *a, SiftShmDHashShard *sh)
{
	uint32		new_nb;
	dsa_pointer new_dp;
	dsa_pointer *new_b;

	if (sh->buckets_dp != InvalidDsaPointer)
	{
		if (sh->entries < sh->nbuckets * 2 || sh->nbuckets >= SIFT_DHASH_MAX_BUCKETS)
			return true;
		new_nb = Min(sh->nbuckets * 2, SIFT_DHASH_MAX_BUCKETS);
	}
	else
		new_nb = SIFT_DHASH_INIT_BUCKETS;

	new_dp = dsa_allocate_extended(a, (Size) new_nb * sizeof(dsa_pointer), DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);
	if (new_dp == InvalidDsaPointer)
		return sh->buckets_dp != InvalidDsaPointer;
	new_b = dsa_get_address(a, new_dp);
	if (sh->buckets_dp != InvalidDsaPointer)
	{
		dsa_pointer *old_b = dsa_get_address(a, sh->buckets_dp);

		for (uint32 i = 0; i < sh->nbuckets; i++)
		{
			dsa_pointer dp = old_b[i];

			while (dp != InvalidDsaPointer)
			{
				DHashNode  *n = dsa_get_address(a, dp);
				dsa_pointer next = n->next_dp;
				uint32		nb = dhash_bucket_idx(n->hash, new_nb);

				n->next_dp = new_b[nb];
				new_b[nb] = dp;
				dp = next;
			}
		}
		dsa_free(a, sh->buckets_dp);
	}
	sh->buckets_dp = new_dp;
	sh->nbuckets = new_nb;
	return true;
}

static DHashNode *
dhash_find_locked(dsa_area *a, const SiftShmDHashCtrl *ctrl, SiftShmDHashShard *sh, const void *key, uint64 hash)
{
	dsa_pointer *buckets;
	dsa_pointer dp;

	if (sh->buckets_dp == InvalidDsaPointer || sh->nbuckets == 0)
		return NULL;
	buckets = dsa_get_address(a, sh->buckets_dp);
	for (dp = buckets[dhash_bucket_idx(hash, sh->nbuckets)]; dp != InvalidDsaPointer;)
	{
		DHashNode  *n = dsa_get_address(a, dp);

		if (n->hash == hash && memcmp(dhash_node_key(n), key, ctrl->key_size) == 0)
			return n;
		dp = n->next_dp;
	}
	return NULL;
}

bool
sift_shm_dhash_lookup_copy(SiftShmDHashLocal *loc, const void *key, uint64 hash, void *out_val)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;
	SiftShmDHashShard *sh;
	DHashNode  *n;
	bool		found = false;

	if (loc->area == NULL || ctrl == NULL)
		return false;
	sh = &ctrl->shard[dhash_shard_idx(hash)];
	LWLockAcquire(&sh->lock, LW_SHARED);
	n = dhash_find_locked(loc->area, ctrl, sh, key, hash);
	if (n != NULL)
	{
		if (out_val != NULL && ctrl->val_size > 0)
			memcpy(out_val, dhash_node_val(ctrl, n), ctrl->val_size);
		found = true;
	}
	LWLockRelease(&sh->lock);
	return found;
}

bool
sift_shm_dhash_visit(SiftShmDHashLocal *loc, const void *key, uint64 hash, SiftShmDHashVisitFn visit_fn, void *arg)
{
	SiftShmDHashShard *sh;
	DHashNode  *n;

	if (loc->area == NULL || loc->ctrl == NULL)
		return false;
	sh = &loc->ctrl->shard[dhash_shard_idx(hash)];
	LWLockAcquire(&sh->lock, LW_SHARED);
	n = dhash_find_locked(loc->area, loc->ctrl, sh, key, hash);
	if (n != NULL)
		visit_fn(dhash_node_val(loc->ctrl, n), arg);
	LWLockRelease(&sh->lock);
	return n != NULL;
}

/* Unlinks the first entry of the shard from bucket b on, to make room for one more */
static void
dhash_evict_one(dsa_area *a, SiftShmDHashShard *sh, uint32 b)
{
	dsa_pointer *buckets = dsa_get_address(a, sh->buckets_dp);

	for (uint32 i = 0; i < sh->nbuckets; i++)
	{
		dsa_pointer *link = &buckets[(b + i) % sh->nbuckets];

		if (*link != InvalidDsaPointer)
		{
			dsa_pointer victim = *link;
			DHashNode  *n = dsa_get_address(a, victim);

			*link = n->next_dp;
			n->next_dp = InvalidDsaPointer;
			sh->entries--;
			dhash_node_decref(a, victim, n);
			return;
		}
	}
}

static bool
dhash_mutate(SiftShmDHashLocal *loc, const void *key, uint64 hash, bool insert_if_missing, uint32 shard_cap,
			 SiftShmDHashMutateFn mutate_fn, void *arg, bool *created)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;
	SiftShmDHashShard *sh;
	DHashNode  *node;
	bool		is_new = false;

	if (created != NULL)
		*created = false;
	if (loc->area == NULL || ctrl == NULL)
		return false;
	sh = &ctrl->shard[dhash_shard_idx(hash)];
	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	node = dhash_find_locked(loc->area, ctrl, sh, key, hash);
	if (node == NULL)
	{
		dsa_pointer *buckets;
		dsa_pointer dp;
		uint32		b;

		if (!insert_if_missing || !dhash_shard_ensure_buckets(loc->area, sh))
		{
			LWLockRelease(&sh->lock);
			return false;
		}
		if (shard_cap > 0 && sh->entries >= shard_cap)
			dhash_evict_one(loc->area, sh, dhash_bucket_idx(hash, sh->nbuckets));
		dp = dsa_allocate_extended(loc->area, dhash_node_bytes(ctrl), DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);
		if (dp == InvalidDsaPointer)
		{
			LWLockRelease(&sh->lock);
			return false;
		}
		node = dsa_get_address(loc->area, dp);
		node->self_dp = dp;
		node->hash = hash;
		pg_atomic_init_u32(&node->refcount, 1);
		memcpy(dhash_node_key(node), key, ctrl->key_size);
		buckets = dsa_get_address(loc->area, sh->buckets_dp);
		b = dhash_bucket_idx(hash, sh->nbuckets);
		node->next_dp = buckets[b];
		buckets[b] = dp;
		sh->entries++;
		is_new = true;
	}
	if (mutate_fn != NULL)
		mutate_fn(dhash_node_val(ctrl, node), is_new, arg);
	LWLockRelease(&sh->lock);
	if (created != NULL)
		*created = is_new;
	return true;
}

bool
sift_shm_dhash_mutate(SiftShmDHashLocal *loc, const void *key, uint64 hash, bool insert_if_missing,
					  SiftShmDHashMutateFn mutate_fn, void *arg, bool *created)
{
	return dhash_mutate(loc, key, hash, insert_if_missing, 0, mutate_fn, arg, created);
}

bool
sift_shm_dhash_insert_capped(SiftShmDHashLocal *loc, const void *key, uint64 hash, uint32 shard_cap, SiftShmDHashMutateFn mutate_fn, void *arg)
{
	return dhash_mutate(loc, key, hash, true, shard_cap, mutate_fn, arg, NULL);
}

bool
sift_shm_dhash_take(SiftShmDHashLocal *loc, const void *key, uint64 hash, void *out_val)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;
	SiftShmDHashShard *sh;
	bool		removed = false;

	if (loc->area == NULL || ctrl == NULL)
		return false;
	sh = &ctrl->shard[dhash_shard_idx(hash)];
	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	if (sh->buckets_dp != InvalidDsaPointer && sh->nbuckets > 0)
	{
		dsa_pointer *buckets = dsa_get_address(loc->area, sh->buckets_dp);
		dsa_pointer *link = &buckets[dhash_bucket_idx(hash, sh->nbuckets)];

		while (*link != InvalidDsaPointer)
		{
			DHashNode  *n = dsa_get_address(loc->area, *link);

			if (n->hash == hash && memcmp(dhash_node_key(n), key, ctrl->key_size) == 0)
			{
				dsa_pointer victim = *link;

				if (out_val != NULL && ctrl->val_size > 0)
					memcpy(out_val, dhash_node_val(ctrl, n), ctrl->val_size);
				*link = n->next_dp;
				n->next_dp = InvalidDsaPointer;
				sh->entries--;
				dhash_node_decref(loc->area, victim, n);
				removed = true;
				break;
			}
			link = &n->next_dp;
		}
	}
	LWLockRelease(&sh->lock);
	return removed;
}

bool
sift_shm_dhash_pin_or_insert(SiftShmDHashLocal *loc, const void *key, uint64 hash,
							 SiftShmDHashInitValFn init_fn, void *init_arg,
							 SiftShmDHashPin *pin, bool *created)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;
	SiftShmDHashShard *sh;
	DHashNode  *node;

	memset(pin, 0, sizeof(*pin));
	if (created != NULL)
		*created = false;
	if (loc->area == NULL || ctrl == NULL)
		return false;

	sh = &ctrl->shard[dhash_shard_idx(hash)];
	/* Fast shared lookup + pin under shard lock */
	LWLockAcquire(&sh->lock, LW_SHARED);
	node = dhash_find_locked(loc->area, ctrl, sh, key, hash);
	if (node != NULL)
	{
		pg_atomic_fetch_add_u32(&node->refcount, 1);
		pin->node_dp = node->self_dp;
		pin->val = dhash_node_val(ctrl, node);
		LWLockRelease(&sh->lock);
		return true;
	}
	LWLockRelease(&sh->lock);

	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	if (!dhash_shard_ensure_buckets(loc->area, sh))
	{
		LWLockRelease(&sh->lock);
		return false;
	}
	node = dhash_find_locked(loc->area, ctrl, sh, key, hash);
	if (node != NULL)
	{
		pg_atomic_fetch_add_u32(&node->refcount, 1);
		pin->node_dp = node->self_dp;
		pin->val = dhash_node_val(ctrl, node);
		LWLockRelease(&sh->lock);
		return true;
	}
	{
		dsa_pointer *buckets = dsa_get_address(loc->area, sh->buckets_dp);
		uint32		b = dhash_bucket_idx(hash, sh->nbuckets);
		dsa_pointer dp = dsa_allocate_extended(loc->area, dhash_node_bytes(ctrl), DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);
		void	   *val;

		if (dp == InvalidDsaPointer)
		{
			LWLockRelease(&sh->lock);
			return false;
		}
		node = dsa_get_address(loc->area, dp);
		node->self_dp = dp;
		node->hash = hash;
		pg_atomic_init_u32(&node->refcount, 2);	/* 1 for table + 1 for caller pin */
		memcpy(dhash_node_key(node), key, ctrl->key_size);
		val = dhash_node_val(ctrl, node);
		if (init_fn != NULL)
			init_fn(val, init_arg);
		node->next_dp = buckets[b];
		buckets[b] = dp;
		sh->entries++;
		pin->node_dp = dp;
		pin->val = val;
	}
	LWLockRelease(&sh->lock);
	if (created != NULL)
		*created = true;
	return true;
}

void
sift_shm_dhash_unpin(SiftShmDHashLocal *loc, SiftShmDHashPin *pin)
{
	dsa_pointer dp;

	if (pin == NULL || pin->node_dp == InvalidDsaPointer)
		return;
	dp = pin->node_dp;
	pin->node_dp = InvalidDsaPointer;
	pin->val = NULL;
	if (loc != NULL && loc->area != NULL)
		dhash_node_decref(loc->area, dp, dsa_get_address(loc->area, dp));
}

bool
sift_shm_dhash_delete(SiftShmDHashLocal *loc, const void *key, uint64 hash)
{
	return sift_shm_dhash_take(loc, key, hash, NULL);
}

uint64
sift_shm_dhash_delete_if(SiftShmDHashLocal *loc, SiftShmDHashMatchFn match_fn, void *arg)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;
	uint64		removed = 0;

	if (loc->area == NULL || ctrl == NULL)
		return 0;
	for (uint32 s = 0; s < SIFT_DHASH_SHARDS; s++)
	{
		SiftShmDHashShard *sh = &ctrl->shard[s];

		LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
		if (sh->buckets_dp != InvalidDsaPointer && sh->entries > 0)
		{
			dsa_pointer *buckets = dsa_get_address(loc->area, sh->buckets_dp);

			for (uint32 i = 0; i < sh->nbuckets; i++)
			{
				dsa_pointer *link = &buckets[i];

				while (*link != InvalidDsaPointer)
				{
					DHashNode  *n = dsa_get_address(loc->area, *link);

					if (match_fn(dhash_node_key(n), dhash_node_val(ctrl, n), arg))
					{
						dsa_pointer victim = *link;

						*link = n->next_dp;
						n->next_dp = InvalidDsaPointer;
						sh->entries--;
						dhash_node_decref(loc->area, victim, n);
						removed++;
					}
					else
						link = &n->next_dp;
				}
			}
		}
		LWLockRelease(&sh->lock);
	}
	return removed;
}

void
sift_shm_dhash_detach(SiftShmDHashLocal *loc)
{
	SiftShmDHashCtrl *ctrl = loc->ctrl;

	if (loc->area == NULL || ctrl == NULL)
		return;
	LWLockAcquire(&ctrl->dsa.lock, LW_EXCLUSIVE);
	if (ctrl->dsa.users > 1 || ctrl->dsa.pinned)
	{
		ctrl->dsa.users--;
		dsa_detach(loc->area);
		loc->area = NULL;
		if (loc->area_cx != NULL)
		{
			MemoryContextDelete(loc->area_cx);
			loc->area_cx = NULL;
		}
		LWLockRelease(&ctrl->dsa.lock);
		return;
	}
	LWLockRelease(&ctrl->dsa.lock);

	for (uint32 s = 0; s < SIFT_DHASH_SHARDS; s++)
		LWLockAcquire(&ctrl->shard[s].lock, LW_EXCLUSIVE);
	LWLockAcquire(&ctrl->dsa.lock, LW_EXCLUSIVE);
	if (--ctrl->dsa.users == 0 && !ctrl->dsa.pinned)
	{
		for (uint32 s = 0; s < SIFT_DHASH_SHARDS; s++)
		{
			SiftShmDHashShard *sh = &ctrl->shard[s];

			if (sh->buckets_dp != InvalidDsaPointer)
			{
				dsa_pointer *buckets = dsa_get_address(loc->area, sh->buckets_dp);

				for (uint32 i = 0; i < sh->nbuckets; i++)
				{
					dsa_pointer dp = buckets[i];

					while (dp != InvalidDsaPointer)
					{
						DHashNode  *n = dsa_get_address(loc->area, dp);
						dsa_pointer next = n->next_dp;

						dsa_free(loc->area, dp);
						dp = next;
					}
				}
				dsa_free(loc->area, sh->buckets_dp);
				sh->buckets_dp = InvalidDsaPointer;
				sh->nbuckets = 0;
				sh->entries = 0;
			}
		}
		ctrl->dsa.handle = DSA_HANDLE_INVALID;
	}
	dsa_detach(loc->area);
	loc->area = NULL;
	if (loc->area_cx != NULL)
	{
		MemoryContextDelete(loc->area_cx);
		loc->area_cx = NULL;
	}
	LWLockRelease(&ctrl->dsa.lock);
	for (int s = (int) SIFT_DHASH_SHARDS - 1; s >= 0; s--)
		LWLockRelease(&ctrl->shard[s].lock);
}
