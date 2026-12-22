/*
 * col/f2/store/ops_ext.c - SiftOrderOps, SiftPreaggOps, SiftDictOps and SiftJsonbOps of format major 2: the order of the parts and the row Top-N scan, the integer cube the parts keep
 * (SEC_PREAGG), the leaves a scan reads as the codes of a dictionary, and the shredded keys and paths of a jsonb document (jsonb_member.c) and the scan of an array column (UNNEST).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/cost/derived_preagg.h"
#include "agg/cube.h"
#include "agg/scope/route.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/test.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/part/format.h"
#include "col/f2/agg/col_synopsis.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/storage.h"
#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_scope.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/agg/unnest/two_stream.h"
#include "core/granule_rows.h"
#include "core/memtrack.h"

static int
order_lead_att(Oid relid, bool is_table)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);

	return st->nkey >= 1 ? st->schema->cols[st->key_cols[0]].attno : 0;
}

const SiftOrderOps sift_f2_order_ops = {
	.sorted_by = sift_f2_ops_sorted_by,
	.lead_att = order_lead_att,
	.scan_rows = sift_agg_scan_rows,
	.rows_serves = SIFT_ROWS_ALL | SIFT_ROWS_MORSELS,
	.topn_open = sift_f2_agg_topn_open
};

static bool
preagg_keeps_cubes(Oid relid, bool is_table)
{
	return sift_f2_store_from_oid(relid)->spec.preagg;
}

static int
phys_leaf(const SiftF2Store *st, const int16 *phys, int leaf)
{
	return leaf < 0 || leaf >= st->ncols ? -1 : phys != NULL ? phys[leaf] : leaf;
}

static int
heap_att_leaf(Relation rel, const SiftF2Store *st, AttrNumber att)
{
	int			idx_att = att;

	if (att <= 0)
		return -1;
	if (rel->rd_index != NULL)
	{
		idx_att = -1;
		for (int i = 0; i < rel->rd_index->indnatts; i++)
			if (rel->rd_index->indkey.values[i] == att)
			{
				idx_att = i + 1;
				break;
			}
	}
	if (idx_att < 1 || idx_att > st->natts)
		return -1;
	return st->att_first[idx_att];
}

static bool
is_sort_key_leaf(const SiftF2Store *st, int leaf)
{
	for (int i = 0; i < st->nkey; i++)
		if (st->key_cols[i] == leaf)
			return true;
	return false;
}

static bool
quals_match_cube(Relation rel, const SiftF2Store *st, const int16 *phys, const SiftPreaggCubeDesc *cd, List *quals, bool is_unnest)
{
	foreach_ptr(Expr, clause, quals)
	{
		List	   *vars = pull_var_clause((Node *) clause, 0);
		const Var  *first_var;
		const SiftColDef *d;
		int			attno = 0,
					raw_leaf,
					leaf,
					dim;

		if (vars == NIL)
			return false;
		first_var = linitial_node(Var, vars);
		foreach_node(Var, v, vars)
		{
			if (attno == 0)
				attno = v->varattno;
			else if (attno != v->varattno)
				return false;
		}
		raw_leaf = heap_att_leaf(rel, st, attno);
		leaf = phys_leaf(st, phys, raw_leaf);
		if (leaf < 0)
			return false;
		d = &st->schema->cols[raw_leaf];
		if (sift_col_def_has_path(d) || !sift_agg_preagg_row_dim(d) ||
			(sift_agg_class(first_var->vartype) == SAGG_C_TEXT ? d->type != SIFT_COLT_TEXT : d->store != SIFT_COLS_INT))
			return false;
		if (IsA(clause, NullTest))
		{
			if (((const NullTest *) clause)->argisrow)
				return false;
			dim = sift_agg_preagg_find_dim(cd, leaf);
			if (is_unnest ? (dim < 0 || cd->dim_kind[dim] != SIFT_PDIM_NULLFLAG) : (dim < 0 && !is_sort_key_leaf(st, raw_leaf)))
				return false;
			continue;
		}
		dim = sift_agg_preagg_find_dim(cd, leaf);
		if (dim >= 0 && cd->dim_kind[dim] != SIFT_PDIM_NULLFLAG)
			continue;
		if (is_sort_key_leaf(st, raw_leaf))
			continue;
		return false;
	}
	return true;
}

static int
spec_col_leaf(const SiftF2Store *st, const SiftAggCol *c)
{
	if (c->jleaf > 0)
		return c->jleaf - 1;
	return c->attno >= 1 && c->attno <= st->natts ? st->att_first[c->attno] : -1;
}

static bool
cube_matches_unnest(Relation rel, const SiftF2Store *st, const int16 *phys, const SiftPreaggCubeDesc *cd, const SiftAggSpec *spec,
					uint64 elem_dims, uint64 fonly, List *quals)
{
	const uint8 want_kind = sift_agg_preagg_fn_map(spec->ext->elem.fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;

	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind || spec->ext->resid != NIL)
		return false;
	for (int d = 0; d < spec->ext->ndims; d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];

		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			const int	raw_rleaf = xd->nkeys == 1 && xd->fsrc[0] == SAGG_SRC_ATTR ?
				heap_att_leaf(rel, st, xd->fatt[0]) : -1;
			const int	rleaf = phys_leaf(st, phys, raw_rleaf);

			if (rleaf < 0 || (sift_agg_preagg_find_dim(cd, rleaf) < 0 && !is_sort_key_leaf(st, raw_rleaf)))
				return false;
		}
		else if ((xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) || spec->ext->on[d] != NIL)
			return false;
	}
	for (int c = 0; c < spec->ext->elem.ncols; c++)
	{
		int			leaf,
					d;
		bool		is_text;

		if (!((elem_dims >> c) & 1))
			continue;
		leaf = phys_leaf(st, phys, spec->ext->elem.col_leaf[c]);
		if (leaf < 0)
			return false;
		is_text = sift_agg_class(spec->ext->elem.col_type[c]) == SAGG_C_TEXT;
		d = sift_agg_preagg_find_dim(cd, leaf);
		if (d >= 0)
		{
			if (cd->dim_kind[d] != (is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64))
				return false;
		}
		else if (((fonly >> c) & 1))
		{
			if (cd->bin_meas == 0 || cd->meas_leaf[cd->bin_meas - 1] != leaf)
				return false;
		}
		else
			return false;
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_key_bin(spec, i) != NULL)
		{
			const SiftAggBin *bin = sift_agg_key_bin(spec, i);
			const int	raw_leaf = spec_col_leaf(st, &spec->key[i]);
			const int	leaf = phys_leaf(st, phys, raw_leaf);
			const SiftF2GranOffer offer = {.schema = st->schema};

			if (leaf < 0 ||
				(sift_agg_preagg_find_cal_dim(&offer, cd, raw_leaf, leaf, bin->stride_us, bin->origin, bin->date_source) < 0 &&
				 !is_sort_key_leaf(st, raw_leaf)))
				return false;
		}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->kind == SAGG_COUNT_ROWS)
		{
			const int	leaf = phys_leaf(st, phys, spec->ext->elem.col_leaf[0]);
			const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

			if (d < 0 || cd->dim_kind[d] != SIFT_PDIM_DICT32)
				return false;
			continue;
		}
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			const bool	is_text = sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
			const int	raw_leaf = a->arg.src == SAGG_SRC_ELEM ? spec->ext->elem.col_leaf[a->arg.slot] : spec_col_leaf(st, &a->arg);
			const int	leaf = phys_leaf(st, phys, raw_leaf);

			if (leaf < 0)
				return false;
			if (sift_agg_preagg_find_dist(cd, leaf) < 0 &&
				(a->arg.src != SAGG_SRC_ATTR ||
				 (sift_agg_preagg_find_dim_kind(cd, leaf, is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64) < 0 &&
				  (is_text || !is_sort_key_leaf(st, raw_leaf)))))
				return false;
			continue;
		}
		{
			const int	leaf = phys_leaf(st, phys, spec->ext->elem.col_leaf[a->arg.slot]);
			const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;
			const int	m = leaf >= 0 ? sift_agg_preagg_find_meas(cd, leaf) : -1;

			if (a->kind == SAGG_COUNT && d >= 0)
				continue;
			if (m < 0 || (a->kind != SAGG_COUNT && (cd->meas_kind[m] >= SIFT_PMEAS_F4) != (sift_agg_class(a->arg.typid) == SAGG_C_F64)))
				return false;
		}
	}
	return quals_match_cube(rel, st, phys, cd, quals, true);
}

static bool
cube_matches_row(Relation rel, const SiftF2Store *st, const int16 *phys, const SiftPreaggCubeDesc *cd, const SiftAggSpec *spec, List *quals)
{
	if ((cd->flags & SIFT_PCUBE_ELEMENTS) != 0)
		return false;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const int	leaf = phys_leaf(st, phys, spec_col_leaf(st, &spec->key[i]));
		const bool	is_text = sift_agg_class(spec->key[i].typid) == SAGG_C_TEXT;
		const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

		if (d < 0 || cd->dim_kind[d] != (is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64))
			return false;
	}
	for (int c = 0; spec->nfilters > 0 && c < spec->nfcols; c++)
	{
		const int	leaf = phys_leaf(st, phys, spec_col_leaf(st, &spec->fcol[c]));
		const bool	is_text = sift_agg_class(spec->fcol[c].typid) == SAGG_C_TEXT;
		const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

		if (d < 0 || cd->dim_kind[d] != (is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64))
			return false;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const int	leaf = phys_leaf(st, phys, spec_col_leaf(st, &a->arg));
		const SiftAggClass cls = sift_agg_class(a->arg.typid);
		int			m,
					d;

		if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_GROUPING)
			continue;
		if (leaf < 0)
			return false;
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			d = sift_agg_preagg_find_dim(cd, leaf);
			if (sift_agg_preagg_find_dist(cd, leaf) < 0 && (d < 0 || cd->dim_kind[d] != (cls == SAGG_C_TEXT ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64)))
				return false;
			continue;
		}
		if (sift_agg_exact_float && cls == SAGG_C_F64 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
			return false;
		m = sift_agg_preagg_find_meas(cd, leaf);
		d = sift_agg_preagg_find_dim(cd, leaf);
		if (a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
		{
			if ((m < 0 || cd->meas_kind[m] >= SIFT_PMEAS_F4) && (d < 0 || cd->dim_kind[d] != SIFT_PDIM_INT64))
				return false;
		}
		else if (m >= 0)
		{
			if ((cd->meas_kind[m] >= SIFT_PMEAS_F4) != (cls == SAGG_C_F64))
				return false;
			if (a->arg.typid == NUMERICOID && a->arg.jleaf == 0 && cd->meas_kind[m] != SIFT_PMEAS_NUM64)
				return false;
		}
		else if (!(a->kind == SAGG_COUNT && d >= 0))
			return false;
	}
	return quals_match_cube(rel, st, phys, cd, quals, false);
}

static bool
spec_preagg_eligible(const SiftAggSpec *spec, uint64 *elem_dims, uint64 *fonly)
{
	if (spec->ext != NULL)
	{
		SiftAggElemEval *ee = spec->ext->elem_where != NIL ? sift_agg_elem_eval_open(CurrentMemoryContext, spec->ext->elem_where) : NULL;

		if (!spec->ext->unnest || spec->ext->elem.image != 0 || !sift_agg_preagg_fn_ok(spec->ext->elem.fn) ||
			!sift_agg_elem_cells_ok_f2(spec, ee, elem_dims, true, true))
			return false;
		*fonly = sift_agg_elem_filter_only(spec, ee);
		return true;
	}
	if (!sift_agg_spec_cubeable(spec, false, true, true) || !sift_agg_preagg_fcols_cubeable(spec))
		return false;
	foreach_ptr(Node, qual, spec->vqual)
	{
		SiftPreaggQual q;
		int			nl = 0;

		if (!sift_agg_preagg_compile_qual(qual, &q, &nl))
			return false;
	}
	return true;
}

static double
cube_granule_coverage(Relation rel, const SiftPart *part, const SiftPreaggPart *pp, const SiftPreaggCubeDesc *cd)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_PREAGG);
	uint32	   *dir;
	uint32		covered = 0;

	if (sec == NULL || pp->hdr.ngranules == 0)
		return 0.0;
	dir = palloc(((Size) pp->hdr.ngranules + 1) * sizeof(uint32));
	sift_part_read_section_bytes(rel, part, sec, cd->gran_dir_off, ((uint64) pp->hdr.ngranules + 1) * sizeof(uint32), dir);
	for (uint32 g = 0; g < pp->hdr.ngranules; g++)
		if (dir[g + 1] > dir[g])
			covered++;
	pfree(dir);
	return (double) covered / (double) pp->hdr.ngranules;
}

static double
part_preagg_cov(Relation rel, const SiftF2Store *st, const SiftPlanSnapshot *plan, bool is_table,
				const SiftPartDesc *d, uint64 part_id, bool allow_put,
				const SiftAggSpec *spec, uint64 elem_dims, uint64 fonly, List *quals, MemoryContext cx)
{
	int			ncubes = 0;
	const SiftPreaggCubeDesc *cubes = NULL;
	const int16 *phys = NULL;
	uint64		cov_loaded = 0;
	const double *cov_cached = NULL;
	SiftPart   *part = NULL;
	SiftPreaggPart *pp = NULL;
	bool		from_cache = sift_plan_preagg_get(plan, d->part_gen, d->header_blk, st->schema_hash,
												  st->ncols, &ncubes, &cubes, &phys, &cov_loaded, &cov_cached);
	double		cov = 0.0;

	if (!from_cache)
	{
		double		cov_buf[SIFT_PREAGG_MAX_CUBES] = {0};

		part = sift_part_open_desc(rel, d, (uint32) part_id);
		pp = part != NULL ? sift_preagg_part_open(rel, part) : NULL;
		phys = part != NULL && is_table ? sift_f2_store_part_phys(st, st->host->build_col_map(st, rel, part, cx), cx) : NULL;
		ncubes = pp != NULL ? pp->hdr.ncubes : 0;
		cubes = pp != NULL ? pp->cube : NULL;
		for (int k = 0; k < ncubes; k++)
		{
			const SiftPreaggCubeDesc *cd = &cubes[k];
			const bool	ok = spec->ext != NULL ?
				cube_matches_unnest(rel, st, phys, cd, spec, elem_dims, fonly, quals) :
				cube_matches_row(rel, st, phys, cd, spec, quals);

			if (ok)
			{
				cov_buf[k] = cube_granule_coverage(rel, part, pp, cd);
				cov_loaded |= UINT64_C(1) << k;
				if (cov_buf[k] > cov)
					cov = cov_buf[k];
			}
		}
		if (allow_put)
			sift_plan_preagg_put(plan, d->part_gen, d->header_blk, st->schema_hash,
								 ncubes, cubes, phys, st->ncols, cov_loaded, cov_buf);
	}
	else
	{
		for (int k = 0; k < ncubes; k++)
		{
			const SiftPreaggCubeDesc *cd = &cubes[k];
			const bool	ok = spec->ext != NULL ?
				cube_matches_unnest(rel, st, phys, cd, spec, elem_dims, fonly, quals) :
				cube_matches_row(rel, st, phys, cd, spec, quals);

			if (ok)
			{
				double		c;

				if (cov_loaded & (UINT64_C(1) << k))
					c = cov_cached[k];
				else
				{
					if (pp == NULL)
					{
						part = sift_part_open_desc(rel, d, (uint32) part_id);
						pp = part != NULL ? sift_preagg_part_open(rel, part) : NULL;
					}
					c = pp != NULL ? cube_granule_coverage(rel, part, pp, cd) : 0.0;
					sift_plan_preagg_set_cov(plan, d->part_gen, d->header_blk, st->schema_hash, k, c);
				}
				if (c > cov)
					cov = c;
			}
		}
	}
	return cov;
}

static double
f2_preagg_answered(Oid relid, bool is_table, const SiftAggSpec *spec, List *quals)
{
	const SiftF2Store *st = sift_f2_store_from_oid(relid);
	MemoryContext cx,
				old;
	uint64		elem_dims = 0,
				fonly = 0;
	Relation	rel;
	const SiftPlanSnapshot *plan;
	double		vis = 1.0,
				preagg_rows = 0.0,
				covered_rows = 0.0,
				answered = 0.0;
	const bool	count_only = spec->ext == NULL && spec->vqual == NIL && quals == NIL &&
		spec->indexqual == NIL && spec->jsonqual == NIL && spec->marker == NULL &&
		sift_agg_spec_count_only(spec);

	if (!st->spec.preagg || spec->tid_range || spec->scope_weights != NULL || spec->rows || spec->lock_k > 0 || spec->affine)
		return 0.0;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 preagg answered");
	old = MemoryContextSwitchTo(cx);
	if (!spec_preagg_eligible(spec, &elem_dims, &fonly))
	{
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return 0.0;
	}
	rel = relation_open(relid, AccessShareLock);
	{
		bool		known = false;
		const bool	has_preagg = sift_col_plan_synopsis_has_preagg_meta(rel, &known);

		if (known && !has_preagg)
		{
			relation_close(rel, AccessShareLock);
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			return 0.0;
		}
	}
	plan = sift_plan_cache_get_plan(rel);
	if (plan->total_rows <= plan->total_dead)
	{
		relation_close(rel, AccessShareLock);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return 0.0;
	}
	{
		bool		known = false;
		const bool	has_preagg = sift_col_plan_synopsis_has_preagg(rel, plan, &known);

		if (known && !has_preagg)
		{
			relation_close(rel, AccessShareLock);
			MemoryContextSwitchTo(old);
			MemoryContextDelete(cx);
			return 0.0;
		}
	}
	if (!is_table)
	{
		Relation	hrel = relation_open(rel->rd_index->indrelid, AccessShareLock);

		vis = hrel->rd_rel->relpages > 0 ? Min(1.0, (double) hrel->rd_rel->relallvisible / hrel->rd_rel->relpages) : 0.0;
		relation_close(hrel, AccessShareLock);
	}
	if (vis > 0.0)
	{
		struct
		{
			const SiftPartDesc *d;
			uint64		part_id;
			double		rows;
		}			parts[16];
		const SiftPartDesc *best_d = NULL;
		uint64		best_part_id = 0;
		int			nparts = 0;

		for (int i = 0; i < plan->npartitions; i++)
		{
			const SiftPlanPartList *pl = &plan->partlists[i];

			for (int j = 0; j < pl->nparts; j++)
			{
				const SiftPartDesc *d = &pl->parts[j];
				double		clean;

				if (!(d->ext_flags & SIFT_PART_EXT_PREAGG) || d->nrows == 0 || d->col_delta_blk != InvalidBlockNumber)
					continue;
				if (spec->ext != NULL)
					clean = d->ndead == 0 ? 1.0 : Max(0.0, 1.0 - (double) d->ndead * (double) sift_f2_granule_rows() / Max((double) d->nrows, 1.0));
				else
					clean = d->ndead * 20 <= d->nrows ? 1.0 : 0.0;
				if (clean <= 0.0)
					continue;
				preagg_rows += (double) d->nrows * clean;
				if (!count_only && nparts < 16)
				{
					parts[nparts].d = d;
					parts[nparts].part_id = pl->part_id;
					parts[nparts].rows = (double) d->nrows * clean;
					nparts++;
				}
				else if (!count_only)
					nparts++;
				if (best_d == NULL || d->nrows > best_d->nrows)
				{
					best_d = d;
					best_part_id = pl->part_id;
				}
			}
		}
		if (count_only)
			answered = Min(preagg_rows / Max((double) plan->total_rows, 1.0), 1.0);
		else if (nparts > 16 && best_d != NULL)
		{
			const double cov = part_preagg_cov(rel, st, plan, is_table, best_d, best_part_id, true,
											   spec, elem_dims, fonly, quals, cx);

			answered = Min(preagg_rows / Max((double) plan->total_rows, 1.0), 1.0) * cov;
		}
		else
		{
			for (int i = 0; i < nparts; i++)
				covered_rows += parts[i].rows *
					part_preagg_cov(rel, st, plan, is_table, parts[i].d, parts[i].part_id, parts[i].d == best_d,
									spec, elem_dims, fonly, quals, cx);
			answered = Min(covered_rows / Max((double) plan->total_rows, 1.0), 1.0);
		}
	}
	relation_close(rel, AccessShareLock);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return answered * vis;
}

static double
f2_scope_stored_share(const SiftAggSpec *spec)
{
	Relation	base = relation_open(spec->relid, AccessShareLock);
	Relation	summary = relation_open(spec->route->summary_oid, AccessShareLock);
	const double share = sift_scope_am_stored_share(base, summary);

	relation_close(summary, AccessShareLock);
	relation_close(base, AccessShareLock);
	return share;
}

static bool
f2_preagg_uses_scope_summary(const SiftAggSpec *spec)
{
	return spec->route != NULL && spec->route->keys != NULL &&
		OidIsValid(spec->route->summary_oid) &&
		spec->ext != NULL && spec->ext->unnest &&
		sift_agg_two_scope_eligible(spec);
}

static double
f2_preagg_stored_share(const SiftAggSpec *spec)
{
	const Oid	derived = OidIsValid(spec->derived_list_preagg) ? spec->derived_list_preagg : spec->derived_preagg;
	Relation	base,
				heap,
				index;
	double		share;

	if (f2_preagg_uses_scope_summary(spec))
		return f2_scope_stored_share(spec);
	if (!OidIsValid(derived))
		return f2_preagg_answered(spec->relid, spec->is_table, spec, NIL);
	base = relation_open(spec->relid, AccessShareLock);
	heap = spec->is_table ? base : relation_open(base->rd_index->indrelid, AccessShareLock);
	index = relation_open(derived, AccessShareLock);
	share = sift_agg_derived_preagg_share(heap, index, base);
	relation_close(index, AccessShareLock);
	if (heap != base)
		relation_close(heap, AccessShareLock);
	relation_close(base, AccessShareLock);
	return share;
}

static Cost
f2_preagg_stored_read_cost(const SiftAggSpec *spec, double rows, double stored, Oid *summary_oid_out)
{
	Oid			summary_oid = InvalidOid;
	double		pages = 0.0;
	double		decode_work = 0.0;
	Relation	rel;

	if (summary_oid_out != NULL)
		*summary_oid_out = InvalidOid;
	if (f2_preagg_uses_scope_summary(spec))
		summary_oid = spec->route->summary_oid;
	else if (OidIsValid(spec->derived_list_preagg))
		summary_oid = spec->derived_list_preagg;
	else if (OidIsValid(spec->derived_preagg))
		summary_oid = spec->derived_preagg;
	if (!OidIsValid(summary_oid) || stored <= 0.0)
		return 0.0;
	rel = relation_open(summary_oid, AccessShareLock);
	pages = (double) RelationGetNumberOfBlocks(rel) * stored;
	relation_close(rel, AccessShareLock);
	if (pages > 0.0)
	{
		double		scale = 1.0;

		if (spec->route != NULL && spec->route->share >= 0.0 && spec->route->share < 1.0)
			scale *= spec->route->share;
		if (spec->prune_share_ppm > 0 && spec->prune_share_ppm < 1000000)
			scale *= (double) spec->prune_share_ppm / 1000000.0;
		else if (!spec->is_table && spec->nparts == 0 && OidIsValid(spec->relid) && spec->vqual != NIL)
			scale *= sift_f2_agg_range_prune(spec->relid, spec->vqual);
		if (spec->key_runs > 0 && spec->key_share >= 0.0 && spec->key_share < 1.0)
			scale = Min(scale, spec->key_share);
		if (scale < 1.0)
			pages = Max(pages * scale, 1.0);
		decode_work = Max(rows * stored, 0.0);
	}
	if (summary_oid_out != NULL)
		*summary_oid_out = summary_oid;
	return sift_preagg_stored_read_work(pages, decode_work) * SIFT_PREAGG_STORED_WORK_COST;
}

extern bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);

const SiftPreaggOps sift_f2_preagg_ops = {
	.keeps_cubes = preagg_keeps_cubes,
	.answered = f2_preagg_answered,
	.stored_share = f2_preagg_stored_share,
	.stored_read_cost = f2_preagg_stored_read_cost,
	.cohort_worth_stored = sift_f2_preagg_cohort_worth_stored
};

static bool
dict_has_dict32(Oid relid, bool is_table, int att)
{
	return !is_table && sift_f2_ops_leaf_holds(relid, is_table, att, SAGG_C_TEXT);
}

const SiftDictOps sift_f2_dict_ops = {
	.has_dict32 = dict_has_dict32
};

/* a top-level key is the leaf whose chunks keep its presence; a deeper path the scalar leaf the paths option declares at it */
static int
jsonb_key_leaf(Oid relid, bool is_table pg_attribute_unused(), int att, const List *path)
{
	const SiftF2Store *st;
	const char *k;

	if (list_length(path) > 1)
		return sift_f2_jsonb_path_leaf(relid, att, path);
	st = sift_f2_store_from_oid(relid);
	k = strVal(linitial(path));
	return st->host->key_leaf != NULL ? st->host->key_leaf(st, att, k, strlen(k)) : -1;
}

