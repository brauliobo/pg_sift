/*
 * agg/topn/rows.c - the heap of the best rows of a scan (agg/topn/rows.h).
 */
#include "postgres.h"
#include "core/int_key.h"

#include "access/tupdesc.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/varlena.h"
#include "utils/lsyscache.h"
#include "common/int.h"
#include "executor/executor.h"
#include "utils/memutils.h"

#include "agg/ht/ht.h"
#include "agg/group/int.h"
#include "agg/datum.h"
#include "agg/kern/kern.h"
#include "agg/order/bsort.h"
#include "agg/topn/rows.h"
#include "agg/topn/topk_run.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/par/topk.h"
#include "core/popcount.h"
#include "core/simd_kern.h"

#define SHORT_TEXT_MAX	126

struct SiftAggRows
{
	const SiftAggSpec *spec;
	SiftAggTopKRun *run;
	SiftBlockSort *sort;		/* instead of run when the limit is unbounded */
	TupleTableSlot *in;			/* the row offered to the sort */
	TupleTableSlot *out;		/* the row it gives back */
	MemoryContext tmp;
	Datum		values[SIFT_AGG_MAX_KEYS + 1];
	bool		isnull[SIFT_AGG_MAX_KEYS + 1];
	Oid			base_typid[SIFT_AGG_MAX_KEYS];	/* of each key: the type of a domain's values */
	char		sbuf[SIFT_AGG_MAX_KEYS][SHORT_TEXT_MAX + 1];
	SiftF2Bound bound;
	SiftAtomicBound *shared_bound;	/* optional cross-worker Top-N threshold (SAGG_P_ROWS) */
	bool		bounded;		/* the first sort column is an integer: the heap's worst row bounds what a granule must hold */
	bool		by_code;		/* the first sort column is a text in byte order: a dictionary lists its strings in that order, so the codes bound the rows as the strings do */
	bool		simd_key0;		/* the first sort column has a standard numeric order: SIMD-filter batches against the heap's worst */
	uint32		text_items;
	bool		desc;
	uint64		source;			/* the partition being scanned, in the bits of its rows' addresses above SIFT_AGG_ROWS_ADDR_BITS */
	uint64		coded_out;		/* the rows by_code left out by their codes, without a look at their strings */
	uint64		simd_pruned;	/* the rows dropped by SIMD leading-key threshold pre-filtering */
};

typedef struct RowCand
{
	const SiftAggRows *r;
	SiftVec *const *keyvec;
	uint16		row;
	char		sbuf[SHORT_TEXT_MAX + 1];
} RowCand;

static const uint8 *
text_at(const SiftVec *v, uint16 row, uint32 *len)
{
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[row];

		*len = d->off[code + 1] - d->off[code];
		return (const uint8 *) d->bytes + d->off[code];
	}
	*len = ((const SiftStrView *) v->data)[row].len;
	return sift_strview_bytes(&((const SiftStrView *) v->data)[row]);
}

static Datum
text_datum(const uint8 *p, uint32 len, char *sbuf)
{
	if (len > SHORT_TEXT_MAX)
		return PointerGetDatum(cstring_to_text_with_len((const char *) p, (int) len));
	SET_VARSIZE_SHORT(sbuf, len + VARHDRSZ_SHORT);
	memcpy(sbuf + VARHDRSZ_SHORT, p, len);
	return PointerGetDatum(sbuf);
}

static Datum
key_datum(const SiftAggRows *r, int k, const SiftVec *v, uint16 row, bool *isnull, char *sbuf)
{
	const SiftAggCol *c = &r->spec->key[k];

	if (v->type == SVEC_DICT32 || ((c->typid == TEXTOID || c->typid == VARCHAROID) && v->type == SVEC_STRVIEW))
	{
		uint32		len;
		const uint8 *p;

		*isnull = !is_valid(v, row);
		if (*isnull)
			return (Datum) 0;
		p = text_at(v, row, &len);
		return text_datum(p, len, sbuf);
	}
	return sift_agg_vec_datum(v, row, r->base_typid[k], c->scale, isnull);
}

