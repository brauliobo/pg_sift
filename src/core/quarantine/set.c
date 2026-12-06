/*
 * core/quarantine/set.c - the shared table of quarantined relations (core/quarantine/set.h).
 *
 * Up to QSET_INLINE relations stay inline in the small DSM header under a spinlock; once a
 * table grows past QSET_INLINE, storage transitions one-way into a DSA-backed resizable array
 * and open-addressed hash table guarded by an LWLock. Each backend keeps only a tiny static
 * mirror descriptor and allocates its lookup table on demand in TopMemoryContext.
 */
#include "core/host.h"

#include "port/atomics.h"
#include "storage/lwlock.h"
#include "storage/spin.h"
#include "utils/dsa.h"
#include "utils/memutils.h"

#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/quarantine/set.h"
#include "core/shm/port.h"

#define QSET_NAME		"sift_quarantine_set_2"
#define QSET_TRANCHE	"sift_qset"
#define QSET_INLINE		256
#define QSET_MIRROR_MIN	256

typedef struct SiftQSet
{
	slock_t		lock;
	pg_atomic_uint64 gen;
	pg_atomic_uint32 dsa_state; /* 0 = inline only, 1 = init dsa_lock, 2 = dsa_lock ready */
	uint32		n;
	uint32		cap;
	uint32		hcap;
	int			tranche;
	LWLock		dsa_lock;
	dsa_handle	area_handle;
	dsa_pointer rel_dp;
	dsa_pointer at_dp;
	RelFileLocator inline_rel[QSET_INLINE];
} SiftQSet;

static dsa_area *qset_dsa;
static bool qset_tranche_registered;

static void
qset_init(SIFT_DSM_INIT_ARGS)
{
	SiftQSet   *q = ptr;

	memset(q, 0, sizeof(*q));
	SpinLockInit(&q->lock);
	pg_atomic_init_u64(&q->gen, 1);
	pg_atomic_init_u32(&q->dsa_state, 0);
	q->area_handle = DSA_HANDLE_INVALID;
	q->rel_dp = InvalidDsaPointer;
	q->at_dp = InvalidDsaPointer;
}

static SiftQSet *
qset(void)
{
	static SiftQSet *q;

	if (q == NULL)
		/* MEM[MEM-SHM-08]: DSM quarantine rel set header sift_quarantine_set_2 (~3.2 kB inline; spills to DSA) */
		q = sift_dsm_join(QSET_NAME, sizeof(SiftQSet), qset_init);
	return q;
}

/* MEM[MEM-CORE-01]: backend quarantine mirror descriptor (40 B BSS; heap-allocated on demand under cachebudget) */
static struct
{
	uint64		gen;
	uint32		n;
	uint32		cap;
	uint32		hcap;
	RelFileLocator *rel;
	uint32	   *at;				/* open addressing over rel, in its chunk after it: index + 1, 0 where empty */
}			mine = {.gen = 1};

static MemoryContext qset_mirror_cx;

static MemoryContext
qset_mirror_ctx(void)
{
	if (qset_mirror_cx == NULL)
		qset_mirror_cx = sift_cache_create_context("sift cache quarantine mirror");
	return qset_mirror_cx;
}

static uint32
locator_slot(const RelFileLocator *loc, uint32 mask)
{
	uint64		x = (uint64) loc->spcOid * UINT64CONST(0x9E3779B97F4A7C15) ^
		(uint64) loc->dbOid * UINT64CONST(0xC2B2AE3D27D4EB4F) ^
		(uint64) loc->relNumber * UINT64CONST(0x165667B19E3779F9);

	return (uint32) (x >> 40) & mask;
}

static int
slot_of(const SiftQSet *q, uint32 n, const RelFileLocator *loc)
{
	for (uint32 i = 0; i < n; i++)
		if (RelFileLocatorEquals(q->inline_rel[i], *loc))
			return (int) i;
	return -1;
}

static void
hash_insert(const RelFileLocator *rel, uint32 *at, uint32 mask, uint32 idx)
{
	uint32		p = locator_slot(&rel[idx], mask);

	while (at[p] != 0)
		p = (p + 1) & mask;
	at[p] = idx + 1;
}

static void
hash_rebuild(const RelFileLocator *rel, uint32 n, uint32 *at, uint32 hcap)
{
	uint32		mask = hcap - 1;

	memset(at, 0, (Size) hcap * sizeof(uint32));
	for (uint32 i = 0; i < n; i++)
		hash_insert(rel, at, mask, i);
}

