/*
 * col/f2/sink/ext_ahead.c - the granules of the open part of an index that a pull reads next (col/f2/sink/ext_int.h): a window of those the predicates leave, each offered to the sink of the
 * spec first, and the chunks the pull reads of the others asked of the storage in one batch ahead of the read, as the aggregate scan of the columns does (col/f2/scan/part_answer.c).
 */
#include "postgres.h"

#include "col/am.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/sink/ext_int.h"
#include "col/granule/granule.h"

/* Whether the sink of the spec answered granule g from what its part stores */
static bool
granule_answered(const SiftF2Pull *p, uint32 g)
{
	const SiftDvGran *dg;
	const int	np = p->prune.npred;
	const SiftZone *zstack[32];
	bool		estack[32];
	const SiftZone **zones = NULL;
	bool	   *excs = NULL;
	bool		ok;

	if (p->spec.gran_sink == NULL)
		return false;
	dg = p->dv != NULL ? sift_dv_granule(p->dv, g) : NULL;
	if (np > 0 && p->prune.zones != NULL)
	{
		zones = np <= 32 ? zstack : palloc_array(const SiftZone *, np);
		excs = np <= 32 ? estack : palloc_array(bool, np);
		for (int k = 0; k < np; k++)
		{
			const int	col = p->prune.pred[k].col;

			zones[k] = p->prune.zones[k] != NULL ? &p->prune.zones[k][g] : NULL;
			excs[k] = (p->prune.nexc > 0 && sift_f2_exc_has(p->prune.exc, p->prune.nexc, g, col)) ||
				(p->prune.npatch > 0 && sift_f2_exc_has(p->prune.patch, p->prune.npatch, g, col));
		}
	}
	ok = p->spec.gran_sink(p->spec.gran_arg, &(SiftF2GranOffer) {.rel = p->index,.part = p->part,.desc = p->pd,.schema = sift_col_rel(p->index)->schema,.g = g,.gd = &p->dir[g],.dead = dg,.snap = p->snap,
							.preds = p->prune.pred,.npreds = np,.zones = zones,.exceptions = excs,
							.patch = sift_f2_delta_ops.changes(p->cd, g),.pend_hit = p->px != NULL && sift_pdel_idx_may_hit_granule(p->px, &p->tix[g]),.px = p->px,.vis = SIFT_GVIS_HEAP,.rows_pass = sift_f2_pull_prune_all(&p->prune, g)});
	if (zones != NULL && zones != zstack)
	{
		pfree(zones);
		pfree(excs);
	}
	return ok;
}

/* the chunk of a leaf of the spec; -1 (no leaf) reads the _tid alone, which every granule reads */
static void
want_leaf(bool *want, int leaf)
{
	if (leaf >= 0)
		want[leaf] = true;
}

static bool
pred_window_all(const SiftF2Pull *p, int k)
{
	for (int i = 0; i < p->ahead_n; i++)
		if (!sift_f2_pull_prune_pred_all(&p->prune, p->ahead[i], k))
			return false;
	return true;
}

static bool
col_is_narrow(const SiftColSchema *schema, int col)
{
	const SiftColStore st = schema->cols[col].store;

	return st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8;
}

/* the chunks of the granules of the window: the _tid, the lengths and the elements of the arrays, the columns and the keys of the masks */
static void
read_ahead(SiftF2Pull *p)
{
	uint32		spans[SIFT_PF_WINDOW_GRANULES][2];
	int			ns = 0;
	bool	   *want = palloc0(Max(p->part->hdr.ncols, 1) * sizeof(bool));
	uint64		pf;

	for (int i = 0; i < p->ahead_n; i++)
		if (ns > 0 && spans[ns - 1][1] == p->ahead[i])
			spans[ns - 1][1]++;
		else
		{
			spans[ns][0] = p->ahead[i];
			spans[ns++][1] = p->ahead[i] + 1;
		}
	if (p->prune.npred > 0)
	{
		const SiftColSchema *schema = sift_col_rel(p->index)->schema;
		bool		have_narrow = false;

		for (int k = 0; k < p->prune.npred; k++)
			if (col_is_narrow(schema, p->prune.pred[k].col) && !pred_window_all(p, k))
				have_narrow = true;
		for (int k = 0; k < p->prune.npred; k++)
		{
			if ((have_narrow && !col_is_narrow(schema, p->prune.pred[k].col)) || pred_window_all(p, k))
				continue;
			want_leaf(want, p->prune.pred[k].col);
		}
	}
	else
	{
		for (int i = 0; i < p->spec.ncols; i++)
			want_leaf(want, p->spec.col[i].leaf);
		for (int m = 0; m < p->spec.nmasks; m++)
			want_leaf(want, p->spec.mask[m].leaf);
		for (int g = 0; g < p->spec.ngroups; g++)
		{
			want_leaf(want, p->spec.group[g].leaf);
			for (int c = 0; !p->spec.group[g].image && c < p->spec.group[g].nchild; c++)
				want_leaf(want, p->spec.group[g].child[c].leaf);
		}
	}
	pf = sift_f2_prefetch_cols(p->index, p->part, p->dir, (const uint32 (*)[2]) spans, ns, want, true);
	pfree(want);
	if (pf > 0)
	{
		p->stats.aio_batches++;
		p->stats.aio_blocks += (int64) pf;
	}
}

bool
sift_f2_pull_next_granule(SiftF2Pull *p)
{
	uint32		g;

	if (p->ahead_at == p->ahead_n)
	{
		p->ahead_at = p->ahead_n = 0;
		while (p->ahead_n < SIFT_PF_WINDOW_GRANULES && sift_f2_pull_prune_next(&p->prune, &g, &p->stats))
		{
			if (!granule_answered(p, g))
				p->ahead[p->ahead_n++] = g;
			if (p->spec.gran_bail != NULL && *p->spec.gran_bail)
				return false;
		}
		if (p->spec.gran_flush != NULL)
			p->spec.gran_flush(p->spec.gran_arg);
		if (p->spec.gran_bail != NULL && *p->spec.gran_bail)
			return false;
		if (p->ahead_n == 0)
			return false;
		read_ahead(p);
	}
	p->g = p->ahead[p->ahead_at++];
	return true;
}

void
sift_f2_pull_ahead_reset(SiftF2Pull *p)
{
	p->ahead_n = p->ahead_at = 0;
}
