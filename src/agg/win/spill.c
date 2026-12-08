/*
 * agg/win/spill.c - the sorted spill of a partition of agg/win/spill.h.
 *
 * A row is a tuple of: for each order key its state (NULL first or last, a NaN before or after the values, as the key says) and its value (an int8, a float8, text, datum or the bytes of the cell),
 * the number the row came in and the bytes of the row. The sort gives the rows as sort_rows() of agg/win/partsort.c does.
 */
#include "postgres.h"

#include <math.h>

#include "access/tupdesc.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"
#include "utils/varlena.h"

#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/scalar.h"
#include "agg/order/bsort.h"
#include "agg/win/spill.h"
#include "core/compat.h"
#include "core/memtrack.h"

#define INT2_LT			95
#define INT8_GT			413
#define FLOAT8_GT		674
#define TEXT_LT			664
#define TEXT_GT			666
#define BYTEA_GT		1959
#define INLINE_STR		12
#define CODE_NULL_FIRST	(-2)
#define CODE_NULL_LAST	2

typedef enum KeyKind
{
	KEY_INT8,
	KEY_FLOAT8,
	KEY_TEXT,
	KEY_NUMERIC,
	KEY_DATUM,
	KEY_BYTEA
} KeyKind;

struct SiftWinSpill
{
	MemoryContext cx;
	MemoryContext row_cx;
	MemoryContext prev_cx;
	SiftWinPsSpec spec;
	TupleDesc	desc;
	SiftBlockSort *ts;
	bool		raw_keys;
	TupleTableSlot *in;
	TupleTableSlot *out;
	int64		seq;
	size_t		esz[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	bool		have_prev;
	int16		*prev_code;
	Datum		*prev_val;
	int64		*changes;
	Oid			*ktype;
	Oid			*klt;
	Oid			*kgt;
	FmgrInfo	*keq;
};

static KeyKind
key_kind(SiftVecType t)
{
	switch (t)
	{
		case SVEC_I32:
		case SVEC_I64:
		case SVEC_BOOL:
			return KEY_INT8;
		case SVEC_F64:
			return KEY_FLOAT8;
		case SVEC_STRVIEW:
			return KEY_TEXT;
		case SVEC_NUM64:
		case SVEC_NUM128:
			return KEY_NUMERIC;
		case SVEC_DATUM:
			return KEY_DATUM;
		default:
			return KEY_BYTEA;
	}
}

static KeyKind
ord_kind(const SiftWinSpill *sp, int k)
{
	return key_kind(sp->spec.type[sp->spec.ord[k].slot]);
}

static int16
value_code(const SiftWinPsKey *key)
{
	return key->desc ? 1 : 0;
}

static int16
state_code(const SiftWinPsKey *key, uint8 state)
{
	if (state == SIFT_CELL_STATE_NULL)
		return key->nulls_first ? CODE_NULL_FIRST : CODE_NULL_LAST;
	return (state == SIFT_CELL_STATE_NAN) != key->desc ? 1 : 0;
}

static int
compare_fixed_row(const uint8 *a, uint32 alen, uint64 ak0, const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	const SiftWinSpill *sp = arg;

	for (int k = 0; k < sp->spec.n_ord; k++)
	{
		Datum x[2], y[2];
		int cmp;

		memcpy(x, a + k * sizeof(x), sizeof(x));
		memcpy(y, b + k * sizeof(y), sizeof(y));
		cmp = DatumGetInt16(x[0]) - DatumGetInt16(y[0]);
		if (cmp != 0)
			return cmp;
		if (DatumGetInt16(x[0]) != value_code(&sp->spec.ord[k]))
			continue;
		if (ord_kind(sp, k) == KEY_FLOAT8)
			cmp = sift_f8_cmp(DatumGetFloat8(x[1]), DatumGetFloat8(y[1]));
		else
			cmp = (DatumGetInt64(x[1]) > DatumGetInt64(y[1])) - (DatumGetInt64(x[1]) < DatumGetInt64(y[1]));
		if (cmp != 0)
			return sp->spec.ord[k].desc ? -cmp : cmp;
	}
	return (ak0 > bk0) - (ak0 < bk0);
}

static Datum
bytes_datum(const void *p, size_t len)
{
	bytea	   *b = palloc(VARHDRSZ + len);

	SET_VARSIZE(b, VARHDRSZ + len);
	memcpy(VARDATA(b), p, len);
	return PointerGetDatum(b);
}

static const char *
str_bytes(const SiftStrView *sv)
{
	return sv->len > INLINE_STR ? sv->u.ptr : (const char *) sv->prefix;
}

/* the value of a cell as its key: what the sort compares */
static Datum
key_datum(const SiftWinSpill *sp, int slot, SiftVecType t, int scale, const char *cell)
{
	switch (t)
	{
		case SVEC_BOOL:
			return Int64GetDatum(*(const uint8 *) cell);
		case SVEC_I32:
			{
				int32		v;

				memcpy(&v, cell, sizeof(v));
				return Int64GetDatum(v);
			}
		case SVEC_F64:
			{
				double		v;

				memcpy(&v, cell, sizeof(v));
				return Float8GetDatum(v);
			}
		case SVEC_NUM64:
			{
				int64		v;

				memcpy(&v, cell, sizeof(v));
				return sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) v,.hi = v < 0 ? -1 : 0}, scale);
			}
		case SVEC_NUM128:
			{
				SiftI128	v;

				memcpy(&v, cell, sizeof(v));
				return sift_agg_scaled_numeric(v, scale);
			}
		case SVEC_STRVIEW:
			{
				SiftStrView sv;

				memcpy(&sv, cell, sizeof(sv));
				return PointerGetDatum(cstring_to_text_with_len(str_bytes(&sv), (int) sv.len));
			}
		case SVEC_DATUM:
			{
				Datum		d;

				memcpy(&d, cell, sizeof(d));
				return d;
			}
		default:
			{
				int64		v;

				memcpy(&v, cell, sizeof(v));
				return Int64GetDatum(v);
			}
	}
}

