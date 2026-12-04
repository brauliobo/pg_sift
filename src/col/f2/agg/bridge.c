/*
 * col/f2/agg/bridge.c - what the index of format major 2 gives the operators of Sift Aggregate (agg/vexpr.h): which indexes and leaves it holds, how its parts are sorted, and the source of batches it opens.
 *
 * A source reads the partitions in key order. Of a partition it reads the rows its slab holds and the granules of each of its parts the quals' bounds leave (the zones of the leaf tell; a part
 * is passed over whole by the time bounds of its descriptor), one granule at a time. Unsorted, the runs of a partition are read one after the other, in slices of SIFT_VEC_LEN rows; sorted, a partition of
 * more than one run is merged by the sort key of the index (and the address) one row at a time, so that the batches come in the order of the keys. A batch holds the rows no deletion
 * vector or pending delete removed, that the quals pass (they are tried before the heap is looked at) and that the heap shows to the snapshot; the tag of a row is its address.
 */
#include "postgres.h"

#include "access/genam.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/sip.h"
#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/marks.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/read.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/pred/pred.h"
#include "col/f2/part/format.h"
#include "core/errctx.h"
#include "core/f2/par_part.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "core/sift.h"

/* ---- the runs of a partition ---- */

typedef struct F2Run
{
	F2AggPart   *part;			/* NULL: the slab */
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;		/* NULL: the slab */
	const SiftPendDelIndex *px;
	MemoryContext cx;			/* the granule in cur, reset when the next is read */
	uint32		g;				/* the next granule to read */
	SiftF2Spans spans;
	int			nspans;
	int			span;			/* the span of the next granule */
	F2AggGran	cur;
	int			pos;
	bool		live;
	bool		opened;
	SiftZone  **zones;			/* per bound, the zones of its leaf over the granules; NULL: the part keeps none */
	SiftZone   *sip_zones;		/* zones of the join-filter key leaf; NULL: no runtime SIP filter */
} F2Run;

struct F2Src
{
	SiftAggSource base;
	MemoryContext cx;
	MemoryContext batch_cx;		/* the strings a merged batch holds */
	MemoryContext part_cx;		/* the runs of the current partition */
	MemoryContext run_cx;		/* reusable context for one unsorted run at a time */
	MemoryContext gran_cx;		/* reusable context for one unsorted granule at a time */
	F2AggCtx    *c;
	SiftAggInput in;
	SiftAggVexpr quals;
	bool		has_quals;
	bool		sorted;
	SiftVexprCtx *vctx;
	int			nleaves;
	int			leaves[SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES + SIFT_AGG_MAX_MASKS + SIFT_KEY_ORDER_MAX];
	int			leaf[SIFT_AGG_MAX_COLS];
	int			mleaf[SIFT_AGG_MAX_MASKS];
	int			bound_leaf[SIFT_AGG_MAX_BOUNDS];
	int			sip_leaf;		/* leaf id of the runtime SIP join key, or -1 */
	SiftF2TimeWin win;
	SiftF2KeySet keys;			/* the integers of the lead key the bounds of the quals leave */
	SiftKeyPlan keyplan;		/* and the ranges of the whole key they leave */
	bool		possible;		/* false: none */
	SiftAggSkipStats skips;
	int			pi;				/* the next partition */
	F2Run	   *runs;			/* the slab and every part of the partition, in part_cx */
	int			nruns;
	int		   *heap;			/* the runs that have a row, the one whose row comes first at the top (merged sources) */
	int			nheap;
	bool		heap_ready;
	int			cur_run;		/* the run an unsorted source reads */
	/* the batch */
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	void	   *data[SIFT_AGG_MAX_COLS];
	uint64	   *valid[SIFT_AGG_MAX_COLS];
	uint64	   *nan[SIFT_AGG_MAX_COLS];	/* of a numeric column: the rows that hold a NaN, which valid says are NULL */
	bool		has_nan[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];	/* of a SVEC_DATUM column: its type, whose datum its head leaf and lanes make */
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVexprMaskIn masks[SIFT_AGG_MAX_MASKS];
	uint64	   *mbits[SIFT_AGG_MAX_MASKS];
	uint64	   *mvalid[SIFT_AGG_MAX_MASKS];
	uint64		live_mask[SIFT_VEC_WORDS];
	uint64		mask[SIFT_VEC_WORDS];
	uint64		tag[SIFT_VEC_LEN];
	const SiftSourceParState *par;
	uint32		par_ref;
	uint64		par_base;
	F2Run		par_run;
	SiftPartitionEntry par_e;
	SiftPartDesc par_d;
	uint64		par_px_part;
	const SiftPendDelIndex *par_px;
	bool		par_have_px;
};

