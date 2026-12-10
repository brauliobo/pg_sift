#include "core/shm/budget.h"
#include "core/host.h"

#include "access/xlog.h"
#include "miscadmin.h"
#include "storage/ipc.h"
#include "storage/proc.h"

#include "core/dispatch.h"
#include "core/shm/dsmreg.h"
#include "core/shm/manifest.h"
#include "core/shm/struct_epoch.h"

typedef struct SiftStructEpochs
{
	pg_atomic_uint64 clock;
	SiftEpochSlot readers[FLEXIBLE_ARRAY_MEMBER];
} SiftStructEpochs;

static SiftStructEpochs *epochs;
static bool attached;
static uint32 depth;
static int listener;

static void
init_epochs(SIFT_DSM_INIT_ARGS)
{
	SiftStructEpochs *e = (SiftStructEpochs *) TYPEALIGN(PG_CACHE_LINE_SIZE, (uintptr_t) ptr);

	pg_atomic_init_u64(&e->clock, 1);
	for (int i = 0; i < MaxBackends; i++)
		pg_atomic_init_u64(&e->readers[i].epoch, 0);
}

static void
clear_reader(void)
{
	if (epochs != NULL && (uint32) MyProcNumber < (uint32) MaxBackends)
		pg_atomic_write_u64(&epochs->readers[MyProcNumber].epoch, 0);
	depth = 0;
}

static void
epoch_exit(int code, Datum arg)
{
	clear_reader();
}

static void
epoch_xact(XactEvent event, void *arg)
{
	if (sift_xact_is_end(event) && depth != 0)
		clear_reader();
}

bool
sift_struct_epoch_attach(void)
{
	if (!attached)
	{
		Size bytes = offsetof(SiftStructEpochs, readers) + MaxBackends * sizeof(SiftEpochSlot) + PG_CACHE_LINE_SIZE;
		void *raw = sift_dsm_try("sift_struct_epoch", bytes, init_epochs);

		attached = true;
		if (raw != NULL)
		{
			epochs = (SiftStructEpochs *) TYPEALIGN(PG_CACHE_LINE_SIZE, (uintptr_t) raw);
			sift_shm_register_before_exit(epoch_exit, 0);
			listener = sift_xact_callback(epoch_xact, NULL);
		}
	}
	return epochs != NULL;
}

bool
sift_struct_epoch_enter(void)
{
	if (RecoveryInProgress() || !sift_struct_epoch_attach() || (uint32) MyProcNumber >= (uint32) MaxBackends)
		return false;
	if (depth++ == 0)
	{
		sift_xact_touch_callback(listener);
		pg_atomic_write_u64(&epochs->readers[MyProcNumber].epoch, pg_atomic_read_u64(&epochs->clock));
		pg_memory_barrier();
	}
	return true;
}

void
sift_struct_epoch_leave(void)
{
	Assert(depth > 0);
	if (--depth == 0)
	{
		pg_memory_barrier();
		clear_reader();
	}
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
sift_struct_epoch_floor(void)
{
	uint64 floor = PG_UINT64_MAX;

	if (epochs == NULL)
		return 0;

	for (int i = 0; i < MaxBackends; i++)
	{
		uint64 reader = pg_atomic_read_u64(&epochs->readers[i].epoch);

		if (reader != 0)
			floor = Min(floor, reader);
	}
	return floor;
}
