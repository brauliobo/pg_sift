/*
 * col/f2/agg/proj/sort_exec.c - the rows of a statement from a sift_proj projection (col/f2/agg/proj/sort_exec.h).
 */
#include "postgres.h"

#include "pgstat.h"

#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/merge.h"
#include "col/f2/agg/proj/seek.h"
#include "col/f2/agg/proj/sort_exec.h"
#include "col/f2/agg/proj/in_seek.h"
#include "col/am.h"
#include "col/f2/proj/overlay.h"
#include "core/f2/gate.h"
#include "core/bounds.h"
#include "core/memtrack.h"
#include "miscadmin.h"

/* What has died in a part since its projection part was written: the addresses the deletion vector has dead and the pending deletes that may name a row of it, and the heap blocks whose rows the heap may have changed */
typedef struct PartDead
{
	SiftPendDelIndex *dv_dead;
	const SiftPendDelIndex *pend;
	SiftVisF2Guard guard;
} PartDead;

/* A projection part read in its own order, the rows the predicates accept, as the cells of the columns of the relation */
typedef struct PartStream
{
	PartDead   *dead;
	bool		vet_all;
	SiftProjCursor *cur;
	const SiftProjPartSpec *pps;
	const SiftProjKey *first;
	const SiftProjPred *preds;
	int			npreds;
	int			ncols;
	SiftCell   *row;
	SiftAggSortVetFn vet;
	void	   *vet_arg;
	bool		heap_vis;
	bool		stale;			/* a column delta patched a stored column: the order stands, the cells do not */
	uint32		skipped;
	uint32		read;
} PartStream;

/* Every row is vetted when the statement has quals no cell can judge; else only the rows whose cells cannot judge the predicates */
static bool
needs_vet(bool vet_all, const SiftProjPred *preds, int npreds, const SiftCell *row)
{
	return vet_all || !sift_proj_preds_decidable(preds, npreds, row);
}

/* Whether a row the cells accept is given: on a heap host the heap decides it, before the limit counts it */
static bool
row_kept(const PartStream *p, uint64 tid)
{
	bool		quals = needs_vet(p->vet_all, p->preds, p->npreds, p->row);

	return !(quals || p->heap_vis) || p->vet(p->vet_arg, &p->dead->guard, tid, quals);
}

static void
stream_close(PartStream *p)
{
	if (p->cur == NULL)
		return;
	sift_proj_cursor_stats(p->cur, &p->skipped, &p->read);
	sift_proj_cursor_close(p->cur);
	p->cur = NULL;
}

static bool
part_next(void *arg, uint64 *tid, const SiftCell **row)
{
	PartStream *p = arg;
	const SiftRowBuf *rows;
	SiftProjRowVerdict v;
	int			r;

	while (p->cur != NULL && sift_proj_cursor_next(p->cur, &rows, &r))
	{
		for (int c = 0; c < p->ncols; c++)
			p->row[c] = (SiftCell) {.isnull = true};
		for (int i = 0; i < p->pps->nlay; i++)
			p->row[p->pps->lay[i].leaf] = sift_rowbuf_cell(rows, i, r);
		v = sift_proj_row_verdict(p->first, p->preds, p->npreds, p->row);
		if (v == SRV_END)
			break;
		if (sift_proj_sort_row_dead(p->dead->dv_dead, p->dead->pend, rows->tid[r]))
			continue;
		if (v == SRV_TAKE && row_kept(p, rows->tid[r]))
		{
			*tid = rows->tid[r];
			*row = p->row;
			return true;
		}
	}
	stream_close(p);
	return false;
}

struct SiftAggSortScan
{
	SiftAggProjCtx ctx;
	const SiftAggProjSource *src;
	const SiftProjPred *preds;
	int			npreds;
	SiftProjPartSpec *pps;
	SiftProjSpec order;
	SiftProjKey first;
	bool		backward;
	MemoryContext seek_cx;
	MemoryContext last_child;
	Size		child_bytes;
	PartStream *streams;
	int			nstreams;
	SiftProjTopK *rest;
	bool		rest_over;		/* the rows of the rest went past work_mem: the statement sorts the relation */
	SiftProjMerge *merge;
	SiftAggSortVetFn vet;
	void	   *vet_arg;
	bool		vet_all;
	bool		vet_rest;
	int			nparts;
	int			nbase;
	int64		nrest_rows;
	int			nseeked;
	uint32		granules_skipped;
	uint32		granules_read;
	bool	   *want;			/* of each column of a projection part: the statement, its predicates or the merge read it */
};

