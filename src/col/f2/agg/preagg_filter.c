/*
 * col/f2/agg/preagg_filter.c - the columns of the FILTER (WHERE ..) clauses and the binned keys of a statement over the cells of a cube. A column a clause reads that is a dimension of the cube
 * is the key of each cell, which every row of the cell has: the cells go to the groups with those vectors, and the groups evaluate the clauses on them as on the rows of a batch
 * (sift_agg_group_update_cells). A key that is date_trunc or date_bin of a dimension is binned from the key of each cell as the scan bins it from the value of each row.
 */
/* check-memory: allow-allocs the vectors of one batch of cells for the columns of the clauses of one statement */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/filter/pg.h"
#include "agg/vexpr/str.h"
#include "agg/win/datebin_pg.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/f2.h"
#include "col/f2/preagg/path.h"
#include "col/f2/slab_view.h"
#include "table/f2/col_delta/col_delta.h"

struct SiftPreaggFcols
{
	const SiftAggSpec *spec;
	SiftVec    *vec;			/* [nfcols] */
	uint64	   *valid;			/* [nfcols][SIFT_VEC_WORDS] */
	SiftVec   **argvec;			/* [sift_agg_spec_nvec]: the columns of the clauses at sift_agg_spec_fvec, no aggregate's */
	SiftClause *clause;			/* [nfilters]: compiled FILTER clauses for provenance and zone proofs */
	bool	   *clause_ok;		/* [nfilters]: true when clause[f] bound cleanly */
};

static void
all_rows(SiftBatchSel *bs, uint16 n)
{
	*bs = (SiftBatchSel) {.n_raw = n,.n_active = n,.all_active = true};
	for (uint16 r = 0; r < n; r++)
		bs->mask[r >> 6] |= UINT64CONST(1) << (r & 63);
}

/* A column a clause reads that a cube or covered star dimension may hold */
static bool
fcol_dim(const SiftAggSpec *spec, const SiftAggCol *c)
{
	const SiftAggClass cls = sift_agg_class(c->typid);
	const bool	scalar_ok = (cls == SAGG_C_I32 || (cls == SAGG_C_I64 && c->typid != NUMERICOID) ||
							 cls == SAGG_C_F64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT);

	if (c->derive != 0)
		return false;
	if (c->src == SAGG_SRC_DIM)
		return sift_agg_preagg_star_ok(spec) && c->dim >= 0 && c->dim < spec->ext->ndims && scalar_ok;
	if (c->src != SAGG_SRC_ATTR)
		return false;
	if (c->jleaf > 0)
		return c->jmember == 0 && !c->jtype && (scalar_ok || c->typid == UUIDOID || c->typid == BYTEAOID);
	return c->attno > 0 && (scalar_ok || c->typid == UUIDOID || c->typid == BYTEAOID);
}

bool
sift_agg_preagg_fcols_cubeable(const SiftAggSpec *spec)
{
	for (int c = 0; c < spec->nfcols; c++)
		if (!fcol_dim(spec, &spec->fcol[c]))
			return false;
	return true;
}

SiftPreaggFcols *
sift_agg_preagg_fcols_begin(const SiftAggSpec *spec)
{
	SiftPreaggFcols *f;

	if (spec->nfilters == 0)
		return NULL;
	f = palloc0(sizeof(SiftPreaggFcols));
	f->spec = spec;
	f->vec = palloc0(spec->nfcols * sizeof(SiftVec));
	f->valid = palloc0(spec->nfcols * SIFT_VEC_WORDS * sizeof(uint64));
	f->argvec = palloc0(sift_agg_spec_nvec(spec) * sizeof(SiftVec *));
	f->clause = palloc0(spec->nfilters * sizeof(SiftClause));
	f->clause_ok = palloc0(spec->nfilters * sizeof(bool));
	for (int c = 0; c < spec->nfcols; c++)
	{
		f->vec[c].data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		f->argvec[sift_agg_spec_fvec(spec) + c] = &f->vec[c];
	}
	for (int k = 0; k < spec->nfilters; k++)
		f->clause_ok[k] = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, k), spec, &f->clause[k]);
	return f;
}