static int
cand_compare(void *ctx, int item, Datum worst, bool worst_null, SortSupport order)
{
	RowCand    *c = ctx;
	const int	pos = c->r->spec->topk_item[item].pos;
	const SiftVec *v = c->keyvec[pos];
	bool		isnull;
	Datum		a;

	if (((c->r->text_items >> item) & 1) && (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32))
	{
		uint32		len;
		const uint8 *bytes;
		const text *other;
		int			result;

		isnull = !is_valid(v, c->row);
		if (isnull || worst_null)
			return ApplySortComparator(0, isnull, worst, worst_null, order);
		bytes = text_at(v, c->row, &len);
		other = DatumGetTextPP(worst);
		result = varstr_cmp((const char *) bytes, len, VARDATA_ANY(other), VARSIZE_ANY_EXHDR(other), order->ssup_collation);
		return order->ssup_reverse ? INVERT_COMPARE_RESULT(result) : result;
	}
	a = key_datum(c->r, pos, v, c->row, &isnull, c->sbuf);
	return ApplySortComparator(a, isnull, worst, worst_null, order);
}

typedef struct DatumCand
{
	const SiftAggRows *r;
	const Datum *values;
	const bool *isnull;
} DatumCand;

static Datum
datum_value(void *ctx, int item, bool *isnull)
{
	const DatumCand *c = ctx;
	const int	pos = c->r->spec->topk_item[item].pos;

	*isnull = c->isnull[pos];
	return c->values[pos];
}

/* the first sort column orders the rows alone: a row that ties the worst held loses to it */
static bool
one_key(const SiftAggSpec *spec)
{
	return spec->ntopk == 1 && !spec->topk_ties;
}

/* the row would stay: the heap is not full or the row beats its worst; a sort takes every row */
static bool
rows_wants(SiftAggRows *r, SiftTopKValue value, void *ctx)
{
	return r->sort != NULL || sift_agg_topk_run_wants(r->run, value, ctx);
}

/* the row of r->values and r->isnull among the best */
static void
rows_keep(SiftAggRows *r)
{
	const int	n = r->spec->nkeys + 1;

	if (r->sort == NULL)
	{
		sift_agg_topk_run_put(r->run, r->values, r->isnull);
		return;
	}
	ExecClearTuple(r->in);
	memcpy(r->in->tts_values, r->values, n * sizeof(Datum));
	memcpy(r->in->tts_isnull, r->isnull, n * sizeof(bool));
	sift_bsort_put_slot(r->sort, ExecStoreVirtualTuple(r->in));
}

/* the sort column item of the worst row held, when a full heap has one */
static bool
rows_worst(const SiftAggRows *r, int item, Datum *value, bool *isnull)
{
	return r->sort == NULL && sift_agg_topk_run_worst(r->run, item, value, isnull);
}

void
sift_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid)
{
	const DatumCand c = {.r = r,.values = values,.isnull = isnull};
	const int	nkeys = r->spec->nkeys;

	if (!rows_wants(r, datum_value, (void *) &c))
		return;
	memcpy(r->values, values, nkeys * sizeof(Datum));
	memcpy(r->isnull, isnull, nkeys * sizeof(bool));
	r->values[nkeys] = Int64GetDatum((int64) (tid | r->source));
	r->isnull[nkeys] = false;
	rows_keep(r);
}

static bool
text_type(Oid typid)
{
	return typid == TEXTOID || typid == VARCHAROID;
}

static bool
bound_type(Oid typid)
{
	return typid == INT2OID || typid == INT4OID || typid == INT8OID || typid == DATEOID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID;
}

static int64
bound_value(Oid typid, Datum d)
{
	return typid == INT2OID ? DatumGetInt16(d) : typid == INT4OID || typid == DATEOID ? DatumGetInt32(d) : DatumGetInt64(d);
}

