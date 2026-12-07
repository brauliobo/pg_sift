/*
 * col/f2/agg/datum.c - the datums of a column of the scan of an index or sift_table of format major 2 whose type no native vector holds (agg/datum.h): a NaN, an infinity or a
 * numeric of any digits, money, time, an enum, an interval, a uuid, bytea, a network type, an array or range, char(n), name and every other type are the values they are, in SVEC_DATUM.
 *
 * A sift_col index keeps the value in the lanes of its leaves (col/api/leaf.h), a sift_table keeps the datum of the attribute in one cell.
 */
#include "postgres.h"

#include "port/pg_bswap.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"

#include "agg/vexpr/str.h"
#include "utils/numeric.h"

#include "col/am.h"
#include "col/f2/view.h"
#include "col/f2/store/schema.h"
#include "col/f2/agg/scan_int.h"
#include "table/f2/blob.h"

/* the NULL of a numeric that carries a tag is a value its leaf does not hold: NaN, or the number of its payload */
static bool
nan_cell(const ColView *cv, int r)
{
	return cv->tag != NULL && cv->tag[r] != 0;
}

static SiftColValue
leaf_value(const ColView *cv, int r)
{
	SiftColValue v = {.isnull = cv->isnull[r],.tag = cv->tag != NULL ? cv->tag[r] : 0};

	if (v.isnull)
		return v;
	switch (cv->kind)
	{
		case SIFT_CELL_INT:
			v.v.i = cv->i[r];
			break;
		case SIFT_CELL_F8:
			v.v.f = cv->f[r];
			break;
		default:
			v.v.s = cv->s[r];
			v.len = cv->slen[r];
	}
	return v;
}

/* the numeric of a cell no leaf could hold, in cx */
static Datum
numeric_exception(const ColView *cv, int r, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Datum		d = sift_f2_view_numeric_exception(cv, r);

	MemoryContextSwitchTo(old);
	return d;
}

bool
sift_f2_index_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const ColView *head, int r, MemoryContext cx, Datum *d)
{
	SiftColValue v[SIFT_COL_MAX_LANES];
	const int	lanes = sift_col_def_value_lanes(def);

	for (int k = 0; k < lanes; k++)
		v[k] = leaf_value(&head[k], r);
	if (v[0].isnull)
	{
		if (def->type != SIFT_COLT_NUMERIC || !nan_cell(head, r))
			return false;
		*d = numeric_exception(head, r, cx);
		return true;
	}
	*d = sift_col_values_datum(def, typid, typlen, typbyval, v, cx);
	return true;
}

static Datum
int_datum(const SiftColDef *def, int16 typlen, int64 i, MemoryContext cx)
{
	if (def->type == SIFT_COLT_NUMERIC)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		Datum		d = sift_col_key_numeric(def->scale, i);

		MemoryContextSwitchTo(old);
		return d;
	}
	switch (typlen)
	{
		case 1:
			return CharGetDatum((char) i);
		case 2:
			return Int16GetDatum((int16) i);
		case 4:
			return Int32GetDatum((int32) i);
		default:
			return Int64GetDatum(i);
	}
}

bool
sift_f2_table_datum(const SiftColDef *def, Oid typid, int16 typlen, bool bare, const ColView *cv, int r, MemoryContext cx, Datum *d)
{
	if (cv->isnull[r])
	{
		if (def->type != SIFT_COLT_NUMERIC || !nan_cell(cv, r))
			return false;
		*d = numeric_exception(cv, r, cx);
		return true;
	}
	switch (cv->kind)
	{
		case SIFT_CELL_INT:
			*d = int_datum(def, typlen, cv->i[r], cx);
			break;
		case SIFT_CELL_F8:
			*d = typid == FLOAT4OID ? Float4GetDatum((float4) cv->f[r]) : Float8GetDatum(cv->f[r]);
			break;
		default:
			if (bare && !(cv->tag != NULL && cv->tag[r] == SIFT_COLTAG_WIDE_BLOB))
				*d = sift_f2_bare_datum_of(typid, cv->s[r], cv->slen[r], cx);
			else
				*d = PointerGetDatum(memcpy(MemoryContextAlloc(cx, cv->slen[r]), cv->s[r], cv->slen[r]));
			break;
	}
	return true;
}

static bool
table_datum(const AggCol *c, const ColView *cv, int r, MemoryContext cx, Datum *d)
{
	return sift_f2_table_datum(c->def, c->typid, c->typlen, c->bare, cv, r, cx, d);
}

