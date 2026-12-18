#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/epoch.c"

static uint64 bound_checks;

static int
count_compare(const void *a, const void *b, size_t size)
{
	bound_checks++;
	return memcmp(a, b, size);
}

#define memcmp count_compare
#include "col/f2/compact/plan.c"
#undef memcmp
#include "col/f2/compact/tiered.c"
#include "core/f2/manifest/int.h"

#define MB			(UINT64_C(1) << 20)
#define BUDGET		(UINT64_C(4) << 30)
#define MAX_PARTS	64

int			temp_file_limit = -1;

typedef struct Parts
{
	SiftPartDesc d[MAX_PARTS];
	int			n;
	uint64		next_gen;
} Parts;

static void
put_bound(uint8 *b, uint32 v)
{
	memset(b, 0, SIFT_BOUND_BYTES);
	b[0] = 1;
	b[1] = (uint8) (v >> 24);
	b[2] = (uint8) (v >> 16);
	b[3] = (uint8) (v >> 8);
	b[4] = (uint8) v;
}

static SiftPartDesc *
add_part(Parts *ps, int level, uint64 nbytes, uint32 lo, uint32 hi)
{
	SiftPartDesc *d = &ps->d[ps->n++];

	memset(d, 0, sizeof(*d));
	d->part_gen = ++ps->next_gen;
	d->level = (uint8) level;
	d->flags = level == SIFT_MAX_PART_LEVEL ? SIFT_PART_FLAG_BUILT : 0;
	d->nbytes = nbytes;
	d->nrows = nbytes / 64;
	put_bound(d->key_lo, lo);
	put_bound(d->key_hi, hi);
	return d;
}

static const SiftPartDesc *
find_gen(const Parts *ps, uint64 gen)
{
	for (int i = 0; i < ps->n; i++)
		if (ps->d[i].part_gen == gen)
			return &ps->d[i];
	return NULL;
}

/* The one group of the plan of the parts that holds a level-1 part, or NULL */
static const SiftCompactGroup *
planned(const Parts *ps)
{
	int			ng;
	const SiftCompactGroup *g = sift_compact_plan(ps->d, ps->n, BUDGET, 0, &ng);

	for (int k = 0; k < ng; k++)
		for (int i = 0; i < g[k].n; i++)
			if (find_gen(ps, g[k].gens[i])->level == 1)
				return &g[k];
	return NULL;
}

static int
levels_in(const Parts *ps, const SiftCompactGroup *g, int level)
{
	int			n = 0;

	for (int i = 0; g != NULL && i < g->n; i++)
		n += find_gen(ps, g->gens[i])->level == level;
	return n;
}

/* Two last-level parts of 64 MB over keys [0, 1000) and [1000, 2000), four level-1 parts over [10, 1500] */
static void
fixture(Parts *ps, uint64 l1_bytes)
{
	memset(ps, 0, sizeof(*ps));
	add_part(ps, 2, 64 * MB, 0, 999);
	add_part(ps, 2, 64 * MB, 1000, 1999);
	for (int i = 0; i < SIFT_COMPACT_FANOUT; i++)
		add_part(ps, 1, l1_bytes, 10 + i, 1500 - i);
}

static void
test_group_share(void)
{
	Parts		ps;
	const SiftCompactGroup *g;

	fixture(&ps, 1 * MB);
	g = planned(&ps);
	SIFT_CHECK(g != NULL && g->keep_level && levels_in(&ps, g, 2) == 0);

	fixture(&ps, 1 * MB);
	ps.d[3].ndead = ps.d[3].nrows;
	g = planned(&ps);
	SIFT_CHECK(g != NULL && g->keep_level && levels_in(&ps, g, 1) == SIFT_COMPACT_FANOUT && levels_in(&ps, g, 2) == 0);

	/* At SIFT_COMPACT_L2_SHARE (16 MB L1 * 8 == 128 MB L2) with dead rows, L2 is attached and promoted. */
	fixture(&ps, 4 * MB);
	ps.d[3].ndead = ps.d[3].nrows;
	g = planned(&ps);
	SIFT_CHECK(g != NULL && !g->keep_level && levels_in(&ps, g, 1) == SIFT_COMPACT_FANOUT && levels_in(&ps, g, 2) == 2);

	/* Single dead L1 part beside huge L2 must rewrite at L1 without dragging overlapping L2. */
	memset(&ps, 0, sizeof(ps));
	add_part(&ps, 2, 64 * MB, 0, 1999);
	add_part(&ps, 1, 1 * MB, 10, 1500)->ndead = (1 * MB) / 64;
	g = planned(&ps);
	SIFT_CHECK(g != NULL && g->n == 1 && g->keep_level && levels_in(&ps, g, 1) == 1 && levels_in(&ps, g, 2) == 0);

	fixture(&ps, 4 * MB);
	g = planned(&ps);
	SIFT_CHECK(levels_in(&ps, g, 1) == SIFT_COMPACT_FANOUT && levels_in(&ps, g, 2) == 2);

	fixture(&ps, 1 * MB);
	for (int i = SIFT_COMPACT_FANOUT; i < SIFT_COMPACT_L1_MAX; i++)
		add_part(&ps, 1, 1 * MB, 20 + i, 1400 - i);
	g = planned(&ps);
	SIFT_CHECK(g != NULL && g->keep_level && levels_in(&ps, g, 1) == Max(SIFT_COMPACT_L1_MAX, SIFT_COMPACT_FANOUT) && levels_in(&ps, g, 2) == 0);

	fixture(&ps, 4 * MB);
	put_bound(ps.d[0].key_hi, 5);
	g = planned(&ps);
	SIFT_CHECK(levels_in(&ps, g, 1) == SIFT_COMPACT_FANOUT && levels_in(&ps, g, 2) == 1);
	for (int i = 0; g != NULL && i < g->n; i++)
		SIFT_CHECK(g->gens[i] != ps.d[0].part_gen);
}