static Datum
empty_key(KeyKind kind)
{
	switch (kind)
	{
		case KEY_BYTEA:
			return bytes_datum("", 0);
		case KEY_TEXT:
			return PointerGetDatum(cstring_to_text_with_len("", 0));
		case KEY_NUMERIC:
			return DirectFunctionCall1(int8_numeric, Int64GetDatum(0));
		case KEY_DATUM:
			return (Datum) 0;
		default:
			return Int64GetDatum(0);
	}
}

static bool
key_same(const SiftWinSpill *sp, int k, Datum a, Datum b)
{
	switch (ord_kind(sp, k))
	{
		case KEY_INT8:
			return DatumGetInt64(a) == DatumGetInt64(b);
		case KEY_FLOAT8:
			return sift_f8_eq(DatumGetFloat8(a), DatumGetFloat8(b));
		case KEY_TEXT:
		case KEY_NUMERIC:
		case KEY_DATUM:
			return DatumGetBool(FunctionCall2Coll((FmgrInfo *) &sp->keq[k], sp->spec.ord[k].collid, a, b));
		default:
			return VARSIZE_ANY_EXHDR(DatumGetPointer(a)) == VARSIZE_ANY_EXHDR(DatumGetPointer(b))
				&& memcmp(VARDATA_ANY(DatumGetPointer(a)), VARDATA_ANY(DatumGetPointer(b)), VARSIZE_ANY_EXHDR(DatumGetPointer(a))) == 0;
	}
}

static Oid
value_type(const SiftWinSpill *sp, int k)
{
	switch (ord_kind(sp, k))
	{
		case KEY_INT8:
			return INT8OID;
		case KEY_FLOAT8:
			return FLOAT8OID;
		case KEY_TEXT:
			return TEXTOID;
		case KEY_NUMERIC:
			return NUMERICOID;
		case KEY_DATUM:
			return sp->ktype[k];
		default:
			return BYTEAOID;
	}
}

static Oid
value_op(const SiftWinSpill *sp, int k, bool desc)
{
	switch (ord_kind(sp, k))
	{
		case KEY_INT8:
			return desc ? INT8_GT : Int8LessOperator;
		case KEY_FLOAT8:
			return desc ? FLOAT8_GT : Float8LessOperator;
		case KEY_TEXT:
			return desc ? TEXT_GT : TEXT_LT;
		case KEY_NUMERIC:
		case KEY_DATUM:
			return desc ? sp->kgt[k] : sp->klt[k];
		default:
			return desc ? BYTEA_GT : ByteaLessOperator;
	}
}

static TupleDesc
spill_desc(const SiftWinSpill *sp)
{
	const int	n = sp->spec.n_ord;
	TupleDesc	desc = CreateTemplateTupleDesc(2 * n + 2);

	for (int k = 0; k < n; k++)
	{
		TupleDescInitEntry(desc, 2 * k + 1, NULL, INT2OID, -1, 0);
		TupleDescInitEntry(desc, 2 * k + 2, NULL, value_type(sp, k), -1, 0);
	}
	TupleDescInitEntry(desc, 2 * n + 1, NULL, INT8OID, -1, 0);
	TupleDescInitEntry(desc, 2 * n + 2, NULL, BYTEAOID, -1, 0);
	sift_tupdesc_finalize(desc);
	return desc;
}

