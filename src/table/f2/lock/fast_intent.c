/*
 * table/f2/lock/fast_intent.c - the intention of a row locker, as a record in shared memory (f2_lock_esc.h).
 *
 * Every process has FAST_PER_PROC slots after the table of the row locks, a slot for a relation or partition whose rows its transaction holds: the key, the top transaction, and the strongest mode of
 * the intention in it. The process alone writes its slots, so the lock manager of the server and its partition locks are not taken for what is not contended. A coarse lock raises the count of the
 * stripe of its key first, and then reads the slots: a locker writes its slot, and then reads the count. Each of the two sees the other's write, so a coarse lock never misses an intention that
 * is held, and a locker that finds the count raised takes the page lock, where the coarse lock then is (the barriers are the full ones of an atomic that is written and one that is added to).
 * A locker counts the slot it takes in fast_active of the stripe of its key before it writes it, and a coarse lock that finds that count zero after it raised its own has no slot to read.
 * A process also sets the bit of the slot in its used mask before it writes the mode, and clears it after the mode is 0: a coarse lock reads the slots of the bits it finds, one load for a
 * process that holds none.
 *
 * The key and the xid of a slot are written between two raises of its seq, odd while they change: a coarse lock reads them whole, at an even seq that is the same after, or reads again.
 *
 * The directory of the coarse holders is read here too, for the holder in the way of a request: the xids of a stripe are copied under its lock, and whether they run is asked after.
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/twophase.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/proc.h"
#include "storage/procarray.h"

#include "core/locator.h"
#include "core/shm/port.h"
#include "table/f2/lock/esc.h"

#define FAST_PER_PROC	128
#define FAST_WORDS		(FAST_PER_PROC / 64)

typedef struct SiftFastIntent
{
	RelFileLocator locator;
	TransactionId xid;
	uint64		part_id;		/* SIFT_ESC_PART_ALL: the relation */
	pg_atomic_uint32 mode;		/* a LockTupleMode plus one, or 0 for a free slot */
	pg_atomic_uint32 seq;		/* odd while the key and the xid change */
} SiftFastIntent;

/* What a coarse lock reads of a slot, all of it from one moment */
typedef struct SiftFastSeen
{
	RelFileLocator locator;
	TransactionId xid;
	uint64		part_id;
	uint32		mode;
} SiftFastSeen;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftFastProc
{
	SiftFastIntent slot[FAST_PER_PROC];
	pg_atomic_uint64 used[FAST_WORDS];		/* a bit for each slot whose mode is not 0, written by its process alone: the barriers of the mode order it */
} SiftFastProc;

StaticAssertDecl(sizeof(SiftFastIntent) == 32, "a slot of a fast intention is 32 bytes");
StaticAssertDecl(sizeof(SiftFastProc) % PG_CACHE_LINE_SIZE == 0, "SiftFastProc must end on a cache line");

#ifdef SIFT_TESTING
int			sift_test_esc_buckets = 0;
#endif

static uint32 esc_buckets_cfg = 0;
static shmem_request_hook_type prev_shmem_request_hook = NULL;

static void
esc_shmem_request(void)
{
	if (prev_shmem_request_hook != NULL)
		prev_shmem_request_hook();
	esc_buckets_cfg = (uint32) Max(SIFT_ESC_BUCKETS, MaxBackends + max_prepared_xacts);
}

void
sift_esc_init(void)
{
	if (process_shared_preload_libraries_in_progress)
	{
		prev_shmem_request_hook = shmem_request_hook;
		shmem_request_hook = esc_shmem_request;
	}
}

uint32
sift_esc_buckets(const SiftRowLockShmLayout *s)
{
	if (s != NULL)
		return s->esc_buckets;
	if (esc_buckets_cfg == 0)
		esc_buckets_cfg = (uint32) Max(SIFT_ESC_BUCKETS, MaxBackends + max_prepared_xacts);
	return esc_buckets_cfg;
}

