/*
 * col/am/preds.c - the predicates of a scan (the clauses of the index qual, for the scan of either format): the clauses of the index qual as scan predicates
 * keys, times, operators, LIKE, numerics
 * what the segments are asked for
 */
/* check-memory: allow-allocs every array here follows the keys, predicates, slots or constants of one plan or query, not the rows of the table */
#include "postgres.h"
#include <math.h>
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "nodes/makefuncs.h"
#include "nodes/miscnodes.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/like/simd.h"
#include "core/hash.h"
#include "core/float4.h"

/* The constant of a key as a predicate value of the leaf: the key's own type is an integer, date, timestamp, boolean, float, text, char(n) or uuid (numeric: numeric_preds) */
void
key_value(Oid argtype, int32 typmod, Datum d, SiftColValue *v)
{
	*v = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
	switch (argtype)
	{
		case INT2OID:
			v->v.i = DatumGetInt16(d);
			break;
		case INT4OID:
		case DATEOID:
			v->v.i = DatumGetInt32(d);
			break;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			v->v.i = DatumGetInt64(d);
			break;
		case BOOLOID:
			v->v.i = DatumGetBool(d);
			break;
		case FLOAT4OID:
			v->v.f = sift_f4_datum_wide(d);
			break;
		case FLOAT8OID:
			v->v.f = DatumGetFloat8(d);
			break;
		case TEXTOID:
		case VARCHAROID:
		case BYTEAOID:
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));

				v->v.s = VARDATA_ANY(t);
				v->len = VARSIZE_ANY_EXHDR(t);
			}
			break;
		case BPCHAROID:
			{
				/* the leaf holds the value padded with blanks to its length in characters; trailing blanks of the constant are not part of its value */
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
				const char *s = VARDATA_ANY(t);
				int			len = VARSIZE_ANY_EXHDR(t),
							pad;

				while (len > 0 && s[len - 1] == ' ')
					len--;
				pad = typmod - VARHDRSZ - pg_mbstrlen_with_len(s, len);
				if (pad > 0)
				{
					char	   *buf = palloc(len + pad);

					memcpy(buf, s, len);
					memset(buf + len, ' ', pad);
					s = buf;
					len += pad;
				}
				v->v.s = s;
				v->len = len;
			}
			break;
		case UUIDOID:
			v->v.s = (const char *) DatumGetUUIDP(d);
			v->len = UUID_LEN;
			break;
		default:
			SIFT_INVARIANT(false, "sift_col: no scan on a key of type %u", argtype);
	}
}

bool
xtime_pair(Oid coltype, Oid argtype)
{
	return coltype != argtype && (coltype == DATEOID || coltype == TIMESTAMPOID || coltype == TIMESTAMPTZOID) &&
		(argtype == DATEOID || argtype == TIMESTAMPOID || argtype == TIMESTAMPTZOID);
}

/* The midnight of a date as a timestamp (timestamptz: in the session's zone); past the range of timestamps, the infinity on that side, as PostgreSQL compares them */
static int64
date_midnight(Oid totype, DateADT x)
{
	int			overflow = 0;

	return totype == TIMESTAMPOID ? sift_date_to_ts(x, &overflow) : sift_date_to_tz(x, &overflow);
}

/* The bound of a constant between floor and floor + 1 (exact: at floor) as a bound of the integers: c < k is c < floor + 1, c <= k is c <= floor, c > k is c > floor, c >= k is c >= floor + 1 */
static int
int_bound(int64 floor, bool exact, int *strat, int64 *v)
{
	if (!exact && *strat == BTEqualStrategyNumber)
		return 3;
	*v = floor + (!exact && (*strat == BTLessStrategyNumber || *strat == BTGreaterEqualStrategyNumber));
	return 1;
}

/*
 * The constant of a key whose type is another of date, timestamp and timestamptz than the column's, as a bound of the column itself. PostgreSQL compares a date as its midnight
 * (in the session's zone against a timestamptz), so a date column against a timestamp t is the days whose midnight is at most t; a date past the range of timestamps is above (below)
 * every finite timestamp and below (above) the infinity. A timestamptz column against a timestamp t is t in the session's zone; a timestamp column against a timestamptz has no exact
 * bound (the zone's shifts). 0: the key is not of that kind (key_value reads it), 1: *strat and *v are the bound, 2: not exact here, 3: no row can satisfy it.
 */
