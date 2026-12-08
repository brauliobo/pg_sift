/*
 * col/f2/agg/preagg.c - Sift Aggregate answering granules from the cubes of SEC_PREAGG version 2 (col/f2/agg/preagg.h).
 */
/* check-memory: allow-allocs every array here follows the keys, aggregates and predicates of one statement or the groups of one granule, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "access/xact.h"
#include "miscadmin.h"
#include "storage/predicate.h"
#include "utils/float.h"
#include "utils/memutils.h"

#include "agg/agg.h"
#include "agg/stats.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/preagg_internal.h"
#include "agg/group/int.h"
#include "col/f2/f2.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"

typedef struct KeyBatch
{
	int			n;
	SiftVec		vec[SIFT_AGG_MAX_KEYS];
	SiftVec    *vp[SIFT_AGG_MAX_KEYS];
	void	   *data[SIFT_AGG_MAX_KEYS];
	uint64		valid[SIFT_AGG_MAX_KEYS][SIFT_VEC_WORDS];
	bool		any_null[SIFT_AGG_MAX_KEYS];
} KeyBatch;

struct SiftAggPreagg
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;		/* the cells of a granule fold into it; NULL: a morsel with no group, whose rows all go to the emit of the scan */
	SiftAggVet  *vet;
	AggVisMap  *vis;
	SiftAggScanStats *stats;
	int			key_leaf[SIFT_AGG_MAX_KEYS];
	bool		key_text[SIFT_AGG_MAX_KEYS];
	SiftPreaggQual *quals;
	int			nquals;
	int			nqual_leaves;
	SiftPreaggFcols *fc;		/* the columns of the FILTER clauses, NULL for none */
	const int  *first;
	int64	   *bin_out[SIFT_AGG_MAX_KEYS];	/* of a binned key, its bins */
	int		   *agg_leaf;		/* of each aggregate, -1 for count(*) */
	MemoryContext pcx;			/* what the part in hand is bound to */
	MemoryContext gcx;			/* what a granule reads */
	PartBind	pb;
	KeyBatch   *kb;
	SiftVec		dvec;
	void	   *ddata;
	int64	   *scratch;
	Oid			relid;
	struct
	{
		const char *slug;
		bool		fixable;
		int64		units;
	}			misses[8];
	int			nmisses;
};

static void
note_miss(SiftAggPreagg *pa, Relation rel, const char *slug, bool fixable)
{
	if (!OidIsValid(pa->relid) && rel != NULL)
		pa->relid = RelationGetRelid(rel);
	for (int i = 0; i < pa->nmisses; i++)
		if (pa->misses[i].fixable == fixable && strcmp(pa->misses[i].slug, slug) == 0)
		{
			pa->misses[i].units++;
			return;
		}
	if (pa->nmisses < lengthof(pa->misses))
		pa->misses[pa->nmisses++] = (typeof(pa->misses[0])) {slug, fixable, 1};
}

static bool def_plain(const SiftColDef *d) { return d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) && !(d->flags & SIFT_COLD_LOSSY) && (d->path == NULL || d->path[0] == '\0'); }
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
	const int	nquals = list_length(spec->vqual);
	SiftPreaggQual *quals = NULL;
	bool		dist = false;

	int			nqual_leaves = 0;

	if (!sift_agg_spec_cubeable(spec, false, true, true) || !sift_agg_preagg_fcols_cubeable(spec))
		return NULL;
	if (nquals > 0)
	{
		quals = palloc0(nquals * sizeof(*quals));
		foreach_ptr(Node, qual, spec->vqual)
			if (!sift_agg_preagg_compile_qual(qual, &quals[foreach_current_index(qual)], &nqual_leaves))
			{
				pfree(quals);
				return NULL;
			}
	}
	pa = palloc0(sizeof(SiftAggPreagg));
	pa->quals = quals;
	pa->nquals = nquals;
	pa->nqual_leaves = nqual_leaves;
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
		pa->key_leaf[i] = spec->key[i].jleaf > 0 ? spec->key[i].jleaf - 1 : first[spec->key[i].attno];
		pa->key_text[i] = sift_agg_class(spec->key[i].typid) == SAGG_C_TEXT;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCol *a = &spec->agg[j].arg;

		pa->agg_leaf[j] = spec->agg[j].kind == SAGG_COUNT_STAR || spec->agg[j].kind == SAGG_GROUPING ? -1 : a->jleaf > 0 ? a->jleaf - 1 : first[a->attno];
		dist |= spec->agg[j].kind == SAGG_COUNT_DISTINCT;
	}
	pa->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg preagg part");
	pa->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg preagg granule");
	pa->kb = palloc0(sizeof(KeyBatch));
	for (int i = 0; i < spec->nkeys; i++)
	{
		pa->kb->data[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		if (sift_agg_key_bin(spec, i) != NULL)
			pa->bin_out[i] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	}
	if (dist)
	{
		pa->ddata = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		pa->scratch = palloc(SIFT_PAG_DIST_BM_BITS * sizeof(int64));
	}
	return pa;
}

