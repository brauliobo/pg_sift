/*
 * col/f2/agg/map_preagg_contract.c - shared map/element sift_preagg eligibility and cube-matching contract.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/pg_exec.h"
#include "agg/scope/scope.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/store/store.h"
#include "core/steps.h"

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
schema_zone_const_col_ok(const SiftColSchema *schema, int leaf)
{
	const SiftColDef *d;

	if (schema == NULL || leaf < 0 || leaf >= schema->ncols)
		return false;
	d = &schema->cols[leaf];
	return d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) &&
		!(d->flags & SIFT_COLD_LOSSY) && !sift_col_def_has_path(d) &&
		d->store == SIFT_COLS_INT;
}

static bool
cube_req_leaf_ok(const SiftPreaggCubeDesc *cd, const SiftColSchema *schema,
				 int leaf, bool is_str, bool month_inv, bool *direct_out)
{
	const SiftPreaggDimKind want = is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;

	if (leaf < 0 || schema == NULL || leaf >= schema->ncols)
		return false;
	if (sift_agg_preagg_find_dim_kind(cd, leaf, want) >= 0)
		return true;
	if ((!is_str || month_inv) &&
		sift_preagg_cube_has_day_or_month_dim(cd, schema, leaf, !is_str, month_inv))
		return true;
	if (!is_str && schema_zone_const_col_ok(schema, leaf))
	{
		if (direct_out != NULL)
			*direct_out = false;
		return true;
	}
	return false;
}

static int
attno_leaf(const SiftColSchema *schema, const int *first, AttrNumber attno)
{
	if (sift_agg_vatt_is_json(attno))
		return sift_agg_vatt_leaf(attno);
	if (attno > 0 && first != NULL)
	{
		const int	leaf = first[attno];

		if (leaf >= 0 && leaf < schema->ncols)
			return leaf;
	}
	return -1;
}

static bool
rcol_expr_req_dims_ok(const SiftAggSpec *spec, Relation base, const SiftColSchema *schema,
					  const int *first, const SiftPreaggCubeDesc *cd, const Expr *e, bool *direct)
{
	List	   *vars = NIL;

	if (!sift_agg_pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0, &vars))
		return true;
	SIFT_LINEAR_WALK(v_w, list_length(vars));
	foreach_ptr(Var, v, vars)
	{
		const int	ridx = v->varattno - 1;

		SIFT_WALK_STEP(v_w);
		if (ridx >= 0 && ridx < spec->ext->nrcol &&
			sift_agg_cells_attr_input_ok(&spec->ext->rcol[ridx]))
		{
			const SiftAggCol *rc = &spec->ext->rcol[ridx];
			const int	leaf = spec_col_leaf(spec, base, schema, first, rc);
			const bool	is_str = sift_agg_class(rc->typid) == SAGG_C_TEXT;

			if (!cube_req_leaf_ok(cd, schema, leaf, is_str, false, direct))
			{
				list_free(vars);
				return false;
			}
		}
	}
	list_free(vars);
	return true;
}

bool
sift_agg_map_cube_req_dims_ok(const SiftAggSpec *spec, Relation base,
							  const SiftColSchema *schema, const int *first,
							  const SiftPreaggCubeDesc *cd, bool *dim_direct_out)
{
	bool		direct = true;
	int			range_dim = -1;
	int			shift_derive = -1;
	int			shift_jexpr = -1;

	if (dim_direct_out != NULL)
		*dim_direct_out = true;
	if (spec == NULL || schema == NULL || cd == NULL)
		return true;
	if (spec->ext != NULL)
	{
		for (int d = 0; d < spec->ext->ndims; d++)
			if (spec->ext->dim[d].mode == SAGG_J_RANGE_SMALL)
			{
				range_dim = d;
				break;
			}
		for (int d = 0; d < spec->ext->ndims; d++)
		{
			const SiftAggXDim *xd = &spec->ext->dim[d];

			if (xd->mode == SAGG_J_LEFT_EQUI && xd->npay > 0 && !xd->first_row && !xd->probed)
			{
				for (int k = 0; k < xd->nkeys; k++)
					if (xd->fsrc[k] == SAGG_SRC_ATTR)
					{
						const int	leaf = attno_leaf(schema, first, xd->fatt[k]);
						const bool	is_str = sift_agg_class(xd->ftype[k]) == SAGG_C_TEXT;

						if (!cube_req_leaf_ok(cd, schema, leaf, is_str, false, &direct))
							return false;
					}
			}
		}
	}
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		SiftAggCol	date_col;
		int			iv_pay,
					date_rcol;
		Interval	const_iv;
		SiftMonthUnit unit;

		if (sift_agg_key_bin(spec, i) != NULL)
			break;
		if (k->derive > 0 &&
			sift_agg_month_expr_derive(spec, k->derive - 1, range_dim, &unit, &date_col, &iv_pay, &const_iv))
		{
			shift_derive = k->derive - 1;
			break;
		}
		if (k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
			sift_agg_month_expr_jexpr(spec, k->slot, range_dim, true, &unit, &date_rcol, &iv_pay, &const_iv))
		{
			shift_jexpr = k->slot;
			break;
		}
	}
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (k->derive == 0 && k->src == SAGG_SRC_ATTR && !sift_agg_cells_month_key_ok(spec, i))
		{
			const int	leaf = spec_col_leaf(spec, base, schema, first, k);
			const bool	is_str = sift_agg_class(k->typid) == SAGG_C_TEXT;

			if (!cube_req_leaf_ok(cd, schema, leaf, is_str, false, &direct))
				return false;
		}
	}
	if (spec->ext != NULL)
	{
		SIFT_LINEAR_WALK(je_w, list_length(spec->ext->jexpr));
		foreach_ptr(Expr, je, spec->ext->jexpr)
		{
			SIFT_WALK_STEP(je_w);
			if (foreach_current_index(je) == shift_jexpr)
				continue;
			if (!rcol_expr_req_dims_ok(spec, base, schema, first, cd, je, &direct))
				return false;
		}
		SIFT_LINEAR_WALK(re_w, list_length(spec->ext->resid));
		foreach_ptr(Expr, re, spec->ext->resid)
		{
			SIFT_WALK_STEP(re_w);
			if (!rcol_expr_req_dims_ok(spec, base, schema, first, cd, re, &direct))
				return false;
		}
	}
	for (int k = 0; k < spec->nderive; k++)
	{
		SiftAggPgItem it;
		bool		minv;

		if (spec->derive[k].kind != SVD_PG_EXPR || k == shift_derive)
			continue;
		sift_agg_pgexpr_item(spec, &spec->derive[k], &it);
		minv = sift_agg_month_invariant_derive(spec, k);
		for (int c = 0; c < it.nin; c++)
			if (sift_agg_cells_attr_input_ok(&it.col[c]))
			{
				const int	leaf = spec_col_leaf(spec, base, schema, first, &it.col[c]);
				const bool	is_str = sift_agg_class(it.col[c].typid) == SAGG_C_TEXT;

				const bool	is_cal = it.col[c].typid == DATEOID ||
					it.col[c].typid == TIMESTAMPOID || it.col[c].typid == TIMESTAMPTZOID;

				if (!cube_req_leaf_ok(cd, schema, leaf, is_str, minv && is_cal, &direct))
					return false;
			}
	}
	if (dim_direct_out != NULL)
		*dim_direct_out = direct;
	return true;
}

bool
sift_agg_map_layout_req_dims_ok(const SiftAggSpec *spec, Relation base,
								const SiftColSchema *schema,
								const SiftPreaggBindLayout *layout)
{
	const int  *first;

	if (spec == NULL || schema == NULL || layout == NULL || layout->ncubes <= 0)
		return true;
	first = spec->is_table ? sift_f2_store_open(base)->att_first : sift_col_rel(base)->first;
	for (int c = 0; c < layout->ncubes; c++)
		if (sift_agg_map_cube_req_dims_ok(spec, base, schema, first, &layout->cube[c], NULL))
			return true;
	return false;
}

typedef struct MonthAlignCtx
{
	const int  *first;
	int			ncols;
	int			target_leaf;
	bool		unaligned;
} MonthAlignCtx;

static bool
date_bound_month_aligned(Oid funcid, DateADT dt)
{
	if (funcid == F_DATE_GE || funcid == F_DATE_LT)
		return sift_agg_preagg_day_is_month_start(dt);
	if (funcid == F_DATE_LE || funcid == F_DATE_GT)
		return sift_agg_preagg_day_is_month_end(dt);
	if (funcid == F_DATE_EQ)
		return false;
	return true;
}

static bool
month_align_walker(Node *node, void *arg)
{
	MonthAlignCtx *ctx = arg;

	if (node == NULL)
		return false;
	if (IsA(node, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) node;

		if (list_length(op->args) == 2)
		{
			const Node *a = sift_strip_relabel(linitial(op->args));
			const Node *b = sift_strip_relabel(lsecond(op->args));
			const Var  *v = NULL;
			const Const *c = NULL;
			Oid			funcid = get_opcode(op->opno);

			if (IsA(a, Var) && IsA(b, Const))
				v = (const Var *) a, c = (const Const *) b;
			else if (IsA(b, Var) && IsA(a, Const))
			{
				v = (const Var *) b;
				c = (const Const *) a;
				funcid = funcid == F_DATE_GE ? F_DATE_LE :
					funcid == F_DATE_LE ? F_DATE_GE :
					funcid == F_DATE_GT ? F_DATE_LT :
					funcid == F_DATE_LT ? F_DATE_GT : funcid;
			}
			if (v != NULL && c != NULL && !c->constisnull && c->consttype == DATEOID &&
				v->varattno > 0 && ctx->first != NULL && ctx->first[v->varattno] == ctx->target_leaf)
			{
				if (!date_bound_month_aligned(funcid, DatumGetDateADT(c->constvalue)))
				{
					ctx->unaligned = true;
					return true;
				}
			}
		}
		return false;
	}
	return expression_tree_walker(node, month_align_walker, ctx);
}

static bool
leaf_cal_aligned(const SiftColSchema *schema, const int *first, const List *quals,
				 const SiftPreaggCubeDesc *cd, int leaf)
{
	MonthAlignCtx ctx;

	if (leaf < 0 || leaf >= schema->ncols || schema->cols[leaf].type != SIFT_COLT_DATE)
		return true;
	if (sift_agg_preagg_find_dim_kind(cd, leaf, sift_preagg_day_dim_for_col(schema->cols[leaf].type)) >= 0 ||
		sift_agg_preagg_find_dim_kind(cd, leaf, SIFT_PDIM_INT64) >= 0)
		return true;
	ctx = (MonthAlignCtx) {.first = first, .ncols = schema->ncols, .target_leaf = leaf, .unaligned = false};
	(void) expression_tree_walker((Node *) quals, month_align_walker, &ctx);
	return !ctx.unaligned;
}

static bool
plan_cube_cal_aligned(const SiftAggSpec *spec, const SiftColSchema *schema,
					  const int *first, const SiftPreaggCubeDesc *cd)
{
	int			range_leaf = -1;
	const List *quals;

	if (spec == NULL || spec->ext == NULL || schema == NULL || cd == NULL)
		return true;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];

		if (xd->mode == SAGG_J_RANGE_SMALL && xd->nkeys > 0 && xd->fsrc[0] == SAGG_SRC_ATTR)
		{
			range_leaf = attno_leaf(schema, first, xd->fatt[0]);
			break;
		}
	}
	quals = spec->fact_quals != NIL ? spec->fact_quals : spec->indexqual;
	if (range_leaf >= 0)
	{
		for (int i = 0; i < cd->ndims; i++)
			if (cd->dim_leaf[i] == range_leaf && sift_agg_preagg_any_month_dim(cd->dim_kind[i]))
				return leaf_cal_aligned(schema, first, quals, cd, range_leaf);
		return true;
	}
	for (int i = 0; i < cd->ndims; i++)
		if (sift_agg_preagg_any_month_dim(cd->dim_kind[i]) &&
			!leaf_cal_aligned(schema, first, quals, cd, cd->dim_leaf[i]))
			return false;
	return true;
}

static bool
plan_cube_covers_map_quals(const SiftAggSpec *spec, Relation base, const SiftColSchema *schema,
						   const int *first, const SiftPreaggCubeDesc *cd)
{
	const List *lists[4];

	lists[0] = spec->fact_quals;
	lists[1] = spec->indexqual;
	lists[2] = spec->vqual;
	lists[3] = spec->ext != NULL ? spec->ext->where : NIL;
	for (int p = 0; p < 4; p++)
	{
		const bool	is_fact = (p == 0 && !spec->is_table && base != NULL && base->rd_index != NULL);

		foreach_ptr(Node, q, lists[p])
		{
			Bitmapset  *atts = NULL;
			int			att = -1;

			if (IsA(q, NullTest))
				continue;
			pull_varattnos(q, 1, &atts);
			while ((att = bms_next_member(atts, att)) >= 0)
			{
				int			attno = att + FirstLowInvalidHeapAttributeNumber;
				int			leaf = -1;

				if (attno > 0)
				{
					if (is_fact)
					{
						int			idx_att = 0;

						for (int i = 0; i < base->rd_index->indnatts; i++)
							if (base->rd_index->indkey.values[i] == attno)
							{
								idx_att = i + 1;
								break;
							}
						attno = idx_att;
					}
					if (attno > 0)
						leaf = attno_leaf(schema, first, attno);
				}
				if (leaf >= 0 && sift_agg_preagg_find_dim(cd, leaf) < 0)
				{
					bms_free(atts);
					return false;
				}
			}
			bms_free(atts);
		}
	}
	return true;
}

static bool
plan_cube_matches_map(const SiftAggSpec *spec, Relation base, const SiftColSchema *schema, const int *first,
					  const SiftPreaggCubeDesc *cd, uint64 dims, uint64 fonly, int nn_col,
					  SiftMapCubeCoverage *cov_out)
{
	const SiftAggXElem *e = &spec->ext->elem;
	const uint8 want_kind = sift_agg_preagg_fn_map(e->fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;
	const bool	is_map = want_kind == SIFT_PCUBE_ELEMENTS;
	bool		has_count_rows = false;
	bool		dim_direct = true;
	int			bcol = -1;

	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || (is_map && cd->ndims < 1))
	{
		if (cov_out != NULL)
			cov_out->refuse = AGG_REFUSE_DERIVED_SHAPE;
		return false;
	}
	if (!sift_agg_map_cube_req_dims_ok(spec, base, schema, first, cd, &dim_direct) ||
		(is_map && (!plan_cube_cal_aligned(spec, schema, first, cd) ||
					!plan_cube_covers_map_quals(spec, base, schema, first, cd))))
	{
		if (cov_out != NULL)
			cov_out->refuse = AGG_REFUSE_DERIVED_SHAPE;
		return false;
	}
	if (cov_out != NULL)
		cov_out->refuse = AGG_REFUSE_NO_MATCHING_CUBE;
	for (int c = 0; c < e->ncols; c++)
	{
		if (!((dims >> c) & 1))
			continue;
		if (sift_agg_preagg_find_dim(cd, e->col_leaf[c]) >= 0)
			continue;
		if (((fonly >> c) & 1) && bcol < 0 && sift_preagg_bin_covers_leaf(cd, e->col_leaf[c]))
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
			if (a->fclause > 0)
			{
				const int	nn_slot = sift_agg_dist_notnull_elem(spec, a->fclause);

				if (nn_slot >= 0 &&
					!sift_preagg_bin_covers_leaf(cd, e->col_leaf[nn_slot]) &&
					(sift_agg_preagg_find_dim(cd, leaf) < 0 ||
					 sift_agg_preagg_find_meas(cd, e->col_leaf[nn_slot]) < 0))
					return false;
			}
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
	if (cov_out != NULL)
	{
		cov_out->dim_direct = dim_direct;
		cov_out->cal_aligned = true;
	}
	return true;
}

bool
sift_agg_map_preagg_plan_match(const SiftAggSpec *spec, Relation base,
							   const SiftPreaggIndexSpec *definition,
							   const SiftPreaggCubeStats *cube_stats,
							   int *matched_cube,
							   SiftMapCubeCoverage *cov_out)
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
	bool		saw_no_cube = false;
	SiftMapCubeCoverage best_cov = {true, true, AGG_REFUSE_NONE};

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
		SiftMapCubeCoverage cov = {true, true, AGG_REFUSE_DERIVED_SHAPE};
		uint8		grain;
		double		ccost;

		if (!plan_cube_matches_map(spec, base, schema, first, cd, dims, fonly, nn_col, &cov))
		{
			saw_no_cube |= (cov.refuse == AGG_REFUSE_NO_MATCHING_CUBE);
			continue;
		}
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
			best_cov = cov;
		}
	}
	if (best < 0)
	{
		if (cov_out != NULL)
			cov_out->refuse = saw_no_cube ? AGG_REFUSE_NO_MATCHING_CUBE : AGG_REFUSE_DERIVED_SHAPE;
		return false;
	}
	if (matched_cube != NULL)
		*matched_cube = best;
	if (cov_out != NULL)
		*cov_out = best_cov;
	return true;
}

bool
sift_agg_map_read_soa_gran(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
						   const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran)
{
	const MapBind *pb = &m->pb;
	Relation	rel = pb->stored != NULL ? pb->stored->index : o->rel;
	const uint32 slot = sift_preagg_stored_slot(pb->record, o->g);
	SiftPreaggReadSpec rspec;
	bool		budget_exceeded = false,
				all_blocks = false;
	uint64		wlen = 0;
	double		work = 0.0;

	sift_agg_map_build_read_spec(m, o, cd, &rspec);
	if (sift_agg_map_budget_dir_rejects(m->cur_cache, rel, pb->pp, pb->cube, slot, &rspec))
		return false;
	rspec.budget_exceeded = &budget_exceeded;
	rspec.slice_wlen = &wlen;
	rspec.budget_work = &work;
	rspec.budget_all_blocks = &all_blocks;
	sift_preagg_gran_read_projected(rel, pb->pp, pb->cube, slot, &rspec, gran);
	if (budget_exceeded)
	{
		sift_agg_map_budget_note_reject(m->cur_cache, pb->record != NULL ? pb->record->part.nbytes : 0,
										wlen, work, rspec.bound_mask, all_blocks, pb->has_dist);
		return false;
	}
	return true;
}

/*
 * Before reading a granule's cells: its exact cell count (cell-count section) against the raw members it stands for,
 * at the member density of the whole granules this scan decoded so far. *whole: the read decodes every cell (no bound
 * prunes SoA blocks); the SoA reader prices a filtered read by the blocks it keeps (sift_agg_map_build_read_spec).
 */