int
xtime_bound(Oid coltype, Oid argtype, Datum d, int *strat, int64 *v)
{
	if (!xtime_pair(coltype, argtype))
		return 0;
	if (coltype == DATEOID)
	{
		int64		t = DatumGetInt64(d);
		int64		day;

		if (TIMESTAMP_NOT_FINITE(t))
			return int_bound(t == PG_INT64_MIN ? DATEVAL_NOBEGIN : DATEVAL_NOEND, true, strat, v);
		if (argtype == TIMESTAMPOID)
			day = t / USECS_PER_DAY - (t % USECS_PER_DAY < 0);
		else
		{
			day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, d));
			if (!IS_VALID_DATE(day - 1) || !IS_VALID_DATE(day + 1))
				return 2;
			day -= date_midnight(TIMESTAMPTZOID, day) > t;
		}
		return int_bound(day, date_midnight(argtype, day) == t, strat, v);
	}
	else if (argtype != DATEOID)
	{
		int			overflow = 0;

		if (coltype == TIMESTAMPOID)
			return 2;
		*v = sift_ts_to_tz(DatumGetTimestamp(d), &overflow);
		return overflow == 0 ? 1 : 2;
	}
	else
	{
		DateADT		x = DatumGetDateADT(d);
		int64		t = date_midnight(coltype, x);

		if (DATE_NOT_FINITE(x) || !TIMESTAMP_NOT_FINITE(t))
			return int_bound(t, true, strat, v);
		return int_bound(t == PG_INT64_MAX ? PG_INT64_MAX - 1 : PG_INT64_MIN, false, strat, v);
	}
}

/* A key the leaf cannot test exactly (a NaN, a numeric out of the range of the leaf): IS NOT NULL keeps every row it could match and the heap scan decides */
static void
key_any(SiftColPred *p, ColKeys *k)
{
	p->op = SIFT_COLOP_NOTNULL;
	p->nvals = 0;
	p->vals = NULL;
	k->recheck = true;
}

#define COL_STRAT_RANGE_FIRST	10

#define COL_STRAT_RANGE_LAST	18

#define COL_STRAT_NET_FIRST		21

#define COL_STRAT_NET_LAST		25

const Var *
sift_col_or_consts(const Node *q, Oid *opno, Datum **vals, int *nvals)
{
	const List *args = IsA(q, OpExpr) ? ((const OpExpr *) q)->args : IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr ? ((const ScalarArrayOpExpr *) q)->args : NIL;
	const bool	flip = IsA(q, OpExpr) && list_length(args) == 2 && IsA(linitial(args), Const);
	const Var  *v = list_length(args) == 2 ? list_nth(args, flip) : NULL;
	const Const *c = v != NULL ? list_nth(args, !flip) : NULL;
	bool	   *nulls;
	int16		len;
	bool		byval;
	char		align;
	int			n = 0;

	if (v == NULL || !IsA(v, Var) || !IsA(c, Const) || c->constisnull)
		return NULL;
	if (IsA(q, OpExpr))
	{
		*opno = flip ? get_commutator(((const OpExpr *) q)->opno) : ((const OpExpr *) q)->opno;
		*vals = palloc_object(Datum);
		**vals = c->constvalue;
		*nvals = 1;
		return v;
	}
	*opno = ((const ScalarArrayOpExpr *) q)->opno;
	get_typlenbyvalalign(ARR_ELEMTYPE(DatumGetArrayTypeP(c->constvalue)), &len, &byval, &align);
	deconstruct_array(DatumGetArrayTypeP(c->constvalue), ARR_ELEMTYPE(DatumGetArrayTypeP(c->constvalue)), len, byval, align, vals, &nulls, nvals);
	for (int i = 0; i < *nvals; i++)
		if (!nulls[i])
			(*vals)[n++] = (*vals)[i];
	*nvals = n;
	return v;
}

int
sift_col_shape_op(const SiftColDef *def, StrategyNumber s)
{
	if (s == BTEqualStrategyNumber)
		return sift_col_def_shape(def) == SIFT_COL_SHAPE_RANGE ? SIFT_COLW_R_EQ : SIFT_COLW_N_EQ;
	if (s >= COL_STRAT_RANGE_FIRST && s <= COL_STRAT_RANGE_LAST)
		return SIFT_COLW_R_CONTAINS + (int) (s - COL_STRAT_RANGE_FIRST);
	if (s >= COL_STRAT_NET_FIRST && s <= COL_STRAT_NET_LAST)
		return SIFT_COLW_N_SUB + (int) (s - COL_STRAT_NET_FIRST);
	return 0;
}

static SiftColOp
strategy_op(StrategyNumber s)
{
	switch (s)
	{
		case BTLessStrategyNumber:
			return SIFT_COLOP_LT;
		case BTLessEqualStrategyNumber:
			return SIFT_COLOP_LE;
		case BTEqualStrategyNumber:
			return SIFT_COLOP_EQ;
		case BTGreaterEqualStrategyNumber:
			return SIFT_COLOP_GE;
		case BTGreaterStrategyNumber:
			return SIFT_COLOP_GT;
		case COL_STRAT_NE:
			return SIFT_COLOP_NE;
	}
	SIFT_INVARIANT(false, "sift_col: strategy %d is not an operator of the scan", s);
	return 0;
}