static void
rest_row(void *arg, uint64 tid, const SiftCell *row)
{
	SiftAggSortScan *s = arg;
	bool		quals = needs_vet(s->vet_rest, s->preds, s->npreds, row);

	if ((quals || s->ctx.h->heap != NULL) && !s->vet(s->vet_arg, NULL, tid, quals))
		return;
	s->rest_over |= !sift_proj_topk_add(s->rest, tid, row, false);
	s->nrest_rows++;
}

/* The leaves the rest of the relation is read for: what the statement reads, what its predicates test and the sort columns the merge orders by */
static int
rest_leaves(const SiftAggProjQuery *q, const SiftProjSpec *spec, int *leaves)
{
	int			n = 0;
	const int	nkeys = q->norder > 0 ? spec->nkeys : Min(spec->nkeys, 1);

	for (int i = 0; i < q->nread + nkeys; i++)
	{
		int			leaf = i < q->nread ? q->read[i] : spec->key[i - q->nread].leaf;
		bool		seen = false;

		for (int j = 0; j < n; j++)
			seen |= leaves[j] == leaf;
		if (!seen)
			leaves[n++] = leaf;
	}
	return n;
}

/* The statement's own query with its predicates, and the columns they test among the columns it reads */
static SiftAggProjQuery
query_with_preds(const SiftAggProjHost *h, const SiftAggProjQuery *rq)
{
	SiftAggProjQuery q = *rq;

	SIFT_INVARIANT(h->npreds <= SAGG_P_MAX, "a sort plan keeps at most SAGG_P_MAX keys");
	q.npred = 0;
	for (int k = 0; k < h->npreds; k++)
	{
		bool		read = false;

		q.pred[q.npred++] = sift_agg_proj_query_pred(&h->preds[k]);
		for (int i = 0; i < q.nread; i++)
			read |= q.read[i] == h->preds[k].leaf;
		if (!read)
			q.read[q.nread++] = h->preds[k].leaf;
	}
	return q;
}

static PartDead *
part_dead(const SiftAggSortScan *s, int i, const SiftProjLink *link)
{
	const SiftAggBaseParts *b = &s->ctx.base;
	const SiftPendDelIndex *px = b->seg_pdel[b->part_seg[i]];
	PartDead   *d = palloc0(sizeof(PartDead));

	sift_vis_f2_begin(&d->guard, s->ctx.h->rel, s->ctx.plan->manifest_version);
	sift_vis_f2_desc(&d->guard, s->ctx.h->heap != NULL ? &b->part[i] : NULL);
	if (s->src->serve[i].serve != SPS_OVERLAY)
		return d;
	d->pend = sift_proj_part_meets_pend(&b->part[i], px) ? px : NULL;
	d->dv_dead = sift_proj_dv_unchanged(&b->part[i], link) ? NULL : sift_agg_host_dv_dead(s->ctx.h, b, i);
	return d;
}

/* The integers the predicates on the first sort column leave (a superset: an open bound is the end of the integers); false when that column is not an integer or no predicate bounds it */
static bool
first_key_bounds(const SiftProjPartSpec *pps, const SiftProjSpec *spec, const SiftProjPred *preds, int n, int64 *lo, int64 *hi)
{
	bool		bound = false;

	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	if (pps->kinds[0] != SIFT_CELL_INT)
		return false;
	for (int i = 0; i < n; i++)
	{
		const SiftProjPred *p = &preds[i];

		if (p->leaf != spec->key[0].leaf || p->kind != SIFT_CELL_INT || p->nvals < 1)
			continue;
		switch ((SiftProjOp) p->op)
		{
			case SPO_EQ:
			case SPO_IN:
				for (int v = 0; v < p->nvals; v++)
				{
					*lo = bound ? Min(*lo, p->vals[v].i) : p->vals[v].i;
					*hi = bound ? Max(*hi, p->vals[v].i) : p->vals[v].i;
					bound = true;
				}
				break;
			case SPO_GT:
			case SPO_GE:
				*lo = Max(*lo, p->vals[0].i);
				bound = true;
				break;
			case SPO_LT:
			case SPO_LE:
				*hi = Min(*hi, p->vals[0].i);
				bound = true;
				break;
			default:
				break;
		}
	}
	return bound;
}

