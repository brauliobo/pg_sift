/*
 * test/unit/col/f2/preagg/v2_dist_lazy.c - col/f2/preagg/v2.c: the sets of distinct values of the cells take their storage as values come (an empty
 * set none, a small one a list sized to it), the section stays byte for byte identical to PAG2 wire v5 (SIFT_PREAGG_MAX_DIMS=16), and
 * a granule a cube's budget cannot take is left out before its cells are built, while a later one the grown budget takes is kept.
 */
#include "postgres.h"

#include "col/f2/preagg/distinct.c"
#include "col/f2/preagg/v2.c"
#include "col/f2/preagg/v2_read.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NROWS	300
#define NCOLS	6

static int64 dim[NROWS],
			meas[NROWS],
			few[NROWS],
			many[NROWS];
static uint32 code[NROWS];
static bool all_null[NROWS];

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

static uint64
fnv(const void *p, uint64 n)
{
	const uint8 *b = p;
	uint64		h = UINT64CONST(0xcbf29ce484222325);

	for (uint64 i = 0; i < n; i++)
		h = (h ^ b[i]) * UINT64CONST(0x100000001b3);
	return h;
}

/* A cube of dim with the measure meas, binned at (10, 50), and two distinct columns; a second one of dim with the distinct dictionary codes and an all-NULL column */
static SiftPreaggPlan
make_plan(uint32 exempt)
{
	SiftPreaggPlan plan = {.ncubes = 2,.ncols = NCOLS,.exempt = exempt};

	for (int k = 0; k < 2; k++)
	{
		plan.cube[k] = (SiftPreaggCubeDesc) {.ndims = 1,.nmeasures = 1,.ndistinct = 2,.max_groups_per_gran = 64};
		plan.cube[k].dim_leaf[0] = 0;
		plan.cube[k].dim_kind[0] = SIFT_PDIM_INT64;
		plan.cube[k].meas_leaf[0] = 1;
		plan.cube[k].meas_kind[0] = SIFT_PMEAS_INT64;
	}
	plan.cube[0].dist_leaf[0] = 2;
	plan.cube[0].dist_leaf[1] = 3;
	plan.cube[0].bin_meas = 1;
	plan.cube[0].bin_cut[0] = 10;
	plan.cube[0].bin_cut[1] = 50;
	plan.cube[1].dist_leaf[0] = 4;
	plan.cube[1].dist_leaf[1] = 5;
	return plan;
}

static void
make_cols(SiftColIn *cols)
{
	memset(cols, 0, NCOLS * sizeof(SiftColIn));
	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = dim};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = meas};
	cols[2] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = few};
	cols[3] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = many};
	cols[4] = (SiftColIn) {.kind = SIFT_CELL_STR,.dcode = code};
	cols[5] = (SiftColIn) {.kind = SIFT_CELL_INT,.i = meas,.isnull = all_null};
}

/* Granule g: 0 small sets and overflowing lists, 1 lists growing past every doubling, 2 sets of exactly SIFT_PAG_DIST_LIST_MAX values, 3 one group */
static void
fill(int g)
{
	for (int r = 0; r < NROWS; r++)
	{
		dim[r] = g == 0 ? r % 3 : g == 1 ? r % 7 : g == 2 ? r % 2 : 5;
		meas[r] = (r * 37) % 100 - 20;
		few[r] = r % 5;
		many[r] = g == 0 ? r : g == 1 ? r % 50 : g == 2 ? (r / 2) % 64 : 9;
		code[r] = g == 0 ? (uint32) (r % 40) : g == 1 ? (uint32) (r % 3) * 1000 : (uint32) r;
		all_null[r] = true;
	}
}

/* The section of four granules of gbytes each; slack: the budget the part starts with (UINT64_MAX: the cubes are declared, no budget) */
static uint64
section_hash(uint64 slack, uint64 gbytes)
{
	static const uint32 dict_n[4] = {40, 4000, 40000, 300};
	SiftPreaggPlan plan = make_plan(slack == UINT64_MAX ? 3 : 0);
	SiftPreaggBudget budget = {.slack = slack == UINT64_MAX ? 0 : slack};
	SiftColIn	cols[NCOLS];
	SiftPreaggBuild *b = sift_preagg_v2_begin(&plan, 4, &budget);
	uint64		len = 0;
	void	   *sec;
	uint64		h;

	make_cols(cols);
	for (int g = 0; g < 4; g++)
	{
		SiftDictEnc dict = {.n = dict_n[g]};
		const SiftDictEnc *dicts[NCOLS] = {[4] = &dict};

		fill(g);
		(void) sift_preagg_v2_add_granule(b, (uint32) g, cols, NROWS, dicts, gbytes);
	}
	sec = sift_preagg_v2_finish(b, &len);
	h = fnv(sec, len);
	pfree(sec);
	pgshim_reset();
	return h;
}