int
sift_like_longest_run(const char *pat, int len, char *best)
{
	uint32		n;

	sift_like_parse((const uint8 *) pat, len, (uint8 *) best, &n);
	return n;
}

static int
sift_like_prefix(const char *pat, int len, char *buf, int *rest)
{
	int			n = 0,
				i = 0;

	if (GetDatabaseEncoding() != PG_UTF8 && pg_database_encoding_max_length() > 1)
		return -1;
	while (i < len && pat[i] != '%' && pat[i] != '_')
	{
		if (pat[i] == '\\' && i + 1 >= len)
			return -1;
		i += pat[i] == '\\';
		buf[n++] = pat[i++];
	}
	*rest = i;
	return n;
}

/* the pattern is its literal prefix alone, or the prefix and one final %: the test of the prefix decides it */
static bool
like_prefix_exact(const char *pat, int len, int rest)
{
	return rest == len || (rest == len - 1 && pat[rest] == '%');
}

/*
 * LIKE and ^@ on a text leaf: the literal prefix of the pattern (sift_like_prefix) is a byte prefix test of the leaf, which is exact for 'prefix%', '=' for a pattern with no wildcard and a wider set
 * for any other pattern (the heap scan applies the pattern then). A pattern with no prefix, one that ends in a backslash (an error to LIKE) and, in an encoding where a wildcard byte can be part of a
 * character, any pattern: IS NOT NULL and a recheck.
 */
static void
like_pred(ColKeys *k, SiftColPred *p, SiftColValue *v, bool starts_with, bool infix)
{
	const char *pat = v->v.s;
	const int	len = v->len;
	char	   *buf = palloc(len + 1);
	int			rest = len,
				n = starts_with ? len : sift_like_prefix(pat, len, buf, &rest),
				run;

	if (starts_with)
		memcpy(buf, pat, len);
	if (n < 0)
	{
		key_any(p, k);
		return;
	}
	if (n == 0 && infix && (run = sift_like_longest_run(pat, len, buf)) >= SIFT_LIKE_INFIX_MIN)
	{
		uint32		litlen;

		v->v.s = buf;
		v->len = run;
		p->op = SIFT_COLOP_CONTAINS;
		p->nvals = 1;
		p->vals = v;
		k->recheck |= !(sift_like_parse((const uint8 *) pat, len, (uint8 *) palloc(len + 1), &litlen) == SIFT_LIKE_CONTAINS && litlen == (uint32) run);
		return;
	}
	if (n == 0)
	{
		key_any(p, k);
		return;
	}
	v->v.s = buf;
	v->len = n;
	p->op = !starts_with && rest == len ? SIFT_COLOP_EQ : SIFT_COLOP_PREFIX;
	p->nvals = 1;
	p->vals = v;
	if (!like_prefix_exact(pat, len, rest))
		k->recheck = true;
}

/* the bytes of lit as the literal of a LIKE pattern: each wildcard and backslash escaped */
static char *
like_escaped(const char *lit, int len, const char *before, const char *after)
{
	StringInfoData out;

	initStringInfo(&out);
	appendStringInfoString(&out, before);
	for (int i = 0; i < len; i++)
	{
		if (lit[i] == '%' || lit[i] == '_' || lit[i] == '\\')
			appendStringInfoChar(&out, '\\');
		appendStringInfoChar(&out, lit[i]);
	}
	appendStringInfoString(&out, after);
	return out.data;
}

/* the clause of the rows a scan hands over for a LIKE of a text leaf that like_pred tests by a part of its pattern: that part as a pattern of its own, IS NOT NULL for none; NULL when the leaf decides the clause */
static Expr *
like_handed(const OpExpr *op, bool infix)
{
	const Const *c = lsecond(op->args);
	const char *pat = TextDatumGetCString(c->constvalue);
	const int	len = strlen(pat);
	char	   *buf = palloc(len + 1);
	int			rest = len,
				n = sift_like_prefix(pat, len, buf, &rest),
				run;
	uint32		litlen;
	const char *handed;

	if (n > 0 && like_prefix_exact(pat, len, rest))
		return NULL;
	if (n > 0)
		handed = like_escaped(buf, n, "", "%");
	else if (n == 0 && infix && (run = sift_like_longest_run(pat, len, buf)) >= SIFT_LIKE_INFIX_MIN)
	{
		if (sift_like_parse((const uint8 *) pat, len, (uint8 *) palloc(len + 1), &litlen) == SIFT_LIKE_CONTAINS && litlen == (uint32) run)
			return NULL;
		handed = like_escaped(buf, run, "%", "%");
	}
	else
	{
		NullTest   *nt = makeNode(NullTest);

		nt->arg = linitial(op->args);
		nt->nulltesttype = IS_NOT_NULL;
		nt->location = -1;
		return (Expr *) nt;
	}
	return make_opclause(op->opno, op->opresulttype, false, linitial(op->args),
						 (Expr *) makeConst(c->consttype, c->consttypmod, c->constcollid, -1, CStringGetTextDatum(handed), false, false), op->opcollid, op->inputcollid);
}

