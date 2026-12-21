/*
 * col/f2/agg/preagg.c - Sift Aggregate answering granules from the cubes of SEC_PREAGG version 2 (col/f2/agg/preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys, aggregates and predicates of one statement or the groups of one granule, not the rows of the table */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/preagg/path.h"

#include <math.h>

#include "access/xact.h"
#include "miscadmin.h"
#include "storage/predicate.h"
#include "utils/float.h"
#include "utils/memutils.h"

#include "access/genam.h"
#include "access/relation.h"

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/am.h"

#include "agg/agg.h"
#include "agg/plan/index_advice.h"
#include "agg/stats.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/totals.h"
#include "agg/group/int.h"
#include "col/f2/f2.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"

static bool def_plain(const SiftColDef *d) { return d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) && !(d->flags & SIFT_COLD_LOSSY) && !sift_col_def_has_path(d); }
static bool path_scalar(const SiftColDef *d) { return d->kind == SIFT_COLK_SCALAR && sift_col_def_has_kinds(d) && !(d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_ASTEXT)); }
static bool path_astext_scalar(const SiftColDef *d) { return d->kind == SIFT_COLK_SCALAR && d->store == SIFT_COLS_STR && d->type == SIFT_COLT_TEXT && (d->flags & SIFT_COLD_ASTEXT) && sift_col_def_has_kinds(d) && !(d->flags & SIFT_COLD_LOSSY); }
bool sift_agg_preagg_row_dim(const SiftColDef *d) { return def_plain(d) || (d->parent < 0 && (path_scalar(d) || path_astext_scalar(d))); }

bool
sift_agg_preagg_path_count(const SiftAggCol *arg, const SiftColDef *d)
{
	if (d->parent >= 0 || arg->jtype || (!path_scalar(d) && !(path_astext_scalar(d) && arg->typid == TEXTOID && !arg->jsonb_cast && !arg->jint)))
		return false;
	if (arg->typid == TEXTOID)
		return d->type == SIFT_COLT_TEXT;
	if (arg->typid == BOOLOID)
		return d->type == SIFT_COLT_BOOL;
	return (arg->jint || arg->jsonb_cast) && d->store == SIFT_COLS_INT && d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8;
}

