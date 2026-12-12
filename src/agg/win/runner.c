/*
 * The PostgreSQL input and output of the serial Sift window engine.
 */
#include "postgres.h"

#include <stdalign.h>

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/batch.h"
#include "agg/engine.h"
#include "agg/win/carry.h"
#include "agg/win/window.h"
#include "agg/win/x_glue.h"
#include "core/float4.h"

void
sift_agg_window_alloc(SiftAggWindowSpec *spec, int npart, int nord, int nfuncs)
{
	spec->part_slot = palloc_array(int, Max(npart, 1));
	spec->ord_slot = palloc_array(int, nord);
	spec->part_collid = palloc_array(Oid, npart);
	spec->ord_collid = palloc_array(Oid, nord);
	if (spec->partsort)
	{
		spec->ps.ord = palloc_array(SiftWinPsKey, nord);
		spec->ps.part_slot = palloc_array(int, npart);
	}
	if (spec->winx != NULL)
		return;
	spec->win.funcs = palloc_aligned(nfuncs * sizeof(SiftWinFuncSpec), _Alignof(SiftWinFuncSpec), 0);
	spec->arg_slot = palloc_array(int, nfuncs);
	spec->arg2_slot = palloc_array(int, nfuncs);
	spec->arg_typid = palloc_array(Oid, nfuncs);
	spec->res_typid = palloc_array(Oid, nfuncs);
	spec->arg_scale = palloc_array(int16, nfuncs);
}

void
sift_agg_window_partsort(SiftAggWindowSpec *spec, const SiftAggInput *in)
{
	SiftWinPsSpec *ps = &spec->ps;

	ps->ncols = in->ncols;
	for (int i = 0; i < in->ncols; i++)
	{
		ps->type[i] = in->col[i].type;
		ps->scale[i] = in->col[i].scale;
		ps->typid[i] = in->col[i].typid;
	}
	for (int k = 0; k < spec->win.n_part; k++)
		ps->collid[spec->part_slot[k]] = spec->part_collid[k];
	for (int k = 0; k < spec->win.n_ord; k++)
	{
		ps->ord[k].typid = in->col[ps->ord[k].slot].typid;
		ps->ord[k].collid = spec->ord_collid[k];
		ps->collid[ps->ord[k].slot] = spec->ord_collid[k];
	}
	ps->n_part = spec->win.n_part;
	memcpy(ps->part_slot, spec->part_slot, ps->n_part * sizeof(int));
	ps->n_ord = spec->win.n_ord;
	ps->max_bytes = (uint64) work_mem * 1024 / 4;
	ps->keep = sift_agg_window_keep(spec);
	spec->part_slot[0] = sift_win_ps_part_slot(ps);
	spec->win.n_part = 1;
	for (int j = 0; j < spec->win.n_ord; j++)
		spec->ord_slot[j] = sift_win_ps_peer_slot(ps, j);
	if (spec->winx != NULL)
	{
		spec->winx->spec.n_part = 1;
		spec->winx->spec.n_ord = spec->win.n_ord;
	}
}

/* the Datum of an int2, int4, date, int8, timestamp, timestamptz or bool */
static Datum
int_datum(Oid typid, int64 v)
{
	switch (typid)
	{
		case BOOLOID:
			return BoolGetDatum(v != 0);
		case INT2OID:
			return Int16GetDatum((int16) v);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) v);
		default:
			return Int64GetDatum(v);
	}
}

