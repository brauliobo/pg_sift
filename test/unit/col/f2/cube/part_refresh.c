/*
 * test/unit/col/f2/cube/part_refresh.c - Unit tests for Lane S2:
 *   1. Partition ownership persisted (SEC_SCOPE_PART_OWNER) and no L1 node crosses a base partition boundary.
 *   2. Forced lineage loss / heavy churn on 1 of 4 partitions rebuilds ONLY that 1 partition
 *      with 0 cold-partition fact decodes (head/cube/rows/tail = 0 for partitions 2, 3, 4),
 *      even when rebuild_cost returns true, and achieves exact aggregate parity against a full build.
 *   3. Chained refresh on a second partition (partition 3) preserves 0 cold decodes and exact parity.
 *   4. Backward compatibility with legacy non-partition-aligned Format 2 scope objects.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"
#include "core/memtrack.h"
#include "storage/fd.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

void
ProcessInterrupts(void)
{
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return (Size) (32 << 20) / Max(nparticipants * noperators, 1);
}

typedef struct PartGran
{
	uint64		part_id;
	int64		member;
	int64		time;
	int64		dim;
	int64		val;
	bool		excl;
} PartGran;

typedef struct PartWorld
{
	PartGran   *g;
	uint32		ng;
	uint64		head_calls[8];
	uint64		cube_calls[8];
	uint64		rows_calls[8];
	uint64		tail_calls[8];
	SiftScopeShape shape;
} PartWorld;

static void
pw_reset_counts(PartWorld *w)
{
	memset(w->head_calls, 0, sizeof(w->head_calls));
	memset(w->cube_calls, 0, sizeof(w->cube_calls));
	memset(w->rows_calls, 0, sizeof(w->rows_calls));
	memset(w->tail_calls, 0, sizeof(w->tail_calls));
}

static void
pw_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	PartWorld  *w = arg;
	const PartGran *pg = &w->g[gidx];

	if (pg->part_id < 8)
		w->head_calls[pg->part_id]++;
	memset(h, 0, sizeof(*h));
	h->nrows = 4;
	h->member = (SiftScopeZone) {.min = pg->member, .max = pg->member, .nnull = 0, .has_min_max = true};
	h->time = (SiftScopeZone) {.min = pg->time, .max = pg->time, .nnull = 0, .has_min_max = true};
	h->has_filter_zone = true;
	h->filter = (SiftScopeZone) {.min = 0, .max = 0, .nnull = pg->excl ? 0 : 4, .has_min_max = false};
}

static void
pw_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	PartWorld  *w = arg;
	const PartGran *pg = &w->g[gidx];
	static int64 mems[4], times[4], dims[4], meas[4];
	static uint8 mnull[4], excl[4];

	if (pg->part_id < 8)
		w->rows_calls[pg->part_id]++;
	for (int i = 0; i < 4; i++)
	{
		mems[i] = pg->member;
		times[i] = pg->time + i * 1000;
		dims[i] = pg->dim + (i % 2);
		meas[i] = pg->val + i;
		mnull[i] = 0;
		excl[i] = pg->excl ? 1 : 0;
	}
	memset(r, 0, sizeof(*r));
	r->n = 4;
	r->member = mems;
	r->time = times;
	r->dim[0] = dims;
	r->meas[0] = meas;
	r->meas_null[0] = mnull;
	r->excluded = excl;
	if (map != NULL)
		*map = NULL;
}

static uint32
pw_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	PartWorld  *w = arg;
	const PartGran *pg = &w->g[gidx];
	uint32		n = Min(max, 4U);

	(void) ring;
	if (pg->part_id < 8)
		w->tail_calls[pg->part_id]++;
	for (uint32 i = 0; i < n; i++)
		out[i] = (SiftScopeTail) {.time = pg->time + (int64) (3 - i) * 1000, .row_ord = 3 - i};
	return n;
}

static void
pw_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	PartWorld  *w = arg;
	const PartGran *pg = &w->g[gidx];
	SiftScopeRows rows;
	static SiftScopeCubeAcc all;
	static SiftScopeMonthTable mo;
	static SiftScopeDayTable dy;
	static bool inited = false;
	const uint32 sel[4] = {0, 1, 2, 3};

	if (pg->part_id < 8)
		w->cube_calls[pg->part_id]++;
	if (inited)
	{
		sift_scube_free(&all);
		sift_smonth_free(&mo);
		sift_sday_free(&dy);
	}
	inited = true;
	sift_scube_init(&all, w->shape);
	sift_smonth_init(&mo);
	sift_sday_init(&dy);
	pw_rows(arg, gidx, &rows, NULL);
	if (pg->part_id < 8)
		w->rows_calls[pg->part_id]--;
	sift_scube_add_rows(&all, &rows, sel, 4, NULL, NULL);
	sift_smonth_add_rows(&mo, w->shape, &rows, sel, 4, NULL, NULL);
	sift_sday_add_rows(&dy, w->shape, &rows, sel, 4, NULL, NULL);
	sift_smonth_sort(&mo);
	sift_sday_sort(&dy);
	*c = (SiftScopeGranCube) {.all = &all, .months = &mo, .days = &dy, .map = NULL};
}

static bool
always_rebuild_cb(void *arg, const int64 *keys, uint32 nkeys, uint64 reread, uint64 live)
{
	(void) arg;
	(void) keys;
	(void) nkeys;
	(void) reread;
	(void) live;
	return true;
}

static void
check_l1_partition_aligned(const SiftScopeMeta *m)
{
	SIFT_CHECK(sift_scope_is_part_aligned(m));
	for (uint32 k = 0; k < m->hdr.nkeys; k++)
	{
		SiftScopeL2Root rbuf;
		const SiftScopeL2Root *r = sift_scope_root_at(m, k, &rbuf);

		for (uint32 i = 0; i < r->l1_count; i++)
		{
			SiftScopeL1Node nbuf;
			const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &nbuf);
			SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
			uint64		pid0;

			SIFT_CHECK(nd->nrefs > 0 && nd->nrefs <= SIFT_SCOPE_L1_CAP);
			sift_scope_node_refs(m, nd, refs);
			pid0 = sift_scope_granule_part_id(m, refs[0].global_granule_idx);
			SIFT_CHECK(pid0 != 0);
			for (uint32 q = 1; q < nd->nrefs; q++)
				SIFT_CHECK(sift_scope_granule_part_id(m, refs[q].global_granule_idx) == pid0);
		}
	}
}

static void
check_exact_parity(const SiftScopeMeta *a, const SiftScopeMeta *b)
{
	SIFT_CHECK(a->hdr.nkeys == b->hdr.nkeys);
	for (uint32 k = 0; k < a->hdr.nkeys; k++)
	{
		SiftScopeL2Root ra_buf, rb_buf;
		const SiftScopeL2Root *ra = sift_scope_root_at(a, k, &ra_buf);
		const SiftScopeL2Root *rb = sift_scope_root_at(b, k, &rb_buf);
		SiftScopeCubeAcc ca, cb;

		SIFT_CHECK(ra->scope_key == rb->scope_key);
		SIFT_CHECK(ra->row_count == rb->row_count);
		SIFT_CHECK(ra->nmonths == rb->nmonths);
		SIFT_CHECK(sift_scope_key_cube(a, ra, SIFT_SCOPE_NO_MONTH, &ca));
		SIFT_CHECK(sift_scope_key_cube(b, rb, SIFT_SCOPE_NO_MONTH, &cb));
		SIFT_CHECK(sift_scube_same(&ca, &cb, 0));
		sift_scube_free(&ca);
		sift_scube_free(&cb);
		if (a->excl.len > 0 || b->excl.len > 0)
		{
			bool		ea = sift_scope_excl_cube(a, k, SIFT_SCOPE_NO_MONTH, false, &ca);
			bool		eb = sift_scope_excl_cube(b, k, SIFT_SCOPE_NO_MONTH, false, &cb);

			SIFT_CHECK(ea == eb);
			if (ea)
			{
				SIFT_CHECK(sift_scube_same(&ca, &cb, 0));
				sift_scube_free(&ca);
				sift_scube_free(&cb);
			}
		}
	}
}

static SiftScopePairMap *
make_pairs(void)
{
	/* 16 members across 4 partitions (4 per partition); keys 1..4 span ALL 4 partitions; keys 10..12 are cold-only */
	SiftScopeMemberKey pairs[32];
	uint32		n = 0;

	for (int64 m = 1; m <= 16; m++)
		pairs[n++] = (SiftScopeMemberKey) {m, (m - 1) % 4 + 1};
	for (int64 m = 5; m <= 16; m++)
		pairs[n++] = (SiftScopeMemberKey) {m, 10 + ((m - 5) % 3)};
	return sift_spm_build(pairs, n, false);
}