void
sift_agg_preagg_set_group(SiftAggPreagg *pa, SiftAggGroup *g)
{
	pa->group = g;
}

void
sift_agg_preagg_end(SiftAggPreagg *pa)
{
	int64		total_miss = 0;

	for (int i = 0; i < pa->nmisses; i++)
	{
		sift_stats_rollup_miss(pa->relid, pa->misses[i].slug, pa->misses[i].fixable, 1, pa->misses[i].units);
		total_miss += pa->misses[i].units;
	}
	if (total_miss > 0)
		sift_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, total_miss);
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
		!sift_agg_spec_cubeable(spec, false, true, true) ? "query_not_in_cube" : "qual_not_in_cube";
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
bind_agg(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int j, AggBind *out)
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

	if (a->kind == SAGG_GROUPING)
		*out = (AggBind) {ASRC_NONE, 0, -1};
	else if (a->kind == SAGG_COUNT_STAR)
		*out = (AggBind) {ASRC_ROWS, 0, -1};
	else if (leaf < 0 || (a->arg.jleaf > 0 ?
			 ((d->parent >= 0) != elements || !(path_measure(&a->arg, d) || (count && sift_agg_preagg_path_count(&a->arg, d)))) :
			 elements || !def_plain(d)))
		return false;
	else if (a->kind == SAGG_COUNT_DISTINCT)
	{
		const int	k = sift_agg_preagg_find_dist(cd, leaf),
					dim = find_dim(cd, leaf, cls == SAGG_C_TEXT ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64);

		if ((cls == SAGG_C_TEXT) != (d->store == SIFT_COLS_STR) || (k < 0 && dim < 0))
			return false;
		*out = k >= 0 ? (AggBind) {ASRC_DIST, k, leaf} : (AggBind) {ASRC_DIM_DIST, dim, leaf};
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
	else if (a->kind == SAGG_COUNT && (m = find_dim(cd, leaf, cls == SAGG_C_TEXT ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64)) >= 0)
		*out = (AggBind) {ASRC_DIM, m, leaf};
	else if (a->kind == SAGG_COUNT && (m = find_dim(cd, leaf, SIFT_PDIM_NULLFLAG)) >= 0)
		*out = (AggBind) {ASRC_DIM, m, leaf};
	else
		return false;
	return true;
}

/* How well the cube holds the statement: lower is better, -1 when it does not */
static int
bind_cube(const SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb)
{
	const SiftColSchema *schema = o->schema;
	int			preds;

	pb->map_dim = -1;
	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const SiftPreaggDimKind kind = pa->key_text[i] ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;
		const SiftColDef *d = &schema->cols[pa->key_leaf[i]];

		pb->key_dim[i] = find_dim(cd, sift_f2_offer_leaf(o, pa->key_leaf[i]), kind);
		if (pb->key_dim[i] < 0 || !sift_agg_preagg_row_dim(d) || (pa->key_text[i] ? d->type != SIFT_COLT_TEXT : d->store != SIFT_COLS_INT))
			return -1;
	}
	pb->reads = (SiftPreaggReads) {0};
	pb->has_dist = false;
	for (int j = 0; j < pa->spec->naggs; j++)
	{
		const SiftAggCall *a = &pa->spec->agg[j];

		if (!bind_agg(pa, o, cd, j, &pb->agg[j]))
			return -1;
		pb->has_dist |= pb->agg[j].src == ASRC_DIST;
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
	if (!sift_agg_preagg_fcols_bind(pa->spec, pa->first, o, cd, pb->fcol_dim))
		return -1;
	preds = sift_agg_preagg_bind_preds(o, cd, pb);

	return preds < 0 ? -1 : cd->ndims + preds;
}

