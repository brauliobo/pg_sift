/*
 * core/shm/tid_dyn.c - dynamic sharded DSA overflow chunks for TID vblock leases (core/shm/tid_dyn.h).
 */
#include "postgres.h"

#include "access/xlog.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "core/shm/dsmreg.h"
#include "common/hashfn.h"
#include "core/cachebudget.h"
#include "core/shm/budget.h"
#include "core/shm/manifest_int.h"
#include "core/shm/tid_dyn.h"

#define TID_DYN_NAME		"sift_shm_tid_dyn_1"
#define TID_DYN_TRANCHE		"sift_shm_tid_dyn"

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) TidDynShard
{
	LWLock		grow_lock;
	pg_atomic_uint32 nchunks;
	pg_atomic_uint64 chunk_dp[SIFT_TID_DYN_MAX_CHUNKS];
} TidDynShard;

typedef struct TidDynCtrl
{
	int			tranche;
	LWLock		area_lock pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	dsa_handle	area_handle;
	bool		area_pinned;
	uint32		area_users;
	TidDynShard shard[SIFT_TID_DYN_SHARDS];
} TidDynCtrl;

#ifdef SIFT_BC_STANDALONE
#define TD_LOCAL static __thread
#else
#define TD_LOCAL static
#endif

static TidDynCtrl *dyn_ctrl;
static bool dyn_tried;
TD_LOCAL dsa_area *dyn_area;
TD_LOCAL MemoryContext dyn_cx;
TD_LOCAL bool dyn_exit_registered;
#ifdef SIFT_TESTING
TD_LOCAL bool dyn_test_disabled;

void
sift_tid_dyn_test_disable(bool disable)
{
	dyn_test_disabled = disable;
}
#endif

