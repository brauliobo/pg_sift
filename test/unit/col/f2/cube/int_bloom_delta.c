/*
 * test/unit/col/f2/cube/int_bloom_delta.c - unit proofs for:
 *   1. Integer L1 member Blooms / exact lists (col/f2/cube/build.c): integer members emit
 *      L1 exact lists (<=32) and Blooms (>32), so 1 integer-member edit dirties only its
 *      owning key/nodes instead of ~100% of keys/nodes.
 *   2. Clean-granule DV decode (col/f2/cube/delta.c): rebuilding a DV node with 7 clean
 *      (ndead == 0) granules and 1 heavy-dirty granule uses stored slice/preagg cubes for
 *      clean granules instead of calling e->granule_rows on all 8 granules.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "core/memtrack.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

/* ---- Test 1: Integer L1 member Blooms & selective dirtying ---- */

#define BLOOM_NKEYS		20
#define BLOOM_NMEMBERS	900		/* 45 scattered members per key (> 32 -> Bloom) */
#define BLOOM_NGRAN		30
#define BLOOM_GROWS		60
#define DAY_USEC		INT64CONST(86400000000)

typedef struct BloomGran
{
	int64		member[BLOOM_GROWS];
	int64		time[BLOOM_GROWS];
	int64		meas[BLOOM_GROWS];
} BloomGran;

static BloomGran bloom_grans[BLOOM_NGRAN];

static void
bloom_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const BloomGran *g = &bloom_grans[gidx];

	h->nrows = BLOOM_GROWS;
	h->member = (SiftScopeZone) {.min = g->member[0], .max = g->member[0], .has_min_max = true};
	h->time = (SiftScopeZone) {.min = g->time[0], .max = g->time[0], .has_min_max = true};
	for (uint32 r = 1; r < BLOOM_GROWS; r++)
	{
		h->member.min = Min(h->member.min, g->member[r]);
		h->member.max = Max(h->member.max, g->member[r]);
		h->time.min = Min(h->time.min, g->time[r]);
		h->time.max = Max(h->time.max, g->time[r]);
	}
}

static void
bloom_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const BloomGran *g = &bloom_grans[gidx];

	memset(r, 0, sizeof(*r));
	r->n = BLOOM_GROWS;
	r->member = g->member;
	r->time = g->time;
	r->meas[0] = g->meas;
	*map = NULL;
}

