/*
 * agg/star/row.c - reading dimension tuples into SiftStarRow cells with key normalization (agg/star/row.h).
 */
#include "postgres.h"
#include "core/int_key.h"

#include "access/sysattr.h"
#include "catalog/pg_type_d.h"
#include "utils/lsyscache.h"
#include "utils/rangetypes.h"

#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/star/int.h"
#include "agg/star/row.h"
#include "core/float4.h"
#include "core/scan_types.h"

SiftStarCls
sift_star_cls_of_type(Oid typid)
{
	if (!sift_agg_type_native(typid))
		return get_typbyval(typid) ? SSC_INT : SSC_STR;
	switch (sift_agg_class(typid))
	{
		case SAGG_C_F64:
			return SSC_F64;
		case SAGG_C_TEXT:
			return SSC_STR;
		default:
			return SSC_INT;
	}
}

/* the bytes of a datum of a type no native vector holds and that is passed by reference: the whole value, in the memory of the row */
static void
datum_bytes(int16 typlen, Datum v, const char **p, uint32 *len)
{
	if (typlen == -1)
	{
		struct varlena *t = pg_detoast_datum((struct varlena *) DatumGetPointer(v));

		*p = (const char *) t;
		*len = VARSIZE(t);
	}
	else
	{
		*p = DatumGetPointer(v);
		*len = (uint32) typlen;
	}
}

void
sift_star_put_cell(const StarCell *c, Datum v, bool isnull, bool is_key, bool date_to_ts, int64 *i, const char **p, uint32 *len, bool *null)
{
	*null = isnull;
	if (isnull)
		return;
	if (is_key && c->typid == NUMERICOID)
	{
		bytea	   *wire = sift_distinct_numeric_wire(v);

		*p = VARDATA(wire);
		*len = VARSIZE(wire) - VARHDRSZ;
	}
	else if (c->cls == SSC_STR && !c->native)
		datum_bytes(c->typlen, v, p, len);
	else if (c->cls == SSC_STR)
	{
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));

		*p = VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	}
	else if (c->cls == SSC_F64)
	{
		const double f = c->typid == FLOAT4OID ? sift_f4_datum_wide(v) : DatumGetFloat8(v);

		if (is_key)
			*i = (int64) sift_distinct_f64_bits(f);
		else
			memcpy(i, &f, sizeof(double));
	}
	else if (is_key && date_to_ts)
		*i = sift_star_date_to_ts_key(DatumGetDateADT(v));
	else
		*i = sift_int_key(c->typid, v);
}

/* the bytes a value of an SSC_INT payload column of the type takes in a dense table: those int_of reads */
uint8
sift_star_int_width(Oid typid)
{
	switch (typid)
	{
		case BOOLOID:
			return 1;
		case INT2OID:
			return 2;
		case INT4OID:
		case DATEOID:
			return 4;
		default:
			return 8;
	}
}

static StarCell
cell_of(SiftStarCls cls, Oid typid)
{
	const bool	native = sift_agg_type_native(typid);

	return (StarCell) {.cls = cls,.typid = typid,.native = native,.typlen = native ? 0 : get_typlen(typid)};
}

void
sift_star_shape_of(const SiftAggExt *x, int d, uint64 budget, SiftStarShape *sh)
{
	const SiftAggXDim *xd = &x->dim[d];

	*sh = (SiftStarShape) {.mode = xd->mode,.nkeys = xd->nkeys,.null_safe = xd->null_safe,.npay = xd->npay,.budget = budget,.lo_inc = true,.hi_inc = true,
		.on = x->on[d] != NIL,.sparse = xd->sparse};
	if (!xd->sparse && xd->span > 0.0 && xd->span <= (double) (PG_UINT32_MAX / 2))
		sh->dense_span = (uint32) xd->span;
	if (xd->plan_rows > 0.0)
		sh->est_rows = (uint32) Min(xd->plan_rows, (double) PG_UINT32_MAX);
	for (int k = 0; k < xd->nkeys; k++)
	{
		sh->kcls[k] = sift_star_period(xd->mode) ? SSC_INT : sift_star_cls_of_type(xd->ktype[k]);
		if (!sift_star_period(xd->mode) && xd->ftype[k] == DATEOID && xd->ktype[k] == TIMESTAMPOID)
			sh->date_to_ts_mask |= UINT32_C(1) << k;
		if (!sift_star_period(xd->mode) && xd->ftype[k] == TIMESTAMPOID && xd->ktype[k] == DATEOID)
			sh->dim_date_to_ts_mask |= UINT32_C(1) << k;
	}
	for (int c = 0; c < xd->npay; c++)
	{
		sh->pcls[c] = sift_star_cls_of_type(xd->ptype[c]);
		sh->pwidth[c] = sift_star_int_width(xd->ptype[c]);
	}
}