static bool
bind_one_fcol(const SiftAggCol *fc, const int *first, const SiftF2GranOffer *o,
			  const SiftPreaggCubeDesc *cd, int *dim_out)
{
	int			fleaf,
				leaf;
	const SiftColDef *d;
	SiftPreaggDimKind kind;

	*dim_out = -1;
	if (fc->src == SAGG_SRC_DIM)
	{
		*dim_out = -2;
		return true;
	}
	fleaf = fc->jleaf > 0 ? fc->jleaf - 1 : first[fc->attno];
	if (fleaf < 0 || fleaf >= o->schema->ncols)
		return false;
	d = &o->schema->cols[fleaf];
	kind = sift_preagg_dimension_kind(d);
	if ((cd->flags & SIFT_PCUBE_ELEMENTS) || !sift_agg_preagg_row_dim(d) || kind == 0 ||
		(kind == SIFT_PDIM_INT64 && d->type == SIFT_COLT_NUMERIC))
		return false;
	leaf = sift_f2_offer_leaf(o, fleaf);
	for (int k = 0; k < cd->ndims && *dim_out < 0; k++)
		if (cd->dim_leaf[k] == leaf &&
			(cd->dim_kind[k] == kind || (d->type == SIFT_COLT_DATE && cd->dim_kind[k] == SIFT_PDIM_DATE_DAY)))
			*dim_out = k;
	return *dim_out >= 0;
}

bool
sift_agg_preagg_fcols_bind_clause(const SiftPreaggFcols *f, const int *first, const SiftF2GranOffer *o,
								  const SiftPreaggCubeDesc *cd, int fclause, int *fcol_dim_of)
{
	const SiftClause *cl;
	int			bound[SIFT_CLAUSE_MAX_PREDS];

	if (f == NULL || fclause < 1 || fclause > f->spec->nfilters || !f->clause_ok[fclause - 1])
		return false;
	cl = &f->clause[fclause - 1];
	for (int p = 0; p < cl->npred; p++)
	{
		const int	c = cl->pred[p].vec;

		if (c < 0 || c >= f->spec->nfcols)
			return false;
		if (fcol_dim_of[c] != -1)
		{
			bound[p] = fcol_dim_of[c];
			continue;
		}
		if (!bind_one_fcol(&f->spec->fcol[c], first, o, cd, &bound[p]))
			return false;
	}
	for (int p = 0; p < cl->npred; p++)
		fcol_dim_of[cl->pred[p].vec] = bound[p];
	return true;
}

bool
sift_agg_preagg_bind_cond_agg(const SiftAggPreagg *pa, const SiftF2GranOffer *o,
							  const PartBind *pb, int j, AggBind *out)
{
	const SiftAggCall *a = &pa->spec->agg[j];
	const int	today = pa->agg_leaf[j];
	const int	leaf = today < 0 ? today : sift_f2_offer_leaf(o, today);
	const bool	is_count_star = a->kind == SAGG_COUNT_STAR;
	SiftPreaggCondPred pred;
	int			stream_idx;

	if (a->fclause <= 0 || pb->cond_streams == NULL || pb->ncond_streams == 0)
		return false;
	if (!is_count_star &&
		(a->kind != SAGG_COUNT && a->kind != SAGG_SUM && a->kind != SAGG_AVG &&
		 a->kind != SAGG_MIN && a->kind != SAGG_MAX))
		return false;
	if (!is_count_star && (leaf < 0 || a->arg.jleaf > 0 || a->arg.derive != 0))
		return false;
	if (!sift_preagg_cond_parse_expr((const List *) list_nth(pa->spec->filter, a->fclause - 1),
									 o->schema, pa->first, o->phys, &pred))
		return false;
	stream_idx = sift_preagg_cond_find_stream(pb->cond_streams, pb->ncond_streams,
											  &pred, leaf, is_count_star);
	if (stream_idx < 0)
		return false;
	*out = (AggBind) {.src = ASRC_COND_STREAM, .idx = stream_idx, .leaf = leaf};
	return true;
}