SiftAggPreagg *
sift_agg_preagg_begin(const SiftAggSpec *spec, SiftAggGroup *g, const int *first, SiftAggVet *vet, AggVisMap *vis, SiftAggScanStats *stats)
{
	SiftAggPreagg *pa;
	const int	nquals = spec->derived_quals_implied ? 0 : list_length(spec->vqual);
	SiftPreaggQual *quals = NULL;
	bool		dist = false;

	int			nqual_leaves = 0;
	bool		quals_unusable = false;

	if (!sift_agg_spec_cubeable(spec, OidIsValid(spec->derived_preagg), true, true) || !sift_agg_preagg_fcols_cubeable(spec))
		return NULL;
	if (nquals > 0)
	{
		quals = palloc0(nquals * sizeof(*quals));
		foreach_ptr(Node, qual, spec->vqual)
			if (!sift_agg_preagg_compile_qual(qual, &quals[foreach_current_index(qual)], &nqual_leaves))
			{
				pfree(quals);
				quals = NULL;
				if (!OidIsValid(spec->derived_preagg))
					return NULL;
				quals_unusable = true;
				break;
			}
	}
	pa = palloc0(sizeof(SiftAggPreagg));
	pa->quals = quals;
	pa->nquals = quals != NULL ? nquals : 0;
	pa->nqual_leaves = quals != NULL ? nqual_leaves : 0;
	pa->quals_unusable = quals_unusable;
	pa->stored_quals = pa->quals;
	pa->stored_nquals = pa->nquals;
	pa->stored_nqual_leaves = pa->nqual_leaves;
	pa->stored_quals_unusable = pa->quals_unusable;
	pa->fc = sift_agg_preagg_fcols_begin(spec);
	pa->first = first;
	pa->spec = spec;
	pa->group = g;
	pa->vet = vet;
	pa->vis = vis;
	pa->stats = stats;
	pa->agg_leaf = palloc(spec->naggs * sizeof(int));
	for (int i = 0; i < spec->nkeys; i++)
	{
		const Oid type = spec->key[i].typid;

		if (spec->key[i].src == SAGG_SRC_DIM)
		{
			pa->key_leaf[i] = -1;
			pa->key_type[i] = sift_agg_class(type) == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
			continue;
		}
		pa->key_leaf[i] = spec->key[i].jleaf > 0 ? spec->key[i].jleaf - 1 : first[spec->key[i].attno];
		pa->key_type[i] = sift_agg_class(type) == SAGG_C_TEXT ? SVEC_DICT32 :
			type == UUIDOID ? SVEC_UUID : type == BYTEAOID ? SVEC_STRVIEW : type == NUMERICOID ? SVEC_NUM64 : SVEC_I64;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCol *a = &spec->agg[j].arg;

		pa->agg_leaf[j] = spec->agg[j].kind == SAGG_COUNT_STAR || spec->agg[j].kind == SAGG_GROUPING ? -1 : a->jleaf > 0 ? a->jleaf - 1 : first[a->attno];
		dist |= spec->agg[j].kind == SAGG_COUNT_DISTINCT;
	}
	pa->pcx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift agg preagg part");
	pa->gcx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift agg preagg granule");
	pa->kb = palloc0(sizeof(KeyBatch));
	for (int i = 0; i < spec->nkeys; i++)
	{
		pa->kb->data[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_vec_cell_size(pa->key_type[i]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		if (sift_agg_key_bin(spec, i) != NULL)
			pa->bin_out[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	if (dist)
	{
		pa->ddata = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		pa->scratch = palloc(SIFT_PAG_DIST_BM_BITS * sizeof(int64));
	}
	pa->totals = sift_agg_totals_begin(spec, g, first, vet, vis, stats);
	return pa;
}

void
sift_agg_preagg_set_group(SiftAggPreagg *pa, SiftAggGroup *g)
{
	pa->group = g;
	sift_agg_totals_set_group(pa->totals, g);
}

void
sift_agg_preagg_set_star(SiftAggPreagg *pa, const SiftAggStarRun *star)
{
	pa->star = star;
}

void
sift_preagg_note_miss(SiftPreaggMisses *ms, Relation rel, const char *slug, bool fixable)
{
	if (!OidIsValid(ms->relid) && rel != NULL)
		ms->relid = RelationGetRelid(rel);
	for (int i = 0; i < ms->n; i++)
		if (ms->at[i].fixable == fixable && strcmp(ms->at[i].slug, slug) == 0)
		{
			ms->at[i].units++;
			return;
		}
	if (ms->n < lengthof(ms->at))
		ms->at[ms->n++] = (typeof(ms->at[0])) {slug, fixable, 1};
}

void
sift_preagg_report_misses(const SiftPreaggMisses *ms)
{
	int64		total = 0;

	for (int i = 0; i < ms->n; i++)
	{
		sift_stats_rollup_miss(ms->relid, ms->at[i].slug, ms->at[i].fixable, 1, ms->at[i].units);
		total += ms->at[i].units;
	}
	if (total > 0)
		sift_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, total);
}

void
sift_agg_preagg_end(SiftAggPreagg *pa)
{
	sift_preagg_report_misses(&pa->misses);
	for (int i = 0; i < pa->misses.n; i++)
		if (pa->misses.at[i].fixable && (strcmp(pa->misses.at[i].slug, "no_preagg") == 0 ||
			strcmp(pa->misses.at[i].slug, "no_matching_cube") == 0))
		{
			Relation    base = relation_open(pa->misses.relid, NoLock);
			Oid         table = base->rd_index != NULL ? base->rd_index->indrelid : pa->misses.relid;

			sift_stats_rollup_advice(pa->misses.relid, pa->misses.at[i].slug, table, sift_agg_index_advice(base, pa->spec));
			relation_close(base, NoLock);
		}
	sift_agg_totals_end(pa->totals);
	pa->totals = NULL;
	sift_agg_preagg_close_stored(pa);
	MemoryContextDelete(pa->pcx);
	MemoryContextDelete(pa->gcx);
}

void
sift_agg_preagg_finish(SiftAggPreagg *pa, const SiftAggSpec *spec, Relation index, bool elig, uint64 scanned)
{
	const char *slug;

	if (pa != NULL)
	{
		sift_agg_preagg_end(pa);
		return;
	}
	if (!elig || index == NULL || scanned == 0)
		return;
	slug = spec->tid_range ? "tid_range" : spec->nfilters != 0 ? "filter_clause" :
		!sift_agg_spec_cubeable(spec, OidIsValid(spec->derived_preagg), true, true) ? "query_not_in_cube" : "qual_not_in_cube";
	sift_stats_rollup_miss(RelationGetRelid(index), slug, false, 1, (int64) scanned);
	sift_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, (int64) scanned);
}

/* ---- the cube of a part ---- */

static int
find_dim(const SiftPreaggCubeDesc *cd, int leaf, SiftPreaggDimKind kind)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf && cd->dim_kind[d] == kind)
			return d;
	return -1;
}

static int
find_meas(const SiftPreaggCubeDesc *cd, int leaf, bool is_float, bool scaled)
{
	for (int m = 0; m < cd->nmeasures; m++)
		if (cd->meas_leaf[m] == leaf && (cd->meas_kind[m] >= SIFT_PMEAS_F4) == is_float && (cd->meas_kind[m] == SIFT_PMEAS_NUM64) == scaled)
			return m;
	return -1;
}


static bool
path_measure(const SiftAggCol *arg, const SiftColDef *d)
{
	return !arg->jtype && path_scalar(d) &&
		((arg->typid == FLOAT8OID && d->store == SIFT_COLS_F8) || (arg->typid == FLOAT4OID && d->store == SIFT_COLS_F4) ||
		 (d->store == SIFT_COLS_INT && d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8 &&
		  (arg->typid == INT2OID || arg->typid == INT4OID || arg->typid == INT8OID || (arg->typid == NUMERICOID && arg->scale == 0))));
}