Selectivity
sift_col_handed_sel(PlannerInfo *root, const IndexPath *path, bool infix)
{
	const IndexOptInfo *index = path->indexinfo;
	List	   *quals = NIL;

	foreach_node(IndexClause, ic, path->indexclauses)
	{
		foreach_node(RestrictInfo, ri, ic->indexquals)
		{
			const OpExpr *op = (const OpExpr *) ri->clause;
			const bool	like = IsA(op, OpExpr) && list_length(op->args) == 2 && IsA(lsecond(op->args), Const) && !((const Const *) lsecond(op->args))->constisnull &&
				get_op_opfamily_strategy(op->opno, index->opfamily[ic->indexcol]) == COL_STRAT_LIKE;
			Expr	   *handed = like ? like_handed(op, infix) : NULL;

			quals = lappend(quals, handed != NULL ? (Node *) handed : (Node *) ri);
		}
	}
	return quals == NIL ? 1.0 : clauselist_selectivity(root, quals, index->rel->relid, JOIN_INNER, NULL);
}

/* NOT LIKE '%lit%' is the rows that do not hold lit, NOT LIKE 'lit' those that differ from it: the aggregate scan sends no other pattern (agg/qual/qual.c) */
static void
not_like_pred(SiftColPred *p, SiftColValue *v)
{
	const char *pat = v->v.s;
	uint8	   *lit = palloc(v->len + 1);
	uint32		litlen;
	const SiftLikeShape shape = sift_like_parse((const uint8 *) pat, v->len, lit, &litlen);

	SIFT_INVARIANT(shape == SIFT_LIKE_CONTAINS || shape == SIFT_LIKE_EQUAL, "sift_col: a NOT LIKE pattern of the scan is a literal or %%literal%%");
	v->v.s = (const char *) lit;
	v->len = litlen;
	p->op = shape == SIFT_LIKE_CONTAINS ? SIFT_COLOP_NOTCONTAINS : SIFT_COLOP_NE;
	p->nvals = 1;
	p->vals = v;
}

static bool
key_is_float(Oid t)
{
	return t == FLOAT4OID || t == FLOAT8OID;
}

/*
 * A numeric(p <= 18, s) leaf holds the number times 10^s: the constants are scaled as sift_col_numeric_key says, so that the keys that satisfy
 * the predicate are exactly those of the key range. false: no value can satisfy the key. A constant the leaf cannot hold (NaN, or too large to scale) and an
 * array with an operator other than = fall back to IS NOT NULL, and so does = a constant of more digits than s on a leaf whose scale is a domain's: a function of
 * the domain's type returns its numbers unchecked, which the leaf keeps as exceptions (sift_col_numeric_leaf_key), and one may equal it.
 */
static bool
numeric_preds(const SiftColDef *def, const ScanKeyData *key, SiftColPred *p, ColKeys *k)
{
	StrategyNumber st = key->sk_strategy;
	const bool	typmod_held = TupleDescAttr(k->idesc, key->sk_attno - 1)->atttypmod >= 0;

	if (key->sk_flags & SK_SEARCHARRAY)
	{
		ArrayType  *arr = DatumGetArrayTypeP(key->sk_argument);
		int16		len;
		bool		byval;
		char		align;
		Datum	   *el;
		bool	   *nl;
		int			n,
					m = 0;
		SiftColValue *vals;

		Oid			arrtype = ARR_ELEMTYPE(arr);

		if (st != BTEqualStrategyNumber)
		{
			key_any(p, k);
			return true;
		}
		get_typlenbyvalalign(arrtype, &len, &byval, &align);
		deconstruct_array(arr, arrtype, len, byval, align, &el, &nl, &n);
		vals = palloc(Max(n, 1) * sizeof(SiftColValue));
		for (int j = 0; j < n; j++)
		{
			int64		lo;

			if (nl[j])
				continue;
			if (!sift_col_numeric_key_fits(def->scale, el[j]))
			{
				key_any(p, k);
				return true;
			}
			lo = sift_col_numeric_key(def->scale, el[j], SIFT_COL_ROUND_DOWN);
			if (lo != sift_col_numeric_key(def->scale, el[j], SIFT_COL_ROUND_UP))
			{
				if (typmod_held)
					continue;
				key_any(p, k);
				return true;
			}
			vals[m] = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
			vals[m++].v.i = lo;
		}
		if (m == 0)
			return false;
		p->op = SIFT_COLOP_IN;
		p->nvals = m;
		p->vals = vals;
		return true;
	}
	if (!sift_col_numeric_key_fits(def->scale, key->sk_argument))
	{
		key_any(p, k);
		return true;
	}
	{
		SiftColValue *v = palloc(sizeof(SiftColValue));
		int64		down = sift_col_numeric_key(def->scale, key->sk_argument, SIFT_COL_ROUND_DOWN),
					up = sift_col_numeric_key(def->scale, key->sk_argument, SIFT_COL_ROUND_UP);

		*v = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
		/* x > c is key > floor(c), x >= c is key >= ceil(c), x < c is key < ceil(c), x <= c is key <= floor(c); x = c needs a constant of at most s digits */
		if (st == BTEqualStrategyNumber && down != up)
		{
			if (typmod_held)
				return false;
			key_any(p, k);
			return true;
		}
		v->v.i = (st == BTGreaterStrategyNumber || st == BTLessEqualStrategyNumber || st == BTEqualStrategyNumber) ? down : up;
		p->op = strategy_op(st);
		p->nvals = 1;
		p->vals = v;
	}
	return true;
}

