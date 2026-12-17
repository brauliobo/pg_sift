/* agg/unnest/setup.c - the pair layout and date columns of one unnest scan. */
/* check-memory: allow-allocs the slots belong to the columns and expressions of one aggregate plan */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"

#include "agg/star/run.h"
#include "agg/unnest/pairs.h"

#define MONTH_BITS	12

typedef struct SiftUnMonthVec
{
	int64	   *data;
	uint64	   *valid;
	int64		stride;
	Oid			typid;
	bool		date_source;
	Datum		unit;
} SiftUnMonthVec;

typedef struct SiftUnMonths
{
	int32		key[1 << MONTH_BITS];
	int32		value[1 << MONTH_BITS];
	int64		cache_stride;
	Datum		unit;
	SiftUnMonthVec col[FLEXIBLE_ARRAY_MEMBER];
} SiftUnMonths;

static void
month_buffer(SiftUnEmit *em, int i)
{
	if (em->months == NULL)
	{
		em->months = palloc0(offsetof(SiftUnMonths, col) + em->ncols * sizeof(SiftUnMonthVec));
		em->months->unit = CStringGetTextDatum("month");
		em->months->cache_stride = SIFT_DATEBIN_MONTH;
	}
	em->months->col[i].data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	em->months->col[i].valid = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
	em->months->col[i].stride = SIFT_DATEBIN_MONTH;
	em->months->col[i].typid = DATEOID;
	em->months->col[i].date_source = true;
	em->months->col[i].unit = em->months->unit;
}

static int32
sift_un_month_of(SiftUnMonths *months, const SiftUnMonthVec *v, int32 day)
{
	const uint32 at = ((uint32) day * 2654435761u) >> (32 - MONTH_BITS);

	if (months->cache_stride != v->stride)
	{
		memset(months->key, 0, sizeof(months->key));
		months->key[0] = -1;
		months->cache_stride = v->stride;
	}
	if (months->key[at] != day)
	{
		const Datum ts = DirectFunctionCall1(date_timestamptz, DateADTGetDatum(day));
		const Datum trunc = DirectFunctionCall2(timestamptz_trunc, v->unit, ts);

		months->value[at] = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, trunc));
		months->key[at] = day;
	}
	return months->value[at];
}

SiftVec
sift_un_month_column(SiftUnEmit *em, int i, const SiftVec *src, int n, const uint64 *mask, MemoryContext cx)
{
	SiftUnMonthVec *v = &em->months->col[i];
	MemoryContext old = MemoryContextSwitchTo(cx);

	memset(v->valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
	for (int w = 0; w < (n + 63) / 64; w++)
	{
		v->valid[w] = src->all_valid ? mask[w] : mask[w] & src->valid[w];
		for (uint64 bits = v->valid[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

			if (v->typid == DATEOID)
				v->data[r] = sift_un_month_of(em->months, v, (int32) ((const int64 *) src->data)[r]);
			else
			{
				int64		ts = ((const int64 *) src->data)[r];

				if (v->date_source)
					(void) sift_calendar_date_timestamp(ts, &ts);
				(void) sift_calendar_trunc(ts, v->stride, &v->data[r]);
			}
		}
	}
	MemoryContextSwitchTo(old);
	return (SiftVec) {.data = v->data,.valid = v->valid,.len = n,.dense = true,.type = SVEC_I64};
}

static int
sift_un_slot_of(SiftUnEmit *em, const SiftUnLayout *layout, const SiftAggCol *c, bool month)
{
	if (sift_agg_col_is_flag(c))
	{
		const int k = c->attno - SIFT_AGG_XFLAG_VATT;

		em->flag_used[k] = true;
		return em->ncols + em->nel + em->spec->nderive + k;
	}
	if (c->derive > 0)
		return em->ncols + em->nel + c->derive - 1;
	if (c->src == SAGG_SRC_DIM)
		return sift_agg_pipe_dim_slot(em->pipe, c->dim, c->slot);
	if (c->src == SAGG_SRC_ELEM)
	{
		em->eused[c->slot] = true;
		return em->ncols + c->slot;
	}
	return layout->index(layout->arg, c, month);
}

static void
sift_un_bind_pg(SiftUnEmit *em, const SiftUnLayout *layout, int k)
{
	const SiftAggDerive *d = &em->spec->derive[k];
	SiftAggPgItem it;
	SiftAggPgIn	pin[SIFT_AGG_MAX_COLS];

	sift_agg_pgexpr_item(em->spec, d, &it);
	em->pgslot[k] = palloc(it.nin * sizeof(int));
	for (int c = 0; c < it.nin; c++)
	{
		em->pgslot[k][c] = sift_un_slot_of(em, layout, &it.col[c], false);
		pin[c] = (SiftAggPgIn) {.typid = it.col[c].typid,.scale = it.col[c].scale};
	}
	em->pg[k] = sift_agg_pgexpr_of(CurrentMemoryContext, em->spec, d, &it, pin);
	sift_vx_out_init(&em->pgout[k], CurrentMemoryContext);
}

static void
bind_derivations(SiftUnEmit *em, const SiftUnLayout *layout)
{
	const int	n = em->spec->nderive;

	em->arith = palloc0(n * sizeof(SiftUnArith));
	em->pg = palloc0(n * sizeof(SiftAggPgExpr *));
	em->pgslot = palloc0(n * sizeof(int *));
	em->pgout = palloc0(n * sizeof(SiftVxOut));
	for (int k = 0; k < n; k++)
	{
		const SiftAggDerive *d = &em->spec->derive[k];
		SiftUnArith *ar = &em->arith[k];

		if (d->kind == SVD_PG_EXPR)
		{
			sift_un_bind_pg(em, layout, k);
			continue;
		}
		ar->nin = d->ncond + 1;
		for (int c = 0; c < ar->nin; c++)
		{
			const SiftAggCol *col = c == 0 ? &d->src : &d->cond[c - 1];

			ar->in[c] = sift_un_slot_of(em, layout, col, false);
			ar->f64[c] = col->typid == FLOAT8OID;
		}
	}
}

static void
bind_slots(SiftUnEmit *em, const SiftUnLayout *layout)
{
	const SiftAggSpec *spec = em->spec;

	for (int d = 0; d < layout->ndims; d++)
		for (int k = 0; k < em->x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&em->x->dim[d], k))
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&em->x->dim[d], k);

				em->pipe->fslot[d][k] = sift_un_slot_of(em, layout, &key, false);
			}
	for (int i = 0; i < em->x->nrcol; i++)
		em->pipe->rslot[i] = sift_un_slot_of(em, layout, &em->x->rcol[i], false);
	for (int i = 0; i < spec->nkeys; i++)
		em->pipe->key_slot[i] = sift_un_slot_of(em, layout, &spec->key[i], sift_agg_key_bin(spec, i) != NULL);
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
	{
		const SiftAggCol *c = sift_agg_vec_col(spec, v);

		em->pipe->arg_slot[v] = c == NULL ? -1 : sift_un_slot_of(em, layout, c, false);
	}
	if (spec->nderive > 0)
		bind_derivations(em, layout);
}

