/*
 * test/unit/col/f2/scope/over_dv.c - the rows a summary names that the snapshot does not see, read for the span asked (col/f2/scope/over_dv.c). A
 * query for the rows whose leaf is NULL takes out of the summary the rows of every part whose leaf holds a value: a read for a wider span reads the
 * parts the narrower one left out (a window of May prepared, sift_f2_scope_prepare_exclusions, then June asked), and a span that starts empty widens to the one asked, not back to the epoch of the summary months. The page the gone rows decode through
 * is theirs: each part keeps the page of its outer reader, so a widening that resets the gone rows frees nothing a part still points to.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/scope/over_dv.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NPART		2
#define NROWS		10
#define NGONE		4

static const int32 part_month[NPART] = {(2025 - 2000) * 12 + 4, (2025 - 2000) * 12 + 5};	/* May and June of 2025 */
static SiftGranuleDesc gdir[NPART];
static SiftZone zones[NPART];
static uint16 gone_rows_at[NGONE] = {1, 3, 5, 7};
static int64 row_time[NROWS];
sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;
static SiftPart part[NPART];
static SiftPartReadPage outer_page;
static SiftF2ScopeCfg cfg;
static int64 kept_time[NPART * NGONE];
static int	nkept;
static int	decoded[NPART];

bool
sift_f2s_snap_cacheable(const SiftF2ScopeParts *p)
{
	return p->snap->snapshot_type == SNAPSHOT_MVCC;
}

const SiftScopeReadMask *
sift_f2s_keys_mask(SiftF2ScopeParts *p, const SiftScopeSpan *span)
{
	SiftScopeReadMask *mask = palloc0(sizeof(*mask));

	mask->n = NPART;
	mask->want = palloc0(sizeof(uint64));
	for (int g = 0; g < NPART; g++)
		if (span->all || (sift_scope_month_start(part_month[g]) < span->hi && span->lo < sift_scope_month_end(part_month[g])))
			mask->want[0] |= UINT64_C(1) << g;
	return mask;
}

bool
sift_rmask_want_span(const SiftScopeReadMask *k, uint32 first, uint32 n)
{
	for (uint32 g = first; g < first + n; g++)
		if (sift_rmask_want(k, g))
			return true;
	return false;
}

void
sift_f2s_prime_slots(SiftF2ScopeParts *p, int first, int end, const SiftScopeReadMask *mask, const SiftF2KeySet *ks, bool gone)
{
}

const SiftDvGran *
sift_f2s_slot_dv(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	return NULL;
}

const SiftGranuleDesc *
sift_f2s_slot_gdir(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	return &gdir[s - p->s];
}

/* The zones of the leaf the query filters: each part holds a value in NGONE of its rows */
bool
sift_f2s_slot_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	s->excl_zones = &zones[s - p->s];
	return true;
}

uint32
sift_f2s_granule_gone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows)
{
	*rows = gone_rows_at;
	return NGONE;
}

uint64
sift_f2s_overlay_cap(const SiftF2ScopeParts *p)
{
	return 1000;
}

bool
sift_f2s_dv_delta_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	return false;
}

SiftF2sSink
sift_f2s_sink_one(SiftScopeCubeAcc *out, const SiftF2ScopeCfg *sc)
{
	sift_scube_init(out, sc->shape);
	return (SiftF2sSink) {.shape = sc->shape,.bin_cut = sc->bin_cut,.one = out};
}

void
sift_f2s_sink_reset(SiftF2sSink *k)
{
	k->one->row_count = 0;
}

void
sift_f2s_decode_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, bool member_only, SiftScopeRows *r)
{
	const int	i = (int) (s - p->s);

	decoded[i]++;
	SIFT_CHECKF(s->part->read_page != NULL && s->part->read_page != &outer_page, "the gone rows decode through a page of their own");
	for (int j = 0; j < NROWS; j++)
		row_time[j] = sift_scope_month_start(part_month[i]) + j;
	r->n = nat;
	r->time = row_time;
	r->excluded = NULL;
}

struct SiftF2ScopeRowSet *
sift_f2s_rowset_new(SiftF2ScopeParts *p, bool owned_only)
{
	nkept = 0;
	return palloc0(sizeof(struct SiftF2ScopeRowSet));
}