bool
sift_col_eq_pred(int leaf, const OpExpr *eq, SiftColPred *p, SiftColValue *v)
{
	const Const *k = lsecond(eq->args);

	if (OidIsValid(eq->inputcollid) && !get_collation_isdeterministic(eq->inputcollid))
		return false;
	key_value(getBaseType(k->consttype), k->consttypmod, k->constvalue, v);
	*p = (SiftColPred) {.col = leaf,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = v,.collid = eq->inputcollid};
	return true;
}

/* The leaf holds the scaled integer of a narrow numeric and the bytes of a text: a wide or imaged numeric, a char without a length and a text of a nondeterministic collation are equal by more than their stored form, so the heap decides */
static bool
leaf_decides(const SiftColDef *def, Oid base, Oid collid)
{
	if (base == NUMERICOID)
		return !sift_col_def_is_wide(def) && def->store == SIFT_COLS_INT;
	if (base == BPCHAROID && (def->flags & SIFT_COLD_LOSSY))
		return false;
	if (base == TEXTOID || base == VARCHAROID || base == BPCHAROID)
		return !OidIsValid(collid) || get_collation_isdeterministic(collid);
	return true;
}

/* are the constants of a leaf compared by their bytes (a text, a uuid) or as integers (the key of an integer-like type, a date, a timestamp)? */
static bool
same_constant(const SiftColDef *def, const SiftColValue *a, const SiftColValue *b)
{
	if (def->type == SIFT_COLT_TEXT || def->type == SIFT_COLT_UUID || def->type == SIFT_COLT_BYTEA)
		return a->len == b->len && memcmp(a->v.s, b->v.s, a->len) == 0;
	return a->v.i == b->v.i;
}

static uint32
constant_hash(const SiftColDef *def, const SiftColValue *v)
{
	if (def->type == SIFT_COLT_TEXT || def->type == SIFT_COLT_UUID || def->type == SIFT_COLT_BYTEA)
		return hash_bytes((const unsigned char *) v->v.s, v->len);
	return (uint32) (sift_fib64((uint64) v->v.i) >> 32);
}

/* cut keeps the constants that by holds too, in its order: a table of the constants of cut, probed with each of by; false when no constant is common. Small lists are compared in a nested loop */
static bool
common_constants(const SiftColDef *def, SiftColPred *cut, const SiftColPred *by)
{
	SiftColValue *kept;
	int m = 0;

	/* check-memory: allow the constants of one predicate, bounded by the query */
	kept = palloc(cut->nvals * sizeof(SiftColValue));
	if ((int64) cut->nvals * by->nvals <= 256)
	{
		for (int a = 0; a < cut->nvals; a++)
			for (int b = 0; b < by->nvals; b++)
				if (same_constant(def, &cut->vals[a], &by->vals[b]))
				{
					kept[m++] = cut->vals[a];
					break;
				}
	}
	else
	{
		uint32 cap = pg_nextpower2_32(Max(32, (uint32) cut->nvals * 2));
		/* check-memory: allow the constants of one predicate, bounded by the query */
		uint32 *ht = palloc0(cap * sizeof(uint32));
		bool *emitted = palloc0((size_t) cut->nvals);

		for (int a = 0; a < cut->nvals; a++)
		{
			uint32 at = constant_hash(def, &cut->vals[a]) & (cap - 1);

			while (ht[at] != 0)
				at = (at + 1) & (cap - 1);
			ht[at] = a + 1;
		}
		for (int b = 0; b < by->nvals; b++)
			for (uint32 at = constant_hash(def, &by->vals[b]) & (cap - 1); ht[at] != 0; at = (at + 1) & (cap - 1))
				emitted[ht[at] - 1] |= same_constant(def, &cut->vals[ht[at] - 1], &by->vals[b]);
		for (int a = 0; a < cut->nvals; a++)
			if (emitted[a])
				kept[m++] = cut->vals[a];
		pfree(ht);
		pfree(emitted);
	}
	if (m == 0 || m == cut->nvals)
	{
		pfree(kept);
		return m > 0;
	}
	cut->nvals = m;
	cut->vals = kept;
	return true;
}

