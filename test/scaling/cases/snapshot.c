#include "postgres.h"
#include "fast.h"
#include "host_pg/f2_cache_pg.c"
#include "host_pg/f2_cache_pg_views.c"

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
	SiftPlanSnapshot s = {.npartitions = n};
	SiftManifestRead mr = {.n = n};
	SiftPlanPartList *out = calloc(n, sizeof(*out));
	bool	   *reused = calloc(n, sizeof(*reused));

	s.partitions = calloc(n, sizeof(*s.partitions));
	s.partlists = calloc(n, sizeof(*s.partlists));
	mr.entries = calloc(n, sizeof(*mr.entries));
	for (uint32 i = 0; i < n; i++)
		s.partitions[i].part_id = s.partlists[i].part_id = mr.entries[n - i - 1].part_id = i + 1;
	OP_BEGIN();
	s.part_id_ht = part_id_table(s.partitions, n, &s.part_id_mask);
	reuse_lists(&s, &mr, out, reused, false);
	OP_END();
	for (uint32 i = 0; i < n; i++)
		REQUIRE(reused[i] && out[i].part_id == n - i);
	pfree(s.part_id_ht);
	free(mr.entries);
	free(s.partlists);
	free(s.partitions);
	free(reused);
	free(out);
}

FAST_CASE(plan_scope_maps, "scope ordinal lookup");
FAST_CASE(plan_partition_reuse, "reuse partition lists in reverse order");