/* Where the aggregate is in the cube: false when it is not */
static bool
bind_agg(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
		 const SiftPreaggSketchSpec *sketches, const PartBind *pb, int j, AggBind *out)
{
	const SiftColSchema *schema = o->schema;
	const SiftAggCall *a = &pa->spec->agg[j];
	const int	today = pa->agg_leaf[j],
				leaf = today < 0 ? today : sift_f2_offer_leaf(o, today);
	const SiftAggClass cls = sift_agg_class(a->arg.typid);
	const bool	is_float = cls == SAGG_C_F64,
				numeric = a->arg.typid == NUMERICOID;
	const bool	elements = (cd->flags & SIFT_PCUBE_ELEMENTS) != 0;
	const bool	count = a->kind == SAGG_COUNT || a->kind == SAGG_COUNT_DISTINCT || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND;
	const SiftColDef *d = today >= 0 ? &schema->cols[today] : NULL;
	int			m;

	if (!elements && sift_agg_preagg_bind_cond_agg(pa, o, pb, j, out))
		return true;
	if (a->kind == SAGG_GROUPING)
		*out = (AggBind) {ASRC_NONE, 0, -1};
	else if (a->kind == SAGG_COUNT_STAR)
		*out = (AggBind) {ASRC_ROWS, 0, -1};
	else if (leaf < 0 || (a->arg.jleaf > 0 ?
			 ((d->parent >= 0) != elements || !(path_measure(&a->arg, d) || (count && sift_agg_preagg_path_count(&a->arg, d)))) :
			 elements || !def_plain(d)))
		return false;
	else if (a->kind == SAGG_GEN_PG)
	{
		for (int k = 0; k < cd->nsketches; k++)
			if (sketches[k].leaf == leaf && sketches[k].kind < SIFT_PSK_KLL)
			{
				*out = (AggBind) {ASRC_HLL, k, leaf};
				return true;
			}
		return false;
	}
	else if (a->kind == SAGG_COUNT_DISTINCT)
	{
		const SiftPreaggDimKind dk = sift_preagg_dimension_kind(d);
		const int k = sift_agg_preagg_find_dist(cd, leaf), dim = find_dim(cd, leaf, dk);

		if (dk == 0 || (numeric && d->scale != a->arg.scale) || (k < 0 && dim < 0))
			return false;
		*out = (AggBind) {.src = k >= 0 ? ASRC_DIST : ASRC_DIM_DIST,.idx = k >= 0 ? k : dim,.leaf = leaf,.dist_kind = dk};
	}
	else if (sift_agg_exact_float && is_float && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
		return false;
	else if (a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
	{
		if ((m = find_meas(cd, leaf, false, false)) >= 0)
			*out = (AggBind) {ASRC_MEAS, m, leaf};
		else if ((m = find_dim(cd, leaf, SIFT_PDIM_INT64)) >= 0)
			*out = (AggBind) {ASRC_DIM, m, leaf};
		else
			return false;
	}
	else if ((m = find_meas(cd, leaf, is_float, numeric && a->arg.jleaf == 0)) >= 0)
	{
		if (numeric && cd->meas_kind[m] == SIFT_PMEAS_NUM64 && schema->cols[today].scale != a->arg.scale)
			return false;
		*out = (AggBind) {ASRC_MEAS, m, leaf};
		out->linear = sift_agg_agg_linear(pa->spec, a, &out->lin);
	}
	else if (a->kind == SAGG_COUNT && (m = find_dim(cd, leaf, sift_preagg_dimension_kind(d))) >= 0)
		*out = (AggBind) {ASRC_DIM, m, leaf};
	else if (a->kind == SAGG_COUNT && (m = find_dim(cd, leaf, SIFT_PDIM_NULLFLAG)) >= 0)
		*out = (AggBind) {ASRC_DIM, m, leaf};
	else if (!is_float && a->arg.derive == 0 &&
			 (a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_SUM || a->kind == SAGG_AVG) &&
			 (!numeric || schema->cols[today].scale == a->arg.scale) &&
			 (m = find_dim(cd, leaf, SIFT_PDIM_INT64)) >= 0)
		*out = (AggBind) {ASRC_DIM, m, leaf};
	else
		return false;
	return true;
}

static int
find_bin_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int raw_leaf, int phys_leaf, const SiftAggBin *bin)
{
	if (bin == NULL || bin->status != SDB_OK)
		return -1;
	return sift_agg_preagg_find_cal_dim(o, cd, raw_leaf, phys_leaf, bin->stride_us, bin->origin, bin->date_source);
}

/* How well the cube holds the statement: lower is better, -1 when it does not */
static int
bind_cube(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
		  const SiftPreaggSketchSpec *sketches, bool allow_residual, PartBind *pb)
{
	const SiftColSchema *schema = o->schema;
	int			preds;

	pb->map_dim = -1;
	pb->eval_fclause_mask = 0;
	pb->residual_fclause_mask = 0;
	pb->has_cond_stream = false;
	for (int c = 0; c < pa->spec->nfcols; c++)
		pb->fcol_dim[c] = -1;
	{
		const int	satt = pa->spec->scope_weights != NULL ? pa->spec->scope_weights->col.attno : 0;
		const int	sleaf = satt > 0 ? pa->first[satt] : -1;

		if (!sift_agg_preagg_scope_bind(pa->spec->scope_weights, o, cd, sleaf, &pb->scope))
			return -1;
	}
	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const SiftAggCol *key = &pa->spec->key[i];
		const SiftColDef *d;
		SiftPreaggDimKind kind;
		int			leaf;
		const SiftAggBin *bin;

		if (key->src == SAGG_SRC_DIM)
		{
			pb->key_dim[i] = -2;
			pb->key_scale[i] = 0;
			continue;
		}
		d = &schema->cols[pa->key_leaf[i]];
		kind = sift_preagg_dimension_kind(d);
		leaf = sift_f2_offer_leaf(o, pa->key_leaf[i]);
		bin = sift_agg_key_bin(pa->spec, i);

		pb->key_dim[i] = find_dim(cd, leaf, kind);
		if (pb->key_dim[i] < 0)
			pb->key_dim[i] = find_bin_dim(o, cd, pa->key_leaf[i], leaf, bin);
		if (pb->key_dim[i] < 0 || !sift_agg_preagg_row_dim(d) ||
			(key->typid == NUMERICOID && (d->type != SIFT_COLT_NUMERIC || kind != SIFT_PDIM_INT64 ||
										(key->scale != SIFT_AGG_SCALE_DATUM && key->scale != d->scale))) ||
			(pa->key_type[i] == SVEC_DICT32 && kind != SIFT_PDIM_DICT32) ||
			((pa->key_type[i] == SVEC_UUID || pa->key_type[i] == SVEC_STRVIEW) && kind != SIFT_PDIM_IMAGE32))
			return -1;
		pb->key_scale[i] = key->typid == NUMERICOID ? d->scale : 0;
	}
	if (pa->spec->ext != NULL)
	{
		for (int dim = 0; dim < pa->spec->ext->ndims; dim++)
		{
			const SiftAggXDim *xd = &pa->spec->ext->dim[dim];

			for (int k = 0; k < xd->nkeys; k++)
			{
				const int	fleaf = pa->first[xd->fatt[k]];
				const SiftColDef *d = fleaf >= 0 && fleaf < schema->ncols ? &schema->cols[fleaf] : NULL;
				const int	leaf = d != NULL ? sift_f2_offer_leaf(o, fleaf) : -1;
				const SiftPreaggDimKind kind = d != NULL ? sift_preagg_dimension_kind(d) : 0;

				if (d == NULL || !sift_agg_preagg_row_dim(d) || kind == 0)
					return -1;
				pb->star_key_dim[dim][k] = find_dim(cd, leaf, kind);
				if (pb->star_key_dim[dim][k] < 0 && xd->mode == SAGG_J_RANGE_SMALL &&
					xd->ftype[k] == DATEOID)
				{
					if (pa->star != NULL)
					{
						const SiftStarDim *sd = sift_agg_star_dim_try(pa->star, dim);

						if (sd == NULL || !sift_agg_preagg_range_month_aligned(sd))
							return -1;
					}
					pb->star_key_dim[dim][k] = find_dim(cd, leaf, SIFT_PDIM_DATE_MONTH);
				}
				if (pb->star_key_dim[dim][k] < 0)
					return -1;
			}
		}
	}
	pb->reads = (SiftPreaggReads) {0};
	pb->has_dist = false;
	for (int j = 0; j < pa->spec->naggs; j++)
	{
		const SiftAggCall *a = &pa->spec->agg[j];
		const bool	bound = bind_agg(pa, o, cd, sketches, pb, j, &pb->agg[j]);

		if (!sift_agg_preagg_bind_agg_filter(pa, o, cd, pb, j, bound, allow_residual))
			return -1;
		pb->has_dist |= pb->agg[j].src == ASRC_DIST || pb->agg[j].src == ASRC_DIM_DIST;
		if (pb->agg[j].src == ASRC_DIST)
			pb->reads.dist |= UINT32_C(1) << pb->agg[j].idx;
		if (pb->agg[j].src == ASRC_MEAS)
		{
			const uint32 bit = UINT32_C(1) << pb->agg[j].idx;
			const bool	sum = a->kind == SAGG_SUM || a->kind == SAGG_AVG;

			pb->reads.meas |= bit;
			pb->reads.minmax |= a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND || pb->agg[j].linear ? bit : 0;
			pb->reads.float_sum |= sum && sift_agg_class(a->arg.typid) == SAGG_C_F64 ? bit : 0;
		}
	}
	if ((cd->flags & SIFT_PCUBE_ELEMENTS) && !sift_agg_preagg_bind_map(pa->spec, pa->agg_leaf, o, cd, pb))
		return -1;
	preds = sift_agg_preagg_bind_preds(o, cd, pb);

	return preds < 0 ? -1 : cd->ndims + preds;
}