static bool
hash_find(const RelFileLocator *rel, const uint32 *at, uint32 mask, const RelFileLocator *loc, uint32 *pos_out, uint32 *idx_out)
{
	for (uint32 p = locator_slot(loc, mask); at[p] != 0; p = (p + 1) & mask)
	{
		uint32		idx = at[p] - 1;

		if (RelFileLocatorEquals(rel[idx], *loc))
		{
			if (pos_out != NULL)
				*pos_out = p;
			if (idx_out != NULL)
				*idx_out = idx;
			return true;
		}
	}
	return false;
}

static void
hash_delete(const RelFileLocator *rel, uint32 *at, uint32 mask, uint32 empty)
{
	uint32		cur = empty;

	for (;;)
	{
		uint32		entry;
		uint32		home;

		cur = (cur + 1) & mask;
		entry = at[cur];
		if (entry == 0)
		{
			at[empty] = 0;
			return;
		}
		home = locator_slot(&rel[entry - 1], mask);
		if (((cur - home) & mask) >= ((cur - empty) & mask))
		{
			at[empty] = entry;
			empty = cur;
		}
	}
}

/* Once dsa_state left 0, waits out an inline writer that saw it at 0 under the spinlock: inline_rel and n then change only under dsa_lock */
static void
inline_fence(SiftQSet *q)
{
	SpinLockAcquire(&q->lock);
	SpinLockRelease(&q->lock);
}

/*
 * The lock of the area, initialized by the first backend to need it. The tranche is the one shared tranche of the name, had (and registered here) before the state leaves 0, so that nothing
 * between the claim and the publication of the lock can fail and leave the others waiting for a state that never comes
 */
static void
qset_ensure_dsa_lock(SiftQSet *q)
{
	int			tranche;

	if (qset_tranche_registered)
		return;
	tranche = sift_tranche_shared(QSET_TRANCHE);
	for (uint32 spins = 0; pg_atomic_read_u32(&q->dsa_state) != 2;)
	{
		uint32		expected = 0;

		if (pg_atomic_compare_exchange_u32(&q->dsa_state, &expected, 1))
		{
			q->tranche = tranche;
			LWLockInitialize(&q->dsa_lock, tranche);
			pg_write_barrier();
			pg_atomic_write_u32(&q->dsa_state, 2);
			break;
		}
		sift_spin_backoff(&spins);
	}
	pg_read_barrier();
	qset_tranche_registered = true;
}

/*
 * The area mapped by this backend, made where create asks and there is none, with no lock held: the segment of a new area is made, and an area is mapped, outside dsa_lock, and the
 * area of the backend that published its handle first is the one every backend maps
 */
static void
qset_map(SiftQSet *q, bool create)
{
	MemoryContext old;
	dsa_handle	h;
	dsa_area   *mine = NULL;

	if (qset_dsa != NULL)
		return;
	LWLockAcquire(&q->dsa_lock, LW_SHARED);
	h = q->area_handle;
	LWLockRelease(&q->dsa_lock);
	if (h == DSA_HANDLE_INVALID && !create)
		return;
	old = MemoryContextSwitchTo(qset_mirror_ctx());
	if (h == DSA_HANDLE_INVALID)
	{
		mine = dsa_create(q->tranche);
		LWLockAcquire(&q->dsa_lock, LW_EXCLUSIVE);
		if ((h = q->area_handle) == DSA_HANDLE_INVALID)
		{
			dsa_pin(mine);
			q->area_handle = dsa_get_handle(mine);
		}
		LWLockRelease(&q->dsa_lock);
		if (h != DSA_HANDLE_INVALID)
			dsa_detach(mine);
	}
	qset_dsa = h == DSA_HANDLE_INVALID ? mine : dsa_attach(h);
	dsa_pin_mapping(qset_dsa);
	MemoryContextSwitchTo(old);
}

/* dsa_lock in mode, with the area mapped where there is one (create: made where there is none); NULL where there is none */
static dsa_area *
qset_lock(SiftQSet *q, LWLockMode mode, bool create)
{
	for (uint32 spins = 0;;)
	{
		qset_map(q, create);
		LWLockAcquire(&q->dsa_lock, mode);
		if (qset_dsa != NULL || q->area_handle == DSA_HANDLE_INVALID)
			return qset_dsa;
		LWLockRelease(&q->dsa_lock);
		sift_spin_backoff(&spins);
	}
}