static void
output_buffers(SiftUnEmit *em, int nslots, const SiftVecType *type)
{
	em->out = palloc(nslots * sizeof(SiftVec *));
	em->out_valid = palloc(nslots * sizeof(uint64 *));
	em->out_data = palloc(nslots * sizeof(void *));
	em->outv = palloc0(nslots * sizeof(SiftVec));
	for (int s = 0; s < nslots; s++)
	{
		em->out_data[s] = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(type[s]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		em->out_valid[s] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		em->out[s] = &em->outv[s];
	}
}

void
sift_un_setup(SiftUnEmit *em, const SiftUnLayout *layout, SiftAggGroup *group, const SiftAggStarRun *star)
{
	const SiftAggSpec *spec = em->spec;
	const SiftAggExt *x = spec->ext;
	const int	derived = em->ncols + x->elem.ncols;
	const int	flags = derived + spec->nderive;
	const int	nslots = flags + x->ntests + (x->elem.semi ? 1 : 0) + (em->rows != NULL ? 1 : 0);
	SiftVecType *type = palloc(nslots * sizeof(SiftVecType));

	em->x = x;
	em->nel = x->elem.ncols;
	em->ntests = x->ntests;
	em->row_slot = x->elem.semi ? flags + x->ntests : -1;
	em->tid_slot = em->rows != NULL ? nslots - 1 : -1;
	em->nan_refused = palloc(em->ncols * sizeof(bool));
	em->out_nan = palloc(em->ncols * sizeof(uint64 *));
	for (int i = 0; i < em->ncols; i++)
	{
		type[i] = layout->cols[i].type;
		em->nan_refused[i] = layout->cols[i].nan_refused;
		em->out_nan[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
		if (layout->cols[i].month)
			month_buffer(em, i);
	}
	memcpy(type + em->ncols, layout->etype, em->nel * sizeof(SiftVecType));
	for (int k = 0; k < spec->nderive; k++)
		type[derived + k] = spec->derive[k].kind == SVD_PG_EXPR ? sift_agg_pgexpr_vec_type(spec, &spec->derive[k]) : SVEC_F64;
	for (int s = flags; s < nslots; s++)
		type[s] = SVEC_I64;
	em->pipe = sift_agg_pipe_new(CurrentMemoryContext, spec, group, em->rows, nslots, type);
	if (em->row_slot >= 0)
		sift_agg_pipe_semi(em->pipe, em->row_slot);
	if (star != NULL)
		sift_agg_star_attach(star, em->pipe);
	bind_slots(em, layout);
	for (int b = 0; em->months != NULL && b < spec->nbins; b++)
	{
		const int	k = spec->bin[b].key;
		const int	slot = em->pipe->key_slot[k];

		if (slot >= 0 && slot < em->ncols && em->months->col[slot].data != NULL)
		{
			em->months->col[slot].stride = spec->bin[b].stride_us;
			em->months->col[slot].typid = spec->key[k].typid;
			em->months->col[slot].date_source = spec->bin[b].date_source;
			if (spec->key[k].typid == DATEOID)
				em->months->col[slot].unit = CStringGetTextDatum(sift_calendar_unit_name(spec->bin[b].stride_us));
		}
	}
	output_buffers(em, nslots, type);
	pfree(type);
}