static bool
hybrid_range_pred_ok(const SiftColSchema *schema, const SiftColPred *p)
{
	const SiftColDef *d;

	if (p->op != SIFT_COLOP_GE && p->op != SIFT_COLOP_GT && p->op != SIFT_COLOP_LE && p->op != SIFT_COLOP_LT)
		return false;
	if (p->col < 0 || p->col >= schema->ncols || p->nvals != 1 || p->vals[0].isnull || p->vals[0].overflow)
		return false;
	d = &schema->cols[p->col];
	if (!def_plain(d) || sift_col_def_has_kinds(d))
		return false;
	if (d->store == SIFT_COLS_INT)
		return true;
	return (d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8) && !isnan(p->vals[0].v.f);
}

bool
sift_agg_preagg_matches(const SiftAggSpec *spec, Relation heap, Relation base, const SiftF2Store *store,
						const SiftPreaggIndexSpec *def, const SiftPreaggCubeStats *cube_stats,
						const SiftPreaggFamilyMeta *family_meta, const SiftColPred *preds, int npreds,
						bool hybrid_range, bool *hybrid_used, int *matched_cube, double *residual_frac)
{
	const SiftPreaggPlan *plan = &def->plan;
	SiftAggPreagg *pa = sift_agg_preagg_begin(spec, NULL, store->att_first, NULL, NULL, NULL);
	SiftF2GranOffer offer = {.rel = base, .schema = store->schema, .preds = preds, .npreds = npreds};
	PartBind	pb;
	int			best = -1;
	double		best_cost = DBL_MAX;
	bool		best_hybrid = false;
	double		best_rfrac = 0.0;

	if (hybrid_used != NULL)
		*hybrid_used = false;
	if (matched_cube != NULL)
		*matched_cube = 0;
	if (residual_frac != NULL)
		*residual_frac = 0.0;
	if (pa == NULL || pa->quals_unusable)
	{
		if (pa != NULL)
			sift_agg_preagg_end(pa);
		return false;
	}
	pb = (PartBind) {.agg = palloc_array(AggBind, spec->naggs), .agg_cell_mode = palloc_array(uint8, Max(spec->naggs, 1)),
		.first = store->att_first, .pred_dim = palloc_array(int, Max(npreds, 1)), .fcol_dim = palloc_array(int, Max(spec->nfcols, 1)),
		.quals = pa->quals, .nquals = pa->nquals, .nqual_leaves = pa->nqual_leaves, .qual_dim = palloc_array(int, Max(pa->nqual_leaves, 1)),
		.cond_streams = def->ncond_streams > 0 ? def->cond_streams : NULL, .ncond_streams = def->ncond_streams};
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];
		const int	score = bind_cube(pa, &offer, cd, plan->sketches[k], hybrid_range, &pb);
		bool		cube_hybrid = false;
		bool		ok = score == cd->ndims;
		double		rfrac = 0.0;

		if (!ok && hybrid_range && score > cd->ndims)
		{
			bool		all_hybrid = true;

			for (int p = 0; p < npreds; p++)
				if (pb.pred_dim[p] < 0 && !hybrid_range_pred_ok(store->schema, &preds[p]))
				{
					all_hybrid = false;
					break;
				}
			ok = all_hybrid;
			cube_hybrid = ok;
		}
		if (ok && pb.residual_fclause_mask != 0)
		{
			rfrac = sift_agg_preagg_residual_frac(pa, heap, base, store, pb.residual_fclause_mask);
			if (rfrac >= 1.0)
				ok = false;
		}
		if (ok)
		{
			const double res_rows = rfrac * (double) Max(sift_f2_granule_rows(), 1) * 8.0;
			double		cost;

			if (family_meta != NULL && k < family_meta->hdr.ncubes)
			{
				const SiftPreaggRouteInput rin = {
					.selectivity = 1.0, .groups = 0.0, .uncovered_rows = (cube_hybrid ? (double) sift_f2_granule_rows() : 0.0) + res_rows,
					.granule_grain = def->granularity == SIFT_PREAGG_GRANULE,
					.has_scope = spec->scope_weights != NULL, .has_lookup = spec->ext != NULL,
					.uncovered_preds = score - cd->ndims
				};
				cost = sift_preagg_cube_route_cost(&family_meta->cube[k], &rin);
			}
			else
			{
				const SiftPreaggCostInput ci = {
					.cube_bytes = cube_stats != NULL ? (double) cube_stats[k].bytes : 0.0,
					.est_cells = cube_stats != NULL ? cube_stats[k].est_cells : 0.0,
					.uncovered_rows = res_rows,
					.boundary_rows = cube_hybrid ? (double) sift_f2_granule_rows() : 0.0,
					.cell_size = cube_stats != NULL ? cube_stats[k].cell_size : (uint32) sift_pag_cell_size(cd),
					.ndims = cd->ndims
				};
				cost = sift_preagg_physical_cost(&ci);
			}
			if (cost < best_cost)
			{
				best = k;
				best_cost = cost;
				best_hybrid = cube_hybrid;
				best_rfrac = rfrac;
			}
		}
	}
	if (best >= 0)
	{
		if (hybrid_used != NULL)
			*hybrid_used = best_hybrid;
		if (matched_cube != NULL)
			*matched_cube = best;
		if (residual_frac != NULL)
			*residual_frac = best_rfrac;
	}
	sift_agg_preagg_end(pa);
	return best >= 0;
}

