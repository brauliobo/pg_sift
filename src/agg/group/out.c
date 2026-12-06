/*
 * agg/group/out.c - the groups of Sift Aggregate as the Datums of the plan: the numeric of a scaled 128-bit integer, the key columns of a slot, and the value of each aggregate from its state.
 */
#include "postgres.h"

#include <math.h>

#include "libpq/pqformat.h"
#include "utils/builtins.h"
#include "utils/float.h"
#include "utils/numeric.h"

#include "agg/ht/ht.h"
#include "agg/ht/state.h"
#include "agg/group/int.h"
#include "agg/gen/gen.h"
#include "agg/group/nan.h"
#include "agg/engine.h"
#include "agg/argext/argext.h"
#include "agg/datum.h"


/* sum and avg of a float: PostgreSQL's float8 sum raises the overflow of finite numbers, and the bins of a group hold at most SIFT_AGG_FSUM_MAX_ROWS; the sum of avg starts from +0.0 (float8_accum) */
static Datum
sum_f64_datum(const SiftAggCall *a, const AggAcc *acc, bool *isnull)
{
	const int64 n = sift_agg_exact_float ? acc->n : fsum_count(acc);
	const double sum = sift_agg_exact_float ? acc_f64(acc) : fsum_value(acc);

	*isnull = n == 0;
	if (n == 0)
		return (Datum) 0;
	if ((uint64) n >= SIFT_AGG_FSUM_MAX_ROWS && !sift_agg_exact_float)
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("float8 sum over more than %lld rows", (long long) SIFT_AGG_FSUM_MAX_ROWS)));
	if (sift_agg_kind_base(a->kind) == SAGG_SUM && a->arg.typid == FLOAT4OID)
		return DirectFunctionCall1(dtof, Float8GetDatum(sum));
	return Float8GetDatum(sift_agg_kind_base(a->kind) == SAGG_SUM ? sum : (sum + 0.0) / (double) n);
}

/* the numeric of the n decimal digits rev (least significant first, at least scale + 1 of them): scale of them are after the point */
static Datum
numeric_of_digits(const char *rev, int n, bool neg, int scale)
{
	char		out[96];
	int			o = 0;

	if (neg)
		out[o++] = '-';
	for (int i = n - 1; i >= 0; i--)
	{
		out[o++] = rev[i];
		if (i == scale && scale > 0)
			out[o++] = '.';
	}
	out[o] = '\0';
	return DirectFunctionCall3(numeric_in, CStringGetDatum(out), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

/* the numeric of the 192-bit sum of a AGGA_SUM_WIDE state: the 128-bit path when it fits, else its decimal digits */
static Datum
wide_numeric(const AggAcc *acc, int scale)
{
	const bool	neg = acc->aux < 0;
	uint64		m[3] = {acc->v0, (uint64) acc->v1, (uint64) acc->aux};
	char		rev[72];
	int			n = 0;

	if (acc_wide_fits_i128(acc))
		return sift_agg_scaled_numeric(acc_i128(acc), scale);
	if (neg)
	{
		m[0] = -m[0];
		m[1] = ~m[1] + (m[0] == 0);
		m[2] = ~m[2] + (m[0] == 0 && m[1] == 0);
	}
	do
	{
		unsigned __int128 rem = 0;

		for (int i = 2; i >= 0; i--)
		{
			const unsigned __int128 cur = (rem << 64) | m[i];

			m[i] = (uint64) (cur / 10);
			rem = cur % 10;
		}
		rev[n++] = '0' + (int) rem;
	} while ((m[0] | m[1] | m[2]) != 0 || n <= scale);
	return numeric_of_digits(rev, n, neg, scale);
}

static Datum
wide_sum_datum(const SiftAggCall *a, const AggAcc *acc, bool *isnull)
{
	if (acc_wide_is_nan(acc))
		return sift_agg_numeric_nan();
	*isnull = acc->n == 0;
	if (acc->n == 0)
		return (Datum) 0;
	if (sift_agg_kind_base(a->kind) == SAGG_AVG)
		return DirectFunctionCall2(numeric_div, wide_numeric(acc, a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n)));
	return wide_numeric(acc, a->arg.scale);
}

/* The digits of PostgreSQL's numeric straight from the 128-bit integer (agg/acc.h), through its wire format. */
Datum
sift_agg_scaled_numeric(SiftI128 v, int scale)
{
	int16		digits[AGG_NUMERIC_MAX_DIGITS];
	char		data[(4 + AGG_NUMERIC_MAX_DIGITS) * sizeof(uint16)];
	StringInfoData wire = {.data = data, .maxlen = sizeof(data)};
	bool		neg;
	int			weight,
				nd = sift_agg_i128_digits(v, scale, &neg, digits, &weight);

	if (nd < 0)
	{
		const unsigned __int128 raw = ((unsigned __int128) (uint64) v.hi << 64) | v.lo;
		const unsigned __int128 mag = neg ? -raw : raw;
		const uint64 words[] = {(uint64) mag, (uint64) (mag >> 64)};

		return sift_agg_numeric_from_words(words, lengthof(words), neg, scale);
	}
	pq_writeint16(&wire, nd);
	pq_writeint16(&wire, weight);
	pq_writeint16(&wire, neg ? AGG_NUMERIC_SIGN_NEG : 0);
	pq_writeint16(&wire, scale);
	for (int i = 0; i < nd; i++)
		pq_writeint16(&wire, digits[i]);
	return DirectFunctionCall3(numeric_recv, PointerGetDatum(&wire), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

Datum
sift_agg_i128_numeric(SiftI128 v)
{
	return sift_agg_scaled_numeric(v, 0);
}

Datum
group_int_datum(Oid typid, int64 x)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) x);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) x);
		case BOOLOID:
			return BoolGetDatum(x != 0);
		case NUMERICOID:
			return NumericGetDatum(int64_to_numeric(x));
		default:
			return Int64GetDatum(x);
	}
}

