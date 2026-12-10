/*
 * col/f2/agg/proj/ctx.c - the candidates and the choice of a projection for a statement (col/f2/agg/proj/ctx.h).
 */
#include "postgres.h"

#include "optimizer/optimizer.h"
#include "utils/selfuncs.h"

#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/plan_am.h"
#include "col/am.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/slab_view.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"
#include "access/xlog.h"
#include "utils/snapmgr.h"

static void
serve_source(const SiftAggProjCtx *c, SiftAggProjSource *s)
{
	const SiftAggBaseParts *b = &c->base;

	s->serve = palloc(Max(b->n, 1) * sizeof(SiftProjPartServe));
	for (int i = 0; i < b->n; i++)
	{
		SiftProjServeIn in = {.base = &b->part[i],.link = sift_proj_link_of(&s->parts, b->part[i].part_gen),.vis = b->vis[i],
		.part_has_pend = sift_proj_part_meets_pend(&b->part[i], b->seg_pdel[b->part_seg[i]]),.col_delta_bloom = b->cd_bloom[i],
		.proj_att_bloom = s->att_bloom,.proj_key_bloom = s->key_bloom};

		s->serve[i] = sift_proj_serve_part(&in);
		s->nserved += s->serve[i].serve != SPS_BASE;
	}
}

static bool
ctx_open(SiftAggProjCtx *c, const SiftAggProjHost *h, bool flush)
{
	*c = (SiftAggProjCtx) {.h = h};
	if (h->derived == NULL)
		return false;
	if (flush && !RecoveryInProgress() && sift_stage_has_pending(h->rel))
		sift_stage_flush(h->rel);
	c->plan = sift_plan_cache_get(h->rel, CurrentMemoryContext);
	/*
	 * A sift_table scan reads its unsealed L0 micro-slabs as in-memory parts
	 * via sift_f2_slab_view; attach them to the pinned plan so rest_of_table
	 * never drops unsealed slab rows (works on hot standbys too).
	 */
	if (flush && h->heap == NULL)
		c->plan = sift_f2_slab_view(h->rel, h->store, c->plan, CurrentMemoryContext);
	c->cols = sift_proj_columns_of_store(h->rel, h->store);
	c->base = sift_agg_host_base(h, &c->plan, true);
	if (c->base.n == 0)
		return false;
	c->src = palloc0(sizeof(*c->src));
	if (sift_agg_proj_am_source(c, c->src))
	{
		serve_source(c, c->src);
		c->nsrc = c->src->nserved > 0;
	}
	return c->nsrc > 0;
}

bool
sift_agg_proj_ctx_open(SiftAggProjCtx *c, const SiftAggProjHost *h)
{
	return ctx_open(c, h, true);
}

bool
sift_agg_proj_ctx_open_ro(SiftAggProjCtx *c, const SiftAggProjHost *h)
{
	return ctx_open(c, h, false);
}

/* The key_order of the relation as a sort spec: what its own parts give the statement for nothing, so that a projection is chosen only when it gives more */
static SiftProjSpec
base_order_of(const SiftF2Store *store)
{
	SiftProjSpec s = {.nkeys = store->nkey};

	for (int k = 0; k < store->nkey; k++)
		s.key[k] = (SiftProjKey) {.leaf = (int16) store->key_cols[k],.desc = (store->spec.sort_flags[k] & SIFT_KEY_DESC) != 0,
		.nulls_first = (store->spec.sort_flags[k] & SIFT_KEY_NULLS_FIRST) != 0};
	return s;
}

SiftAggProjChoice
sift_agg_proj_ctx_choose(const SiftAggProjCtx *c, const SiftAggProjQuery *q)
{
	SiftAggProjCand *cand = palloc(c->nsrc * sizeof(SiftAggProjCand));
	SiftProjSpec base_order = base_order_of(c->h->store);
	SiftAggProjInput in;

	for (int i = 0; i < c->nsrc; i++)
		cand[i] = (SiftAggProjCand) {.spec = &c->src[i].spec,.parts = &c->src[i].parts,.serve = c->src[i].serve};
	in = (SiftAggProjInput) {.q = q,.cost = {seq_page_cost, random_page_cost, cpu_tuple_cost, cpu_operator_cost, cpu_index_tuple_cost},.base_order = base_order.nkeys > 0 ? &base_order : NULL,.base = c->base.part,.nbase = c->base.n,
	.ncols = c->h->store->ncols,.ncand = c->nsrc,.cand = cand};
	return sift_agg_proj_choose(&in, &c->cols);
}