/* the generation of the dictionary of a part of host: the indexes of the children of a partitioned table each count their parts from 1, and a group folds the children (0: no part) */
uint64
sift_agg_dict_gen(Relation host, uint64 part_gen)
{
	return part_gen == 0 ? 0 : ((uint64) RelationGetRelid(host) << 32) ^ part_gen;
}

bool
sift_agg_preagg_bind_part(SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftDerivedRecord *record)
{
	PartBind   *pb = &pa->pb;
	MemoryContext old;
	int			best = -1;
	double		best_cost = DBL_MAX;

	if (record != NULL ? pa->stored_quals_unusable : pa->quals_unusable)
		return false;
	MemoryContextReset(pa->pcx);
	old = MemoryContextSwitchTo(pa->pcx);
	*pb = (PartBind) {.gen = o->desc->part_gen,.bound = true,.derived = record != NULL};
	const bool	allow_residual = record == NULL || pa->stored.granularity == SIFT_PREAGG_GRANULE;

	pb->agg = palloc(pa->spec->naggs * sizeof(AggBind));
	pb->agg_cell_mode = palloc(Max(pa->spec->naggs, 1) * sizeof(uint8));
	pb->dist_dict = palloc0(pa->spec->naggs * sizeof(SiftKeyDict));
	pb->pred_dim = palloc(Max(o->npreds, 1) * sizeof(int));
	pb->quals = record != NULL ? pa->stored_quals : pa->quals;
	pb->nquals = record != NULL ? pa->stored_nquals : pa->nquals;
	pb->nqual_leaves = record != NULL ? pa->stored_nqual_leaves : pa->nqual_leaves;
	pb->first = pa->first;
	pb->qual_dim = pb->nqual_leaves > 0 ? palloc(pb->nqual_leaves * sizeof(int)) : NULL;
	pb->fcol_dim = palloc(Max(pa->spec->nfcols, 1) * sizeof(int));
	pb->rel = record != NULL ? pa->stored.index : o->rel;
	pb->part = record != NULL ? sift_part_open_desc(pa->stored.index, &record->part, sift_derived_part_id(pa->stored.index)) : o->part;
	pb->pp = sift_preagg_record_open(&pa->stored, pb->rel, pb->part, record, o);
	pb->cond = pb->pp != NULL ? sift_preagg_cond_open(pb->rel, pb->part) : NULL;
	if (pb->cond != NULL)
	{
		pb->cond_streams = pb->cond->streams;
		pb->ncond_streams = (int) pb->cond->hdr.nstreams;
	}
	if (pb->pp != NULL && !sift_preagg_family_meta_read(pb->rel, pb->part, &pb->family_meta))
		sift_preagg_family_meta_synth(pb->pp, 0, 0, 0, &pb->family_meta);
	if (record != NULL && pa->spec->derived_preagg_cube1 > 0 && pb->pp != NULL)
	{
		const int	pinned = pa->spec->derived_preagg_cube1 - 1;

		if (pinned < pb->pp->hdr.ncubes && bind_cube(pa, o, &pb->pp->cube[pinned], pb->pp->sketches[pinned], allow_residual, pb) >= 0)
			best = pinned;
	}
	if (best < 0 && pb->pp != NULL)
	{
		bool		best_has_residual = true;

		for (int k = 0; k < pb->pp->hdr.ncubes; k++)
		{
			if (sift_preagg_part_cube_stats(pb->pp, k).bytes == 0)
				continue;
			const int	score = bind_cube(pa, o, &pb->pp->cube[k], pb->pp->sketches[k], allow_residual, pb);

			if (score >= 0)
			{
				const bool	has_residual = pb->residual_fclause_mask != 0;
				const SiftPreaggRouteInput rin = {
					.selectivity = 1.0, .groups = 0.0, .uncovered_rows = 0.0,
					.granule_grain = pb->family_meta.hdr.grain == SIFT_PREAGG_GRANULE,
					.has_scope = pa->spec->scope_weights != NULL, .has_lookup = pa->spec->ext != NULL,
					.uncovered_preds = score - pb->pp->cube[k].ndims
				};
				const double cost = k < pb->family_meta.hdr.ncubes ?
					sift_preagg_cube_route_cost(&pb->family_meta.cube[k], &rin) : (double) score;

				if (best >= 0 && !best_has_residual && has_residual)
					continue;
				if (best < 0 || (best_has_residual && !has_residual) || cost < best_cost)
				{
					best = k;
					best_cost = cost;
					best_has_residual = has_residual;
				}
			}
		}
	}
	if (best >= 0)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[best];
		SiftF2GranOffer dict = *o;
		uint64		len;

		if (record != NULL && !(record->link.flags & SIFT_DERIVED_BASE_DICT_REF))
		{
			dict.rel = pa->stored.index;
			dict.part = pb->part;
			dict.desc = &record->part;
		}
		pb->cube = best;
		(void) bind_cube(pa, o, cd, pb->pp->sketches[best], allow_residual, pb);

		pb->usable = true;
		pb->exc = record == NULL ? sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len) : NULL;
		pb->nexc = pb->exc != NULL ? len / sizeof(*pb->exc) : 0;
		pb->usable = sift_agg_preagg_dim_dicts(&dict, cd, pb->dict, NULL);
		for (int j = 0; pb->usable && j < pa->spec->naggs; j++)
			if (pb->agg[j].src == ASRC_DIST)
				pb->usable = sift_agg_preagg_dist_dict(&dict, pb->agg[j].leaf, pb->agg[j].dist_kind, &pb->dist_dict[j]);
	}
	MemoryContextSwitchTo(old);
	return pb->usable;
}

