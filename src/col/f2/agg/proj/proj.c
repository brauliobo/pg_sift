/*
 * col/f2/agg/proj/proj.c - the match of a Sift Aggregate query against the projections of a relation and the cost of each source (col/f2/agg/proj/proj.h).
 */
#include "core/host.h"

#include <math.h>

#include "col/f2/agg/proj/proj.h"

static bool
same_order(const SiftProjKey *a, const SiftProjKey *b, bool backward)
{
	return a->leaf == b->leaf && a->desc == (b->desc != backward) &&
		(a->notnull || a->nulls_first == (b->nulls_first != backward));
}

static bool
matches_order(const SiftProjSpec *order, const SiftAggProjQuery *q, int eqs, int in_key_idx, bool backward, bool *includes_in)
{
	int j = 0;

	*includes_in = false;
	for (int i = 0; i < q->norder; i++)
	{
		while (j < eqs && q->order[i].leaf != order->key[j].leaf)
			j++;
		if (j >= order->nkeys || !same_order(&q->order[i], &order->key[j], backward))
			return false;
		*includes_in |= j == in_key_idx;
		j++;
	}
	return q->norder > 0;
}

SiftAggSortUse
sift_agg_sort_use(const SiftProjSpec *order, const SiftAggProjQuery *q)
{
	SiftAggSortUse use = {.prefix_sel = 1.0};
	int			eqs = 0;
	bool		ranged = false,
				order_includes_in = false;

	for (int k = 0; k < order->nkeys && !ranged; k++)
	{
		const SiftAggProjPred *hit = NULL;

		for (int i = 0; i < q->npred && hit == NULL; i++)
			if (q->pred[i].leaf == order->key[k].leaf &&
				(q->pred[i].op == SAGG_P_EQ || q->pred[i].op == SAGG_P_RANGE || q->pred[i].op == SAGG_P_IN))
				hit = &q->pred[i];
		if (hit == NULL)
			break;
		use.prefix++;
		use.prefix_sel *= hit->sel;
		if (hit->op == SAGG_P_EQ && eqs == k)
			eqs++;
		else if (hit->op == SAGG_P_IN && eqs == k && !use.in_merge && hit->nvals > 0)
		{
			eqs++;
			use.in_merge = true;
			use.in_key_idx = k;
		}
		else
			ranged = true;
	}
	use.order = matches_order(order, q, eqs, use.in_key_idx, false, &order_includes_in);
	if (!use.order && q->norder > 0)
		use.order = use.backward = matches_order(order, q, eqs, use.in_key_idx, true, &order_includes_in);
	use.in_merge &= use.order && !order_includes_in;
	return use;
}

static bool
sift_agg_proj_match_sort(const SiftProjSpec *p, const SiftProjColumns *cols, const SiftAggProjQuery *q, SiftAggSortUse *use)
{
	for (int i = 0; i < q->nread; i++)
	{
		int16		leaf = q->read[i];
		bool		kept = p->all_columns && cols->col[leaf].usable;

		for (int k = 0; k < p->nkeys; k++)
			kept |= p->key[k].leaf == leaf;
		for (int k = 0; k < p->ninclude; k++)
			kept |= p->include[k] == leaf;
		if (!kept)
			return false;
	}
	*use = sift_agg_sort_use(p, q);
	return use->prefix > 0 || use->order;
}

int
sift_agg_proj_pick_sort(const SiftProjSpec *const *spec, int n, const SiftProjColumns *cols, const SiftAggProjQuery *q)
{
	int			best = -1;
	SiftAggSortUse best_use = {0};

	for (int i = 0; i < n; i++)
	{
		SiftAggSortUse use;

		if (!sift_agg_proj_match_sort(spec[i], cols, q, &use) || (q->norder > 0 && !use.order))
			continue;
		if (best < 0 || (use.order && !best_use.order) || (use.order == best_use.order && use.prefix > best_use.prefix))
		{
			best = i;
			best_use = use;
		}
	}
	return best;
}

/* ---- cost ---- */

typedef struct Stream
{
	double		rows;
	double		bytes;
	double		col_frac;		/* the part of the bytes the query reads */
	double		prune;			/* the part of the rows the sort order lets the scan reach */
	bool		order_ok;		/* the stream comes in the order the query asks for */
	int			width;			/* the columns each row is tested and folded on */
} Stream;

static double
overall_sel(const SiftAggProjQuery *q)
{
	double		sel = 1.0;

	for (int i = 0; i < q->npred; i++)
		sel *= q->pred[i].sel;
	return sel;
}

static double
stream_cost(const SiftAggProjInput *in, const Stream *s)
{
	const SiftAggProjQuery *q = in->q;
	const SiftAggProjCost *c = &in->cost;
	double		sel_in = Min(overall_sel(q) / Max(s->prune, 1e-9), 1.0),
				scanned = s->rows * s->prune,
				cost,
				out;

	if (q->limit >= 0 && s->order_ok)
		scanned = Min(scanned, Max((double) q->limit / Max(sel_in, 1e-9), 1.0));
	out = scanned * sel_in;
	cost = c->seq_page * (s->bytes * s->col_frac * (s->rows > 0 ? scanned / s->rows : 0.0) / BLCKSZ) + c->cpu_tuple * scanned + c->cpu_operator * scanned * (s->width + 1);
	if (q->norder > 0 && !s->order_ok)
		cost += c->cpu_operator * (q->limit >= 0 ? out * log2((double) q->limit + 2) : 2 * out * log2(out + 2));
	return cost;
}