void
sift_star_read_of(const SiftAggExt *x, int d, uint64 budget, StarRead *rd)
{
	const SiftAggXDim *xd = &x->dim[d];

	sift_star_shape_of(x, d, budget, &rd->shape);
	for (int k = 0; k < xd->nkeys; k++)
		rd->key[k] = cell_of(rd->shape.kcls[k], xd->ktype[k]);
	for (int c = 0; c < xd->npay; c++)
		rd->pay[c] = cell_of(rd->shape.pcls[c], xd->ptype[c]);
	rd->range_tc = sift_star_period(xd->mode) ? lookup_type_cache(xd->ktype[0], TYPECACHE_RANGE_INFO) : NULL;
}

/* The period a range column holds, as the inclusive int64 bounds of its elements: the row of an empty or NULL range is no period, and its first key is its lower bound (the one key a period dimension has) */
static void
take_period(const SiftAggXDim *xd, TypeCacheEntry *tc, Datum v, bool isnull, SiftStarRow *row)
{
	RangeBound	lower,
				upper;
	bool		empty = isnull;

	if (!isnull)
		range_deserialize(tc, DatumGetRangeTypeP(v), &lower, &upper, &empty);
	row->lo_null = row->hi_null = empty;
	row->key_null[0] = isnull;
	if (empty)
		return;
	row->lo = lower.infinite ? PG_INT64_MIN : sift_int_key(xd->ftype[0], lower.val);
	row->hi = upper.infinite ? PG_INT64_MAX : sift_int_key(xd->ftype[0], upper.val);
	if ((!lower.infinite && !lower.inclusive && row->lo == PG_INT64_MAX) ||
		(!upper.infinite && !upper.inclusive && row->hi == PG_INT64_MIN))
	{
		row->lo_null = row->hi_null = true;
		return;
	}
	row->lo += !lower.infinite && !lower.inclusive;
	row->hi -= !upper.infinite && !upper.inclusive;
	row->lo_null = row->hi_null = row->lo > row->hi;
	row->key_i[0] = row->lo;
}

bool
sift_star_dim_has_row_ref(const SiftAggXDim *xd)
{
	return xd->prow_ref != 0;
}

bool
sift_star_take_row(const SiftAggExt *x, int d, const StarRead *rd, TupleTableSlot *slot, bool preserve_nulls, SiftStarRow *row)
{
	const SiftAggXDim *xd = &x->dim[d];
	bool		anynull = false;

	for (int k = 0; k < xd->nkeys; k++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->kcol[k], &isnull);

		if (sift_star_period(xd->mode))
			take_period(xd, rd->range_tc, v, isnull, row);
		else
			sift_star_put_cell(&rd->key[k], v, isnull, true, ((rd->shape.dim_date_to_ts_mask >> k) & 1) != 0,
							   &row->key_i[k], &row->key_p[k], &row->key_len[k], &row->key_null[k]);
		anynull |= isnull && (sift_star_period(xd->mode) || !((xd->null_safe >> k) & 1));
	}
	if (anynull && !preserve_nulls)
		return true;
	for (int c = 0; c < xd->npay; c++)
	{
		bool		isnull;
		const Datum v = slot_getattr(slot, xd->pcol[c], &isnull);

		if ((xd->prow_ref & (1U << c)) != 0)
		{
			row->pay_null[c] = isnull;
			row->pay_i[c] = isnull ? 0 : (int64) sift_f2_tid(DatumGetItemPointer(v));
			continue;
		}

		sift_star_put_cell(&rd->pay[c], v, isnull, false, false, &row->pay_i[c], &row->pay_p[c], &row->pay_len[c], &row->pay_null[c]);
	}
	return anynull;
}