static bool
paths_exact(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o)
{
	const SiftGranuleHeader *hdr = NULL;

	if (pb->nexc == 0)
		return true;
	for (int i = 0; i < pa->spec->nkeys; i++)
		if (pa->key_leaf[i] >= 0 && !sift_agg_preagg_leaf_exact(pb, o, pa->key_leaf[i], &hdr))
			return false;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src != ASRC_RESIDUAL && pa->agg_leaf[j] >= 0 && !sift_agg_preagg_leaf_exact(pb, o, pa->agg_leaf[j], &hdr))
			return false;
	for (int k = 0; k < o->npreds; k++)
		if (!sift_agg_preagg_leaf_exact(pb, o, o->preds[k].col, &hdr))
			return false;
	return sift_agg_preagg_quals_exact(pb, o, &hdr);
}

/* ---- the rows of the granule ---- */

bool
sift_agg_preagg_rows_known(const SiftAggVet *vet, AggVisMap *vis, const SiftF2GranOffer *o)
{
	if (o->vis != SIFT_GVIS_HEAP)
		return o->vis == SIFT_GVIS_SETTLED;
	return sift_agg_vis_part_settled(vet, o->desc) ||
		sift_agg_vis_range_all_visible(vis, vet->heap, o->desc, o->gd->tid_min, o->gd->tid_max, 4096);
}

SiftGranuleView
sift_agg_correction_view(const SiftF2GranOffer *o, const bool *want)
{
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, o->gd->data_len);	/* check-memory: allow bounded to one granule record */

	sift_phase_visit(sift_resource_id(col_preagg_overlay, correction_view_visits, count));
	sift_part_read_granule_into(o->rel, o->part, o->g, want, o->gd, rec);
	return sift_granule_open_part(o->rel, o->part, rec, o->gd->data_len, o->gd);
}

/* The cells less the excluded rows; false when the granule has to be scanned */
static bool
correct_cells(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, SiftPreaggGran *gran, const uint16 *excl, int nexcl)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	bool	   *want = palloc0(o->part->hdr.ncols);
	SiftGranuleView v;

	sift_preagg_v2_subtract_cols(cd, &pb->reads, want);
	if (pb->map_dim >= 0)
	{
		for (int j = 0; j < pa->spec->naggs; j++)
			if (pa->agg_leaf[j] >= 0 && o->schema->cols[pa->agg_leaf[j]].parent >= 0)
			{
				const int	len_leaf = sift_f2_offer_leaf(o, o->schema->cols[pa->agg_leaf[j]].parent);

				if (len_leaf >= 0)
					want[len_leaf] = true;
				break;
			}
	}
	v = sift_agg_correction_view(o, want);
	return sift_preagg_v2_subtract(cd, gran, &v, excl, (uint16) nexcl, &pb->reads);
}