/* the generation of the dictionary of a part of host: the indexes of the children of a partitioned table each count their parts from 1, and a group folds the children (0: no part) */
uint64
sift_agg_dict_gen(Relation host, uint64 part_gen)
{
	return part_gen == 0 ? 0 : ((uint64) RelationGetRelid(host) << 32) ^ part_gen;
}

static bool
bind_part(SiftAggPreagg *pa, const SiftF2GranOffer *o)
{
	PartBind   *pb = &pa->pb;
	MemoryContext old;
	int			best = -1,
				best_score = INT_MAX;

	MemoryContextReset(pa->pcx);
	old = MemoryContextSwitchTo(pa->pcx);
	*pb = (PartBind) {.gen = o->desc->part_gen,.bound = true};
	pb->agg = palloc(pa->spec->naggs * sizeof(AggBind));
	pb->dist_dict = palloc0(pa->spec->naggs * sizeof(SiftKeyDict));
	pb->pred_dim = palloc(Max(o->npreds, 1) * sizeof(int));
	pb->quals = pa->quals;
	pb->nquals = pa->nquals;
	pb->nqual_leaves = pa->nqual_leaves;
	pb->first = pa->first;
	pb->qual_dim = pa->nqual_leaves > 0 ? palloc(pa->nqual_leaves * sizeof(int)) : NULL;
	pb->fcol_dim = palloc(Max(pa->spec->nfcols, 1) * sizeof(int));
	pb->pp = sift_preagg_part_open(o->rel, o->part);
	pb->rel = o->rel;
	pb->part = o->part;
	for (int k = 0; pb->pp != NULL && k < pb->pp->hdr.ncubes; k++)
	{
		const int	score = bind_cube(pa, o, &pb->pp->cube[k], pb);

		if (score >= 0 && score < best_score)
		{
			best = k;
			best_score = score;
		}
	}
	if (best >= 0)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[best];
		uint64		len;

		pb->cube = best;
		(void) bind_cube(pa, o, cd, pb);

		pb->usable = true;
		pb->exc = sift_part_read_section(o->rel, o->part, SEC_VARIANT_EXC, &len);
		pb->nexc = pb->exc != NULL ? len / sizeof(*pb->exc) : 0;
		pb->usable = sift_agg_preagg_dim_dicts(o, cd, pb->dict, NULL);
		for (int j = 0; pb->usable && j < pa->spec->naggs; j++)
			if (pb->agg[j].src == ASRC_DIST)
				pb->usable = sift_agg_preagg_dist_dict(o, pb->agg[j].leaf, sift_agg_class(pa->spec->agg[j].arg.typid) == SAGG_C_TEXT, &pb->dist_dict[j]);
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
		if (!sift_agg_preagg_leaf_exact(pb, o, pa->key_leaf[i], &hdr))
			return false;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pa->agg_leaf[j] >= 0 && !sift_agg_preagg_leaf_exact(pb, o, pa->agg_leaf[j], &hdr))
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
		sift_agg_vis_range_all_visible(vis, vet->heap, o->desc, o->gd->tid_min, o->gd->tid_max);
}

/* ---- cells to states ---- */

/* A float sum of finite numbers that left the range of a float8 in the cell: the cell no longer holds it */
static bool
float_sum_lost(const SiftAggCall *a, const SiftPreaggMeasure *pm)
{
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64 && pm->count_nonnull > 0 &&
		!(pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF)) && !(isfinite(pm->u.f.sum_hi) && isfinite(pm->u.f.sum_lo));
}