const SiftJsonbOps sift_f2_jsonb_ops = {
	.key_leaf = jsonb_key_leaf,
	.member_leaf = sift_f2_jsonb_member_leaf,
	.path_declared = sift_f2_jsonb_path_declared,
	.key_exists = true,
	.key_presence = true,
	.exact_values = true,
	.array_length = true,
	.unnest_keys = true,
	.paths_plan_cheap = sift_f2_jsonb_paths_plan_cheap,
	.paths_exact = sift_f2_jsonb_paths_exact,
	.recordset_exact = sift_f2_jsonb_recordset_exact,
	.float8_paths_bounded = sift_f2_jsonb_float8_paths_bounded,
	.int_casts = true,
	.path_casts = true,
	.doc_presence = true,
	.row_quals = true,
	.raise_after_quals = true,
	.raise_after_filter = true,
	.raise_in_groups = true,
	.unnest_raise_rows = true,
	.tests_raise_in_groups = true,
	.streams = true,
	.where_flags = true,
	.table_elems = true,
	.unnest_run = sift_agg_unnest_run,
	.unnest_arms = sift_agg_unnest_run_arms,
	.unnest_two_level = sift_agg_unnest_two_level,
	.unnest_two_level_multi = sift_agg_unnest_two_level_multi,
	.two_lookup_distinct_ok = two_preagg_lookup_distinct_ok,
	.two_gran_set_new = two_preagg_gran_set_new,
	.two_scope_eligible = sift_agg_two_scope_eligible,
	.two_stream_specs = sift_two_stream_specs,
	.two_scope_level = sift_agg_two_scope_level,
	.unnest_par = &sift_f2_unnest_par_ops
};