static Datum
grouping_datum(const SiftAggFunc *f, uint32 mask)
{
	int32		v = 0;

	for (int i = 0; i < f->nargs; i++)
		v = (v << 1) | !((mask >> f->key[i]) & 1);
	return Int32GetDatum(v);
}

Datum
group_agg_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, uint32 mask, bool *isnull)
{
	const SiftAggSpec *spec = g->spec;

	*isnull = false;
	if (group_is_gen(a))
		return agg_gen_datum(g->gen, (int) (a - spec->agg), (AggAcc *) acc, isnull);
	if (group_is_ext(a))
		return group_ext_datum(g, a, acc, isnull);
	switch (a->kind)
	{
		case SAGG_GROUPING:
			return grouping_datum(&spec->func[a->arg.attno], mask);
		case SAGG_COUNT_STAR:
			return Int64GetDatum(acc->n);
		case SAGG_COUNT:
			return Int64GetDatum(acc_count(a, acc));
		case SAGG_ARG_MAX:
		case SAGG_ARG_MIN:
			*isnull = acc->n == 0 || acc->aux != 0;
			return *isnull ? (Datum) 0 : group_int_datum(a->arg.typid, acc->v1);
		case SAGG_COUNT_DISTINCT:
			return Int64GetDatum(acc_count(a, acc));
		case SAGG_SUM:
		case SAGG_AVG:
		case SAGG_SUM_DISTINCT:
		case SAGG_AVG_DISTINCT:
			if (sift_agg_class(a->arg.typid) == SAGG_C_F64)
				return sum_f64_datum(a, acc, isnull);
			if (group_sum_wide(a))
				return wide_sum_datum(a, acc, isnull);
			if (acc_is_nan(a, acc))
				return sift_agg_numeric_nan();
			*isnull = acc->n == 0;
			if (acc->n == 0)
				return (Datum) 0;
			if (sift_agg_kind_base(a->kind) == SAGG_AVG)
				return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n)));
			if (a->restype == INT8OID)
			{
				const SiftI128 s = acc_i128(acc);

				if ((s.hi == 0 && (int64) s.lo >= 0) || (s.hi == -1 && (int64) s.lo < 0))
					return Int64GetDatum((int64) s.lo);
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
			}
			return sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale);
		default:
			if (acc_is_nan(a, acc))
				return sift_agg_numeric_nan();
			*isnull = acc->n == 0;
			if (acc->n == 0)
				return (Datum) 0;
			if (a->arg.typid == FLOAT4OID)
				return Float4GetDatum((float4) acc_f64(acc));
			if (a->arg.typid == FLOAT8OID)
				return Float8GetDatum(acc_f64(acc));
			if (a->arg.typid == NUMERICOID)
				return sift_agg_scaled_numeric((SiftI128) {.lo = acc->v0,.hi = (int64) acc->v0 < 0 ? -1 : 0}, a->arg.scale);
			return group_int_datum(a->arg.typid, (int64) acc->v0);
	}
}