uint32
sift_esc_dir_cap(const SiftRowLockShmLayout *s)
{
	uint32		cap = sift_esc_buckets(s);

#ifdef SIFT_TESTING
	if (sift_test_esc_buckets > 0)
		return Min(cap, (uint32) sift_test_esc_buckets);
#endif
	return cap;
}


static int
nprocs(void)
{
	return MaxBackends + NUM_AUXILIARY_PROCS;
}

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftFastBitmap
{
	pg_atomic_uint64 bits;
} SiftFastBitmap;

StaticAssertDecl(sizeof(SiftFastBitmap) % PG_CACHE_LINE_SIZE == 0, "SiftFastBitmap must end on a cache line");

static int
active_words(void)
{
	return (nprocs() + 64 * SIFT_FAST_SHARDS - 1) / (64 * SIFT_FAST_SHARDS) * SIFT_FAST_SHARDS;
}

static SiftFastProc *
procs_of(SiftRowLockShmLayout *s)
{
	return (SiftFastProc *) (s + 1);
}

static SiftFastBitmap *
active_of(SiftRowLockShmLayout *s)
{
	return (SiftFastBitmap *) (procs_of(s) + nprocs());
}

Size
sift_fast_intent_bytes(void)
{
	return (Size) nprocs() * sizeof(SiftFastProc) + (Size) active_words() * sizeof(SiftFastBitmap);
}

SiftPartEscEntry *
sift_esc_entries(SiftRowLockShmLayout *s, uint32 si)
{
	return (SiftPartEscEntry *) ((char *) (s + 1) + sift_fast_intent_bytes()) + (Size) si * s->esc_buckets;
}

/* The page lock a partition is held by in the lock manager (SIFT_LOCK_PART_ESC_BLKNO): the partitions that share one are one key here, so that a coarse lock of one meets the intention of the other */
static uint64
lock_key(uint64 part_id)
{
	return part_id == SIFT_ESC_PART_ALL ? SIFT_ESC_PART_ALL : 1 + part_id % SIFT_LOCK_PART_ESC_SLOTS;
}

static uint32
stripe_of(const RelFileLocator *loc, uint64 part_id)
{
	return sift_esc_stripe_of(loc, lock_key(part_id));
}

static pg_atomic_uint32 *
fast_active(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id)
{
	return &s->fast[MyProcNumber % SIFT_FAST_SHARDS].active[stripe_of(loc, part_id)];
}

static bool
proc_active(SiftFastProc *p)
{
	for (int w = 0; w < FAST_WORDS; w++)
		if (pg_atomic_read_u64(&p->used[w]) != 0)
			return true;
	return false;
}

/* A coarse reader must see the active bit before it can miss the fast owner's mode. */
static void
slot_write(SiftRowLockShmLayout *s, SiftFastProc *p, int j, uint32 mode)
{
	SiftFastIntent *i = &p->slot[j];
	pg_atomic_uint64 *used = &p->used[j / 64];
	int shard = MyProcNumber % SIFT_FAST_SHARDS;
	int batch = MyProcNumber / (64 * SIFT_FAST_SHARDS);
	pg_atomic_uint64 *active = &active_of(s)[batch * SIFT_FAST_SHARDS + shard].bits;
	uint64		bit = UINT64CONST(1) << (j % 64);
	uint64		proc_bit = UINT64CONST(1) << (MyProcNumber / SIFT_FAST_SHARDS % 64);
	uint32		before = pg_atomic_read_u32(&i->mode);

	if (before == 0 && mode != 0)
	{
		if (!proc_active(p))
			pg_atomic_fetch_or_u64(active, proc_bit);
		pg_atomic_fetch_add_u32(fast_active(s, &i->locator, i->part_id), 1);
		pg_atomic_write_u64(used, pg_atomic_read_u64(used) | bit);
	}
	pg_atomic_write_membarrier_u32(&i->mode, mode);
	if (before != 0 && mode == 0)
	{
		pg_atomic_write_u64(used, pg_atomic_read_u64(used) & ~bit);
		pg_atomic_fetch_sub_u32(fast_active(s, &i->locator, i->part_id), 1);
		if (!proc_active(p))
			pg_atomic_fetch_and_u64(active, ~proc_bit);
	}
}

