/*
 * core/shm/block_cache.c - unified sharded DSA-backed shared columnar cache (core/shm/block_cache.h).
 * 64 cache-line-aligned shards with dynamic DSA buckets and clock-LRU eviction.
 */
#include "postgres.h"

#include "access/xlog.h"
#include "common/hashfn.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "utils/dsa.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/shm/block_cache.h"
#include "core/shm/budget.h"
#ifndef SIFT_BC_STANDALONE
#include "core/shm/manifest.h"
#endif

#define BC_DSM_NAME			"sift_shm_block_cache_1"
#define BC_TRANCHE_NAME		"sift_shm_block_cache"
#define BC_SHARDS			64U
#define BC_INIT_BUCKETS		64U
#define BC_MAX_BUCKETS		65536U
#define BC_EVICT_BATCH		16
#define BC_EVICT_SHARD_TRIES 256
#define BC_PAYLOAD_ALIGN	64U

#define BC_LINE				pg_attribute_aligned(PG_CACHE_LINE_SIZE)

#define BC_ENT_LIVE			(1U << 0)
#define BC_ENT_EVICTED		(1U << 1)

typedef struct BcEntry
{
	SiftShmBlockKey key;
	pg_atomic_uint32 refcount;	/* 1 for directory ownership + 1 per active pin */
	pg_atomic_uint32 state;		/* BC_ENT_LIVE / BC_ENT_EVICTED */
	pg_atomic_uint64 last_tick;
	uint32		payload_bytes;
	uint32		total_bytes;	/* charged to unified SHM ledger */
	uint32		codec_tag;
	uint32		aux_meta;
	dsa_pointer self_dp;
	dsa_pointer next_dp;		/* bucket chain in DSA */
	uint32		shard;
	uint32		pad;
} BcEntry;

typedef struct BC_LINE BcShard
{
	LWLock		lock;
	dsa_pointer buckets_dp;		/* dsa_pointer[nbuckets] in DSA */
	uint32		nbuckets;
	uint32		entries;
	uint32		evict_bucket;
	uint32		pad0;
	pg_atomic_uint64 live_bytes;
	pg_atomic_uint64 hits;
	pg_atomic_uint64 misses;
	pg_atomic_uint64 evictions;
} BcShard;

typedef struct BcCtrl
{
	int			tranche;
	LWLock		area_lock BC_LINE;
	dsa_handle	area_handle;
	bool		area_pinned;
	uint32		area_users;
	pg_atomic_uint64 clock BC_LINE;
	pg_atomic_uint32 evict_shard;
	pg_atomic_uint64 kind_entries[SIFT_SHM_BLK_NKINDS];
	pg_atomic_uint64 kind_bytes[SIFT_SHM_BLK_NKINDS];
	BcShard		shard[BC_SHARDS];
} BcCtrl;

typedef struct BcSessionPinNode
{
	dlist_node	node;
	dsa_pointer entry_dp;
	uint32		shard;
} BcSessionPinNode;

#ifdef SIFT_BC_STANDALONE
#define BC_LOCAL static __thread
#else
#define BC_LOCAL static
#endif

static BcCtrl *bc_ctrl;
static bool bc_ctrl_tried;
BC_LOCAL dsa_area *bc_area;
BC_LOCAL MemoryContext bc_area_cx;
BC_LOCAL bool bc_exit_registered;
BC_LOCAL bool bc_evictor_registered;
BC_LOCAL dlist_head bc_session_pins;
BC_LOCAL dlist_head bc_ro_pins;
BC_LOCAL bool bc_session_pins_init;
BC_LOCAL MemoryContext bc_pin_cx;
BC_LOCAL uint32 bc_tick_ops;

static inline void bc_ensure_session_list(void)
{
	if (!bc_session_pins_init) { dlist_init(&bc_session_pins); dlist_init(&bc_ro_pins); bc_session_pins_init = true; }
}

static void bc_entry_decref(dsa_area *a, dsa_pointer dp);
static void bc_area_leave(int code, Datum arg);
static void bc_pin_list_del(dlist_head *list, dsa_pointer dp);

#ifndef SIFT_BC_STANDALONE
static void bc_resowner_release(Datum res)
{
	if (bc_area != NULL && (dsa_pointer) res != InvalidDsaPointer) { bc_pin_list_del(&bc_ro_pins, (dsa_pointer) res); sift_shm_resowner_dsa_release(bc_entry_decref, bc_area, (dsa_pointer) res); }
}
static char *bc_resowner_debug(Datum res) { return psprintf("sift shm block cache pin " UINT64_FORMAT, (uint64) res); }