bool
sift_agg_preagg_bind_agg_filter(const SiftAggPreagg *pa, const SiftF2GranOffer *o,
								const SiftPreaggCubeDesc *cd, PartBind *pb, int j,
								bool bound, bool allow_residual)
{
	const SiftAggCall *a = &pa->spec->agg[j];

	if (bound && pb->agg[j].src == ASRC_COND_STREAM)
	{
		pb->has_cond_stream = true;
		pb->agg_cell_mode[j] = SIFT_CELL_AGG_DIRECT;
		return true;
	}
	if (a->fclause == 0)
	{
		pb->agg_cell_mode[j] = SIFT_CELL_AGG_DIRECT;
		return bound;
	}
	if (bound && pa->fc != NULL &&
		sift_agg_preagg_fcols_bind_clause(pa->fc, pa->first, o, cd, a->fclause, pb->fcol_dim))
	{
		pb->eval_fclause_mask |= UINT64_C(1) << (a->fclause - 1);
		pb->agg_cell_mode[j] = SIFT_CELL_AGG_FILTER;
		return true;
	}
	if (allow_residual && pa->fc != NULL &&
		sift_agg_preagg_clause_zone_provable(pa->fc, pa->first, o->schema, a->fclause))
	{
		pb->agg[j] = (AggBind) {.src = ASRC_RESIDUAL, .idx = a->fclause - 1, .leaf = -1};
		pb->residual_fclause_mask |= UINT64_C(1) << (a->fclause - 1);
		pb->agg_cell_mode[j] = SIFT_CELL_AGG_SKIP;
		return true;
	}
	return false;
}

bool
sift_agg_filter_pred_zone_leaf(const SiftAggSpec *spec, const int *first,
							   const SiftColDef *defs, int ndefs,
							   const SiftPred *pred, int *leaf_out)
{
	const SiftAggCol *fc;
	const SiftColDef *d;
	int			leaf;

	if (pred->vec < 0 || pred->vec >= spec->nfcols)
		return false;
	fc = &spec->fcol[pred->vec];
	if (fc->src != SAGG_SRC_ATTR || fc->jleaf != 0 || fc->derive != 0 || fc->attno <= 0)
		return false;
	leaf = first[fc->attno];
	if (leaf < 0 || (ndefs >= 0 && leaf >= ndefs))
		return false;
	d = &defs[leaf];
	if (d->parent >= 0 || d->lane != 0 || sift_col_def_is_wide(d) ||
		(d->flags & SIFT_COLD_LOSSY) || sift_col_def_has_path(d))
		return false;
	switch (pred->op)
	{
		case SPO_IS_NULL:
		case SPO_NOT_NULL:
			*leaf_out = leaf;
			return true;
		case SPO_EQ:
		case SPO_NE:
		case SPO_LT:
		case SPO_LE:
		case SPO_GT:
		case SPO_GE:
		case SPO_IN:
			if (pred->kind == SPK_INT && d->store == SIFT_COLS_INT)
			{
				*leaf_out = leaf;
				return true;
			}
			if (pred->kind == SPK_F64 && (d->store == SIFT_COLS_F4 || d->store == SIFT_COLS_F8) &&
				(pred->op == SPO_IN || !isnan(pred->f)))
			{
				*leaf_out = leaf;
				return true;
			}
			return false;
		default:
			return false;
	}
}

bool
sift_agg_filter_pred_zone_match(const SiftColDef *def, int leaf, const SiftPred *pred,
								const SiftZone *z, uint32 nrows, bool want_all)
{
	SiftColPred cp = {0};
	SiftColValue val = {0};
	SiftColValue in_buf[64];
	SiftColValue *in_vals = NULL;
	ZoneVerdict want = want_all ? Z_ALL : Z_NONE;
	ZoneVerdict v;

	cp.col = leaf;
	switch (pred->op)
	{
		case SPO_EQ:
			cp.op = SIFT_COLOP_EQ;
			break;
		case SPO_NE:
			cp.op = SIFT_COLOP_NE;
			break;
		case SPO_LT:
			cp.op = SIFT_COLOP_LT;
			break;
		case SPO_LE:
			cp.op = SIFT_COLOP_LE;
			break;
		case SPO_GT:
			cp.op = SIFT_COLOP_GT;
			break;
		case SPO_GE:
			cp.op = SIFT_COLOP_GE;
			break;
		case SPO_IS_NULL:
			cp.op = SIFT_COLOP_ISNULL;
			break;
		case SPO_NOT_NULL:
			cp.op = SIFT_COLOP_NOTNULL;
			break;
		case SPO_IN:
			cp.op = SIFT_COLOP_IN;
			if (pred->empty_array || pred->set.empty || pred->set.n == 0)
				return !want_all;
			if (pred->set.has_nan)
				return false;
			in_vals = pred->set.n <= lengthof(in_buf) ? in_buf : palloc_array(SiftColValue, pred->set.n);
			for (uint32 i = 0; i < pred->set.n; i++)
			{
				in_vals[i] = (SiftColValue) {0};
				if (pred->kind == SPK_INT)
					in_vals[i].v.i = pred->set.values[i].i;
				else
					in_vals[i].v.f = pred->set.values[i].f;
			}
			cp.nvals = (int) pred->set.n;
			cp.vals = in_vals;
			v = sift_f2_zone_verdict(def, &cp, z, nrows, false, NULL);
			if (in_vals != in_buf)
				pfree(in_vals);
			return v == want;
		default:
			return false;
	}
	if (pred->op != SPO_IS_NULL && pred->op != SPO_NOT_NULL)
	{
		if (pred->kind == SPK_INT)
			val.v.i = pred->i;
		else
			val.v.f = pred->f;
		cp.nvals = 1;
		cp.vals = &val;
	}
	return sift_f2_zone_verdict(def, &cp, z, nrows, false, NULL) == want;
}