static TidDynCtrl *
dyn_base(void *raw)
{
	return (TidDynCtrl *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
dyn_init(SIFT_DSM_INIT_ARGS)
{
	TidDynCtrl *c = dyn_base(ptr);

	memset(c, 0, sizeof(*c));
	c->tranche = sift_tranche_new(TID_DYN_TRANCHE);
	LWLockInitialize(&c->area_lock, c->tranche);
	c->area_handle = DSA_HANDLE_INVALID;
	for (uint32 s = 0; s < SIFT_TID_DYN_SHARDS; s++)
	{
		LWLockInitialize(&c->shard[s].grow_lock, c->tranche);
		pg_atomic_init_u32(&c->shard[s].nchunks, 0);
		for (uint32 k = 0; k < SIFT_TID_DYN_MAX_CHUNKS; k++)
			pg_atomic_init_u64(&c->shard[s].chunk_dp[k], InvalidDsaPointer);
	}
}

static TidDynCtrl *
dyn_ctrl_get(void)
{
	if (!dyn_tried)
	{
		/* MEM[MEM-SHM-26]: DSM control table for dynamic sharded TID lease overflow chunks */
		void	   *raw = sift_dsm_try(TID_DYN_NAME, sizeof(TidDynCtrl) + PG_CACHE_LINE_SIZE, dyn_init);

		dyn_tried = true;
		if (raw != NULL)
		{
			dyn_ctrl = dyn_base(raw);
			sift_tranche_register(dyn_ctrl->tranche, TID_DYN_TRANCHE);
		}
	}
	return dyn_ctrl;
}

static void
dyn_leave(int code, Datum arg)
{
	TidDynCtrl *c = dyn_ctrl;

	if (dyn_area == NULL || c == NULL)
		return;
	LWLockAcquire(&c->area_lock, LW_EXCLUSIVE);
	if (c->area_users > 1 || c->area_pinned)
	{
		c->area_users--;
		dsa_detach(dyn_area);
		dyn_area = NULL;
		if (dyn_cx != NULL)
		{
			MemoryContextDelete(dyn_cx);
			dyn_cx = NULL;
		}
		LWLockRelease(&c->area_lock);
		return;
	}
	LWLockRelease(&c->area_lock);

	for (uint32 s = 0; s < SIFT_TID_DYN_SHARDS; s++)
		LWLockAcquire(&c->shard[s].grow_lock, LW_EXCLUSIVE);
	LWLockAcquire(&c->area_lock, LW_EXCLUSIVE);
	{
		bool		cleared = false;

		if (--c->area_users == 0 && !c->area_pinned)
		{
			for (uint32 s = 0; s < SIFT_TID_DYN_SHARDS; s++)
			{
				uint32		nc = pg_atomic_read_u32(&c->shard[s].nchunks);

				for (uint32 k = 0; k < nc; k++)
				{
					dsa_pointer dp = pg_atomic_exchange_u64(&c->shard[s].chunk_dp[k], InvalidDsaPointer);

					if (dp != InvalidDsaPointer)
						dsa_free(dyn_area, dp);
				}
				pg_atomic_write_u32(&c->shard[s].nchunks, 0);
			}
			c->area_handle = DSA_HANDLE_INVALID;
			cleared = true;
		}
		dsa_detach(dyn_area);
		dyn_area = NULL;
		if (dyn_cx != NULL)
		{
			MemoryContextDelete(dyn_cx);
			dyn_cx = NULL;
		}
		LWLockRelease(&c->area_lock);
		for (int s = (int) SIFT_TID_DYN_SHARDS - 1; s >= 0; s--)
			LWLockRelease(&c->shard[s].grow_lock);
		if (cleared)
			sift_dsm_note_mapped_bytes(TID_DYN_NAME, 0);
	}
}

static dsa_area *
dyn_area_attach(TidDynCtrl *c, bool create)
{
	MemoryContext old;
	dsa_area   *a = NULL;
	uint32		holdoff;

	if (dyn_area != NULL)
		return dyn_area;
	if (sift_shm_is_exiting())
		return NULL;
	if (!create && c->area_handle == DSA_HANDLE_INVALID)
		return NULL;
	if (IsInParallelMode() && c->area_handle == DSA_HANDLE_INVALID)
		return NULL;
	if (dyn_cx == NULL)
		dyn_cx = sift_shm_create_context("sift shm tid dyn area");
	old = MemoryContextSwitchTo(dyn_cx);
	LWLockAcquire(&c->area_lock, LW_EXCLUSIVE);
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
#if defined(SIFT_TESTING) && !defined(SIFT_BC_STANDALONE)
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "tid_dyn_area") != NULL)
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: dynamic TID lease area attach failed (tid_dyn_area)")));	/* check-errors: allow */
#endif
		if (c->area_handle != DSA_HANDLE_INVALID)
			a = dsa_attach(c->area_handle);
		else if (create && !IsInParallelMode())
		{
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
		sift_shm_drop_context(&dyn_cx);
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
		sift_shm_drop_context(&dyn_cx);
	if (a != NULL)
	{
		dyn_area = a;
		if (!dyn_exit_registered)
		{
			sift_shm_register_dsa_exit(dyn_leave, 0);
			dyn_exit_registered = true;
		}
	}
	return a;
}

static inline bool
dyn_lease_is_idle(uint32 owner)
{
	return owner != SIFT_TID_LEASE_CLAIMING && (owner & SIFT_TID_LEASE_IDLE) != 0;
}

static bool
dyn_claim_entry(SiftShmTidLease *l, uint32 expected, const RelFileLocator *loc, uint64 *seq)
{
	if (pg_atomic_read_u32(&l->owner) != expected ||
		!pg_atomic_compare_exchange_u32(&l->owner, &expected, SIFT_TID_LEASE_CLAIMING))
		return false;
	*seq = pg_atomic_add_fetch_u64(&l->seq, 1);
	l->locator = *loc;
	pg_atomic_write_u64(&l->lo, 0);
	pg_write_barrier();
	pg_atomic_write_u32(&l->owner, (uint32) MyProcNumber + 1);
	return true;
}

static inline int
dyn_slot_handle(uint32 sh, uint32 chunk, uint32 idx)
{
	return (int) (SIFT_SHM_TID_LEASES + (sh * SIFT_TID_DYN_MAX_CHUNKS + chunk) * SIFT_TID_DYN_CHUNK_SLOTS + idx);
}

static SiftShmTidLease *
dyn_chunk_ptr(dsa_area *a, dsa_pointer dp)
{
	return (SiftShmTidLease *) TYPEALIGN(PG_CACHE_LINE_SIZE, (char *) dsa_get_address(a, dp));
}

int
sift_tid_dyn_acquire(uint32 sh, const RelFileLocator *loc, uint64 *seq)
{
	TidDynCtrl *c;
	dsa_area   *a;
	TidDynShard *shard;
	uint32		nc,
				off;

#ifdef SIFT_TESTING
	if (dyn_test_disabled)
		return -1;
#endif
	c = dyn_ctrl_get();
	if (c == NULL || sh >= SIFT_TID_DYN_SHARDS)
		return -1;
	a = dyn_area_attach(c, true);
	if (a == NULL)
		return -1;
	shard = &c->shard[sh];
	off = ((uint32) MyProcNumber * 7U) & (SIFT_TID_DYN_CHUNK_SLOTS - 1);

	/* Pass 1: try existing dynamic chunks of this shard lock-free */
	nc = pg_atomic_read_u32(&shard->nchunks);
	pg_read_barrier();
	for (uint32 k = 0; k < nc; k++)
	{
		dsa_pointer dp = pg_atomic_read_u64(&shard->chunk_dp[k]);
		SiftShmTidLease *chunk;

		if (dp == InvalidDsaPointer)
			continue;
		chunk = dyn_chunk_ptr(a, dp);
		for (uint32 i = 0; i < SIFT_TID_DYN_CHUNK_SLOTS; i++)
		{
			uint32		idx = (off + i) & (SIFT_TID_DYN_CHUNK_SLOTS - 1);
			uint32		owner = pg_atomic_read_u32(&chunk[idx].owner);

			if ((owner == 0 || dyn_lease_is_idle(owner)) && dyn_claim_entry(&chunk[idx], owner, loc, seq))
				return dyn_slot_handle(sh, k, idx);
		}
	}

	/* Pass 2: grow shard by one 64-slot chunk under shard grow_lock */
	LWLockAcquire(&shard->grow_lock, LW_EXCLUSIVE);
	nc = pg_atomic_read_u32(&shard->nchunks);
	/* Re-check newest chunk in case another backend just grew it */
	if (nc > 0)
	{
		dsa_pointer dp = pg_atomic_read_u64(&shard->chunk_dp[nc - 1]);

		if (dp != InvalidDsaPointer)
		{
			SiftShmTidLease *chunk = dyn_chunk_ptr(a, dp);

			for (uint32 i = 0; i < SIFT_TID_DYN_CHUNK_SLOTS; i++)
			{
				uint32		idx = (off + i) & (SIFT_TID_DYN_CHUNK_SLOTS - 1);
				uint32		owner = pg_atomic_read_u32(&chunk[idx].owner);

				if ((owner == 0 || dyn_lease_is_idle(owner)) && dyn_claim_entry(&chunk[idx], owner, loc, seq))
				{
					LWLockRelease(&shard->grow_lock);
					return dyn_slot_handle(sh, nc - 1, idx);
				}
			}
		}
	}
	if (nc < SIFT_TID_DYN_MAX_CHUNKS)
	{
		Size		bytes = SIFT_TID_DYN_CHUNK_SLOTS * sizeof(SiftShmTidLease) + PG_CACHE_LINE_SIZE;
		dsa_pointer dp = dsa_allocate_extended(a, bytes, DSA_ALLOC_ZERO | DSA_ALLOC_NO_OOM);

		if (dp != InvalidDsaPointer)
		{
			SiftShmTidLease *chunk = dyn_chunk_ptr(a, dp);

			for (uint32 i = 0; i < SIFT_TID_DYN_CHUNK_SLOTS; i++)
			{
				pg_atomic_init_u32(&chunk[i].owner, 0);
				pg_atomic_init_u64(&chunk[i].lo, 0);
				pg_atomic_init_u64(&chunk[i].seq, 0);
			}
			pg_atomic_write_u64(&shard->chunk_dp[nc], dp);
			pg_write_barrier();
			pg_atomic_write_u32(&shard->nchunks, nc + 1);
			LWLockRelease(&shard->grow_lock);
			sift_dsm_note_mapped_bytes(TID_DYN_NAME, dsa_get_total_size(a));
			if (dyn_claim_entry(&chunk[0], 0, loc, seq))
				return dyn_slot_handle(sh, nc, 0);
			/* Rare race where another backend claimed slot 0 immediately: scan chunk */
			for (uint32 i = 1; i < SIFT_TID_DYN_CHUNK_SLOTS; i++)
			{
				uint32		owner = pg_atomic_read_u32(&chunk[i].owner);

				if ((owner == 0 || dyn_lease_is_idle(owner)) && dyn_claim_entry(&chunk[i], owner, loc, seq))
					return dyn_slot_handle(sh, nc, i);
			}
			return -1;
		}
	}
	LWLockRelease(&shard->grow_lock);
	return -1;
}

SiftShmTidLease *
sift_tid_dyn_slot(int slot)
{
	TidDynCtrl *c;
	dsa_area   *a;
	uint32		rel,
				sh,
				chunk,
				idx;
	dsa_pointer dp;

	Assert(slot >= SIFT_SHM_TID_LEASES);
	c = dyn_ctrl_get();
	if (c == NULL || (a = dyn_area_attach(c, false)) == NULL)
		return NULL;
	rel = (uint32) (slot - SIFT_SHM_TID_LEASES);
	idx = rel % SIFT_TID_DYN_CHUNK_SLOTS;
	rel /= SIFT_TID_DYN_CHUNK_SLOTS;
	chunk = rel % SIFT_TID_DYN_MAX_CHUNKS;
	sh = rel / SIFT_TID_DYN_MAX_CHUNKS;
	if (sh >= SIFT_TID_DYN_SHARDS)
		return NULL;
	dp = pg_atomic_read_u64(&c->shard[sh].chunk_dp[chunk]);
	if (dp == InvalidDsaPointer)
		return NULL;
	return &dyn_chunk_ptr(a, dp)[idx];
}

void
sift_tid_dyn_scan_floor(uint32 sh, const RelFileLocator *loc, uint64 *floor)
{
	TidDynCtrl *c = dyn_ctrl_get();
	TidDynShard *shard;
	uint32		nc;
	dsa_area   *a;

	/* Fail closed if the DSM control segment could not be attached or shard is invalid */
	if (c == NULL || sh >= SIFT_TID_DYN_SHARDS)
	{
		*floor = 0;
		return;
	}
	shard = &c->shard[sh];
	nc = pg_atomic_read_u32(&shard->nchunks);
	if (nc == 0)
		return;
	if (nc > SIFT_TID_DYN_MAX_CHUNKS)
	{
		*floor = 0;
		return;
	}
	pg_read_barrier();
	a = dyn_area_attach(c, false);
	if (a == NULL)
	{
		*floor = 0;
		return;
	}
	for (uint32 k = 0; k < nc; k++)
	{
		dsa_pointer dp = pg_atomic_read_u64(&shard->chunk_dp[k]);
		SiftShmTidLease *chunk;

		if (dp == InvalidDsaPointer)
		{
			*floor = 0;
			return;
		}
		chunk = dyn_chunk_ptr(a, dp);
		for (uint32 i = 0; i < SIFT_TID_DYN_CHUNK_SLOTS; i++)
		{
			SiftShmTidLease *l = &chunk[i];

			for (;;)
			{
				uint64		seq = pg_atomic_read_u64(&l->seq),
							lo;
				uint32		owner;
				bool		mine;

				pg_read_barrier();
				if ((owner = pg_atomic_read_u32(&l->owner)) == 0)
					break;
				pg_read_barrier();
				mine = RelFileLocatorEquals(l->locator, *loc);
				lo = pg_atomic_read_u64(&l->lo);
				pg_read_barrier();
				if (owner == SIFT_TID_LEASE_CLAIMING || pg_atomic_read_u64(&l->seq) != seq)
				{
					CHECK_FOR_INTERRUPTS();
					continue;
				}
				if (mine && dyn_lease_is_idle(owner))
				{
					if (!pg_atomic_compare_exchange_u32(&l->owner, &owner, SIFT_TID_LEASE_CLAIMING))
						continue;
					pg_write_barrier();
					pg_atomic_write_u32(&l->owner, 0);
				}
				else if (mine)
					*floor = Min(*floor, lo);
				break;
			}
		}
	}
}

/* ---------- VM change counters & orphan notes (moved from lease.c to stay <= 1000 lines) ---------- */

static inline uint32
vm_loc_hash(const RelFileLocator *loc)
{
	return hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator));
}

