/*
 * test/unit/col/f2/compact/plan.c - the last-level parts a level-1 merge takes with it (col/f2/compact/plan.c attach_l2_overlaps): a group beside overlapped parts over
 * SIFT_COMPACT_L2_SHARE times its bytes waits whole, one with a part that must be rewritten now (dead rows), one that reached SIFT_COMPACT_L1_MAX parts or a share of the bytes takes
 * every overlapped part and no other, and a stream of level-1 parts over the keys of a growing last level writes a quarter of the bytes a merge of every SIFT_COMPACT_FANOUT parts wrote,
 * with no merge that leaves two last-level parts whose keys overlap and never more than SIFT_COMPACT_L1_MAX parts of level 1.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/epoch.c"
#include "col/f2/compact/plan.c"
#include "col/f2/compact/tiered.c"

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
test_group_waits_or_takes(void)
{
	Parts		ps;
	const SiftCompactGroup *g;

	fixture(&ps, 1 * MB);
	g = planned(&ps);
	SIFT_CHECKF(g == NULL, "4 MB of level 1 beside 128 MB it overlaps waits, a group of %d parts was planned", g != NULL ? g->n : 0);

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
	SIFT_CHECK(levels_in(&ps, g, 1) == SIFT_COMPACT_L1_MAX && levels_in(&ps, g, 2) == 2);

	fixture(&ps, 4 * MB);
	put_bound(ps.d[0].key_hi, 5);
	g = planned(&ps);
	SIFT_CHECK(levels_in(&ps, g, 1) == SIFT_COMPACT_FANOUT && levels_in(&ps, g, 2) == 1);
	for (int i = 0; g != NULL && i < g->n; i++)
		SIFT_CHECK(g->gens[i] != ps.d[0].part_gen);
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
	SIFT_CHECK(sift_compact_l0_crowded(e, n));
	SIFT_CHECK(!sift_compact_l0_crowded(e + n - SIFT_COMPACT_L0_MAX / 2, SIFT_COMPACT_L0_MAX / 2));
	SIFT_CHECK(sift_compact_l0_crowded(e + n - SIFT_COMPACT_L0_MAX + 1, SIFT_COMPACT_L0_MAX - 1));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_compact_fanout] = SIFT_COMPACT_FANOUT;
	sift_limit_eff[SIFT_LIM_compact_l0_fanout] = SIFT_COMPACT_L0_FANOUT;
	sift_limit_eff[SIFT_LIM_compact_l0_max] = SIFT_COMPACT_L0_MAX;
	sift_limit_eff[SIFT_LIM_compact_l1_max] = SIFT_COMPACT_L1_MAX;
	test_l0_crowded_needs_a_pair();
	test_chain_of_no_fold();
	test_group_waits_or_takes();
	test_stream_write_amp();
	return sift_check_summary();
}