/* Initialize one stream of a projection part for the predicates given: sought by its marks when they bound the sort columns */
static void
init_stream(SiftAggSortScan *s, PartStream *p, SiftProjRead *read, PartDead *dead, const SiftProjPred *preds, SiftCell *row, bool stale)
{
	const SiftAggProjHost *h = s->ctx.h;
	const SiftProjSpec *spec = &s->src->spec;
	SiftAggProjSeek seek;
	MemoryContext old;
	int64		lo,
				hi;
	const SiftProjPred *stream_preds = preds;
	int			npreds = h->npreds;

	/* Stale non-key cells cannot decide a predicate; keep only sort-key preds for early stop and let row_kept vet live. */
	if (stale && npreds > 0)
	{
		SiftProjPred *key_preds = palloc_array(SiftProjPred, npreds);
		int			nk = 0;

		for (int k = 0; k < npreds; k++)
			for (int j = 0; j < spec->nkeys; j++)
				if (preds[k].leaf == spec->key[j].leaf)
				{
					key_preds[nk++] = preds[k];
					break;
				}
		stream_preds = key_preds;
		npreds = nk;
	}
	*p = (PartStream) {.cur = sift_proj_cursor_on(read, &s->pps->spec, false),
		.pps = s->pps,.first = &s->first,.preds = stream_preds,.npreds = npreds,.ncols = h->store->ncols,.row = row,
		.vet = s->vet,.vet_arg = s->vet_arg,.vet_all = s->vet_all || (stale && h->npreds > 0),.heap_vis = h->heap != NULL,.stale = stale,.dead = dead};
	old = MemoryContextSwitchTo(s->seek_cx);
	s->nseeked += sift_agg_proj_seek_plan(s->pps, spec, preds, h->npreds, &seek) && sift_proj_cursor_seek(p->cur, &seek.ks, &seek.plan);
	MemoryContextSwitchTo(old);
	MemoryContextReset(s->seek_cx);
	if (s->backward)
		sift_proj_cursor_reverse(p->cur);
	sift_proj_cursor_columns(p->cur, s->want);
	sift_proj_cursor_progressive(p->cur);
	if (first_key_bounds(s->pps, spec, preds, h->npreds, &lo, &hi))
		sift_proj_cursor_window(p->cur, lo, hi);
}

static void
open_stream(SiftAggSortScan *s, SiftProjRead *read, PartDead *dead, const SiftProjPred *preds, bool stale)
{
	PartStream *p = &s->streams[s->nstreams++];

	sift_phase_visit(sift_resource_id(agg_projection_merge, open_stream_visits, count));
	init_stream(s, p, read, dead, preds, palloc(s->ctx.h->store->ncols * sizeof(SiftCell)), stale);
	sift_proj_merge_add(s->merge, (SiftProjStream) {part_next, p});
}

typedef struct DrainOrderCtx
{
	const SiftPartDesc *base;
	int			slot;
	bool		desc;
} DrainOrderCtx;

static int
drain_order_cmp(const void *a, const void *b, void *arg)
{
	const DrainOrderCtx *c = arg;
	int			ia = *(const int *) a,
				ib = *(const int *) b;
	bool		ha = sift_part_has_time(&c->base[ia], c->slot),
				hb = sift_part_has_time(&c->base[ib], c->slot);

	if (ha != hb)
		return ha ? 1 : -1;
	if (ha)
	{
		int64		va = c->desc ? c->base[ia].time_max[c->slot] : c->base[ia].time_min[c->slot],
					vb = c->desc ? c->base[ib].time_max[c->slot] : c->base[ib].time_min[c->slot];

		if (va != vb)
			return c->desc ? (va > vb ? -1 : 1) : (va < vb ? -1 : 1);
	}
	return ia < ib ? -1 : (ia > ib ? 1 : 0);
}

