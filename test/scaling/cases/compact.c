#include "postgres.h"
#include "col/f2/compact/compact.h"
#include "col/f2/part/idx.h"
#include "fast.h"

static void
run_compact_generation(uint32 n)
{
	SiftPartGenIndex index;
	SiftPartDesc *parts = calloc(n, sizeof(*parts));

	for (uint32 i = 0; i < n; i++)
		parts[i].part_gen = i + 1;
	OP_BEGIN();
	sift_part_gen_idx_init(&index, parts, n);
	for (uint32 i = n; i > 0; i--)
		REQUIRE(sift_part_gen_idx_find(&index, i) == &parts[i - 1]);
	OP_END();
	sift_part_gen_idx_free(&index);
	free(parts);
}

static void
plan(uint32 n, bool epochs, bool strays)
{
	SiftPartDesc *parts = calloc(n, sizeof(*parts));
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
	SiftCompactGroup *groups;
	int			count;

	if (epochs)
		cut = (SiftCompactCut) {.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_DAY,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	for (uint32 i = 0; i < n; i++)
	{
		SiftPartDesc *p = &parts[i];
		uint32		key = strays ? i / 2 : i;
		bool		host = !epochs && (!strays || i % 2 == 0);

		p->part_gen = i + 1;
		p->level = host ? 2 : 1;
		p->flags = host ? SIFT_PART_FLAG_BUILT : SIFT_PART_FLAG_HAS_TIME0;
		p->time_min[0] = p->time_max[0] = i / 8;
		p->nrows = 128;
		p->nbytes = !host ? 4096 : strays ? SIFT_COMPACT_FLOOR_BYTES : SIFT_HYBRID_PART_MAX_BYTES;
		p->key_lo[0] = p->key_hi[0] = 1 + (key >> 8);
		p->key_lo[1] = p->key_hi[1] = key;
	}
	OP_BEGIN();
	if (strays)
		groups = sift_compact_plan_rewrites_cut(parts, n, parts, n, UINT64_C(1) << 32, &cut, &count);
	else
		groups = sift_compact_plan_cut(parts, n, UINT64_C(1) << 32, &cut, &count);
	OP_END();
	REQUIRE(epochs || strays ? count > 0 : count == 0);
	for (int i = 0; i < count; i++)
		pfree(groups[i].gens);
	pfree(groups);
	free(parts);
}

static void run_compact_epochs(uint32 n) { plan(n, true, false); }
static void run_compact_strays(uint32 n) { plan(n, false, true); }
static void run_compact_disjoint_l2(uint32 n) { plan(n, false, false); }

FAST_CASE(compact_epochs, "group parts by day");
FAST_CASE(compact_strays, "pair small parts with covering ranges");
FAST_CASE(compact_disjoint_l2, "disjoint settled ranges");
FAST_CASE(compact_generation, "generation index");