static bool
float_sum_acc(const SiftPreaggMeasure *pm, AggAcc *out)
{
	if ((pm->flags & SIFT_PM_HAS_NAN) || ((pm->flags & SIFT_PM_HAS_PINF) && (pm->flags & SIFT_PM_HAS_NINF)))
		*out = group_acc_of_f64_sum(get_float8_nan(), 0, pm->count_nonnull);
	else if (pm->flags & SIFT_PM_HAS_PINF)
		*out = group_acc_of_f64_sum(get_float8_infinity(), 0, pm->count_nonnull);
	else if (pm->flags & SIFT_PM_HAS_NINF)
		*out = group_acc_of_f64_sum(-get_float8_infinity(), 0, pm->count_nonnull);
	else if (!isfinite(pm->u.f.sum_hi) || !isfinite(pm->u.f.sum_lo))
		return false;
	else
		*out = group_acc_of_f64_sum(pm->u.f.sum_hi, pm->u.f.sum_lo, pm->count_nonnull);
	return true;
}

bool
sift_agg_preagg_try_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out)
{
	const bool	is_float = sift_agg_class(a->arg.typid) == SAGG_C_F64;

	out->n = pm->count_nonnull;
	if (a->kind == SAGG_COUNT || pm->count_nonnull == 0)
		return true;
	if (a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
	{
		out->v0 = (uint64) ((a->kind == SAGG_BOOL_OR ? pm->u.i.max_i : pm->u.i.min_i) != 0);
		return true;
	}
	if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
	{
		if (is_float)
			return float_sum_acc(pm, out);
		else
			acc_set_i128(out, (SiftI128) {(uint64) pm->u.i.sum_lo, pm->u.i.sum_hi});
	}
	else if (!is_float)
		out->v0 = (uint64) (a->kind == SAGG_MIN ? pm->u.i.min_i : pm->u.i.max_i);
	else if (a->kind == SAGG_MAX)
		acc_set_f64(out, (pm->flags & SIFT_PM_HAS_NAN) ? get_float8_nan() : pm->u.f.max_f);
	else
		acc_set_f64(out, (pm->flags & SIFT_PM_HAS_NONNAN) ? pm->u.f.min_f : get_float8_nan());
	return true;
}

void
sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out)
{
	if (!sift_agg_preagg_try_meas_acc(a, pm, out))
		float_overflow_error();
}

/* The state of the sum of a line of a measure: false when the line may leave its type on a row of the cell */
static bool
line_acc(const AggBind *b, const SiftPreaggMeasure *pm, AggAcc *out)
{
	SiftI128	sum;

	out->n = pm->count_nonnull;
	if (pm->count_nonnull == 0)
		return true;
	if (!sift_agg_linear_fits(&b->lin, pm->u.i.min_i, pm->u.i.max_i) ||
		!sift_agg_linear_sum(&b->lin, (SiftI128) {(uint64) pm->u.i.sum_lo, pm->u.i.sum_hi}, (int64) pm->count_nonnull, &sum))
		return false;
	acc_set_i128(out, sum);
	return true;
}

/* The states of the aggregates of a cell; false when one of them is not the cell's (a line that may leave its type, a float sum that left its range: the rows of a FILTER may not reach it) */
static bool
cell_acc(const PartBind *pb, const SiftAggSpec *spec, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, AggAcc *out)
{
	for (int j = 0; j < spec->naggs; j++)
	{
		const AggBind *b = &pb->agg[j];

		out[j] = (AggAcc) {0};
		switch (b->src)
		{
			case ASRC_ROWS:
				out[j].n = grp->row_count;
				break;
			case ASRC_DIM:
				{
					const bool	nonnull = cd->dim_kind[b->idx] == SIFT_PDIM_NULLFLAG ? grp->keys[b->idx] != 0 : !((grp->dim_null_mask >> b->idx) & 1);
					const SiftAggKind ak = spec->agg[j].kind;

					out[j].n = nonnull ? grp->row_count : 0;
					if (ak == SAGG_BOOL_OR || ak == SAGG_BOOL_AND)
						out[j].v0 = (uint64) (nonnull && grp->keys[b->idx] != 0);
					break;
				}
			case ASRC_MEAS:
				if (b->linear && !line_acc(b, sift_pag_measure(cd, grp, b->idx), &out[j]))
					return false;
				if (!b->linear && float_sum_lost(&spec->agg[j], sift_pag_measure(cd, grp, b->idx)))
					return false;
				if (!b->linear)
					sift_agg_preagg_meas_acc(&spec->agg[j], sift_pag_measure(cd, grp, b->idx), &out[j]);
				break;
			case ASRC_DIST:
			case ASRC_DIM_DIST:
			case ASRC_NONE:
				break;
		}
	}
	return true;
}