static const ResourceOwnerDesc bc_pin_desc = {
	.name = "sift shm block cache pin",
	.release_phase = RESOURCE_RELEASE_AFTER_LOCKS,
	.release_priority = RELEASE_PRIO_FIRST,
	.ReleaseResource = bc_resowner_release,
	.DebugPrint = bc_resowner_debug
};
#define bc_decref_safe(a, dp) sift_shm_resowner_dsa_release(bc_entry_decref, (a), (dp))
#else
#define bc_decref_safe(a, dp) bc_entry_decref((a), (dp))
#endif

static inline SiftShmPoolId
kind_to_pool(uint16 kind)
{
	return kind == SIFT_SHM_BLK_DICT ? SIFT_SHM_COL_DICT :
		(kind == SIFT_SHM_BLK_ZONE_MAP ? SIFT_SHM_COL_LEAF : SIFT_SHM_MANIFEST);
}

static inline uint64
key_hash64(const SiftShmBlockKey *k)
{
	uint64		h1 = ((uint64) k->locator.dbOid << 32) | k->locator.spcOid;
	uint64		h2 = ((uint64) k->locator.relNumber << 32) | k->block_id;
	uint64		h3 = ((uint64) k->sub_id << 32) | ((uint64) k->kind << 24) | ((uint64) k->fork_num << 16) | k->flags;

	return sift_fmix64(sift_fold64(sift_fold64(h1, h2), sift_fold64(k->part_gen, h3)));
}

static inline uint32 key_shard(uint64 h) { return (uint32) (h & (BC_SHARDS - 1)); }
static inline bool key_equals(const SiftShmBlockKey *a, const SiftShmBlockKey *b) { return memcmp(a, b, sizeof(SiftShmBlockKey)) == 0; }
static inline Size entry_payload_offset(void) { return TYPEALIGN(BC_PAYLOAD_ALIGN, sizeof(BcEntry)); }
static inline void *entry_payload(BcEntry *e) { return (char *) e + entry_payload_offset(); }

static inline uint64
bc_tick_now(BcCtrl *c)
{
	if ((++bc_tick_ops & 7U) == 0)
		return pg_atomic_add_fetch_u64(&c->clock, 1);
	return pg_atomic_read_u64(&c->clock);
}

void
sift_shm_block_cache_init(void)
{
#ifndef SIFT_BC_STANDALONE
	sift_shm_manifest_register_invalidator(sift_shm_block_cache_invalidate_rel,
										   sift_shm_block_cache_invalidate_db);
#endif
}

static inline BcCtrl *ctrl_base(void *raw) { return (BcCtrl *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw); }
bool sift_shm_block_cache_enabled(void) { return sift_shared_cache_kb > 0; }
static Size bc_evictor_cb(Size target_bytes) { return sift_shm_block_cache_evict_bytes(target_bytes); }

static void
ctrl_init(SIFT_DSM_INIT_ARGS)
{
	BcCtrl	   *c = ctrl_base(ptr);

	memset(c, 0, sizeof(BcCtrl));
	c->tranche = sift_tranche_new(BC_TRANCHE_NAME);
	LWLockInitialize(&c->area_lock, c->tranche);
	c->area_handle = DSA_HANDLE_INVALID;
	pg_atomic_init_u64(&c->clock, 1);
	pg_atomic_init_u32(&c->evict_shard, 0);
	for (int k = 0; k < SIFT_SHM_BLK_NKINDS; k++)
	{
		pg_atomic_init_u64(&c->kind_entries[k], 0);
		pg_atomic_init_u64(&c->kind_bytes[k], 0);
	}
	for (uint32 s = 0; s < BC_SHARDS; s++)
	{
		BcShard    *sh = &c->shard[s];

		LWLockInitialize(&sh->lock, c->tranche);
		sh->buckets_dp = InvalidDsaPointer;
		pg_atomic_init_u64(&sh->live_bytes, 0);
		pg_atomic_init_u64(&sh->hits, 0);
		pg_atomic_init_u64(&sh->misses, 0);
		pg_atomic_init_u64(&sh->evictions, 0);
	}
}

static BcCtrl *
bc_ctrl_get(void)
{
	if (!bc_ctrl_tried)
	{
		/* MEM[MEM-SHM-23]: DSM unified columnar block cache control table (64 cache-line shards) */
		void	   *raw = sift_dsm_try(BC_DSM_NAME, sizeof(BcCtrl) + PG_CACHE_LINE_SIZE, ctrl_init);

		bc_ctrl_tried = true;
		if (raw != NULL)
		{
			bc_ctrl = ctrl_base(raw);
			sift_tranche_register(bc_ctrl->tranche, BC_TRANCHE_NAME);
		}
	}
	return bc_ctrl;
}