void
sift_agg_proj_rest_size(const SiftAggProjCtx *c, const SiftAggProjSource *s, double *rows, double *bytes)
{
	*rows = (double) sift_stage_rows(c->h->rel);
	*bytes = 0;
	for (int i = 0; i < c->base.n; i++)
		if (s->serve[i].serve == SPS_BASE)
		{
			*rows += (double) (c->base.part[i].nrows - c->base.part[i].ndead);
			*bytes += (double) c->base.part[i].nbytes;
		}
	for (int i = 0; i < c->plan->npartitions; i++)
	{
		BlockNumber l0_head = c->plan->tails != NULL ? c->plan->tails[i].l0_head : sift_part_l0_head(c->h->rel, &c->plan->partitions[i]);

		if (!c->plan->slabs_in_memory && l0_head != InvalidBlockNumber)
		{
			SiftChainStamp st = sift_l0_slab_stamp(c->h->rel, c->plan->partitions[i].part_id, l0_head);

			*rows += (double) st.count;
			*bytes += (double) st.pages * BLCKSZ;
		}
	}
}

double
sift_agg_proj_plan_rest_rows(SiftAggProjHost h, const char *name, double all)
{
	MemoryContext cx,
				old;
	SiftAggProjCtx c;
	double		rows = all,
				bytes;

	h.snap = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	if (h.snap == NULL)
		return all;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift proj plan");
	old = MemoryContextSwitchTo(cx);
	if (sift_agg_proj_ctx_open_ro(&c, &h))
		for (int i = 0; i < c.nsrc; i++)
			if (strcmp(c.src[i].name, name) == 0)
				sift_agg_proj_rest_size(&c, &c.src[i], &rows, &bytes);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return rows;
}

const SiftPartDesc *
sift_agg_proj_part_of(const SiftAggProjSource *s, uint64 gen)
{
	int			lo = 0,
				hi = s->parts.nparts - 1;

	while (lo <= hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (s->parts.parts[mid].part_gen == gen)
			return &s->parts.parts[mid];
		if (s->parts.parts[mid].part_gen < gen)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	SIFT_INVARIANT(false, "projection \"%s\" has no part %llu its link names", s->name, (unsigned long long) gen);
	return NULL;
}

static int
gen_cmp(const void *a, const void *b)
{
	return pg_cmp_u64(*(const uint64 *) a, *(const uint64 *) b);
}

uint64 *
sift_agg_proj_served_gens(const SiftAggProjCtx *c, const SiftAggProjSource *s, int *n)
{
	uint64	   *gens = palloc(Max(c->base.n, 1) * sizeof(uint64));

	*n = 0;
	for (int i = 0; i < c->base.n; i++)
		if (s->serve[i].serve != SPS_BASE)
			gens[(*n)++] = c->base.part[i].part_gen;
	qsort(gens, *n, sizeof(uint64), gen_cmp);
	return gens;
}

SiftAggProjPred
sift_agg_proj_query_pred(const SiftProjPred *p)
{
	SiftAggProjPred q = {.leaf = p->leaf,.nvals = p->nvals};

	switch (p->op)
	{
		case SPO_EQ:
			q.op = SAGG_P_EQ;
			q.sel = DEFAULT_EQ_SEL;
			break;
		case SPO_IN:
			q.op = SAGG_P_IN;
			q.sel = Min(1.0, Max(p->nvals, 1) * DEFAULT_EQ_SEL);
			break;
		case SPO_NE:
			q.op = SAGG_P_NE;
			q.sel = 1.0 - DEFAULT_EQ_SEL;
			break;
		default:
			q.op = SAGG_P_RANGE;
			q.sel = DEFAULT_INEQ_SEL;
			break;
	}
	return q;
}
