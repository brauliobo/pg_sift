#include "core/shm/budget.h"
#include "core/host.h"

#include "access/relation.h"
#include "access/xlog.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "storage/ipc.h"
#include "storage/proc.h"
#include "storage/spin.h"
#include "utils/rel.h"

#include "core/catname.h"
#include "core/dispatch.h"
#include "core/shm/dsmreg.h"
#include "core/shm/struct_epoch.h"

#define STRUCT_READERS 8

typedef struct StructReader
{
	RelFileLocator locator;
	uint32 depth;
	uint64 epoch;
} StructReader;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) BackendReaders
{
	slock_t lock;
	/* Beyond the slots, each nested frame shares the outermost epoch for every file. */
	pg_atomic_uint32 count;
	StructReader slots[STRUCT_READERS];
} BackendReaders;

StaticAssertDecl(sizeof(BackendReaders) <= 512, "structural reader registry exceeds its per-backend budget");

typedef struct SiftStructEpochs
{
	pg_atomic_uint64 clock;
	BackendReaders readers[FLEXIBLE_ARRAY_MEMBER];
} SiftStructEpochs;

static SiftStructEpochs *epochs;
static BackendReaders *mine;
static bool attached;
static int listener;

SiftStructEpochStats sift_struct_epoch_stats;

static void
init_epochs(SIFT_DSM_INIT_ARGS)
{
	SiftStructEpochs *e = (SiftStructEpochs *) TYPEALIGN(PG_CACHE_LINE_SIZE, (uintptr_t) ptr);

	pg_atomic_init_u64(&e->clock, 1);
	for (int i = 0; i < MaxBackends; i++)
	{
		SpinLockInit(&e->readers[i].lock);
		pg_atomic_init_u32(&e->readers[i].count, 0);
	}
}

static uint32
sift_struct_epoch_active(void)
{
	return mine == NULL ? 0 : pg_atomic_read_u32(&mine->count);
}

static void
clear_reader(void)
{
	if (sift_struct_epoch_active() != 0)
	{
		SpinLockAcquire(&mine->lock);
		pg_atomic_write_u32(&mine->count, 0);
		SpinLockRelease(&mine->lock);
	}
}

static void
epoch_exit(int code, Datum arg)
{
	clear_reader();
}

static void
epoch_xact(XactEvent event, void *arg)
{
	if (sift_xact_is_end(event))
		clear_reader();
}

bool
sift_struct_epoch_attach(void)
{
	if (!attached)
	{
		Size bytes = offsetof(SiftStructEpochs, readers) + MaxBackends * sizeof(BackendReaders) + PG_CACHE_LINE_SIZE;
		void *raw = sift_dsm_try("sift_struct_epoch_2", bytes, init_epochs);

		attached = true;
		if (raw != NULL)
		{
			epochs = (SiftStructEpochs *) TYPEALIGN(PG_CACHE_LINE_SIZE, (uintptr_t) raw);
			if ((uint32) MyProcNumber < (uint32) MaxBackends)
				mine = &epochs->readers[MyProcNumber];
			sift_shm_register_before_exit(epoch_exit, 0);
			listener = sift_xact_callback(epoch_xact, NULL);
		}
	}
	return epochs != NULL;
}

static uint32
reader_index(const BackendReaders *b, uint32 count, RelFileLocator locator)
{
	for (uint32 i = 0; i < count; i++)
		if (RelFileLocatorEquals(b->slots[i].locator, locator))
			return i;
	return count;
}

bool
sift_struct_epoch_enter(Relation rel)
{
	uint32 n;
	uint64 epoch;

	if (RecoveryInProgress() || !sift_struct_epoch_attach() || mine == NULL)
		return false;
	n = sift_struct_epoch_active();
	if (n <= STRUCT_READERS)
	{
		uint32 i = reader_index(mine, n, rel->rd_locator);

		if (i < n)
		{
			mine->slots[i].depth++;
			return true;
		}
	}
	if (n == 0)
		sift_xact_touch_callback(listener);
	epoch = pg_atomic_read_u64(&epochs->clock);
	SpinLockAcquire(&mine->lock);
	if (n < STRUCT_READERS)
		mine->slots[n] = (StructReader) {rel->rd_locator, 1, epoch};
	pg_atomic_write_u32(&mine->count, n + 1);
	SpinLockRelease(&mine->lock);
	pg_memory_barrier();
	if (n == STRUCT_READERS)
		sift_struct_epoch_stats.overflows++;
	sift_struct_epoch_stats.registrations++;
	return true;
}

