/*
 * test/unit/col/f2/preagg_hybrid_safety.c - damaged pre-aggregates and dictionaries, and allocations that fail mid-growth:
 *   - hybrid compaction: a list of codes whose length is not a multiple of 4, a granule directory past its cells, a code past the dictionary, a dictionary out
 *     of order and one that names a column the part does not have are errors, not overflows;
 *   - the correction of the cells of a granule (col/f2/preagg/delta.c): a string dimension without a dictionary or a code past it declines, negative sums
 *     subtract and repatch exactly (UBSan: no shift of a negative high word);
 *   - a projection cube keeps its tables whole when an allocation of their growth fails (the dictionary of a scope summary: col/f2/cube/sdict_grow); a
 *     stored layout without a column the measure needs is an error.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/hybrid_dict.c"
#include "col/f2/compact/hybrid_splice.c"
#include "col/f2/preagg/delta.h"
#include "core/int128.h"

#include "test/common/oom.h"

static inline void *
oom_alloc_huge(MemoryContext c, Size n)
{
	oom_tick();
	return MemoryContextAllocHuge(c, n);
}

static inline void *
oom_repalloc_huge(void *p, Size n)
{
	oom_tick();
	return repalloc_huge(p, n);
}

#define MemoryContextAllocHuge(c, n)	oom_alloc_huge(c, n)
#define repalloc_huge(p, n)				oom_repalloc_huge(p, n)

#include "col/f2/proj/agg.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

static FormData_pg_class mock_class = {.relname = {"mock_idx"}};
static RelationData mock_rel = {.rd_rel = &mock_class};

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

MemoryContext
SlabContextCreate(MemoryContext parent, const char *name, Size blockSize, Size chunkSize)
{
	return parent;
}

void
sift_str_arena_init(SiftStrArena *a, MemoryContext cx)
{
	memset(a, 0, sizeof(*a));
}

const char *
sift_index_ident(Relation index)
{
	return "mock_idx";
}

uint32
sift_part_dict_max(uint64 nn)
{
	return PG_UINT32_MAX;
}

static const SiftPartDict *mock_part_dict;
static const SiftPartDicts *mock_codec_dicts;

const SiftPartDict *
sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind)
{
	return kind == SIFT_DICT_KIND_STR ? mock_part_dict : NULL;
}

const SiftPartDicts *
sift_part_codec_dicts(Relation rel, const SiftPart *part)
{
	return mock_codec_dicts;
}

/* The granule the correction reads: string dimension 0 is "a" in every row, measure 1 the values of meas_v */
static const SiftPartDict *mock_gran_dict;
static int64 meas_v[2];

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	return mock_gran_dict;
}

void
sift_granule_point_strs(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, SiftStrCell *out)
{
	for (uint16 i = 0; i < nrows; i++)
		out[i] = (SiftStrCell) {.p = "a",.len = 1};
}

void
sift_granule_point_ints(const SiftGranuleView *v, int col, const uint16 *rows, uint16 nrows, int64 *out, bool *isnull)
{
	for (uint16 i = 0; i < nrows; i++)
		out[i] = meas_v[rows[i]];
	memset(isnull, 0, nrows);
}

/* ---- hybrid compaction ---- */

typedef struct HybFixture
{
	SiftPartSpec spec;
	SiftCellKind kinds[1];
	SiftHybridIn in[1];
	SiftPart	part;
	SiftPreaggPart pp;
	SiftHybridCtx hx;
	SiftDictEnc *dicts[1];
	uint32		map[2];
	uint32	   *maps[1];
	uint32		map_n[1];
	bool		ident[1];
	SiftPartBuf cells,
				dist;
} HybFixture;

/* A section of one granule of one cell: string dimension 0 holding code 1 and a list of codes of column 0 of dlen bytes ({1, 0} and a byte more) */
static char *
dict_cube_section(SiftPreaggCubeDesc *cd, uint16 dlen, uint64 *len)
{
	const uint32 codes[3] = {1, 0, 0};
	char		cell[sizeof(SiftPreaggGroupHdr) + sizeof(SiftPreaggDistRef)] = {0};
	SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) cell;
	SiftPreaggDistRef *ref = (SiftPreaggDistRef *) (cell + sizeof(*grp));
	uint32		dir[2] = {0, 1};
	uint32	   *first[1] = {dir};
	SiftPartBuf cells = {0},
				dist = {0};

	*cd = (SiftPreaggCubeDesc) {.ndims = 1,.ndistinct = 1,.max_groups_per_gran = 64};
	cd->dim_kind[0] = SIFT_PDIM_DICT32;
	grp->row_count = 2;
	grp->keys[0] = 1;
	*ref = (SiftPreaggDistRef) {.off = 0,.len = dlen,.mode = SIFT_PDIST_U32_LIST};
	SIFT_CHECK(sift_pag_cell_size(cd) == sizeof(cell));
	sift_part_buf_append(&cells, cell, sizeof(cell));
	sift_part_buf_append(&dist, codes, sizeof(codes));
	return sift_preagg_v2_assemble(1, cd, NULL, 1, 0, first, &cells, &dist, len);
}

