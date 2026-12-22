/*
 * col/f2/agg/topn.c - the units of the Top-N tournament (agg/topn/tourn.h) over an index of format major 2. The slab of a partition is queued first (its rows tighten theta before any part is opened); a
 * partition is queued with the bounds of its time column when the leading key is that column; a partition is opened into its parts, a part (opened once, with its deletion vector) into the one
 * frontier granule of a part that reads in the order of the query or the reverse of it, and into pages of granules ordered by their zones otherwise. A granule is read by its leaves
 * of the keys first: the rows that cannot beat theta are dropped before the quals and the heap are looked at; the rows left are judged as the source of batches judges them (col/f2/agg/bridge.c).
 * The parts the device read (SiftAggTopNDevice) are not opened: its best rows are offered first, with the addresses read from their granules, and tighten theta before the slab is scanned.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "catalog/pg_constraint.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "agg/gpu/scan.h"
#include "agg/kern/kern.h"
#include "col/am.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "core/progress.h"
#include "col/f2/store/scan.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/source.h"
#include "core/bounds.h"

static const SiftTournOps top_ops;

typedef struct TopPart
{
	F2AggPart   *part;
	SiftZone   *keyz[2];
	SiftZone   *boundz[SIFT_AGG_MAX_BOUNDS];
	SiftF2OrderMatch match;
} TopPart;

typedef struct TopSrc
{
	MemoryContext cx;
	MemoryContext gcx;			/* one granule */
	F2AggCtx    *c;
	F2Eval	   *ev;
	SiftAggTopNSpec spec;
	int			key_leaf[SIFT_TOURN_MAX_KEYS];
	int			time_slot[SIFT_TOURN_MAX_KEYS];	/* the time column (0, 1) a key is, -1: none */
	bool		time_not_null[SIFT_TOURN_MAX_KEYS];
	SiftAggTopNDevice dev;		/* what the device took; no rows and no parts when it took nothing */
	bool		lead_key;		/* the leading key of the query is the leading key column of the index, an integer: the keys of a partition or a part bound it */
	unsigned	lead_flags;
	MemoryContext pcx;
	Size		metadata;
	const SiftPendDelIndex *px;
	TopPart		current;
	uint32		part_page;
	uint32		partition_page;
	uint32		granules;
	int			n_eval_leaves;
	int			nleaves;
	int			leaves[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + 2 * SIFT_KEY_ORDER_MAX + SIFT_TOURN_MAX_KEYS];
} TopSrc;

static const SiftTournBound unknown_bound;

static SiftTournBound
zone_bound(const SiftZone *z, uint32 nrows)
{
	int64		lo,
				hi;

	if (!sift_f2_zone_ordered_range(z, &lo, &hi))
		return unknown_bound;
	return sift_f2_range_bound(lo, hi, z->nnull > 0, z->nnull >= nrows);
}

static uint32
time_flags(TopSrc *s, const SiftPartitionEntry *e)
{
	const SiftF2TimeWin both = {.use = {true, true}};
	SiftF2TimeWin clean = f2agg_time_window(s->c, e, &both);

	return (clean.use[0] ? SIFT_PART_FLAG_HAS_TIME0 : 0) | (clean.use[1] ? SIFT_PART_FLAG_HAS_TIME1 : 0);
}

static SiftTournBound
time_bound(const TopSrc *s, int key, uint32 flags, const int64 *tmin, const int64 *tmax)
{
	const int	slot = s->time_slot[key];
	const uint32 has = slot == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;

	if (slot < 0 || !(flags & has))
		return unknown_bound;
	return sift_f2_range_bound(tmin[slot], tmax[slot], !s->time_not_null[key], tmin[slot] > tmax[slot]);
}

/* The leading key inside the keys [lo, hi] of a unit; a column delta may move a value, so a unit that has one is unknown */
static SiftTournBound
lead_bound(const TopSrc *s, int key, const uint8 *lo, const uint8 *hi)
{
	int64		min,
				max;

	if (key != 0 || !s->lead_key || !sift_f2_agg_lead_range(lo, hi, s->lead_flags, &min, &max))
		return unknown_bound;
	return sift_f2_range_bound(min, max, false, false);
}