double
sift_agg_map_row_elems(const SiftAggMapPreagg *m)
{
	MapStoredPartCache *ce = m->cur_cache;

	if (m->member_rows_read > 0)
		return (double) m->members_read / (double) m->member_rows_read;
	if (ce != NULL && ce->stored != NULL && ce->part != NULL &&
		m->pb.cube >= 0 && m->pb.cube < SIFT_PREAGG_MAX_CUBES)
	{
		if (ce->row_elems_gen != ce->part_gen_cached || ce->part_gen_cached == 0)
		{
			SiftPreaggFamilyMeta fm;

			ce->row_elems_gen = ce->part_gen_cached;
			ce->row_elems = 0.0;
			if (sift_preagg_family_meta_read(ce->stored->index, ce->part, &fm) &&
				(uint16) m->pb.cube < fm.hdr.ncubes)
				ce->row_elems = sift_preagg_cube_meta_row_elems(&fm.cube[m->pb.cube]);
		}
		if (ce->row_elems > 0.0)
			return ce->row_elems;
	}
	return SIFT_PREAGG_RAW_ROW_ELEMS;
}

bool
sift_agg_map_dense_rejects(SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, bool *whole)
{
	const MapBind *pb = &m->pb;
	MapStoredPartCache *ce = m->cur_cache;
	const uint64 rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	SiftPreaggReadSpec rspec;
	SiftPreaggGranCount gc;

	sift_agg_map_build_read_spec(m, o, cd, &rspec);
	*whole = pb->pp->wire_layout != SIFT_PAG_WIRE_SOA || rspec.bound_mask == 0;
	if (sift_agg_force || !*whole || ce == NULL || pb->stored == NULL)
		return false;
	if (ce->counts == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(ce->cx);

		ce->counts = sift_preagg_cell_counts_read(pb->stored->index, pb->pp->part);
		MemoryContextSwitchTo(old);
	}
	if (!sift_preagg_cell_counts_get(ce->counts, pb->cube, sift_preagg_stored_slot(pb->record, o->g), &gc))
		return false;
	return !sift_preagg_elem_cube_beats_raw(cd, gc.ncells, (uint64) ((double) rows * sift_agg_map_row_elems(m)),
											rows, pb->has_dist);
}

