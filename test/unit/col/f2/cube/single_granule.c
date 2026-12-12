/*
 * test/unit/col/f2/cube/single_granule.c - the build of a scope summary (col/f2/cube/build.c, build_end.c) over keys of one granule:
 *   - a pure granule of one member whose rows have a NULL time beside set ones keeps all its rows in the entity months of the member (what a pair edit reads)
 *   - a key of one granule whose excluded rows (SIFT_SMETA_DUAL_EXCL) fall in months its live rows do not stores a month map that names those months
 *   - such a key of an object written before it stored that map (col/f2/cube/topk.c) still names those months, and keeps them where a merge joins it
 *     (col/f2/cube/join.c, join_monthmap)
 *   - the entity months of a pure granule all of whose rows have a time (col/f2/cube/ent_month.c, sift_em_fold_granule) whose cube names no month: a
 *     source that decodes rows folds them by month, one that does not (a refresh remap of such a source) folds the whole cube, never a read of no rows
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
	Gran		g[3];
	uint32		base;
	uint32		ng;
} World;

static void
w_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	const Gran *g = &((World *) arg)->g[((World *) arg)->base + gidx];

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
	const Gran *g = &((World *) arg)->g[((World *) arg)->base + gidx];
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
	SiftScopeRows r = {0};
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
		sift_scube_add_row(all, &r, i, map, NULL);
		if (!r.time_null[i])
		{
			sift_smonth_add_rows(months, w->shape, &r, &i, 1, map, NULL);
			sift_sday_add_rows(days, w->shape, &r, &i, 1, map, NULL);
		}
	}
	*c = (SiftScopeGranCube) {.all = all,.months = months,.days = days};
}

static uint32
w_tail(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	const Gran *g = &((World *) arg)->g[((World *) arg)->base + gidx];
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

static SiftScopePairMap *
pair_map(void)
{
	SiftScopeMemberKey pairs[2] = {{1, 1}, {2, 2}};

	return sift_spm_build(pairs, lengthof(pairs), false);
}

static SiftScopeBuildSpec
spec_of(const World *w, uint32 flags)
{
	return (SiftScopeBuildSpec) {.shape = w->shape,.member_leaf = 0,.time_leaf = 1,.ntopk_rings = 1,.flags = flags,.meta_epoch = 1,.null_filter_leaf = 2};
}

/* The object of part gen over granules [base, base + n) of w */
static void
build_part(World *w, uint32 flags, uint64 gen, uint32 base, uint32 n, StringInfo raw)
{
	SiftScopePairMap *pm = pair_map();
	SiftScopeBuildSpec spec = spec_of(w, flags);
	SiftScopeGranSource src = {w, w_head, w_cube, w_tail, w_rows};
	SiftScopeBuild *b = sift_scope_build_begin(&spec, pm);

	w->base = base;
	initStringInfo(raw);
	sift_scope_build_add_part(b, gen, n);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, raw, NULL);
	w->base = 0;
	sift_spm_free(pm);
}

static void
build(World *w, uint32 flags, StringInfo raw)
{
	build_part(w, flags, 1, 0, w->ng, raw);
}

/* The object as a build before sift_mmap_stored wrote it: key stores no month map */
static void
drop_stored_map(StringInfo raw, int64 key)
{
	SiftScopeMeta m;
	SiftScopeL2Root buf;
	const SiftScopeL2Root *r;
	char	   *at;

	SIFT_CHECK(sift_scope_meta_open(&m, raw->data, raw->len));
	r = sift_scope_l2_find(&m, key, &buf);
	SIFT_CHECK(r != NULL && (r->flags & SIFT_L2_HAS_MONTHMAP));
	at = memmem(raw->data, raw->len, r, sizeof(*r));
	SIFT_CHECK(at != NULL && memmem(at + 1, raw->len - (at + 1 - raw->data), r, sizeof(*r)) == NULL);
	buf = *r;
	buf.flags &= ~SIFT_L2_HAS_MONTHMAP;
	memcpy(at, &buf, sizeof(buf));
	sift_scope_meta_close(&m);
}

