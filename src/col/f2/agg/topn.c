/*
 * col/f2/agg/topn.c - the units of the Top-N tournament (agg/topn/tourn.h) over an index of format major 2. The slab of a partition is queued first (its rows tighten theta before any part is opened); a
 * partition is queued with the bounds of its time column when the leading key is that column; a partition is opened into its parts, a part (opened once, with its deletion vector) into the one
 * frontier granule of a part that reads in the order of the query or the reverse of it, and into all its granules, each with the zones of its keys, otherwise. A granule is read by its leaves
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
#include "col/am.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "col/f2/store/scan.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/part/format.h"
#include "lib/ilist.h"

#define TOPN_MAX_OPEN_PARTS		8

typedef struct TopPart
{
	F2AggPart   *part;
	SiftZone   *keyz[SIFT_TOURN_MAX_KEYS];
	SiftZone   *boundz[SIFT_AGG_MAX_BOUNDS];
	SiftF2OrderMatch match;
	uint32		active;			/* granules / frontier tokens still pending for this part */
	bool		queued;			/* linked in TopSrc.open_parts */
	dlist_node	lru;
} TopPart;

typedef struct TopPartition
{
	bool		init;
	const SiftPendDelIndex *px;
	TopPart    *parts;
} TopPartition;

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
	TopPartition *partitions;
	dlist_head	open_parts;
	int			nopen;
	int			nleaves;
	int			leaves[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + 2 * SIFT_KEY_ORDER_MAX + SIFT_TOURN_MAX_KEYS];
} TopSrc;

static const SiftTournBound unknown_bound;

static SiftTournBound
zone_bound(const SiftZone *z, uint32 nrows)
{
	if (z == NULL || !sift_zone_has_int_range(z))
		return unknown_bound;
	return sift_f2_range_bound(z->min, z->max, z->nnull > 0, z->nnull >= nrows);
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

static TopPartition *
partition_of(TopSrc *s, uint32 pi)
{
	TopPartition *tp = &s->partitions[pi];

	if (!tp->init)
	{
		const SiftPlanSnapshot *plan = s->c->plan;
		const SiftPartitionEntry *e = &plan->partitions[pi];
		BlockNumber pd_head = plan->tails != NULL ? plan->tails[pi].pd_head : sift_part_pd_head(s->c->index, e);
		MemoryContext old = MemoryContextSwitchTo(s->cx);

		tp->px = f2agg_pending(s->c, e->part_id, pd_head);
		tp->parts = palloc0(Max(s->c->plan->partlists[pi].nparts, 1) * sizeof(TopPart));
		tp->init = true;
		MemoryContextSwitchTo(old);
	}
	return tp;
}

static void
part_close(TopSrc *s, TopPart *p)
{
	if (p->part == NULL)
		return;
	if (p->queued)
	{
		dlist_delete(&p->lru);
		p->queued = false;
		s->nopen--;
	}
	f2agg_part_close(p->part);
	p->part = NULL;
	memset(p->keyz, 0, sizeof(p->keyz));
	memset(p->boundz, 0, sizeof(p->boundz));
}

static TopPart *
part_of(TopSrc *s, uint32 pi, uint32 pj)
{
	TopPartition *tp = partition_of(s, pi);
	TopPart    *p = &tp->parts[pj];

	if (p->part != NULL)
	{
		if (p->queued)
			dlist_move_tail(&s->open_parts, &p->lru);
		return p;
	}
	while (s->nopen >= TOPN_MAX_OPEN_PARTS)
		part_close(s, dlist_head_element(TopPart, lru, &s->open_parts));
	{
		MemoryContext old = MemoryContextSwitchTo(s->cx);

		p->part = f2agg_part_open(s->c, &s->c->plan->partitions[pi], &s->c->plan->partlists[pi].parts[pj], tp->px);
		for (int k = 0; k < s->spec.nkeys; k++)
			p->keyz[k] = f2agg_zones(s->c, p->part, s->key_leaf[k]);
		for (int b = 0; b < sift_f2_agg_eval_nbounds(s->ev); b++)
			p->boundz[b] = f2agg_zones(s->c, p->part, sift_f2_agg_eval_bound_leaf(s->ev, b));
		p->match = s->c->f->nkey > 0 && s->c->f->key_cols[0] == s->key_leaf[0] ?
			sift_f2_order_match(s->c->f->spec.sort_flags[0] & SIFT_KEY_DESC, s->c->f->spec.sort_flags[0] & SIFT_KEY_NULLS_FIRST,
								s->spec.order[0].desc, s->spec.order[0].nulls_first) : SF2_ORDER_NONE;
		MemoryContextSwitchTo(old);
	}
	dlist_push_tail(&s->open_parts, &p->lru);
	p->queued = true;
	s->nopen++;
	return p;
}

static void
push_granule(TopSrc *s, SiftTournament *t, SiftTournKind kind, uint32 pi, uint32 pj, uint32 g)
{
	TopPart    *p = &s->partitions[pi].parts[pj];
	const uint32 nrows = p->part->dir[g].nrows;
	SiftTournBound k0 = zone_bound(p->keyz[0] != NULL ? &p->keyz[0][g] : NULL, nrows),
				k1 = s->spec.nkeys > 1 ? zone_bound(p->keyz[1] != NULL ? &p->keyz[1][g] : NULL, nrows) : unknown_bound;

	if (sift_f2_agg_ruled_out(s->ev, (SiftZone *const *) p->boundz, g, nrows))
	{
		sift_f2_agg_eval_skips(s->ev)->granules++;
		return;
	}
	if (sift_tourn_push(t, kind, pi, g, pj, &k0, s->spec.nkeys > 1 ? &k1 : NULL))
		p->active++;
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
	TopPart	   *tp = NULL;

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

			if (tp != NULL && (at == NULL || at->part_gen != c->part_gen) && tp->active == 0)
				part_close(s, tp);
			part = bsearch(&key, parts, nparts, sizeof(DevPart), dev_part_cmp);
			SIFT_INVARIANT(part != NULL, "the device read part generation %llu of index %u, which the plan of the scan lacks", (unsigned long long) c->part_gen, s->spec.indexoid);
			MemoryContextReset(s->gcx);
			old = MemoryContextSwitchTo(s->gcx);
			tp = part_of(s, part->slot, part->idx);
			f2agg_granule(s->c, tp->part, c->granule, NULL, 0, &g);
			MemoryContextSwitchTo(old);
			at = c;
		}
		SIFT_INVARIANT(c->row < g.n && ((g.live[c->row >> 6] >> (c->row & 63)) & 1), "row %u of granule %u of part generation %llu of index %u is not one the scan sees",
					   c->row, c->granule, (unsigned long long) c->part_gen, s->spec.indexoid);
		row.tid = g.tid[c->row];
		row.part_slot = part->slot;
		sift_tourn_offer(t, &row);
	}
	if (tp != NULL && tp->active == 0)
		part_close(s, tp);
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

	offer_device(s, t);
	for (int i = 0; i < plan->npartitions; i++)
		if ((plan->tails != NULL ? plan->tails[i].l0_head : sift_part_l0_head(s->c->index, &plan->partitions[i])) != InvalidBlockNumber &&
			sift_f2_agg_eval_entry_meets_keys(s->ev, &plan->partitions[i]))
			sift_tourn_push(t, STOK_L0_SLAB, (uint32) i, 0, 0, NULL, NULL);
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		const SiftPlanPartList *list = &plan->partlists[i];
		uint32		flags = UINT32_MAX;
		SiftTournBound k0, k1;

		if (!sift_f2_agg_eval_entry_meets_keys(s->ev, e) || !f2agg_entry_meets_time(s->c, e, sift_f2_agg_eval_window(s->ev)))
		{
			skips->partitions++;
			continue;
		}
		if (list->nparts == 0 || f2agg_time_dirty(s->c, e))
			flags = 0;
		for (int j = 0; j < list->nparts; j++)
			flags &= list->parts[j].flags;
		k0 = patched(s, (uint32) i) ? unknown_bound : lead_bound(s, 0, e->key_lo, e->key_hi);
		if (!k0.known)
			k0 = time_bound(s, 0, flags, e->time_min, e->time_max);
		k1 = s->spec.nkeys > 1 ? time_bound(s, 1, flags, e->time_min, e->time_max) : unknown_bound;
		sift_tourn_push(t, STOK_PARTITION, (uint32) i, 0, 0, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
	}
}