SiftWinSpill *
sift_win_spill_begin(MemoryContext parent, const SiftWinPsSpec *spec, uint64 bytes)
{
	MemoryContext cx = sift_mem_allocset_create(parent, "sift window spill");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftWinSpill *sp = palloc0(sizeof(SiftWinSpill));
	const int	nkeys = 2 * spec->n_ord + 1;
	AttrNumber *att = palloc_array(AttrNumber, nkeys);	/* check-memory: allow ORDER BY clause count */
	Oid		   *op = palloc_array(Oid, nkeys), *coll = palloc_array(Oid, nkeys);	/* check-memory: allow ORDER BY clause count */
	bool	   *nulls_first = palloc0_array(bool, nkeys);	/* check-memory: allow ORDER BY clause count */

	sp->cx = cx;
	sp->spec = *spec;
	sp->raw_keys = sizeof(Datum) == sizeof(int64) && FLOAT8PASSBYVAL;
	for (int k = 0; k < spec->n_ord && sp->raw_keys; k++)
		sp->raw_keys = ord_kind(sp, k) == KEY_INT8 || ord_kind(sp, k) == KEY_FLOAT8;
	sp->keq = palloc0_array(FmgrInfo, spec->n_ord);
	sp->kgt = palloc0_array(Oid, spec->n_ord);
	sp->klt = palloc0_array(Oid, spec->n_ord);
	sp->ktype = palloc0_array(Oid, spec->n_ord);
	sp->changes = palloc0_array(int64, spec->n_ord);
	sp->prev_val = palloc0_array(Datum, spec->n_ord);
	sp->prev_code = palloc0_array(int16, spec->n_ord);
	sp->row_cx = AllocSetContextCreate(cx, "sift window spill row", ALLOCSET_SMALL_SIZES);
	sp->prev_cx = AllocSetContextCreate(cx, "sift window spill peer", ALLOCSET_SMALL_SIZES);
	for (int c = 0; c < spec->ncols; c++)
	{
		sp->esz[c] = sift_win_ps_elem_size(spec->type[c]);
		if (spec->type[c] == SVEC_DATUM && OidIsValid(spec->typid[c]))
			get_typlenbyval(spec->typid[c], &sp->typlen[c], &sp->typbyval[c]);
	}
	for (int k = 0; k < spec->n_ord; k++)
	{
		const KeyKind kind = key_kind(spec->type[spec->ord[k].slot]);
		const Oid	typid = kind == KEY_INT8 ? INT8OID : kind == KEY_FLOAT8 ? FLOAT8OID :
			kind == KEY_TEXT ? TEXTOID : kind == KEY_NUMERIC ? NUMERICOID : getBaseType(spec->ord[k].typid);

		sp->ktype[k] = typid;
		if (kind == KEY_TEXT || kind == KEY_NUMERIC || kind == KEY_DATUM)
		{
			TypeCacheEntry *te = lookup_type_cache(typid, TYPECACHE_LT_OPR | TYPECACHE_GT_OPR | TYPECACHE_EQ_OPR_FINFO);

			sp->klt[k] = te->lt_opr;
			sp->kgt[k] = te->gt_opr;
			fmgr_info_copy(&sp->keq[k], &te->eq_opr_finfo, cx);
		}
	}
	sp->desc = spill_desc(sp);
	for (int k = 0; k < spec->n_ord; k++)
	{
		att[2 * k] = 2 * k + 1;
		op[2 * k] = INT2_LT;
		coll[2 * k] = InvalidOid;
		att[2 * k + 1] = 2 * k + 2;
		op[2 * k + 1] = value_op(sp, k, spec->ord[k].desc);
		coll[2 * k + 1] = spec->ord[k].collid;
	}
	att[nkeys - 1] = 2 * spec->n_ord + 1;
	op[nkeys - 1] = Int8LessOperator;
	coll[nkeys - 1] = InvalidOid;
	if (sp->raw_keys)
		sp->ts = sift_bsort_begin_raw(cx, bytes, spec->keep > 0 ? (int64) spec->keep : -1, false, true, compare_fixed_row, sp);
	else
		sp->ts = sift_bsort_begin_tuple(cx, sp->desc, nkeys, att, op, coll, nulls_first, bytes,
										 spec->keep > 0 ? (int64) spec->keep : -1, false);
	sp->in = MakeSingleTupleTableSlot(sp->desc, &TTSOpsVirtual);
	sp->out = MakeSingleTupleTableSlot(sp->desc, sp->raw_keys ? &TTSOpsVirtual : &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(old);
	return sp;
}

static size_t
long_len(SiftVecType t, const char *cell)
{
	SiftStrView sv;

	if (t != SVEC_STRVIEW)
		return 0;
	memcpy(&sv, cell, sizeof(sv));
	return sv.len > INLINE_STR ? sv.len : 0;
}

static Datum
payload_datum(const SiftWinSpill *sp, uint64 tag, const uint8 *state, const char *const *cell)
{
	size_t		len = sizeof(tag);
	bytea	   *b;
	char	   *p;

	for (int c = 0; c < sp->spec.ncols; c++)
	{
		len += 1;
		if (state[c] != SIFT_CELL_STATE_VALUE)
			continue;
		if (sp->spec.type[c] == SVEC_DATUM && !sp->typbyval[c])
		{
			Datum		d;

			memcpy(&d, cell[c], sizeof(d));
			len += datumEstimateSpace(d, false, false, sp->typlen[c]);
		}
		else
			len += sp->esz[c] + long_len(sp->spec.type[c], cell[c]);
	}
	b = palloc(sift_alloc_grow(0, VARHDRSZ + len, "a row of a window that spills"));
	p = VARDATA(b);
	memcpy(p, &tag, sizeof(tag));
	p += sizeof(tag);
	for (int c = 0; c < sp->spec.ncols; c++)
	{
		*p++ = (char) state[c];
		if (state[c] != SIFT_CELL_STATE_VALUE)
			continue;
		if (sp->spec.type[c] == SVEC_DATUM && !sp->typbyval[c])
		{
			Datum		d;

			memcpy(&d, cell[c], sizeof(d));
			datumSerialize(d, false, false, sp->typlen[c], &p);
		}
		else
		{
			const size_t extra = long_len(sp->spec.type[c], cell[c]);

			memcpy(p, cell[c], sp->esz[c]);
			p += sp->esz[c];
			if (extra > 0)
			{
				SiftStrView sv;

				memcpy(&sv, cell[c], sizeof(sv));
				memcpy(p, sv.u.ptr, extra);
				p += extra;
			}
		}
	}
	SET_VARSIZE(b, p - (char *) b);
	return PointerGetDatum(b);
}

void
sift_win_spill_put(SiftWinSpill *sp, uint64 tag, const uint8 *state, const char *const *cell)
{
	const int	n = sp->spec.n_ord;
	MemoryContext old = MemoryContextSwitchTo(sp->row_cx);

	CHECK_FOR_INTERRUPTS();
	ExecClearTuple(sp->in);
	memset(sp->in->tts_isnull, 0, sizeof(bool) * (2 * n + 2));
	for (int k = 0; k < n; k++)
	{
		const SiftWinPsKey *key = &sp->spec.ord[k];
		const uint8 st = state[key->slot];

		sp->in->tts_values[2 * k] = Int16GetDatum(state_code(key, st));
		if (st == SIFT_CELL_STATE_VALUE)
			sp->in->tts_values[2 * k + 1] = key_datum(sp, key->slot, sp->spec.type[key->slot], sp->spec.scale[key->slot], cell[key->slot]);
		else if (ord_kind(sp, k) == KEY_DATUM)
		{
			sp->in->tts_values[2 * k + 1] = (Datum) 0;
			sp->in->tts_isnull[2 * k + 1] = true;
		}
		else
			sp->in->tts_values[2 * k + 1] = empty_key(ord_kind(sp, k));
	}
	sp->in->tts_values[2 * n] = Int64GetDatum(sp->seq++);
	sp->in->tts_values[2 * n + 1] = payload_datum(sp, tag, state, cell);
	if (sp->raw_keys)
	{
		const Size key_bytes = 2 * n * sizeof(Datum);
		const bytea *payload = (const bytea *) DatumGetPointer(sp->in->tts_values[2 * n + 1]);
		const Size len = key_bytes + VARSIZE(payload);
		char *row = palloc(sift_alloc_grow(0, len, "a row of a window that spills"));

		memcpy(row, sp->in->tts_values, key_bytes);
		memcpy(row + key_bytes, payload, VARSIZE(payload));
		sift_bsort_put_raw(sp->ts, sp->seq - 1, row, (uint32) len);
	}
	else
		sift_bsort_put_slot(sp->ts, ExecStoreVirtualTuple(sp->in));
	MemoryContextSwitchTo(old);
	MemoryContextReset(sp->row_cx);
}

void
sift_win_spill_sort(SiftWinSpill *sp)
{
	sift_bsort_finish(sp->ts);
}

static void
decode_row(const SiftWinSpill *sp, const char *p, uint16 i, SiftWinSpillOut *out)
{
	memcpy(&out->tag[i], p, sizeof(uint64));
	p += sizeof(uint64);
	for (int c = 0; c < sp->spec.ncols; c++)
	{
		char	   *cell = out->col[c] + (size_t) i * sp->esz[c];
		const uint8 st = (uint8) *p++;

		out->state[c][i] = st;
		memset(cell, 0, sp->esz[c]);
		if (st != SIFT_CELL_STATE_VALUE)
			continue;
		if (sp->spec.type[c] == SVEC_DATUM && !sp->typbyval[c])
		{
			bool		isnull;
			char	   *at = (char *) p;
			MemoryContext old = MemoryContextSwitchTo(out->cx);
			Datum		d = datumRestore(&at, &isnull);

			MemoryContextSwitchTo(old);
			memcpy(cell, &d, sizeof(d));
			p = at;
		}
		else
		{
			memcpy(cell, p, sp->esz[c]);
			p += sp->esz[c];
			if (long_len(sp->spec.type[c], cell) > 0)
			{
				SiftStrView *sv = (SiftStrView *) cell;
				char	   *s = MemoryContextAlloc(out->cx, sv->len);

				memcpy(s, p, sv->len);
				sv->u.ptr = s;
				p += sv->len;
			}
		}
	}
}

static void
count_changes(SiftWinSpill *sp, uint16 i, SiftWinSpillOut *out)
{
	const int	n = sp->spec.n_ord;
	MemoryContext old;

	for (int k = 0; k < n; k++)
	{
		if (out->peer[k] == NULL)
			continue;
		const int16 code = DatumGetInt16(sp->out->tts_values[2 * k]);
		const Datum val = sp->out->tts_values[2 * k + 1];
		const bool null = sp->out->tts_isnull[2 * k + 1];
		if (sp->have_prev &&
			(code != sp->prev_code[k] ||
			 (!null && code == value_code(&sp->spec.ord[k]) && !key_same(sp, k, val, sp->prev_val[k]))))
			sp->changes[k]++;
		out->peer[k][i] = sp->changes[k];
	}
	MemoryContextReset(sp->prev_cx);
	old = MemoryContextSwitchTo(sp->prev_cx);
	for (int k = 0; k < n; k++)
	{
		const KeyKind kind = ord_kind(sp, k);
		const Datum val = sp->out->tts_values[2 * k + 1];
		const bool null = sp->out->tts_isnull[2 * k + 1];

		if (out->peer[k] == NULL)
			continue;
		sp->prev_code[k] = DatumGetInt16(sp->out->tts_values[2 * k]);
		if (null)
			sp->prev_val[k] = (Datum) 0;
		else if (kind == KEY_BYTEA || kind == KEY_TEXT || kind == KEY_NUMERIC)
			sp->prev_val[k] = datumCopy(val, false, -1);
		else if (kind == KEY_DATUM)
			sp->prev_val[k] = datumCopy(val, sp->typbyval[sp->spec.ord[k].slot], sp->typlen[sp->spec.ord[k].slot]);
		else
			sp->prev_val[k] = val;
	}
	MemoryContextSwitchTo(old);
	sp->have_prev = true;
}

static const char *
next_payload(SiftWinSpill *sp)
{
	const int keys = 2 * sp->spec.n_ord;

	if (sp->raw_keys)
	{
		const uint8 *row;
		uint32 len;
		const Size key_bytes = keys * sizeof(Datum);

		if (!sift_bsort_next_raw(sp->ts, &row, &len))
			return NULL;
		memcpy(sp->out->tts_values, row, key_bytes);
		memset(sp->out->tts_isnull, 0, keys * sizeof(bool));
		return (const char *) row + key_bytes + VARHDRSZ;
	}
	if (!sift_bsort_get_slot(sp->ts, true, sp->out))
		return NULL;
	slot_getallattrs(sp->out);
	return VARDATA_ANY(DatumGetByteaPP(sp->out->tts_values[keys + 1]));
}

uint16
sift_win_spill_read(SiftWinSpill *sp, uint16 m, SiftWinSpillOut *out)
{
	uint16		i = 0;
	const char *payload;

	while (i < m && (payload = next_payload(sp)) != NULL)
	{
		count_changes(sp, i, out);
		decode_row(sp, payload, i, out);
		i++;
	}
	return i;
}

void
sift_win_spill_end(SiftWinSpill *sp)
{
	ExecDropSingleTupleTableSlot(sp->in);
	ExecDropSingleTupleTableSlot(sp->out);
	sift_bsort_end(sp->ts);
	MemoryContextDelete(sp->cx);
}
