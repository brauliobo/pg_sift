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
double		hash_mem_multiplier = 1.0;

size_t
get_hash_memory_limit(void)
{
	return (size_t) ((double) work_mem * hash_mem_multiplier * 1024.0);
}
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

/* the arenas of the threads take work_mem * hash_mem_multiplier, as PostgreSQL's hash aggregate does: 1 MB holds no 2 threads, 8 times 1 MB does */
static void
test_arenas_follow_hash_mem_multiplier(void)
{
	const ParShape sh = {.kind = &par_kind_group,.nk = 1,.nsum = 1,.gs = {.nk = 1,.nsum = 1}};
	ParSizes	sz = {0};
	size_t		state = 0;
	const int	saved_work_mem = work_mem;
	bool		alone,
				multiplied;

	work_mem = 1024;
	alone = arenas_size(&sh, 100, 100000, 2, &sz, &state);
	hash_mem_multiplier = 8.0;
	multiplied = arenas_size(&sh, 100, 100000, 2, &sz, &state);
	hash_mem_multiplier = 1.0;
	work_mem = saved_work_mem;
	SIFT_CHECKF(!alone, "the arenas of 2 threads must not fit 1 MB");
	SIFT_CHECKF(multiplied, "the arenas of 2 threads must fit 1 MB * hash_mem_multiplier 8");
}

static void
test_wide_sums_past_int32_max(void)
{
	const ParShape sh = {.kind = &par_kind_group,.nk = 1,.nsum = 2,.gs = {.nk = 1,.nsum = 2,.wide_sums = 1}};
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

static void
test_rows_sizes_scales_with_work_mem(void)
{
	const ParShape sh = {.kind = &par_kind_rows,.rs = {.nkeys = 2,.k = 20}};
	ParSizes	sz = {0};
	size_t		state = 0;
	const int	saved_work_mem = work_mem;
	bool		ok;

	work_mem = 16384;			/* 16 MiB: 3 MiB/thread for 4 threads */
	ok = arenas_size(&sh, 0, 100000, 4, &sz, &state);
	work_mem = saved_work_mem;
	SIFT_CHECKF(ok, "rows_sizes must fit 4 threads at 16MB work_mem (scratch=%zu work=%zu state_min=%zu)", sz.scratch, sz.work, sz.state_min);
}

static void
test_wanted_clamps_threads_under_tight_work_mem(void)
{
	SiftAggCol	key = {.attno = 1,.typid = INT4OID,.src = SAGG_SRC_ATTR};
	SiftAggCall call = {.kind = SAGG_COUNT_STAR};
	const SiftAggSpec spec = {.nkeys = 1,.key = &key,.naggs = 1,.agg = &call,.groups_est = 100};
	const int	saved_work_mem = work_mem;
	const int	saved_workers = max_parallel_workers_per_gather;
	bool		wanted;

	/* 16 MiB fits 4 threads (4 MiB/thread), not 8 threads: must clamp instead of dropping to 1 thread */
	work_mem = 16384;
	max_parallel_workers_per_gather = 7;
	wanted = sift_agg_par_wanted(&spec);
	work_mem = saved_work_mem;
	max_parallel_workers_per_gather = saved_workers;
	SIFT_CHECKF(wanted, "sift_agg_par_wanted must clamp nthreads to fit 16MB work_mem");
}

int
main(void)
{
	pgshim_keep();
	test_arenas_size_clamps_32gb();
	test_arenas_follow_hash_mem_multiplier();
	test_wide_sums_past_int32_max();
	test_two_float8_sums_parallel();
	test_rows_sizes_scales_with_work_mem();
	test_wanted_clamps_threads_under_tight_work_mem();
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void group_append_key_str(void) { pgshim_unreached("group_append_key_str"); }
void group_dist_live_bytes(void) { pgshim_unreached("group_dist_live_bytes"); }
void group_dist_note_peak(void) { pgshim_unreached("group_dist_note_peak"); }
void group_keys_take(void) { pgshim_unreached("group_keys_take"); }
void group_merge_acc(void) { pgshim_unreached("group_merge_acc"); }
void group_spill_if_over(void) { pgshim_unreached("group_spill_if_over"); }
void group_table_only(void) { pgshim_unreached("group_table_only"); }
bool sift_agg_genkeys_equal(SiftAggGenKeys *g, int k, const char **a, const char **b) { pgshim_unreached("sift_agg_genkeys_equal"); }
bool sift_agg_genkeys_is(const SiftAggGenKeys *g, int k) { pgshim_unreached("sift_agg_genkeys_is"); }
void sift_agg_topk_run_put(void) { pgshim_unreached("sift_agg_topk_run_put"); }
void sift_agg_topk_run_wants(void) { pgshim_unreached("sift_agg_topk_run_wants"); }
void sift_bsort_put_slot(void) { pgshim_unreached("sift_bsort_put_slot"); }
void sift_distinct_add_dkey(void) { pgshim_unreached("sift_distinct_add_dkey"); }
void sift_distinct_add_u64(void) { pgshim_unreached("sift_distinct_add_u64"); }
void sift_distinct_bytes(void) { pgshim_unreached("sift_distinct_bytes"); }
void sift_distinct_create(void) { pgshim_unreached("sift_distinct_create"); }
void sift_distinct_create_grouped(void) { pgshim_unreached("sift_distinct_create_grouped"); }
void sift_distinct_group_keys(void) { pgshim_unreached("sift_distinct_group_keys"); }
void sift_distinct_visit_values(void) { pgshim_unreached("sift_distinct_visit_values"); }
void sift_dkey_bytes(void) { pgshim_unreached("sift_dkey_bytes"); }
void sift_dkey_i64(void) { pgshim_unreached("sift_dkey_i64"); }
void sift_dkey_reset(void) { pgshim_unreached("sift_dkey_reset"); }
void sift_f2_decode_view_a(void) { pgshim_unreached("sift_f2_decode_view_a"); }
void sift_granule_filter_compressed_live_a(void) { pgshim_unreached("sift_granule_filter_compressed_live_a"); }
void sift_granule_open_part(void) { pgshim_unreached("sift_granule_open_part"); }
void sift_granule_tids(void) { pgshim_unreached("sift_granule_tids"); }
void sift_ht_reserve(void) { pgshim_unreached("sift_ht_reserve"); }
void sift_ht_upsert_batch(void) { pgshim_unreached("sift_ht_upsert_batch"); }
void sift_ht_upsert_wide(void) { pgshim_unreached("sift_ht_upsert_wide"); }
void sift_like_needle_borrow(SiftLikeNeedle *nd, const uint8 *folded, uint32 len, bool fold) { pgshim_unreached("sift_like_needle_borrow"); }
SiftLikeShape sift_like_parse(const uint8 *pat, uint32 len, uint8 *lit, uint32 *litlen) { pgshim_unreached("sift_like_parse"); }
bool sift_like_shape_holds(SiftLikeShape shape, const SiftLikeNeedle *lit, const uint8 *s, uint32 len) { pgshim_unreached("sift_like_shape_holds"); }
void sift_pack_key(void) { pgshim_unreached("sift_pack_key"); }
void sift_part_read_granule_into(void) { pgshim_unreached("sift_part_read_granule_into"); }
void sift_tarena_resize(void) { pgshim_unreached("sift_tarena_resize"); }
void sift_text_bytes_equal(void) { pgshim_unreached("sift_text_bytes_equal"); }
void sift_tlht_upsert_batch(void) { pgshim_unreached("sift_tlht_upsert_batch"); }
