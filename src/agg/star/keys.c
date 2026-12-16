/*
 * agg/star/keys.c - the scan keys of the fact index that the keys of a dimension of a star join prove (agg/star/keys.h).
 */
/* check-memory: allow-allocs the keys follow the keys of one dimension, at most SIFT_STAR_EXACT_MAX of them as a list */
#include "postgres.h"
#include "core/int_key.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/datum.h"
#include "agg/star/keys.h"
#include "agg/star/run.h"

/* A column the zones of the index order by the int64 of its value */
static bool
int_key_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static bool
plain_int_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

static void
bound_key(Relation index, AttrNumber att, Oid typid, StrategyNumber strategy, Oid opno, int64 v, ScanKey key)
{
	ScanKeyEntryInitialize(key, 0, att, strategy, typid, index->rd_indcollation[att - 1], get_opcode(opno), sift_int_key_datum(typid, v));
}

/* The value i of the push of key k as a datum of its type: an integer, a string of text or the bytes of a fixed-length type the table copied */
static Datum
push_datum(const SiftStarDim *d, int k, Oid typid, const SiftStarPush *push, uint32 i)
{
	if (d->shape.kcls[k] == SSC_INT)
		return sift_int_key_datum(typid, push->keys[i]);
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
	if (push->kind == SSP_RANGE_LIST)
	{
		int			nr = 0;

		for (int i = 0; i < push->nranges; i++)
		{
			const int64 lo = Max(push->ranges[i].lo, tlo),
						hi = Min(push->ranges[i].hi, thi);

			if (lo <= hi)
				push->ranges[nr++] = (SiftStarRange) {lo, hi};
		}
		push->nranges = nr;
		push->empty |= nr == 0;
		if (nr == 1)
			push->kind = SSP_RANGE;
		push->lo = nr > 0 ? push->ranges[0].lo : 1;
		push->hi = nr > 0 ? push->ranges[nr - 1].hi : 0;
		return;
	}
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
sift_agg_star_fit_raw_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush push, SiftStarPush *out)
{
	const Oid	typid = xd->ftype[k];
	const Oid	ktype = sift_star_period(xd->mode) ? get_range_subtype(xd->ktype[k]) : xd->ktype[k];
	const bool	is_int = d->shape.kcls[k] == SSC_INT;

	if (!OidIsValid(ktype) || (typid != ktype && !(plain_int_type(typid) && plain_int_type(ktype))) || !pushable_type(d, k, typid))
		return false;
	if (is_int)
		fit_int_push(d, k, typid, &push);
	*out = empty_push(push, is_int);
	return out->kind != SSP_NONE;
}

bool
sift_agg_star_fit_push(const SiftAggXDim *xd, const SiftStarDim *d, int k, SiftStarPush *out)
{
	const Oid	typid = xd->ftype[k];
	const Oid	ktype = sift_star_period(xd->mode) ? get_range_subtype(xd->ktype[k]) : xd->ktype[k];

	if (!OidIsValid(ktype) || (typid != ktype && !(plain_int_type(typid) && plain_int_type(ktype))) || !pushable_type(d, k, typid))
		return false;
	return sift_agg_star_fit_raw_push(xd, d, k, sift_star_push(d, k), out);
}

static bool
sift_agg_star_emit_push_keys(const SiftAggXDim *xd, const SiftStarDim *d, int k, const SiftStarPush *push, Relation index, uint32 in_max, ScanKey out, int *n)
{
	const AttrNumber att = (AttrNumber) xd->fatt[k];
	const Oid	typid = xd->ftype[k];
	const bool	is_int = d->shape.kcls[k] == SSC_INT;
	const Oid	family = att >= 1 && att <= index->rd_index->indnatts ? index->rd_opfamily[att - 1] : InvalidOid;
	const Oid	eq = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTEqualStrategyNumber) : InvalidOid,
				ge = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTGreaterEqualStrategyNumber) : InvalidOid,
				le = OidIsValid(family) ? get_opfamily_member(family, typid, typid, BTLessEqualStrategyNumber) : InvalidOid;
	const bool	bounds = is_int && push->kind != SSP_NONE && OidIsValid(ge) && OidIsValid(le),
				in = push->kind == SSP_EXACT && (!is_int || push->nkeys <= in_max) && OidIsValid(eq);

	if (!(bounds || in))
		return false;
	if (bounds)
	{
		bound_key(index, att, typid, BTGreaterEqualStrategyNumber, ge, push->lo, &out[(*n)++]);
		bound_key(index, att, typid, BTLessEqualStrategyNumber, le, push->hi, &out[(*n)++]);
	}
	if (in)
		in_key(index, att, typid, eq, d, k, push, &out[(*n)++]);
	return true;
}

ScanKey
sift_agg_star_scan_keys(SiftAggStarRun *r, Relation index, ScanKey keys, int nkeys, uint32 in_max, int *n)
{
	int			att[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const int	np = sift_agg_star_attr_pushes(r, att, xdim, dim, key, push);
	ScanKey		out = palloc(Max((Size) nkeys + 3 * (Size) np, 1) * sizeof(ScanKeyData));
	Bitmapset  *filtered = NULL;

	if (nkeys > 0)
		memcpy(out, keys, nkeys * sizeof(ScanKeyData));
	*n = nkeys;
	for (int i = 0; i < np; i++)
		if (sift_agg_star_emit_push_keys(xdim[i], dim[i], key[i], &push[i], index, in_max, out, n))
			filtered = bms_add_member(filtered, att[i]);
	sift_agg_star_set_key_filters(r, (uint32) bms_num_members(filtered));
	return out;
}