static void
test_wire_parity(void)
{
	const uint64 exempt_hash = section_hash(UINT64_MAX, 0);
	const uint64 budget_hash = section_hash(SIFT_PAG_BUDGET_SLACK, 1 << 20);
	const uint64 tight_hash = section_hash(0, 40000);

	SIFT_CHECKF(exempt_hash == UINT64CONST(0xdb03fe0fa1e7e1f0), "the section of the declared cubes is the one of compact PAG2 wire v5 (%016" PRIx64 ")", exempt_hash);
	SIFT_CHECKF(budget_hash == UINT64CONST(0xdb03fe0fa1e7e1f0), "the section of the budgeted cubes is the one of compact PAG2 wire v5 (%016" PRIx64 ")", budget_hash);
	SIFT_CHECKF(tight_hash == UINT64CONST(0xf6d877f25e8b7103), "the section of cubes over their budget is the one of compact PAG2 wire v5 (%016" PRIx64 ")", tight_hash);
	{
		const uint32 legacy_flags = SIFT_PAG_HAS_DIM_NULLS;
		const uint32 flagged_flags = SIFT_PAG_HAS_DIM_NULLS | SIFT_PAG_HAS_DIM_NULLS_ZERO;
		const uint32 any_flags = flagged_flags | SIFT_PAG_HAS_DIM_NULLS_ANY;
		const SiftPreaggGranNulls leg_n2 = {.n = 2,.pat = {0x0006, 0x0002, 0}};
		const SiftPreaggGranNulls leg_n3 = {.n = 3,.pat = {0x000E, 0x000A, 0x0006}};
		const SiftPreaggGranNulls leg_ovf = {.n = PG_UINT16_MAX,.pat = {0x0002, 0, 0}};
		const SiftPreaggGranNulls flg_set = {.n = 1,.pat = {0x0002, 0x0002, 0}};
		const SiftPreaggGranNulls flg_zero = {.n = SIFT_PAG_NULLS_HAS_ZERO | 1,.pat = {0x0002, 0x0002, 0}};
		const SiftPreaggGranNulls flg_empty = {.n = 0,.pat = {0, 0, 0}};

		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&leg_n2, legacy_flags, 1));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&leg_n2, legacy_flags, 2));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&leg_n3, legacy_flags, 1));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&leg_n3, legacy_flags, 2));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&leg_ovf, legacy_flags, 1));
		SIFT_CHECK(sift_preagg_gran_nulls_all_have(&flg_set, flagged_flags, 1));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&flg_set, flagged_flags, 2));
		SIFT_CHECK(!sift_preagg_gran_nulls_all_have(&flg_zero, flagged_flags, 1));
		SIFT_CHECK(!sift_preagg_gran_nulls_none_have_mask(&flg_set, flagged_flags, 0x0001));
		SIFT_CHECK(!sift_preagg_gran_nulls_none_have_mask(&flg_empty, any_flags, 0x0001));
		SIFT_CHECK(sift_preagg_gran_nulls_none_have_mask(&flg_set, any_flags, 0x0001));
		SIFT_CHECK(!sift_preagg_gran_nulls_none_have_mask(&flg_set, any_flags, 0x0002));
	}
}

static void
test_lazy_sets(void)
{
	SiftPreaggDistinct		a = {0};
	const SiftDictEnc dict = {.n = 100};

	SIFT_CHECKF(sizeof(SiftPreaggDistinct) <= 24, "a set without values is a header (%zu bytes)", sizeof(SiftPreaggDistinct));
	SIFT_CHECK(a.vals == NULL && a.bm == NULL);
	sift_preagg_distinct_add(&a, 7, NULL, 1);
	sift_preagg_distinct_add(&a, 7, NULL, 1);
	SIFT_CHECK(a.n == 1 && a.cap == 4 && dist_mult(&a)[0] == 2);
	for (int64 v = 0; v < SIFT_PAG_DIST_LIST_MAX; v++)
		sift_preagg_distinct_add(&a, v, NULL, 1);
	SIFT_CHECKF(a.n == SIFT_PAG_DIST_LIST_MAX && a.cap == SIFT_PAG_DIST_LIST_MAX && !a.over, "64 values fill the list (n=%u cap=%u)", a.n, a.cap);
	SIFT_CHECK(dist_mult(&a)[0] == 3 && dist_mult(&a)[1] == 1);
	sift_preagg_distinct_add(&a, 1000, NULL, 1);
	SIFT_CHECK(a.over && a.n == SIFT_PAG_DIST_LIST_MAX);
	a = (SiftPreaggDistinct) {0};
	sift_preagg_distinct_add(&a, 3, &dict, 1);
	SIFT_CHECK(a.vals == NULL && a.bm != NULL && (a.bm[0] & (1 << 3)));
	pgshim_reset();
}