static void
test_gap_between_inputs(void)
{
	Parts		ps = {0};
	const SiftCompactGroup *g;

	add_part(&ps, 2, 64 * MB, 100, 199);
	for (int i = 0; i < SIFT_COMPACT_FANOUT; i++)
		add_part(&ps, 1, MB, i % 2 == 0 ? 10 : 200, i % 2 == 0 ? 20 : 210);
	g = planned(&ps);
	SIFT_CHECK(g != NULL && !g->keep_level && levels_in(&ps, g, 2) == 0);
}

static void
test_l1_overlap_singletons(void)
{
	Parts ps = {0};
	int ng;

	for (int i = 0; i < 3; i++)
	{
		add_part(&ps, 2, 16 * MB, i * 100, i * 100 + 50);
		add_part(&ps, 1, MB, i * 100 + 10, i * 100 + 20);
	}
	const SiftCompactGroup *g = sift_compact_plan(ps.d, ps.n, BUDGET, 0, &ng);

	SIFT_CHECK(ng == 1 && g[0].keep_level && g[0].n == 3 && levels_in(&ps, &g[0], 1) == 3);
}

static void
test_l2_overlap_components(void)
{
	const int sizes[] = {8, 48};

	for (int s = 0; s < lengthof(sizes); s++)
	{
		Parts ps = {0};
		int ng;

		for (int i = 0; i < 16; i++)
			add_part(&ps, 2, MB, i, i + 32);
		for (int i = 0; i < sizes[s]; i++)
			add_part(&ps, 2, MB, 100 + i * 2, 100 + i * 2);
		const SiftCompactGroup *g = sift_compact_plan(ps.d, ps.n, 20 * MB, 0, &ng);

		SIFT_CHECKF(ng == 1 && g[0].n == 16 && g[0].output_bytes == 16 * MB && !g[0].join, "%d disjoint parts", sizes[s]);
		for (int i = 0; ng > 0 && i < g[0].n; i++)
			SIFT_CHECK(g[0].gens[i] <= 16);
		ps.d[0].nbytes = 21 * MB;
		put_bound(ps.d[0].key_hi, 100);
		g = sift_compact_plan(ps.d, ps.n, 20 * MB, 0, &ng);
		SIFT_CHECK(ng == 1 && g[0].n == 15 && g[0].output_bytes == 15 * MB);
		for (int i = 0; i < g[0].n; i++)
			SIFT_CHECK(g[0].gens[i] > 1 && g[0].gens[i] <= 16);
	}
}

/* The parts of a merge as one part of the last level over their keys */
static void
apply(Parts *ps, const SiftCompactGroup *g, uint64 *written)
{
	SiftPartDesc out = {0};
	int			keep = 0;

	out.level = g->keep_level ? 1 : SIFT_MAX_PART_LEVEL;
	out.flags = SIFT_PART_FLAG_BUILT;
	out.part_gen = ++ps->next_gen;
	memset(out.key_lo, 0xff, SIFT_BOUND_BYTES);
	for (int i = 0; i < g->n; i++)
	{
		const SiftPartDesc *d = find_gen(ps, g->gens[i]);

		out.nbytes += d->nbytes;
		if (memcmp(d->key_lo, out.key_lo, SIFT_BOUND_BYTES) < 0)
			memcpy(out.key_lo, d->key_lo, SIFT_BOUND_BYTES);
		if (memcmp(d->key_hi, out.key_hi, SIFT_BOUND_BYTES) > 0)
			memcpy(out.key_hi, d->key_hi, SIFT_BOUND_BYTES);
	}
	out.nrows = out.nbytes / 64;
	*written += out.nbytes;
	for (int i = 0; i < ps->n; i++)
	{
		bool		in = false;

		for (int k = 0; k < g->n; k++)
			in |= ps->d[i].part_gen == g->gens[k];
		if (!in)
			ps->d[keep++] = ps->d[i];
	}
	ps->d[keep++] = out;
	ps->n = keep;
}

static bool
l2_disjoint(const Parts *ps)
{
	for (int i = 0; i < ps->n; i++)
		for (int k = i + 1; k < ps->n; k++)
			if (ps->d[i].level == SIFT_MAX_PART_LEVEL && ps->d[k].level == SIFT_MAX_PART_LEVEL &&
				sift_compact_parts_overlap(&ps->d[i], &ps->d[k]))
				return false;
	return true;
}

/* 4 MB parts of level 1 over the keys of a last level of 512 MB that grows to 2.5 GB: the bytes merges write for each byte the stream brings */
static void
test_stream_write_amp(void)
{
	Parts		ps = {0};
	uint64		brought = 0,
				written = 0,
				every_fanout = 0,
				l2_bytes = 512 * MB;
	int			merges = 0,
				most_l1 = 0;

	add_part(&ps, 2, 512 * MB, 0, 1000000);
	for (int round = 0; round < 512; round++)
	{
		int			l1 = 0;
		const SiftCompactGroup *g;

		add_part(&ps, 1, 4 * MB, (uint32) round * 7 % 1000, 999000 + (uint32) round % 1000);
		brought += 4 * MB;
		if ((round + 1) % SIFT_COMPACT_FANOUT == 0)
		{
			l2_bytes += SIFT_COMPACT_FANOUT * 4 * MB;
			every_fanout += l2_bytes;
		}
		g = planned(&ps);
		if (g != NULL)
		{
			apply(&ps, g, &written);
			merges++;
		}
		for (int i = 0; i < ps.n; i++)
			l1 += ps.d[i].level == 1;
		most_l1 = Max(most_l1, l1);
		SIFT_CHECKF(l2_disjoint(&ps), "round %d left last-level parts that overlap", round);
	}
	printf("stream: %d merges, %.1f bytes written per byte brought (%.1f merging every %d parts), at most %d level-1 parts\n", merges,
		   (double) written / brought, (double) every_fanout / brought, SIFT_COMPACT_FANOUT, most_l1);
	SIFT_CHECKF(written * 3 < every_fanout, "%.1f bytes written per byte brought", (double) written / brought);
	SIFT_CHECK(most_l1 <= SIFT_COMPACT_L1_MAX);
}