static double
col_frac(const SiftAggProjQuery *q, int ncols)
{
	return Min(1.0, (double) Max(q->nread, 1) / Max(ncols, 1));
}

static int
width_of(const SiftAggProjQuery *q)
{
	return q->npred;
}

static const SiftPartDesc *
proj_part(const SiftProjParts *p, uint64 gen)
{
	int			lo = 0,
				hi = p->nparts - 1;

	while (lo <= hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (p->parts[mid].part_gen == gen)
			return &p->parts[mid];
		if (p->parts[mid].part_gen < gen)
			lo = mid + 1;
		else
			hi = mid - 1;
	}
	return NULL;
}

static void
add_base(Stream *s, const SiftPartDesc *d)
{
	s->rows += (double) (d->nrows - d->ndead);
	s->bytes += (double) d->nbytes;
}

static Stream
base_stream(const SiftAggProjInput *in, const SiftAggSortUse *use)
{
	Stream		s = {.col_frac = col_frac(in->q, in->ncols),.prune = in->base_order != NULL ? use->prefix_sel : 1.0,.order_ok = use->order,.width = width_of(in->q)};

	return s;
}

/* The cost of reading the base parts the projection does not stand for (all of them without one); *rows: what they hold */
static double
base_cost(const SiftAggProjInput *in, const SiftProjPartServe *serve, const SiftAggSortUse *use, double *rows)
{
	Stream		s = base_stream(in, use);

	for (int i = 0; i < in->nbase; i++)
		if (serve == NULL || serve[i].serve == SPS_BASE)
			add_base(&s, &in->base[i]);
	*rows = s.rows;
	return stream_cost(in, &s);
}

static double
sort_cost(const SiftAggProjInput *in, const SiftAggProjCand *c, const SiftAggSortUse *use, const SiftAggSortUse *base_use, int *served)
{
	const SiftAggProjQuery *q = in->q;
	const SiftProjLink *end = c->parts->links + c->parts->nlinks;
	double		cost = 0,
				served_rows = 0,
				base_rows;

	*served = 0;
	for (int i = 0; i < in->nbase; i++)
	{
		const SiftProjLink *l;

		if (c->serve[i].serve == SPS_BASE)
			continue;
		l = sift_proj_link_of(c->parts, in->base[i].part_gen);
		for (; l != NULL && l < end && l->src_gen == in->base[i].part_gen; l++)
		{
			const SiftPartDesc *pp = proj_part(c->parts, l->proj_gen);
			Stream		s = {.col_frac = Min(1.0, (double) Max(q->nread, 1) / Max(c->spec->all_columns ? in->ncols : c->spec->nkeys + c->spec->ninclude, 1)),
			.prune = use->prefix_sel,.order_ok = use->order,.width = width_of(q)};

			if (pp == NULL)
				continue;
			s.rows = (double) pp->nrows;
			s.bytes = (double) pp->nbytes;
			cost += stream_cost(in, &s);
			served_rows += s.rows * s.prune;
		}
		(*served)++;
	}
	cost += base_cost(in, c->serve, base_use, &base_rows);
	if (base_rows > 0 && served_rows > 0 && q->norder > 0)
		cost += in->cost.cpu_operator * (served_rows + base_rows * overall_sel(q));
	return cost;
}

SiftAggProjChoice
sift_agg_proj_choose(const SiftAggProjInput *in, const SiftProjColumns *cols)
{
	SiftAggProjChoice ch = {.cand = -1};
	SiftAggSortUse base_use = in->base_order != NULL ? sift_agg_sort_use(in->base_order, in->q) : (SiftAggSortUse) {.prefix_sel = 1.0};
	double		best,
				rows;

	base_use.order &= !base_use.in_merge && !base_use.backward && in->nbase <= 1;
	ch.base_cost = base_cost(in, NULL, &base_use, &rows);
	best = ch.base_cost;
	ch.cost = best;
	for (int k = 0; k < in->ncand; k++)
	{
		const SiftAggProjCand *c = &in->cand[k];
		SiftAggSortUse use = {0};
		int			served = 0;
		double		cost;

		if (!sift_agg_proj_match_sort(c->spec, cols, in->q, &use))
			continue;
		cost = sort_cost(in, c, &use, &base_use, &served);
		if (served > 0 && cost < best)
		{
			best = cost;
			ch.cand = k;
			ch.cost = cost;
			ch.served = served;
		}
	}
	if (ch.cand >= 0)
		for (int i = 0; i < in->nbase; i++)
			if (in->cand[ch.cand].serve[i].serve == SPS_BASE)
				ch.fallback[in->cand[ch.cand].serve[i].why]++;
	return ch;
}