static bool
json_member_datum(const ColView *cv, int r, Datum *out)
{
	JsonbValue v = {.type = jbvNull};

	const SiftStrView str = sift_f2_agg_text_view(cv, r, false);

	if (!cv->isnull[r])
		v = (JsonbValue) {.type = jbvString,.val.string = {.val = (char *) sift_vstr_bytes(&str),.len = str.len}};
	else if (cv->xpay != NULL && cv->xpay[r] != NULL)
	{
		*out = PointerGetDatum(memcpy(palloc(cv->xplen[r]), cv->xpay[r], cv->xplen[r]));
		return true;
	}
	else if (cv->tag == NULL || cv->tag[r] != SIFT_COLTAG_JNULL)
		return false;
	*out = JsonbPGetDatum(JsonbValueToJsonb(&v));
	return true;
}

static SiftUuid16
uuid16_of(const char *p)
{
	uint64		hi;
	uint64		lo;

	memcpy(&hi, p, sizeof(hi));
	memcpy(&lo, p + sizeof(hi), sizeof(lo));
	return (SiftUuid16) {.hi = pg_ntoh64(hi),.lo = pg_ntoh64(lo)};
}

/*
 * A key and nothing else, of a numeric of one integer lane or of a uuid of an index: the batch as the native vector the interner of the key reads by its bytes, which makes the datum of a value once
 * (agg/datum.c), a NaN in nan. False when a row holds a number its lane does not (an infinity, more digits): only a datum holds it.
 */
static bool
fill_native_key(AggCol *c, const ColView *head, int off, int n, const uint64 *mask)
{
	const bool	num = c->def->type == SIFT_COLT_NUMERIC && head->kind == SIFT_CELL_INT && (c->is_table || sift_col_def_value_lanes(c->def) == 1);
	const bool	uuid = c->def->type == SIFT_COLT_UUID && !c->is_table;
	SiftVec    *v = &c->vec;

	if (!c->key_only || c->json || !(num || uuid))
		return false;
	memset(c->valid, 0, sizeof(c->valid));
	memset(c->nan, 0, sizeof(c->nan));
	for (int w = 0; w < (n + 63) / 64; w++)
		for (uint64 bits = mask != NULL ? mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
		{
			const int	i = w * 64 + __builtin_ctzll(bits);
			const int	r = off + i;

			if (i >= n)
				break;
			if (head->isnull[r] && nan_cell(head, r) && head->xpay != NULL && head->xplen[r] > 0)
				return false;
			if (head->isnull[r])
				c->nan[w] |= (uint64) nan_cell(head, r) << (i & 63);
			else if (num)
				((int64 *) v->data)[i] = head->i[r];
			else
				((SiftUuid16 *) v->data)[i] = uuid16_of(head->s[r]);
			c->valid[w] |= (uint64) !head->isnull[r] << (i & 63);
		}
	v->type = num ? SVEC_NUM64 : SVEC_UUID;
	v->scale = c->def->scale;
	v->nan = num ? c->nan : NULL;
	v->valid = c->valid;
	v->all_valid = false;
	v->len = n;
	v->dense = true;
	v->sel = NULL;
	return true;
}

void
sift_f2_agg_fill_datum(AggCol *c, const ColView *views, int off, int n, MemoryContext cx, const uint64 *mask)
{
	SiftVec    *v = &c->vec;
	Datum	   *out = v->data;
	const ColView *head = &views[c->leaf];
	MemoryContext old;

	if (fill_native_key(c, head, off, n, mask))
		return;
	old = MemoryContextSwitchTo(cx);
	memset(c->valid, 0, sizeof(c->valid));
	for (int w = 0; w < (n + 63) / 64; w++)
		for (uint64 bits = mask != NULL ? mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
		{
			const int	i = w * 64 + __builtin_ctzll(bits);

			if (i >= n)
				break;
			if (c->is_table ? table_datum(c, head, off + i, cx, &out[i]) :
				c->json && c->typid == JSONBOID ? json_member_datum(head, off + i, &out[i]) : sift_f2_index_datum(c->def, c->typid, c->typlen, c->typbyval, head, off + i, cx, &out[i]))
				c->valid[w] |= UINT64CONST(1) << (i & 63);
		}
	MemoryContextSwitchTo(old);
	v->type = SVEC_DATUM;
	v->valid = c->valid;
	v->nan = NULL;
	v->all_valid = false;
	v->len = n;
	v->dense = true;
	v->sel = NULL;
}