/* Caller holds q->dsa_lock LW_EXCLUSIVE. */
static void
qset_dsa_grow(SiftQSet *q, dsa_area *a, uint32 need)
{
	uint32		new_cap = q->cap != 0 ? q->cap : QSET_INLINE * 2;
	uint32		new_hcap;
	dsa_pointer new_rel_dp;
	dsa_pointer new_at_dp;
	RelFileLocator *new_rel;
	uint32	   *new_at;

	while (new_cap < need)
		new_cap *= 2;
	new_hcap = new_cap * 2;

	new_rel_dp = dsa_allocate_extended(a, (Size) new_cap * sizeof(RelFileLocator), DSA_ALLOC_NO_OOM);
	if (!DsaPointerIsValid(new_rel_dp))
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("sift: out of shared memory growing quarantine set")));
	new_at_dp = dsa_allocate_extended(a, (Size) new_hcap * sizeof(uint32), DSA_ALLOC_NO_OOM | DSA_ALLOC_ZERO);
	if (!DsaPointerIsValid(new_at_dp))
	{
		dsa_free(a, new_rel_dp);
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("sift: out of shared memory growing quarantine set")));
	}
	new_rel = (RelFileLocator *) dsa_get_address(a, new_rel_dp);
	new_at = (uint32 *) dsa_get_address(a, new_at_dp);

	if (DsaPointerIsValid(q->rel_dp))
	{
		RelFileLocator *old_rel = (RelFileLocator *) dsa_get_address(a, q->rel_dp);

		if (q->n > 0)
			memcpy(new_rel, old_rel, (Size) q->n * sizeof(RelFileLocator));
		dsa_free(a, q->rel_dp);
		if (DsaPointerIsValid(q->at_dp))
			dsa_free(a, q->at_dp);
	}
	else
	{
		inline_fence(q);
		if (q->n > 0)
			memcpy(new_rel, q->inline_rel, (Size) q->n * sizeof(RelFileLocator));
	}

	hash_rebuild(new_rel, q->n, new_at, new_hcap);
	q->rel_dp = new_rel_dp;
	q->at_dp = new_at_dp;
	q->cap = new_cap;
	q->hcap = new_hcap;
}

static void
mirror_ensure(uint32 need)
{
	uint32		new_cap;
	uint32		new_hcap;
	RelFileLocator *new_rel;

	if (need <= mine.cap)
		return;
	new_cap = mine.cap != 0 ? mine.cap : QSET_MIRROR_MIN;
	while (new_cap < need)
		new_cap *= 2;
	new_hcap = new_cap * 2;
	new_rel = (RelFileLocator *) MemoryContextAlloc(qset_mirror_ctx(), (Size) new_cap * sizeof(RelFileLocator) + (Size) new_hcap * sizeof(uint32));
	if (mine.rel != NULL)
		pfree(mine.rel);
	mine.rel = new_rel;
	mine.at = (uint32 *) (new_rel + new_cap);
	mine.cap = new_cap;
	mine.hcap = new_hcap;
}

void
sift_qset_add(const RelFileLocator *loc)
{
	SiftQSet   *q = qset();
	dsa_area   *a;
	RelFileLocator *rel;
	uint32	   *at;

	if (pg_atomic_read_u32(&q->dsa_state) == 0)
	{
		SpinLockAcquire(&q->lock);
		if (pg_atomic_read_u32(&q->dsa_state) == 0)
		{
			if (slot_of(q, q->n, loc) >= 0)
			{
				SpinLockRelease(&q->lock);
				return;
			}
			if (q->n < QSET_INLINE)
			{
				q->inline_rel[q->n++] = *loc;
				pg_atomic_fetch_add_u64(&q->gen, 1);
				SpinLockRelease(&q->lock);
				return;
			}
		}
		SpinLockRelease(&q->lock);
	}

	qset_ensure_dsa_lock(q);
	a = qset_lock(q, LW_EXCLUSIVE, true);
	if (!DsaPointerIsValid(q->rel_dp) || q->n >= q->cap)
		qset_dsa_grow(q, a, q->n + 1);
	rel = (RelFileLocator *) dsa_get_address(a, q->rel_dp);
	at = (uint32 *) dsa_get_address(a, q->at_dp);
	if (!hash_find(rel, at, q->hcap - 1, loc, NULL, NULL))
	{
		uint32		idx = q->n++;

		rel[idx] = *loc;
		hash_insert(rel, at, q->hcap - 1, idx);
		pg_atomic_fetch_add_u64(&q->gen, 1);
	}
	LWLockRelease(&q->dsa_lock);
}