/* A chain that folds no part plans as a plan with no chain: its list of generations is empty, and NULL */
static void
test_chain_of_no_fold(void)
{
	Parts		ps;
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	SiftCompactChain chain = {.fold_gens = NULL,.nfold = 0};
	int			ng,
				ng_plain;

	fixture(&ps, 4 * MB);
	(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
	(void) sift_compact_plan(ps.d, ps.n, BUDGET, 0, &ng_plain);
	SIFT_CHECKF(ng == ng_plain, "a chain of no fold plans %d groups, none %d", ng, ng_plain);
}

/* Level-0 parts spread one to a partition crowd nothing, as no partition has two to merge; two in any partition with as many across them do */
static void
test_l0_crowded_needs_a_pair(void)
{
	SiftPartitionEntry e[2 * SIFT_COMPACT_L0_MAX];
	const int	n = lengthof(e);

	memset(e, 0, sizeof(e));
	for (int i = 0; i < n; i++)
		e[i].l0_count = 1;
	SIFT_CHECKF(!sift_compact_l0_crowded(e, n), "%d partitions of one level-0 part each are crowded", n);
	e[n - 1].l0_count = 2;
	SIFT_CHECK(!sift_compact_l0_crowded(e, n));
	for (int i = 0; i < n; i++)
		e[i].l0_count = 2;
	SIFT_CHECK(sift_compact_l0_crowded(e, n));
	SIFT_CHECK(!sift_compact_l0_crowded(e, SIFT_COMPACT_L0_MAX / 2 - 1));
	SIFT_CHECK(sift_compact_l0_crowded(e, SIFT_COMPACT_L0_MAX / 2));
}

static void
test_epoch_host_probes(void)
{
	const SiftCompactCut day = {.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_DAY,.epoch_mult = 1,.time_unit = SIFT_EPOCH_USECS_PER_DAY};
	const int	epochs = 1024;
	SiftPartDesc *parts = palloc0_array(SiftPartDesc, 2 * epochs);
	int			ng;
	SiftCompactGroup *groups;

	for (int i = 0; i < epochs; i++)
	{
		SiftPartDesc *host = &parts[i];
		SiftPartDesc *stray = &parts[i + epochs];

		host->part_gen = i + 1;
		host->level = SIFT_MAX_PART_LEVEL;
		host->nbytes = 16 * MB;
		host->nrows = host->nbytes / 64;
		host->flags = SIFT_PART_FLAG_HAS_TIME0;
		host->time_min[0] = host->time_max[0] = i;
		put_bound(host->key_lo, 10 * i);
		put_bound(host->key_hi, 10 * i + 9);
		*stray = *host;
		stray->part_gen += epochs;
		stray->nbytes = BLCKSZ;
		stray->nrows = 10;
		host->flags |= SIFT_PART_FLAG_BUILT;
	}
	bound_checks = 0;
	groups = sift_compact_plan_rewrites_cut(parts, 2 * epochs, parts, 2 * epochs, BUDGET, &day, &ng);
	SIFT_CHECKF(bound_checks <= 64 * epochs, "epoch host comparisons: %llu", (unsigned long long) bound_checks);
	SIFT_CHECK(ng == epochs);
	for (int i = 0; i < ng; i++)
	{
		SIFT_CHECK(groups[i].n == 2 && groups[i].gens[1] == groups[i].gens[0] + epochs);
		pfree(groups[i].gens);
	}
	pfree(groups);
	pfree(parts);
}

static void
test_epoch_host_selection(void)
{
	const SiftCompactCut day = {.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_DAY,.epoch_mult = 1,.time_unit = SIFT_EPOCH_USECS_PER_DAY};

	for (int trial = 1; trial <= 128; trial++)
	{
		Parts		ps = {0};
		int			expected = -1, ng;
		SiftCompactGroup *groups;

		for (int i = 0; i < 16; i++)
		{
			int			seed = trial * (i + 3) + 17 * i;
			SiftPartDesc *host = add_part(&ps, 2, (64 + seed % 7) * MB, seed % 12, 15 + seed % 10);

			if (seed % 5)
			{
				host->flags |= SIFT_PART_FLAG_HAS_TIME0;
				host->time_min[0] = host->time_max[0] = seed % 3;
			}
			if (seed % 11 == 0)
				host->flags |= SIFT_PART_FLAG_TIME_COLD;
		}
		SiftPartDesc *stray = add_part(&ps, 2, BLCKSZ, 8, 19);

		stray->flags = trial % 4 ? SIFT_PART_FLAG_HAS_TIME0 : 0;
		stray->time_min[0] = stray->time_max[0] = trial % 3;
		for (int i = 0; i < ps.n - 1; i++)
		{
			const SiftPartDesc *host = &ps.d[i];

			if ((host->flags & SIFT_PART_FLAG_TIME_COLD) || host->key_lo[4] > 8 || host->key_hi[4] < 19)
				continue;
			if ((host->flags & stray->flags & SIFT_PART_FLAG_HAS_TIME0) && host->time_min[0] != stray->time_min[0])
				continue;
			if (expected < 0 || host->nbytes < ps.d[expected].nbytes)
				expected = i;
		}
		groups = sift_compact_plan_rewrites_cut(ps.d, ps.n, ps.d, ps.n, BUDGET, &day, &ng);
		SIFT_CHECKF(ng == (expected >= 0), "host count for trial %d", trial);
		for (int i = 0; i < ng; i++)
		{
			SIFT_CHECKF(groups[i].n == 2 && groups[i].gens[0] == expected + 1 && groups[i].gens[1] == stray->part_gen,
						"host selection for trial %d", trial);
			pfree(groups[i].gens);
		}
		pfree(groups);
	}
}

static void
test_strays_fit_budget(void)
{
	Parts		ps = {0};
	const SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	int			ng;
	const SiftCompactGroup *g;

	add_part(&ps, 2, 16 * MB, 0, 999);
	add_part(&ps, 2, BLCKSZ, 10, 19)->flags = 0;
	add_part(&ps, 2, BLCKSZ, 30, 39)->flags = 0;
	g = sift_compact_plan_rewrites_cut(ps.d, ps.n, ps.d, ps.n, 16 * MB + BLCKSZ, &cut, &ng);
	SIFT_CHECK(ng == 1 && g[0].n == 2 && g[0].output_bytes == 16 * MB + BLCKSZ);
}

static void
test_join_stops_at_floor(void)
{
	Parts ps = {0};
	const uint64 bytes = SIFT_COMPACT_FLOOR_BYTES * 3 / 4;
	int ng;

	for (int i = 0; i < 6; i++)
		add_part(&ps, SIFT_MAX_PART_LEVEL, bytes, i * 10, i * 10 + 9);

	const SiftCompactGroup *g = sift_compact_plan(ps.d, ps.n, BUDGET, 0, &ng);

	SIFT_CHECK(ng == 3);
	for (int i = 0; i < ng; i++)
		SIFT_CHECK(g[i].join && g[i].n == 2 && g[i].gens[0] == ps.d[i * 2].part_gen && g[i].gens[1] == ps.d[i * 2 + 1].part_gen);
}

static void
test_autovacuum_dead_gate(void)
{
	Parts ps = {0};
	SiftPartDesc *part = add_part(&ps, 2, 16 * MB, 0, 99);
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	const struct { int dead_pct; uint64 bytes; int cold_groups; int hot_groups; } cases[] = {
		{9, 64 * MB, 0, 0},
		{25, 8 * MB, 0, 1},
		{25, 16 * MB, 1, 1},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		int ng;
		SiftCompactChain chain = {.mode = SIFT_COMPACT_AUTOVACUUM};

		part->nbytes = cases[i].bytes;
		part->ndead = part->nrows * cases[i].dead_pct / 100;
		part->flags |= SIFT_PART_FLAG_TIME_COLD;
		(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
		SIFT_CHECKF(ng == cases[i].cold_groups, "cold automatic vacuum case %d", i);
		(void) sift_compact_plan_cut(ps.d, ps.n, BUDGET, &cut, &ng);
		SIFT_CHECKF(ng == cases[i].hot_groups, "manual vacuum case %d", i);
		part->flags &= ~SIFT_PART_FLAG_TIME_COLD;
		(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
		SIFT_CHECKF(ng == cases[i].hot_groups, "hot automatic vacuum case %d", i);
	}
}

static void
test_autovacuum_cold_overlap(void)
{
	const struct { uint64 bytes; int dead_pct; bool attach; } cases[] = {
		{16 * MB, 0, false},
		{16 * MB, 24, false},
		{16 * MB, 25, true},
		{256 * MB, 25, false},
	};
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);

	for (int i = 0; i < lengthof(cases); i++)
	{
		Parts ps = {0};
		SiftPartDesc *cold = add_part(&ps, 2, cases[i].bytes, 0, 99);
		SiftCompactChain chain = {.mode = SIFT_COMPACT_AUTOVACUUM};
		int ng;

		cold->flags |= SIFT_PART_FLAG_TIME_COLD;
		cold->ndead = cold->nrows * cases[i].dead_pct / 100;
		for (int j = 0; j < SIFT_COMPACT_FANOUT; j++)
			add_part(&ps, 1, 4 * MB, j, 99)->flags |= SIFT_PART_FLAG_TIME_COLD;
		const SiftCompactGroup *g = sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);

		SIFT_CHECKF(ng > 0 && g->keep_level == !cases[i].attach &&
					levels_in(&ps, g, 2) == cases[i].attach, "automatic vacuum cold overlap case %d", i);
	}
}

static void
test_single_dead_l0(void)
{
	Parts ps = {0};
	SiftPartDesc *l0 = add_part(&ps, 0, MB, 0, 99);
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	const SiftCompactMode modes[] = {SIFT_COMPACT_AUTOVACUUM, SIFT_COMPACT_LIGHT, SIFT_COMPACT_BACKGROUND};

	SiftPartDesc *l2 = add_part(&ps, 2, 64 * MB, 0, 99);

	l0->ndead = l0->nrows / 2;
	l2->ndead = l2->nrows / 20;
	SIFT_CHECK(sift_compact_dead_l0(l0, 0.1));
	SIFT_CHECK(sift_compact_dead_due(7, 100, 0.07));
	SIFT_CHECK(!sift_compact_dead_due(6, 100, 0.07));
	SIFT_CHECK(!sift_compact_dead_l0(l2, 0.1));
	for (int i = 0; i < lengthof(modes); i++)
	{
		SiftCompactChain chain = {.mode = modes[i]};
		int ng;
		const SiftCompactGroup *g = sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);

		SIFT_CHECKF(ng == 1 && g->n == 1 && g->gens[0] == l0->part_gen, "single dead L0 in mode %d", modes[i]);
		SIFT_CHECK(ng == 1 && sift_compact_drains_l0(ps.d, ps.n, g, 1, false, 0.1));
		SIFT_CHECK(ng == 1 && !sift_compact_drains_l0(ps.d, ps.n, g, 1, true, 0.1));
	}
	l0->ndead = 0;
	uint64 gen = l0->part_gen;
	SiftCompactGroup group = {.gens = &gen,.n = 1};

	SIFT_CHECK(!sift_compact_dead_l0(l0, 0.1));
	SIFT_CHECK(!sift_compact_drains_l0(ps.d, ps.n, &group, 1, false, 0.1));
	SIFT_CHECK(sift_compact_drains_l0(ps.d, ps.n, &group, SIFT_COMPACT_L0_MAX, false, 0.1));
	gen = l2->part_gen;
	SIFT_CHECK(!sift_compact_drains_l0(ps.d, ps.n, &group, SIFT_COMPACT_L0_MAX, false, 0.1));
}