static bool
patched(const TopSrc *s, uint32 pi)
{
	const SiftPlanSnapshot *plan = s->c->plan;

	return plan->tails != NULL ? plan->tails[pi].has_col_delta : sift_part_has_col_delta(s->c->index, &plan->partitions[pi]);
}

static const SiftPendDelIndex *
pending(TopSrc *s, uint32 pi)
{
	const SiftPlanSnapshot *plan = s->c->plan;

	return f2agg_pending(s->c, plan->partitions[pi].part_id, plan->tails[pi].pd_head);
}

static TopPart *
part_of(TopSrc *s, uint32 pi, uint32 pj)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, part_of_visits, count));
	TopPart    *p = &s->current;
	const SiftPlanSnapshot *plan = s->c->plan;
	MemoryContext old = MemoryContextSwitchTo(s->pcx);

	p->part = f2agg_part_open(s->c, &plan->partitions[pi], &plan->partlists[pi].parts[pj], s->px);
	for (int k = 0; k < Min(s->spec.nkeys, 2); k++)
		p->keyz[k] = f2agg_zones(s->c, p->part, s->key_leaf[k]);
	for (int b = 0; b < sift_f2_agg_eval_nbounds(s->ev); b++)
		p->boundz[b] = f2agg_zones(s->c, p->part, sift_f2_agg_eval_bound_leaf(s->ev, b));
	p->match = s->c->f->nkey > 0 && s->c->f->key_cols[0] == s->key_leaf[0] ?
		sift_f2_order_match(s->c->f->spec.sort_flags[0] & SIFT_KEY_DESC, s->c->f->spec.sort_flags[0] & SIFT_KEY_NULLS_FIRST,
							s->spec.order[0].desc, s->spec.order[0].nulls_first) : SF2_ORDER_NONE;
	MemoryContextSwitchTo(old);
	return p;
}

static void
part_close(TopSrc *s, SiftTournStats *stats)
{
	const Size metadata = s->metadata + MemoryContextMemAllocated(s->pcx, true);
	const Size live = MemoryContextMemAllocated(s->cx, true);

	stats->source_bytes = Max(stats->source_bytes, metadata);
	stats->source_live = Max(stats->source_live, live);
	f2agg_part_close(s->current.part);
	s->current.part = NULL;
}

static void
push_granule(TopSrc *s, SiftTournament *t, SiftTournKind kind, uint32 pi, uint32 pj, uint32 g)
{
	TopPart    *p = &s->current;
	const uint32 nrows = p->part->dir[g].nrows;
	SiftTournBound k0 = zone_bound(p->keyz[0] != NULL ? &p->keyz[0][g] : NULL, nrows),
				k1 = s->spec.nkeys > 1 ? zone_bound(p->keyz[1] != NULL ? &p->keyz[1][g] : NULL, nrows) : unknown_bound;

	if (sift_f2_agg_ruled_out(s->ev, (SiftZone *const *) p->boundz, g, nrows))
	{
		sift_f2_agg_eval_skips(s->ev)->granules++;
		return;
	}
	sift_tourn_push(t, kind, pi, g, pj, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
}

typedef struct DevPart
{
	uint64		gen;
	uint32		slot;			/* of the partition */
	uint32		idx;			/* of the part in it */
} DevPart;

static int
dev_part_cmp(const void *a, const void *b)
{
	const uint64 x = ((const DevPart *) a)->gen,
				y = ((const DevPart *) b)->gen;

	return x < y ? -1 : x > y;
}

/* The parts of the plan the device read, by generation */
static DevPart *
device_parts(const TopSrc *s, int *n)
{
	const SiftPlanSnapshot *plan = s->c->plan;
	DevPart    *parts = palloc(Max(s->dev.nskip, 1) * sizeof(DevPart));

	*n = 0;
	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			const uint64 gen = plan->partlists[i].parts[j].part_gen;

			if (sift_store_gen_skipped(s->dev.skip, s->dev.nskip, gen))
				parts[(*n)++] = (DevPart) {gen, (uint32) i, (uint32) j};
		}
	qsort(parts, *n, sizeof(DevPart), dev_part_cmp);
	return parts;
}

/* the rows of the device by the granule they sit in, so that each granule gives its addresses once */
static int
dev_row_cmp(const void *a, const void *b, void *arg)
{
	const SiftGpuCand *c = arg,
			   *x = &c[*(const uint32 *) a],
			   *y = &c[*(const uint32 *) b];

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	return x->granule != y->granule ? (x->granule < y->granule ? -1 : 1) : 0;
}