static dsa_area *
bc_area_attach(BcCtrl *c, bool create)
{
	MemoryContext old;
	dsa_area   *a = NULL;
	uint32		holdoff;

	if (bc_area != NULL)
		return bc_area;
	if (sift_shm_is_exiting())
		return NULL;
	if (!create && c->area_handle == DSA_HANDLE_INVALID)
		return NULL;
	if (IsInParallelMode() && c->area_handle == DSA_HANDLE_INVALID)
		return NULL;
	if (bc_area_cx == NULL)
		bc_area_cx = sift_shm_create_context("sift shm block area");
	old = MemoryContextSwitchTo(bc_area_cx);
	LWLockAcquire(&c->area_lock, LW_EXCLUSIVE);
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		if (c->area_handle != DSA_HANDLE_INVALID)
			a = dsa_attach(c->area_handle);
		else if (create && !IsInParallelMode())
		{
			/* MEM[MEM-SHM-24]: DSA area for unified shared columnar block/mark/dict cache */
			a = dsa_create(c->tranche);
			c->area_handle = dsa_get_handle(a);
			if (RecoveryInProgress())
			{
				dsa_pin(a);
				c->area_pinned = true;
			}
		}
	}
	PG_CATCH();
	{
		ErrorData  *e;
		bool		shortage;

		InterruptHoldoffCount = holdoff;
		LWLockRelease(&c->area_lock);
		MemoryContextSwitchTo(old);
		sift_shm_drop_context(&bc_area_cx);
		e = CopyErrorData();
		shortage = ERRCODE_TO_CATEGORY(e->sqlerrcode) == ERRCODE_INSUFFICIENT_RESOURCES;
		FreeErrorData(e);
		if (!shortage)
			PG_RE_THROW();
		FlushErrorState();
		return NULL;
	}
	PG_END_TRY();
	if (a != NULL)
	{
		dsa_pin_mapping(a);
		c->area_users++;
	}
	LWLockRelease(&c->area_lock);
	MemoryContextSwitchTo(old);
	if (a == NULL)
		sift_shm_drop_context(&bc_area_cx);
	if (a != NULL)
	{
		bc_area = a;
		if (!bc_exit_registered)
		{
#ifdef SIFT_BC_STANDALONE
			before_shmem_exit(bc_area_leave, 0);
#else
			sift_shm_register_dsa_exit(bc_area_leave, 0);
#endif
			bc_exit_registered = true;
		}
		if (!bc_evictor_registered)
		{
			sift_shm_register_evictor(bc_evictor_cb);
#ifndef SIFT_BC_STANDALONE
			sift_shm_manifest_register_invalidator(sift_shm_block_cache_invalidate_rel,
												   sift_shm_block_cache_invalidate_db);
#endif
			bc_evictor_registered = true;
		}
	}
	return a;
}

static void
bc_entry_free(dsa_area *a, BcEntry *e)
{
	BcCtrl	   *c = bc_ctrl;
	uint32		total = e->total_bytes;
	uint16		kind = e->key.kind;
	dsa_pointer dp = e->self_dp;

	dsa_free(a, dp);
	if (c != NULL)
	{
		SiftShmPoolId pool = kind_to_pool(kind);

		sift_shm_release_shared(pool, total);
		if (kind == SIFT_SHM_BLK_DICT)
			sift_dsm_note_mapped_bytes("sift_col_dict_ring",
									   pg_atomic_read_u64(&c->kind_bytes[SIFT_SHM_BLK_DICT]));
	}
}

static void
bc_entry_decref(dsa_area *a, dsa_pointer dp)
{
	BcEntry    *e = dsa_get_address(a, dp);

	if (pg_atomic_sub_fetch_u32(&e->refcount, 1) == 0)
		bc_entry_free(a, e);
}

static void
bc_account_unlink(BcCtrl *c, BcShard *sh, const BcEntry *e)
{
	uint64		cur = pg_atomic_read_u64(&sh->live_bytes);

	while (!pg_atomic_compare_exchange_u64(&sh->live_bytes, &cur,
										   cur > e->total_bytes ? cur - e->total_bytes : 0))
		;
	if (e->key.kind < SIFT_SHM_BLK_NKINDS)
	{
		uint64		ke = pg_atomic_read_u64(&c->kind_entries[e->key.kind]);
		uint64		kb = pg_atomic_read_u64(&c->kind_bytes[e->key.kind]);

		while (!pg_atomic_compare_exchange_u64(&c->kind_entries[e->key.kind], &ke, ke > 0 ? ke - 1 : 0))
			;
		while (!pg_atomic_compare_exchange_u64(&c->kind_bytes[e->key.kind], &kb,
											   kb > e->total_bytes ? kb - e->total_bytes : 0))
			;
	}
}

static inline void bc_pin_node_free(BcSessionPinNode *n)
{
#ifdef SIFT_BC_STANDALONE
	bc_standalone_free(n);
#else
	pfree(n);
#endif
}

