/*
 * col/f2/agg/preagg_filter.c - the columns of the FILTER (WHERE ..) clauses and the binned keys of a statement over the cells of a cube. A column a clause reads that is a dimension of the cube
 * is the key of each cell, which every row of the cell has: the cells go to the groups with those vectors, and the groups evaluate the clauses on them as on the rows of a batch
 * (sift_agg_group_update_cells). A key that is date_trunc or date_bin of a dimension is binned from the key of each cell as the scan bins it from the value of each row.
 */
/* check-memory: allow-allocs the vectors of one batch of cells for the columns of the clauses of one statement */
#include "postgres.h"

#include "catalog/pg_type_d.h"

#include "agg/vexpr/str.h"
#include "agg/win/datebin_pg.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/preagg/path.h"

struct SiftPreaggFcols
{
	const SiftAggSpec *spec;
	SiftVec    *vec;			/* [nfcols] */
	uint64	   *valid;			/* [nfcols][SIFT_VEC_WORDS] */
	SiftVec   **argvec;			/* [sift_agg_spec_nvec]: the columns of the clauses at sift_agg_spec_fvec, no aggregate's */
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
	for (int c = 0; c < spec->nfcols; c++)
	{
		f->vec[c].data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		f->argvec[sift_agg_spec_fvec(spec) + c] = &f->vec[c];
	}
	return f;
}

bool
sift_agg_preagg_fcols_bind(const SiftAggSpec *spec, const int *first, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int *fcol_dim_of)
{
	for (int c = 0; c < spec->nfcols; c++)
	{
		const SiftAggCol *fc = &spec->fcol[c];
		int			fleaf,
					leaf;
		const SiftColDef *d;
		SiftPreaggDimKind kind;

		fcol_dim_of[c] = -1;
		if (fc->src == SAGG_SRC_DIM)
		{
			fcol_dim_of[c] = -2;
			continue;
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
		for (int k = 0; k < cd->ndims && fcol_dim_of[c] < 0; k++)
			if (cd->dim_leaf[k] == leaf &&
				(cd->dim_kind[k] == kind || (d->type == SIFT_COLT_DATE && cd->dim_kind[k] == SIFT_PDIM_DATE_DAY)))
				fcol_dim_of[c] = k;
		if (fcol_dim_of[c] < 0)
			return false;
	}
	return true;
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
sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, SiftVec *const *keys, const AggAcc *acc, uint16 n)
{
	SiftBatchSel bs;

	all_rows(&bs, n);
	for (int c = 0; f != NULL && c < f->spec->nfcols; c++)
		f->vec[c].len = n;
	sift_agg_group_update_cells(g, &bs, keys, f != NULL ? f->argvec : NULL, acc);
}

void
sift_agg_preagg_dist_to(SiftAggGroup *g, SiftPreaggFcols *f, int agg, SiftVec *const *keys, SiftVec *v, uint16 n)
{
	SiftBatchSel bs;

	if (f == NULL)
	{
		sift_agg_group_merge_dist(g, agg, keys, v, n);
		return;
	}
	all_rows(&bs, n);
	for (int c = 0; c < f->spec->nfcols; c++)
		f->vec[c].len = n;
	f->argvec[agg] = v;
	sift_agg_group_update_dist_cells(g, agg, &bs, keys, f->argvec, true);
	f->argvec[agg] = NULL;
}

void
sift_agg_preagg_bin_key(const SiftAggBin *bin, bool truncated, SiftVec *v, int64 *out)
{
	SiftDateBin b = sift_agg_datebin(bin);
	SiftBatchSel bs;
	uint32		err_row;

	b.date_source &= !truncated;
	all_rows(&bs, v->len);
	sift_datebin_raise(sift_datebin_batch(&b, &bs, v, out, &err_row));
	v->data = out;
}