static SiftFastProc *
mine(SiftRowLockShmLayout *s)
{
	return MyProcNumber >= 0 && MyProcNumber < nprocs() ? &procs_of(s)[MyProcNumber] : NULL;
}

static int
free_slot(SiftFastProc *p)
{
	for (int w = 0; w < FAST_WORDS; w++)
	{
		uint64		free = ~pg_atomic_read_u64(&p->used[w]);

		if (free != 0)
			return w * 64 + pg_rightmost_one_pos64(free);
	}
	return -1;
}

void
sift_fast_intent_init(SiftRowLockShmLayout *s)
{
	for (int shard = 0; shard < SIFT_FAST_SHARDS; shard++)
		for (int stripe = 0; stripe < SIFT_ESC_STRIPES; stripe++)
			pg_atomic_init_u32(&s->fast[shard].active[stripe], 0);
	for (int w = 0; w < active_words(); w++)
		pg_atomic_init_u64(&active_of(s)[w].bits, 0);
	for (int pn = 0; pn < nprocs(); pn++)
	{
		for (int w = 0; w < FAST_WORDS; w++)
			pg_atomic_init_u64(&procs_of(s)[pn].used[w], 0);
		for (int j = 0; j < FAST_PER_PROC; j++)
		{
			pg_atomic_init_u32(&procs_of(s)[pn].slot[j].mode, 0);
			pg_atomic_init_u32(&procs_of(s)[pn].slot[j].seq, 0);
		}
	}
}

/* The key and the top transaction of a free slot of this process, between the two raises of its seq: the xid is assigned before, as its assignment may fail.
 * Readers copy them while the seq may move, so both sides access them atomically (relaxed) and the seq orders them */
static void
slot_own(SiftFastIntent *i, const RelFileLocator *loc, uint64 part_id)
{
	TransactionId xid = GetTopTransactionId();

	pg_atomic_fetch_add_u32(&i->seq, 1);
	sift_locator_store_relaxed(&i->locator, loc);
	__atomic_store_n(&i->part_id, part_id, __ATOMIC_RELAXED);
	__atomic_store_n(&i->xid, xid, __ATOMIC_RELAXED);
	pg_atomic_fetch_add_u32(&i->seq, 1);
}

static SiftFastSeen
slot_read(SiftFastIntent *i)
{
	SiftFastSeen seen;
	uint32		seq,
				spins = 0;

	do
	{
		while ((seq = pg_atomic_read_membarrier_u32(&i->seq)) % 2 != 0)
			sift_spin_backoff(&spins);
		seen = (SiftFastSeen) {sift_locator_load_relaxed(&i->locator), __atomic_load_n(&i->xid, __ATOMIC_RELAXED),
		__atomic_load_n(&i->part_id, __ATOMIC_RELAXED), pg_atomic_read_u32(&i->mode)};
		pg_read_barrier();
		if (pg_atomic_read_u32(&i->seq) == seq)
			break;
		sift_spin_backoff(&spins);
	} while (true);
	return seen;
}

int
sift_fast_intent_set(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id, int slot, LockTupleMode mode, uint32 epoch)
{
	SiftFastProc *p = mine(s);
	SiftFastIntent *i;
	uint32		before;

	if (p == NULL || (slot < 0 && (slot = free_slot(p)) < 0))
		return -1;
	i = &p->slot[slot];
	before = pg_atomic_read_u32(&i->mode);
	if (before == 0)
		slot_own(i, loc, part_id);
	slot_write(s, p, slot, mode + 1);
	if (pg_atomic_read_u32(&s->esc[stripe_of(loc, part_id)].coarse_active) == 0)
	{
		pg_read_barrier();
		if (pg_atomic_read_u32(&s->prepared_epoch) == epoch)
			return slot;
	}
	slot_write(s, p, slot, before);
	return -1;
}