/* the first sort column is a text in byte order: a dictionary lists its strings in that order, so the codes bound the rows as the strings do */
static bool
by_code(const SiftAggSpec *spec)
{
	const SiftAggCol *key0 = &spec->key[spec->topk_item[0].pos];

	return key0->derive == 0 && key0->src != SAGG_SRC_DIM && text_type(key0->typid) && OidIsValid(spec->topk_item[0].collid) && sift_collate_is_c(spec->topk_item[0].collid);
}

bool
sift_agg_rows_code_key(const SiftAggSpec *spec, int k)
{
	return spec->rows && by_code(spec) && sift_agg_col_same(&spec->key[k], &spec->key[spec->topk_item[0].pos]);
}

static bool
simd_key0_op(Oid base_typid, Oid opcode, bool *desc)
{
	static const struct { Oid typid; Oid lt; Oid gt; } ops[] = {
		{INT2OID, F_INT2LT, F_INT2GT},
		{INT4OID, F_INT4LT, F_INT4GT},
		{DATEOID, F_DATE_LT, F_DATE_GT},
		{INT8OID, F_INT8LT, F_INT8GT},
		{TIMESTAMPOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT},
		{TIMESTAMPTZOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT},
		{TIMEOID, F_TIME_LT, F_TIME_GT},
		{FLOAT4OID, F_FLOAT4LT, F_FLOAT4GT},
		{FLOAT8OID, F_FLOAT8LT, F_FLOAT8GT},
	};

	for (int i = 0; i < (int) lengthof(ops); i++)
		if (ops[i].typid == base_typid)
		{
			if (opcode == ops[i].lt || opcode == ops[i].gt)
				return (*desc = (opcode == ops[i].gt)), true;
			return false;
		}
	return false;
}

uint64
sift_agg_rows_coded_out(const SiftAggRows *r)
{
	return r->coded_out;
}

uint64
sift_agg_rows_simd_pruned(const SiftAggRows *r)
{
	return r->simd_pruned;
}

const SiftF2Bound *
sift_agg_rows_bound(const SiftAggRows *r)
{
	return r->bounded ? &r->bound : NULL;
}

void
sift_agg_rows_set_shared_bound(SiftAggRows *r, SiftAtomicBound *shared)
{
	r->shared_bound = shared;
}

void
sift_agg_rows_sync_bound(SiftAggRows *r)
{
	uint64		sb;

	if (!r->bounded || r->shared_bound == NULL)
		return;
	if (r->bound.active && !r->bound.worst_null)
	{
		const uint64 key = sift_bound_key_i64(r->bound.value, r->bound.desc);

		if (key != 0)
			sift_bound_raise(r->shared_bound, key);
	}
	sb = sift_bound_load(r->shared_bound);
	if (sb != 0)
	{
		const int64 sv = sift_bound_i64(sb, r->bound.desc);

		if (!r->bound.active || (!r->bound.worst_null && (r->bound.desc ? sv > r->bound.value : sv < r->bound.value)))
		{
			r->bound.active = true;
			r->bound.worst_null = false;
			r->bound.value = sv;
		}
	}
}

uint32
sift_agg_rows_given_k(const List *count, ExprContext *ec)
{
	const Node *offset = lsecond(count);
	bool		limit_null,
				offset_null = true;
	const int64 limit = DatumGetInt64(ExecEvalExprSwitchContext(ExecInitExpr(linitial(count), NULL), ec, &limit_null));
	const int64 skip = offset == NULL ? 0 : DatumGetInt64(ExecEvalExprSwitchContext(ExecInitExpr((Expr *) offset, NULL), ec, &offset_null));
	int64		sum;

	if (limit_null || limit < 0 || pg_add_s64_overflow(limit, offset_null || skip < 0 ? 0 : skip, &sum) || sum >= SIFT_AGG_ROWS_ALL)
		return SIFT_AGG_ROWS_ALL;
	return (uint32) Max(sum, 1);
}