/*
 * Drain served projection parts one at a time into s->rest (bounded Top-K) using a single reusable scratch context so
 * many-part tables stay within work_mem/2, stopping each part once its sorted rows cannot beat the K-th winner and
 * skipping parts whose time envelope cannot beat the K-th winner.
 */
static bool
drain_parts_topk(SiftAggSortScan *s, const SiftAggProjQuery *q, const SiftProjPred *const *preds, int nvals, uint64 nproj)
{
	const SiftAggProjHost *h = s->ctx.h;
	const int	time_slot = q->norder > 0
		? (h->store->spec.time_cols[0] == q->order[0].leaf + 1 ? 0
		   : h->store->spec.time_cols[1] == q->order[0].leaf + 1 ? 1 : -1)
		: -1;
	MemoryContext scan_cx = CurrentMemoryContext;
	MemoryContext part_cx;
	SiftCell   *row_buf;
	int		   *order = NULL;
	int			nserved = 0;

	if (q->limit == 0)
	{
		s->nparts = (int) nproj;
		return true;
	}
	if (time_slot >= 0)
	{
		DrainOrderCtx dctx = {.base = s->ctx.base.part,.slot = time_slot,.desc = q->order[0].desc};

		order = palloc_array(int, Max(s->ctx.base.n, 1));
		for (int i = 0; i < s->ctx.base.n; i++)
			if (s->src->serve[i].serve != SPS_BASE)
				order[nserved++] = i;
		qsort_arg(order, nserved, sizeof(int), drain_order_cmp, &dctx);
	}
	part_cx = sift_mem_allocset_create(scan_cx, "sift proj drain");
	row_buf = palloc(h->store->ncols * sizeof(SiftCell));
	for (int k = 0; k < (order != NULL ? nserved : s->ctx.base.n); k++)
	{
		int			i = order != NULL ? order[k] : k;
		const SiftProjLink *l,
				   *end;
		int			nlinks = 0;
		PartDead   *dead;

		if (order == NULL && s->src->serve[i].serve == SPS_BASE)
			continue;
		CHECK_FOR_INTERRUPTS();
		l = sift_proj_link_of(&s->src->parts, s->ctx.base.part[i].part_gen);
		end = s->src->parts.links + s->src->parts.nlinks;
		for (const SiftProjLink *p = l; p != NULL && p < end && p->src_gen == s->ctx.base.part[i].part_gen; p++)
			if (p->proj_gen != 0)
				nlinks++;
		if (nlinks == 0)
			continue;
		s->nparts += nlinks;
		if (time_slot >= 0 && sift_part_has_time(&s->ctx.base.part[i], time_slot))
		{
			const SiftCell *worst = sift_proj_topk_worst(s->rest);

			if (worst != NULL && !worst[q->order[0].leaf].isnull &&
				(!q->order[0].nulls_first || q->order[0].notnull))
			{
				int64		w = worst[q->order[0].leaf].i;

				if (q->order[0].desc ? s->ctx.base.part[i].time_max[time_slot] < w
					: s->ctx.base.part[i].time_min[time_slot] > w)
					continue;
			}
		}
		MemoryContextSwitchTo(part_cx);
		dead = part_dead(s, i, l);
		for (; l != NULL && l < end && l->src_gen == s->ctx.base.part[i].part_gen; l++)
		{
			SiftProjRead *read;

			if (l->proj_gen == 0)
				continue;
			read = sift_proj_read_open(s->src->rel, sift_agg_proj_part_of(s->src, l->proj_gen), SIFT_PROJ_PART_ID);
			for (int v = 0; v < nvals; v++)
			{
				PartStream	ps;
				uint64		tid;
				const SiftCell *row;

				init_stream(s, &ps, read, dead, preds[v], row_buf, s->src->serve[i].why == SPW_COL_DELTA);
				while (part_next(&ps, &tid, &row))
				{
					if (!sift_proj_topk_accepts(s->rest, tid, row))
						break;
					if (!sift_proj_topk_add(s->rest, tid, row, ps.stale))
					{
						stream_close(&ps);
						MemoryContextSwitchTo(scan_cx);
						MemoryContextDelete(part_cx);
						if (order != NULL)
							pfree(order);
						return false;
					}
				}
				stream_close(&ps);
				s->granules_skipped += ps.skipped;
				s->granules_read += ps.read;
			}
		}
		MemoryContextSwitchTo(scan_cx);
		MemoryContextReset(part_cx);
	}
	MemoryContextDelete(part_cx);
	if (order != NULL)
		pfree(order);
	return true;
}

