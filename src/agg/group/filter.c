/*
 * agg/group/filter.c - FILTER (WHERE ..) in the groups of Sift Aggregate: the distinct clauses of a statement are evaluated once for a batch (agg/filter/eval.h), as bitmaps (agg/filter/pivot.h), and
 * every aggregate that carries one takes the rows of it. A set with no keys folds an aggregate over the bitmap; a set with keys reads the 64-bit mask of each row (bit f: the row passes clause f), the
 * transposition of the bitmaps of each 64 rows, so that the one load of a row tells every aggregate of the statement whether the row is its own. A statement of up to 64 pivot columns reads the table once.
 */
#include "postgres.h"

#include "agg/group/int.h"
#include "agg/filter/pg.h"
#include "core/popcount.h"

void
group_filter_init(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;

	g->nfilters = spec->nfilters;
	if (g->nfilters == 0)
		return;
	g->fmasks = sift_fmasks_create(g->cx, g->nfilters);
	g->clause = MemoryContextAlloc(g->cx, sizeof(SiftClause) * g->nfilters);
	for (int f = 0; f < g->nfilters; f++)
		if (!sift_agg_clause_bind(g->cx, list_nth(spec->filter, f), spec, &g->clause[f]))
			SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
	group_derive_init(g);
}

typedef struct EvalCtx
{
	const SiftAggGroup *g;
	SiftVec *const *vecs;
	uint16		n_raw;
	uint64		mask;
	uint64		all_true;
} EvalCtx;

static void
eval_clause(void *arg, int f, const uint64 *active, uint64 *out)
{
	const EvalCtx *e = arg;

	if (!((e->mask >> f) & 1))
	{
		memset(out, 0, sizeof(uint64) * SIFT_VEC_WORDS);
		return;
	}
	if ((e->all_true >> f) & 1)
	{
		memcpy(out, active, sizeof(uint64) * SIFT_VEC_WORDS);
		return;
	}
	sift_clause_eval(&e->g->clause[f], e->vecs, e->n_raw, active, out);
}

void
sift_agg_group_set_filter_all_true(SiftAggGroup *g, uint64 mask)
{
	if (g != NULL)
		g->filter_all_true = mask;
}

void
sift_agg_group_set_row_prepare(SiftAggGroup *g, SiftAggRowPrepareFn fn, void *arg)
{
	if (g == NULL)
		return;
	g->row_prepare = fn;
	g->row_prepare_arg = arg;
}

void
group_filter_eval(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	EvalCtx		e = {.g = g,.vecs = argvec + sift_agg_spec_fvec(g->spec),.n_raw = bs->n_raw,.mask = UINT64_MAX,.all_true = g->filter_all_true};

	if (g->nfilters > 0)
		sift_fmasks_eval(g->fmasks, bs, eval_clause, &e);
}

void
group_filter_cache(SiftAggGroup *g, const SiftBatchSel *bs)
{
	g->filter_n_raw = bs->n_raw;
	sift_batch_mask_copy(g->filter_mask, bs);
	g->filter_cached = true;
	g->filter_sliced = false;
}

void
group_filter_invalidate(SiftAggGroup *g)
{
	if (g != NULL)
		g->filter_cached = false;
}

void
group_filter_use_mask(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec, uint64 fclause_mask)
{
	EvalCtx		e = {.g = g,.vecs = argvec + sift_agg_spec_fvec(g->spec),.n_raw = bs->n_raw,.mask = fclause_mask,.all_true = 0};

	if (g->nfilters > 0)
		sift_fmasks_eval(g->fmasks, bs, eval_clause, &e);
	g->filter_cached = false;
}

void
group_filter_use(SiftAggGroup *g, const SiftBatchSel *bs, SiftVec *const *argvec)
{
	if (g->nfilters == 0)
		return;
	if (g->filter_cached && bs->n_raw == g->filter_n_raw)
	{
		const uint32 words = (bs->n_raw + 63) / 64;
		bool		subset = true;
		bool		exact = true;
		uint64		rem = 0;

		for (uint32 w = 0; w < words; w++)
		{
			uint64		m = bs->mask[w];

			if (w + 1 == words && (bs->n_raw & 63) != 0)
				m &= (UINT64_C(1) << (bs->n_raw & 63)) - 1;
			if ((m & ~g->filter_mask[w]) != 0)
			{
				subset = false;
				break;
			}
			if (m != g->filter_mask[w])
				exact = false;
		}
		if (subset)
		{
			if (!exact || g->filter_sliced)
			{
				sift_fmasks_slice(g->fmasks, bs);
				g->filter_sliced = true;
			}
			for (uint32 w = 0; w < words; w++)
			{
				uint64		m = bs->mask[w];

				if (w + 1 == words && (bs->n_raw & 63) != 0)
					m &= (UINT64_C(1) << (bs->n_raw & 63)) - 1;
				g->filter_mask[w] &= ~m;
				rem |= g->filter_mask[w];
			}
			if (rem == 0)
				g->filter_cached = false;
			return;
		}
	}
	g->filter_cached = false;
	group_filter_eval(g, bs, argvec);
}

const uint64 *
group_filter_take(const SiftAggGroup *g, const SiftAggCall *a, const SiftBatchSel *bs, uint16 *n)
{
	const uint64 *bits;
	uint32		count = 0;

	if (a->fclause == 0)
	{
		*n = bs->n_active;
		return bs->mask;
	}
	bits = sift_fmasks_bits(g->fmasks, a->fclause - 1);
	for (uint32 w = 0; w < (uint32) ((bs->n_raw + 63) / 64); w++)
		count += (uint32) sift_pc64(bits[w]);
	*n = (uint16) count;
	return bits;
}

void
group_filter_free(SiftAggGroup *g)
{
	if (g->fmasks != NULL)
		sift_fmasks_free(g->fmasks);
	g->fmasks = NULL;
}
