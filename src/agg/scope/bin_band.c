/*
 * agg/scope/bin_band.c - GROUP BY CASE score-band histogram compilation over stored bin_n[5].
 */
/* check-memory: allow-allocs bounded by SCOPE_MAX_BIN_BANDS (6) */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"

#include "agg/scope/ext.h"
#include "agg/scope/scope.h"

static bool
add_bin_band(List **vals, uint8 *masks, int *nbands, Const *c, uint8 eff)
{
	List	   *one;

	if (eff == 0)
		return true;
	one = list_make1(c);
	for (int i = 0; i < *nbands; i++)
		if (sift_agg_scope_const_lists_equal(list_make1(list_nth(*vals, i)), one))
		{
			masks[i] |= eff;
			return true;
		}
	if (*nbands >= SCOPE_MAX_BIN_BANDS)
		return false;
	masks[(*nbands)++] = eff;
	*vals = lappend(*vals, copyObject(c));
	return true;
}

bool
sift_agg_scope_compile_bin_qual(ScopePlan *p, const Expr *clause)
{
	int			m,
				bmask;

	if (p->spec.map_each || !sift_agg_scope_bin_filter(p, (const Node *) clause, &m, &bmask))
		return false;
	if (p->bin_qual_meas >= 0 && p->bin_qual_meas != m)
		return false;
	p->bin_qual_meas = m;
	p->bin_qual_mask &= bmask;
	return true;
}

bool
sift_agg_scope_compile_bin_band(ScopePlan *p, Node *g)
{
	const Node *bare = sift_agg_strip_relabel(g);
	const CaseExpr *ce;
	const bool	map_mode = p->spec.map_each;
	const uint8 full_mask = map_mode ? 31 : 63;
	uint8		seen = 0;
	uint8		masks[SCOPE_MAX_BIN_BANDS] = {0};
	List	   *vals = NIL;
	int			nbands = 0,
				meas = -1;

	if (p->spec.nbin_bands > 0 || bare == NULL || !IsA(bare, CaseExpr))
		return false;
	ce = (const CaseExpr *) bare;
	if (ce->arg != NULL || ce->args == NIL)
		return false;
	foreach_node(CaseWhen, w, ce->args)
	{
		int			pm = 0,
					m = -1;
		uint8		eff;

		if (w->result == NULL || !IsA(w->result, Const))
			return false;
		if (map_mode)
		{
			if (!sift_agg_scope_map_bin_filter(p, (const Node *) w->expr, &pm))
				return false;
		}
		else
		{
			if (!sift_agg_scope_bin_filter(p, (const Node *) w->expr, &m, &pm) || (meas >= 0 && meas != m))
				return false;
			meas = m;
		}
		eff = (uint8) (pm & full_mask) & (uint8) ~seen;
		seen |= eff;
		if (!add_bin_band(&vals, masks, &nbands, (Const *) w->result, eff))
			return false;
	}
	if (!map_mode && meas < 0)
		return false;
	if ((uint8) (full_mask & (uint8) ~seen) != 0)
	{
		const uint8 rem = (uint8) (full_mask & (uint8) ~seen);
		Const	   *dc;

		if (ce->defresult != NULL)
		{
			if (!IsA(ce->defresult, Const))
				return false;
			dc = (Const *) ce->defresult;
		}
		else
			dc = makeNullConst(ce->casetype, -1, ce->casecollid);
		if (!add_bin_band(&vals, masks, &nbands, dc, rem))
			return false;
	}
	if (nbands == 0)
		return false;
	p->spec.nbin_bands = nbands;
	p->spec.bin_band_meas = map_mode ? -1 : meas;
	memcpy(p->spec.bin_band_masks, masks, (Size) nbands);
	p->spec.bin_band_vals = vals;
	p->bin_band_expr = (Expr *) g;
	return true;
}

bool
sift_agg_scope_finalize_bin_bands(ScopePlan *p)
{
	if (p->spec.nbin_bands == 0)
		return p->bin_qual_meas < 0;
	if (p->spec.has_dim_usage || p->spec.nlookups > 0 || p->has_distinct_agg)
		return false;
	if (p->bin_qual_meas >= 0)
	{
		if (p->spec.map_each || p->bin_qual_meas != p->spec.bin_band_meas)
			return false;
		for (int i = 0; i < p->spec.nbin_bands; i++)
			p->spec.bin_band_masks[i] &= (uint8) p->bin_qual_mask;
	}
	for (int i = 0; i < p->spec.ncols; i++)
		if (p->spec.col[i] == SCOPE_COL_KEYS)
			return false;
	for (int j = 0; j < p->spec.naggs; j++)
	{
		const SiftAggCall *a = &p->spec.agg[j];

		if ((a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT) || a->fclause > 64)
			return false;
		if (p->spec.map_each)
		{
			if (j >= 32 || ((p->spec.map_agg_mask >> j) & 1U) == 0)
				return false;
		}
		else if (a->kind == SAGG_COUNT && a->arg.attno != p->spec.bin_band_meas)
			return false;
	}
	return true;
}