/* ---- batches of keys ---- */

static void
kb_reset(SiftAggPreagg *pa, const PartBind *pb)
{
	KeyBatch   *kb = pa->kb;

	kb->n = 0;
	if (pa->fc != NULL)
		sift_agg_preagg_fcols_reset(pa->fc, pb);
	memset(kb->valid, 0, sizeof(kb->valid));
	memset(kb->any_null, 0, sizeof(kb->any_null));
	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const int	d = pb->key_dim[i];

		kb->vec[i] = (SiftVec) {.data = kb->data[i],.dense = true,.type = pa->key_text[i] ? SVEC_DICT32 : SVEC_I64,.dict = pa->key_text[i] ? &pb->dict[d].d : NULL};
		kb->vp[i] = &kb->vec[i];
	}
}

static void
kb_put(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGroupHdr *grp)
{
	KeyBatch   *kb = pa->kb;
	const int	r = kb->n++;

	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		const int	d = pb->key_dim[i];
		const bool	null = (grp->dim_null_mask >> d) & 1;

		if (pa->key_text[i])
			((uint32 *) kb->data[i])[r] = null ? pb->dict[d].d.n : sift_granule_dict_code(grp->keys[d], &pb->dict[d].d);
		else
			((int64 *) kb->data[i])[r] = null ? 0 : grp->keys[d];
		if (!null)
			kb->valid[i][r >> 6] |= UINT64CONST(1) << (r & 63);
		kb->any_null[i] |= null;
	}
	if (pa->fc != NULL)
		sift_agg_preagg_fcols_put(pa->fc, pb, grp, r);
}

static SiftVec *const *
kb_finish(SiftAggPreagg *pa)
{
	KeyBatch   *kb = pa->kb;

	for (int i = 0; i < pa->spec->nkeys; i++)
	{
		kb->vec[i].len = (uint16) kb->n;
		kb->vec[i].all_valid = !kb->any_null[i];
		kb->vec[i].valid = kb->any_null[i] ? kb->valid[i] : NULL;
		if (pa->bin_out[i] != NULL)
			sift_agg_preagg_bin_key(sift_agg_key_bin(pa->spec, i), &kb->vec[i], pa->bin_out[i]);
	}
	return kb->vp;
}

/* ---- the sets of distinct values ---- */

typedef struct DistSet
{
	uint32		n;
	const int64 *v;
} DistSet;

/* The distinct values of the set of each passing cell for aggregate j; false when a set is one the cube left out */
static bool
read_dist(SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran, const int *cells, int ncells, int j, DistSet *out)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const bool	text = sift_agg_class(pa->spec->agg[j].arg.typid) == SAGG_C_TEXT;

	for (int i = 0; i < ncells; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, cells[i]);
		const SiftPreaggDistRef *ref;
		uint8	   *bytes;

		if (pb->agg[j].src == ASRC_DIM_DIST)
		{
			out[i].n = (grp->dim_null_mask >> pb->agg[j].idx) & 1 ? 0 : 1;
			out[i].v = &grp->keys[pb->agg[j].idx];
			continue;
		}
		ref = sift_pag_dist(cd, grp, pb->agg[j].idx);
		if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_OVERFLOW ||
			((ref->mode & SIFT_PDIST_MODE_MASK) != SIFT_PDIST_EMPTY && ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_I64_LIST) == text))
			return false;
		bytes = sift_preagg_gran_dist_read(o->rel, gran, ref);
		out[i].n = sift_preagg_dist_values(ref, bytes, pa->scratch, SIFT_PAG_DIST_BM_BITS);
		if (out[i].n > SIFT_PAG_DIST_BM_BITS)
			return false;
		out[i].v = out[i].n > 0 ? memcpy(palloc(out[i].n * sizeof(int64)), pa->scratch, out[i].n * sizeof(int64)) : NULL;
	}
	return true;
}