/* The rows the device chose are rows of the tournament: its key, and the address of the row read from the granule it names */
static void
offer_device(TopSrc *s, SiftTournament *t)
{
	const SiftGpuCand *cand = s->dev.cand;
	DevPart    *parts;
	uint32	   *order;
	int			nparts;
	const SiftGpuCand *at = NULL;
	F2AggGran	g;
	const DevPart *part = NULL;

	if (s->dev.ncand == 0)
		return;
	parts = device_parts(s, &nparts);
	order = palloc(s->dev.ncand * sizeof(uint32));
	for (uint32 i = 0; i < s->dev.ncand; i++)
		order[i] = i;
	qsort_arg(order, s->dev.ncand, sizeof(uint32), dev_row_cmp, (void *) cand);
	for (uint32 i = 0; i < s->dev.ncand; i++)
	{
		const SiftGpuCand *c = &cand[order[i]];
		SiftTopNWinRow row = {.key[0] = c->isnull ? 0 : c->key,.nulls = c->isnull,.local_g = (uint16) c->granule,.row_ord = (uint16) c->row};

		if (at == NULL || at->part_gen != c->part_gen || at->granule != c->granule)
		{
			const DevPart key = {.gen = c->part_gen};
			MemoryContext old;

			part = bsearch(&key, parts, nparts, sizeof(DevPart), dev_part_cmp);
			SIFT_INVARIANT(part != NULL, "the device read part generation %llu of index %u, which the plan of the scan lacks", (unsigned long long) c->part_gen, s->spec.indexoid);
			MemoryContextReset(s->gcx);
			old = MemoryContextSwitchTo(s->gcx);
			if (at == NULL || at->part_gen != c->part_gen)
			{
				MemoryContextReset(s->pcx);
				MemoryContextSwitchTo(s->pcx);
				s->px = pending(s, part->slot);
				part_of(s, part->slot, part->idx);
				MemoryContextSwitchTo(s->gcx);
			}
			f2agg_granule(s->c, s->current.part, c->granule, NULL, 0, &g);
			MemoryContextSwitchTo(old);
			at = c;
		}
		SIFT_INVARIANT(c->row < g.n && ((g.live[c->row >> 6] >> (c->row & 63)) & 1), "row %u of granule %u of part generation %llu of index %u is not one the scan sees",
					   c->row, c->granule, (unsigned long long) c->part_gen, s->spec.indexoid);
		row.tid = g.tid[c->row];
		row.part_slot = part->slot;
		sift_tourn_offer(t, &row);
	}
	MemoryContextReset(s->pcx);
	s->current.part = NULL;
	pfree(order);
	pfree(parts);
}

static void
top_device(void *src, const SiftAggTopNDevice *dev)
{
	((TopSrc *) src)->dev = *dev;
}

static void
top_seed(void *src, SiftTournament *t)
{
	TopSrc	   *s = src;
	const SiftPlanSnapshot *plan = s->c->plan;
	SiftAggSkipStats *skips = sift_f2_agg_eval_skips(s->ev);
	const SiftPhaseInputs inputs = sift_phase_inputs();
	const uint32 cap = sift_resource_bound(SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens, &inputs).value;

	sift_tourn_page_frontier(t, cap);
	s->part_page = Min(SIFT_SOURCE_PAGE_PARTS, cap / 4);
	s->partition_page = Max(1, (cap - 1) / 4);
	s->granules = cap - s->partition_page - s->part_page - 1;
	offer_device(s, t);
	for (int i = 0; i < plan->npartitions; i++)
	{
		SiftPartTailView tv;
		const SiftPartTailView *tvp = plan->tails != NULL ? &plan->tails[i] : (sift_part_tail_read(s->c->index, &plan->partitions[i], &tv), &tv);

		if (sift_f2_agg_eval_slab_wanted(s->ev, tvp) &&
			sift_f2_agg_eval_entry_meets_keys(s->ev, &plan->partitions[i]))
			sift_tourn_push(t, STOK_L0_SLAB, (uint32) i, 0, 0, NULL, NULL);
		if ((i + 1) % s->partition_page == 0)
			sift_tourn_run(t, &top_ops, s);
	}
	sift_tourn_run(t, &top_ops, s);
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const SiftPlanPartList *list = &plan->partlists[i];
		uint32		flags = time_flags(s, e);
		SiftTournBound k0, k1;

		if (i > 0 && i % s->partition_page == 0)
			sift_tourn_run(t, &top_ops, s);
		if (!sift_f2_agg_eval_entry_meets_keys(s->ev, e) || !f2agg_entry_meets_time(s->c, e, sift_f2_agg_eval_window(s->ev)))
		{
			skips->partitions++;
			continue;
		}
		if (list->nparts == 0)
			flags = 0;
		else if (s->time_slot[0] >= 0 || (s->spec.nkeys > 1 && s->time_slot[1] >= 0))
			for (int j = 0; j < list->nparts; j++)
				flags &= list->parts[j].flags;
		k0 = patched(s, (uint32) i) ? unknown_bound : lead_bound(s, 0, e->key_lo, e->key_hi);
		if (!k0.known)
			k0 = time_bound(s, 0, flags, e->time_min, e->time_max);
		k1 = s->spec.nkeys > 1 ? time_bound(s, 1, flags, e->time_min, e->time_max) : unknown_bound;
		sift_tourn_push(t, STOK_PARTITION, (uint32) i, 0, 0, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
	}
}