static void
leave_file(RelFileLocator locator)
{
	uint32 n = sift_struct_epoch_active();

	if (n <= STRUCT_READERS)
	{
		uint32 i = reader_index(mine, n, locator);

		SIFT_INVARIANT(i < n, "structural read ends on its registered file");
		if (--mine->slots[i].depth != 0)
			return;
		SIFT_INVARIANT(i + 1 == n, "structural reads unwind in reverse order");
	}
	pg_memory_barrier();
	SpinLockAcquire(&mine->lock);
	pg_atomic_write_u32(&mine->count, n - 1);
	SpinLockRelease(&mine->lock);
}

void
sift_struct_epoch_leave(Relation rel)
{
	leave_file(rel->rd_locator);
}

typedef struct EpochHold
{
	MemoryContextCallback release;
	RelFileLocator locator;
} EpochHold;

static void
release_hold(void *arg)
{
	EpochHold *hold = arg;

	if (sift_struct_epoch_active())
		leave_file(hold->locator);
}

bool
sift_struct_epoch_hold(Relation rel, MemoryContext owner)
{
	EpochHold *hold = MemoryContextAlloc(owner, sizeof(*hold));

	if (!sift_struct_epoch_enter(rel))
	{
		pfree(hold);
		return false;
	}
	hold->locator = rel->rd_locator;
	hold->release = (MemoryContextCallback) {release_hold, hold, NULL};
	MemoryContextRegisterResetCallback(owner, &hold->release);
	return true;
}

uint64
sift_struct_epoch_advance(uint64 persisted)
{
	uint64 old = pg_atomic_read_u64(&epochs->clock);
	uint64 retire;

	do
		retire = Max(old, persisted + 1);
	while (!pg_atomic_compare_exchange_u64(&epochs->clock, &old, retire + 1));
	return retire;
}

uint64
sift_struct_epoch_floor(Relation rel)
{
	uint64 floor = PG_UINT64_MAX;

	if (epochs == NULL)
		return 0;
	sift_struct_epoch_stats.samples++;
	for (int i = 0; i < MaxBackends; i++)
	{
		BackendReaders *b = &epochs->readers[i];
		uint32 n, slot;

		if (pg_atomic_read_u32(&b->count) == 0)
			continue;
		SpinLockAcquire(&b->lock);
		n = pg_atomic_read_u32(&b->count);
		slot = n > STRUCT_READERS ? 0 : reader_index(b, n, rel->rd_locator);
		if (slot < n)
		{
			floor = Min(floor, b->slots[slot].epoch);
			sift_struct_epoch_stats.conflicts++;
		}
		SpinLockRelease(&b->lock);
		sift_struct_epoch_stats.checked += Min(slot + 1, n);
	}
	return floor;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_epoch_leave);
PG_FUNCTION_INFO_V1(sift_test_f2_epoch_stats);

Datum
sift_test_f2_epoch_leave(PG_FUNCTION_ARGS)
{
	Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);

	sift_struct_epoch_leave(rel);
	relation_close(rel, AccessShareLock);
	PG_RETURN_VOID();
}

Datum
sift_test_f2_epoch_stats(PG_FUNCTION_ARGS)
{
	const SiftStructEpochStats *s = &sift_struct_epoch_stats;
	Datum v[] = {Int32GetDatum(sift_struct_epoch_active()), Int64GetDatum(s->registrations),
		Int64GetDatum(s->samples), Int64GetDatum(s->checked), Int64GetDatum(s->conflicts),
		Int64GetDatum(s->reader_blocked), Int64GetDatum(s->replay_blocked), Int64GetDatum(s->meta_locks),
		Int64GetDatum(s->overflows)};
	bool nulls[lengthof(v)] = {0};
	TupleDesc td;

	get_call_result_type(fcinfo, NULL, &td);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), v, nulls)));
}
#endif