Datum
sift_agg_window_datum(const SiftAggWindowSpec *s, int f, const SiftWinVal *v)
{
	const SiftWinFuncSpec *fs = &s->win.funcs[f];

	switch (fs->kind)
	{
		case SWIN_NTILE:
			return Int32GetDatum((int32) v->i);
		case SWIN_PERCENT_RANK:
		case SWIN_CUME_DIST:
			return Float8GetDatum(v->f);
		case SWIN_SUM:
			if (fs->arg_type == SVEC_F64)
				return Float8GetDatum(v->f);
			if (s->res_typid[f] == NUMERICOID)
				return sift_agg_scaled_numeric(v->w, 0);
			if (v->w.hi != ((int64) v->w.lo < 0 ? -1 : 0))
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
			return Int64GetDatum((int64) v->w.lo);
		case SWIN_AVG:
			return fs->arg_type == SVEC_F64 ? Float8GetDatum(v->f) : sift_agg_scaled_numeric(sift_win_num_coef(&v->num), v->num.scale);
		case SWIN_MIN:
		case SWIN_MAX:
		case SWIN_LAG:
		case SWIN_LEAD:
		case SWIN_FIRST_VALUE:
		case SWIN_LAST_VALUE:
		case SWIN_NTH_VALUE:
			if (fs->arg_type == SVEC_STRVIEW)
				return datumCopy((Datum) v->i, false, -1);
			if (fs->arg_type == SVEC_DATUM)
			{
				int16		typlen;
				bool		typbyval;

				get_typlenbyval(s->arg_typid[f], &typlen, &typbyval);
				return datumCopy((Datum) v->i, typbyval, typlen);
			}
			if (fs->arg_type == SVEC_NUM64)
				return sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) v->i,.hi = v->i < 0 ? -1 : 0}, s->arg_scale[f]);
			if (fs->arg_type == SVEC_NUM128)
				return sift_agg_scaled_numeric(v->w, s->arg_scale[f]);
			if (s->arg_typid[f] == FLOAT4OID)
				return sift_f4_datum(v->f);
			return s->arg_typid[f] == FLOAT8OID ? Float8GetDatum(v->f) : int_datum(s->arg_typid[f], v->i);
		default:
			return Int64GetDatum(v->i);
	}
}

typedef struct Feed
{
	SiftAggSource *src;
	const SiftAggWindowSpec *spec;
	SiftWinCarry *carry;
	SiftAggBatch b;
} Feed;

static bool
feed_next(void *p, SiftWinBatch *out)
{
	Feed	   *fd = p;
	const SiftAggWindowSpec *s = fd->spec;

	if (!fd->src->next(fd->src, &fd->b))
		return false;
	if (fd->carry != NULL)
		sift_win_carry_put(fd->carry, &fd->b);
	out->n = fd->b.n;
	out->tag = fd->b.tag;
	out->mask = fd->b.mask;
	for (int i = 0; i < s->win.n_part; i++)
		out->part[i] = &fd->b.col[s->part_slot[i]];
	for (int i = 0; i < s->win.n_ord; i++)
		out->ord[i] = &fd->b.col[s->ord_slot[i]];
	for (int f = 0; f < s->win.n_funcs; f++)
	{
		out->arg[f] = s->arg_slot[f] >= 0 ? &fd->b.col[s->arg_slot[f]] : NULL;
		out->arg2[f] = s->arg2_slot[f] >= 0 ? &fd->b.col[s->arg2_slot[f]] : NULL;
	}
	return true;
}

static void
feed_skip(void *p, const int64 *part_key, const bool *part_nulls)
{
	Feed	   *fd = p;

	fd->src->skip(fd->src, part_key, part_nulls);
}

struct SiftAggWindowRun
{
	Feed		fd;
	SiftWindowExec *w;
};

SiftAggWindowRun *
sift_agg_window_open(MemoryContext cxt, const SiftAggWindowSpec *spec, SiftAggSource *src, SiftWinCarry *carry, SiftWinEmit emit, void *emit_arg)
{
	SiftAggWindowRun *r = MemoryContextAllocAligned(cxt, sizeof(SiftAggWindowRun), alignof(SiftAggWindowRun), MCXT_ALLOC_ZERO);

	r->fd = (Feed) {.src = src,.spec = spec,.carry = carry};
	r->w = sift_window_create(cxt, &spec->win, (uint64) work_mem * 1024 / 4, feed_next, src->skip != NULL ? feed_skip : NULL, &r->fd, emit, emit_arg);
	return r;
}

bool
sift_agg_window_step(SiftAggWindowRun *r)
{
	return sift_window_step(r->w);
}

const SiftWinStats *
sift_agg_window_stats(const SiftAggWindowRun *r)
{
	return sift_window_stats(r->w);
}

void
sift_agg_window_close(SiftAggWindowRun *r)
{
	sift_window_free(r->w);
	pfree(r);
}