/* Does the integer key of a constant pass a bound (<, <=, >, >=) of its leaf? */
static bool
within_bound(const SiftColPred *bound, int64 v)
{
	const int64 c = bound->vals[0].v.i;

	switch (bound->op)
	{
		case SIFT_COLOP_LT:
			return v < c;
		case SIFT_COLOP_LE:
			return v <= c;
		case SIFT_COLOP_GT:
			return v > c;
		default:
			return v >= c;
	}
}

/* list keeps the constants a bound of its leaf admits; false when none is left */
static bool
bounded_constants(SiftColPred *list, const SiftColPred *bound)
{
	/* check-memory: allow the constants of one predicate, bounded by the query */
	SiftColValue *kept = palloc(list->nvals * sizeof(SiftColValue));
	int			m = 0;

	for (int a = 0; a < list->nvals; a++)
		if (within_bound(bound, list->vals[a].v.i))
			kept[m++] = list->vals[a];
	if (m == 0 || m == list->nvals)
	{
		pfree(kept);
		return m > 0;
	}
	list->nvals = m;
	list->vals = kept;
	return true;
}

/*
 * The IN lists and equalities of one leaf (the keys of a scope or a lookup and a list of the query: the planner keeps them all) are one test of the constants they all hold, inside
 * the bounds of the leaf: each list is cut to them, so that a unit and a buffered row are tested against one constant and not against thousands (6 ms a scan against 0.8, 4,650
 * keys and one), and a zone or a summary that holds a constant of one list and another of the next is ruled out. False when none is left: the keys cannot be satisfied. Only the
 * leaves whose constants the write buffer's lookup compares exactly (sift_col_wbuf_lookup_ok); the bounds only on those compared as integers.
 */
static bool
narrow_lists(int nkeys, ColKeys *k, SiftColPred *preds)
{
	for (int i = 0; i < nkeys; i++)
	{
		SiftColPred *list = &preds[i];
		const SiftColDef *def = list->col >= 0 ? &k->defs[list->col] : NULL;

		if (def == NULL || !sift_col_wbuf_lookup_ok(def, list))
			continue;
		for (int j = 0; j < nkeys; j++)
		{
			const SiftColPred *other = &preds[j];

			if (i == j || other->col != list->col)
				continue;
			if (sift_col_wbuf_lookup_ok(def, other) && !common_constants(def, list, other))
				return false;
			if (sift_col_pred_is_bound(other) && other->nvals == 1 && def->type != SIFT_COLT_TEXT && def->type != SIFT_COLT_UUID && !bounded_constants(list, other))
				return false;
		}
	}
	return true;
}

/* jsonb_exists(document, key): the leaf that keeps the key; a key no leaf keeps leaves the rows to the heap (col -1) */
static bool
key_exists_pred(ColKeys *k, const ScanKeyData *key, SiftColPred *p)
{
	text	   *name;

	if (key->sk_flags & SK_ISNULL)
		return false;
	name = DatumGetTextPP(key->sk_argument);
	*p = (SiftColPred) {.col = k->key_leaf == NULL ? -1 : k->key_leaf(k->key_leaf_arg, key->sk_attno, VARDATA_ANY(name), VARSIZE_ANY_EXHDR(name)),.op = SIFT_COLOP_KEY_EXISTS};
	k->recheck |= p->col < 0;
	return true;
}

/* IS [NOT] NULL on a jsonb column is a test of the document, which only its "<column>#present" leaf holds; an index with none (a column that cannot be NULL, an index built before the leaf) leaves it to the heap (col -1) */
static void
json_null_pred(ColKeys *k, const ScanKeyData *key, SiftColPred *p)
{
	int			leaf = -1;

	for (int i = k->first[key->sk_attno]; i < k->ndefs && k->defs[i].attno == key->sk_attno && leaf < 0; i++)
		if (sift_col_def_is_present(&k->defs[i]))
			leaf = i;
	*p = (SiftColPred) {.col = leaf,.op = (key->sk_flags & SK_SEARCHNULL) ? SIFT_COLOP_ISNULL : SIFT_COLOP_NOTNULL};
	k->recheck |= leaf < 0;
}