static void
dist_flush(SiftAggPreagg *pa, const PartBind *pb, int j)
{
	SiftVec    *v = &pa->dvec;
	SiftVec *const *keys = kb_finish(pa);

	v->len = (uint16) pa->kb->n;
	v->all_valid = true;
	v->valid = NULL;
	v->dense = true;
	sift_agg_preagg_dist_to(pa->group, pa->fc, j, keys, v, (uint16) pa->kb->n);
	kb_reset(pa, pb);
}

static void
merge_dist(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, const int *cells, int ncells, int j, const DistSet *sets)
{
	const bool	text = sift_agg_class(pa->spec->agg[j].arg.typid) == SAGG_C_TEXT;
	const SiftKeyDict *kd = text ? (pb->agg[j].src == ASRC_DIM_DIST ? &pb->dict[pb->agg[j].idx] : &pb->dist_dict[j]) : NULL;

	pa->dvec = (SiftVec) {.data = pa->ddata,.dense = true,.type = text ? SVEC_STRVIEW : SVEC_I64};
	kb_reset(pa, pb);
	for (int i = 0; i < ncells; i++)
	{
		CHECK_FOR_INTERRUPTS();
		for (uint32 k = 0; k < sets[i].n; k++)
		{
			const int	r = pa->kb->n;

			sift_agg_preagg_dict_str_vec(&pa->dvec, kd, sets[i].v[k], (uint32) r);
			kb_put(pa, pb, sift_pag_group(cd, gran->cells, cells[i]));
			if (pa->kb->n == SIFT_VEC_LEN)
				dist_flush(pa, pb, j);
		}
	}
	if (pa->kb->n > 0)
		dist_flush(pa, pb, j);
}

/* ---- a granule ---- */

static void
cells_flush(SiftAggPreagg *pa, const PartBind *pb, const AggAcc *acc)
{
	sift_agg_preagg_cells_to(pa->group, pa->fc, kb_finish(pa), acc, (uint16) pa->kb->n);
	kb_reset(pa, pb);
}

void
sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	naggs = pa->spec->naggs;

	kb_reset(pa, pb);
	for (int i = 0; i < ncells; i++)
	{
		if (cells[i] >= 0)
			kb_put(pa, pb, sift_pag_group(cd, gran->cells, cells[i]));
		else
			pa->kb->n++;
		if (pa->kb->n == SIFT_VEC_LEN || i == ncells - 1)
			cells_flush(pa, pb, &acc[(i + 1 - pa->kb->n) * naggs]);
	}
}

/* The cells that pass the tests of the granule folded into the groups; false, with nothing folded, when a set of distinct values it needs is one the cube left out or a cell has no state of an aggregate */
static bool
fold_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];
	const int	naggs = pa->spec->naggs;
	int		   *cells = palloc(Max(gran->ncells, 1) * sizeof(int));
	int			ncells = 0;
	AggAcc	   *acc = palloc(Max(gran->ncells, 1) * naggs * sizeof(AggAcc));
	DistSet   **sets = palloc0(naggs * sizeof(DistSet *));

	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		CHECK_FOR_INTERRUPTS();
		if (grp->row_count == 0 || !sift_agg_preagg_cell_passes(pb, cd, o, grp))
			continue;
		if (!cell_acc(pb, pa->spec, cd, grp, &acc[ncells * naggs]))
			return false;
		cells[ncells++] = (int) c;
	}
	for (int j = 0; j < naggs; j++)
		if (pb->agg[j].src == ASRC_DIST || pb->agg[j].src == ASRC_DIM_DIST)
		{
			sets[j] = palloc(Max(ncells, 1) * sizeof(DistSet));
			if (!read_dist(pa, pb, o, gran, cells, ncells, j, sets[j]))
				return false;
		}
	sift_agg_preagg_merge_cells(pa, pb, gran, cells, ncells, acc);
	for (int j = 0; j < naggs; j++)
		if (sets[j] != NULL)
			merge_dist(pa, pb, cd, gran, cells, ncells, j, sets[j]);
	return true;
}