int64
sift_agg_offset_value(ExprState *offset, ExprContext *ec)
{
	bool		isnull;
	int64		n;

	if (offset == NULL)
		return 0;
	n = DatumGetInt64(ExecEvalExprSwitchContext(offset, ec, &isnull));
	if (!isnull && n < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE), errmsg("OFFSET must not be negative")));
	return isnull ? 0 : n;
}

/* the rows sorted by the sort columns of the spec (the positions of desc, the keys then the address), the first K of them kept */
static void
rows_sort_begin(SiftAggRows *r, TupleDesc desc)
{
	const SiftAggSpec *spec = r->spec;
	AttrNumber	cols[SIFT_AGG_MAX_TOPK_ITEMS];
	Oid			ops[SIFT_AGG_MAX_TOPK_ITEMS];
	Oid			colls[SIFT_AGG_MAX_TOPK_ITEMS];
	bool		nulls_first[SIFT_AGG_MAX_TOPK_ITEMS];
	bool		bounded;

	for (int i = 0; i < spec->ntopk; i++)
	{
		cols[i] = (AttrNumber) (spec->topk_item[i].pos + 1);
		ops[i] = spec->topk_item[i].sortop;
		colls[i] = spec->topk_item[i].collid;
		nulls_first[i] = spec->topk_item[i].nulls_first;
	}
	bounded = spec->topk != SIFT_AGG_ROWS_ALL && !spec->topk_ties;
	r->sort = sift_bsort_begin_tuple(CurrentMemoryContext, desc, spec->ntopk, cols, ops, colls, nulls_first,
									 (uint64) work_mem * 1024, bounded ? spec->topk : -1, false);
	r->in = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	r->out = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
}

SiftAggRows *
sift_agg_rows_new(MemoryContext cx, const SiftAggSpec *spec)
{
	SiftAggRows *r = MemoryContextAllocZero(cx, sizeof(SiftAggRows));
	MemoryContext old = MemoryContextSwitchTo(cx);
	TupleDesc	desc = CreateTemplateTupleDesc(spec->nkeys + 1);
	const SiftAggCol *key0 = &spec->key[spec->topk_item[0].pos];

	for (int i = 0; i < spec->nkeys; i++)
	{
		TupleDescInitEntry(desc, i + 1, NULL, spec->key[i].typid, -1, 0);
		r->base_typid[i] = getBaseType(spec->key[i].typid);
	}
	TupleDescInitEntry(desc, spec->nkeys + 1, NULL, INT8OID, -1, 0);
	sift_tupdesc_finalize(desc);
	r->spec = spec;
	for (int i = 0; i < spec->ntopk; i++)
	{
		const SiftAggTopKItem *item = &spec->topk_item[i];
		const Oid	cmp = get_opcode(item->sortop);

		if (text_type(spec->key[item->pos].typid) && (cmp == F_TEXT_LT || cmp == F_TEXT_GT))
			r->text_items |= UINT32_C(1) << i;
	}
	if (spec->topk == SIFT_AGG_ROWS_ALL)
		rows_sort_begin(r, desc);
	else
		r->run = sift_agg_topk_run_new(cx, spec, desc);
	r->bounded = !spec->rows_unbounded && key0->derive == 0 && key0->src == SAGG_SRC_ATTR && key0->jmember == 0 && bound_type(key0->typid);
	r->by_code = by_code(spec);
	r->simd_key0 = simd_key0_op(r->base_typid[spec->topk_item[0].pos], get_opcode(spec->topk_item[0].sortop), &r->desc);
	if (r->bounded || r->by_code)
	{
		Oid			opfamily,
					opcintype;
		SiftCmpStrategy	cmptype;

		get_ordering_op_properties(spec->topk_item[0].sortop, &opfamily, &opcintype, &cmptype);
		r->desc = cmptype == SIFT_CMP_GT;
		r->bound = (SiftF2Bound) {.desc = r->desc,.nulls_first = spec->topk_item[0].nulls_first,.ties = !one_key(spec)};
	}
	r->tmp = sift_mem_allocset_create(cx, "sift agg rows");
	MemoryContextSwitchTo(old);
	return r;
}