bool
sift_agg_preagg_clause_zone_provable(const SiftPreaggFcols *f, const int *first,
									 const SiftColSchema *schema, int fclause)
{
	const SiftClause *cl;
	int			fleaf;

	if (f == NULL || fclause < 1 || fclause > f->spec->nfilters || !f->clause_ok[fclause - 1])
		return false;
	cl = &f->clause[fclause - 1];
	for (int p = 0; p < cl->npred; p++)
		if (cl->pred[p].group == 0 &&
			sift_agg_filter_pred_zone_leaf(f->spec, first, schema->cols, schema->ncols, &cl->pred[p], &fleaf))
			return true;
	for (int p = 0; p < cl->npred; p++)
	{
		const int	grp = cl->pred[p].group;
		bool		all_ok = true;

		if (grp == 0)
			continue;
		for (int q = 0; q < cl->npred; q++)
			if (cl->pred[q].group == grp &&
				!sift_agg_filter_pred_zone_leaf(f->spec, first, schema->cols, schema->ncols, &cl->pred[q], &fleaf))
			{
				all_ok = false;
				break;
			}
		if (all_ok)
			return true;
	}
	return false;
}

static bool
pred_zone_empty(const SiftAggSpec *spec, const int *first, const SiftColSchema *schema,
				Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, const int16 *phys,
				const SiftColDeltaGranMap *patch, const int16 *patch_attno,
				uint32 g, uint32 nrows, const SiftPred *pred)
{
	int			fleaf;
	int			phys_leaf;
	SiftZone	z;

	if (!sift_agg_filter_pred_zone_leaf(spec, first, schema->cols, schema->ncols, pred, &fleaf))
		return false;
	if (patch != NULL &&
		(patch_attno == NULL || (patch->attnum_bloom & sift_cd_att_bit(patch_attno[fleaf])) != 0))
		return false;
	phys_leaf = phys != NULL ? phys[fleaf] : fleaf;
	if (phys_leaf < 0 || (uint32) phys_leaf >= part->hdr.ncols)
		return false;
	sift_part_read_section_bytes(rel, part, zs,
								 ((uint64) phys_leaf * part->hdr.ngranules + g) * sizeof(SiftZone),
								 sizeof(SiftZone), &z);
	return sift_agg_filter_pred_zone_match(&schema->cols[fleaf], fleaf, pred, &z, nrows, false);
}

static bool
clause_zone_empty(const SiftPreaggFcols *f, const int *first, const SiftColSchema *schema,
				  Relation rel, const SiftPart *part, const SiftSecDirEntry *zs, const int16 *phys,
				  const SiftColDeltaGranMap *patch, const int16 *patch_attno,
				  uint32 g, uint32 nrows, int fidx)
{
	const SiftClause *cl = &f->clause[fidx];
	uint32		checked_groups = 0;

	if (!f->clause_ok[fidx])
		return false;
	for (int p = 0; p < cl->npred; p++)
		if (cl->pred[p].group == 0 &&
			pred_zone_empty(f->spec, first, schema, rel, part, zs, phys, patch, patch_attno, g, nrows, &cl->pred[p]))
			return true;
	for (int p = 0; p < cl->npred; p++)
	{
		const int	grp = cl->pred[p].group;
		bool		all_empty = true;

		if (grp <= 0 || grp >= 32 || ((checked_groups >> grp) & 1))
			continue;
		checked_groups |= 1u << grp;
		for (int q = 0; q < cl->npred; q++)
			if (cl->pred[q].group == grp &&
				!pred_zone_empty(f->spec, first, schema, rel, part, zs, phys, patch, patch_attno, g, nrows, &cl->pred[q]))
			{
				all_empty = false;
				break;
			}
		if (all_empty)
			return true;
	}
	return false;
}

