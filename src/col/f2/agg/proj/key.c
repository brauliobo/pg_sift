/*
 * col/f2/agg/proj/key.c - the keys of a statement's index scan as the predicates a projection tests its cells for (col/f2/agg/proj/pred.h). A key that cannot be tested on cells exactly (a null
 * test, a pattern, a text ordered by a collation that is not bytewise, a date against a timestamp, a numeric the scaled integer cannot hold) makes the statement read the base.
 */
#include "postgres.h"

#include <math.h>

#include "access/skey.h"
#include "access/stratnum.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "access/genam.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/pg_locale.h"
#include "utils/uuid.h"

#include "core/float4.h"
#include "core/store/table_qual.h"
#include "col/f2/agg/proj/key.h"
#include "col/am.h"
#include "col/am/preds.h"

typedef enum KeyClass
{
	KC_NONE = 0,
	KC_INT,
	KC_FLOAT,
	KC_NUMERIC,
	KC_TEXT,
	KC_BYTEA,
	KC_UUID
} KeyClass;

static bool
integer_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
float_type(Oid t)
{
	return t == FLOAT4OID || t == FLOAT8OID;
}

static bool
text_type(Oid t)
{
	return t == TEXTOID || t == VARCHAROID;
}

static KeyClass
class_of(Oid att, Oid arg)
{
	if (integer_type(att) && integer_type(arg))
		return KC_INT;
	if (float_type(att) && float_type(arg))
		return KC_FLOAT;
	if (att != arg)
		return text_type(att) && text_type(arg) ? KC_TEXT : KC_NONE;
	switch (att)
	{
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case BOOLOID:
			return KC_INT;
		case NUMERICOID:
			return KC_NUMERIC;
		case TEXTOID:
		case VARCHAROID:
			return KC_TEXT;
		case BYTEAOID:
			return KC_BYTEA;
		case UUIDOID:
			return KC_UUID;
		default:
			return KC_NONE;
	}
}

static bool
sift_agg_proj_collation_bytewise(Oid collid)
{
	return OidIsValid(collid) && sift_collate_is_c(collid);
}

bool
sift_proj_type_supported(Oid typid, Oid collid, bool ordered)
{
	switch (typid)
	{
		case TEXTOID:
		case VARCHAROID:
			return ordered ? sift_agg_proj_collation_bytewise(collid) : OidIsValid(collid) && get_collation_isdeterministic(collid);
		case BPCHAROID:
			return false;
		default:
			return true;
	}
}

static int64
int_value(Oid type, Datum d)
{
	switch (type)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		case BOOLOID:
			return DatumGetBool(d) ? 1 : 0;
		default:
			return DatumGetInt64(d);
	}
}

static double
float_value(Oid type, Datum d)
{
	return type == FLOAT4OID ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
}

static SiftCellKind
cell_kind_of(KeyClass kc)
{
	switch (kc)
	{
		case KC_FLOAT:
			return SIFT_CELL_F8;
		case KC_TEXT:
		case KC_UUID:
		case KC_BYTEA:
			return SIFT_CELL_STR;
		default:
			return SIFT_CELL_INT;
	}
}

static SiftProjConst
bytes_value(KeyClass kc, Datum d)
{
	if (kc == KC_UUID)
		return (SiftProjConst) {.s = (const char *) DatumGetUUIDP(d),.len = UUID_LEN};
	else
	{
		struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

		return (SiftProjConst) {.s = VARDATA_ANY(t),.len = VARSIZE_ANY_EXHDR(t)};
	}
}

static bool
list_of(KeyClass kc, int scale, Oid elemtype, Datum array, SiftProjConst *vals, int *n)
{
	ArrayType  *arr = DatumGetArrayTypeP(array);
	Datum	   *el;
	bool	   *nl;
	int			cnt;

	sift_store_deconstruct_array(arr, elemtype, &el, &nl, &cnt);
	*n = 0;
	for (int j = 0; j < cnt; j++)
	{
		int64		down,
					up;

		if (nl[j])
			continue;
		if (kc == KC_NUMERIC)
		{
			if (!sift_col_numeric_key_fits(scale, el[j]))
				return false;
			down = sift_col_numeric_key(scale, el[j], SIFT_COL_ROUND_DOWN);
			up = sift_col_numeric_key(scale, el[j], SIFT_COL_ROUND_UP);
			if (down == up)
				vals[(*n)++] = (SiftProjConst) {.i = down};
		}
		else if (kc == KC_INT)
			vals[(*n)++] = (SiftProjConst) {.i = int_value(elemtype, el[j])};
		else if (kc == KC_FLOAT)
		{
			double		v = float_value(elemtype, el[j]);

			if (isnan(v))
				return false;
			vals[(*n)++] = (SiftProjConst) {.f = v};
		}
		else
			vals[(*n)++] = bytes_value(kc, el[j]);
	}
	return true;
}