static void
top_expand(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TopSrc	   *s = src;
	const SiftPlanPartList *list = &s->c->plan->partlists[tok->part_slot];
	const SiftPartitionEntry *e = &s->c->plan->partitions[tok->part_slot];

	if (tok->kind == STOK_PARTITION)
	{
		const bool	dirty = f2agg_time_dirty(s->c, e);

		for (int j = 0; j < list->nparts; j++)
		{
			const SiftPartDesc *d = &list->parts[j];
			const uint32 flags = dirty ? 0 : d->flags;
			SiftTournBound k0 = patched(s, tok->part_slot) ? unknown_bound : lead_bound(s, 0, d->key_lo, d->key_hi),
						k1 = s->spec.nkeys > 1 ? time_bound(s, 1, flags, d->time_min, d->time_max) : unknown_bound;

			if (sift_store_gen_skipped(s->dev.skip, s->dev.nskip, d->part_gen) || !f2agg_part_meets_time(s->c, e, d, sift_f2_agg_eval_window(s->ev)) ||
				!sift_f2_agg_eval_part_meets_keys(s->ev, d))
			{
				sift_f2_agg_eval_skips(s->ev)->parts++;
				continue;
			}
			if (!k0.known)
				k0 = time_bound(s, 0, flags, d->time_min, d->time_max);
			sift_tourn_push(t, STOK_PART, tok->part_slot, 0, (uint32) j, &k0, s->spec.nkeys > 1 ? &k1 : NULL);
		}
		return;
	}
	{
		TopPart    *p = part_of(s, tok->part_slot, tok->part_idx);

		if (p->match != SF2_ORDER_NONE)
			push_granule(s, t, STOK_KEY_FRONTIER, tok->part_slot, tok->part_idx, sift_f2_frontier_first(p->match, p->part->ngranules));
		else
			for (uint32 g = 0; g < p->part->ngranules; g++)
				push_granule(s, t, STOK_GRANULE, tok->part_slot, tok->part_idx, g);
		if (p->active == 0)
			part_close(s, p);
	}
}