static void
hyb_fixture(HybFixture *f, uint16 dlen)
{
	memset(f, 0, sizeof(*f));
	f->kinds[0] = SIFT_CELL_STR;
	f->spec = (SiftPartSpec) {.ncols = 1,.kinds = f->kinds};
	f->map[0] = 1;
	f->map[1] = 0;
	f->maps[0] = f->map;
	f->map_n[0] = 2;
	f->in[0].part = &f->part;
	f->in[0].pp = &f->pp;
	f->in[0].pa_blob = dict_cube_section(&f->pp.cube[0], dlen, &f->in[0].pa_len);
	f->pp.cube[0] = *(const SiftPreaggCubeDesc *) (f->in[0].pa_blob + ((const SiftPreaggSecHdr *) f->in[0].pa_blob)->cubes_off);
	f->hx = (SiftHybridCtx) {.rel = &mock_rel,.spec = &f->spec,.in = f->in,.ngens = 1};
	f->hx.dp = (SiftHybridDictPlan) {.dicts = f->dicts,.code_map = f->maps,.map_n = f->map_n,.map_identity = f->ident,.ncols = 1,.nparts = 1};
}

static HybFixture *hyb_cur;

static void
run_splice(void *arg)
{
	const SiftHybridOutGran og = {.is_pass = true,.src_part = 0,.src_g = 0};

	splice_pass_preagg_gran(&hyb_cur->hx, &og, 0, &hyb_cur->cells, &hyb_cur->dist);
}

static void
run_union_code(void *arg)
{
	sift_hybrid_union_code(&hyb_cur->hx, 0, 0, *(const uint64 *) arg);
}

static uint32 *
gran_dir(HybFixture *f)
{
	return (uint32 *) (f->in[0].pa_blob + f->pp.cube[0].gran_dir_off);
}