uint64
sift_shm_tid_vm_changes(const RelFileLocator *locator, uint32 stripe, bool record)
{
	Table	   *t = sift_shm_registry();
	pg_atomic_uint64 *changes;

	if (t == NULL)
		return UINT64_MAX;
	changes = &t->vm_changes[(vm_loc_hash(locator) + stripe) % lengthof(t->vm_changes)].n;
	return record ? pg_atomic_add_fetch_u64(changes, 1) : pg_atomic_read_u64(changes);
}

static inline pg_atomic_uint32 *
vm_orphan_of(Table *t, const RelFileLocator *locator)
{
	return &t->vm_orphans[vm_loc_hash(locator) % SIFT_SHM_TID_UNLEASED];
}

void
sift_shm_tid_vm_orphan_note(const RelFileLocator *locator)
{
	Table	   *t = sift_shm_registry();

	if (t != NULL)
		pg_atomic_fetch_add_u32(vm_orphan_of(t, locator), 1);
}

uint32
sift_shm_tid_vm_orphan_read(const RelFileLocator *locator)
{
	Table	   *t = sift_shm_registry();

	return t != NULL ? pg_atomic_read_u32(vm_orphan_of(t, locator)) : 0;
}

bool
sift_shm_tid_vm_orphan_clear(const RelFileLocator *locator, uint32 seen)
{
	Table	   *t = sift_shm_registry();

	if (t == NULL)
		return true;
	if (seen == 0)
		return pg_atomic_read_u32(vm_orphan_of(t, locator)) == 0;
	return pg_atomic_compare_exchange_u32(vm_orphan_of(t, locator), &seen, 0);
}
