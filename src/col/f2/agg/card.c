/*
 * col/f2/agg/card.c - SiftCardStatsView of an index of format major 2 (agg/cost/card_est.h), folded from what its parts already hold: the partition directory of the plan snapshot, the
 * column statistics (SEC_COL_STATS) and the zones (SEC_ZONES) of the largest SIFT_AGG_CARD_PARTS parts. The view is built once for a manifest version and kept with the snapshot, so a plan
 * after the first reads nothing; a part that was not read leaves the facts that need every part (the range of a leaf, the documents that hold a key) unclaimed.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "utils/memutils.h"

#include "col/am.h"
#include "core/memtrack.h"
#include "col/f2/stats.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/cache.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/store/store.h"
#include "col/granule/granule.h"

#define SIFT_AGG_CARD_PARTS	16

typedef struct CardPart
{
	int			pi;
	const SiftPartDesc *d;
	uint64		part_id;
	SiftPart   *part;
	SiftGranuleDesc *dir;
	SiftColStats cs;
	bool		has_cs;
	const SiftVariantExcSummary *exc;	/* the granules and leaves that keep values apart (SEC_VARIANT_EXC), NULL: none */
	uint32		nexc;
	const int16 *phys;			/* the column of the part that holds each leaf (sift_f2_store_part_phys), NULL: the part's columns are the leaves */
	uint32		ng;
	int			seq;			/* the place of the part in the manifest */
} CardPart;

static void
card_swap(CardPart *a, CardPart *b)
{
	CardPart	t = *a;

	*a = *b;
	*b = t;
}

typedef struct CardSample
{
	int			part;			/* of the chosen parts */
	uint32		g;
} CardSample;

/* The order of the chosen parts: the most rows first, the earlier of the manifest first among equals */
static bool
ranks_before(const CardPart *a, const CardPart *b)
{
	return a->d->nrows != b->d->nrows ? a->d->nrows > b->d->nrows : a->seq < b->seq;
}

static int
by_rank(const void *x, const void *y)
{
	return ranks_before(x, y) ? -1 : ranks_before(y, x) ? 1 : 0;
}

/* out[0 .. n) as a heap whose root is the part that ranks last of those kept: a part ranking before it takes its place */
static void
heap_down(CardPart *out, int n, int i)
{
	for (;;)
	{
		int			l = 2 * i + 1,
					last = i;

		if (l < n && ranks_before(&out[last], &out[l]))
			last = l;
		if (l + 1 < n && ranks_before(&out[last], &out[l + 1]))
			last = l + 1;
		if (last == i)
			return;
		card_swap(&out[i], &out[last]);
		i = last;
	}
}

static int
choose_parts(Relation index, const SiftF2Store *store, const SiftPlanSnapshot *plan, CardPart *out, bool *all, uint64 *read_rows)
{
	int			n = 0,
				total = 0;

	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			CardPart	c = {.pi = i,.d = &plan->partlists[i].parts[j],.part_id = plan->partitions[i].part_id,.seq = total++};

			if (n < SIFT_AGG_CARD_PARTS)
			{
				out[n++] = c;
				if (n == SIFT_AGG_CARD_PARTS)
					for (int k = n / 2 - 1; k >= 0; k--)
						heap_down(out, n, k);
			}
			else if (ranks_before(&c, &out[0]))
			{
				out[0] = c;
				heap_down(out, n, 0);
			}
		}
	qsort(out, n, sizeof(CardPart), by_rank);
	*all = n == total;
	*read_rows = 0;
	for (int k = 0; k < n; k++)
	{
		CardPart   *p = &out[k];

		p->part = sift_part_open_desc(index, p->d, (uint32) p->part_id);
		p->ng = p->part->hdr.ngranules;
		p->dir = sift_part_granule_dir(index, p->part);
		p->phys = store != NULL ? sift_f2_store_part_phys(store, store->host->build_col_map(store, index, p->part, CurrentMemoryContext), CurrentMemoryContext) : NULL;
		*read_rows += p->d->nrows;
	}
	for (int k = 0; k < n; k++)
	{
		uint64		len;
		void	   *blob = sift_part_read_section(index, out[k].part, SEC_COL_STATS, &len);

		out[k].has_cs = blob != NULL && sift_col_stats_open(blob, len, out[k].part->hdr.ncols, out[k].ng, &out[k].cs) == NULL;
		out[k].exc = sift_part_read_section(index, out[k].part, SEC_VARIANT_EXC, &len);
		out[k].nexc = out[k].exc != NULL ? len / sizeof(SiftVariantExcSummary) : 0;
	}
	return n;
}