static void
test_partition_delete_batch(void)
{
	Parts ps = {0};
	SiftPartDesc *dense = add_part(&ps, 2, MB, 0, 99);
	SiftPartDesc *sparse = add_part(&ps, 2, 2 * MB, 100, 199);
	SiftCompactChain chain = {.mode = SIFT_COMPACT_BACKGROUND};
	int ng;

	dense->ndead = dense->nrows / 4;
	sparse->ndead = sparse->nrows / 20;
	const SiftCompactGroup *g = sift_compact_plan_chained(ps.d, ps.n, BUDGET, 0, &chain, &ng);

	SIFT_CHECK(ng == 1 && !g->join && g->n == 1 && g->gens[0] == dense->part_gen);
	chain.rewrite_dead = true;
	g = sift_compact_plan_chained(ps.d, ps.n, BUDGET, 0, &chain, &ng);
	SIFT_CHECK(ng == 1 && !g->join && g->n == 2 && g->gens[1] == sparse->part_gen);
	dense->ndead = 0;
	g = sift_compact_plan_chained(ps.d, ps.n, BUDGET, 0, &chain, &ng);
	SIFT_CHECK(ng == 1 && !g->join && g->n == 1 && g->gens[0] == sparse->part_gen);
}

static void
test_l1_keep_level(void)
{
	Parts ps = {0};
	SiftCompactChain chain = {.mode = SIFT_COMPACT_LIGHT};
	SiftPartDesc *dirty;
	int ng;

	add_part(&ps, 1, 5 * MB, 0, 99);
	add_part(&ps, 1, 6 * MB, 0, 99);
	dirty = add_part(&ps, 1, 7 * MB, 0, 99);
	dirty->ndead = dirty->nrows / 10 + 1;
	add_part(&ps, 2, 12 * MB, 0, 99);
	const SiftCompactGroup *g = sift_compact_plan_chained(ps.d, ps.n, 8 * MB, 0, &chain, &ng);

	SIFT_CHECK(ng == 1 && g->n == 1 && g->keep_level && g->gens[0] == dirty->part_gen);
	dirty->ndead = 0;
	sift_compact_plan_chained(ps.d, ps.n, 8 * MB, 0, &chain, &ng);
	SIFT_CHECK(ng == 0);
}