/* One stream of each projection part of served base part i for each value of the statement's list, or one stream per projection part when it has none */
static bool
open_part_streams(SiftAggSortScan *s, int i, const SiftProjPred *const *streams, int nstreams)
{
	const SiftProjLink *l = sift_proj_link_of(&s->src->parts, s->ctx.base.part[i].part_gen);
	const SiftProjLink *end = s->src->parts.links + s->src->parts.nlinks;
	PartDead   *dead = part_dead(s, i, l);

	for (; l != NULL && l < end && l->src_gen == s->ctx.base.part[i].part_gen; l++)
	{
		SiftProjRead *read;

		if (l->proj_gen == 0)
			continue;
		read = sift_proj_read_open(s->src->rel, sift_agg_proj_part_of(s->src, l->proj_gen), SIFT_PROJ_PART_ID);

		s->nparts++;
		for (int v = 0; v < nstreams; v++)
		{
			open_stream(s, read, dead, streams[v], s->src->serve[i].why == SPW_COL_DELTA);
			for (MemoryContext c = CurrentMemoryContext->firstchild; c != s->last_child; c = c->nextchild)
				s->child_bytes += MemoryContextMemAllocated(c, false);
			s->last_child = CurrentMemoryContext->firstchild;
			if (s->child_bytes + MemoryContextMemAllocated(CurrentMemoryContext, false) > sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM) / 2)
				return false;
		}
	}
	return true;
}