/* The column of the part that holds the leaf, -1 when the part was written before the leaf was added */
static int
part_col(const CardPart *p, int leaf)
{
	return p->phys != NULL ? p->phys[leaf] : leaf;
}

/* The leaf a column of the part holds, -1: none */
static int
col_leaf(const CardPart *p, int ncols, int col)
{
	for (int leaf = 0; leaf < ncols; leaf++)
		if (part_col(p, leaf) == col)
			return leaf;
	return -1;
}

/*
 * The values of each leaf a sampled granule keeps apart in a chunk that overflowed (a value of another JSON type, not a JSON null, which the chunk holds as a kind): the rows a scan reads again
 * from the heap. Only the header of a sampled granule that keeps exceptions is read
 */
static void
sample_unheld(Relation index, const CardPart *parts, const CardSample *at, uint32 nsample, int ncols, uint64 *unheld)
{
	for (uint32 s = 0; s < nsample; s++)
	{
		const CardPart *p = &parts[at[s].part];
		SiftLazyGranule lg;
		SiftGranuleView v;
		bool		open = false;

		for (uint32 i = 0; i < p->nexc; i++)
		{
			const SiftVariantExcSummary *e = &p->exc[i];
			const int	leaf = e->granule == at[s].g ? col_leaf(p, ncols, e->col) : -1;

			if (leaf < 0)
				continue;
			if (!open)
			{
				sift_lazy_granule_open_desc(index, p->part, e->granule, &p->dir[e->granule], &lg);
				v = sift_granule_open_part(index, p->part, lg.rec, lg.gd.data_len, &lg.gd);
				open = true;
			}
			unheld[leaf] += (v.hdr->chunks[e->col + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) ? e->n_entries : 0;
		}
	}
}

static SiftZone *
part_zones(Relation index, const CardPart *p, int leaf)
{
	const SiftSecDirEntry *zs = sift_part_section(p->part, SEC_ZONES);
	const int	col = part_col(p, leaf);
	SiftZone   *z;

	if (col < 0 || zs == NULL || zs->len != (uint64) p->part->hdr.ncols * p->ng * sizeof(SiftZone))
		return NULL;
	z = palloc(p->ng * sizeof(SiftZone));
	sift_part_read_section_bytes(index, p->part, zs, (uint64) col * p->ng * sizeof(SiftZone), (uint64) p->ng * sizeof(SiftZone), z);
	return z;
}

static SiftCardZone
card_zone(const SiftZone *z)
{
	if (!sift_zone_has_int_range(z))
		return (SiftCardZone) {.min = INT64_MIN,.max = INT64_MAX,.nnull = z->nnull};
	return (SiftCardZone) {.min = z->min,.max = z->max,.nnull = z->nnull,
	.flags = (z->flags & SIFT_ZONE_KEY_ALL_ABSENT ? SIFT_CZONE_KEY_NONE : 0) | (z->flags & SIFT_ZONE_KEY_ALL_PRESENT ? SIFT_CZONE_KEY_ALL : 0)};
}

typedef struct LeafFold
{
	SiftCardZone *z;			/* the zones of every granule of the chosen parts, in order */
	uint32	   *nrows;
	uint32		n;
	bool		ints;			/* every zone has a range */
	bool		zones;			/* every chosen part keeps zones */
	uint64		key_rows;
	bool		key_known;
} LeafFold;

static void
fold_leaf(Relation index, const CardPart *parts, int nparts, int leaf, LeafFold *lf, SiftF2ZoneFold *zf)
{
	lf->ints = lf->zones = lf->key_known = true;
	lf->n = 0;
	lf->key_rows = 0;
	for (int k = 0; k < nparts; k++)
	{
		const SiftZone *z = part_zones(index, &parts[k], leaf);

		if (z == NULL)
		{
			lf->zones = false;
			continue;
		}
		for (uint32 g = 0; g < parts[k].ng; g++)
		{
			const uint32 nr = parts[k].dir[g].nrows;

			lf->z[lf->n] = card_zone(&z[g]);
			lf->nrows[lf->n++] = nr;
			lf->ints &= sift_zone_has_int_range(&z[g]) || z[g].nnull >= nr;
			if (!sift_zone_has_int_range(&z[g]))
				zf->rows += nr, zf->null_rows += Min(z[g].nnull, nr);
			else
				sift_f2_zone_fold_add(zf, &lf->z[lf->n - 1], nr);
			if (z[g].flags & SIFT_ZONE_KEY_ALL_PRESENT)
				lf->key_rows += nr;
			else
				lf->key_known &= (z[g].flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0;
		}
		pfree((SiftZone *) z);
	}
}

static void
fill_ndv(SiftColCardStats *cs, const CardPart *parts, int nparts, int leaf, uint64 read_rows, uint64 total_rows)
{
	double		max_ndv = 0,
				sum_ndv = 0;
	uint64		bytes = 0,
				nulls = 0;

	for (int k = 0; k < nparts; k++)
	{
		const int	col = part_col(&parts[k], leaf);
		SiftPartColStat st;

		if (!parts[k].has_cs || col < 0)
			return;
		st = sift_col_stats_get(&parts[k].cs, col);
		max_ndv = Max(max_ndv, st.est_ndv);
		sum_ndv += st.est_ndv;
		bytes += st.total_bytes;
		nulls += sift_col_stats_nulls(&parts[k].cs, col);
	}
	cs->flags |= SIFT_CSTAT_HAS_NDV;
	cs->ndv_est = sift_f2_ndv_union(max_ndv, sum_ndv, (double) read_rows, (double) total_rows);
	cs->avg_comp_bytes_row = read_rows > 0 ? (double) bytes / read_rows : 0;
	cs->null_rows = Min((uint64) ((double) nulls * total_rows / Max(read_rows, 1)), total_rows);
}

static void
fill_leaf(SiftColCardStats *cs, const LeafFold *lf, const SiftF2ZoneFold *zf, bool all_parts, uint64 total_rows, SiftF2Step *scratch)
{
	cs->total_rows = total_rows;
	if (lf->zones && all_parts)
	{
		cs->null_rows = zf->null_rows;
		if (lf->ints && zf->any)
		{
			cs->flags |= SIFT_CSTAT_HAS_RANGE;
			cs->min_i64 = zf->min;
			cs->max_i64 = zf->max;
		}
		if (lf->key_known)
		{
			cs->flags |= SIFT_CSTAT_HAS_KEY_PRESENT;
			cs->key_present_rows = lf->key_rows;
		}
	}
	if (lf->zones && lf->ints && zf->any)
	{
		sift_f2_zone_shape(lf->z, lf->nrows, lf->n, zf->min, zf->max, &cs->zone_overlap_ratio, &cs->zone_monotonicity);
		if (all_parts && sift_f2_zone_hist(lf->z, lf->nrows, lf->n, zf->min, zf->max, cs->hist_bounds, scratch) > 0)
		{
			cs->flags |= SIFT_CSTAT_HAS_HIST;
			cs->n_hist = SIFT_CARD_HIST_BUCKETS;
		}
	}
	cs->avg_dec_bytes_row = Max(8.0, cs->avg_comp_bytes_row);
}

static Size
view_size(uint32 ncols, uint32 nparts, uint32 nsample)
{
	return MAXALIGN(sizeof(SiftCardStatsView)) + MAXALIGN(ncols * sizeof(SiftColCardStats)) + MAXALIGN(nparts * sizeof(SiftCardPartition)) +
		MAXALIGN(nsample * sizeof(SiftSampleGranule)) + MAXALIGN((Size) ncols * nsample * sizeof(SiftCardZone));
}

/* The scope roots of the summary the backend holds for the first scope (its keys ascending, as the roots are), and the sum of their rows once for every estimate that asks for the mean root */
static void
fold_scope(SiftCardStatsView *v, Relation index, const SiftPlanSnapshot *plan)
{
	const SiftScopeMeta *m = sift_f2_scope_cache_peek(index, plan, 0);
	SiftCardScopeRoot *roots;

	if (m == NULL || m->hdr.nkeys == 0)
		return;
	/* check-memory: allow one root of the summary the cache already holds, whose roots array is as long */
	roots = MemoryContextAlloc(plan->cx, m->hdr.nkeys * sizeof(SiftCardScopeRoot));
	for (uint32 i = 0; i < m->hdr.nkeys; i++)
	{
		roots[i] = (SiftCardScopeRoot) {.key = m->roots[i].scope_key,.nrows = m->roots[i].row_count};
		v->scope_total_rows += m->roots[i].row_count;
	}
	v->scope = roots;
	v->n_scope = m->hdr.nkeys;
}

/* what the parts of the index take that a scan of columns reads: the cubes of the pre-aggregates are read by the scans that answer from them only */
static uint64
column_bytes(const SiftPlanSnapshot *plan, const CardPart *chosen, int nchosen)
{
	double		cubes = 0,
				bytes = 0;

	for (int k = 0; k < nchosen; k++)
	{
		const SiftSecDirEntry *cube = sift_part_section(chosen[k].part, SEC_PREAGG);

		cubes += cube != NULL ? (double) cube->len : 0;
		bytes += (double) chosen[k].d->nbytes;
	}
	return bytes > 0 ? (uint64) ((double) plan->total_bytes * (1.0 - Min(cubes / bytes, 1.0))) : plan->total_bytes;
}

/* What the statistics are folded over: the leaves of the relation, whether its partitions are ranges of a time column, and whether it keeps scope summaries */
typedef struct CardRel
{
	int			ncols;
	bool		timed;
	bool		scoped;
	const SiftF2Store *store;	/* of a sift_table, whose parts may hold fewer or other columns than its leaves; NULL for an index */
} CardRel;

static SiftCardStatsView *
build_view(Relation index, const CardRel *f, const SiftPlanSnapshot *plan)
{
	/* MEM[MEM-COL-30]: transient card view work ctx (small sizes; the zones of each leaf are freed as they are folded; the view itself lives in plan->cx) */
	MemoryContext work = AllocSetContextCreateInternal(CurrentMemoryContext, "sift card view", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, SIFT_MEM_MAX_BLOCK);
	MemoryContext old = MemoryContextSwitchTo(work);
	const uint64 live = plan->total_rows - plan->total_dead;
	CardPart	chosen[SIFT_AGG_CARD_PARTS];
	bool		all_parts;
	uint64		read_rows;
	const int	nchosen = choose_parts(index, f->store, plan, chosen, &all_parts, &read_rows);
	uint64		granules = 0;
	uint32		stride,
				nsample = 0;
	CardSample *at;
	LeafFold	lf;
	SiftCardStatsView *v;
	Size		off;
	char	   *base;
	SiftF2Step *scratch;
	uint64	   *unheld;

	for (int k = 0; k < nchosen; k++)
		granules += chosen[k].ng;
	stride = sift_f2_sample_stride(granules, SIFT_CARD_SAMPLE_GRANULES);
	nsample = (uint32) ((granules + stride - 1) / stride);
	at = palloc(Max(nsample, 1) * sizeof(CardSample));
	for (uint32 s = 0, k = 0, g0 = 0; s < nsample; s++)
	{
		const uint64 want = (uint64) s * stride;

		while (want >= g0 + chosen[k].ng)
			g0 += chosen[k++].ng;
		at[s] = (CardSample) {.part = (int) k,.g = (uint32) (want - g0)};
	}
	unheld = palloc0(Max(f->ncols, 1) * sizeof(uint64));
	sample_unheld(index, chosen, at, nsample, f->ncols, unheld);
	lf.z = palloc(Max(granules, 1) * sizeof(SiftCardZone));
	lf.nrows = palloc(Max(granules, 1) * sizeof(uint32));
	scratch = palloc(Max(granules, 1) * 2 * sizeof(SiftF2Step));
	MemoryContextSwitchTo(plan->cx);
	base = palloc0(view_size(f->ncols, plan->npartitions, nsample));
	MemoryContextSwitchTo(work);
	v = (SiftCardStatsView *) base;
	off = MAXALIGN(sizeof(SiftCardStatsView));
	v->cols = (SiftColCardStats *) (base + off);
	off += MAXALIGN(f->ncols * sizeof(SiftColCardStats));
	v->parts = (SiftCardPartition *) (base + off);
	off += MAXALIGN(plan->npartitions * sizeof(SiftCardPartition));
	v->sample = (SiftSampleGranule *) (base + off);
	off += MAXALIGN(nsample * sizeof(SiftSampleGranule));
	v->sample_zones = (SiftCardZone *) (base + off);
	v->total_live_rows = live;
	v->total_granules = granules;
	v->total_bytes = column_bytes(plan, chosen, nchosen);
	v->ncols = f->ncols;
	v->nparts = plan->npartitions;
	for (int i = 0; i < plan->npartitions; i++)
		v->nfiles += plan->partlists[i].nparts;
	v->n_sample = nsample;
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const bool	timed = f->timed;

		((SiftCardPartition *) v->parts)[i] = (SiftCardPartition) {.rows = e->total_rows - e->total_dead,
		.lo = timed ? e->time_min[0] : INT64_MIN,.hi = timed ? e->time_max[0] : INT64_MAX};
		v->has_l0 |= e->l0_slab_blk != InvalidBlockNumber;
	}
	for (uint32 s = 0; s < nsample; s++)
		((SiftSampleGranule *) v->sample)[s] = (SiftSampleGranule) {.part_idx = chosen[at[s].part].pi,.nrows = chosen[at[s].part].dir[at[s].g].nrows,
		.tid_min = chosen[at[s].part].dir[at[s].g].tid_min,.tid_max = chosen[at[s].part].dir[at[s].g].tid_max,.weight = (float4) ((double) stride * (double) live / Max((double) read_rows, 1.0))};
	for (int c = 0; c < f->ncols; c++)
	{
		SiftColCardStats *cs = &((SiftColCardStats *) v->cols)[c];
		SiftF2ZoneFold zf = {0};

		cs->col = (uint16) c;
		fold_leaf(index, chosen, nchosen, c, &lf, &zf);
		fill_ndv(cs, chosen, nchosen, c, read_rows, live);
		fill_leaf(cs, &lf, &zf, all_parts, live, scratch);
		cs->unheld_rows = (uint64) ((double) unheld[c] * stride * live / Max((double) read_rows, 1.0));
		for (uint32 s = 0; s < nsample; s++)
			((SiftCardZone *) v->sample_zones)[(size_t) c * nsample + s] = lf.zones && lf.n == granules ? lf.z[(uint64) s * stride] : (SiftCardZone) {.min = INT64_MIN,.max = INT64_MAX};
	}
	if (f->scoped)
		fold_scope(v, index, plan);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(work);
	return v;
}

/* the leaves of an index, or of the store of a sift_table, whose parts are read the same way */
static CardRel
card_rel(Relation rel, bool is_table)
{
	const SiftF2Store *s = is_table ? sift_f2_store_open(rel) : NULL;
	const SiftF2Rel *f = is_table ? NULL : sift_f2_rel(rel);

	if (is_table)
		return (CardRel) {.ncols = s->ncols,.timed = s->spec.time_cols[0] > 0,.store = s};
	return (CardRel) {.ncols = f->ncols,.timed = f->spec.time_cols[0] > 0,.scoped = sift_f2_scoped(rel)};
}

const SiftCardStatsView *
sift_f2_agg_card_view(Oid relid, bool is_table)
{
	Relation	rel = relation_open(relid, AccessShareLock);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);

	if (!sift_plan_card_built(plan))
	{
		const CardRel cr = card_rel(rel, is_table);

		sift_plan_card_put(plan, plan->total_rows > plan->total_dead ? build_view(rel, &cr, plan) : NULL);
	}
	relation_close(rel, AccessShareLock);
	return sift_plan_card_get(plan);
}
