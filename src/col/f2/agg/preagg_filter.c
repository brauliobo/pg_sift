/*
 * col/f2/agg/preagg_filter.c - the columns of the FILTER (WHERE ..) clauses and the binned keys of a statement over the cells of a cube. A column a clause reads that is a dimension of the cube
 * is the key of each cell, which every row of the cell has: the cells go to the groups with those vectors, and the groups evaluate the clauses on them as on the rows of a batch
 * (sift_agg_group_update_cells). A key that is date_trunc or date_bin of a dimension is binned from the key of each cell as the scan bins it from the value of each row.
 */
/* check-memory: allow-allocs the vectors of one batch of cells for the columns of the clauses of one statement */
#include "postgres.h"

#include "agg/vexpr/str.h"
#include "agg/win/datebin_pg.h"
#include "col/f2/agg/preagg_internal.h"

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

/* A column a clause reads that a cube may hold as a dimension: a plain column of an integer, boolean or text class */
static bool
fcol_dim(const SiftAggCol *c)
{
	const SiftAggClass cls = sift_agg_class(c->typid);

	return c->src == SAGG_SRC_ATTR && c->attno > 0 && c->jleaf == 0 && c->derive == 0 && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT);
}

bool
sift_agg_preagg_fcols_cubeable(const SiftAggSpec *spec)
{
	for (int c = 0; c < spec->nfcols; c++)
		if (!fcol_dim(&spec->fcol[c]))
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
		const bool	text = sift_agg_class(spec->fcol[c].typid) == SAGG_C_TEXT;
		const SiftColDef *d = &o->schema->cols[first[spec->fcol[c].attno]];
		const SiftPreaggDimKind kind = text ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;

		fcol_dim_of[c] = -1;
		if ((cd->flags & SIFT_PCUBE_ELEMENTS) || !sift_agg_preagg_row_dim(d) || (text ? d->type != SIFT_COLT_TEXT : d->store != SIFT_COLS_INT))
			return false;
		for (int k = 0; k < cd->ndims && fcol_dim_of[c] < 0; k++)
			if (cd->dim_leaf[k] == sift_f2_offer_leaf(o, first[spec->fcol[c].attno]) && cd->dim_kind[k] == kind)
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
		f->vec[c] = (SiftVec) {.data = f->vec[c].data,.dense = true,.type = cd->dim_kind[pb->fcol_dim[c]] == SIFT_PDIM_DICT32 ? SVEC_STRVIEW : SVEC_I64,
			.valid = &f->valid[c * SIFT_VEC_WORDS]};
}

void
sift_agg_preagg_fcols_put(SiftPreaggFcols *f, const PartBind *pb, const SiftPreaggGroupHdr *grp, int r)
{
	for (int c = 0; c < f->spec->nfcols; c++)
	{
		const int	d = pb->fcol_dim[c];
		const SiftGranuleDict *dict = &pb->dict[d].d;

		if ((grp->dim_null_mask >> d) & 1)
			continue;
		f->vec[c].valid[r >> 6] |= UINT64CONST(1) << (r & 63);
		if (f->vec[c].type == SVEC_STRVIEW)
		{
			const uint32 code = sift_granule_dict_code(grp->keys[d], dict);

			((SiftStrView *) f->vec[c].data)[r] = sift_vstr_make(dict->bytes + dict->off[code], dict->off[code + 1] - dict->off[code]);
		}
		else
			((int64 *) f->vec[c].data)[r] = grp->keys[d];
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
sift_agg_preagg_bin_key(const SiftAggBin *bin, SiftVec *v, int64 *out)
{
	const SiftDateBin b = {.stride_us = bin->stride_us,.origin = bin->origin,.stride_status = bin->status};
	SiftBatchSel bs;
	uint32		err_row;

	all_rows(&bs, v->len);
	sift_datebin_raise(sift_datebin_batch(&b, &bs, v, out, &err_row));
	v->data = out;
}