bool
sift_agg_map_live_budget_rejects(SiftAggMapPreagg *m, const SiftF2GranOffer *o,
								 const SiftPreaggCubeDesc *cd)
{
	const MapBind *pb = &m->pb;
	Relation	rel = pb->stored != NULL ? pb->stored->index : o->rel;
	const uint32 slot = sift_preagg_stored_slot(pb->record, o->g);
	const uint64 base_rows = o->gd != NULL ? o->gd->nrows : o->desc->nrows;
	const double live_probe = sift_preagg_elem_live_probe_work(base_rows,
															   sift_preagg_gran_live_dirty(pb->stored, pb->record, o,
																						   pb->cd_att_bloom, pb->cd_inputs));
	SiftPreaggReadSpec rspec, lspec;
	uint64		wlen = 0;
	double		work = 0.0;
	bool		all_blocks = false;

	sift_agg_map_build_read_spec(m, o, cd, &rspec);
	if (rspec.max_stored_work <= 0.0)
		return false;
	if (sift_agg_map_budget_dir_rejects(m->cur_cache, rel, pb->pp, pb->cube, slot, &rspec))
		return true;
	/*
	 * need_live reads the full unpruned granule view and runs live
	 * subtraction, so price all stored cells plus live-probe overhead.
	 */
	lspec = rspec;
	lspec.bound_mask = 0;
	lspec.max_stored_work = Max(rspec.max_stored_work - live_probe, 0.001);
	lspec.slice_wlen = &wlen;
	lspec.budget_work = &work;
	lspec.budget_all_blocks = &all_blocks;
	if (!sift_preagg_gran_exceeds_budget(rel, pb->pp, pb->cube, slot, &lspec))
		return false;
	if (work >= rspec.max_stored_work && rspec.bound_mask == 0)
		sift_agg_map_budget_note_reject(m->cur_cache, pb->record != NULL ? pb->record->part.nbytes : 0,
										wlen, work, 0, true, pb->has_dist);
	return true;
}