static void
test_hybrid_splice_unaligned_u32_dist_and_oob_dict_code(void)
{
	HybFixture	f;
	const SiftPreaggGroupHdr *grp;
	uint32		out[2];
	uint64		code = 2;

	hyb_cur = &f;
	hyb_fixture(&f, 7);
	SIFT_CHECKF(!pgshim_try(run_splice, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED && strstr(pgshim_errloc, "hybrid_splice.c") != NULL,
				"a list of codes of 7 bytes is damaged, not copied past 4");

	hyb_fixture(&f, 8);
	SIFT_CHECK(pgshim_try(run_splice, NULL));
	grp = (const SiftPreaggGroupHdr *) f.cells.data;
	memcpy(out, f.dist.data, sizeof(out));
	SIFT_CHECKF(grp->keys[0] == 0 && f.dist.len == 8 && out[0] == 0 && out[1] == 1, "the key and the list take the union codes, ascending");

	hyb_fixture(&f, 8);
	gran_dir(&f)[1] = 1000;
	SIFT_CHECKF(!pgshim_try(run_splice, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "cells past the section are damaged");
	hyb_fixture(&f, 8);
	gran_dir(&f)[0] = 1;
	gran_dir(&f)[1] = 0;
	SIFT_CHECKF(!pgshim_try(run_splice, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "a granule directory that goes down is damaged");

	hyb_fixture(&f, 8);
	SIFT_CHECKF(!pgshim_try(run_union_code, &code) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "code 2 of a dictionary of 2 is damaged");
	code = (uint64) -1;
	SIFT_CHECKF(!pgshim_try(run_union_code, &code) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "a negative code is damaged");
	code = 1;
	SIFT_CHECKF(pgshim_try(run_union_code, &code) && sift_hybrid_union_code(&f.hx, 0, 0, 1) == 0, "code 1 maps to 0");
	pgshim_reset();
}

static void
run_dict_plan(void *arg)
{
	SiftHybEpochs he = {0};
	bool		has_pass[1] = {true};

	sift_hybrid_build_dict_plan(&hyb_cur->hx, &he, false, has_pass);
}

static void
test_hybrid_dict_plan_unsorted_and_bad_col(void)
{
	HybFixture	f;
	uint32		off[3] = {0, 1, 2};
	SiftPartDict unsorted = {.col = 0,.kind = SIFT_DICT_KIND_STR,.n = 2,.off = off,.bytes = "ba"};
	SiftPartDict fsst = {.kind = SIFT_DICT_KIND_FSST};
	SiftDictsEntry entry = {.col = 5,.len = 8};
	SiftPartDicts ds = {.n = 1,.d = &fsst,.dir = &entry};

	hyb_cur = &f;
	hyb_fixture(&f, 8);
	f.in[0].d.nrows = 10;
	mock_part_dict = &unsorted;
	SIFT_CHECKF(!pgshim_try(run_dict_plan, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "a dictionary of \"b\", \"a\" is damaged");
	mock_part_dict = NULL;

	hyb_fixture(&f, 8);
	f.in[0].d.nrows = 10;
	mock_codec_dicts = &ds;
	SIFT_CHECKF(!pgshim_try(run_dict_plan, NULL) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "a dictionary of column 5 of 1 is damaged");
	mock_codec_dicts = NULL;
	pgshim_reset();
}

/* ---- the correction of the cells ---- */

typedef struct DeltaFixture
{
	SiftPreaggCubeDesc cd;
	char		cell[sizeof(SiftPreaggGroupHdr) + sizeof(SiftPreaggMeasure)];
	SiftPreaggGran gran;
	char		hdr_buf[sizeof(SiftGranuleHeader) + 3 * sizeof(SiftChunkRef)];
	SiftGranuleView v;
} DeltaFixture;

/* One cell of dimension "a" and the sum of two values of -1e12 */
static void
delta_fixture(DeltaFixture *f, int64 key)
{
	SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) f->cell;
	SiftPreaggMeasure *pm = (SiftPreaggMeasure *) (f->cell + sizeof(*grp));
	uint64		lo = 0;
	int64		hi = 0;

	memset(f, 0, sizeof(*f));
	f->cd = (SiftPreaggCubeDesc) {.ndims = 1,.nmeasures = 1,.max_groups_per_gran = 64};
	f->cd.dim_kind[0] = SIFT_PDIM_DICT32;
	f->cd.meas_leaf[0] = 1;
	f->cd.meas_kind[0] = SIFT_PMEAS_INT64;
	SIFT_CHECK(sift_pag_cell_size(&f->cd) == sizeof(f->cell));
	meas_v[0] = meas_v[1] = INT64CONST(-1000000000000);
	grp->row_count = 2;
	grp->keys[0] = key;
	for (int i = 0; i < 2; i++)
		sift_pag_sum_add(&lo, &hi, meas_v[i]);
	pm->count_nonnull = 2;
	pm->u.i.sum_lo = (int64) lo;
	pm->u.i.sum_hi = hi;
	pm->u.i.min_i = pm->u.i.max_i = meas_v[0];
	f->gran = (SiftPreaggGran) {.ncells = 1,.cells = f->cell};
	((SiftGranuleHeader *) f->hdr_buf)->nchunks = 3;
	f->v.hdr = (SiftGranuleHeader *) f->hdr_buf;
}

static __int128
cell_sum(const DeltaFixture *f)
{
	const SiftPreaggMeasure *pm = (const SiftPreaggMeasure *) (f->cell + sizeof(SiftPreaggGroupHdr));

	return sift_i128_from_parts(pm->u.i.sum_hi, (uint64) pm->u.i.sum_lo);
}

static void
test_preagg_delta_null_dict_oob_key_and_neg_sum(void)
{
	uint32		off[2] = {0, 1};
	SiftPartDict dict = {.kind = SIFT_DICT_KIND_STR,.n = 1,.off = off,.bytes = "a"};
	const SiftPreaggReads reads = {.meas = 1};
	const uint16 rows[1] = {0};
	const int64 values[1] = {INT64CONST(-2000000000000)};
	const bool	isnull[1] = {false};
	DeltaFixture f;

	SIFT_CHECKF(sift_i128_from_parts(-1, 0) == -((__int128) 1 << 64) && sift_i128_from_parts(-1, PG_UINT64_MAX) == -1, "the words join as two's complement");

	mock_gran_dict = NULL;
	delta_fixture(&f, 0);
	SIFT_CHECKF(!sift_preagg_v2_repatch(&f.cd, &f.gran, &f.v, 0, rows, values, isnull, 1), "repatch declines a string dimension without a dictionary");
	SIFT_CHECKF(!sift_preagg_v2_subtract(&f.cd, &f.gran, &f.v, rows, 1, &reads), "subtract declines a string dimension without a dictionary");

	mock_gran_dict = &dict;
	delta_fixture(&f, 1);
	SIFT_CHECKF(!sift_preagg_v2_repatch(&f.cd, &f.gran, &f.v, 0, rows, values, isnull, 1), "repatch declines code 1 of a dictionary of 1");
	SIFT_CHECKF(!sift_preagg_v2_subtract(&f.cd, &f.gran, &f.v, rows, 1, &reads), "subtract declines code 1 of a dictionary of 1");

	delta_fixture(&f, 0);
	SIFT_CHECKF(cell_sum(&f) == INT64CONST(-2000000000000), "the cell holds -2e12");
	SIFT_CHECKF(sift_preagg_v2_repatch(&f.cd, &f.gran, &f.v, 0, rows, values, isnull, 1) && cell_sum(&f) == INT64CONST(-3000000000000),
				"-1e12 repatched to -2e12 leaves -3e12");
	SIFT_CHECKF(sift_preagg_v2_subtract(&f.cd, &f.gran, &f.v, rows, 1, &reads) && cell_sum(&f) == INT64CONST(-2000000000000) &&
				((const SiftPreaggGroupHdr *) f.cell)->row_count == 1, "the subtraction of -1e12 leaves -2e12 in one row");
	mock_gran_dict = NULL;
	pgshim_reset();
}

/* ---- growth under failing allocations ---- */

static SiftProjCube *proj_cur;
static int64 proj_key;

static void
run_touch(void *arg)
{
	const SiftCell key = {.i = proj_key};

	sift_proj_cube_touch(proj_cur, &key)->rows++;
}

static bool
touch_fails_at(int after)
{
	bool		ok;

	oom_after = after;
	ok = pgshim_try(run_touch, NULL);
	oom_after = -1;
	return !ok && pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY;
}

static void
run_absorb(void *arg)
{
	const SiftProjLayoutCol *layout = arg;
	const SiftProjRollup map = {.nkeys = 1};
	const SiftCell stored[2] = {{.i = 7}, {.i = 1}};

	sift_proj_cube_absorb(proj_cur, &proj_cur->spec, layout, 2, &map, stored);
}

static void
test_proj_agg_oom_growth(void)
{
	const SiftProjColumn col = {.kind = SIFT_CELL_INT,.usable = true};
	const SiftProjColumns cols = {.n = 1,.col = &col};
	SiftProjSpec spec = {.nkeys = 1};
	SiftProjLayoutCol layout[2] = {{.role = SPR_KEY,.leaf = 0,.measure = -1}, {.role = SPR_COUNT,.measure = 0}};
	bool		same = true;

	proj_cur = sift_proj_cube_new(&spec, &cols);
	for (proj_key = 0; proj_key < 32; proj_key++)
		run_touch(NULL);
	SIFT_CHECKF(touch_fails_at(0), "the 33rd group fails to rehash the table of 64");
	SIFT_CHECKF(sift_proj_cube_size(proj_cur) == 32, "the failed group is not counted (%llu)", (unsigned long long) sift_proj_cube_size(proj_cur));
	for (proj_key = 0; proj_key < 64; proj_key++)
		run_touch(NULL);
	SIFT_CHECKF(sift_proj_cube_size(proj_cur) == 64, "the table kept after the failure still finds every group (%llu)", (unsigned long long) sift_proj_cube_size(proj_cur));
	SIFT_CHECKF(touch_fails_at(1), "the 65th group fails to grow the group array");
	for (proj_key = 0; proj_key < 200; proj_key++)
		run_touch(NULL);
	SIFT_CHECKF(sift_proj_cube_size(proj_cur) == 200, "the cube grows past the failure (%llu groups)", (unsigned long long) sift_proj_cube_size(proj_cur));
	for (uint64 i = 0; i < 200; i++)
		same &= sift_proj_cube_group(proj_cur, i)->key[0].i == (int64) i;
	SIFT_CHECKF(same, "every group keeps its key");

#ifndef USE_ASSERT_CHECKING
	SIFT_CHECKF(!pgshim_try(run_absorb, layout), "a stored layout without a count of rows is an error, not a read of column -1");
#endif

	pgshim_reset();
}

typedef struct ProjRoundTrip
{
	SiftProjCube *target;
	const SiftProjSpec *spec;
	const SiftProjLayoutCol *layout;
	const SiftProjRollup *map;
} ProjRoundTrip;

static bool
round_trip_rows(void *arg, const SiftCell *rows, uint64 first, int n, int ncols)
{
	const ProjRoundTrip *t = arg;

	for (int r = 0; r < n; r++)
		sift_proj_cube_absorb(t->target, t->spec, t->layout, ncols, t->map, rows + r * ncols);
	return true;
}

static void
test_proj_measure_round_trip(void)
{
	const SiftProjColumn columns[] = {{.kind = SIFT_CELL_INT,.time = SPT_DATE}, {.kind = SIFT_CELL_INT}, {.kind = SIFT_CELL_F8}};
	const SiftProjColumns cols = {.n = lengthof(columns),.col = columns};
	SiftProjSpec spec = {
		.kind = SIFT_PROJ_AGG,.nkeys = 1,.key = {{.leaf = 0,.fn = SPF_TRUNC,.unit = SPU_DAY}},.nmeas = 4,
		.meas = {{.fn = SPM_SUM,.leaf = 1,.nfilter = 1,.filter = {{.leaf = 1,.op = SPO_LT,.nvals = 1,.ival = {0}}}},
				 {.fn = SPM_COUNT,.leaf = 1}, {.fn = SPM_MIN,.leaf = 2}, {.fn = SPM_MAX,.leaf = 2}}
	};
	const SiftCell rows[][3] = {
		{{.i = 0}, {.i = PG_INT64_MIN}, {.f = NAN}},
		{{.i = 1}, {.i = -9}, {.f = -INFINITY}},
		{{.i = 2}, {.i = 1}, {.f = INFINITY}},
		{{.i = 3}, {.isnull = true}, {.isnull = true}}
	};
	SiftProjCube *src = sift_proj_cube_new(&spec, &cols);
	SiftProjLayoutCol layout[SIFT_PROJ_LAYOUT_MAX];
	SiftProjSpec query = spec;
	const SiftProjRollup map = {.nkeys = 1,.unit = {SPU_MONTH},.nmeas = 6,.src_meas = {0, 1, 2, 3, -1, -1}};
	ProjRoundTrip trip = {.spec = &spec,.layout = layout,.map = &map};
	const SiftProjGroup *g;
	SiftPreaggMeasure packed = {0};

	query.key[0].unit = SPU_MONTH;
	query.nmeas = 6;
	query.meas[4] = (SiftProjMeasure) {.fn = SPM_COUNT_STAR,.leaf = -1};
	query.meas[5] = (SiftProjMeasure) {.fn = SPM_COUNT_DISTINCT,.leaf = 0};
	trip.target = sift_proj_cube_new(&query, &cols);
	(void) sift_proj_layout(&spec, &cols, layout);
	for (int r = 0; r < lengthof(rows); r++)
		SIFT_CHECK(sift_proj_cube_add(src, rows[r], 1));
	SIFT_CHECK(sift_proj_cube_rows(src, round_trip_rows, &trip));
	SIFT_CHECK(sift_proj_cube_ngroups(trip.target) == 1);
	g = sift_proj_cube_group(trip.target, 0);
	SIFT_CHECK(g->key[0].i == 0 && g->rows == 4);
	sift_preagg_add_i64(&packed, PG_INT64_MIN);
	sift_preagg_add_i64(&packed, -9);
	SIFT_CHECK(g->st[0].count_nonnull == packed.count_nonnull && g->st[0].u.i.sum_lo == packed.u.i.sum_lo &&
			   g->st[0].u.i.sum_hi == packed.u.i.sum_hi);
	SIFT_CHECK(g->st[1].count_nonnull == 3);
	SIFT_CHECK(sift_preagg_extreme_f8(&g->st[2], true) == -INFINITY);
	SIFT_CHECK(isnan(sift_preagg_extreme_f8(&g->st[3], false)));
	SIFT_CHECK(g->st[4].count_nonnull == 4 && g->st[5].count_nonnull == 0);

	spec.nmeas = 1;
	src = sift_proj_cube_new(&spec, &cols);
	SIFT_CHECK(sift_proj_cube_add(src, rows[0], 1));
	SIFT_CHECK(sift_proj_cube_add(src, rows[0], -1));
	SIFT_CHECK(sift_proj_cube_ngroups(src) == 0);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	sift_limit_eff[SIFT_LIM_skip_off_max] = SIFT_SKIP_MAX_OFF;
	test_hybrid_splice_unaligned_u32_dist_and_oob_dict_code();
	test_hybrid_dict_plan_unsorted_and_bad_col();
	test_preagg_delta_null_dict_oob_key_and_neg_sum();
	test_proj_agg_oom_growth();
	test_proj_measure_round_trip();
	return sift_check_summary();
}