static void
test_join_output_budget(void)
{
	const int nparts = 4200;
	const uint64 budget = 32 * MB - BLCKSZ;
	SiftPartDesc *parts = palloc0(nparts * sizeof(*parts));
	int ng;
	int joined = 0;

	for (int i = 0; i < nparts; i++)
	{
		parts[i] = (SiftPartDesc) {.part_gen = i + 1,.level = 2,.nbytes = 2048,.flags = SIFT_PART_FLAG_BUILT};
		put_bound(parts[i].key_lo, i);
		put_bound(parts[i].key_hi, i);
	}
	const SiftCompactGroup *g = sift_compact_plan(parts, nparts, budget, 0, &ng);

	SIFT_CHECK(ng > 1);
	for (int i = 0; i < ng; i++)
	{
		SIFT_CHECK(g[i].join && g[i].n > 1);
		SIFT_CHECK(g[i].output_bytes == (uint64) g[i].n * 2 * BLCKSZ && 2 * (g[i].output_bytes + BLCKSZ) <= 64 * MB);
		joined += g[i].n;
	}
	SIFT_CHECK(joined == nparts);
}

static void
test_join_counts_copied_pages(void)
{
	const int nparts = 6;
	const uint64 nbytes = (uint64) SIFT_PAGE_PAYLOAD + 1;
	SiftPartDesc *parts = palloc0(nparts * sizeof(*parts));
	int ng;
	const uint64 one = (UINT64CONST(1) + SIFT_PAYLOAD_PAGES(nbytes)) * BLCKSZ;

	for (int i = 0; i < nparts; i++)
	{
		parts[i] = (SiftPartDesc) {.part_gen = i + 1,.level = 2,.nbytes = nbytes,.flags = SIFT_PART_FLAG_BUILT};
		put_bound(parts[i].key_lo, i);
		put_bound(parts[i].key_hi, i);
	}
	const SiftCompactGroup *g = sift_compact_plan(parts, nparts, 64 * MB, 0, &ng);

	SIFT_CHECK(ng == 1 && g[0].join && g[0].n == nparts && g[0].output_bytes == (uint64) nparts * one);
}