static bool
enum_cube_ready(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
				const SiftPreaggCubeDesc *cd, bool *need_nn)
{
	const SiftAggSpec *spec = m->spec;

	*need_nn = false;
	if (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) || !(cd->flags & SIFT_PCUBE_PER_FACT))
		return false;
	if (m->nn_col >= 0)
	{
		const int	nn_leaf = sift_f2_offer_leaf(o, spec->ext->elem.col_leaf[m->nn_col]);
		const int	nn_meas = sift_agg_preagg_find_meas(cd, nn_leaf);

		if (nn_meas < 0 || !(cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) || cd->bin_meas != nn_meas + 1)
			return false;
		*need_nn = true;
	}
	return true;
}

static bool
enum_hash_collision_free(const SiftPartDict *pd, const char *val, uint32 len, uint64 *hash_out)
{
	const uint64 th = sift_pag_enum_hash(val, len);

	for (uint32 c = 0; c < pd->n; c++)
	{
		const uint32 clen = pd->off[c + 1] - pd->off[c];
		const char *cs = pd->bytes + pd->off[c];

		if (sift_pag_enum_hash(cs, clen) == th && (clen != len || memcmp(cs, val, len) != 0))
			return false;
	}
	if (hash_out != NULL)
		*hash_out = th;
	return true;
}