static const TypeCacheEntry *
key_base_type(Oid type, int32 *typmod)
{
	const TypeCacheEntry *entry = lookup_type_cache(type, TYPECACHE_DOMAIN_BASE_INFO);

	if (!OidIsValid(entry->domainBaseType))
		return entry;
	if (typmod != NULL)
		*typmod = entry->domainBaseTypmod;
	return lookup_type_cache(entry->domainBaseType, 0);
}

/* The predicates of the keys; false when one cannot be satisfied (an operator is strict: a NULL operand matches nothing) */
bool
sift_col_key_preds(const ScanKeyData *keys, int nkeys, ColKeys *k, SiftColPred *preds)
{
	for (int i = 0; i < nkeys; i++)
	{
		const ScanKeyData *key = &keys[i];
		int			leaf = k->first[key->sk_attno];
		Form_pg_attribute att = TupleDescAttr(k->idesc, key->sk_attno - 1);
		int32		typmod = att->atttypmod;
		const TypeCacheEntry *type = key_base_type(att->atttypid, &typmod);
		Oid			coltype = type->type_id;
		Oid			argtype = OidIsValid(key->sk_subtype) && key->sk_subtype != coltype ?
			key_base_type(key->sk_subtype, NULL)->type_id : coltype;
		SiftColPred *p = &preds[i];

		*p = (SiftColPred) {.col = leaf,.collid = k->defs[leaf].store == SIFT_COLS_STR ? key->sk_collation : InvalidOid};
		if (key->sk_strategy == COL_STRAT_JSONB_EXISTS)
		{
			if (!key_exists_pred(k, key, p))
				return false;
			continue;
		}
		if (key->sk_strategy == COL_STRAT_JSONB_TYPE)
		{
			SiftColValue *v = palloc0(sizeof(SiftColValue));

			v->v.i = COL_JSON_TYPE_MASK(DatumGetInt64(key->sk_argument));
			*p = (SiftColPred) {.col = COL_JSON_TYPE_LEAF(DatumGetInt64(key->sk_argument)),.op = SIFT_COLOP_JSON_TYPE,.nvals = 1,.vals = v};
			continue;
		}
		if (key->sk_strategy == COL_STRAT_JSONB_LENGTH)
		{
			const int64 arg = DatumGetInt64(key->sk_argument);
			SiftColValue *v = palloc0(sizeof(SiftColValue));

			v->v.i = COL_JSON_LENGTH_N(arg);
			*p = (SiftColPred) {.col = COL_JSON_LENGTH_LEAF(arg),.op = strategy_op(COL_JSON_LENGTH_STRAT(arg)),.nvals = 1,.vals = v,.exc_pass = true};
			continue;
		}
		if (coltype == JSONBOID && !k->whole_jsonb && k->defs[leaf].path[0] != '\0' && (key->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)))
		{
			json_null_pred(k, key, p);
			continue;
		}
		/* an array without its image: its null bitmap is the cardinality's, and a comparison with an array is the heap's to decide for every array there is */
		if (k->defs[leaf].flags & SIFT_COLD_NOIMAGE)
		{
			p->col = leaf + 1;
			if (!(key->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)))
			{
				key_any(p, k);
				continue;
			}
		}
		if (key->sk_flags & SK_SEARCHNULL)
			p->op = SIFT_COLOP_ISNULL;
		else if (key->sk_flags & SK_SEARCHNOTNULL)
			p->op = SIFT_COLOP_NOTNULL;
		else if (key->sk_flags & SK_ISNULL)
			return false;
		else if ((coltype == BYTEAOID && !k->bare_bytea) || !leaf_decides(&k->defs[leaf], coltype, key->sk_collation))
			key_any(p, k);
		else if (key->sk_strategy == COL_STRAT_NE && sift_col_def_shape(&k->defs[leaf]))
			key_any(p, k);
		else if (sift_col_def_shape(&k->defs[leaf]))
		{
			/* a containment test the lanes decide (an overflow row by PostgreSQL's operator, col/shape.c): the heap needs no second look, but for the host bits of = on an address; an IN list is left to it */
			bool		nul = false;
			SiftColWTest *t = palloc(sizeof(SiftColWTest));
			SiftColValue *v = palloc0(sizeof(SiftColValue));
			int			op;

			if (key->sk_flags & SK_SEARCHARRAY)
			{
				key_any(p, k);
				continue;
			}
			op = sift_col_shape_op(&k->defs[leaf], key->sk_strategy);
			SIFT_INVARIANT(op != 0, "sift_col: strategy %d is not an operator of a range or network column", key->sk_strategy);
			sift_colw_test(&k->defs[leaf], coltype, op, 1, &key->sk_argument, &nul, CurrentMemoryContext, t);
			v->v.s = (const char *) t;
			p->op = SIFT_COLOP_SHAPE;
			p->nvals = 1;
			p->vals = v;
		}
		else if (key->sk_strategy >= COL_STRAT_RANGE_FIRST || (key->sk_strategy == BTEqualStrategyNumber && type->typtype == TYPTYPE_RANGE) ||
				 (key->sk_strategy == COL_STRAT_NE && ((argtype != coltype && !sift_int_pair(coltype, argtype)) || k->defs[leaf].type == SIFT_COLT_NUMERIC)))
			key_any(p, k);			/* a containment operator or = on a range the lanes do not cover (numrange, a range of a user type): the heap decides */
		else if (k->defs[leaf].type == SIFT_COLT_NUMERIC)
		{
			if (!numeric_preds(&k->defs[leaf], key, p, k))
				return false;
		}
		else if ((key->sk_flags & SK_SEARCHARRAY) && key->sk_strategy > BTGreaterStrategyNumber)
			key_any(p, k);
		else if (key->sk_flags & SK_SEARCHARRAY)
		{
			ArrayType  *arr = DatumGetArrayTypeP(key->sk_argument);
			Oid			arrtype = ARR_ELEMTYPE(arr),
						elemtype = key_base_type(arrtype, NULL)->type_id;
			int16		len;
			bool		byval;
			char		align;
			Datum	   *el;
			bool	   *nl;
			int			n,
						m = 0;
			bool		nan = false;
			SiftColValue *vals;

			/* a list of another temporal type than the column's: the heap tests it */
			if (xtime_pair(coltype, elemtype))
			{
				key_any(p, k);
				continue;
			}
			get_typlenbyvalalign(arrtype, &len, &byval, &align);
			deconstruct_array(arr, arrtype, len, byval, align, &el, &nl, &n);
			vals = palloc(Max(n, 1) * sizeof(SiftColValue));
			for (int j = 0; j < n; j++)
				if (!nl[j])
				{
					key_value(elemtype, typmod, el[j], &vals[m]);
					nan |= key_is_float(elemtype) && isnan(vals[m].v.f);
					m++;
				}
			if (m == 0)
				return false;
			if (nan)
			{
				key_any(p, k);
				continue;
			}
			/* x < ANY (a) is x < max(a) and x > ANY (a) is x > min(a); only the integer-like, float and boolean keys have order operators */
			if (key->sk_strategy != BTEqualStrategyNumber)
			{
				int			best = 0;
				bool		up = key->sk_strategy == BTLessStrategyNumber || key->sk_strategy == BTLessEqualStrategyNumber;

				for (int j = 1; j < m; j++)
				{
					bool		more = key_is_float(elemtype) ? vals[j].v.f > vals[best].v.f : vals[j].v.i > vals[best].v.i;
					bool		less = key_is_float(elemtype) ? vals[j].v.f < vals[best].v.f : vals[j].v.i < vals[best].v.i;

					if (up ? more : less)
						best = j;
				}
				vals[0] = vals[best];
				m = 1;
				p->op = strategy_op(key->sk_strategy);
			}
			else
				p->op = SIFT_COLOP_IN;
			p->nvals = m;
			p->vals = vals;
		}
		else
		{
			SiftColValue *v = palloc(sizeof(SiftColValue));
			int			strat = key->sk_strategy;
			int64		bound;
			int			x = xtime_bound(coltype, argtype, key->sk_argument, &strat, &bound);

			if (x == 3)
				return false;
			if (x == 2)
			{
				key_any(p, k);
				continue;
			}
			if (x == 1)
			{
				*v = (SiftColValue) {.tag = SIFT_COLTAG_UNKNOWN};
				v->v.i = bound;
				p->op = strategy_op(strat);
				p->nvals = 1;
				p->vals = v;
				continue;
			}
			key_value(argtype, typmod, key->sk_argument, v);
			if (key->sk_strategy == COL_STRAT_LIKE || key->sk_strategy == COL_STRAT_STARTS_WITH)
			{
				like_pred(k, p, v, key->sk_strategy == COL_STRAT_STARTS_WITH, k->infix);
				continue;
			}
			if (key->sk_strategy == COL_STRAT_NOT_LIKE)
			{
				not_like_pred(p, v);
				continue;
			}
			p->op = strategy_op(key->sk_strategy);
			p->nvals = 1;
			p->vals = v;
		}
	}
	return narrow_lists(nkeys, k, preds);
}

int
sift_col_preds_keep(SiftColPred *preds, int n)
{
	int			kept = 0;

	for (int i = 0; i < n; i++)
		if (preds[i].col >= 0)
			preds[kept++] = preds[i];
	return kept;
}

bool
scan_preds(IndexScanDesc scan, ColKeys *k, SiftColPred *preds)
{
	return sift_col_key_preds(scan->keyData, scan->numberOfKeys, k, preds);
}