typedef struct PartOrd
{
	int64		best_val;
	uint32		idx;
	uint8		null_prio;
} PartOrd;

static int
part_ord_cmp(const void *a, const void *b, void *arg)
{
	const PartOrd *x = a,
			   *y = b;
	const bool	desc = *(const bool *) arg;

	if (x->null_prio != y->null_prio)
		return x->null_prio > y->null_prio ? -1 : 1;
	if (x->null_prio == 1 && x->best_val != y->best_val)
		return desc ? (x->best_val > y->best_val ? -1 : 1) : (x->best_val < y->best_val ? -1 : 1);
	return x->idx < y->idx ? -1 : (x->idx > y->idx ? 1 : 0);
}

static SiftTournBound
part_k0(const TopSrc *s, const SiftPartDesc *d, uint32 clean, bool has_patches)
{
	SiftTournBound k0 = has_patches ? unknown_bound : lead_bound(s, 0, d->key_lo, d->key_hi);

	if (!k0.known)
		k0 = time_bound(s, 0, clean & d->flags, d->time_min, d->time_max);
	return k0;
}

static void
expand_partition(TopSrc *s, SiftTournament *t, uint32 pi)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, expand_partition_visits, count));
	const SiftPlanSnapshot *plan = s->c->plan;
	const SiftPlanPartList *list = &plan->partlists[pi];
	const SiftPartitionEntry *e = &plan->partitions[pi];
	const uint32 clean = time_flags(s, e);
	const bool	has_patches = patched(s, pi);
	const bool	order_parts = (uint32) list->nparts > s->part_page && ((!has_patches && s->lead_key) || s->time_slot[0] >= 0);
	MemoryContext old = MemoryContextSwitchTo(s->pcx);

	s->px = pending(s, pi);
	MemoryContextSwitchTo(old);
	if (order_parts)
	{
		PartOrd    *ord = palloc((Size) list->nparts * sizeof(PartOrd));
		uint32		nord = 0;
		const SiftTournKey *o0 = &s->spec.order[0];
		bool		desc = o0->desc;

		for (uint32 j = 0; j < (uint32) list->nparts; j++)
		{
			const SiftPartDesc *d = &list->parts[j];
			SiftTournBound k0;
			int64		best_val = desc ? INT64_MAX : INT64_MIN;
			uint8		null_prio;

			if (sift_store_gen_skipped(s->dev.skip, s->dev.nskip, d->part_gen) ||
				!f2agg_part_meets_time(s->c, e, d, sift_f2_agg_eval_window(s->ev)) ||
				!sift_f2_agg_eval_part_meets_keys(s->ev, d))
			{
				sift_f2_agg_eval_skips(s->ev)->parts++;
				continue;
			}
			k0 = part_k0(s, d, clean, has_patches);
			if (!k0.known)
				null_prio = o0->nulls_first ? 2 : 1;
			else if (k0.all_null)
				null_prio = o0->nulls_first ? 2 : 0;
			else
			{
				best_val = desc ? k0.max : k0.min;
				null_prio = k0.has_null && o0->nulls_first ? 2 : 1;
			}
			ord[nord++] = (PartOrd) {.best_val = best_val, .idx = j, .null_prio = null_prio};
		}
		if (nord > 1)
			qsort_arg(ord, nord, sizeof(PartOrd), part_ord_cmp, &desc);
		for (uint32 p = 0; p < nord;)
		{
			const uint32 end = p + Min(s->part_page, nord - p);
			bool		pushed = false;

			for (; p < end; p++)
			{
				const uint32 j = ord[p].idx;
				const SiftPartDesc *d = &list->parts[j];
				const SiftTournBound k0 = part_k0(s, d, clean, has_patches),
							k1 = s->spec.nkeys > 1 ? time_bound(s, 1, clean & d->flags, d->time_min, d->time_max) : unknown_bound;

				pushed |= sift_tourn_push(t, STOK_PART, pi, 0, j, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
			}
			if (pushed)
				sift_tourn_run(t, &top_ops, s);
		}
		pfree(ord);
	}
	else
	{
		for (uint32 j = 0; j < (uint32) list->nparts;)
		{
			const uint32 end = j + Min(s->part_page, (uint32) list->nparts - j);
			bool		pushed = false;

			for (; j < end; j++)
			{
				const SiftPartDesc *d = &list->parts[j];
				const SiftTournBound k0 = part_k0(s, d, clean, has_patches),
							k1 = s->spec.nkeys > 1 ? time_bound(s, 1, clean & d->flags, d->time_min, d->time_max) : unknown_bound;

				if (sift_store_gen_skipped(s->dev.skip, s->dev.nskip, d->part_gen) ||
					!f2agg_part_meets_time(s->c, e, d, sift_f2_agg_eval_window(s->ev)) ||
					!sift_f2_agg_eval_part_meets_keys(s->ev, d))
				{
					sift_f2_agg_eval_skips(s->ev)->parts++;
					continue;
				}
				pushed |= sift_tourn_push(t, STOK_PART, pi, 0, j, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
			}
			if (pushed)
				sift_tourn_run(t, &top_ops, s);
		}
	}
	MemoryContextReset(s->pcx);
}

static void
top_expand(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TopSrc	   *s = src;
	TopPart    *p;
	SiftTournStats *stats = sift_tourn_stats(t);

	if (tok->kind == STOK_PARTITION)
	{
		expand_partition(s, t, tok->part_slot);
		return;
	}
	p = part_of(s, tok->part_slot, tok->part_idx);
	if (p->match != SF2_ORDER_NONE)
	{
		push_granule(s, t, STOK_KEY_FRONTIER, tok->part_slot, tok->part_idx, sift_f2_frontier_first(p->match, p->part->ngranules));
		sift_tourn_run(t, &top_ops, s);
	}
	else
	{
		stats->unsorted_granules += p->part->ngranules;
		for (uint32 g = 0; g < p->part->ngranules;)
		{
			const uint32 end = g + Min(s->granules, p->part->ngranules - g);

			for (; g < end; g++)
				push_granule(s, t, STOK_GRANULE, tok->part_slot, tok->part_idx, g);
			sift_tourn_run(t, &top_ops, s);
		}
	}
	part_close(s, stats);
}

static void
top_frontier_next(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TopSrc	   *s = src;
	TopPart    *p = &s->current;
	uint32		next;

	if (sift_f2_frontier_next(p->match, tok->local_g, p->part->ngranules, &next))
		push_granule(s, t, STOK_KEY_FRONTIER, tok->part_slot, tok->part_idx, next);
}

/* The key of row r as the tournament orders it */
static int64
key_of(const ColView *v, int r)
{
	return v->kind == SIFT_CELL_F8 ? sift_f64_order_i64(v->f[r]) : v->i[r];
}

static inline double
f64_from_order_i64(int64 th)
{
	uint64		bits;
	double		d;

	if (th == INT64_MAX)
		return NAN;
	bits = th < 0 ? (uint64) (th ^ INT64_MAX) : (uint64) th;
	memcpy(&d, &bits, sizeof(d));
	return d;
}

/* A row whose leading key is worse than theta cannot be among the winners; returns the rows pruned */
static uint32
drop_worse_than_theta(TopSrc *s, SiftTournament *t, const F2AggGran *g, uint64 *cand)
{
	const ColView *v = &g->views[s->key_leaf[0]];
	const SiftTournKey *o = &s->spec.order[0];
	const bool	strict = s->spec.nkeys == 1 && !s->spec.with_ties;
	int64		th;
	bool		th_null;
	uint32		pruned = 0;

	if (!sift_tourn_theta(t, &th, &th_null))
		return 0;
	if (th_null)
	{
		for (int r = 0; r < g->n; r++)
		{
			const uint64 bit = UINT64CONST(1) << (r & 63);

			if (!(cand[r >> 6] & bit))
				continue;
			if (o->nulls_first ? (!v->isnull[r] || strict) : (v->isnull[r] && strict))
			{
				cand[r >> 6] &= ~bit;
				pruned++;
			}
		}
		sift_tourn_stats(t)->simd_pruned_rows += pruned;
		return pruned;
	}
	{
		const SiftCmpOp op = o->desc ? (strict ? SCMP_GT : SCMP_GE) : (strict ? SCMP_LT : SCMP_LE);
		const double th_f64 = v->kind == SIFT_CELL_F8 ? f64_from_order_i64(th) : 0.0;
		uint64		keep[SIFT_VEC_WORDS];

		for (int r0 = 0; r0 < g->n; r0 += SIFT_VEC_LEN)
		{
			const int	n = Min(SIFT_VEC_LEN, g->n - r0);
			const int	words = (n + 63) / 64;
			uint64	   *cw = cand + r0 / 64;
			uint32		before = 0,
						after;
			const bool *nl = v->isnull + r0;
			const void *first_null;

			for (int w = 0; w < words; w++)
				before += sift_pc64(cw[w]);
			if (before == 0)
				continue;
			if (v->kind == SIFT_CELL_F8)
				sift_aggk->cmp_f64(keep, v->f + r0, (uint16) n, op, th_f64);
			else
				sift_aggk->cmp_i64(keep, v->i + r0, (uint16) n, op, th);
			first_null = memchr(nl, 1, (size_t) n);
			if (first_null != NULL)
				for (int j = (int) ((const bool *) first_null - nl); j < n; j++)
					if (nl[j])
					{
						if (o->nulls_first)
							keep[j >> 6] |= UINT64CONST(1) << (j & 63);
						else
							keep[j >> 6] &= ~(UINT64CONST(1) << (j & 63));
					}
			after = sift_aggk->mask_and(cw, cw, keep, (uint16) n);
			pruned += before - after;
		}
	}
	sift_tourn_stats(t)->simd_pruned_rows += pruned;
	return pruned;
}

static uint32
vet_granule(F2AggCtx *c, const F2AggPart *p, const uint64 *tid, int n, uint64 *mask)
{
	const SiftVetWhy why = f2agg_part_why(c, p);
	uint32		total = 0;

	if (why == SIFT_VET_NONE)
	{
		for (int w = 0; w < (n + 63) / 64; w++)
			total += sift_pc64(mask[w]);
		return total;
	}
	for (int r0 = 0; r0 < n; r0 += SIFT_VEC_LEN)
	{
		const int	chunk = Min(SIFT_VEC_LEN, n - r0);
		const int	words = (chunk + 63) / 64;
		uint64		any = 0;

		for (int w = 0; w < words; w++)
			any |= mask[r0 / 64 + w];
		if (any == 0)
			continue;
		total += f2agg_vet(c, tid + r0, chunk, why, mask + r0 / 64);
	}
	return total;
}

static void
offer(TopSrc *s, SiftTournament *t, const F2AggGran *g, const uint64 *pass, uint32 slot, uint32 granule)
{
	int			rows = g->n;

	for (int w = 0; w < (g->n + 63) / 64; w++)
	{
		if (w && w % (SIFT_PROGRESS_UNITS / 64) == 0)
		{
			sift_progress_inputs(SIFT_PHASE_agg_topn_f2_expand, SIFT_PROGRESS_UNITS);
			rows -= SIFT_PROGRESS_UNITS;
		}
		for (uint64 bits = pass[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + __builtin_ctzll(bits);
			SiftTopNWinRow row = {.tid = g->tid[r],.part_slot = slot,.local_g = (uint16) granule,.row_ord = (uint16) r};

			for (int k = 0; k < s->spec.nkeys; k++)
			{
				const ColView *v = &g->views[s->key_leaf[k]];

				row.key[k] = v->isnull[r] ? 0 : key_of(v, r);
				row.nulls |= (uint8) (v->isnull[r] << k);
			}
			sift_tourn_offer(t, &row);
		}
	}
	sift_progress_inputs(SIFT_PHASE_agg_topn_f2_expand, rows);
}

static uint32
live_rows_collect(const uint64 *live, int n, uint16 *rows)
{
	uint32		nlive = 0;

	for (int w = 0; w < (n + 63) / 64; w++)
		nlive += sift_pc64(live[w]);
	if (rows != NULL && nlive > 0 && nlive * 4 < (uint32) n && nlive <= SIFT_POINT_ROWS_MAX)
	{
		uint32		m = 0;

		for (int w = 0; w < (n + 63) / 64; w++)
			for (uint64 bits = live[w]; bits != 0; bits &= bits - 1)
				rows[m++] = (uint16) (w * 64 + pg_rightmost_one_pos64(bits));
	}
	return nlive;
}

static void
top_scan(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TopSrc	   *s = src;
	MemoryContext old;
	F2AggGran	g;
	uint64	   *pass = NULL;

	MemoryContextReset(s->gcx);
	old = MemoryContextSwitchTo(s->gcx);
	if (tok->kind == STOK_L0_SLAB)
	{
		const SiftPlanSnapshot *plan = s->c->plan;
		BlockNumber l0_head = plan->tails != NULL ? plan->tails[tok->part_slot].l0_head : InvalidBlockNumber;

		f2agg_slab(s->c, &plan->partitions[tok->part_slot], l0_head, pending(s, tok->part_slot), false, s->leaves, s->nleaves, &g);
		drop_worse_than_theta(s, t, &g, g.live);
		if (live_rows_collect(g.live, g.n, NULL) > 0)
		{
			pass = palloc((g.n + 63) / 64 * sizeof(uint64));
			if (!sift_f2_agg_eval_rows(s->ev, &g, g.live, pass))
				pass = NULL;
		}
	}
	else
	{
		F2AggGranState st;
		uint32		nlive;
		int64		th;
		bool		th_null;
		bool		had_tid;

		f2agg_granule_begin(s->c, s->current.part, tok->local_g, &st);
		had_tid = st.gran.tid != NULL;
		nlive = live_rows_collect(st.gran.live, st.gran.n, NULL);
		if (nlive > 0)
			sift_tourn_stats(t)->key_rows += st.gran.n;
		if (nlive > 0 && sift_tourn_theta(t, &th, &th_null))
		{
			f2agg_granule_views(s->c, &st, &s->key_leaf[0], 1);
			nlive -= drop_worse_than_theta(s, t, &st.gran, st.gran.live);
		}
		if (nlive > 0)
		{
			uint16		arows[SIFT_POINT_ROWS_MAX];
			uint32		npass;

			if (s->n_eval_leaves > 0)
			{
				const bool	sparse = nlive * 4 < (uint32) st.gran.n && nlive <= SIFT_POINT_ROWS_MAX;

				if (sparse)
					live_rows_collect(st.gran.live, st.gran.n, arows);
				f2agg_granule_views_rows(s->c, &st, s->leaves, s->n_eval_leaves, sparse ? arows : NULL, sparse ? (int) nlive : 0);
			}
			pass = palloc((st.gran.n + 63) / 64 * sizeof(uint64));
			npass = sift_f2_agg_eval_rows(s->ev, &st.gran, st.gran.live, pass);
			if (npass > 0 && !had_tid)
			{
				const bool	sparse = npass * 4 < (uint32) st.gran.n && npass <= SIFT_POINT_ROWS_MAX;

				if (sparse)
					live_rows_collect(pass, st.gran.n, arows);
				f2agg_granule_tids_rows(s->c, &st, sparse ? arows : NULL, sparse ? (int) npass : 0);
				npass = vet_granule(s->c, s->current.part, st.gran.tid, st.gran.n, pass);
			}
			if (npass > 0)
			{
				const bool	sparse = npass * 4 < (uint32) st.gran.n && npass <= SIFT_POINT_ROWS_MAX;

				if (sparse)
					live_rows_collect(pass, st.gran.n, arows);
				f2agg_granule_views_rows(s->c, &st, s->key_leaf, s->spec.nkeys, sparse ? arows : NULL, sparse ? (int) npass : 0);
				if (s->spec.nkeys > 1)
					sift_tourn_stats(t)->secondary_rows_decoded += sparse ? npass : (uint32) st.gran.n;
			}
			else
				pass = NULL;
		}
		g = st.gran;
	}
	if (pass)
		offer(s, t, &g, pass, tok->part_slot, tok->kind == STOK_L0_SLAB ? 0 : tok->local_g);
	else
		sift_progress_inputs(SIFT_PHASE_agg_topn_f2_expand, g.n);
	MemoryContextSwitchTo(old);
}

static bool
top_fetch(void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	return f2agg_fetch(((TopSrc *) src)->c, w->tid, attnos, n, values, isnull);
}

static void
top_close(void *src)
{
	TopSrc	   *s = src;

	f2agg_end(s->c);
	MemoryContextDelete(s->cx);
}

/* A snapshot older than the constraint can still see NULLs that were deleted before validation. */
static bool
time_not_null(const F2AggCtx *c, AttrNumber attno)
{
	const Oid	heap = RelationGetRelid(c->heap);
	HeapTuple	tup;
	bool		valid;

	if (!TupleDescAttr(RelationGetDescr(c->heap), attno - 1)->attnotnull)
		return false;
#if PG_VERSION_NUM >= 180000
	tup = findNotNullConstraintAttnum(heap, attno);
	if (!HeapTupleIsValid(tup))
		return false;
	valid = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated &&
		TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), c->snap->xmin);
	heap_freetuple(tup);
#else
	tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(heap), Int16GetDatum(attno));
	valid = TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), c->snap->xmin);
	ReleaseSysCache(tup);