static void
check_months(const SiftScopeMeta *m, int64 key, uint32 nmonths, uint32 jul_granule, const char *what)
{
	SiftScopeL2Root buf;
	const SiftScopeL2Root *r = sift_scope_l2_find(m, key, &buf);
	uint32		g[4];

	SIFT_CHECK(r != NULL);
	SIFT_CHECKF(sift_scope_monthmap_nmonths(m, r) == nmonths, "%s: %u months", what, sift_scope_monthmap_nmonths(m, r));
	SIFT_CHECKF(sift_scope_monthmap_granules(m, r, JUL_2025, g, lengthof(g)) == 1 && g[0] == jul_granule, "%s: July in granule %u", what, jul_granule);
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

/*
 * Key 1 of a legacy object (no stored map; live rows in January, excluded rows in July, in its one granule 0) names July; a merge with an object of one
 * more granule of key 1 joins its map, July still in granule 0
 */
static void
legacy_single_granule_map_joins_excluded_months(void)
{
	const uint32 flags = SIFT_SMETA_DUAL_EXCL;
	World		w = {.shape = {.nmeas = 1},.ng = 3};
	SiftScopePairMap *pm = pair_map();
	SiftScopeBuildSpec spec = spec_of(&w, flags);
	SiftScopePartMapEntry parts[2] = {{1, 0, 2}, {2, 2, 1}};
	StringInfoData legacy,
				more,
				out;
	SiftScopeMeta ml,
				mm,
				m;
	SiftScopeMergeSrc src[2];

	fill(&w.g[0], 1, 60, 0, 40);
	fill(&w.g[1], 2, 40, 0, UINT32_MAX);
	fill(&w.g[2], 1, 30, 0, UINT32_MAX);
	build_part(&w, flags, 1, 0, 2, &legacy);
	build_part(&w, flags, 2, 2, 1, &more);
	drop_stored_map(&legacy, 1);
	SIFT_CHECK(sift_scope_meta_open(&ml, legacy.data, legacy.len));
	SIFT_CHECK(sift_scope_meta_open(&mm, more.data, more.len));
	check_months(&ml, 1, 2, 0, "legacy key 1");
	src[0] = (SiftScopeMergeSrc) {&ml, 0};
	src[1] = (SiftScopeMergeSrc) {&mm, 2};
	initStringInfo(&out);
	sift_scope_merge(&(SiftScopeMergeJob) {.spec = &spec,.pm = pm,.parts = parts,.nparts = 2,.src = src,.nsrc = 2}, &out);
	SIFT_CHECK(sift_scope_meta_open(&m, out.data, out.len));
	check_months(&m, 1, 2, 0, "joined key 1");
	sift_scope_meta_close(&m);
	sift_scope_meta_close(&mm);
	sift_scope_meta_close(&ml);
	pfree(out.data);
	pfree(more.data);
	pfree(legacy.data);
	sift_spm_free(pm);
}

static void
append_out(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
}

/* The entity months src folds granule 0 of w into, whose cube names no month: true when it read rows; *nentries, the entries the months hold */
static bool
fold_monthless(World *w, SiftScopeGranSource src, uint32 *nentries)
{
	SiftScopeGranHead h;
	SiftScopeGranCube gc;
	SiftEntityMonthAcc *em = sift_em_begin(CurrentMemoryContext, w->shape, NULL, 1 << 20, 0);
	StringInfoData out;
	bool		by_rows;

	w_head(w, 0, &h);
	w_cube(w, 0, &gc);
	gc.months = NULL;
	by_rows = sift_em_fold_granule(em, &src, 0, &h, &gc, true, 0);
	initStringInfo(&out);
	SIFT_CHECK(sift_em_finish(em, &(SiftScopeWrite) {.append = append_out,.arg = &out}));
	*nentries = sift_em_nentries(&(SiftScopeSection) {.p = out.data,.len = (uint64) out.len});
	pfree(out.data);
	return by_rows;
}

static void
fold_monthless_granule(void)
{
	World		w = {.shape = {.nmeas = 1},.ng = 1};
	uint32		n;

	fill(&w.g[0], 1, 50, 0, UINT32_MAX);
	SIFT_CHECKF(fold_monthless(&w, (SiftScopeGranSource) {&w, w_head, w_cube, w_tail, w_rows}, &n) && n == 1, "a source of rows folds them: %u months", n);
	SIFT_CHECKF(!fold_monthless(&w, (SiftScopeGranSource) {&w, w_head, w_cube, w_tail, NULL}, &n) && n == 1,
				"a source without rows folds the whole cube: %u entries", n);
}

static void
stored_l0(bool partial)
{
	World		w = {.shape = {.nmeas = 1},.ng = 1};
	SiftScopeMemberKey pairs[] = {{1, 1}, {1, 2}};
	SiftScopePairMap *pm = sift_spm_build(pairs, lengthof(pairs), false);
	SiftScopeBuildSpec spec = spec_of(&w, 0);
	SiftScopeGranSource src = {&w, w_head, w_cube, w_tail, w_rows};
	SiftScopeBuild *b;
	StringInfoData raw;
	SiftScopeMeta m;
	SiftScopeL2Root buf;
	const SiftScopeL2Root *root;
	SiftScopeGranRef refs[lengthof(pairs)];
	SiftScopeCubeAcc cube;
	SiftScopeNewest ring[SIFT_SCOPE_TOPK_CAP];
	const uint32 count = partial ? SIFT_SCOPE_MIN_SLICE_ROWS : 60;

	fill(&w.g[0], 1, 60, 0, count);
	spec.topk = 3;
	spec.row_filter = partial;
	spec.store_l0 = true;
	b = sift_scope_build_begin(&spec, pm);
	initStringInfo(&raw);
	sift_scope_build_add_part(b, 1, 1);
	sift_scope_build_pass2(b, &src);
	sift_scope_build_end(b, &raw, NULL);
	SIFT_CHECK(sift_scope_meta_open(&m, raw.data, raw.len));
	SIFT_CHECK(m.hdr.topk == 3);
	for (uint32 i = 0; i < lengthof(pairs); i++)
	{
		root = sift_scope_l2_find(&m, pairs[i].key, &buf);
		SIFT_CHECK(root != NULL);
		SIFT_CHECK(sift_scope_key_refs(&m, root, &refs[i]) == 1 && SIFT_SCOPE_REF_SLICED(refs[i].slice_id));
		SIFT_CHECK(sift_scope_slice_cube(&m, refs[i].slice_id, &cube));
		SIFT_CHECK(cube.row_count == count && cube.leaf[0].sum == count * (count + 1) / 2);
		SIFT_CHECK(sift_scope_topk_get(&m, root, ring) == 3);
		sift_scube_free(&cube);
	}
	SIFT_CHECK(refs[0].slice_id != refs[1].slice_id);
	sift_scope_meta_close(&m);
	pfree(raw.data);
	sift_spm_free(pm);
}

int
main(void)
{
	stored_l0(false);
	stored_l0(true);
	fold_monthless_granule();
	entity_months_keep_null_time();
	excluded_months_in_single_granule_map();
	legacy_single_granule_map_joins_excluded_months();
	return sift_check_summary();
}