/* false: the rest of the relation could not be read as cells, or its rows would not fit in work_mem */
static bool
open_streams(SiftAggSortScan *s, const SiftAggProjQuery *q)
{
	const SiftAggProjHost *h = s->ctx.h;
	const SiftProjSpec *spec = &s->src->spec;
	SiftAggSortUse use = sift_agg_sort_use(spec, q);
	int			in_idx = sift_agg_in_seek_pred_index(spec, &use, h->preds, h->npreds);
	int			nvals = 1;
	SiftProjConst *vals = NULL;
	const SiftProjPred **preds;
	int			leaves[2 * SIFT_PROJ_MAX_COLS + SAGG_P_MAX];
	int			nleaves = rest_leaves(q, spec, leaves),
				nskip;
	uint64	   *skip = sift_agg_proj_served_gens(&s->ctx, s->src, &nskip);
	uint64		nproj = 0;
	uint64		slots;
	Size		limit_bytes = sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM) / 2;
	const Size	held = MemoryContextMemAllocated(CurrentMemoryContext, true);
	Size		budget = held < limit_bytes ? limit_bytes - held : 0;
	const Size	per_stream = SIFT_MEM_INIT_BLOCK + sizeof(PartStream) + h->store->ncols * sizeof(SiftCell)
		+ sizeof(SiftProjStream) + sizeof(uint64) + sizeof(SiftCell *);
	uint64		copies = 0;
	bool		drain_topk;

	sift_phase_visit(sift_resource_id(agg_projection_merge, open_streams_visits, count));
	if (budget == 0 && q->limit < 0)
		return false;
	s->last_child = CurrentMemoryContext->firstchild;
	s->child_bytes = held - MemoryContextMemAllocated(CurrentMemoryContext, false);
	for (int i = 0; i < s->ctx.base.n; i++)
		if (s->src->serve[i].serve != SPS_BASE)
		{
			const SiftProjLink *l = sift_proj_link_of(&s->src->parts, s->ctx.base.part[i].part_gen);
			const SiftProjLink *end = s->src->parts.links + s->src->parts.nlinks;

			for (; l != NULL && l < end && l->src_gen == s->ctx.base.part[i].part_gen; l++)
				nproj++;
		}
	if (in_idx >= 0)
	{
		const SiftProjPred *in = &h->preds[in_idx];
		const uint64 bytes = (uint64) in->nvals * sizeof(*vals);
		const Size	in_budget = budget > 0 ? budget : limit_bytes;

		if (bytes > Min(MaxAllocSize, in_budget))
			return false;
		if (budget >= bytes)
			budget -= bytes;
		else
			budget = 0;
		vals = palloc(bytes);
		nvals = sift_agg_in_seek_values(in, vals);
		copies = (uint64) h->npreds * nvals;
	}
	slots = Max(nproj, 1) * nvals;
	drain_topk = q->limit >= 0 && (budget == 0 || slots > MaxAllocSize / sizeof(PartStream) ||
								   slots > budget / per_stream ||
								   copies * sizeof(SiftProjPred) > budget - slots * per_stream);

	if (copies > MaxAllocSize / sizeof(SiftProjPred) ||
		copies * sizeof(SiftProjPred) > (drain_topk ? limit_bytes : budget) ||
		(!drain_topk && (slots > MaxAllocSize / sizeof(PartStream) || slots > budget / per_stream ||
						 copies * sizeof(SiftProjPred) > budget - slots * per_stream)))
		return false;
	preds = palloc(Max((Size) nvals, 1) * sizeof(*preds)); /* check-memory: allow at most one pointer per stream slot */
	if (in_idx < 0)
		preds[0] = h->preds;
	else
	{
		SiftProjPred *pv = palloc_array(SiftProjPred, copies);

		for (int v = 0; v < nvals; v++)
		{
			SiftProjPred *one = pv + (Size) v * h->npreds;

			sift_agg_in_seek_preds(h->preds, h->npreds, in_idx, &vals[v], one);
			preds[v] = one;
		}
	}
	s->seek_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift proj seek");
	s->pps = palloc(sizeof(SiftProjPartSpec));
	sift_proj_part_spec(h->store, spec, &s->ctx.cols, s->pps);
	s->backward = use.backward;
	s->order = *spec;
	for (int k = 0; use.backward && k < s->order.nkeys; k++)
	{
		s->order.key[k].desc = !s->order.key[k].desc;
		s->order.key[k].nulls_first = !s->order.key[k].nulls_first;
	}
	s->first = s->order.key[0];
	if (use.in_merge)
		s->order = sift_agg_in_seek_order(q);
	s->want = palloc0(Max(s->pps->nlay, 1) * sizeof(bool));
	for (int i = 0; i < s->pps->nlay; i++)
		for (int j = 0; j < nleaves; j++)
			s->want[i] |= s->pps->lay[i].leaf == leaves[j];
	s->rest = sift_proj_topk_new(&s->order, &s->ctx.cols, h->store->ncols, q->limit);
	s->nbase = s->ctx.base.n - nskip;
	if (drain_topk)
	{
		s->merge = sift_proj_merge_new(&s->order, &s->ctx.cols, q->limit, 1);
		SIFT_F2_GATE(SIFT_F2_GATE_PROJ_SCAN_REST);
		if (!sift_agg_host_scan_rest(h, s->ctx.plan, skip, nskip, leaves, nleaves, rest_row, s) || s->rest_over)
			return false;
		if (!drain_parts_topk(s, q, preds, nvals, nproj))
			return false;
		MemoryContextDelete(s->seek_cx);
		sift_proj_merge_add(s->merge, sift_proj_topk_stream(s->rest));
		return true;
	}
	s->streams = palloc(Max(slots, 1) * sizeof(PartStream));
	s->merge = sift_proj_merge_new(&s->order, &s->ctx.cols, q->limit, slots + 1);
	for (int i = 0; i < s->ctx.base.n; i++)
		if (s->src->serve[i].serve != SPS_BASE)
		{
			CHECK_FOR_INTERRUPTS();
			if (!open_part_streams(s, i, preds, nvals))
				return false;
		}
	if (MemoryContextMemAllocated(CurrentMemoryContext, true) > sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM) / 2)
		return false;
	MemoryContextDelete(s->seek_cx);
	SIFT_F2_GATE(SIFT_F2_GATE_PROJ_SCAN_REST);
	if (!sift_agg_host_scan_rest(h, s->ctx.plan, skip, nskip, leaves, nleaves, rest_row, s) || s->rest_over)
		return false;
	sift_proj_merge_add(s->merge, sift_proj_topk_stream(s->rest));
	return true;
}