/* Built L2 parts of 2048 bytes, two output pages each, at the edges of the join output budget and of touching keys: where no two join, one small rewrite bounded by input takes them all */
static void
test_join_budget_boundaries(void)
{
	const uint64 one = 2 * BLCKSZ;
	static const struct
	{
		const char *name;
		int			nparts;
		uint64		budget;
		uint32		key_step;
		int			ngroups;
		int			size;
		int			last;
		bool		join;
	}			cases[] = {
		{"output budget exact", 12, 4 * one, 2, 3, 4, 4, true},
		{"output budget one byte short", 12, 4 * one - 1, 2, 4, 3, 3, true},
		{"one remainder part stays out", 13, 4 * one, 2, 3, 4, 4, true},
		{"two remainder parts join", 14, 4 * one, 2, 4, 4, 2, true},
		{"budget of one part rewrites by input", 8, one, 2, 1, 8, 8, false},
		{"touching keys rewrite instead of join", 8, 4 * one, 1, 1, 8, 8, false},
	};

	for (int c = 0; c < lengthof(cases); c++)
	{
		SiftPartDesc *parts = palloc0(cases[c].nparts * sizeof(*parts));
		int			ng,
					joined = 0;

		for (int i = 0; i < cases[c].nparts; i++)
		{
			parts[i] = (SiftPartDesc) {.part_gen = i + 1,.level = 2,.nbytes = 2048,.flags = SIFT_PART_FLAG_BUILT};
			put_bound(parts[i].key_lo, i * cases[c].key_step);
			put_bound(parts[i].key_hi, i * cases[c].key_step + 1);
		}
		const SiftCompactGroup *g = sift_compact_plan(parts, cases[c].nparts, cases[c].budget, 0, &ng);

		SIFT_CHECKF(ng == cases[c].ngroups, "%s: %d groups", cases[c].name, ng);
		for (int i = 0; i < ng; i++)
		{
			SIFT_CHECKF(g[i].join == cases[c].join && g[i].output_bytes == (uint64) g[i].n * one &&
						(g[i].join ? g[i].output_bytes : (uint64) g[i].n * 2048) <= cases[c].budget,
						"%s: group %d joins %d parts into %lu bytes", cases[c].name, i, g[i].n, (unsigned long) g[i].output_bytes);
			SIFT_CHECKF(g[i].n == (i == ng - 1 ? cases[c].last : cases[c].size), "%s: group %d of %d parts", cases[c].name, i, g[i].n);
			for (int k = 0; k < g[i].n; k++)
				SIFT_CHECKF(g[i].gens[k] == (uint64) joined + k + 1, "%s: group %d keeps key order", cases[c].name, i);
			joined += g[i].n;
		}
		pfree(parts);
	}
}

static void
test_small_rewrite_output_budget(void)
{
	for (int n = 3; n <= 4; n++)
	{
		Parts ps = {0};
		int ng;

		for (int i = 0; i < n; i++)
		{
			SiftPartDesc *part = add_part(&ps, 2, 8056, i * 10, i * 10 + 9);

			part->flags = SIFT_PART_FLAG_BUILT;
			part->dv_nblocks = 1;
		}
		const SiftCompactGroup *g = sift_compact_plan(ps.d, ps.n, (uint64) n * BLCKSZ, 0, &ng);

		SIFT_CHECK(ng == 1 && !g->join && g->n == n && g->output_bytes == (uint64) n * 3 * BLCKSZ);
	}
}

static void
check_light_plan(const char *name, const Parts *ps, const SiftCompactCut *cut, const SiftCompactChain *chain, bool due)
{
	SiftPartitionEntry e = {.nparts = ps->n,.flags = chain->nfold > 0 ? SIFT_PARTENTRY_HAS_COL_DELTA : 0};
	uint32 l1 = 0, small = 0;
	bool hot = false;
	int ng;

	for (int i = 0; i < ps->n; i++)
	{
		const SiftPartDesc *d = &ps->d[i];

		e.l0_count += d->level == 0;
		l1 += d->level == 1;
		small += d->level == 1 && sift_part_small(d);
		e.total_bytes += d->nbytes;
		e.total_rows += d->nrows;
		e.total_dead += d->ndead;
		hot |= (d->flags & SIFT_PART_FLAG_TIME_HOT) != 0;
	}
	if (hot)
		e.flags |= SIFT_PARTENTRY_HOT_ACTIVE;
	SiftCompactGroup *groups = sift_compact_plan_chained_cut(ps->d, ps->n, BUDGET, cut, chain, &ng);

	SIFT_CHECKF((ng > 0) == due, "%s: %d groups", name, ng);
	SIFT_CHECKF(ng == 0 || sift_compact_light_maybe(&e, cut, chain->keep_dead), "%s: legacy entry admits the plan", name);
	sift_mf_set_l1_summary(&e, l1, small, hot);
	SIFT_CHECKF(ng == 0 || sift_compact_light_maybe(&e, cut, chain->keep_dead), "%s: summarized entry admits the plan", name);
	for (int i = 0; i < ng; i++)
		pfree(groups[i].gens);
	pfree(groups);
}

