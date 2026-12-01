#include "postgres.h"

#include "agg/par/group.h"
#include "agg/par/host.h"
#include "core/hash.h"
#include "core/par/pool.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

enum { COUNT = 9000, GROUPS_MAX = 5000 };

typedef struct Groups
{
	uint64		keys[COUNT], values[COUNT];
	uint32		want[GROUPS_MAX];
	pg_atomic_uint32 seen[GROUPS_MAX];
} Groups;

static bool
fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *batch, SiftErr *err)
{
	Groups	   *g = arg;

	batch->n = hi - lo;
	batch->key[0] = g->keys + lo;
	batch->arg[0] = g->values + lo;
	return true;
}

static void
emit(void *arg, int worker, const SiftParGroupRow *row)
{
	Groups	   *g = arg;
	uint64		key = row->key[0];

	SIFT_CHECK(key < GROUPS_MAX);
	SIFT_CHECK(row->count == g->want[key]);
	SIFT_CHECK(row->sum[0] == g->want[key]);
	SIFT_CHECK(pg_atomic_fetch_add_u32(&g->seen[key], 1) == 0);
}

static void
run_groups(int workers, int groups)
{
	Groups	   *g = palloc0(sizeof(*g));
	const SiftParGroupSpec spec = {.nk = 1, .nsum = 1};
	const SiftParGroupHooks hooks = {.fill = fill, .emit = emit, .arg = g};

	for (int i = 0; i < COUNT; i++)
	{
		g->keys[i] = sift_fmix64(i) % groups;
		g->values[i] = 1;
		g->want[g->keys[i]]++;
	}
	for (int run = 0; run < 3; run++)
	{
		SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, workers, 64 << 10, 8 << 20, 8 << 20);
		SiftErr		err = {0};
		SiftParGroup *group = sift_par_group_create(ar, &spec, groups > SIFT_PAR_GROUP_LOW, COUNT, &hooks, &err);

		for (int i = 0; i < groups; i++)
			pg_atomic_init_u32(&g->seen[i], 0);
		SIFT_CHECK(group != NULL);
		SIFT_CHECK(sift_par_run(&(SiftParCfg) {.nthreads = workers, .items = COUNT}, &sift_par_group_ops, group, ar, NULL));
		SIFT_CHECK(!sift_par_pool_busy());
		for (int i = 0; i < groups; i++)
			SIFT_CHECK(pg_atomic_read_u32(&g->seen[i]) == (g->want[i] != 0));
		for (int i = 0; i < workers; i++)
			pfree(ar->w[i].scratch.base);
		pfree(ar);
	}
	pfree(g);
}

int
main(void)
{
	for (int workers = 1; workers <= 4; workers *= 2)
	{
		run_groups(workers, 100);
		run_groups(workers, 3000);
		run_groups(workers, GROUPS_MAX);
	}
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return 0;
}