/* A scalar comparison of a numeric column: x > c is key > floor(c), x >= c key >= ceil(c), x < c key < ceil(c), x <= c key <= floor(c), x = c needs a constant of at most the scale's digits */
static bool
numeric_scalar(int scale, StrategyNumber st, Datum d, SiftProjPred *p, SiftProjConst *k)
{
	int64		down,
				up;

	if (!sift_col_numeric_key_fits(scale, d))
		return false;
	down = sift_col_numeric_key(scale, d, SIFT_COL_ROUND_DOWN);
	up = sift_col_numeric_key(scale, d, SIFT_COL_ROUND_UP);
	if (st == BTEqualStrategyNumber && down != up)
	{
		p->op = SPO_IN;
		p->nvals = 0;
		return true;
	}
	k->i = (st == BTGreaterStrategyNumber || st == BTLessEqualStrategyNumber || st == BTEqualStrategyNumber) ? down : up;
	return true;
}

bool
sift_agg_proj_pred_of_key(const SiftF2Store *store, TupleDesc td, const ScanKeyData *sk, SiftProjPred *out, MemoryContext cx)
{
	Oid			att = TupleDescAttr(td, sk->sk_attno - 1)->atttypid;
	bool		array = (sk->sk_flags & SK_SEARCHARRAY) != 0;
	int			leaf = store->att_first[sk->sk_attno];
	Oid			arg = OidIsValid(sk->sk_subtype) ? sk->sk_subtype : att;
	KeyClass	kc;
	SiftCellKind ck;
	StrategyNumber st = sk->sk_strategy;
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftProjConst *vals;
	bool		ok = false;

	if ((sk->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0 && leaf >= 0)
	{
		*out = (SiftProjPred) {.leaf = (int16) leaf,.op = (sk->sk_flags & SK_SEARCHNULL) != 0 ? SPO_IS_NULL : SPO_IS_NOT_NULL};
		MemoryContextSwitchTo(old);
		return true;
	}
	if ((sk->sk_flags & ~SK_SEARCHARRAY) != 0 || st < BTLessStrategyNumber || (st > BTGreaterStrategyNumber && st != COL_STRAT_NE) || (array && st != BTEqualStrategyNumber) || leaf < 0)
		goto done;
	if (array)
		arg = ARR_ELEMTYPE(DatumGetArrayTypeP(sk->sk_argument));
	kc = class_of(att, arg);
	ck = cell_kind_of(kc);
	if ((kc == KC_BYTEA && !store->headerless) || kc == KC_NONE || store->kinds[leaf] != ck)
		goto done;
	if (kc == KC_TEXT && !(OidIsValid(sk->sk_collation) && get_collation_isdeterministic(sk->sk_collation)))
		goto done;
	if (kc == KC_NUMERIC && st == COL_STRAT_NE)
		goto done;
	if (kc == KC_TEXT && st != BTEqualStrategyNumber && st != COL_STRAT_NE && !sift_agg_proj_collation_bytewise(sk->sk_collation))
		goto done;
	vals = palloc(Max(array ? ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP(sk->sk_argument)), ARR_DIMS(DatumGetArrayTypeP(sk->sk_argument))) : 1, 1) * sizeof(SiftProjConst));
	*out = (SiftProjPred) {.leaf = (int16) leaf,.op = array ? SPO_IN : (uint8) (st - BTLessStrategyNumber),.kind = ck,.nvals = 1,.vals = vals};
	if (array)
		ok = list_of(kc, store->scales[leaf], arg, sk->sk_argument, vals, &out->nvals);
	else if (kc == KC_NUMERIC)
		ok = numeric_scalar(store->scales[leaf], st, sk->sk_argument, out, &vals[0]);
	else if (kc == KC_FLOAT)
	{
		vals[0] = (SiftProjConst) {.f = float_value(arg, sk->sk_argument)};
		ok = true;
	}
	else
	{
		vals[0] = kc == KC_INT ? (SiftProjConst) {.i = int_value(arg, sk->sk_argument)} : bytes_value(kc, sk->sk_argument);
		ok = true;
	}
done:
	MemoryContextSwitchTo(old);
	return ok;
}

bool
sift_agg_proj_preds_of_keys(const SiftF2Store *store, TupleDesc td, const ScanKeyData *keys, int nkeys, SiftProjPred **out, MemoryContext cx)
{
	*out = MemoryContextAlloc(cx, Max(nkeys, 1) * sizeof(SiftProjPred));
	for (int i = 0; i < nkeys; i++)
		if (!sift_agg_proj_pred_of_key(store, td, &keys[i], &(*out)[i], cx))
			return false;
	return true;
}