#endif
	return valid;
}

static const SiftTournOps top_ops = {.expand = top_expand,.frontier_next = top_frontier_next,.scan = top_scan};

bool
sift_f2_agg_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, f2_agg_topn_open_visits, count));
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift f2 agg topn");
	MemoryContext old = MemoryContextSwitchTo(cx);
	TopSrc	   *s = palloc0(sizeof(TopSrc));
	const SiftColRel *rel;
	const int  *evl;

	s->cx = cx;
	s->spec = *spec;
	s->c = f2agg_begin(cx, estate->es_snapshot, spec->indexoid);
	s->metadata = MemoryContextMemAllocated(cx, true);
	s->gcx = sift_mem_allocset_create(cx, "sift f2 agg topn granule");
	s->pcx = sift_mem_allocset_create(cx, "sift f2 agg topn partition");
	s->ev = sift_f2_agg_eval_new(cx, s->c, in, quals, false);
	rel = sift_col_rel(s->c->index);
	evl = sift_f2_agg_eval_leaves(s->ev, &s->n_eval_leaves);
	s->nleaves = s->n_eval_leaves;
	memcpy(s->leaves, evl, s->nleaves * sizeof(int));
	for (int k = 0; k < spec->nkeys; k++)
	{
		const SiftColDef *d = &rel->schema->cols[rel->first[spec->key[k].attno]];

		if (d->lanes > 1 || (d->store != SIFT_COLS_INT && d->store != SIFT_COLS_F4 && d->store != SIFT_COLS_F8))
		{
			f2agg_end(s->c);
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			return false;
		}
		s->key_leaf[k] = d->id;
		s->leaves[s->nleaves++] = s->key_leaf[k];
		s->time_slot[k] = s->c->f->spec.time_cols[0] == s->key_leaf[k] + 1 ? 0 : s->c->f->spec.time_cols[1] == s->key_leaf[k] + 1 ? 1 : -1;
		if (s->time_slot[k] >= 0 && spec->order[k].nulls_first)
			s->time_not_null[k] = time_not_null(s->c, sift_agg_input_attno(in, spec->key[k].attno));
	}
	s->lead_key = s->c->f->nkey > 0 && s->key_leaf[0] == s->c->f->key_cols[0] && rel->schema->cols[s->key_leaf[0]].store == SIFT_COLS_INT;
	s->lead_flags = s->c->f->spec.sort_flags[0];
	MemoryContextSwitchTo(old);
	*dst = (SiftAggTopNSource) {.ops = top_ops,.src = s,.unsorted_f2 = !s->lead_key,.device = top_device,.seed = top_seed,.fetch = top_fetch,.close = top_close,.skips = sift_f2_agg_eval_skips(s->ev)};
	return true;
}