void
sift_fast_intent_restore(SiftRowLockShmLayout *s, int slot, int mode)
{
	slot_write(s, mine(s), slot, mode < 0 ? 0 : mode + 1);
}

static TransactionId
proc_conflict(SiftFastProc *p, const RelFileLocator *loc, uint64 part_id, SiftEscModes want)
{
	for (int w = 0; w < FAST_WORDS; w++)
		for (uint64 used = pg_atomic_read_u64(&p->used[w]); used != 0; used &= used - 1)
		{
			SiftFastSeen i = slot_read(&p->slot[w * 64 + pg_rightmost_one_pos64(used)]);

			if (i.mode != 0 && lock_key(i.part_id) == lock_key(part_id) && RelFileLocatorEquals(i.locator, *loc) && !TransactionIdIsCurrentTransactionId(i.xid) &&
				sift_esc_modes_conflict(want, sift_esc_intent_modes((LockTupleMode) (i.mode - 1))) && TransactionIdIsInProgress(i.xid))
				return i.xid;
		}
	return InvalidTransactionId;
}

/* Read the bitmap after the full barrier of fast_active, which follows the raise of coarse_active. */
TransactionId
sift_fast_intent_conflict(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id, SiftEscModes want)
{
	SiftFastProc *procs = procs_of(s);
	SiftFastBitmap *active = active_of(s);
	uint32 stripe = stripe_of(loc, part_id);
	uint32 any = 0;

	pg_memory_barrier();
	for (int i = 0; i < SIFT_FAST_SHARDS; i++)
		any |= pg_atomic_read_u32(&s->fast[i].active[stripe]);
	if (any == 0)
		return InvalidTransactionId;
	pg_memory_barrier();
	for (int w = 0; w < active_words(); w++)
	{
		int base = w / SIFT_FAST_SHARDS * 64 * SIFT_FAST_SHARDS + w % SIFT_FAST_SHARDS;

		for (uint64 used = pg_atomic_read_u64(&active[w].bits); used != 0; used &= used - 1)
		{
			int procno = base + pg_rightmost_one_pos64(used) * SIFT_FAST_SHARDS;
			TransactionId xid = proc_conflict(&procs[procno], loc, part_id, want);

			CHECK_FOR_INTERRUPTS();
			if (TransactionIdIsValid(xid))
				return xid;
		}
	}
	return InvalidTransactionId;
}

void
sift_fast_intent_release_all(SiftRowLockShmLayout *s)
{
	SiftFastProc *p = mine(s);

	for (int w = 0; p != NULL && w < FAST_WORDS; w++)
		for (uint64 used = pg_atomic_read_u64(&p->used[w]); used != 0; used &= used - 1)
			slot_write(s, p, w * 64 + pg_rightmost_one_pos64(used), 0);
}

void
sift_esc_coarse_enter(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id)
{
	pg_atomic_fetch_add_u32(&s->esc[stripe_of(loc, part_id)].coarse_active, 1);
}

void
sift_esc_coarse_leave(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id)
{
	pg_atomic_fetch_sub_u32(&s->esc[stripe_of(loc, part_id)].coarse_active, 1);
}

/* ---- the directory of the coarse holders ---- */

typedef struct DirHolder
{
	TransactionId xid;
	bool		hit;			/* dir_copy: the entry is in the way of want; sift_esc_dir_reap: its holder ended */
} DirHolder;

/* The holders of the stripe, copied under its lock; hit: the entry holds the key in a mode that conflicts with want (NULL: every entry) */
static uint32
dir_copy(SiftRowLockShmLayout *s, uint32 si, const RelFileLocator *loc, uint64 part_id, const SiftEscModes *want, DirHolder *out, uint32 cap)
{
	uint32		n;
	const SiftPartEscEntry *entries = sift_esc_entries(s, si);

	LWLockAcquire(&s->esc[si].lock, LW_SHARED);
	n = Min(s->esc[si].n, cap);
	for (uint32 i = 0; i < n; i++)
	{
		const SiftPartEscEntry *e = &entries[i];

		out[i] = (DirHolder) {e->top_xid, want == NULL || (e->part_id == part_id && RelFileLocatorEquals(e->locator, *loc) &&
															sift_esc_modes_conflict(*want, sift_esc_coarse_modes((LockTupleMode) e->mode)))};
	}
	LWLockRelease(&s->esc[si].lock);
	return n;
}