static bool
enum_aggs_count_only(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggKind k = spec->agg[j].kind;

		if (k != SAGG_COUNT_STAR && k != SAGG_COUNT_ROWS && k != SAGG_GROUPING)
			return false;
	}
	return true;
}

bool
sift_agg_map_enum_filters_bind(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
							   const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	const SiftAggSpec *spec = m->spec;
	const SiftPartDict *pd;
	bool		need_nn = false;
	uint64		clause_hash[64];

	if (!enum_cube_ready(m, o, cd, &need_nn) ||
		spec->nfilters <= 0 || spec->nfilters > 64 || pb->enum_direct)
		return false;
	if ((pd = sift_part_dict_load(o->rel, o->part, cd->enum_leaf, SIFT_DICT_KIND_STR)) == NULL)
		return false;
	for (int f = 0; f < spec->nfilters; f++)
	{
		SiftClause	cl;
		const SiftPred *p;
		const SiftAggCol *col;
		uint64		th;

		if (!sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl) ||
			cl.npred != 1)
			return false;
		p = &cl.pred[0];
		col = &spec->fcol[p->vec];
		if (p->op != SPO_EQ || p->kind != SPK_STR || col->src != SAGG_SRC_ELEM || col->derive > 0 ||
			sift_f2_offer_leaf(o, spec->ext->elem.col_leaf[col->slot]) != cd->enum_leaf)
			return false;
		if (!enum_hash_collision_free(pd, (const char *) p->s.bytes, p->s.len, &th))
			return false;
		clause_hash[f] = th;
	}
	if (pb->enum_hash == NULL)
		pb->enum_hash = palloc0(sizeof(uint64) * (size_t) spec->naggs);
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->fclause > 0)
			pb->enum_hash[j] = clause_hash[a->fclause - 1];
	}
	pb->enum_nn = need_nn;
	pb->enum_direct = true;
	return true;
}