static void
test_integer_l1_blooms(void)
{
	SiftScopeMemberKey *pairs = palloc(sizeof(*pairs) * BLOOM_NMEMBERS);
	SiftScopePairMap *pm;
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src = {.head = bloom_head, .rows = bloom_rows};
	SiftScopeBuild *b;
	StringInfoData obj;
	SiftScopeMeta m = {0};
	uint32		with_bloom = 0,
				with_exact = 0,
				total_nodes = 0;

	/* Scatter members across keys: member m -> key 1 + (m % BLOOM_NKEYS), so EVERY key has min ~ 1..20 and max ~ 881..900! */
	for (uint32 i = 0; i < BLOOM_NMEMBERS; i++)
		pairs[i] = (SiftScopeMemberKey) {.member = (int64) (i + 1), .key = (int64) (1 + (i % BLOOM_NKEYS))};
	pm = sift_spm_build(pairs, BLOOM_NMEMBERS, false);

	for (uint32 g = 0; g < BLOOM_NGRAN; g++)
		for (uint32 r = 0; r < BLOOM_GROWS; r++)
		{
			bloom_grans[g].member[r] = 1 + ((g * BLOOM_GROWS + r) % BLOOM_NMEMBERS);
			bloom_grans[g].time[r] = INT64CONST(789004800000000) + (int64) g * 5 * DAY_USEC;
			bloom_grans[g].meas[r] = (int64) (10 + (r % 50));
		}

	spec.flags = 0; /* Plain integer members, NOT SIFT_SMETA_CODED_MEM */
	spec.shape = (SiftScopeShape) {.nmeas = 1, .minmax = true};
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 1;
	spec.null_filter_leaf = -1;
	spec.nrows = (uint64) BLOOM_NGRAN * BLOOM_GROWS;
	spec.schema_hash = 7;
	spec.meta_epoch = 1;
	spec.pool_limit = 1 << 20;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));

	b = sift_scope_build_begin(&spec, pm);
	(void) sift_scope_build_add_part(b, 1, BLOOM_NGRAN);
	sift_scope_build_pass2(b, &src);
	initStringInfo(&obj);
	sift_scope_build_end(b, &obj, NULL);

	SIFT_CHECKF(sift_scope_meta_open_ex(&m, obj.data, obj.len, 0), "meta opens");
	total_nodes = m.hdr.nl1_nodes;
	for (uint32 n = 0; n < total_nodes; n++)
	{
		const SiftScopeL1Node *nd = &m.nodes[n];

		if (nd->flags & SIFT_L1_HAS_BLOOM)
			with_bloom++;
		else if (nd->bloom_len > 0)
			with_exact++;
	}
	SIFT_CHECKF(with_bloom + with_exact == total_nodes && total_nodes > 0,
				"integer L1 nodes must emit Blooms or exact lists (bloom=%u exact=%u total=%u)",
				with_bloom, with_exact, total_nodes);

	/* Edit 1 integer member (member 42 -> key 3): check how many keys sift_scope_dirty_fast marks dirty! */
	{
		int64		edited = 42;
		SiftScopeDirty *dirty = NULL;
		uint32		ndirty = sift_scope_dirty_fast(&m, pm, &edited, 1, &dirty);

		/* Without Blooms, all 20 keys have [member_lo, member_hi] containing 42 -> 20/20 keys dirtied! */
		SIFT_CHECKF(ndirty <= 3,
					"1 integer-member edit must dirty only owning key + rare bloom FPs, got %u/%u keys",
					ndirty, BLOOM_NKEYS);
		if (dirty != NULL)
			pfree(dirty);
	}

	sift_scope_meta_close(&m);
	pfree(obj.data);
	sift_spm_free(pm);
	pfree(pairs);
}

/* ---- Test 2: Clean-granule DV decode inside rebuilt L1 nodes ---- */

#define DV_NGRAN	8
#define DV_GROWS	64

typedef struct DvWorld
{
	int64		member[DV_NGRAN][DV_GROWS];
	int64		time[DV_NGRAN][DV_GROWS];
	int64		meas[DV_NGRAN][DV_GROWS];
	uint8		dead[DV_NGRAN][DV_GROWS];
	uint32		ndead[DV_NGRAN];
	SiftScopePairMap *pm;
	uint32		granule_rows_calls;
	uint32		granule_cube_calls;
} DvWorld;

static DvWorld dvw;

static void
dv_src_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	h->nrows = DV_GROWS;
	h->member = (SiftScopeZone) {.min = dvw.member[gidx][0], .max = dvw.member[gidx][0], .has_min_max = true};
	h->time = (SiftScopeZone) {.min = dvw.time[gidx][0], .max = dvw.time[gidx][0], .has_min_max = true};
	for (uint32 r = 1; r < DV_GROWS; r++)
	{
		h->member.min = Min(h->member.min, dvw.member[gidx][r]);
		h->member.max = Max(h->member.max, dvw.member[gidx][r]);
		h->time.min = Min(h->time.min, dvw.time[gidx][r]);
		h->time.max = Max(h->time.max, dvw.time[gidx][r]);
	}
}

static void
dv_src_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	memset(r, 0, sizeof(*r));
	r->n = DV_GROWS;
	r->member = dvw.member[gidx];
	r->time = dvw.time[gidx];
	r->meas[0] = dvw.meas[gidx];
	*map = NULL;
}

static void
dv_src_cube(void *arg, uint32 gidx, SiftScopeGranCube *gc)
{
	static SiftScopeCubeAcc all;
	static SiftScopeMonthTable months;
	static SiftScopeDayTable days;
	static bool init = false;
	SiftScopeRows r = {0};

	if (init)
	{
		sift_scube_free(&all);
		sift_smonth_free(&months);
		sift_sday_free(&days);
	}
	init = true;
	sift_scube_init(&all, (SiftScopeShape) {.nmeas = 1, .minmax = true});
	sift_smonth_init(&months);
	sift_sday_init(&days);
	r.n = DV_GROWS;
	r.member = dvw.member[gidx];
	r.time = dvw.time[gidx];
	r.meas[0] = dvw.meas[gidx];
	sift_scube_add_rows(&all, &r, NULL, DV_GROWS, NULL, NULL);
	sift_smonth_add_rows(&months, (SiftScopeShape) {.nmeas = 1, .minmax = true}, &r, NULL, DV_GROWS, NULL, NULL);
	sift_smonth_sort(&months);
	sift_sday_add_rows(&days, (SiftScopeShape) {.nmeas = 1, .minmax = true}, &r, NULL, DV_GROWS, NULL, NULL);
	sift_sday_sort(&days);
	gc->all = &all;
	gc->months = &months;
	gc->days = &days;
	gc->map = NULL;
}