typedef struct F2Src F2Src;

/* The units the bounds of the quals on the lead key column leave: a partition or a part whose keys lie outside them holds no row that passes */
static void
key_set_init(F2Src *s)
{
	const SiftF2Rel *f = s->c->f;
	SiftColPred preds[2 * SIFT_AGG_MAX_BOUNDS + SIFT_AGG_MAX_INSETS];
	SiftColValue vals[2 * SIFT_AGG_MAX_BOUNDS] = {0};
	int			n = 0;

	for (int b = 0; f->nkey > 0 && b < s->quals.nbounds; b++)
	{
		const SiftAggBound *bd = &s->quals.bound[b];

		if (bd->has_lo)
		{
			vals[n].v.i = bd->lo;
			preds[n] = (SiftColPred) {.col = s->bound_leaf[b],.op = SIFT_COLOP_GE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
		if (bd->has_hi)
		{
			vals[n].v.i = bd->hi;
			preds[n] = (SiftColPred) {.col = s->bound_leaf[b],.op = SIFT_COLOP_LE,.nvals = 1,.vals = &vals[n]};
			n++;
		}
	}
	for (int i = 0; f->nkey > 0 && i < s->quals.ninsets; i++)
	{
		const SiftAggInSet *in = &s->quals.inset[i];
		const int	leaf = s->leaf[in->slot];

		for (int k = 0; k < f->nkey; k++)
			if (leaf == f->key_cols[k])
			{
				SiftColValue *values = palloc0(Max(in->n, 1) * sizeof(SiftColValue));

				for (int j = 0; j < in->n; j++)
					values[j].v.i = in->vals[j];
				preds[n++] = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_IN,.nvals = in->n,.vals = values};
				break;
			}
	}
	s->possible = sift_f2_key_set(s->c->index, f, preds, n, &s->keys);
	sift_f2_key_plan(f, s->c->schema->cols, preds, n, &s->keys, &s->keyplan);
	s->possible = s->possible && s->keyplan.state != SIFT_KEY_PLAN_EMPTY;
	for (int i = 0; i < n; i++)
		if (preds[i].op == SIFT_COLOP_IN)
			pfree((void *) preds[i].vals);
}

bool
sift_f2_agg_eval_entry_meets_keys(const F2Eval *s, const SiftPartitionEntry *e)
{
	return s->possible && sift_f2_entry_overlaps(e, &s->keys);
}

bool
sift_f2_agg_eval_part_meets_keys(const F2Eval *s, const SiftPartDesc *d)
{
	return s->possible && sift_f2_part_overlaps(d, &s->keys);
}

SiftAggSkipStats *
sift_f2_agg_eval_skips(F2Eval *s)
{
	return &s->skips;
}

static size_t
elem_size(SiftVecType t)
{
	return t == SVEC_I32 ? sizeof(int32) : t == SVEC_BOOL ? sizeof(uint8) : t == SVEC_STRVIEW ? sizeof(SiftStrView) : sizeof(int64);
}

static void
leaves_of(F2Src *s, const SiftColRel *r, const SiftF2Rel *f)
{
	for (int i = 0; i < s->in.ncols; i++)
	{
		const int	lanes = s->in.col[i].type == SVEC_DATUM ? sift_col_def_value_lanes(&r->schema->cols[r->first[s->in.col[i].attno]]) : 1;

		s->leaf[i] = r->first[s->in.col[i].attno];
		for (int k = 0; k < lanes; k++)
			s->leaves[s->nleaves++] = s->leaf[i] + k;
	}
	for (int m = 0; m < s->in.nmasks; m++)
	{
		const SiftAggInMask *im = &s->in.mask[m];

		s->mleaf[m] = im->key == NULL ? r->first[im->attno] : sift_f2_key_leaf(f, im->attno, im->key, strlen(im->key));
		s->leaves[s->nleaves++] = s->mleaf[m];
	}
	for (int k = 0; s->sorted && k < f->nkey; k++)
		s->leaves[s->nleaves++] = f->key_cols[k];
	for (int b = 0; b < s->quals.nbounds; b++)
		s->bound_leaf[b] = s->leaf[s->quals.bound[b].slot];
	s->sip_leaf = s->in.sip != NULL && s->in.sip_slot >= 0 && s->in.sip_slot < s->in.ncols ? s->leaf[s->in.sip_slot] : -1;
}

/* The window of the time columns the quals' bounds leave */
static void
time_window(F2Src *s)
{
	const SiftF2Rel *f = s->c->f;

	for (int b = 0; b < s->quals.nbounds; b++)
		for (int t = 0; t < SIFT_MANIFEST_TIME_COLS; t++)
		{
			const SiftAggBound *bd = &s->quals.bound[b];

			if (f->spec.time_cols[t] != s->bound_leaf[b] + 1)
				continue;
			s->win.use[t] = true;
			s->win.lo[t] = bd->has_lo ? Max(s->win.lo[t], bd->lo) : s->win.lo[t];
			s->win.hi[t] = bd->has_hi ? Min(s->win.hi[t], bd->hi) : s->win.hi[t];
		}
}

/* ---- granules ---- */

/* The zones of the leaves of the quals' bounds (zones[b] for bound b, NULL: none kept) say no row of a granule of nrows rows can pass them */
bool
sift_f2_agg_ruled_out(const F2Eval *s, SiftZone *const *zones, uint32 g, uint32 nrows)
{
	for (int b = 0; b < s->quals.nbounds; b++)
	{
		const SiftAggBound *bd = &s->quals.bound[b];
		const SiftZone *z = zones[b] != NULL ? &zones[b][g] : NULL;

		if (z == NULL || (z->flags & SIFT_ZONE_NONE))
			continue;
		if ((bd->has_lo && z->max < bd->lo) || (bd->has_hi && z->min > bd->hi) || z->nnull >= nrows)
			return true;
	}
	return false;
}

static bool
run_next_granule(F2Src *s, F2Run *r)
{
	MemoryContextReset(r->cx);
	r->pos = 0;
	if (r->part == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(r->cx);

		if (r->g++ > 0)
		{
			MemoryContextSwitchTo(old);
			return r->live = false;
		}
		f2agg_slab(s->c, r->e, NULL, s->sorted, s->leaves, s->nleaves, &r->cur);
		MemoryContextSwitchTo(old);
		return r->live = r->cur.n > 0;
	}
	while (r->span < r->nspans)
	{
		uint32		g;
		MemoryContext old;

		r->g = Max(r->g, r->spans.items[r->span][0]);
		if (r->g >= r->spans.items[r->span][1])
		{
			r->span++;
			continue;
		}
		g = r->g++;
		if (sift_f2_agg_ruled_out(s, r->zones, g, r->part->dir[g].nrows))
		{
			s->skips.granules++;
			continue;
		}
		if (r->sip_zones != NULL && sift_zone_has_int_range(&r->sip_zones[g]) &&
			!sift_sip_probe_granule(s->in.sip, r->sip_zones[g].min, r->sip_zones[g].max, s->in.sip_stats))
		{
			s->skips.granules++;
			continue;
		}
		old = MemoryContextSwitchTo(r->cx);
		f2agg_granule(s->c, r->part, g, s->leaves, s->nleaves, &r->cur);
		MemoryContextSwitchTo(old);
		return r->live = true;
	}
	return r->live = false;
}

static void
run_close(F2Src *s, F2Run *r)
{
	f2agg_part_close(r->part);
	r->part = NULL;
	if (r->spans.items != NULL)
		sift_f2_spans_release(&r->spans);
	r->spans.items = NULL;
	r->nspans = 0;
	if (r->zones != NULL)
	{
		pfree(r->zones);
		r->zones = NULL;
	}
	r->sip_zones = NULL;
	if (r->cx != NULL)
	{
		if (r->cx == s->gran_cx)
			MemoryContextReset(s->gran_cx);
		else
			MemoryContextDelete(r->cx);
		r->cx = NULL;
	}
	r->live = false;
	r->opened = false;
}

static void
run_open(F2Src *s, F2Run *r, MemoryContext owner, MemoryContext gran_cx)
{
	MemoryContext old = MemoryContextSwitchTo(owner);

	if (r->d != NULL)
	{
		r->part = f2agg_part_open(s->c, r->e, r->d, r->px);
		r->zones = MemoryContextAllocZero(owner, Max(s->quals.nbounds, 1) * sizeof(SiftZone *));
		for (int b = 0; b < s->quals.nbounds; b++)
			r->zones[b] = f2agg_zones(s->c, r->part, s->bound_leaf[b]);
		r->sip_zones = s->sip_leaf >= 0 ? f2agg_zones(s->c, r->part, s->sip_leaf) : NULL;
		r->nspans = sift_f2_granule_spans(s->c->index, r->part->part, s->c->f, &s->keys, &s->keyplan, &r->spans, owner);
	}
	r->cx = gran_cx;
	r->opened = true;
	MemoryContextSwitchTo(old);
}

/* The runs of the next partition the bounds leave; false when there is none */
static bool
partition_open(F2Src *s)
{
	const SiftPlanSnapshot *plan = s->c->plan;

	while (s->pi < plan->npartitions)
	{
		const SiftPartitionEntry *e = &plan->partitions[s->pi];
		const SiftPlanPartList *list = &plan->partlists[s->pi++];
		const SiftPendDelIndex *px;
		MemoryContext old;

		if (!sift_f2_agg_eval_entry_meets_keys(s, e) || (e->l0_slab_blk == InvalidBlockNumber && !f2agg_entry_meets_time(s->c, e, &s->win)))
		{
			s->skips.partitions++;
			continue;
		}
		MemoryContextReset(s->part_cx);
		if (s->run_cx != NULL)
			MemoryContextReset(s->run_cx);
		if (s->gran_cx != NULL)
			MemoryContextReset(s->gran_cx);
		s->nruns = 0;
		s->heap_ready = false;
		old = MemoryContextSwitchTo(s->part_cx);
		s->runs = palloc((list->nparts + 1) * sizeof(F2Run));
		s->heap = palloc((list->nparts + 1) * sizeof(int));
		px = f2agg_pending(s->c, e);
		if (e->l0_slab_blk != InvalidBlockNumber)
			s->runs[s->nruns++] = (F2Run) {.e = e,.px = px};
		for (int j = 0; j < list->nparts; j++)
			if (f2agg_part_meets_time(s->c, e, &list->parts[j], &s->win) && sift_f2_agg_eval_part_meets_keys(s, &list->parts[j]))
				s->runs[s->nruns++] = (F2Run) {.e = e,.d = &list->parts[j],.px = px};
			else
				s->skips.parts++;
		MemoryContextSwitchTo(old);
		s->cur_run = 0;
		if (s->sorted && s->nruns > 1)
		{
			for (int i = 0; i < s->nruns; i++)
			{
				run_open(s, &s->runs[i], s->part_cx, sift_mem_allocset_create(s->part_cx, "sift f2 run"));
				if (!run_next_granule(s, &s->runs[i]))
					run_close(s, &s->runs[i]);
			}
		}
		if (s->nruns > 0)
			return true;
	}
	return false;
}

/* ---- the batch ---- */

static SiftStrView
strview_of(const char *p, uint32 len)
{
	SiftStrView v = {.len = len};

	if (len == 0)
		return v;
	memcpy(v.prefix, p, Min(len, 4));
	if (len <= 12)
		memcpy(v.u.tail, p + 4, len > 4 ? len - 4 : 0);
	else
		v.u.ptr = p;
	return v;
}

static inline void
set_bit(uint64 *w, int k, bool v)
{
	w[k >> 6] |= (uint64) v << (k & 63);
}

/* Rows r0 .. r0 + n of granule g into batch rows k0 ..; own_strs: the strings go to memory of the batch (the granule is not there when the batch is given) */
static void
fill_rows(F2Src *s, const F2AggGran *g, int r0, int n, int k0, bool own_strs)
{
	for (int i = 0; i < s->in.ncols; i++)
	{
		const ColView *v = &g->views[s->leaf[i]];
		const SiftAggInCol *ic = &s->in.col[i];

		if (ic->type == SVEC_DATUM)
		{
			for (int j = 0; j < n; j++)
				set_bit(s->valid[i], k0 + j, sift_f2_index_datum(&s->c->schema->cols[s->leaf[i]], ic->typid, s->typlen[i], s->typbyval[i], v, r0 + j, s->batch_cx,
															   &((Datum *) s->data[i])[k0 + j]));
			continue;
		}
		for (int j = 0; j < n; j++)
		{
			const int	r = r0 + j,
						k = k0 + j;
			const bool	ok = !v->isnull[r];

			set_bit(s->valid[i], k, ok);
			SIFT_INVARIANT(ok || ic->typid != NUMERICOID || v->tag == NULL || v->tag[r] != SIFT_COLTAG_NUMBER, "a numeric read as a scaled integer holds no number outside its typmod");
			if (!ok && ic->typid == NUMERICOID && v->tag != NULL && v->tag[r] == SIFT_COLTAG_UNSURE)
			{
				set_bit(s->nan[i], k, true);
				s->has_nan[i] = true;
			}
			switch (ic->type)
			{
				case SVEC_I32:
					((int32 *) s->data[i])[k] = ok ? (int32) v->i[r] : 0;
					break;
				case SVEC_BOOL:
					((uint8 *) s->data[i])[k] = ok && v->i[r] != 0;
					break;
				case SVEC_F64:
					((double *) s->data[i])[k] = ok ? v->f[r] : 0;
					break;
				case SVEC_STRVIEW:
					{
						const char *p = ok ? v->s[r] : NULL;

						if (ok && own_strs && v->slen[r] > 12)
							p = memcpy(MemoryContextAlloc(s->batch_cx, v->slen[r]), p, v->slen[r]);
						((SiftStrView *) s->data[i])[k] = strview_of(p, ok ? v->slen[r] : 0);
					}
					break;
				default:
					((int64 *) s->data[i])[k] = ok ? v->i[r] : 0;
			}
		}
	}
	for (int m = 0; m < s->in.nmasks; m++)
	{
		const ColView *v = &g->views[s->mleaf[m]];

		for (int j = 0; j < n; j++)
		{
			const bool	key = s->in.mask[m].key != NULL;

			set_bit(s->mvalid[m], k0 + j, key || !v->isnull[r0 + j]);
			set_bit(s->mbits[m], k0 + j, key ? v->keyp[r0 + j] : v->i[r0 + j] != 0);
		}
	}
	for (int j = 0; j < n; j++)
		s->tag[k0 + j] = g->tid[r0 + j];
}

static void
batch_reset(F2Src *s)
{
	MemoryContextReset(s->batch_cx);
	for (int i = 0; i < s->in.ncols; i++)
	{
		memset(s->valid[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset(s->nan[i], 0, SIFT_VEC_WORDS * sizeof(uint64));
		s->has_nan[i] = false;
	}
	for (int m = 0; m < s->in.nmasks; m++)
	{
		memset(s->mbits[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
		memset(s->mvalid[m], 0, SIFT_VEC_WORDS * sizeof(uint64));
	}
}

static void
cover_zone(F2Src *s, int n)
{
	int64		lo = INT64_MAX,
				hi = INT64_MIN;

	for (int i = 0; s->quals.zone != NULL && i < s->in.ncols; i++)
		if (s->in.col[i].typid == TIMESTAMPTZOID)
			for (int k = 0; k < n; k++)
				if ((s->valid[i][k >> 6] >> (k & 63)) & 1)
				{
					lo = Min(lo, ((int64 *) s->data[i])[k]);
					hi = Max(hi, ((int64 *) s->data[i])[k]);
				}
	if (lo <= hi)
		zone_cover(s->quals.zone, lo, hi);
}

/* The batch of n rows with the rows of live_mask: the quals first, then the heap; false when no row is left */
static bool
batch_finish(F2Src *s, int n, SiftAggBatch *out)
{
	uint16		left;

	for (int i = 0; i < s->in.ncols; i++)
	{
		const SiftAggInCol *ic = &s->in.col[i];

		s->vec[i] = (SiftVec) {.data = s->data[i],.valid = s->valid[i],.nan = s->has_nan[i] ? s->nan[i] : NULL,.len = (uint16) n,.all_valid = false,.dense = true,.type = ic->type,.scale = ic->scale};
	}
	for (int m = 0; m < s->in.nmasks; m++)
		s->masks[m] = (SiftVexprMaskIn) {.bits = s->mbits[m],.valid = s->mvalid[m]};
	*out = (SiftAggBatch) {.n = (uint16) n,.col = s->vec,.masks = s->masks,.mask = s->live_mask,.tag = s->tag};
	cover_zone(s, n);
	left = sift_agg_vexpr_filter(s->vctx, s->has_quals ? &s->quals : NULL, out, s->mask);
	for (int w = 0; left > 0 && w < (n + 63) / 64; w++)
		for (uint64 bits = s->mask[w]; bits != 0; bits &= bits - 1)
		{
			const int	k = w * 64 + __builtin_ctzll(bits);

			if (!f2agg_row_visible(s->c, s->tag[k]))
			{
				s->mask[w] &= ~(UINT64CONST(1) << (k & 63));
				left--;
			}
		}
	out->mask = s->mask;
	return left > 0;
}

/* ---- unsorted: the runs one after the other, a granule in slices ---- */

static int
slice_granule(F2Src *s, F2Run *r)
{
	const int	n = Min(SIFT_VEC_LEN, r->cur.n - r->pos);

	batch_reset(s);
	fill_rows(s, &r->cur, r->pos, n, 0, false);
	memset(s->live_mask, 0, sizeof(s->live_mask));
	memcpy(s->live_mask, r->cur.live + r->pos / 64, (n + 63) / 64 * sizeof(uint64));
	if (n & 63)
		s->live_mask[n / 64] &= (UINT64CONST(1) << (n & 63)) - 1;
	r->pos += n;
	return n;
}

static int
slice_next(F2Src *s)
{
	for (;;)
	{
		F2Run	   *r;

		if (s->cur_run >= s->nruns)
		{
			s->nruns = 0;
			return 0;
		}
		r = &s->runs[s->cur_run];
		if (!r->opened)
		{
			if (s->run_cx == NULL)
				s->run_cx = sift_mem_allocset_create(s->cx, "sift f2 agg run");
			if (s->gran_cx == NULL)
				s->gran_cx = sift_mem_allocset_create(s->cx, "sift f2 agg granule");
			MemoryContextReset(s->gran_cx);
			MemoryContextReset(s->run_cx);
			run_open(s, r, s->run_cx, s->gran_cx);
			run_next_granule(s, r);
		}
		if (!r->live || r->pos >= r->cur.n)
		{
			if (!r->live || !run_next_granule(s, r))
			{
				run_close(s, r);
				s->cur_run++;
			}
			continue;
		}
		return slice_granule(s, r);
	}
}

static bool
par_next_granule(F2Src *s)
{
	F2Run	   *r = &s->par_run;

	if (s->run_cx == NULL)
		s->run_cx = sift_mem_allocset_create(s->cx, "sift f2 agg par run");
	if (s->gran_cx == NULL)
		s->gran_cx = sift_mem_allocset_create(s->cx, "sift f2 agg par gran");
	for (;;)
	{
		const uint64 u = __atomic_fetch_add(s->par->next_unit, 1, __ATOMIC_RELAXED);
		const SiftParPartRef *ref = NULL;

		while (s->par_ref < s->par->nrefs)
		{
			const SiftParPartRef *cand = (const SiftParPartRef *) ((const char *) s->par->refs + (Size) s->par_ref * s->par->ref_bytes);

			if (u < s->par_base + cand->hdr.ngranules)
			{
				ref = cand;
				break;
			}
			s->par_base += cand->hdr.ngranules;
			s->par_ref++;
		}
		if (ref == NULL)
		{
			run_close(s, r);
			return false;
		}
		if (!s->par_have_px || s->par_px_part != ref->part_id)
		{
			s->par_e = (SiftPartitionEntry) {.part_id = ref->part_id,.l0_slab_blk = ref->l0_slab_blk,.pend_del_blk = ref->pend_del_blk,
				.flags = ref->entry_flags,.manifest_gen = ref->manifest_gen,.manifest_blk = ref->manifest_blk};
			s->par_px = f2agg_pending(s->c, &s->par_e);
			s->par_px_part = ref->part_id;
			s->par_have_px = true;
		}
		if (ref->hdr.flags & SIFT_PAR_PART_L0_SLAB)
		{
			MemoryContext old;

			run_close(s, r);
			MemoryContextReset(s->gran_cx);
			old = MemoryContextSwitchTo(s->gran_cx);
			s->par_e.l0_slab_blk = ref->l0_slab_blk;
			f2agg_slab(s->c, &s->par_e, s->par_px, false, s->leaves, s->nleaves, &r->cur);
			MemoryContextSwitchTo(old);
			r->pos = 0;
			r->live = r->cur.n > 0;
			if (r->live)
				return true;
			continue;
		}
		if (!r->opened || s->par_d.part_gen != ref->desc.part_gen || s->par_e.part_id != ref->part_id)
		{
			MemoryContext old;

			run_close(s, r);
			MemoryContextReset(s->run_cx);
			s->par_e = (SiftPartitionEntry) {.part_id = ref->part_id,.l0_slab_blk = ref->l0_slab_blk,.pend_del_blk = ref->pend_del_blk,
				.flags = ref->entry_flags,.manifest_gen = ref->manifest_gen,.manifest_blk = ref->manifest_blk};
			s->par_d = ref->desc;
			old = MemoryContextSwitchTo(s->run_cx);
			r->part = f2agg_part_open(s->c, &s->par_e, &s->par_d, s->par_px);
			r->zones = MemoryContextAllocZero(s->run_cx, Max(s->quals.nbounds, 1) * sizeof(SiftZone *));
			for (int b = 0; b < s->quals.nbounds; b++)
				r->zones[b] = f2agg_zones(s->c, r->part, s->bound_leaf[b]);
			r->sip_zones = s->sip_leaf >= 0 ? f2agg_zones(s->c, r->part, s->sip_leaf) : NULL;
			r->cx = s->gran_cx;
			r->opened = true;
			MemoryContextSwitchTo(old);
		}
		{
			const uint32 g = ref->g_base + (uint32) (u - s->par_base);
			MemoryContext old;

			if (sift_f2_agg_ruled_out(s, r->zones, g, r->part->dir[g].nrows) ||
				(r->sip_zones != NULL && sift_zone_has_int_range(&r->sip_zones[g]) &&
				 !sift_sip_probe_granule(s->in.sip, r->sip_zones[g].min, r->sip_zones[g].max, s->in.sip_stats)))
			{
				s->skips.granules++;
				continue;
			}
			MemoryContextReset(s->gran_cx);
			old = MemoryContextSwitchTo(s->gran_cx);
			f2agg_granule(s->c, r->part, g, s->leaves, s->nleaves, &r->cur);
			MemoryContextSwitchTo(old);
			r->pos = 0;
			r->live = r->cur.n > 0;
			if (r->live)
				return true;
		}
	}
}

/* ---- sorted: the runs of a partition merged by the sort key of the index and the address ---- */

static int
cmp_cell(const ColView *a, int ra, const ColView *b, int rb)
{
	const bool	na = a->isnull[ra],
				nb = b->isnull[rb];

	if (na || nb)
		return na == nb ? 0 : na ? 1 : -1;
	if (a->kind == SIFT_CELL_INT)
		return a->i[ra] < b->i[rb] ? -1 : a->i[ra] > b->i[rb];
	if (a->kind == SIFT_CELL_F8)
		return sift_f2_f8_cmp(a->f[ra], b->f[rb]);
	{
		const int	c = memcmp(a->s[ra], b->s[rb], Min(a->slen[ra], b->slen[rb]));

		return c != 0 ? c : a->slen[ra] < b->slen[rb] ? -1 : a->slen[ra] > b->slen[rb];
	}
}

static int
cmp_rows(const F2Src *s, const F2Run *a, const F2Run *b)
{
	const SiftF2Rel *f = s->c->f;

	for (int k = 0; k < f->nkey; k++)
	{
		const int	c = cmp_cell(&a->cur.views[f->key_cols[k]], a->pos, &b->cur.views[f->key_cols[k]], b->pos);

		if (c != 0)
			return c;
	}
	return a->cur.tid[a->pos] < b->cur.tid[b->pos] ? -1 : a->cur.tid[a->pos] > b->cur.tid[b->pos];
}

static bool
run_live_row(F2Src *s, F2Run *r)
{
	while (r->live && r->pos < r->cur.n)
	{
		if ((r->cur.live[r->pos >> 6] >> (r->pos & 63)) & 1)
			return true;
		r->pos++;
	}
	return r->live && run_next_granule(s, r) && run_live_row(s, r);
}

/* The run whose row comes first; runs of equal rows (an address is one row) by their place */
static bool
heap_before(const F2Src *s, int a, int b)
{
	const int	c = cmp_rows(s, &s->runs[a], &s->runs[b]);

	return c < 0 || (c == 0 && a < b);
}

static void
heap_down(F2Src *s, int i)
{
	for (;;)
	{
		int			l = 2 * i + 1,
					m = i,
					t;

		if (l < s->nheap && heap_before(s, s->heap[l], s->heap[m]))
			m = l;
		if (l + 1 < s->nheap && heap_before(s, s->heap[l + 1], s->heap[m]))
			m = l + 1;
		if (m == i)
			return;
		t = s->heap[i];
		s->heap[i] = s->heap[m];
		s->heap[m] = t;
		i = m;
	}
}

static void
heap_build(F2Src *s)
{
	s->nheap = 0;
	for (int i = 0; i < s->nruns; i++)
		if (run_live_row(s, &s->runs[i]))
			s->heap[s->nheap++] = i;
		else
			run_close(s, &s->runs[i]);
	for (int i = s->nheap / 2 - 1; i >= 0; i--)
		heap_down(s, i);
	s->heap_ready = true;
}

/* The rows of the runs of the partition in order, a batch of at most SIFT_VEC_LEN; fewer when the partition ends */
static int
merge_next(F2Src *s)
{
	int			n = 0;

	batch_reset(s);
	memset(s->live_mask, 0, sizeof(s->live_mask));
	if (!s->heap_ready)
		heap_build(s);
	while (n < SIFT_VEC_LEN && s->nheap > 0)
	{
		F2Run	   *best = &s->runs[s->heap[0]];

		fill_rows(s, &best->cur, best->pos++, 1, n, true);
		set_bit(s->live_mask, n++, true);
		if (!run_live_row(s, best))
		{
			run_close(s, best);
			s->heap[0] = s->heap[--s->nheap];
		}
		heap_down(s, 0);
	}
	if (s->nheap == 0)
	{
		s->nruns = 0;
		s->heap_ready = false;
	}
	return n;
}

static bool
src_batch(F2Src *s, SiftAggBatch *out)
{
	if (s->par != NULL)
	{
		for (;;)
		{
			if ((!s->par_run.live || s->par_run.pos >= s->par_run.cur.n) && !par_next_granule(s))
				return false;
			if (batch_finish(s, slice_granule(s, &s->par_run), out))
				return true;
		}
	}
	for (;;)
	{
		int			n;

		if (s->nruns == 0 && !partition_open(s))
			return false;
		n = s->sorted && s->nruns > 1 ? merge_next(s) : slice_next(s);
		if (n > 0 && batch_finish(s, n, out))
			return true;
	}
}

static bool
src_next(SiftAggSource *base, SiftAggBatch *out)
{
	F2Src	   *s = (F2Src *) base;
	SiftErrCtx	ctx;
	bool		got;

	sift_errctx_push(&ctx, RelationGetRelid(s->c->index));
	got = src_batch(s, out);
	sift_errctx_pop(&ctx);
	return got;
}

static bool
src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	return f2agg_fetch(((F2Src *) base)->c, tag, attnos, n, values, isnull);
}

static void
src_close(SiftAggSource *base)
{
	F2Src	   *s = (F2Src *) base;

	if (s->par != NULL)
		run_close(s, &s->par_run);
	f2agg_end(s->c);
	MemoryContextDelete(s->cx);
}

F2Eval *
sift_f2_agg_eval_new(MemoryContext cx, F2AggCtx *c, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	F2Src	   *s = palloc0(sizeof(F2Src));

	s->cx = cx;
	s->batch_cx = sift_mem_allocset_create(cx, "sift f2 agg batch");
	s->part_cx = sift_mem_allocset_create(cx, "sift f2 agg partition");
	s->in = *in;
	s->sorted = sorted;
	if (quals != NULL)
	{
		s->quals = *quals;
		s->has_quals = true;
	}
	s->c = c;
	s->vctx = sift_vexpr_ctx_new(cx);
	leaves_of(s, c->rel, c->f);
	for (int t = 0; t < SIFT_MANIFEST_TIME_COLS; t++)
	{
		s->win.lo[t] = INT64_MIN;
		s->win.hi[t] = INT64_MAX;
	}
	time_window(s);
	key_set_init(s);
	for (int i = 0; i < in->ncols; i++)
	{
		if (in->col[i].type == SVEC_DATUM)
			get_typlenbyval(in->col[i].typid, &s->typlen[i], &s->typbyval[i]);
		s->data[i] = palloc_aligned((SIFT_VEC_LEN + SIFT_VEC_PAD) * elem_size(in->col[i].type), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		s->valid[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		s->nan[i] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	}
	for (int m = 0; m < in->nmasks; m++)
	{
		s->mbits[m] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		s->mvalid[m] = palloc_aligned(SIFT_VEC_WORDS * sizeof(uint64), SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	}
	MemoryContextSwitchTo(old);
	return s;
}

const int *
sift_f2_agg_eval_leaves(const F2Eval *s, int *n)
{
	*n = s->nleaves;
	return s->leaves;
}

const SiftF2TimeWin *
sift_f2_agg_eval_window(const F2Eval *s)
{
	return &s->win;
}

int
sift_f2_agg_eval_bound_leaf(const F2Eval *s, int b)
{
	return s->bound_leaf[b];
}

int
sift_f2_agg_eval_nbounds(const F2Eval *s)
{
	return s->quals.nbounds;
}

/* The rows of the granule g that cand has (n rows, a bit each) which the quals pass and the heap shows, into pass (the words of cand's size) */
uint32
sift_f2_agg_eval_rows(F2Eval *s, const F2AggGran *g, const uint64 *cand, uint64 *pass)
{
	uint32		total = 0;
	SiftAggBatch b;

	memset(pass, 0, (g->n + 63) / 64 * sizeof(uint64));
	for (int r0 = 0; r0 < g->n; r0 += SIFT_VEC_LEN)
	{
		const int	n = Min(SIFT_VEC_LEN, g->n - r0),
					words = (n + 63) / 64;

		batch_reset(s);
		fill_rows(s, g, r0, n, 0, false);
		memset(s->live_mask, 0, sizeof(s->live_mask));
		memcpy(s->live_mask, cand + r0 / 64, words * sizeof(uint64));
		if (n & 63)
			s->live_mask[n / 64] &= (UINT64CONST(1) << (n & 63)) - 1;
		if (batch_finish(s, n, &b))
		{
			memcpy(pass + r0 / 64, s->mask, words * sizeof(uint64));
			for (int w = 0; w < words; w++)
				total += pg_popcount64(s->mask[w]);
		}
	}
	return total;
}

SiftAggSource *
sift_f2_agg_index_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted)
{
	MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift f2 agg source");
	F2AggCtx   *c = f2agg_begin(cx, estate->es_snapshot, in->indexoid);
	F2Src	   *s;

	if (in->par != NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		c->staged_px = sift_f2_staged_index(in->par->staged_dead, (int) in->par->nstaged);
		MemoryContextSwitchTo(old);
	}
	s = sift_f2_agg_eval_new(cx, c, in, quals, sorted);
	s->par = in->par;
	s->base = (SiftAggSource) {.next = src_next,.fetch = src_fetch,.close = src_close};
	return &s->base;
}
