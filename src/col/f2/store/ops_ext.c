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

#include "agg/cube.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/test.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/store.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/unnest/run.h"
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
phys_leaf(const int16 *phys, int leaf)
{
	return leaf < 0 ? -1 : phys != NULL ? phys[leaf] : leaf;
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
	(void) is_unnest;
	foreach_ptr(Expr, clause, quals)
	{
		List	   *vars = pull_var_clause((Node *) clause, 0);
		int			attno = 0,
					raw_leaf,
					leaf,
					dim;

		if (vars == NIL)
			return false;
		foreach_node(Var, v, vars)
		{
			if (attno == 0)
				attno = v->varattno;
			else if (attno != v->varattno)
				return false;
		}
		raw_leaf = heap_att_leaf(rel, st, attno);
		leaf = phys_leaf(phys, raw_leaf);
		if (leaf < 0)
			return false;
		if (IsA(clause, NullTest))
			continue;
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

	if ((cd->flags & SIFT_PCUBE_KIND) != want_kind)
		return false;
	for (int c = 0; c < spec->ext->elem.ncols; c++)
	{
		int			leaf,
					d;
		bool		is_text;

		if (!((elem_dims >> c) & 1))
			continue;
		leaf = phys_leaf(phys, spec->ext->elem.col_leaf[c]);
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
			const int	raw_leaf = spec_col_leaf(st, &spec->key[i]);
			const int	leaf = phys_leaf(phys, raw_leaf);

			if (leaf < 0 || (sift_agg_preagg_find_dim_kind(cd, leaf, SIFT_PDIM_MONTH) < 0 && !is_sort_key_leaf(st, raw_leaf)))
				return false;
		}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->kind == SAGG_COUNT_ROWS)
		{
			const int	leaf = phys_leaf(phys, spec->ext->elem.col_leaf[0]);
			const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

			if (d < 0 || cd->dim_kind[d] != SIFT_PDIM_DICT32)
				return false;
			continue;
		}
		if (a->kind == SAGG_COUNT_DISTINCT)
		{
			const bool	is_text = sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
			const int	raw_leaf = a->arg.src == SAGG_SRC_ELEM ? spec->ext->elem.col_leaf[a->arg.slot] :
					a->arg.attno >= 1 && a->arg.attno <= st->natts ? st->att_first[a->arg.attno] : -1;
			const int	leaf = phys_leaf(phys, raw_leaf);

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
			const int	leaf = phys_leaf(phys, spec->ext->elem.col_leaf[a->arg.slot]);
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
		const int	leaf = phys_leaf(phys, spec_col_leaf(st, &spec->key[i]));
		const bool	is_text = sift_agg_class(spec->key[i].typid) == SAGG_C_TEXT;
		const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

		if (d < 0 || cd->dim_kind[d] != (is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64))
			return false;
	}
	for (int c = 0; spec->nfilters > 0 && c < spec->nfcols; c++)
	{
		const int	leaf = phys_leaf(phys, spec_col_leaf(st, &spec->fcol[c]));
		const bool	is_text = sift_agg_class(spec->fcol[c].typid) == SAGG_C_TEXT;
		const int	d = leaf >= 0 ? sift_agg_preagg_find_dim(cd, leaf) : -1;

		if (d < 0 || cd->dim_kind[d] != (is_text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64))
			return false;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const int	leaf = phys_leaf(phys, spec_col_leaf(st, &a->arg));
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
				preagg_frac = 0.0,
				gran_cov = 0.0;
	const SiftPartDesc *best_d = NULL;
	uint64		best_part_id = 0;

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
	plan = sift_plan_cache_get(rel, cx);
	if (plan->total_rows <= plan->total_dead)
	{
		relation_close(rel, AccessShareLock);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return 0.0;
	}
	if (!is_table)
	{
		Relation	hrel = relation_open(rel->rd_index->indrelid, AccessShareLock);

		vis = hrel->rd_rel->relpages > 0 ? Min(1.0, (double) hrel->rd_rel->relallvisible / hrel->rd_rel->relpages) : 0.0;
		relation_close(hrel, AccessShareLock);
	}
	if (vis > 0.0)
	{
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
				if (best_d == NULL || d->nrows > best_d->nrows)
				{
					best_d = d;
					best_part_id = pl->part_id;
				}
			}
		}
		preagg_frac = Min(preagg_rows / Max((double) plan->total_rows, 1.0), 1.0);
	}
	if (preagg_frac > 0.0 && best_d != NULL)
	{
		if (spec->ext == NULL && spec->vqual == NIL && quals == NIL && sift_agg_spec_count_only(spec))
			gran_cov = 1.0;
		else
		{
			int			ncubes = 0;
			const SiftPreaggCubeDesc *cubes = NULL;
			const int16 *phys = NULL;
			uint16		cov_loaded = 0;
			const double *cov_cached = NULL;
			SiftPart   *part = NULL;
			SiftPreaggPart *pp = NULL;
			bool		from_cache = sift_plan_preagg_get(plan, best_d->part_gen, best_d->header_blk, st->schema_hash,
														  &ncubes, &cubes, &phys, &cov_loaded, &cov_cached);

			if (!from_cache)
			{
				double		cov_buf[SIFT_PREAGG_MAX_CUBES] = {0};

				part = sift_part_open_desc(rel, best_d, (uint32) best_part_id);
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
						cov_loaded |= (uint16) (1U << k);
						if (cov_buf[k] > gran_cov)
							gran_cov = cov_buf[k];
					}
				}
				sift_plan_preagg_put(plan, best_d->part_gen, best_d->header_blk, st->schema_hash,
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
						double		cov;

						if (cov_loaded & (1U << k))
							cov = cov_cached[k];
						else
						{
							if (pp == NULL)
							{
								part = sift_part_open_desc(rel, best_d, (uint32) best_part_id);
								pp = part != NULL ? sift_preagg_part_open(rel, part) : NULL;
							}
							cov = pp != NULL ? cube_granule_coverage(rel, part, pp, cd) : 0.0;
							sift_plan_preagg_set_cov(plan, best_d->part_gen, best_d->header_blk, st->schema_hash, k, cov);
						}
						if (cov > gran_cov)
							gran_cov = cov;
					}
				}
			}
		}
	}
	relation_close(rel, AccessShareLock);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return preagg_frac * vis * gran_cov;
}

const SiftPreaggOps sift_f2_preagg_ops = {
	.keeps_cubes = preagg_keeps_cubes,
	.answered = f2_preagg_answered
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
	.paths_exact = sift_f2_jsonb_paths_exact,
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
	.unnest_par = &sift_f2_unnest_par_ops
};