void
sift_f2s_rowset_room(struct SiftF2ScopeRowSet *a, uint32 extra)
{
}

void
sift_f2s_rowset_append(struct SiftF2ScopeRowSet *a, const SiftScopeRows *r, uint32 i, uint32 row)
{
	kept_time[nkept++] = r->time[row];
	a->n++;
}

void
sift_f2s_rowset_finish(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a)
{
}

void
sift_f2s_rowset_sink(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k)
{
	int			n = 0;

	for (int i = 0; i < nkept; i++)
		n += sift_scope_span_has(&span, kept_time[i], false);
	k->one->row_count = n == NGONE;
}

static SiftF2ScopeParts *
parts(SiftScopeSpan gone_span)
{
	SiftF2ScopeParts *p = palloc0(sizeof(SiftF2ScopeParts));

	p->s = palloc0(NPART * sizeof(SiftF2ScopeSlot));
	p->n = NPART;
	for (int i = 0; i < NPART; i++)
	{
		part[i].read_page = &outer_page;
		p->s[i] = (SiftF2ScopeSlot) {.part_gen = i + 1,.base = i,.ng = 1,.part = &part[i]};
	}
	p->meta = (const SiftScopeMeta *) &outer_page;
	p->sc = &cfg;
	p->excl_leaf = 0;
	p->need_summary_excl = true;
	p->any_dirty = true;
	p->gone_span = gone_span;
	p->gcx = AllocSetContextCreate(CurrentMemoryContext, "granule", ALLOCSET_SMALL_SIZES);
	p->gone_cx = AllocSetContextCreate(CurrentMemoryContext, "gone", ALLOCSET_SMALL_SIZES);
	memset(decoded, 0, sizeof(decoded));
	return p;
}

int
main(void)
{
	SiftF2ScopeParts *p;
	SiftScopeCubeAcc out;

	for (int i = 0; i < NPART; i++)
	{
		gdir[i].nrows = NROWS;
		zones[i].nnull = NROWS - NGONE;
	}

	p = parts(sift_scope_span_month(part_month[0]));
	SIFT_CHECKF(sift_f2s_gone_cube(p, 1, part_month[0], &out) == SIFT_GONE_ROWS, "May takes out the rows of its part");
	SIFT_CHECKF(decoded[0] == 1 && decoded[1] == 0, "a read for May decodes May only (%d, %d)", decoded[0], decoded[1]);
	SIFT_CHECKF(sift_f2s_gone_cube(p, 1, part_month[1], &out) == SIFT_GONE_ROWS, "June, asked after May, takes out the rows of its part");
	SIFT_CHECKF(decoded[1] == 1, "the read widened to June decodes the part of June (%d)", decoded[1]);
	SIFT_CHECKF(sift_f2s_gone_cube(p, 1, part_month[0], &out) == SIFT_GONE_ROWS, "May, asked again, still takes out the rows of its part");

	p = parts((SiftScopeSpan) {0});
	SIFT_CHECKF(sift_f2s_gone_span_cube(p, 1, (SiftScopeSpan) {0}, &out) == SIFT_GONE_NONE, "an empty span takes out nothing");
	SIFT_CHECKF(sift_f2s_gone_cube(p, 1, part_month[1], &out) == SIFT_GONE_ROWS, "June, after an empty span, takes out the rows of its part");
	SIFT_CHECKF(decoded[0] == 0 && decoded[1] == 1, "an empty span widened to June decodes June only (%d, %d)", decoded[0], decoded[1]);
	{
		SiftF2ScopeCfg sc = {0};
		SnapshotData mvcc = {.snapshot_type = SNAPSHOT_MVCC},
					any = {.snapshot_type = SNAPSHOT_ANY};

		p->sc = &sc;
		p->pair_gen = 1;
		p->snap = &mvcc;
		SIFT_CHECKF(gone_cacheable(p), "the gone rows of an MVCC snapshot are cached");
		p->snap = &any;
		SIFT_CHECKF(!gone_cacheable(p), "the gone rows of SnapshotAny are cached, evicting those of an MVCC snapshot");
	}
	for (int i = 0; i < NPART; i++)
		SIFT_CHECKF(part[i].read_page == &outer_page, "part %d keeps the page of its outer reader, not one freed with the gone rows", i);
	return sift_check_summary();
}