static void
bc_pin_list_add(dlist_head *list, dsa_pointer dp, uint32 shard)
{
	BcSessionPinNode *n;

#ifdef SIFT_BC_STANDALONE
	if ((n = bc_standalone_alloc(sizeof(BcSessionPinNode))) == NULL)
		return;
#else
	if (bc_pin_cx == NULL)
		bc_pin_cx = sift_shm_create_context("sift shm block pins");
	n = MemoryContextAlloc(bc_pin_cx, sizeof(BcSessionPinNode));
#endif
	n->entry_dp = dp;
	n->shard = shard;
	bc_ensure_session_list();
	dlist_push_head(list, &n->node);
}

static void
bc_pin_list_del(dlist_head *list, dsa_pointer dp)
{
	dlist_mutable_iter it;

	bc_ensure_session_list();
	dlist_foreach_modify(it, list)
	{
		BcSessionPinNode *n = dlist_container(BcSessionPinNode, node, it.cur);

		if (n->entry_dp == dp)
		{
			dlist_delete(&n->node);
			bc_pin_node_free(n);
			return;
		}
	}
}

static void
bc_pin_list_drain(dlist_head *list)
{
	while (!dlist_is_empty(list))
	{
		BcSessionPinNode *n = dlist_container(BcSessionPinNode, node, dlist_head_node(list));
		dsa_pointer dp = n->entry_dp;

		dlist_delete(&n->node);
		bc_pin_node_free(n);
		if (bc_area != NULL && dp != InvalidDsaPointer)
			bc_entry_decref(bc_area, dp);
	}
}

static void
bc_area_leave(int code, Datum arg)
{
	BcCtrl	   *c = bc_ctrl;

	bc_ensure_session_list();
	bc_pin_list_drain(&bc_session_pins);
	bc_pin_list_drain(&bc_ro_pins);
	if (bc_pin_cx != NULL)
	{
		MemoryContextDelete(bc_pin_cx);
		bc_pin_cx = NULL;
	}
	if (bc_area == NULL || c == NULL)
		return;
	LWLockAcquire(&c->area_lock, LW_EXCLUSIVE);
	if (--c->area_users == 0 && !c->area_pinned)
	{
		for (uint32 s = 0; s < BC_SHARDS; s++)
		{
			BcShard    *sh = &c->shard[s];

			LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
			if (sh->buckets_dp != InvalidDsaPointer)
			{
				dsa_pointer *b = dsa_get_address(bc_area, sh->buckets_dp);

				for (uint32 i = 0; i < sh->nbuckets; i++)
				{
					dsa_pointer cur = b[i];

					while (cur != InvalidDsaPointer)
					{
						BcEntry    *e = dsa_get_address(bc_area, cur);
						dsa_pointer next = e->next_dp;

						bc_account_unlink(c, sh, e);
						bc_entry_free(bc_area, e);
						cur = next;
					}
					b[i] = InvalidDsaPointer;
				}
				dsa_free(bc_area, sh->buckets_dp);
				sh->buckets_dp = InvalidDsaPointer;
				sh->nbuckets = 0;
				sh->entries = 0;
			}
			LWLockRelease(&sh->lock);
		}
		c->area_handle = DSA_HANDLE_INVALID;
	}
	dsa_detach(bc_area);
	bc_area = NULL;
	if (bc_area_cx != NULL)
	{
		MemoryContextDelete(bc_area_cx);
		bc_area_cx = NULL;
	}
	LWLockRelease(&c->area_lock);
}

/* Ensure shard bucket table exists and grows dynamically when load factor > 2 (shard lock held exclusive). */
static bool
shard_ensure_buckets(dsa_area *a, BcShard *sh)
{
	uint32		new_n;
	dsa_pointer new_dp;
	dsa_pointer *new_b;

	if (sh->buckets_dp != InvalidDsaPointer &&
		(sh->entries <= sh->nbuckets * 2 || sh->nbuckets >= BC_MAX_BUCKETS))
		return true;
	new_n = sh->nbuckets == 0 ? BC_INIT_BUCKETS : Min(sh->nbuckets * 2, BC_MAX_BUCKETS);
	new_dp = dsa_allocate_extended(a, (Size) new_n * sizeof(dsa_pointer), DSA_ALLOC_NO_OOM);
	if (new_dp == InvalidDsaPointer)
		return sh->buckets_dp != InvalidDsaPointer;
	new_b = dsa_get_address(a, new_dp);
	for (uint32 i = 0; i < new_n; i++)
		new_b[i] = InvalidDsaPointer;
	if (sh->buckets_dp != InvalidDsaPointer)
	{
		dsa_pointer *old_b = dsa_get_address(a, sh->buckets_dp);
		uint32		mask = new_n - 1;

		for (uint32 i = 0; i < sh->nbuckets; i++)
		{
			dsa_pointer cur = old_b[i];

			while (cur != InvalidDsaPointer)
			{
				BcEntry    *e = dsa_get_address(a, cur);
				dsa_pointer next = e->next_dp;
				uint32		idx = (uint32) ((key_hash64(&e->key) >> 6) & mask);

				e->next_dp = new_b[idx];
				new_b[idx] = cur;
				cur = next;
			}
		}
		dsa_free(a, sh->buckets_dp);
	}
	sh->buckets_dp = new_dp;
	sh->nbuckets = new_n;
	return true;
}