static DirHolder *
dir_buf(uint32 cap, DirHolder *stack_buf)
{
	/* check-memory: allow bounded to esc_buckets (MaxBackends + max_prepared_xacts) */
	return cap <= SIFT_ESC_BUCKETS ? stack_buf : palloc(sizeof(DirHolder) * cap);
}

static TransactionId
holder_in_the_way(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id, SiftEscModes want)
{
	DirHolder	stack_buf[SIFT_ESC_BUCKETS];
	uint32		cap = sift_esc_buckets(s);
	DirHolder  *h = dir_buf(cap, stack_buf);
	uint32		n = dir_copy(s, sift_esc_stripe_of(loc, part_id), loc, part_id, &want, h, cap);
	TransactionId xid = InvalidTransactionId;

	for (uint32 i = 0; i < n; i++)
		if (h[i].hit && !TransactionIdIsCurrentTransactionId(h[i].xid) && TransactionIdIsInProgress(h[i].xid))
		{
			xid = h[i].xid;
			break;
		}
	if (h != stack_buf)
		pfree(h);
	return xid;
}

TransactionId
sift_esc_in_the_way(SiftRowLockShmLayout *s, const RelFileLocator *loc, uint64 part_id, SiftEscModes want)
{
	TransactionId xid = holder_in_the_way(s, loc, part_id, want);

	if (!TransactionIdIsValid(xid))
		xid = sift_fast_intent_conflict(s, loc, part_id, want);
	return TransactionIdIsValid(xid) || part_id == SIFT_ESC_PART_ALL ? xid : holder_in_the_way(s, loc, SIFT_ESC_PART_ALL, want);
}

void
sift_esc_dir_reap(SiftRowLockShmLayout *s, uint32 si)
{
	DirHolder	stack_buf[SIFT_ESC_BUCKETS];
	uint32		cap = sift_esc_buckets(s);
	DirHolder  *h = dir_buf(cap, stack_buf);
	uint32		n = dir_copy(s, si, NULL, 0, NULL, h, cap),
				ended = 0;
	uint32	   *count = &s->esc[si].n;
	SiftPartEscEntry *entries = sift_esc_entries(s, si);

	for (uint32 i = 0; i < n; i++)
		ended += (h[i].hit = !TransactionIdIsInProgress(h[i].xid));
	if (ended == 0)
	{
		if (h != stack_buf)
			pfree(h);
		return;
	}
	LWLockAcquire(&s->esc[si].lock, LW_EXCLUSIVE);
	for (uint32 i = 0; i < *count;)
	{
		bool		gone = false;

		for (uint32 j = 0; j < n && !gone; j++)
			gone = h[j].hit && h[j].xid == entries[i].top_xid;
		if (gone)
			entries[i] = entries[--*count];
		else
			i++;
	}
	LWLockRelease(&s->esc[si].lock);
	if (h != stack_buf)
		pfree(h);
}

void
sift_esc_dir_drop(SiftRowLockShmLayout *s, const RelFileLocator *loc, Oid db)
{
	if (s == NULL)
		return;
	for (int si = 0; si < SIFT_ESC_STRIPES; si++)
	{
		SiftPartEscEntry *entries = sift_esc_entries(s, si);
		uint32	   *n = &s->esc[si].n;

		LWLockAcquire(&s->esc[si].lock, LW_EXCLUSIVE);
		for (uint32 i = 0; i < *n;)
			if (loc != NULL ? RelFileLocatorEquals(entries[i].locator, *loc) : entries[i].locator.dbOid == db)
				entries[i] = entries[--*n];
			else
				i++;
		LWLockRelease(&s->esc[si].lock);
	}
}
