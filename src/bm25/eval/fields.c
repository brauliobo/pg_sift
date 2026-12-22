/*
 * bm25/eval/fields.c - the length of a field in the score of a leaf that searches it (see SiftPlan.nfields): the averages over the docs that keep the
 * lengths, and the norms of a block of such docs.
 */
#include "core/host.h"

#include "bm25/eval/int.h"
#include "core/memtrack.h"

/* The sums over the live docs of the segments that keep field lengths; a parallel participant takes the exporter's */
void
bind_field_totals(SiftPlan *p, const void *shared)
{
	if (!p->scoring || !p->fmask)
		return;
	if (shared)
	{
		const SharedBind *h = shared;

		p->seg_fdocs = h->seg_fdocs;
		memcpy(p->seg_fsum, h->seg_fsum, sizeof(p->seg_fsum));
		return;
	}
	for (int s = 0; s < p->nsegs; s++)
	{
		uint64		sums[SIFT_MAX_FIELDS],
					n,
					sum_dl;

		if (sift_seg_nfields(p->seg[s]) == 0)
		{
			sift_sr_release(&p->seg[s]->sr);
			continue;
		}
		sift_seg_live_field_sums(p->seg[s], sums);
		sift_seg_live_totals(p->seg[s], &n, &sum_dl);
		p->seg_fdocs += n;
		for (int f = 0; f < sift_seg_nfields(p->seg[s]); f++)
			p->seg_fsum[f] += sums[f];
		sift_sr_release(&p->seg[s]->sr);
	}
}

/* The parameters of each field the plan searches, once the write buffers are bound */
void
bind_field_params(SiftPlan *p, float4 k1, float4 b)
{
	double		docs = (double) p->seg_fdocs + p->wbuf_fdocs;

	p->fscored = docs > 0;
	for (int f = 0; f < p->nfields; f++)
	{
		double		avg = p->fscored ? (p->seg_fsum[f] + p->wbuf_fsum[f]) / docs : 0;

		if (p->fmask >> f & 1)
			sift_kern_bm25_init(&p->bmf[f], k1, b, avg > 0 ? (float4) avg : 1.0f);
	}
}

/* The norms of the fields the plan searches for the docs of block b of the SB in dc (the pages in want), as wk->knorm is the norm of the docs' own lengths */
void
rank_field_knorm(SiftPlan *p, SiftSegment *seg, const SiftDocChunk *dc, int block, uint32 want, RankWork *wk)
{
	bool		kept = sift_seg_nfields(seg) > 0;

	for (int f = 0; f < p->nfields; f++)
	{
		const uint16 *rows[SIFT_BLK_PAGES];

		if (!(p->fmask >> f & 1))
			continue;
		if (!kept)
		{
			wk->lknorm[f] = wk->knorm;
			continue;
		}
		sift_seg_block_field_dl(seg, dc, block, want, f, rows);
		for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
			if (rows[pg] == NULL)
				rows[pg] = wk->zero;
		sift_kern->knorm(wk->fknorm[f], rows, wk->res[0], SIFT_BLK_PAGES, &p->bmf[f]);
		wk->lknorm[f] = wk->fknorm[f];
	}
}

float4
sift_leaf_ub_weight(const SiftPlan *p, const EvalLeaf *l, int s, float4 weight)
{
	SiftSegment *seg = p->seg[s];
	double		avg = p->stats.avgdl,
				ref = seg->hdr->avgdl_ref;

	if (l->field && sift_seg_nfields(seg) >= l->field)
	{
		avg = p->bmf[l->field - 1].avgdl;
		ref = sift_seg_field_avgdl_ref(seg, l->field - 1);
	}
	return sift_kern_ub_weight(weight, avg, ref > 0 ? ref : 1.0, p->nleaves);
}

typedef struct Estimate
{
	double		postings;
	double		terms;
	double		range_terms;
} Estimate;

static double
leaf_prob(const SiftPlan *p, const EvalLeaf *l, Estimate *est)
{
	double		none = 1.0,
				ndocs = Max(p->stats.ndocs, 1);

	for (int s = 0; s < p->nsegs; s++)
	{
		for (int i = 0; i < l->nterms[s]; i++)
		{
			none *= 1.0 - Min(1.0, l->terms[s][i].info.ldf / ndocs);
			est->postings += l->terms[s][i].info.ldf;
			est->terms++;
		}
		est->range_terms += Max(l->nterms[s] - 1, 0);
	}
	est->postings += l->tail_postings;
	est->terms += l->tail_terms;
	est->range_terms += l->tail_terms;
	return 1.0 - none * l->tail_none;
}

static double
node_prob(const SiftPlan *p, const EvalNode *n, Estimate *est)
{
	double		prob = n->kind == EN_AND ? 1.0 : 0.0;

	check_stack_depth();
	switch (n->kind)
	{
		case EN_NOTHING:
			return 0.0;
		case EN_ALL:
			return 1.0;
		case EN_LEAF:
			return leaf_prob(p, &p->leaves[n->leaf], est);
		case EN_NOT:
			return 1.0 - node_prob(p, n->child[0], est);
		case EN_AND:
			for (int i = 0; i < n->nchild; i++)
				prob *= node_prob(p, n->child[i], est);
			return prob;
		case EN_OR:
			for (int i = 0; i < n->nchild; i++)
				prob = 1.0 - (1.0 - prob) * (1.0 - node_prob(p, n->child[i], est));
			return prob;
	}
	return 0.0;
}

uint32
sift_plan_dir_version(const SiftPlan *p)
{
	return p->st->dir->version;
}

double
sift_plan_docs(const SiftPlan *p)
{
	Estimate	e = {0};

	return node_prob(p, p->root, &e) * p->stats.ndocs;
}

double
sift_plan_est_postings(const SiftPlan *plan)
{
	Estimate	e = {0};

	node_prob(plan, plan->root, &e);
	return e.postings;
}

static SiftQuery *
sift_state_query_src(SiftIndexState *st, const SiftQuerySrc *src)
{
	if (src->any)
		return sift_state_query_any(st, src->texts, src->ntexts);
	return sift_state_query(st, VARDATA_ANY(src->texts[0]), VARSIZE_ANY_EXHDR(src->texts[0]));
}

void
sift_eval_estimate_src(Relation index, const SiftQuerySrc *srcs, int nqueries, SiftEstimate *est)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift estimate");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftIndexState *st = sift_state_open(index, cx);
	SiftQuery **q = palloc(nqueries * sizeof(SiftQuery *));
	SiftPlan   *p;
	Estimate	e = {0};

	for (int i = 0; i < nqueries; i++)
		q[i] = sift_state_query_src(st, &srcs[i]);
	p = sift_plan_bind(st, q, nqueries, SIFT_BIND_CAPPED);
	est->docs = node_prob(p, p->root, &e) * p->stats.ndocs;
	est->postings = e.postings;
	est->terms = e.terms;
	est->range_terms = e.range_terms;
	est->ndocs = p->stats.ndocs;
	sift_state_close(st);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