/* Whether a column delta of the granule may change leaf of the scan (-1: none, as count(*) reads) */
static bool
leaf_patched(const SiftF2GranOffer *o, int leaf)
{
	return o->patch != NULL && leaf >= 0 && (o->patch_attno == NULL || (o->patch->attnum_bloom & sift_cd_att_bit(o->patch_attno[leaf])) != 0);
}

/* An aggregate of a patched leaf the cube still answers: the sum or the count of an integer measure whose least and greatest it does not read (a line reads them to prove its type) */
static bool
repatchable(const PartBind *pb, int j)
{
	const AggBind *b = &pb->agg[j];

	return b->src == ASRC_MEAS && pb->pp->cube[pb->cube].meas_kind[b->idx] == SIFT_PMEAS_INT64 && !((pb->reads.minmax >> b->idx) & 1);
}

/* The cube answers a granule its column deltas patched when they leave every key and predicate as stored, and every aggregate of a patched leaf is one it corrects */
static bool
patch_answerable(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o)
{
	if (o->patch == NULL)
		return true;
	if (o->patch_attno == NULL)
		return false;
	for (int i = 0; i < pa->spec->nkeys; i++)
		if (pa->key_leaf[i] >= 0 && leaf_patched(o, pa->key_leaf[i]))
			return false;
	if (pa->spec->ext != NULL)
	{
		for (int dim = 0; dim < pa->spec->ext->ndims; dim++)
		{
			const SiftAggXDim *xd = &pa->spec->ext->dim[dim];

			for (int k = 0; k < xd->nkeys; k++)
				if (leaf_patched(o, pa->first[xd->fatt[k]]))
					return false;
		}
	}
	for (int k = 0; k < o->npreds; k++)
		if (leaf_patched(o, o->preds[k].col))
			return false;
	if (!sift_agg_preagg_quals_patched(pb, o))
		return false;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src != ASRC_RESIDUAL && leaf_patched(o, pa->agg_leaf[j]) && (pa->spec->agg[j].arg.jleaf > 0 || !repatchable(pb, j)))
			return false;
	for (int c = 0; c < pa->spec->nfcols; c++)
		if (pa->spec->fcol[c].src == SAGG_SRC_ATTR && (pb->fcol_dim[c] >= 0 || pb->has_cond_stream || pb->residual_fclause_mask != 0))
		{
			const SiftAggCol *fc = &pa->spec->fcol[c];
			const int	fleaf = fc->jleaf > 0 ? fc->jleaf - 1 : pa->first[fc->attno];

			if (leaf_patched(o, fleaf))
				return false;
		}
	return true;
}

/* The patches of measure m (attribute attno) at the rows the snapshot still sees, as the rows and their new values; false when a value is not an integer */
static bool
measure_patches(const SiftF2GranOffer *o, int16 attno, const uint16 *dead, int ndead, uint16 *rows, int64 *values, bool *isnull, uint16 *n)
{
	SiftColDeltaPatchIter it;
	int			d = 0;

	sift_col_delta_patches_of(&it, o->patch, attno);
	*n = 0;
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		while (d < ndead && dead[d] < p->row_ordinal)
			d++;
		if (d < ndead && dead[d] == p->row_ordinal)
			continue;
		if (!(p->flags & SIFT_CDCOL_IS_NULL) && SIFT_CDCOL_KIND(p->flags) != SIFT_CELL_INT)
			return false;
		rows[*n] = p->row_ordinal;
		values[*n] = p->val.i;
		isnull[(*n)++] = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
	}
	return true;
}

/* The sums of the measures the column deltas of the granule patched, moved from the values the granule stores to the patched ones */
static bool
repatch_cells(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, SiftPreaggGran *gran, const uint16 *dead, int ndead)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	uint32		done = 0;
	uint16	   *rows = palloc(o->gd->nrows * sizeof(uint16));
	int64	   *values = palloc(o->gd->nrows * sizeof(int64));
	bool	   *isnull = palloc(o->gd->nrows);

	for (int j = 0; j < pa->spec->naggs; j++)
	{
		const int	m = pb->agg[j].idx;
		bool	   *want;
		SiftGranuleView v;
		uint16		n;

		if (!leaf_patched(o, pa->agg_leaf[j]) || ((done >> m) & 1))
			continue;
		done |= UINT32_C(1) << m;
		if (!measure_patches(o, o->patch_attno[pa->agg_leaf[j]], dead, ndead, rows, values, isnull, &n))
			return false;
		if (n == 0)
			continue;
		want = palloc0(o->part->hdr.ncols);
		for (int d = 0; d < cd->ndims; d++)
			want[cd->dim_leaf[d]] = true;
		want[cd->meas_leaf[m]] = true;
		v = sift_agg_correction_view(o, want);
		if (!sift_preagg_v2_repatch(cd, gran, &v, m, rows, values, isnull, n))
			return false;
	}
	return true;
}

static bool
has_dict_dist(const SiftAggPreagg *pa, const PartBind *pb)
{
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src == ASRC_DIST && sift_preagg_dict_dim(pb->agg[j].dist_kind))
			return true;
	return false;
}

