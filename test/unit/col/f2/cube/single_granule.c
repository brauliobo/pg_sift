/*
 * test/unit/col/f2/cube/single_granule.c - the build of a scope summary (col/f2/cube/build.c, build_end.c) over keys of one granule:
 *   - a pure granule of one member whose rows have a NULL time beside set ones keeps all its rows in the entity months of the member (what a pair edit reads)
 *   - a key of one granule whose excluded rows (SIFT_SMETA_DUAL_EXCL) fall in months its live rows do not stores a month map that names those months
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

#define MAXROWS		128
#define JAN_2025	((2025 - 2000) * 12)
#define JUL_2025	(JAN_2025 + 6)
#define DAY_USEC	INT64CONST(86400000000)

typedef struct Gran
{
	uint32		n;
	int64		member[MAXROWS];
	int64		time[MAXROWS];
	uint8		time_null[MAXROWS];
	int64		meas[MAXROWS];
	uint8		excluded[MAXROWS];
} Gran;

typedef struct World
{
	SiftScopeShape shape;
	Gran		g[2];
	uint32		ng;
} World;

static void
w_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const Gran *g = &((World *) arg)->g[gidx];

	memset(h, 0, sizeof(*h));
	h->nrows = g->n;
	h->member = (SiftScopeZone) {.min = g->member[0],.max = g->member[g->n - 1],.has_min_max = true};
	h->time.has_min_max = true;
	h->time.min = PG_INT64_MAX;
	h->time.max = PG_INT64_MIN;
	h->has_filter_zone = true;
	for (uint32 r = 0; r < g->n; r++)
	{
		h->filter.nnull += !g->excluded[r];
		h->time.nnull += g->time_null[r];
		if (!g->time_null[r])
		{
			h->time.min = Min(h->time.min, g->time[r]);
			h->time.max = Max(h->time.max, g->time[r]);
		}
	}
}

static void
w_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	const Gran *g = &((World *) arg)->g[gidx];
	const bool	want_filter = r->want_filter;

	memset(r, 0, sizeof(*r));
	r->n = g->n;
	r->member = g->member;
	r->time = g->time;
	r->time_null = g->time_null;
	r->meas[0] = g->meas;
	r->want_filter = want_filter;
	r->excluded = want_filter ? g->excluded : NULL;
	*map = NULL;
}

static void
w_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	World	   *w = arg;
	SiftScopeRows r;
	const SiftScopeDictMap *map;
	SiftScopeCubeAcc *all = palloc0(sizeof(*all));
	SiftScopeMonthTable *months = palloc0(sizeof(*months));
	SiftScopeDayTable *days = palloc0(sizeof(*days));

	w_rows(arg, gidx, &r, &map);
	sift_scube_init(all, w->shape);
	sift_smonth_init(months);
	sift_sday_init(days);
	for (uint32 i = 0; i < r.n; i++)
	{
		sift_scube_add_row(all, &r, i, map);
		if (!r.time_null[i])
		{
			sift_smonth_add_rows(months, w->shape, &r, &i, 1, map);
			sift_sday_add_rows(days, w->shape, &r, &i, 1, map);
		}
	}
	*c = (SiftScopeGranCube) {.all = all,.months = months,.days = days};
}

static uint32
w_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	const Gran *g = &((World *) arg)->g[gidx];
	uint32		n = 0;

	for (uint32 i = 0; ring == 0 && i < g->n && n < max; i++)
		if (!g->time_null[i])
			out[n++] = (SiftScopeTail) {g->time[i], (uint16) i};
	return n;
}

static void
fill(Gran *g, int64 member, uint32 n, uint32 null_every, uint32 excl_from)
{
	g->n = n;
	for (uint32 r = 0; r < n; r++)
	{
		g->member[r] = member;
		g->excluded[r] = r >= excl_from;
		g->time[r] = sift_scope_month_start(g->excluded[r] ? JUL_2025 : JAN_2025) + (int64) (r % 20) * DAY_USEC;
		g->time_null[r] = null_every > 0 && r % null_every == 0;
		g->meas[r] = (int64) r + 1;
	}
}

static void
build(World *w, uint32 flags, StringInfo raw)
{
	SiftScopeMemberKey pairs[2] = {{1, 1}, {2, 2}};
	SiftScopePairMap *pm = sift_spm_build(pairs, lengthof(pairs), false);
	SiftScopeBuildSpec spec = {.shape = w->shape,.member_leaf = 0,.time_leaf = 1,.ntopk_rings = 1,.flags = flags,.meta_epoch = 1,.null_filter_leaf = 2};
	SiftScopeGranSource src = {w, w_head, w_cube, w_tail, w_rows};
	SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

	initStringInfo(raw);
	sift_scope_build_add_part(b, 1, w->ng);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, raw, NULL);
	sift_spm_free(pm);
}

/* Member 1 alone in granule 0, a third of its rows without a time: its entity months hold all 90 rows */
static void
entity_months_keep_null_time(void)
{
	World		w = {.shape = {.nmeas = 1},.ng = 2};
	StringInfoData raw;
	SiftScopeMeta m;
	SiftScopeCubeAcc c;

	fill(&w.g[0], 1, 90, 3, UINT32_MAX);
	fill(&w.g[1], 2, 40, 0, UINT32_MAX);
	build(&w, SIFT_SMETA_ENTITY_MONTH, &raw);
	SIFT_CHECK(sift_scope_meta_open(&m, raw.data, raw.len));
	SIFT_CHECK(sift_scope_entity_month_cube(&m, 1, SIFT_SCOPE_NO_MONTH, 0, true, true, w.shape, &c));
	SIFT_CHECKF(c.row_count == 90 && c.leaf[0].sum == 90 * 91 / 2, "member 1 entity months: %llu rows, sum %lld",
				(unsigned long long) c.row_count, (long long) c.leaf[0].sum);
	sift_scube_free(&c);
	sift_scope_meta_close(&m);
	pfree(raw.data);
}