/* under sift.agg_exact_float a sum raises as it folds, as float8pl does */
bool
group_call_may_overflow(const SiftAggCall *a)
{
	return sift_agg_folds_overflow(a) && (group_is_ext(a) || !sift_agg_exact_float);
}

static bool
state_may_overflow(const SiftAggCall *a, const AggAcc *acc)
{
	if (!group_call_may_overflow(a))
		return false;
	if (group_is_ext(a))
		return sift_mom_may_overflow((const SiftMom *) acc);
	return fsum_may_overflow(acc, a->arg.typid == FLOAT4OID && sift_agg_kind_base(a->kind) == SAGG_SUM);
}

bool
group_acc_may_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc)
{
	for (int j = 0; j < g->spec->naggs; j++)
		if (state_may_overflow(&g->spec->agg[j], &acc[j]))
			return true;
	return false;
}

bool
group_raise_overflow(const SiftAggGroup *g, uint32 mask, const AggAcc *acc)
{
	bool		isnull;

	for (int j = 0; j < g->spec->naggs; j++)
		if (state_may_overflow(&g->spec->agg[j], &acc[j]))
			(void) group_agg_datum(g, &g->spec->agg[j], &acc[j], mask, &isnull);
	return false;
}

bool
group_ht_any(const SiftAggGroup *g, uint32 mask, const SiftSaltedHT *ht, GroupAccFn fn)
{
	const SiftAggSlot64 *s;

	SIFT_HT_FOREACH(ht, s)
		if (fn(g, mask, (const AggAcc *) sift_ht_ext(ht, s)))
			return true;
	return false;
}

static void
raw_key_datums(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, Datum *values, bool *isnull, uint32 want)
{
	const SiftAggSpec *spec = g->spec;

	if (set->packed)
	{
		for (int i = 0; i < set->nk; i++)
		{
			int64		x = 0;
			const int	k = set->kidx[i];

			if (!((want >> k) & 1))
				continue;
			isnull[k] = !sift_pack_get(&set->pack, &s->key, i, &x);
			values[k] = isnull[k] ? (Datum) 0 : group_int_datum(spec->key[k].typid, x);
		}
		return;
	}
	if (!set->wide)
	{
		isnull[set->kidx[0]] = s->key.i64[1] != 0;
		values[set->kidx[0]] = isnull[set->kidx[0]] ? (Datum) 0 : group_int_datum(spec->key[set->kidx[0]].typid, s->key.i64[0]);
		return;
	}
	{
		uint32		len;
		const uint8 *p = sift_ht_wide_key(ht, s, &len);

		for (int i = 0; i < set->nk; i++)
		{
			const int	k = set->kidx[i];

			isnull[k] = (s->key.wide.key_nulls >> i) & 1;
			if (((want >> k) & 1) && isnull[k])
				values[k] = (Datum) 0;
			if (isnull[k])
				continue;
			if (sift_agg_class(spec->key[k].typid) == SAGG_C_TEXT)
			{
				uint32		n;

				memcpy(&n, p, sizeof(n));
				if ((want >> k) & 1)
					values[k] = PointerGetDatum(cstring_to_text_with_len((const char *) p + sizeof(n), n));
				p += sizeof(n) + n;
			}
			else
			{
				int64		x;

				memcpy(&x, p, sizeof(x));
				if ((want >> k) & 1)
					values[k] = group_int_datum(spec->key[k].typid, x);
				p += sizeof(x);
			}
		}
	}
}

void
group_key_datums(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, Datum *values, bool *isnull, uint32 want)
{
	raw_key_datums(g, set, ht, s, values, isnull, want);
	if (g->gkeys != NULL)
		sift_agg_genkeys_resolve(g->gkeys, values, isnull, want);
}