static BcEntry *
shard_find_locked(dsa_area *a, BcShard *sh, const SiftShmBlockKey *key, uint64 h)
{
	dsa_pointer *buckets;
	uint32		bidx;
	dsa_pointer cur;

	if (sh->buckets_dp == InvalidDsaPointer || sh->nbuckets == 0)
		return NULL;
	buckets = dsa_get_address(a, sh->buckets_dp);
	bidx = (uint32) ((h >> 6) & (sh->nbuckets - 1));
	for (cur = buckets[bidx]; cur != InvalidDsaPointer;)
	{
		BcEntry    *e = dsa_get_address(a, cur);

		if (key_equals(&e->key, key))
			return e;
		cur = e->next_dp;
	}
	return NULL;
}

static void
fill_pin(SiftShmBlockPin *pin, dsa_area *a, BcEntry *e, bool session_pin)
{
#ifndef SIFT_BC_STANDALONE
	bool		use_resowner = !session_pin && CurrentResourceOwner != NULL;
#else
	bool		use_resowner = false;
#endif

	pin->data = entry_payload(e);
	pin->bytes = e->payload_bytes;
	pin->codec_tag = e->codec_tag;
	pin->aux_meta = e->aux_meta;
	pin->entry_dp = e->self_dp;
	pin->shard = e->shard;
	pin->session_pin = !use_resowner;
#ifdef SIFT_BC_STANDALONE
	pin->owner = NULL;
	bc_pin_list_add(&bc_session_pins, e->self_dp, e->shard);
#else
	pin->owner = use_resowner ? CurrentResourceOwner : NULL;
	PG_TRY();
	{
		bc_pin_list_add(use_resowner ? &bc_ro_pins : &bc_session_pins, e->self_dp, e->shard);
	}
	PG_CATCH();
	{
		pin->entry_dp = InvalidDsaPointer;
		pin->data = NULL;
		pin->bytes = 0;
		pin->owner = NULL;
		bc_entry_decref(a, e->self_dp);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (use_resowner)
		ResourceOwnerRemember(CurrentResourceOwner, (Datum) e->self_dp, &bc_pin_desc);
#endif
}

static bool
bc_get_internal(const SiftShmBlockKey *key, SiftShmBlockPin *pin, bool session_pin)
{
	BcCtrl	   *c;
	dsa_area   *a;
	uint64		h;
	uint32		sid;
	BcShard    *sh;
	BcEntry    *e;

	memset(pin, 0, sizeof(*pin));
	if (!sift_shm_block_cache_enabled() || (c = bc_ctrl_get()) == NULL)
		return false;
	a = bc_area_attach(c, false);
	if (a == NULL)
		return false;
	h = key_hash64(key);
	sid = key_shard(h);
	sh = &c->shard[sid];
#ifndef SIFT_BC_STANDALONE
	if (!session_pin && CurrentResourceOwner != NULL)
		ResourceOwnerEnlarge(CurrentResourceOwner);
#endif
	LWLockAcquire(&sh->lock, LW_SHARED);
	e = shard_find_locked(a, sh, key, h);
	if (e != NULL)
	{
		pg_atomic_fetch_add_u32(&e->refcount, 1);
		if ((++bc_tick_ops & 7U) == 0)
			(void) pg_atomic_exchange_u64(&e->last_tick, pg_atomic_add_fetch_u64(&c->clock, 1));
	}
	LWLockRelease(&sh->lock);
	if (e == NULL)
	{
		pg_atomic_fetch_add_u64(&sh->misses, 1);
		return false;
	}
	pg_atomic_fetch_add_u64(&sh->hits, 1);
	fill_pin(pin, a, e, session_pin);
	return true;
}

bool
sift_shm_block_cache_prepare(void)
{
	BcCtrl	   *c;

	if (!sift_shm_block_cache_enabled() || (c = bc_ctrl_get()) == NULL)
		return false;
	return bc_area_attach(c, !IsInParallelMode()) != NULL;
}

bool sift_shm_block_cache_get(const SiftShmBlockKey *key, SiftShmBlockPin *pin) { return bc_get_internal(key, pin, false); }
bool sift_shm_block_cache_pin(const SiftShmBlockKey *key, SiftShmBlockPin *pin) { return bc_get_internal(key, pin, false); }
bool sift_shm_block_cache_pin_session(const SiftShmBlockKey *key, SiftShmBlockPin *pin) { return bc_get_internal(key, pin, true); }

void
sift_shm_block_cache_unpin(SiftShmBlockPin *pin)
{
	dsa_pointer dp;

	if (pin == NULL || pin->entry_dp == InvalidDsaPointer)
		return;
	dp = pin->entry_dp;
	if (pin->session_pin)
		bc_pin_list_del(&bc_session_pins, dp);
#ifndef SIFT_BC_STANDALONE
	else if (pin->owner != NULL)
	{
		bc_pin_list_del(&bc_ro_pins, dp);
		ResourceOwnerForget(pin->owner, (Datum) dp, &bc_pin_desc);
	}
#endif
	pin->entry_dp = InvalidDsaPointer;
	pin->data = NULL;
	pin->bytes = 0;
	pin->owner = NULL;
	if (bc_area != NULL)
		bc_decref_safe(bc_area, dp);
}

/* Evict cold unpinned entries from one shard using clock-LRU on last_tick (caller holds no shard lock). */
static Size
evict_from_shard(BcCtrl *c, dsa_area *a, uint32 sid, Size want_bytes)
{
	BcShard    *sh = &c->shard[sid];
	dsa_pointer drop[BC_EVICT_BATCH];
	int			ndrop = 0;
	Size		freed = 0;
	uint64		now;
	uint64		cutoff;

	if (pg_atomic_read_u64(&sh->live_bytes) == 0)
		return 0;
	if (!LWLockConditionalAcquire(&sh->lock, LW_EXCLUSIVE))
		return 0;
	now = pg_atomic_add_fetch_u64(&c->clock, 1);
	cutoff = now > 4 ? now - 4 : 0;
	if (sh->buckets_dp != InvalidDsaPointer && sh->entries > 0)
	{
		dsa_pointer *buckets = dsa_get_address(a, sh->buckets_dp);
		uint32		nb = sh->nbuckets;
		uint32		scan = Min(nb, 32U);
		uint32		start = sh->evict_bucket & (nb - 1);

		for (int pass = 0; pass < 2 && freed < want_bytes && ndrop < BC_EVICT_BATCH; pass++)
		{
			for (uint32 k = 0; k < scan && freed < want_bytes && ndrop < BC_EVICT_BATCH; k++)
			{
				uint32		bidx = (start + k) & (nb - 1);
				dsa_pointer *link = &buckets[bidx];

				while (*link != InvalidDsaPointer && freed < want_bytes && ndrop < BC_EVICT_BATCH)
				{
					BcEntry    *e = dsa_get_address(a, *link);

					if (pg_atomic_read_u32(&e->refcount) == 1)
					{
						uint64		lt = pg_atomic_read_u64(&e->last_tick);
						dsa_pointer victim;

						if (pass == 0 && lt > cutoff)
						{
							pg_atomic_write_u64(&e->last_tick, cutoff);
							link = &e->next_dp;
							continue;
						}
						victim = *link;
						*link = e->next_dp;
						e->next_dp = InvalidDsaPointer;
						pg_atomic_write_u32(&e->state, BC_ENT_EVICTED);
						sh->entries--;
						bc_account_unlink(c, sh, e);
						freed += e->total_bytes;
						if (ndrop < BC_EVICT_BATCH)
							drop[ndrop++] = victim;
						continue;
					}
					link = &e->next_dp;
				}
			}
		}
		sh->evict_bucket = (start + scan) & (nb - 1);
	}
	LWLockRelease(&sh->lock);
	for (int i = 0; i < ndrop; i++)
		bc_entry_decref(a, drop[i]);
	if (ndrop > 0)
	{
		pg_atomic_fetch_add_u64(&sh->evictions, (uint64) ndrop);
		sift_shm_note_eviction(SIFT_SHM_MANIFEST, (uint64) ndrop);
	}
	return freed;
}

Size
sift_shm_block_cache_evict_bytes(Size target_bytes)
{
	BcCtrl	   *c = bc_ctrl;
	dsa_area   *a = bc_area;
	Size		freed = 0;
	uint32		start;

	if (c == NULL || a == NULL || target_bytes == 0)
		return 0;
	start = pg_atomic_fetch_add_u32(&c->evict_shard, 1) & (BC_SHARDS - 1);
	for (uint32 t = 0; t < BC_EVICT_SHARD_TRIES && freed < target_bytes; t++)
	{
		uint32		sid = (start + t) & (BC_SHARDS - 1);

		freed += evict_from_shard(c, a, sid, target_bytes - freed);
	}
	return freed;
}

static bool
bc_put_internal(const SiftShmBlockKey *key, const void *data, uint32 bytes,
				uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin, bool session_pin)
{
	BcCtrl	   *c;
	dsa_area   *a;
	SiftShmPoolId pool;
	Size		total;
	uint64		h;
	uint32		sid;
	BcShard    *sh;
	dsa_pointer dp;
	BcEntry    *e,
			   *existing;
	uint64		now;

	if (out_pin != NULL)
		memset(out_pin, 0, sizeof(*out_pin));
	if (!sift_shm_block_cache_enabled() || key->kind >= SIFT_SHM_BLK_NKINDS ||
		(c = bc_ctrl_get()) == NULL)
		return false;
	a = bc_area_attach(c, true);
	if (a == NULL)
		return false;
	total = entry_payload_offset() + TYPEALIGN(8, (Size) bytes);
	if (total > sift_shm_limit_bytes() / 2)
		return false;
	h = key_hash64(key);
	sid = key_shard(h);
	sh = &c->shard[sid];

	/* Fast check: if already cached, return existing entry without allocating. */
	if (out_pin != NULL && bc_get_internal(key, out_pin, session_pin))
		return true;

#ifndef SIFT_BC_STANDALONE
	if (out_pin != NULL && !session_pin && CurrentResourceOwner != NULL)
		ResourceOwnerEnlarge(CurrentResourceOwner);
#endif
	pool = kind_to_pool(key->kind);
	if (!sift_shm_reserve_shared(pool, total))
	{
		(void) sift_shm_block_cache_evict_bytes(Max(total * 2, (Size) 256 * 1024));
		if (!sift_shm_reserve_shared(pool, total))
			return false;
	}
	dp = dsa_allocate_extended(a, total, DSA_ALLOC_NO_OOM);
	if (dp == InvalidDsaPointer)
	{
		sift_shm_release_shared(pool, total);
		return false;
	}
	e = dsa_get_address(a, dp);
	e->key = *key;
	pg_atomic_init_u32(&e->refcount, out_pin != NULL ? 2U : 1U);
	pg_atomic_init_u32(&e->state, BC_ENT_LIVE);
	now = bc_tick_now(c);
	pg_atomic_init_u64(&e->last_tick, now);
	e->payload_bytes = bytes;
	e->total_bytes = (uint32) total;
	e->codec_tag = codec_tag;
	e->aux_meta = aux_meta;
	e->self_dp = dp;
	e->next_dp = InvalidDsaPointer;
	e->shard = sid;
	e->pad = 0;
	if (bytes > 0 && data != NULL)
		memcpy(entry_payload(e), data, bytes);

	LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
	existing = shard_find_locked(a, sh, key, h);
	if (existing != NULL)
	{
		if (now > pg_atomic_read_u64(&existing->last_tick))
			pg_atomic_write_u64(&existing->last_tick, now);
		if (out_pin != NULL)
			pg_atomic_fetch_add_u32(&existing->refcount, 1);
		LWLockRelease(&sh->lock);
		pg_atomic_fetch_add_u64(&sh->hits, 1);
		bc_entry_free(a, e);
		if (out_pin != NULL)
			fill_pin(out_pin, a, existing, session_pin);
		return true;
	}
	if (!shard_ensure_buckets(a, sh))
	{
		LWLockRelease(&sh->lock);
		bc_entry_free(a, e);
		return false;
	}
	{
		dsa_pointer *buckets = dsa_get_address(a, sh->buckets_dp);
		uint32		bidx = (uint32) ((h >> 6) & (sh->nbuckets - 1));

		e->next_dp = buckets[bidx];
		buckets[bidx] = dp;
		sh->entries++;
		pg_atomic_fetch_add_u64(&sh->live_bytes, total);
		pg_atomic_fetch_add_u64(&c->kind_entries[key->kind], 1);
		pg_atomic_fetch_add_u64(&c->kind_bytes[key->kind], total);
	}
	LWLockRelease(&sh->lock);
	sift_dsm_note_mapped_bytes(BC_DSM_NAME, dsa_get_total_size(a));
	if (key->kind == SIFT_SHM_BLK_DICT)
		sift_dsm_note_mapped_bytes("sift_col_dict_ring",
								   pg_atomic_read_u64(&c->kind_bytes[SIFT_SHM_BLK_DICT]));
	if (out_pin != NULL)
		fill_pin(out_pin, a, e, session_pin);
	return true;
}

bool sift_shm_block_cache_put(const SiftShmBlockKey *key, const void *data, uint32 bytes, uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin) { return bc_put_internal(key, data, bytes, codec_tag, aux_meta, out_pin, false); }
bool sift_shm_block_cache_put_session(const SiftShmBlockKey *key, const void *data, uint32 bytes, uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin) { return bc_put_internal(key, data, bytes, codec_tag, aux_meta, out_pin, true); }

bool
sift_shm_block_cache_put_or_get(const SiftShmBlockKey *key, const void *data, uint32 bytes,
								uint32 codec_tag, uint32 aux_meta, SiftShmBlockPin *out_pin)
{
	if (out_pin != NULL && bc_get_internal(key, out_pin, false))
		return true;
	return bc_put_internal(key, data, bytes, codec_tag, aux_meta, out_pin, false);
}

static void
invalidate_matching(const RelFileLocator *loc, Oid db)
{
	BcCtrl	   *c = bc_ctrl_get();
	dsa_area   *a;

	if (c == NULL || (a = bc_area_attach(c, false)) == NULL)
		return;
	for (uint32 sid = 0; sid < BC_SHARDS; sid++)
	{
		BcShard    *sh = &c->shard[sid];

		if (pg_atomic_read_u64(&sh->live_bytes) == 0)
			continue;
		for (;;)
		{
			dsa_pointer drop[BC_EVICT_BATCH];
			int			ndrop = 0;

			LWLockAcquire(&sh->lock, LW_EXCLUSIVE);
			if (sh->buckets_dp != InvalidDsaPointer)
			{
				dsa_pointer *buckets = dsa_get_address(a, sh->buckets_dp);

				for (uint32 i = 0; i < sh->nbuckets && ndrop < BC_EVICT_BATCH; i++)
				{
					dsa_pointer *link = &buckets[i];

					while (*link != InvalidDsaPointer && ndrop < BC_EVICT_BATCH)
					{
						BcEntry    *e = dsa_get_address(a, *link);
						bool		match = loc != NULL
							? RelFileLocatorEquals(e->key.locator, *loc)
							: e->key.locator.dbOid == db;

						if (match)
						{
							dsa_pointer victim = *link;

							*link = e->next_dp;
							e->next_dp = InvalidDsaPointer;
							pg_atomic_write_u32(&e->state, BC_ENT_EVICTED);
							sh->entries--;
							bc_account_unlink(c, sh, e);
							if (ndrop < BC_EVICT_BATCH)
								drop[ndrop++] = victim;
							continue;
						}
						link = &e->next_dp;
					}
				}
			}
			LWLockRelease(&sh->lock);
			for (int i = 0; i < ndrop; i++)
				bc_entry_decref(a, drop[i]);
			if (ndrop < BC_EVICT_BATCH)
				break;
		}
	}
}

void sift_shm_block_cache_invalidate_rel(const RelFileLocator *locator) { invalidate_matching(locator, InvalidOid); }
void sift_shm_block_cache_invalidate_db(Oid db) { invalidate_matching(NULL, db); }

void
sift_shm_block_cache_stats(SiftShmBlockCacheStats *stats)
{
	BcCtrl	   *c = bc_ctrl_get();
	dsa_area   *a;

	memset(stats, 0, sizeof(*stats));
	if (c == NULL)
		return;
	a = bc_area_attach(c, false);
	for (int k = 0; k < SIFT_SHM_BLK_NKINDS; k++)
	{
		stats->kind_entries[k] = pg_atomic_read_u64(&c->kind_entries[k]);
		stats->kind_bytes[k] = pg_atomic_read_u64(&c->kind_bytes[k]);
		stats->live_entries += stats->kind_entries[k];
		stats->live_bytes += stats->kind_bytes[k];
	}
	for (uint32 sid = 0; sid < BC_SHARDS; sid++)
	{
		BcShard    *sh = &c->shard[sid];

		stats->hits += pg_atomic_read_u64(&sh->hits), stats->misses += pg_atomic_read_u64(&sh->misses), stats->evictions += pg_atomic_read_u64(&sh->evictions);
		if (a == NULL || pg_atomic_read_u64(&sh->live_bytes) == 0)
			continue;
		LWLockAcquire(&sh->lock, LW_SHARED);
		if (sh->buckets_dp != InvalidDsaPointer)
		{
			dsa_pointer *buckets = dsa_get_address(a, sh->buckets_dp);

			for (uint32 i = 0; i < sh->nbuckets; i++)
				for (dsa_pointer cur = buckets[i]; cur != InvalidDsaPointer;)
				{
					BcEntry    *e = dsa_get_address(a, cur);
					stats->pinned_entries += pg_atomic_read_u32(&e->refcount) > 1;
					cur = e->next_dp;
				}
		}
		LWLockRelease(&sh->lock);
	}
	LWLockAcquire(&c->area_lock, LW_SHARED); stats->area_users = c->area_users; LWLockRelease(&c->area_lock);
	stats->area_bytes = a != NULL ? dsa_get_total_size(a) : 0;
}