SiftAggSortScan *
sift_agg_proj_sort_begin(const SiftAggProjHost *h, const SiftAggProjQuery *rq, SiftAggSortVetFn vet, void *vet_arg, bool vet_all, MemoryContext cx)
{
	MemoryContext scan_cx = sift_mem_allocset_create(cx, "sift projection streams");
	MemoryContext old = MemoryContextSwitchTo(scan_cx);
	SiftAggSortScan *s = palloc0(sizeof(SiftAggSortScan));
	SiftAggProjQuery q = query_with_preds(h, rq);
	SiftAggProjChoice ch;

	if (!sift_agg_proj_ctx_open(&s->ctx, h))
		goto none;
	ch = sift_agg_proj_ctx_choose(&s->ctx, &q);
	if (ch.cand < 0)
		goto none;
	s->src = &s->ctx.src[ch.cand];
	if (q.norder > 0 && !sift_agg_sort_use(&s->src->spec, &q).order)
		goto none_open;
	s->preds = h->preds;
	s->npreds = h->npreds;
	s->vet = vet;
	s->vet_arg = vet_arg;
	s->vet_all = vet_all;
	s->vet_rest = vet_all || (h->derived != NULL && RelationGetIndexPredicate(h->derived) != NIL);
	if (open_streams(s, &q))
	{
		if (h->derived != NULL)
			pgstat_count_index_scan(h->derived);
		MemoryContextSwitchTo(old);
		return s;
	}
none_open:
	sift_agg_proj_sort_end(s);
none:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scan_cx);
	return NULL;
}

bool
sift_agg_proj_sort_next(SiftAggSortScan *s, uint64 *tid, const SiftCell **row)
{
	return sift_proj_merge_next(s->merge, tid, row);
}

SiftVisF2Guard *
sift_agg_proj_sort_guard(const SiftAggSortScan *s)
{
	PartStream *p = sift_proj_merge_source(s->merge);

	return p >= s->streams && p < s->streams + s->nstreams ? &p->dead->guard : NULL;
}

bool
sift_agg_proj_sort_cells_current(const SiftAggSortScan *s)
{
	void	   *src = sift_proj_merge_source(s->merge);
	PartStream *p = src;

	if (src == s->rest)
		return !sift_proj_topk_stale(s->rest);
	return p < s->streams || p >= s->streams + s->nstreams || !p->stale;
}

const char *
sift_agg_proj_sort_name(const SiftAggSortScan *s)
{
	return s->src->name;
}

SiftAggSortStats
sift_agg_proj_sort_stats(const SiftAggSortScan *s)
{
	SiftAggSortStats st = {.nparts = s->nparts,.nbase = s->nbase,.nrest_rows = s->nrest_rows,.nseeked = s->nseeked,
		.granules_skipped = s->granules_skipped,.granules_read = s->granules_read};

	for (int i = 0; i < s->nstreams; i++)
	{
		const PartStream *p = &s->streams[i];
		uint32		skipped = p->skipped,
					read = p->read;

		if (p->cur != NULL)
			sift_proj_cursor_stats(p->cur, &skipped, &read);
		st.granules_skipped += skipped;
		st.granules_read += read;
	}
	return st;
}

void
sift_agg_proj_sort_end(SiftAggSortScan *s)
{
	for (int i = 0; i < s->nstreams; i++)
		stream_close(&s->streams[i]);
	if (s->merge != NULL)
		sift_proj_merge_free(s->merge);
	if (s->rest != NULL)
		sift_proj_topk_free(s->rest);
	pfree(s);
}