/* The first dictionary entry at or past the string (strict: past it) */
static uint32
dict_search(const SiftGranuleDict *d, const uint8 *p, uint32 len, bool strict)
{
	uint32		lo = 0,
				hi = d->n;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const uint32 elen = d->off[mid + 1] - d->off[mid];
		const int	cmp = memcmp(d->bytes + d->off[mid], p, Min(elen, len));
		const bool	before = cmp != 0 ? cmp < 0 : (strict ? elen <= len : elen < len);

		if (before)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The codes of the dictionary of the first sort column that a row must have to beat the heap's worst: the others sort after it, or with a lone sort column are equal to it */
static void
code_range(const SiftAggRows *r, const SiftVec *k0, uint32 *lo, uint32 *hi)
{
	const SiftGranuleDict *d = k0->dict;
	Datum		worst;
	bool		worst_null;
	const text *t;

	*lo = 0;
	*hi = UINT32_MAX;
	if (!rows_worst(r, 0, &worst, &worst_null) || worst_null)
		return;
	t = DatumGetTextPP(worst);
	if (r->desc)
		*lo = dict_search(d, (const uint8 *) VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), one_key(r->spec));
	else if ((*hi = dict_search(d, (const uint8 *) VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), !one_key(r->spec))) == 0)
		*lo = 1;
	else
		(*hi)--;
}

/* SIMD-filter the leading key of a batch against the heap's worst row before touching secondary keys or TIDs */
static const uint64 *
simd_filter_key0(SiftAggRows *r, const SiftBatchSel *bs, const SiftVec *k0, bool coded, uint32 lo, uint32 hi, uint64 *cand)
{
	const SiftAggSpec *spec = r->spec;
	const int	words = (bs->n_raw + 63) / 64;
	uint64		keep[SIFT_VEC_WORDS];

	if (r->run == NULL || bs->n_raw == 0)
		return bs->mask;
	if (coded)
	{
		if (lo == 0 && hi == UINT32_MAX)
			return bs->mask;
		if (lo <= hi)
			sift_colk->range[SIFT_COLW_32](k0->data, bs->n_raw, lo, (uint64) (hi - lo), keep);
		else
			memset(keep, 0, words * sizeof(uint64));
		for (int w = 0; w < words; w++)
		{
			const uint64 valid_w = k0->valid != NULL ? k0->valid[w] : ~UINT64CONST(0);
			const uint64 dropped = bs->mask[w] & valid_w & ~keep[w];

			if (dropped)
			{
				const uint64 n = sift_pc64(dropped);

				r->coded_out += n;
				r->simd_pruned += n;
			}
			cand[w] = bs->mask[w] & ~dropped;
		}
		return cand;
	}
	if (!r->simd_key0 || (k0->type != SVEC_I32 && k0->type != SVEC_I64 && k0->type != SVEC_F64))
		return bs->mask;
	{
		Datum		worst;
		bool		worst_null = false;
		const bool	strict = one_key(spec);
		const bool	nf = spec->topk_item[0].nulls_first;
		const Oid	typid = r->base_typid[spec->topk_item[0].pos];

		if (!rows_worst(r, 0, &worst, &worst_null))
			return bs->mask;
		if (worst_null)
		{
			for (int w = 0; w < words; w++)
			{
				const uint64 valid_w = k0->valid != NULL ? k0->valid[w] : ~UINT64CONST(0);
				const uint64 km = nf ? (strict ? 0 : ~valid_w) : (strict ? valid_w : ~UINT64CONST(0));
				const uint64 dropped = bs->mask[w] & ~km;

				if (dropped)
					r->simd_pruned += sift_pc64(dropped);
				cand[w] = bs->mask[w] & km;
			}
			return cand;
		}
		{
			const SiftCmpOp op = r->desc ? (strict ? SCMP_GT : SCMP_GE) : (strict ? SCMP_LT : SCMP_LE);

			if (k0->type == SVEC_I32)
			{
				const int32 c = typid == INT2OID ? (int32) DatumGetInt16(worst) : DatumGetInt32(worst);

				sift_aggk->cmp_i32(keep, (const int32 *) k0->data, bs->n_raw, op, c);
			}
			else if (k0->type == SVEC_I64)
				sift_aggk->cmp_i64(keep, (const int64 *) k0->data, bs->n_raw, op, DatumGetInt64(worst));
			else
			{
				const double c = typid == FLOAT4OID ? sift_f4_datum_wide(worst) : DatumGetFloat8(worst);

				sift_aggk->cmp_f64(keep, (const double *) k0->data, bs->n_raw, op, c);
			}
		}
		for (int w = 0; w < words; w++)
		{
			const uint64 valid_w = k0->valid != NULL ? k0->valid[w] : ~UINT64CONST(0);
			const uint64 km = nf ? ((keep[w] & valid_w) | ~valid_w) : (keep[w] & valid_w);
			const uint64 dropped = bs->mask[w] & ~km;

			if (dropped)
				r->simd_pruned += sift_pc64(dropped);
			cand[w] = bs->mask[w] & km;
		}
		return cand;
	}
}