/* A granule of 7 groups, 12 sets each in binned cube 0 (most of them empty): the eager sets of 592 bytes made it allocate 95842 bytes, the lazy ones half of that */
static void
test_lazy_memory(void)
{
	SiftPreaggPlan plan = make_plan(3);
	SiftColIn	cols[NCOLS];
	SiftDictEnc dict = {.n = 4000};
	const SiftDictEnc *dicts[NCOLS] = {[4] = &dict};
	SiftPreaggBuild *b = sift_preagg_v2_begin(&plan, 1, NULL);
	size_t		before;
	size_t		used;

	make_cols(cols);
	fill(1);
	before = pgshim_live_bytes();
	SIFT_CHECK(sift_preagg_v2_add_granule(b, 0, cols, NROWS, dicts, 1 << 20));
	used = pgshim_live_bytes() - before;
	SIFT_CHECKF(used < 60000, "a granule of 7 groups allocates %zu bytes", used);
	pgshim_reset();
}

/* With no budget left the granule is left out before cube_granule reads a column (they are NULL here); a granule whose bytes grow the budget is kept */
static void
test_budget_short_circuit(void)
{
	SiftPreaggPlan plan = make_plan(0);
	SiftPreaggBudget budget = {0};
	SiftColIn	unread[NCOLS] = {{0}};
	SiftColIn	cols[NCOLS];
	SiftDictEnc dict = {.n = 40};
	const SiftDictEnc *dicts[NCOLS] = {[4] = &dict};
	SiftPreaggBuild *b = sift_preagg_v2_begin(&plan, 2, &budget);
	uint64		len = 0;
	void	   *sec;

	SIFT_CHECKF(!sift_preagg_v2_add_granule(b, 0, unread, NROWS, dicts, 0), "an exhausted budget leaves the granule out unread");
	SIFT_CHECK(budget.used[0] == 0);
	make_cols(cols);
	fill(0);
	SIFT_CHECKF(sift_preagg_v2_add_granule(b, 1, cols, NROWS, dicts, 1 << 24), "a granule that grows the budget is kept");
	SIFT_CHECK(budget.used[0] > 0);
	sec = sift_preagg_v2_finish(b, &len);
	SIFT_CHECK(len > 0);
	pfree(sec);
	pgshim_reset();
}

static void
test_fold_memory(void)
{
	const SiftDictEnc dict = {.n = SIFT_PAG_DIST_BM_BITS};
	const SiftDictEnc *dicts[] = {NULL, &dict};
	const int64 value = 1;
	const uint32 code = 1;
	const SiftColIn cols[] = {{.kind = SIFT_CELL_INT,.i = &value}, {.kind = SIFT_CELL_STR,.dcode = &code}};

	for (int sketch = 0; sketch <= 1; sketch++)
	{
		const SiftPreaggCubeDesc cube = {.nsketches = sketch,.ndistinct = 1 - sketch,.dist_leaf = {1}};
		const SiftPreaggSketchSpec spec = {.kind = SIFT_PSK_KLL,.k = SIFT_KLL_K_MIN};
		SiftPreaggDistinct distinct = {0};
		SiftPreaggSketch state = {0};
		Grp group = {.d = &distinct,.sketch = &state};
		GranCtx ctx = {.cd = &cube,.sketches = &spec,.cols = cols,.dicts = dicts,.engine.cx = CurrentMemoryContext};
		void	   *padding = palloc(SIFT_PAG_AGG_CAP - pgshim_live_bytes() - 64);

		SIFT_CHECKF(!fold_row(&ctx, 0, 0, &group, NULL),
					"row fold stops when %s state crosses the cap", sketch ? "KLL" : "distinct");
		pfree(padding);
		distinct = (SiftPreaggDistinct) {0};
		state = (SiftPreaggSketch) {0};
		SIFT_CHECK(fold_row(&ctx, 0, 0, &group, NULL));
		pgshim_reset();
	}
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	pgshim_keep();
	test_wire_parity();
	test_lazy_sets();
	test_lazy_memory();
	test_budget_short_circuit();
	test_fold_memory();
	printf("preagg v2 lazy distinct sets: same section, small sets, budget left out unread\n");
	return sift_check_summary();
}
