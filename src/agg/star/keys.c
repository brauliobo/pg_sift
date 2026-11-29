/*
 * agg/star/keys.c - the scan keys of the fact index that the keys of a dimension of a star join prove (agg/star/keys.h).
 */
/* check-memory: allow-allocs the keys follow the keys of one dimension, at most SIFT_STAR_EXACT_MAX of them as a list */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/datum.h"
#include "agg/star/keys.h"

/* A column the zones of the index order by the int64 of its value */
static bool
int_key_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static Datum
key_datum(Oid typid, int64 v)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) v);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) v);
		default:
			return Int64GetDatum(v);
	}
}

static void
bound_key(Relation index, AttrNumber att, Oid typid, StrategyNumber strategy, Oid opno, int64 v, ScanKey key)
{
	ScanKeyEntryInitialize(key, 0, att, strategy, typid, index->rd_indcollation[att - 1], get_opcode(opno), key_datum(typid, v));
}

/* The value i of the push of key k as a datum of its type: an integer, a string of text or the bytes of a fixed-length type the table copied */
static Datum
push_datum(const SiftStarDim *d, int k, Oid typid, const SiftStarPush *push, uint32 i)
{
	if (d->shape.kcls[k] == SSC_INT)
		return key_datum(typid, push->keys[i]);
	if (sift_agg_type_native(typid))
		return PointerGetDatum(cstring_to_text_with_len(d->arena + d->col[k][push->rows[i]], (int) d->len[k][push->rows[i]]));
	return PointerGetDatum(d->arena + d->col[k][push->rows[i]]);
}

/* The push of an integer key as values of the integer type of the fact column, which may be narrower than the key's: a key past its range matches no fact row */
static void
fit_int_push(const SiftStarDim *d, int k, Oid typid, SiftStarPush *push)
{
	const int64 tlo = typid == INT2OID ? PG_INT16_MIN : typid == INT4OID || typid == DATEOID ? PG_INT32_MIN : PG_INT64_MIN,
				thi = typid == INT2OID ? PG_INT16_MAX : typid == INT4OID || typid == DATEOID ? PG_INT32_MAX : PG_INT64_MAX;
	int64	   *keys = palloc(Max(push->nkeys, 1) * sizeof(int64));
	uint32		m = 0;

	for (uint32 i = 0; i < push->nkeys; i++)
	{
		const int64 v = push->keys != NULL ? push->keys[i] : (int64) d->col[k][push->rows[i]];

		if (v >= tlo && v <= thi)
			keys[m++] = v;
	}
	push->keys = keys;
	push->nkeys = m;
	push->lo = Max(push->lo, tlo);
	push->hi = Min(push->hi, thi);
	push->empty |= push->kind != SSP_NONE && push->lo > push->hi;
}

/* att = ANY(the keys): the point directory and the marks of a part read the rows of these keys only; an empty list reads no row */
static void
in_key(Relation index, AttrNumber att, Oid typid, Oid opno, const SiftStarDim *d, int k, const SiftStarPush *push, ScanKey key)
{
	Datum	   *vals = palloc(Max(push->nkeys, 1) * sizeof(Datum));
	int16		len;
	bool		byval;
	char		align;

	for (uint32 i = 0; i < push->nkeys; i++)
		vals[i] = push_datum(d, k, typid, push, i);
	get_typlenbyvalalign(typid, &len, &byval, &align);
	ScanKeyEntryInitialize(key, SK_SEARCHARRAY, att, BTEqualStrategyNumber, typid, index->rd_indcollation[att - 1], get_opcode(opno),
						   PointerGetDatum(construct_array(vals, (int) push->nkeys, typid, len, byval, align)));
}

/* A key of the dimension whose values the scan keys of the fact column can hold: an integer the zones order, a string of text, the bytes of a fixed-length type */
static bool
pushable_type(const SiftStarDim *d, int k, Oid typid)
{
	if (d->shape.kcls[k] == SSC_INT)
		return int_key_type(typid);
	return d->shape.kcls[k] == SSC_STR && (sift_agg_type_native(typid) || get_typlen(typid) > 0);
}

/* A dimension that holds no key joins no fact row: an integer key a range no value is in, which the zones of every granule rule out; any other an empty IN list */
static SiftStarPush
empty_push(SiftStarPush push, bool is_int)
{
	if (!push.empty)
		return push;
	return is_int ? (SiftStarPush) {.kind = SSP_RANGE,.lo = 1,.hi = 0,.empty = true} : (SiftStarPush) {.kind = SSP_EXACT,.empty = true};
}

bool
sift_agg_star_push_keys(const SiftAggXDim *xd, const SiftStarDim *d, int k, Relation index, uint32 in_max, ScanKey out, int *n)
{
	const AttrNumber att = (AttrNumber) xd->fatt[k];
	const Oid	typid = xd->ftype[k];
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	SiftStarPush push = sift_star_push(d, k);
	const Oid	family = att >= 1 && att <= index->rd_index->indnatts ? index->rd_opfamily[att - 1] : InvalidOid;
	const Oid	eq = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTEqualStrategyNumber) : InvalidOid,
				ge = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTGreaterEqualStrategyNumber) : InvalidOid,
				le = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTLessEqualStrategyNumber) : InvalidOid;
	bool		bounds,
				in;

	if ((typid != xd->ktype[k] && !(int_key_type(typid) && int_key_type(xd->ktype[k]))) || !pushable_type(d, k, typid))
		return false;
	if (is_int)
		fit_int_push(d, k, typid, &push);
	push = empty_push(push, is_int);
	bounds = is_int && push.kind != SSP_NONE && OidIsValid(ge) && OidIsValid(le);
	in = push.kind == SSP_EXACT && (!is_int || push.nkeys <= in_max) && OidIsValid(eq);
	if (!(bounds || in))
		return false;
	if (bounds)
	{
		bound_key(index, att, typid, BTGreaterEqualStrategyNumber, ge, push.lo, &out[(*n)++]);
		bound_key(index, att, typid, BTLessEqualStrategyNumber, le, push.hi, &out[(*n)++]);
	}
	if (in)
		in_key(index, att, typid, eq, d, k, &push, &out[(*n)++]);
	return true;
}