void
sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid)
{
	const SiftAggSpec *spec = r->spec;
	const SiftVec *k0 = keyvec[spec->topk_item[0].pos];
	const bool	coded = r->by_code && k0->type == SVEC_DICT32;
	MemoryContext old = MemoryContextSwitchTo(r->tmp);
	uint32		lo = 0,
				hi = UINT32_MAX;
	uint64		cand_buf[SIFT_VEC_WORDS];
	const uint64 *mask;

	if (coded)
		code_range(r, k0, &lo, &hi);
	mask = simd_filter_key0(r, bs, k0, coded, lo, hi, cand_buf);
	for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
		for (uint64 bits = mask[w]; bits != 0; bits &= bits - 1)
		{
			RowCand		c = {.r = r,.keyvec = keyvec,.row = (uint16) (w * 64 + __builtin_ctzll(bits))};

			if (coded && is_valid(k0, c.row) && (((const uint32 *) k0->data)[c.row] > hi || ((const uint32 *) k0->data)[c.row] < lo))
			{
				r->coded_out++;
				continue;
			}
			if (r->run != NULL && !sift_agg_topk_run_wants_compare(r->run, cand_compare, &c))
				continue;
			for (int i = 0; i < spec->nkeys; i++)
				r->values[i] = key_datum(r, i, keyvec[i], c.row, &r->isnull[i], r->sbuf[i]);
			r->values[spec->nkeys] = Int64GetDatum((int64) (tid[c.row] | r->source));
			r->isnull[spec->nkeys] = false;
			rows_keep(r);
			if (coded)
				code_range(r, k0, &lo, &hi);
		}
	MemoryContextSwitchTo(old);
	MemoryContextReset(r->tmp);
	if (r->bounded)
	{
		Datum		worst;
		bool		worst_null = false;

		r->bound.active = rows_worst(r, 0, &worst, &worst_null) && (!worst_null || r->bound.nulls_first);
		r->bound.worst_null = worst_null;
		if (r->bound.active && !worst_null)
			r->bound.value = bound_value(spec->key[spec->topk_item[0].pos].typid, worst);
		sift_agg_rows_sync_bound(r);
	}
}

typedef struct PutCand
{
	const SiftAggRows *r;
	const Datum *values;
	const bool *isnull;
} PutCand;