static void
top_frontier_next(void *src, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TopSrc	   *s = src;
	TopPart    *p = part_of(s, tok->part_slot, tok->part_idx);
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

/* A row whose leading key is worse than theta cannot be among the winners */
static void
drop_worse_than_theta(TopSrc *s, SiftTournament *t, const F2AggGran *g, uint64 *cand)
{
	const ColView *v = &g->views[s->key_leaf[0]];
	const SiftTournKey *o = &s->spec.order[0];
	int64		th;
	bool		th_null;

	if (!sift_tourn_theta(t, &th, &th_null) || th_null)
		return;
	for (int r = 0; r < g->n; r++)
		if (!v->isnull[r] && (o->desc ? key_of(v, r) < th : key_of(v, r) > th))
			cand[r >> 6] &= ~(UINT64CONST(1) << (r & 63));
}

static void
offer(TopSrc *s, SiftTournament *t, const F2AggGran *g, const uint64 *pass, uint32 slot, uint32 granule)
{
	for (int w = 0; w < (g->n + 63) / 64; w++)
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
	TopPart    *p = NULL;
	uint64	   *pass;

	MemoryContextReset(s->gcx);
	old = MemoryContextSwitchTo(s->gcx);
	if (tok->kind == STOK_L0_SLAB)
	{
		const SiftPlanSnapshot *plan = s->c->plan;
		BlockNumber l0_head = plan->tails != NULL ? plan->tails[tok->part_slot].l0_head : InvalidBlockNumber;

		f2agg_slab(s->c, &plan->partitions[tok->part_slot], l0_head, partition_of(s, tok->part_slot)->px, false, s->leaves, s->nleaves, &g);
		drop_worse_than_theta(s, t, &g, g.live);
	}
	else
	{
		F2AggGranState st;
		uint32		nlive;
		int64		th;
		bool		th_null;

		p = part_of(s, tok->part_slot, tok->part_idx);
		f2agg_granule_begin(s->c, p->part, tok->local_g, &st);
		nlive = live_rows_collect(st.gran.live, st.gran.n, NULL);
		if (nlive > 0 && sift_tourn_theta(t, &th, &th_null) && !th_null)
		{
			f2agg_granule_views(s->c, &st, &s->key_leaf[0], 1);
			drop_worse_than_theta(s, t, &st.gran, st.gran.live);
			nlive = live_rows_collect(st.gran.live, st.gran.n, NULL);
		}
		if (nlive > 0)
		{
			uint16		arows[SIFT_POINT_ROWS_MAX];
			const bool	sparse = nlive * 4 < (uint32) st.gran.n && nlive <= SIFT_POINT_ROWS_MAX;

			if (sparse)
				live_rows_collect(st.gran.live, st.gran.n, arows);
			f2agg_granule_cols_rows(s->c, &st, s->leaves, s->nleaves, sparse ? arows : NULL, sparse ? (int) nlive : 0);
		}
		g = st.gran;
	}
	if (live_rows_collect(g.live, g.n, NULL) > 0)
	{
		pass = palloc((g.n + 63) / 64 * sizeof(uint64));
		if (sift_f2_agg_eval_rows(s->ev, &g, g.live, pass) > 0)
			offer(s, t, &g, pass, tok->part_slot, tok->kind == STOK_L0_SLAB ? 0 : tok->local_g);
	}
	MemoryContextSwitchTo(old);
	if (p != NULL && p->active > 0 && --p->active == 0)
		part_close(s, p);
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

bool
sift_f2_agg_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift f2 agg topn");
	MemoryContext old = MemoryContextSwitchTo(cx);
	TopSrc	   *s = palloc0(sizeof(TopSrc));
	const SiftColRel *rel;
	const int  *evl;

	s->cx = cx;
	s->gcx = sift_mem_allocset_create(cx, "sift f2 agg topn granule");
	dlist_init(&s->open_parts);
	s->spec = *spec;
	s->c = f2agg_begin(cx, estate->es_snapshot, spec->indexoid);
	s->ev = sift_f2_agg_eval_new(cx, s->c, in, quals, false);
	rel = sift_col_rel(s->c->index);
	s->partitions = palloc0(Max(s->c->plan->npartitions, 1) * sizeof(TopPartition));
	evl = sift_f2_agg_eval_leaves(s->ev, &s->nleaves);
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
	*dst = (SiftAggTopNSource) {.ops = {.expand = top_expand,.frontier_next = top_frontier_next,.scan = top_scan},.src = s,.device = top_device,.seed = top_seed,.fetch = top_fetch,.close = top_close,.skips = sift_f2_agg_eval_skips(s->ev)};
	return true;
}