/* Key 1 is one granule: live rows in January, excluded rows in July only; its month map names both months, July by its one granule */
static void
excluded_months_in_single_granule_map(void)
{
	World		w = {.shape = {.nmeas = 1},.ng = 2};
	StringInfoData raw;
	SiftScopeMeta m;
	SiftScopeL2Root buf;
	const SiftScopeL2Root *r;
	uint32		g[4];

	fill(&w.g[0], 1, 60, 0, 40);
	fill(&w.g[1], 2, 40, 0, UINT32_MAX);
	build(&w, SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_ENTITY_MONTH, &raw);
	SIFT_CHECK(sift_scope_meta_open(&m, raw.data, raw.len));
	r = sift_scope_l2_find(&m, 1, &buf);
	SIFT_CHECK(r != NULL && r->l1_count == 1);
	SIFT_CHECKF(r->flags & SIFT_L2_HAS_MONTHMAP, "key 1 stores its month map (flags %x)", r->flags);
	SIFT_CHECKF(sift_scope_monthmap_nmonths(&m, r) == 2, "key 1 map months: %u", sift_scope_monthmap_nmonths(&m, r));
	SIFT_CHECK(sift_scope_monthmap_granules(&m, r, JUL_2025, g, lengthof(g)) == 1 && g[0] == 0);
	SIFT_CHECK(sift_scope_monthmap_granules(&m, r, JAN_2025, g, lengthof(g)) == 1 && g[0] == 0);
	r = sift_scope_l2_find(&m, 2, &buf);
	SIFT_CHECKF(r != NULL && !(r->flags & SIFT_L2_HAS_MONTHMAP) && sift_scope_monthmap_nmonths(&m, r) == 1, "key 2 reads its months from its cells (flags %x)", r->flags);
	sift_scope_meta_close(&m);
	pfree(raw.data);
}

int
main(void)
{
	entity_months_keep_null_time();
	excluded_months_in_single_granule_map();
	return sift_check_summary();
}