bool
sift_agg_preagg_residual_empty(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o)
{
	const SiftSecDirEntry *zs;
	uint64		mask = pb->residual_fclause_mask;

	if (mask == 0)
		return true;
	if (pa->fc == NULL || o->part == NULL || o->gd == NULL)
		return false;
	zs = sift_part_section(o->part, SEC_ZONES);
	if (zs == NULL || zs->len != (uint64) o->part->hdr.ncols * o->part->hdr.ngranules * sizeof(SiftZone))
		return false;
	while (mask != 0)
	{
		const int	fidx = pg_rightmost_one_pos64(mask);

		mask &= mask - 1;
		if (!clause_zone_empty(pa->fc, pa->first, o->schema, o->rel, o->part, zs, o->phys,
							   o->patch, o->patch_attno, o->g, o->gd->nrows, fidx))
			return false;
	}
	return true;
}

double
sift_agg_preagg_residual_frac(const SiftAggPreagg *pa, Relation heap, Relation base,
							  const SiftF2Store *store, uint64 residual_fclause_mask)
{
	MemoryContext scratch;
	MemoryContext old;
	const SiftPlanSnapshot *plan;
	uint64		sampled = 0,
				residual = 0;

	if (residual_fclause_mask == 0)
		return 0.0;
	if (pa->fc == NULL || base == NULL || store == NULL)
		return 1.0;
	scratch = AllocSetContextCreate(CurrentMemoryContext, "sift preagg residual sample", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(scratch);
	plan = sift_plan_cache_get(base, scratch);
	if (heap == base && plan != NULL)
		plan = sift_f2_slab_view(base, sift_f2_store_open(base), plan, scratch);
	for (int p = 0; plan != NULL && p < plan->npartitions && sampled < 64; p++)
	{
		for (int j = 0; j < plan->partlists[p].nparts && sampled < 64; j++)
		{
			const SiftPartDesc *desc = &plan->partlists[p].parts[j];
			const SiftPart *part;
			const SiftSecDirEntry *zs;
			const SiftGranuleDesc *gdir;
			uint32		ng,
						step;

			if (desc->ngranules == 0 || desc->header_blk == InvalidBlockNumber)
				continue;
			part = sift_part_open_desc(base, desc, SIFT_PART_ID_ANY);
			if (part == NULL)
				continue;
			zs = sift_part_section(part, SEC_ZONES);
			gdir = sift_part_granule_dir(base, part);
			ng = part->hdr.ngranules;
			if (zs == NULL || gdir == NULL || ng == 0 ||
				zs->len != (uint64) part->hdr.ncols * ng * sizeof(SiftZone))
				continue;
			step = ng > 32 ? (ng + 31) / 32 : 1;
			for (uint32 g = 0; g < ng && sampled < 64; g += step)
			{
				uint64		mask = residual_fclause_mask;
				bool		all_empty = true;

				while (mask != 0)
				{
					const int	fidx = pg_rightmost_one_pos64(mask);

					mask &= mask - 1;
					if (!clause_zone_empty(pa->fc, pa->first, store->schema, base, part, zs, NULL,
										   NULL, NULL, g, gdir[g].nrows, fidx))
					{
						all_empty = false;
						break;
					}
				}
				sampled++;
				residual += !all_empty;
			}
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return sampled > 0 ? (double) residual / (double) sampled : 1.0;
}

void
sift_agg_preagg_fcols_reset(SiftPreaggFcols *f, const PartBind *pb)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];

	memset(f->valid, 0, f->spec->nfcols * SIFT_VEC_WORDS * sizeof(uint64));
	for (int c = 0; c < f->spec->nfcols; c++)
	{
		const int	d = pb->fcol_dim[c];
		const Oid	typid = f->spec->fcol[c].typid;
		SiftVecType vtype;

		if (d == -1)
			continue;
		if (d == -2)
			vtype = sift_agg_class(typid) == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
		else if (cd->dim_kind[d] == SIFT_PDIM_DICT32)
			vtype = SVEC_STRVIEW;
		else if (cd->dim_kind[d] == SIFT_PDIM_IMAGE32)
			vtype = typid == UUIDOID ? SVEC_UUID : SVEC_STRVIEW;
		else
			vtype = SVEC_I64;
		f->vec[c] = (SiftVec) {.data = f->vec[c].data,.dense = true,.type = vtype,
			.valid = &f->valid[c * SIFT_VEC_WORDS]};
	}
}

void
sift_agg_preagg_fcols_put(SiftPreaggFcols *f, const PartBind *pb, const SiftPreaggGroupHdr *grp, int r)
{
	const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];

	for (int c = 0; c < f->spec->nfcols; c++)
	{
		const int	d = pb->fcol_dim[c];

		if (d < 0 || ((grp->dim_null_mask >> d) & 1))
			continue;
		f->vec[c].valid[r >> 6] |= UINT64CONST(1) << (r & 63);
		if (f->vec[c].type == SVEC_UUID)
		{
			const SiftGranuleDict *dict = &pb->dict[d].d;
			const uint32 code = sift_granule_dict_code(grp->keys[d], dict);

			memcpy(&((sift_w128 *) f->vec[c].data)[r], dict->bytes + dict->off[code], sizeof(sift_w128));
		}
		else if (cd->dim_kind[d] == SIFT_PDIM_DATE_DAY)
		{
			const int64 key = grp->keys[d];

			((int64 *) f->vec[c].data)[r] = !sift_ts_finite(key) ? (key < 0 ? PG_INT32_MIN : PG_INT32_MAX) :
				sift_pag_floor_div(key, SIFT_DATEBIN_DAY);
		}
		else
			sift_agg_preagg_dict_str_vec(&f->vec[c], &pb->dict[d], grp->keys[d], (uint32) r);
	}
}