bool
sift_agg_preagg_granule_visible(const SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	if (o->vis == SIFT_GVIS_HEAP)
		return sift_agg_preagg_rows_known(pa->vet, pa->vis, o);
	if (o->vis == SIFT_GVIS_SETTLED)
		return true;
	return o->snap != NULL && o->snap->snapshot_type == SNAPSHOT_MVCC &&
		!(IsolationIsSerializable() && CheckForSerializableConflictOutNeeded(o->rel, o->snap));
}

bool
sift_agg_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	SiftAggPreagg *pa = arg;
	PartBind   *pb = &pa->pb;
	MemoryContext old;
	SiftPreaggGran gran;
	uint16		excl[SIFT_PREAGG_DEAD_MAX];
	int			nexcl;
	bool		done = false;

	CHECK_FOR_INTERRUPTS();
	if (pa->group == NULL || !sift_agg_group_takes_cells(pa->group))
		return false;
	if (sift_agg_preagg_try_stored(pa, o) || sift_agg_preagg_count(pa->spec, pa->group, o) ||
		sift_agg_totals_try_granule(pa->totals, o))
	{
		pa->stats->grans_preagg++;
		return true;
	}
	if (pa->quals_unusable || (pa->spec->derived_quals_implied && pa->spec->vqual != NIL) ||
		(OidIsValid(pa->spec->derived_preagg) && pa->spec->genref != NIL))
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG))
	{
		sift_preagg_note_miss(&pa->misses, o->rel, o->desc->level == 0 ? "l0_part" : "no_preagg", true);
		return false;
	}
	if (pa->emb_unusable_gen != 0 && pa->emb_unusable_gen == o->desc->part_gen)
		return false;
	if ((!pb->bound || pb->derived || pb->gen != o->desc->part_gen) && !sift_agg_preagg_bind_part(pa, o, NULL))
	{
		pa->emb_unusable_gen = o->desc->part_gen;
		sift_preagg_note_miss(&pa->misses, o->rel, "no_matching_cube", true);
		return false;
	}
	if (!pb->usable)
	{
		pa->emb_unusable_gen = o->desc->part_gen;
		sift_preagg_note_miss(&pa->misses, o->rel, "no_matching_cube", true);
		return false;
	}
	if (!sift_agg_preagg_preds_answerable(pb, o) || !sift_agg_preagg_quals_safe(pb, o) || (pb->residual_fclause_mask != 0 && !sift_agg_preagg_residual_empty(pa, pb, o)))
	{
		sift_preagg_note_miss(&pa->misses, o->rel, "pred_not_in_cube", true);
		return false;
	}
	if (!patch_answerable(pa, pb, o))
	{
		sift_preagg_note_miss(&pa->misses, o->rel, "col_delta_patch", false);
		return false;
	}
	if (!sift_agg_preagg_granule_visible(pa, o))
	{
		sift_preagg_note_miss(&pa->misses, o->rel, "unsettled_visibility", true);
		return false;
	}
	if ((nexcl = sift_preagg_excl_rows(o, excl)) < 0)
	{
		sift_preagg_note_miss(&pa->misses, o->rel, "too_many_dead_rows", true);
		return false;
	}
	if (nexcl > 0 && ((pb->has_dist && has_dict_dist(pa, pb)) || pb->has_cond_stream || (pb->reads.float_sum != 0 && sift_agg_exact_float)))
	{
		sift_preagg_note_miss(&pa->misses, o->rel, "dead_rows_unsubtractable", true);
		return false;
	}
	MemoryContextReset(pa->gcx);
	old = MemoryContextSwitchTo(pa->gcx);
	if (nexcl == 0 && o->patch == NULL)
	{
		if (pb->pp->wire_layout == SIFT_PAG_WIRE_SOA)
		{
			SiftPreaggReadSpec rspec;

			sift_agg_preagg_build_read_spec(pa, pb, o, true, &rspec);
			sift_preagg_gran_read_projected(o->rel, pb->pp, pb->cube, o->g, &rspec, &gran);
		}
		else
			sift_preagg_gran_read_view(o->rel, pb->pp, pb->cube, o->g, &gran);
	}
	else
		sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.pruned_all)
		done = true;
	else if (gran.ncells == 0)
		sift_preagg_note_miss(&pa->misses, o->rel, "granule_skipped", false);
	else if (!paths_exact(pa, pb, o))
		sift_preagg_note_miss(&pa->misses, o->rel, "variant_overflow", false);
	else if ((nexcl == 0 || correct_cells(pa, pb, o, &gran, excl, nexcl)) &&
			 (o->patch == NULL || repatch_cells(pa, pb, o, &gran, excl, nexcl)))
	{
		if (pb->map_dim >= 0)
		{
			SiftF2GranOffer o_adj = *o;
			SiftGranuleDesc gd_adj = *o->gd;

			if (pb->map_dim == 0 && nexcl > 0)
			{
				gd_adj.nrows -= (uint16) nexcl;
				o_adj.gd = &gd_adj;
			}
			done = sift_agg_preagg_fold_map(pa, pa->spec, pb, &o_adj, &gran);
		}
		else
			done = sift_agg_preagg_fold_cells(pa, pb, o, &gran);
		if (!done)
			sift_preagg_note_miss(&pa->misses, o->rel, "subtract_fallback", false);
	}
	else
		sift_preagg_note_miss(&pa->misses, o->rel, "subtract_fallback", false);
	MemoryContextSwitchTo(old);
	if (done)
	{
		pa->stats->grans_preagg++;
		pa->stats->grans_preagg_delta += nexcl > 0;
	}
	return done;
}