void
sift_qset_remove(const RelFileLocator *loc)
{
	SiftQSet   *q = qset();
	dsa_area   *a;

	if (pg_atomic_read_u32(&q->dsa_state) == 0)
	{
		SpinLockAcquire(&q->lock);
		if (pg_atomic_read_u32(&q->dsa_state) == 0)
		{
			int			at = slot_of(q, q->n, loc);

			if (at >= 0)
			{
				q->inline_rel[at] = q->inline_rel[--q->n];
				pg_atomic_fetch_add_u64(&q->gen, 1);
			}
			SpinLockRelease(&q->lock);
			return;
		}
		SpinLockRelease(&q->lock);
	}

	qset_ensure_dsa_lock(q);
	a = qset_lock(q, LW_EXCLUSIVE, false);
	if (!DsaPointerIsValid(q->rel_dp))
	{
		int			at;

		inline_fence(q);
		at = slot_of(q, q->n, loc);
		if (at >= 0)
		{
			q->inline_rel[at] = q->inline_rel[--q->n];
			pg_atomic_fetch_add_u64(&q->gen, 1);
		}
	}
	else if (a != NULL)
	{
		RelFileLocator *rel = (RelFileLocator *) dsa_get_address(a, q->rel_dp);
		uint32	   *at = (uint32 *) dsa_get_address(a, q->at_dp);
		uint32		mask = q->hcap - 1;
		uint32		pos = 0;
		uint32		idx = 0;

		if (hash_find(rel, at, mask, loc, &pos, &idx))
		{
			uint32		last = --q->n;

			if (idx != last)
			{
				uint32		last_pos = 0;

				if (hash_find(rel, at, mask, &rel[last], &last_pos, NULL))
					at[last_pos] = idx + 1;
				rel[idx] = rel[last];
			}
			hash_delete(rel, at, mask, pos);
			pg_atomic_fetch_add_u64(&q->gen, 1);
		}
	}
	LWLockRelease(&q->dsa_lock);
}

static void
refresh(SiftQSet *q)
{
	uint64		gen;
	uint32		n = 0;

	if (pg_atomic_read_u32(&q->dsa_state) == 0)
	{
		RelFileLocator tmp[QSET_INLINE];
		bool		was_inline = false;

		SpinLockAcquire(&q->lock);
		if (pg_atomic_read_u32(&q->dsa_state) == 0)
		{
			gen = pg_atomic_read_u64(&q->gen);
			n = q->n;
			if (n > 0)
				memcpy(tmp, q->inline_rel, (Size) n * sizeof(RelFileLocator));
			was_inline = true;
		}
		SpinLockRelease(&q->lock);
		if (was_inline)
		{
			/* the mirror names the generation only once it holds it: a failure to grow leaves it stale, read again on the next call */
			if (n > 0)
			{
				mirror_ensure(n);
				memcpy(mine.rel, tmp, (Size) n * sizeof(RelFileLocator));
				hash_rebuild(mine.rel, n, mine.at, mine.hcap);
			}
			mine.gen = gen;
			mine.n = n;
			return;
		}
	}

	qset_ensure_dsa_lock(q);
	for (uint32 spins = 0;;)
	{
		uint32		need;
		dsa_area   *a = qset_lock(q, LW_SHARED, false);

		if (!DsaPointerIsValid(q->rel_dp))
			inline_fence(q);
		gen = pg_atomic_read_u64(&q->gen);
		n = q->n;
		if (n == 0)
		{
			LWLockRelease(&q->dsa_lock);
			mine.gen = gen;
			mine.n = 0;
			return;
		}
		if (n <= mine.cap)
		{
			if (!DsaPointerIsValid(q->rel_dp))
				memcpy(mine.rel, q->inline_rel, (Size) n * sizeof(RelFileLocator));
			else
				memcpy(mine.rel, dsa_get_address(a, q->rel_dp), (Size) n * sizeof(RelFileLocator));
			LWLockRelease(&q->dsa_lock);
			hash_rebuild(mine.rel, n, mine.at, mine.hcap);
			mine.gen = gen;
			mine.n = n;
			return;
		}
		need = n;
		LWLockRelease(&q->dsa_lock);
		mirror_ensure(need);
		if (spins > 0)
			sift_spin_backoff(&spins);
		else
		{
			CHECK_FOR_INTERRUPTS();
			spins++;
		}
	}
}

bool
sift_qset_has(const RelFileLocator *loc)
{
	SiftQSet   *q = qset();

	if (pg_atomic_read_u64(&q->gen) != mine.gen)
		refresh(q);
	if (mine.n == 0)
		return false;
	return hash_find(mine.rel, mine.at, mine.hcap - 1, loc, NULL, NULL);
}

uint64
sift_qset_generation(void)
{
	return pg_atomic_read_u64(&qset()->gen);
}

int
sift_qset_count(void)
{
	SiftQSet   *q = qset();

	refresh(q);
	return (int) mine.n;
}