void
sift_agg_preagg_fcols_gather_star(SiftPreaggFcols *f, const PartBind *pb, const SiftStarDim *const *dims,
								  const uint32 (*dim_rows)[SIFT_VEC_LEN], uint16 n)
{
	if (f == NULL)
		return;
	for (int c = 0; c < f->spec->nfcols; c++)
	{
		const SiftAggCol *fc = &f->spec->fcol[c];

		if (pb->fcol_dim[c] != -2)
			continue;
		memset(f->vec[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		if (f->vec[c].type == SVEC_STRVIEW)
			sift_star_gather_str(dims[fc->dim], fc->slot, dim_rows[fc->dim], n,
								 (SiftStrView *) f->vec[c].data, f->vec[c].valid);
		else
			sift_star_gather_bits(dims[fc->dim], fc->slot, dim_rows[fc->dim], n,
								  (uint64 *) f->vec[c].data, f->vec[c].valid);
	}
}

void
sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, SiftVec *const *keys, const AggAcc *acc, uint16 n)
{
	SiftBatchSel bs;
	const uint64 eval_mask = (f != NULL && pb != NULL) ? pb->eval_fclause_mask : 0;
	const uint8 *agg_mode = pb != NULL ? pb->agg_cell_mode : NULL;

	all_rows(&bs, n);
	for (int c = 0; eval_mask != 0 && c < f->spec->nfcols; c++)
		f->vec[c].len = n;
	sift_agg_group_update_cells_prov(g, &bs, keys, eval_mask != 0 ? f->argvec : NULL, acc, eval_mask, agg_mode);
}

void
sift_agg_preagg_dist_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, int agg, SiftVec *const *keys, SiftVec *v, uint16 n)
{
	SiftBatchSel bs;
	const uint64 eval_mask = (f != NULL && pb != NULL) ? pb->eval_fclause_mask : 0;

	if (eval_mask == 0)
	{
		sift_agg_group_merge_dist(g, agg, keys, v, n);
		return;
	}
	all_rows(&bs, n);
	for (int c = 0; c < f->spec->nfcols; c++)
		f->vec[c].len = n;
	f->argvec[agg] = v;
	sift_agg_group_update_dist_cells_prov(g, agg, &bs, keys, f->argvec, eval_mask);
	f->argvec[agg] = NULL;
}

void
sift_agg_preagg_bin_key(const SiftAggBin *bin, bool truncated, bool out_date, SiftVec *v, int64 *out)
{
	SiftDateBin b = sift_agg_datebin(bin);
	SiftBatchSel bs;
	uint32		err_row;

	b.date_source &= !truncated;
	all_rows(&bs, v->len);
	sift_datebin_raise(sift_datebin_batch(&b, &bs, v, out, &err_row));
	if (out_date)
		for (uint32 r = 0; r < v->len; r++)
			if (sift_vec_valid_at(v, r) && sift_ts_finite(out[r]))
			{
				const int64 q = out[r] / USECS_PER_DAY;

				out[r] = (int32) (out[r] % USECS_PER_DAY < 0 ? q - 1 : q);
			}
	v->data = out;
}