static Datum
put_value(void *ctx, int item, bool *isnull)
{
	const PutCand *c = ctx;
	const int	pos = c->r->spec->topk_item[item].pos;

	*isnull = c->isnull[pos];
	return c->values[pos];
}

void
sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid)
{
	const SiftAggSpec *spec = r->spec;
	MemoryContext old = MemoryContextSwitchTo(r->tmp);

	for (int i = 0; i < spec->nkeys; i++)
	{
		r->isnull[i] = isnull[i];
		if (isnull[i])
			r->values[i] = (Datum) 0;
		else if (text_type(spec->key[i].typid))
			r->values[i] = text_datum((const uint8 *) str[i], slen[i], r->sbuf[i]);
		else
			r->values[i] = sift_int_key_datum(spec->key[i].typid, ival[i]);
	}
	r->values[spec->nkeys] = Int64GetDatum((int64) (tid | r->source));
	r->isnull[spec->nkeys] = false;
	if (rows_wants(r, put_value, &(PutCand) {r, r->values, r->isnull}))
		rows_keep(r);
	MemoryContextSwitchTo(old);
	MemoryContextReset(r->tmp);
}

void
sift_agg_rows_finish(SiftAggRows *r)
{
	if (r->sort != NULL)
		sift_bsort_finish(r->sort);
	else
		sift_agg_topk_run_finish(r->run);
}

void
sift_agg_rows_end(SiftAggRows *r)
{
	if (r->run != NULL)
	{
		sift_agg_topk_run_end(r->run);
		return;
	}
	if (r->sort == NULL)
		return;
	sift_bsort_end(r->sort);
	ExecDropSingleTupleTableSlot(r->in);
	ExecDropSingleTupleTableSlot(r->out);
	r->sort = NULL;
}

SiftAggGroup *
sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec)
{
	SiftAggSpec *totals = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	TupleDesc	desc = CreateTemplateTupleDesc(spec->naggs);

	*totals = *spec;
	totals->nkeys = 0;
	totals->rows = false;
	totals->topk = 0;
	for (int j = 0; j < spec->naggs; j++)
		TupleDescInitEntry(desc, j + 1, NULL, spec->agg[j].restype, -1, 0);
	sift_tupdesc_finalize(desc);
	return sift_agg_group_new(totals, cx, desc);
}

void
sift_agg_rows_source(SiftAggRows *r, uint32 source)
{
	r->source = (uint64) source << SIFT_AGG_ROWS_ADDR_BITS;
}

/* the next best row into r->values and r->isnull, valid until the next one */
static bool
rows_next(SiftAggRows *r)
{
	const int	n = r->spec->nkeys + 1;

	if (r->sort == NULL)
		return sift_agg_topk_run_next(r->run, r->values, r->isnull);
	if (!sift_bsort_get_slot(r->sort, true, r->out))
		return false;
	slot_getallattrs(r->out);
	memcpy(r->values, r->out->tts_values, n * sizeof(Datum));
	memcpy(r->isnull, r->out->tts_isnull, n * sizeof(bool));
	return true;
}

bool
sift_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid)
{
	uint64		addr;

	if (!rows_next(r))
		return false;
	addr = (uint64) DatumGetInt64(r->values[r->spec->nkeys]);
	*source = (uint32) (addr >> SIFT_AGG_ROWS_ADDR_BITS);
	*tid = addr & ((UINT64CONST(1) << SIFT_AGG_ROWS_ADDR_BITS) - 1);
	return true;
}

void
sift_agg_rows_skip(SiftAggRows *r, int64 n)
{
	if (r->sort != NULL)
		sift_bsort_skip(r->sort, n);
	else
		while (n-- > 0 && sift_agg_topk_run_next(r->run, r->values, r->isnull))
			CHECK_FOR_INTERRUPTS();
}

Datum
sift_agg_rows_key(const SiftAggRows *r, int key, bool *isnull)
{
	*isnull = r->isnull[key];
	return r->values[key];
}