bool
sift_agg_map_enum_where_bind(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
							 const SiftPreaggCubeDesc *cd, MapBind *pb, int col)
{
	const SiftAggSpec *spec = m->spec;
	const SiftPartDict *pd;
	const char *val;
	uint32		len;
	uint64		th;
	bool		need_nn = false;

	if (pb->enum_direct || !enum_cube_ready(m, o, cd, &need_nn) ||
		sift_f2_offer_leaf(o, spec->ext->elem.col_leaf[col]) != cd->enum_leaf ||
		!enum_aggs_count_only(spec) ||
		!sift_agg_elem_eval_where_eq_str(m->eev, col, &val, &len))
		return false;
	if ((pd = sift_part_dict_load(o->rel, o->part, cd->enum_leaf, SIFT_DICT_KIND_STR)) == NULL)
		return false;
	if (!enum_hash_collision_free(pd, val, len, &th))
		return false;
	pb->enum_nn = need_nn;
	pb->enum_where = true;
	pb->enum_where_hash = th;
	pb->enum_direct = true;
	return true;
}

bool
sift_agg_map_enum_group_bind(const SiftAggMapPreagg *m, const SiftF2GranOffer *o,
							 const SiftPreaggCubeDesc *cd, MapBind *pb, int col)
{
	const SiftAggSpec *spec = m->spec;
	const SiftPartDict *pd;
	bool		need_nn = false;

	if (pb->enum_direct || pb->enum_group_col >= 0 || m->eev != NULL || spec->nfilters > 0 ||
		m->ev[col].type != SVEC_STRVIEW || !enum_cube_ready(m, o, cd, &need_nn) ||
		sift_f2_offer_leaf(o, spec->ext->elem.col_leaf[col]) != cd->enum_leaf ||
		!enum_aggs_count_only(spec))
		return false;
	if ((pd = sift_part_dict_load(o->rel, o->part, cd->enum_leaf, SIFT_DICT_KIND_STR)) == NULL)
		return false;
	for (uint32 c = 0; c < pd->n; c++)
	{
		const uint32 clen = pd->off[c + 1] - pd->off[c];
		const char *cs = pd->bytes + pd->off[c];

		if (!enum_hash_collision_free(pd, cs, clen, NULL))
			return false;
	}
	pb->enum_nn = need_nn;
	pb->enum_group_col = col;
	pb->enum_dict = pd;
	pb->enum_direct = true;
	return true;
}

uint64
sift_agg_map_enum_hash_count(const SiftPreaggCubeDesc *cd,
							 const SiftPreaggGroupHdr *grp, uint64 th, bool enum_nn)
{
	const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);

	for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
		if (ee->hash[s] == th)
			return enum_nn ? sift_pag_fact_enum_nn(cd, grp)[s] : ee->cnt[s];
	return 0;
}

uint64
sift_agg_map_enum_count(const MapBind *pb, const SiftPreaggCubeDesc *cd,
						const SiftPreaggGroupHdr *grp, int j)
{
	if (j < 0)
		return pb->enum_nn && pb->nn_meas >= 0
			? sift_pag_measure(cd, grp, pb->nn_meas)->count_nonnull
			: grp->row_count;
	return sift_agg_map_enum_hash_count(cd, grp, pb->enum_hash[j], pb->enum_nn);
}
