/*
 * test/unit/agg/par/run.c - arena clamping at SIFT_PAR_GROUP_ARENA_MAX, wide_sums past PG_INT32_MAX, and 2 SUM(float8) parallelism in agg/par/run.c.
 */
#include "postgres.h"

#include "agg/par/run.c"
#include "agg/par/host.h"
#include "catalog/pg_type_d.h"
#include "core/cpu.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int			work_mem = 65536;
bool		sift_agg_exact_float = false;
SiftCpu		sift_cpu = {0};

bool
sift_agg_key_generic(const SiftAggSpec *spec, const SiftAggCol *c)
{
	return false;
}

static void
test_arenas_size_clamps_32gb(void)
{
	const ParShape sh = {.kind = &par_kind_group,.nk = 1,.nsum = 1,.gs = {.nk = 1,.nsum = 1}};
	ParSizes	sz = {0};
	size_t		state = 0;
	const int	saved_work_mem = work_mem;
	bool		ok;

	work_mem = 32 * 1024 * 1024;	/* 32 GiB in kB */
	ok = arenas_size(&sh, 10000000U, UINT64CONST(1000000000), 4, &sz, &state);
	work_mem = saved_work_mem;
	SIFT_CHECK(ok);
	SIFT_CHECKF(state <= UINT32_MAX - 8, "state=%zu exceeds UINT32_MAX - 8 (%zu)", state, (size_t) (UINT32_MAX - 8));
	SIFT_CHECKF(TYPEALIGN(SIFT_ARENA_ALIGN, state) <= UINT32_MAX - 8, "aligned state=%zu exceeds UINT32_MAX - 8", (size_t) TYPEALIGN(SIFT_ARENA_ALIGN, state));
}

static void
test_wide_sums_past_int32_max(void)
{
	const ParShape sh = {.kind = &par_kind_group,.nk = 1,.nsum = 2,.wide_sums = 1,.gs = {.nk = 1,.nsum = 2}};
	ParSizes	sz = {0};
	size_t		state = 0;
	const int	saved_work_mem = work_mem;
	bool		ok;

	work_mem = 65536;
	ok = arenas_size(&sh, 100, (uint64) PG_INT32_MAX + 1000, 4, &sz, &state);
	work_mem = saved_work_mem;
	SIFT_CHECK(ok);
}

static void
test_two_float8_sums_parallel(void)
{
	SiftAggCol	key = {.attno = 1,.typid = INT4OID,.src = SAGG_SRC_ATTR};
	SiftAggCall calls[2] = {
		{.kind = SAGG_SUM,.arg = {.attno = 2,.typid = FLOAT8OID,.src = SAGG_SRC_ATTR}},
		{.kind = SAGG_SUM,.arg = {.attno = 3,.typid = FLOAT8OID,.src = SAGG_SRC_ATTR}},
	};
	const SiftAggSpec spec = {.nkeys = 1,.key = &key,.naggs = 2,.agg = calls,.groups_est = 100};

	SIFT_CHECK(sift_agg_par_wanted(&spec));
}

int
main(void)
{
	pgshim_keep();
	test_arenas_size_clamps_32gb();
	test_wide_sums_past_int32_max();
	test_two_float8_sums_parallel();
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return sift_check_summary();
}
