#include "postgres.h"
#include "fast.h"
#include "col/f2/cache.c"
#include "col/f2/cache_views.c"
#include "col/f2/uniq/parts.c"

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

static FilterEntry *warm_entry;

void *
hash_search(HTAB *table, const void *key, HASHACTION action, bool *found)
{
	REQUIRE(table == filters.htab && action == HASH_FIND && !found);
	return warm_entry;
}

void
sift_xact_touch(void)
{
}

static void
warm_probe(uint32 n, bool hit)
{
	SiftPartitionEntry entry = {.part_id = 1};
	SiftPlanPartList list = {.nparts = n,.parts = calloc(n, sizeof(SiftPartDesc))};
	SiftPlanSnapshot plan = {.npartitions = 1,.partitions = &entry,.partlists = &list};
	Filter		filter = {.ublocks = UNION_BLOCKS_MIN,.ubits = calloc(UNION_BLOCKS_MIN * UNION_BLOCK_WORDS, sizeof(uint64))};

	SiftPlanPartList rest = {0};
	uint64		bloom[SIFT_UNIQ_BLOOM_BLOCK_WORDS] = {
		UINT64_MAX, UINT64_MAX, UINT64_MAX, UINT64_MAX,
		UINT64_MAX, UINT64_MAX, UINT64_MAX, UINT64_MAX
	};
	Covered		covered = {.bloom = bloom,.nblocks = 1};
	FilterEntry cached = {.filter = &filter};
	RelationData index = {0};
	SiftF2KeyRange range = {0};

	warm_entry = &cached;
	filters.htab = (HTAB *) warm_entry;
	dlist_push_head(&filters.lru, &cached.node.lru);
	filter.rest_partlists = &rest;
	filter.ncovered = 1;
	filter.covered = &covered;
	filter.parts_fp_valid = true;
	filter.all_covered = true;
	for (uint32 i = 0; i < n; i++)
		list.parts[i].part_gen = i + 1;
	sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] = 0;
	fingerprint(&plan);
	filter.parts_fp = plan.parts_fp;
	REQUIRE(sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] == n);
	union_put(&filter, 42);
	sift_steps[SIFT_STEP_UNIQUE_WARM_FP_PART] = 0;
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
	{
		uint64		key = (uint64) (hit ? 42 : 43) << 32;
		const SiftPlanSnapshot *out = sift_uniq_parts_prune(&index, NULL, &plan, &range, key, NULL, NULL, false, CurrentMemoryContext);

		REQUIRE(out != &plan && out->partlists->nparts == hit);
		if (hit)
		{
			REQUIRE(out->partlists->parts->part_gen == 1);
			pfree(out->partlists->parts);
			pfree(out->partlists);
		}
		pfree((void *) out);
		SIFT_ASSERT_STEPS_LE(UNIQUE_WARM_FP_PART, 0);
	}
	OP_END();
	SiftPartTailView tail = {0};
	const SiftPlanSnapshot *slice;

	plan.tails = &tail;
	range.has_lo = true;
	range.lo[0] = 1;
	filter.all_covered = false;
	filter.ncovered = 0;
	filter.visibility_fp = plan.visibility_fp;
	filter.rest_partlists = &list;
	slice = sift_uniq_parts_prune(&index, NULL, &plan, &range, (uint64) 43 << 32, NULL, NULL, false, CurrentMemoryContext);
	REQUIRE(slice->npartitions == 1 && slice->partlists->nparts == 0);
	SIFT_ASSERT_STEPS_LE(UNIQUE_WARM_FP_PART, 0);
	pfree(slice->partlists);
	pfree((void *) slice);
	dlist_delete(&cached.node.lru);
	filters.htab = NULL;
	warm_entry = NULL;
	free(filter.ubits);
	free(list.parts);
}

static void run_unique_warm_hit(uint32 n) { warm_probe(n, true); }
static void run_unique_warm_miss(uint32 n) { warm_probe(n, false); }

FAST_CASE(unique_warm_hit, "warm filter hit");
FAST_CASE(unique_warm_miss, "warm filter miss");