static SiftGranuleView
correction_view(const SiftF2GranOffer *o, const bool *want)
{
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, o->gd->data_len);	/* check-memory: allow bounded to one granule record */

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
	v = correction_view(o, want);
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
		if (leaf_patched(o, pa->key_leaf[i]))
			return false;
	for (int k = 0; k < o->npreds; k++)
		if (leaf_patched(o, o->preds[k].col))
			return false;
	if (!sift_agg_preagg_quals_patched(pb, o))
		return false;
	for (int j = 0; j < pa->spec->naggs; j++)
		if (leaf_patched(o, pa->agg_leaf[j]) && (pa->spec->agg[j].arg.jleaf > 0 || !repatchable(pb, j)))
			return false;
	for (int c = 0; c < pa->spec->nfcols; c++)
		if (pb->fcol_dim[c] >= 0 && leaf_patched(o, pa->first[pa->spec->fcol[c].attno]))
			return false;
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
		v = correction_view(o, want);
		if (!sift_preagg_v2_repatch(cd, gran, &v, m, rows, values, isnull, n))
			return false;
	}
	return true;
}

static bool
has_text_dist(const SiftAggPreagg *pa, const PartBind *pb)
{
	for (int j = 0; j < pa->spec->naggs; j++)
		if (pb->agg[j].src == ASRC_DIST && sift_agg_class(pa->spec->agg[j].arg.typid) == SAGG_C_TEXT)
			return true;
	return false;
}

static bool
granule_vis_ok(const SiftAggPreagg *pa, const SiftF2GranOffer *o)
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
	if (sift_agg_preagg_count(pa->spec, pa->group, o))
	{
		pa->stats->grans_preagg++;
		return true;
	}
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG))
	{
		note_miss(pa, o->rel, o->desc->level == 0 ? "l0_part" : "no_preagg", true);
		return false;
	}
	if ((!pb->bound || pb->gen != o->desc->part_gen) && !bind_part(pa, o))
	{
		note_miss(pa, o->rel, "no_matching_cube", true);
		return false;
	}
	if (!pb->usable)
	{
		note_miss(pa, o->rel, "no_matching_cube", true);
		return false;
	}
	if (!sift_agg_preagg_preds_answerable(pb, o))
	{
		note_miss(pa, o->rel, "pred_not_in_cube", true);
		return false;
	}
	if (!patch_answerable(pa, pb, o))
	{
		note_miss(pa, o->rel, "col_delta_patch", false);
		return false;
	}
	if (!granule_vis_ok(pa, o))
	{
		note_miss(pa, o->rel, "unsettled_visibility", true);
		return false;
	}
	if ((nexcl = sift_preagg_excl_rows(o, excl)) < 0)
	{
		note_miss(pa, o->rel, "too_many_dead_rows", true);
		return false;
	}
	if (nexcl > 0 && ((pb->has_dist && has_text_dist(pa, pb)) || (pb->reads.float_sum != 0 && sift_agg_exact_float)))
	{
		note_miss(pa, o->rel, "dead_rows_unsubtractable", true);
		return false;
	}
	MemoryContextReset(pa->gcx);
	old = MemoryContextSwitchTo(pa->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells == 0)
		note_miss(pa, o->rel, "granule_skipped", false);
	else if (!paths_exact(pa, pb, o))
		note_miss(pa, o->rel, "variant_overflow", false);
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
			done = fold_cells(pa, pb, o, &gran);
		if (!done)
			note_miss(pa, o->rel, "subtract_fallback", false);
	}
	else
		note_miss(pa, o->rel, "subtract_fallback", false);
	MemoryContextSwitchTo(old);
	if (done)
	{
		pa->stats->grans_preagg++;
		pa->stats->grans_preagg_delta += nexcl > 0;
	}
	return done;
}