static SiftScopeBuildSpec
make_spec(SiftScopeShape shape, uint32 flags)
{
	return (SiftScopeBuildSpec) {
		.shape = shape,
		.dset_filter_meas = -1,
		.scope_ord = 0,
		.flags = flags,
		.member_leaf = 0,
		.time_leaf = 1,
		.null_filter_leaf = (flags & SIFT_SMETA_DUAL_EXCL) ? 4 : -1,
		.ntopk_rings = 1,
		.schema_hash = 0x12345678ULL,
		.meta_epoch = 1,
		.mem_budget = 4 << 20
	};
}

static void
test_part_aligned_and_local_refresh(void)
{
	SiftScopeShape shape = {.nmeas = 1, .ndims = 1, .minmax = true};
	SiftScopeBuildSpec spec = make_spec(shape, SIFT_SMETA_L1_MEAS_ONLY | SIFT_SMETA_DUAL_EXCL);
	SiftScopePairMap *pm = make_pairs();
	PartWorld	w = {.shape = shape};
	SiftScopeGranSource src = {.arg = &w, .head = pw_head, .cube = pw_cube, .tail_ring = pw_tail, .rows = pw_rows};
	StringInfoData obj0, obj1, obj2, truth1, truth2;
	SiftScopeMeta m0, m1, m2, mt1, mt2;
	const int64 base_ts = 788918400000000LL; /* 2025-01-01 */

	/* 4 partitions x 8 granules = 32 initial granules, plus room for 8 + 8 replacement granules */
	w.g = calloc(48, sizeof(PartGran));
	w.ng = 32;
	for (uint32 p = 0; p < 4; p++)
	{
		for (uint32 j = 0; j < 8; j++)
		{
			uint32		g = p * 8 + j;

			w.g[g] = (PartGran) {
				.part_id = p + 1,
				.member = (int64) (p * 4 + (j % 4) + 1),
				.time = base_ts + (int64) (j * 10 + p) * 86400000000LL,
				.dim = (int64) ((g % 5) + 1),
				.val = (int64) (10 + g * 3),
				.excl = (j == 7)
			};
		}
	}

	/* Initial build with partition ownership */
	initStringInfo(&obj0);
	{
		SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

		for (uint32 p = 0; p < 4; p++)
			sift_scope_build_add_part_owned(b, 10 + p, 8, p + 1);
		sift_scope_build_pass2(b, &src);
		sift_scope_build_end(b, &obj0, NULL);
	}
	SIFT_CHECK(sift_scope_meta_open(&m0, obj0.data, (uint64) obj0.len));
	check_l1_partition_aligned(&m0);
	if (sift_scope_is_native_v3(&m0))
	{
		SIFT_CHECK(m0.part_dir.len > 0);
		SIFT_CHECK(m0.part_cubes.len > 0);
		SIFT_CHECK(m0.key_part_route.len > 0);
		SIFT_CHECK(sift_v3_unreachable_bytes(&m0) == 0);
	}
	else
		SIFT_CHECK(m0.part_contrib.len > 0);

	/* Churn partition 1 completely (retire gen 10, add gen 20 with new values + excl) */
	for (uint32 j = 0; j < 8; j++)
	{
		w.g[32 + j] = (PartGran) {
			.part_id = 1,
			.member = (int64) ((j % 4) + 1),
			.time = base_ts + (int64) (j * 12 + 5) * 86400000000LL,
			.dim = (int64) ((j % 6) + 1),
			.val = (int64) (500 + j * 11),
			.excl = (j == 6)
		};
	}
	w.ng = 40;
	pw_reset_counts(&w);
	{
		SiftScopeBuildSpec rspec = spec;
		uint64		old_gens[1] = {10};
		SiftScopeNewPart added[1] = {{.part_gen = 20, .ngranules = 8, .part_id = 1}};
		SiftScopePartSwap swap = {.old_gens = old_gens, .nold = 1, .added = added, .nadded = 1};

		rspec.rebuild_cost = always_rebuild_cb;
		rspec.meta_epoch = 2;
		initStringInfo(&obj1);
		sift_scope_refresh_parts(&m0, &rspec, pm, &swap, &src, &obj1, NULL);
	}
	/* ZERO cold-partition fact decodes for partitions 2, 3, 4! */
	for (uint32 p = 2; p <= 4; p++)
	{
		SIFT_CHECK(w.head_calls[p] == 0);
		SIFT_CHECK(w.cube_calls[p] == 0);
		SIFT_CHECK(w.rows_calls[p] == 0);
		SIFT_CHECK(w.tail_calls[p] == 0);
	}
	SIFT_CHECK(w.head_calls[1] > 0);

	SIFT_CHECK(sift_scope_meta_open(&m1, obj1.data, (uint64) obj1.len));
	check_l1_partition_aligned(&m1);

	/* Compare against fresh full build over live parts (P2, P3, P4 + new P1) */
	{
		PartWorld	tw = {.shape = shape};
		SiftScopeGranSource tsrc = {.arg = &tw, .head = pw_head, .cube = pw_cube, .tail_ring = pw_tail, .rows = pw_rows};
		SiftScopeBuild *b;

		tw.g = calloc(32, sizeof(PartGran));
		memcpy(tw.g, w.g + 8, 24 * sizeof(PartGran));
		memcpy(tw.g + 24, w.g + 32, 8 * sizeof(PartGran));
		tw.ng = 32;
		initStringInfo(&truth1);
		b = sift_scope_build_begin(&spec, pm);
		sift_scope_build_add_part_owned(b, 11, 8, 2);
		sift_scope_build_add_part_owned(b, 12, 8, 3);
		sift_scope_build_add_part_owned(b, 13, 8, 4);
		sift_scope_build_add_part_owned(b, 20, 8, 1);
		sift_scope_build_pass2(b, &tsrc);
		sift_scope_build_end(b, &truth1, NULL);
		SIFT_CHECK(sift_scope_meta_open(&mt1, truth1.data, (uint64) truth1.len));
		check_exact_parity(&m1, &mt1);
		sift_scope_meta_close(&mt1);
		pfree(truth1.data);
		free(tw.g);
	}

	/* Second chained refresh: churn partition 3 (retire gen 12, add gen 30) */
	for (uint32 j = 0; j < 8; j++)
	{
		w.g[40 + j] = (PartGran) {
			.part_id = 3,
			.member = (int64) (8 + (j % 4) + 1),
			.time = base_ts + (int64) (j * 9 + 3) * 86400000000LL,
			.dim = (int64) ((j % 4) + 1),
			.val = (int64) (1000 + j * 7),
			.excl = (j == 5)
		};
	}
	w.ng = 48;
	pw_reset_counts(&w);
	{
		SiftScopeBuildSpec rspec = spec;
		uint64		old_gens[1] = {12};
		SiftScopeNewPart added[1] = {{.part_gen = 30, .ngranules = 8, .part_id = 3}};
		SiftScopePartSwap swap = {.old_gens = old_gens, .nold = 1, .added = added, .nadded = 1};

		rspec.rebuild_cost = always_rebuild_cb;
		rspec.meta_epoch = 3;
		initStringInfo(&obj2);
		sift_scope_refresh_parts(&m1, &rspec, pm, &swap, &src, &obj2, NULL);
	}
	/* ZERO cold-partition fact decodes for partitions 1, 2, 4! */
	SIFT_CHECK(w.head_calls[1] == 0 && w.cube_calls[1] == 0 && w.rows_calls[1] == 0 && w.tail_calls[1] == 0);
	SIFT_CHECK(w.head_calls[2] == 0 && w.cube_calls[2] == 0 && w.rows_calls[2] == 0 && w.tail_calls[2] == 0);
	SIFT_CHECK(w.head_calls[4] == 0 && w.cube_calls[4] == 0 && w.rows_calls[4] == 0 && w.tail_calls[4] == 0);
	SIFT_CHECK(w.head_calls[3] > 0);

	SIFT_CHECK(sift_scope_meta_open(&m2, obj2.data, (uint64) obj2.len));
	check_l1_partition_aligned(&m2);
	{
		PartWorld	tw = {.shape = shape};
		SiftScopeGranSource tsrc = {.arg = &tw, .head = pw_head, .cube = pw_cube, .tail_ring = pw_tail, .rows = pw_rows};
		SiftScopeBuild *b;

		tw.g = calloc(32, sizeof(PartGran));
		memcpy(tw.g, w.g + 8, 8 * sizeof(PartGran));
		memcpy(tw.g + 8, w.g + 24, 8 * sizeof(PartGran));
		memcpy(tw.g + 16, w.g + 32, 8 * sizeof(PartGran));
		memcpy(tw.g + 24, w.g + 40, 8 * sizeof(PartGran));
		tw.ng = 32;
		initStringInfo(&truth2);
		b = sift_scope_build_begin(&spec, pm);
		sift_scope_build_add_part_owned(b, 11, 8, 2);
		sift_scope_build_add_part_owned(b, 13, 8, 4);
		sift_scope_build_add_part_owned(b, 20, 8, 1);
		sift_scope_build_add_part_owned(b, 30, 8, 3);
		sift_scope_build_pass2(b, &tsrc);
		sift_scope_build_end(b, &truth2, NULL);
		SIFT_CHECK(sift_scope_meta_open(&mt2, truth2.data, (uint64) truth2.len));
		check_exact_parity(&m2, &mt2);
		sift_scope_meta_close(&mt2);
		pfree(truth2.data);
		free(tw.g);
	}

	sift_scope_meta_close(&m2);
	sift_scope_meta_close(&m1);
	sift_scope_meta_close(&m0);
	pfree(obj2.data);
	pfree(obj1.data);
	pfree(obj0.data);
	sift_spm_free(pm);
	free(w.g);
}