static void
test_light_plan_triggers(void)
{
	const SiftCompactCut day = {.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_DAY,.epoch_mult = 1,.time_unit = SIFT_EPOCH_USECS_PER_DAY};
	const SiftCompactCut none = SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
	const struct { const char *name; const SiftCompactCut *cut; int l0; int l0_max; int n; int days[3]; uint64 bytes; bool cold_last; bool due; } cases[] = {
		{"one L0 beside settled parts", &none, 1, SIFT_COMPACT_L0_MAX, 0, {0}, 0, false, false},
		{"one L0 at the compact_l0_max limit", &none, 1, 1, 0, {0}, 0, false, true},
		{"one L1 part across two days", &day, 0, SIFT_COMPACT_L0_MAX, 1, {-1}, 4096, false, true},
		{"one L1 part of one day", &day, 0, SIFT_COMPACT_L0_MAX, 1, {1}, 4096, false, false},
		{"small L1 parts of two days", &day, 0, SIFT_COMPACT_L0_MAX, 2, {1, 2}, 4096, false, false},
		{"small L1 parts of one day", &day, 0, SIFT_COMPACT_L0_MAX, 2, {2, 2}, 4096, false, true},
		{"large L1 parts of three days", &day, 0, SIFT_COMPACT_L0_MAX, 3, {1, 2, 3}, 64 * MB, false, false},
		{"large L1 parts of one day", &day, 0, SIFT_COMPACT_L0_MAX, 3, {1, 1, 1}, 64 * MB, false, true},
		{"small L1 parts without a cut", &none, 0, SIFT_COMPACT_L0_MAX, 2, {1, 2}, 4096, false, true},
		{"small L1 parts of two tiers", &none, 0, SIFT_COMPACT_L0_MAX, 2, {1, 1}, 4096, true, false},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		Parts ps = {0};
		SiftCompactChain chain = {.mode = SIFT_COMPACT_LIGHT};

		sift_limit_eff[SIFT_LIM_compact_l0_max] = cases[i].l0_max;
		add_part(&ps, 2, 64 * MB, 0, 999);
		for (int j = 0; j < cases[i].l0; j++)
			add_part(&ps, 0, 4096, 10 + j, 900 - j);
		for (int j = 0; j < cases[i].n; j++)
		{
			SiftPartDesc *d = add_part(&ps, 1, cases[i].bytes, 10 + j, 900 - j);

			d->flags |= SIFT_PART_FLAG_HAS_TIME0 | (cases[i].cold_last && j == cases[i].n - 1 ? SIFT_PART_FLAG_TIME_COLD : 0);
			d->time_min[0] = cases[i].days[j] < 0 ? 1 : cases[i].days[j];
			d->time_max[0] = cases[i].days[j] < 0 ? 2 : cases[i].days[j];
		}
		check_light_plan(cases[i].name, &ps, cases[i].cut, &chain, cases[i].due);
	}
	sift_limit_eff[SIFT_LIM_compact_l0_max] = SIFT_COMPACT_L0_MAX;
}

static void
test_light_rewrite_triggers(void)
{
	const struct { const char *name; int level; int n; uint64 bytes; bool crowded; bool dead; bool fold; bool aged; bool keep_dead; bool due; } cases[] = {
		{"L0 bytes", 0, 1, SIFT_COMPACT_L0_BYTES, .due = true},
		{"L0 fanout and byte share", 0, SIFT_COMPACT_L0_FANOUT, 4096, .due = true},
		{"L0 pair in a crowded index", 0, 2, 4096, .crowded = true,.due = true},
		{"dead L0 rows", 0, 1, 4096, .dead = true,.due = true},
		{"dead L1 rows", 1, 1, 4096, .dead = true,.due = true},
		{"retained L1 rows", 1, 1, 4096, .dead = true,.keep_dead = true},
		{"long delta chain", 1, 1, 4096, .fold = true,.due = true},
		{"aged L0 part", 0, 1, 4096, .aged = true,.due = true},
	};

	for (int i = 0; i < lengthof(cases); i++)
	{
		Parts ps = {0};
		const SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(10);
		const uint64 fold_gen = 2;
		SiftCompactChain chain = {.mode = SIFT_COMPACT_LIGHT,.l0_crowded = cases[i].crowded,
			.keep_dead = cases[i].keep_dead,.fold_gens = &fold_gen,.nfold = cases[i].fold};

		add_part(&ps, 2, 64 * 1024, 0, 99);
		for (int j = 0; j < cases[i].n; j++)
		{
			SiftPartDesc *d = add_part(&ps, cases[i].level, cases[i].bytes, 200 + j, 299 + j);

			d->ndead = cases[i].dead ? d->nrows : 0;
			if (cases[i].aged)
				d->flags = SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_HAS_TIME0;
		}
		check_light_plan(cases[i].name, &ps, &cut, &chain, cases[i].due);
	}
}

/* Both compact_l1 callers use LIGHT. Deferral of tiered L2 applies to the background L2 plan. */
static void
test_light_excludes_tiered_l2(void)
{
	Parts ps = {0};
	const SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(PG_INT64_MIN);
	SiftPartitionEntry e = {.nparts = SIFT_TIERED_MIN_PARTS,.flags = SIFT_PARTENTRY_L1_SUMMARY,.total_bytes = SIFT_TIERED_MIN_PARTS * MB};
	SiftCompactChain chain = {.mode = SIFT_COMPACT_BACKGROUND};
	int ng;

	for (int i = 0; i < SIFT_TIERED_MIN_PARTS; i++)
		add_part(&ps, 2, MB, i * 10, i * 10 + 9);
	(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
	SIFT_CHECK(ng == 1);
	chain.defer_l2_tiered = true;
	(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
	SIFT_CHECK(ng == 0);
	chain.mode = SIFT_COMPACT_LIGHT;
	check_light_plan("light worker with tiered L2 deferred", &ps, &cut, &chain, false);
	chain.defer_l2_tiered = false;
	check_light_plan("foreground scheduling beside tiered L2", &ps, &cut, &chain, false);
	SIFT_CHECK(!sift_compact_light_maybe(&e, &cut, false));
	e.flags = 0;
	SIFT_CHECK(sift_compact_light_maybe(&e, &cut, false));
}

static void
test_background_rewrite_cost(void)
{
	Parts ps = {0};
	SiftCompactChain chain = {.mode = SIFT_COMPACT_BACKGROUND,.defer_l2_tiered = true};
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	int ng;

	for (int i = 0; i < 16; i++)
		add_part(&ps, 2, 32 * MB, 0, 99)->flags |= SIFT_PART_FLAG_TIME_COLD;
	(void) sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);
	SIFT_CHECKF(ng == 0, "cold groups without granule evidence: %d", ng);
	ps = (Parts) {0};
	add_part(&ps, 2, 16 * MB, 0, 10);
	add_part(&ps, 1, MB, 0, 10);
	for (int i = 1; i < SIFT_COMPACT_FANOUT; i++)
		add_part(&ps, 1, 4 * MB, 100, 120);
	const SiftCompactGroup *g = sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);

	SIFT_CHECKF(ng > 0 && levels_in(&ps, g, 2) == 0, "unrelated L1 bytes paid for L2");
}