static bool
dv_ent_part_dirty(void *arg, uint64 part_gen)
{
	return true;
}

static uint32
dv_ent_dead_count(void *arg, uint32 gidx, uint32 *nrows)
{
	*nrows = DV_GROWS;
	return dvw.ndead[gidx];
}

static void
dv_ent_dead_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	static int64 m[DV_GROWS], t[DV_GROWS], v[DV_GROWS];
	uint32		n = 0;

	for (uint32 i = 0; i < DV_GROWS; i++)
		if (dvw.dead[gidx][i])
		{
			m[n] = dvw.member[gidx][i];
			t[n] = dvw.time[gidx][i];
			v[n] = dvw.meas[gidx][i];
			n++;
		}
	memset(r, 0, sizeof(*r));
	r->n = n;
	r->member = m;
	r->time = t;
	r->meas[0] = v;
	*map = NULL;
}

static void
dv_ent_granule_rows(void *arg, uint32 gidx, SiftScopeRows *r, const uint8 **dead, const SiftScopeDictMap **map)
{
	dvw.granule_rows_calls++;
	memset(r, 0, sizeof(*r));
	r->n = DV_GROWS;
	r->member = dvw.member[gidx];
	r->time = dvw.time[gidx];
	r->meas[0] = dvw.meas[gidx];
	*dead = dvw.dead[gidx];
	*map = NULL;
}

static bool
dv_ent_granule_cube(void *arg, uint32 gidx, int32 month, SiftScopeCubeAcc *out, const SiftScopeDictMap **map)
{
	dvw.granule_cube_calls++;
	*map = NULL;
	sift_scube_init(out, (SiftScopeShape) {.nmeas = 1, .minmax = true});
	for (uint32 i = 0; i < DV_GROWS; i++)
		if (month == SIFT_SCOPE_NO_MONTH || sift_scope_month_of(dvw.time[gidx][i]) == month)
		{
			SiftScopeRows r = {.n = 1, .member = &dvw.member[gidx][i], .time = &dvw.time[gidx][i], .meas = {&dvw.meas[gidx][i]}};

			sift_scube_add_row(out, &r, 0, NULL, NULL);
		}
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
}

static bool
dv_ent_owns(void *arg, int64 member, int64 key)
{
	return sift_spm_owns_key(dvw.pm, member, key);
}

static uint32
dv_src_tail_ring(void *arg, uint32 gidx, uint32 ring, uint32 k, SiftScopeTail *out)
{
	return 0;
}

