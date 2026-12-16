/*
 * col/f2/agg/map_preagg_contract.c - shared map/element sift_preagg eligibility and cube-matching contract.
 */
#include "postgres.h"

#include "agg/unnest/cells.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/store/store.h"

bool
sift_agg_map_preagg_spec_ok(const SiftAggSpec *spec, const SiftAggElemEval *eev, uint64 *dims_out)
{
	uint64		dims = 0;

	if (spec == NULL || spec->ext == NULL || !spec->ext->unnest)
		return false;
	if (spec->ext->elem.group_leaf < 0 || spec->ext->elem.image != 0)
		return false;
	if (!sift_agg_preagg_fn_ok(spec->ext->elem.fn))
		return false;
	if (!sift_agg_elem_cells_ok_f2(spec, eev, &dims, true, true))
		return false;
	if (dims_out != NULL)
		*dims_out = dims;
	return true;
}

static int
spec_col_leaf(const SiftAggSpec *spec, Relation base, const SiftColSchema *schema, const int *first, const SiftAggCol *c)
{
	if (c->src == SAGG_SRC_ELEM)
		return (c->slot >= 0 && c->slot < spec->ext->elem.ncols) ? spec->ext->elem.col_leaf[c->slot] : -1;
	if (c->src != SAGG_SRC_ATTR || c->derive > 0 || c->jmember > 0 || c->jtype)
		return -1;
	if (sift_agg_vatt_is_json(c->attno))
		return sift_agg_vatt_leaf(c->attno);
	if (c->jleaf > 0)
		return c->jleaf - 1;
	if (c->attno > 0 && first != NULL)
	{
		const int	leaf = first[c->attno];

		if (leaf >= 0 && leaf < schema->ncols)
			return leaf;
	}
	(void) base;
	return -1;
}

static bool
cube_has_dist_leaf(const SiftPreaggCubeDesc *cd, int leaf)
{
	if (leaf < 0)
		return false;
	if (sift_agg_preagg_find_dim(cd, leaf) >= 0)
		return true;
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return true;
	return false;
}

static bool
plan_cube_matches_map(const SiftAggSpec *spec, Relation base, const SiftColSchema *schema, const int *first,
					  const SiftPreaggCubeDesc *cd, uint64 dims, uint64 fonly, int nn_col)
{
	const SiftAggXElem *e = &spec->ext->elem;
	const uint8 want_kind = sift_agg_preagg_fn_map(e->fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const bool	is_map = want_kind == SIFT_PCUBE_ELEMENTS;
	bool		has_count_rows = false;
	int			bcol = -1;

	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || (is_map && cd->ndims < 1))
		return false;
	for (int c = 0; c < e->ncols; c++)
	{
		if (!((dims >> c) & 1))
			continue;
		if (sift_agg_preagg_find_dim(cd, e->col_leaf[c]) >= 0)
			continue;
		if (((fonly >> c) & 1) && bcol < 0 && cd->bin_meas > 0 &&
			cd->meas_leaf[cd->bin_meas - 1] == e->col_leaf[c])
		{
			bcol = c;
			continue;
		}
		return false;
	}
	for (int j = 0; j < spec->naggs; j++)
		has_count_rows |= spec->agg[j].kind == SAGG_COUNT_ROWS;
	if (is_map && has_count_rows)
	{
		const int	kdim = sift_agg_preagg_find_dim(cd, e->col_leaf[0]);

		if (kdim < 0 || cd->dim_kind[kdim] != SIFT_PDIM_DICT32)
			return false;
	}
	if (nn_col >= 0)
	{
		const int	leaf = e->col_leaf[nn_col];

		if (sift_agg_preagg_find_dim(cd, leaf) < 0 && sift_agg_preagg_find_meas(cd, leaf) < 0)
			return false;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_GROUPING || a->kind == SAGG_COUNT_ROWS)
			continue;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			const int	leaf = spec_col_leaf(spec, base, schema, first, &a->arg);

			if (!cube_has_dist_leaf(cd, leaf))
				return false;
			continue;
		}
		if (a->arg.src != SAGG_SRC_ELEM || a->arg.slot < 0 || a->arg.slot >= e->ncols)
			return false;
		if (a->kind == SAGG_COUNT && sift_agg_preagg_find_dim(cd, e->col_leaf[a->arg.slot]) >= 0)
			continue;
		{
			const int	mi = sift_agg_preagg_find_meas(cd, e->col_leaf[a->arg.slot]);

			if (mi < 0)
				return false;
			if (a->kind != SAGG_COUNT &&
				(cd->meas_kind[mi] >= SIFT_PMEAS_F4) != (sift_agg_class(a->arg.typid) == SAGG_C_F64))
				return false;
		}
	}
	return true;
}

bool
sift_agg_map_preagg_plan_match(const SiftAggSpec *spec, Relation base,
							   const SiftPreaggIndexSpec *definition,
							   const SiftPreaggCubeStats *cube_stats,
							   int *matched_cube)
{
	const SiftColSchema *schema;
	const int  *first;
	const int	nn_col = sift_agg_map_notnull_col(spec);
	SiftAggElemEval *eev = NULL;
	uint64		dims = 0;
	uint64		fonly;
	int			best = -1;
	uint8		best_grain = 255;
	double		best_cost = DBL_MAX;

	if (spec == NULL || spec->ext == NULL || definition == NULL || definition->lookup.decl != NULL)
		return false;
	if (definition->granularity != SIFT_PREAGG_GRANULE && definition->granularity != SIFT_PREAGG_PART)
		return false;
	if (definition->group_leaf != spec->ext->elem.group_leaf)
		return false;
	if (nn_col < 0 && spec->ext->elem_where != NIL)
		eev = sift_agg_elem_eval_open(CurrentMemoryContext, spec->ext->elem_where);
	if (!sift_agg_map_preagg_spec_ok(spec, eev, &dims))
		return false;
	fonly = sift_agg_elem_filter_only(spec, eev);
	if (spec->is_table)
	{
		const SiftF2Store *st = sift_f2_store_open(base);

		schema = st->schema;
		first = st->att_first;
	}
	else
	{
		const SiftColRel *r = sift_col_rel_private(base, CurrentMemoryContext);

		schema = r->schema;
		first = r->first;
	}
	for (int k = 0; k < definition->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &definition->plan.cube[k];
		uint8		grain;
		double		ccost;

		if (!plan_cube_matches_map(spec, base, schema, first, cd, dims, fonly, nn_col))
			continue;
		grain = sift_preagg_cube_time_grain(cd, schema);
		ccost = cube_stats != NULL
			? sift_preagg_physical_cost(&(SiftPreaggCostInput) {
				.cube_bytes = (double) cube_stats[k].bytes,
				.est_cells = cube_stats[k].est_cells,
				.cell_size = cube_stats[k].cell_size,
				.ndims = cube_stats[k].ndims
			})
			: (double) cd->ndims;
		if (best < 0 || grain < best_grain || (grain == best_grain && ccost < best_cost))
		{
			best = k;
			best_grain = grain;
			best_cost = ccost;
		}
	}
	if (best < 0)
		return false;
	if (matched_cube != NULL)
		*matched_cube = best;
	return true;
}