static void
test_legacy_compat(void)
{
	SiftScopeShape shape = {.nmeas = 1, .ndims = 1, .minmax = true};
	SiftScopeBuildSpec spec = make_spec(shape, SIFT_SMETA_L1_MEAS_ONLY);
	SiftScopePairMap *pm = make_pairs();
	PartWorld	w = {.shape = shape};
	SiftScopeGranSource src = {.arg = &w, .head = pw_head, .cube = pw_cube, .tail_ring = pw_tail, .rows = pw_rows};
	StringInfoData obj0, obj1, truth;
	SiftScopeMeta m0, m1, mt;
	const int64 base_ts = 788918400000000LL;

	w.g = calloc(24, sizeof(PartGran));
	w.ng = 16;
	for (uint32 g = 0; g < 16; g++)
		w.g[g] = (PartGran) {.part_id = 0, .member = (int64) ((g % 16) + 1), .time = base_ts + (int64) g * 86400000000LL, .dim = 1 + (g % 3), .val = 10 + g};
	initStringInfo(&obj0);
	{
		SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

		sift_scope_build_add_part(b, 1, 8);
		sift_scope_build_add_part(b, 2, 8);
		sift_scope_build_pass2(b, &src);
		sift_scope_build_end(b, &obj0, NULL);
	}
	SIFT_CHECK(sift_scope_meta_open(&m0, obj0.data, (uint64) obj0.len));
	SIFT_CHECK(!sift_scope_is_part_aligned(&m0));

	for (uint32 j = 0; j < 8; j++)
		w.g[16 + j] = (PartGran) {.part_id = 0, .member = (int64) (j + 1), .time = base_ts + (int64) (j + 20) * 86400000000LL, .dim = 2, .val = 200 + j};
	w.ng = 24;
	{
		uint64		old_gens[1] = {1};
		SiftScopeNewPart added[1] = {{.part_gen = 3, .ngranules = 8, .part_id = 0}};
		SiftScopePartSwap swap = {.old_gens = old_gens, .nold = 1, .added = added, .nadded = 1};

		initStringInfo(&obj1);
		sift_scope_refresh_parts(&m0, &spec, pm, &swap, &src, &obj1, NULL);
	}
	SIFT_CHECK(sift_scope_meta_open(&m1, obj1.data, (uint64) obj1.len));
	SIFT_CHECK(!sift_scope_is_part_aligned(&m1));
	{
		PartWorld	tw = {.shape = shape};
		SiftScopeGranSource tsrc = {.arg = &tw, .head = pw_head, .cube = pw_cube, .tail_ring = pw_tail, .rows = pw_rows};
		SiftScopeBuild *b;

		tw.g = calloc(16, sizeof(PartGran));
		memcpy(tw.g, w.g + 8, 16 * sizeof(PartGran));
		tw.ng = 16;
		initStringInfo(&truth);
		b = sift_scope_build_begin(&spec, pm);
		sift_scope_build_add_part(b, 2, 8);
		sift_scope_build_add_part(b, 3, 8);
		sift_scope_build_pass2(b, &tsrc);
		sift_scope_build_end(b, &truth, NULL);
		SIFT_CHECK(sift_scope_meta_open(&mt, truth.data, (uint64) truth.len));
		check_exact_parity(&m1, &mt);
		sift_scope_meta_close(&mt);
		pfree(truth.data);
		free(tw.g);
	}
	sift_scope_meta_close(&m1);
	sift_scope_meta_close(&m0);
	pfree(obj1.data);
	pfree(obj0.data);
	sift_spm_free(pm);
	free(w.g);
}

int
main(void)
{
	test_part_aligned_and_local_refresh();
	test_legacy_compat();
	return sift_check_summary();
}
