#include "postgres.h"
#include "fast.h"
#include "col/f2/meta.h"
#include "col/f2/ffi.h"

extern void sift_test_partition_reuse(const uint64 *old_ids, const uint64 *new_ids, const uint64 *gens, size_t n,
                                      uint32 *table, int32 *matched, bool *reused);
extern uint32 sift_f2rs_part_id_table_len(int32 n);

static void
run_plan_scope_maps(uint32 n)
{
	SiftPlanSnapshot s = {.nscopes = n,.nscope_maps = n};
	SiftScopeMapMeasures maps;
	uint32		hash;

	s.scopes = calloc(n, sizeof(*s.scopes));
	s.scope_maps = calloc(n, sizeof(*s.scope_maps));
	for (uint32 i = 0; i < n; i++)
	{
		s.scopes[i].scope_ord = i;
		s.scope_maps[i].scope_ord = i;
		s.scope_maps[i].loaded = true;
		s.scope_maps[i].schema_hash = i;
	}
	OP_BEGIN();
	for (uint32 i = n; i > 0; i--)
	{
		sift_steps[SIFT_STEP_SCOPE_MAP_COMPARE] = 0;
		REQUIRE(sift_plan_scope_map_get(&s, i - 1, 0, &hash, &maps, NULL, NULL, NULL) && hash == i - 1);
		SIFT_ASSERT_STEPS_LE(SCOPE_MAP_COMPARE, pg_ceil_log2_32(n + 1) + 1);
		REQUIRE(sift_steps[SIFT_STEP_SCOPE_MAP_COMPARE]);
	}
	OP_END();
	free(s.scope_maps);
	free(s.scopes);
}

static void
run_plan_partition_reuse(uint32 n)
{
	uint32		len = sift_f2rs_part_id_table_len((int32) n);
	uint32	   *ht = calloc(len, sizeof(*ht));
	uint64	   *old_ids = malloc(n * sizeof(*old_ids));
	uint64	   *new_ids = malloc(n * sizeof(*new_ids));
	uint64	   *gens = calloc(n, sizeof(*gens));
	int32	   *match = malloc(n * sizeof(*match));
	bool	   *reused = calloc(n, sizeof(*reused));

	for (uint32 i = 0; i < n; i++)
		old_ids[i] = new_ids[n - i - 1] = i + 1;
	OP_BEGIN();
	sift_test_partition_reuse(old_ids, new_ids, gens, n, ht, match, reused);
	OP_END();
	for (uint32 i = 0; i < n; i++)
		REQUIRE(reused[i] && match[i] == (int32) (n - i - 1));
	free(reused);
	free(match);
	free(gens);
	free(new_ids);
	free(old_ids);
	free(ht);
}

FAST_CASE(plan_scope_maps, "scope ordinal lookup");
FAST_CASE(plan_partition_reuse, "reuse partition lists in reverse order");