static void
test_component_local_promotion(void)
{
	Parts		ps = {0};
	SiftCompactChain chain = {.mode = SIFT_COMPACT_BACKGROUND,.defer_l2_tiered = true};
	SiftCompactCut cut = SIFT_COMPACT_HOT_CUT(0);
	int			ng;

	/* Component A: 2 small L1 overlapping 32 MB L2 (must stay at L1); Component B: 2 L1 overlapping 4 MB L2 (size-balanced -> promotes). */
	add_part(&ps, 2, 32 * MB, 0, 10);
	add_part(&ps, 1, 1 * MB, 1, 5);
	add_part(&ps, 1, 1 * MB, 6, 9);
	add_part(&ps, 2, 4 * MB, 100, 120);
	add_part(&ps, 1, 2 * MB, 101, 110);
	add_part(&ps, 1, 2 * MB, 111, 119);
	const SiftCompactGroup *g = sift_compact_plan_chained_cut(ps.d, ps.n, BUDGET, &cut, &chain, &ng);

	SIFT_CHECKF(ng == 2, "expected 2 groups (1 promoted, 1 keep_level), got %d", ng);
	if (ng == 2)
	{
		SIFT_CHECK(!g[0].keep_level && levels_in(&ps, &g[0], 1) == 2 && levels_in(&ps, &g[0], 2) == 1);
		SIFT_CHECK(g[1].keep_level && levels_in(&ps, &g[1], 1) == 2 && levels_in(&ps, &g[1], 2) == 0);
	}
}

static void
test_tiered_read_amp_score(void)
{
	const int	nc = 14;
	SiftPartDesc parts[14] = {0};
	const SiftPartDesc *cands[14];
	const SiftPartDesc *out[14];
	int			idx[14];
	bool		taken[14] = {0};

	/* 6 parts of 1 MB (saved=5, sum=6 MB -> 0.833/MB) vs 8 parts of 2 MB (saved=7, sum=16 MB -> 0.4375/MB) */
	for (int i = 0; i < 6; i++)
		parts[i] = (SiftPartDesc) {.part_gen = i + 1,.level = 2,.nbytes = 1 * MB,.flags = SIFT_PART_FLAG_BUILT};
	for (int i = 6; i < 14; i++)
		parts[i] = (SiftPartDesc) {.part_gen = i + 1,.level = 2,.nbytes = 8 * MB,.flags = SIFT_PART_FLAG_BUILT};
	for (int i = 0; i < nc; i++)
	{
		cands[i] = &parts[nc - 1 - i];	/* unsorted input */
		idx[i] = nc - 1 - i;
	}
	int			picked = sift_compact_pick_tiered(cands, idx, nc, BUDGET, taken, out);

	SIFT_CHECKF(picked == 6 && out[0]->nbytes == 1 * MB, "expected 6 x 1MB tier, got %d", picked);
}

static void
test_l0_pressure_diagnostics(void)
{
	SiftPartitionEntry single[2] = {
		{.part_id = 1,.l0_count = SIFT_COMPACT_L0_FANOUT,.total_bytes = MB,.nparts = SIFT_COMPACT_L0_FANOUT},
		{.part_id = 2,.l0_count = 0,.total_bytes = MB,.nparts = 1},
	};
	SiftCompactL0Pressure p1 = sift_compact_l0_pressure(single, 2);

	SIFT_CHECK(p1.partition_pressured && !p1.aggregate_crowded && p1.max_part_l0 == SIFT_COMPACT_L0_FANOUT && p1.target_part_id == 0);

	SiftPartitionEntry spread[12] = {0};

	for (int i = 0; i < 12; i++)
		spread[i] = (SiftPartitionEntry) {.part_id = i + 1,.l0_count = 2,.total_bytes = (i + 1) * MB,.nparts = 2};
	SiftCompactL0Pressure p2 = sift_compact_l0_pressure(spread, 12);

	SIFT_CHECK(!p2.partition_pressured && p2.aggregate_crowded && p2.total_l0 == 24 && p2.partitions_with_pair == 12 && p2.target_part_id == 1);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_compact_fanout] = SIFT_COMPACT_FANOUT;
	sift_limit_eff[SIFT_LIM_compact_l0_fanout] = SIFT_COMPACT_L0_FANOUT;
	sift_limit_eff[SIFT_LIM_compact_l0_max] = SIFT_COMPACT_L0_MAX;
	sift_limit_eff[SIFT_LIM_compact_l1_max] = SIFT_COMPACT_L1_MAX;
	test_l0_crowded_needs_a_pair();
	test_join_stops_at_floor();
	test_autovacuum_dead_gate();
	test_autovacuum_cold_overlap();
	test_single_dead_l0();
	test_partition_delete_batch();
	test_join_output_budget();
	test_join_counts_copied_pages();
	test_small_rewrite_output_budget();
	test_join_budget_boundaries();
	test_l1_keep_level();
	test_chain_of_no_fold();
	test_group_share();
	test_gap_between_inputs();
	test_background_rewrite_cost();
	test_l1_overlap_singletons();
	test_l2_overlap_components();
	test_strays_fit_budget();
	test_epoch_host_probes();
	test_epoch_host_selection();
	test_stream_write_amp();
	test_light_plan_triggers();
	test_light_rewrite_triggers();
	test_light_excludes_tiered_l2();
	test_component_local_promotion();
	test_tiered_read_amp_score();
	test_l0_pressure_diagnostics();
	return sift_check_summary();
}