static void
test_clean_granule_dv_decode(bool sliced_mode)
{
	SiftScopeMemberKey pairs[2] = {{1, 1}, {2, 2}};
	SiftScopeBuildSpec spec = {0};
	SiftScopeGranSource src = {.head = dv_src_head, .rows = dv_src_rows, .cube = dv_src_cube, .tail_ring = dv_src_tail_ring};
	SiftScopeEntity ent = {
		.part_dirty = dv_ent_part_dirty,
		.dead_count = dv_ent_dead_count,
		.dead_rows = dv_ent_dead_rows,
		.granule_rows = dv_ent_granule_rows,
		.granule_cube = dv_ent_granule_cube,
		.owns = dv_ent_owns
	};
	SiftScopeBuild *b;
	StringInfoData obj;
	SiftScopeMeta m = {0};
	SiftScopeL2Root scratch;
	const SiftScopeL2Root *r;
	int32		target_month = sift_scope_month_of(INT64CONST(789004800000000)); /* 2025-01 */
	SiftScopeQueryNeeds q = {.month = target_month, .minmax = true};
	SiftScopeCubeAcc got, expect;
	SiftScopeDeltaStats st;

	memset(&dvw, 0, sizeof(dvw));
	dvw.pm = sift_spm_build(pairs, 2, false);
	/*
	 * 8 granules all in one L1 node for key 1:
	 *   granules 0..5: all in target_month (clean, ndead == 0)
	 *   granule 6:     all in target_month + 1 (clean, ndead == 0; outside target_month)
	 *   granule 7:     in target_month, with heavy dead rows including the minimum -> forces L1 node rebuild!
	 */
	for (uint32 g = 0; g < DV_NGRAN; g++)
	{
		int64		base_ts = g == 6 ? sift_scope_month_start(target_month + 1) : sift_scope_month_start(target_month);

		for (uint32 i = 0; i < DV_GROWS; i++)
		{
			/* sliced_mode: mix member 1 (50% of rows >= min_slice_rows) and member 2 -> creates L0 slice! */
			dvw.member[g][i] = (sliced_mode && (i & 1)) ? 2 : 1;
			dvw.time[g][i] = base_ts + (int64) i * INT64CONST(60000000);
			dvw.meas[g][i] = (g == 7 && i < 16) ? 1 : (int64) (100 + g * 100 + i);
		}
	}
	/* Mark 20 rows dead in granule 7 (> SIFT_SCOPE_DELTA_GRAN_PCT and kills the min value 1) */
	for (uint32 i = 0; i < 20; i++)
		dvw.dead[7][i] = 1;
	dvw.ndead[7] = 20;

	spec.flags = 0;
	spec.shape = (SiftScopeShape) {.nmeas = 1, .minmax = true};
	spec.member_leaf = 0;
	spec.time_leaf = 1;
	spec.ntopk_rings = 0;
	spec.null_filter_leaf = -1;
	spec.nrows = (uint64) DV_NGRAN * DV_GROWS;
	spec.schema_hash = 7;
	spec.meta_epoch = 1;
	spec.pool_limit = 1 << 20;
	memset(spec.extra_leaf, 0xFF, sizeof(spec.extra_leaf));

	b = sift_scope_build_begin(&spec, dvw.pm);
	(void) sift_scope_build_add_part(b, 1, DV_NGRAN);
	sift_scope_build_pass2(b, &src);
	initStringInfo(&obj);
	sift_scope_build_end(b, &obj, NULL);

	SIFT_CHECKF(sift_scope_meta_open_ex(&m, obj.data, obj.len, 0), "dv meta opens");
	r = sift_scope_l2_find(&m, 1, &scratch);
	SIFT_CHECKF(r != NULL && r->l1_count == 1, "single L1 node");

	/* Brute-force expected cube for key 1 in target_month */
	sift_scube_init(&expect, spec.shape);
	for (uint32 g = 0; g < DV_NGRAN; g++)
		for (uint32 i = 0; i < DV_GROWS; i++)
			if (!dvw.dead[g][i] && dvw.member[g][i] == 1 && sift_scope_month_of(dvw.time[g][i]) == target_month)
			{
				SiftScopeRows row = {.n = 1, .member = &dvw.member[g][i], .time = &dvw.time[g][i], .meas = {&dvw.meas[g][i]}};

				sift_scube_add_row(&expect, &row, 0, NULL, NULL);
			}

	SIFT_CHECKF(sift_scope_object_cube_live(&m, r, &q, &ent, &got, &st), "object_cube_live returned rows");
	SIFT_CHECKF(sift_scube_equal(&got, &expect), "%s: exact cube equality", sliced_mode ? "sliced" : "pure");
	SIFT_CHECKF(st.granule_scans == 1,
				"%s: clean granules in rebuilt DV node must NOT decode rows (granule_scans=%u want 1)",
				sliced_mode ? "sliced" : "pure", st.granule_scans);

	sift_scube_free(&got);
	sift_scube_free(&expect);
	sift_scope_meta_close(&m);
	pfree(obj.data);
	sift_spm_free(dvw.pm);
}

int
main(void)
{
	test_integer_l1_blooms();
	test_clean_granule_dv_decode(true);
	test_clean_granule_dv_decode(false);
	return sift_check_summary();
}
