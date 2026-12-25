/*
 * host_pg/agg_exec_leaf_pg.c - PG executor leaf ops for first/partsort/topk/rows/two-hash/two-fold.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/tupdesc.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "common/int.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/sortsupport.h"
#include "utils/tuplesort.h"
#include "utils/tuplestore.h"
#include "utils/typcache.h"
#include "utils/varlena.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/first/first.h"
#include "agg/group/int.h"
#include "agg/order/bsort.h"
#include "agg/spill.h"
#include "agg/topn/rows.h"
#include "agg/topn/topk_run.h"
#include "agg/two/fold.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "agg/win/partsort.h"
#include "agg/win/spill.h"
#include "core/compat.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "host_pg/ffi_pg.h"

#define FIRST_NULL_HASH 0x2545F491
#define SHORT_TEXT_MAX 126

typedef struct SiftAggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftAggLeafArgs;

typedef struct FirstPgState
{
	TupleDesc	desc;
	FmgrInfo	hashfn[SIFT_AGG_FIRST_MAX_COLS];
	FmgrInfo	eqfn[SIFT_AGG_FIRST_MAX_COLS];
	SortSupportData ss[SIFT_AGG_FIRST_MAX_COLS];
	TupleTableSlot *held;
	TupleTableSlot *spilled;
	TupleDesc	sdesc;
	TupleTableSlot *sput;
	TupleTableSlot *sget;
	MemoryContext row_cx;
} FirstPgState;

typedef struct R3RowCand
{
	const SiftAggRows *r;
	SiftVec    *const *keyvec;
	uint16		row;
	char		sbuf[SHORT_TEXT_MAX + 1];
} R3RowCand;

typedef struct R3RowsPrefix
{
	const SiftAggSpec *spec;
	SiftAggTopKRun *run;
	SiftBlockSort *sort;
	TupleTableSlot *in;
	TupleTableSlot *out;
	MemoryContext tmp;
	Datum		values[SIFT_AGG_MAX_KEYS + 1];
	bool		isnull[SIFT_AGG_MAX_KEYS + 1];
	Oid			base_typid[SIFT_AGG_MAX_KEYS];
	char		sbuf[SIFT_AGG_MAX_KEYS][SHORT_TEXT_MAX + 1];
	SiftF2Bound bound;
	SiftAtomicBound *shared_bound;
	bool		bounded;
	bool		by_code;
	bool		simd_key0;
	uint32		text_items;
} R3RowsPrefix;

extern SiftStatus sift_rs_ps_next(void *ps, SiftAggBatch *out, bool *got_out, SiftErrBuf *err);
extern void sift_rs_ps_close(void *ps);
extern SiftStatus sift_rs_topk_cand_lazy_cb(void *ctx, int item, bool *isnull, uint64 *val_out, SiftErrBuf *err);
extern void sift_rs_rows_text_at(const SiftVec *v, uint16 row, const uint8 **ptr_out, uint32 *len_out);
extern uint64 sift_agg_leaf_query_two(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_agg_leaf_op_two(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx);
extern uint64 sift_agg_leaf_query_pg(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_agg_leaf_op_pg(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx);
extern void sift_r3_ps_vtable(bool (**next_out) (SiftAggSource *, SiftAggBatch *),
							  bool (**fetch_out) (SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *),
							  void (**close_out) (SiftAggSource *));
extern SiftTopKValue sift_r3_topk_cand_lazy_fn(void);
extern SiftTopKCompare sift_r3_rows_cand_compare_fn(void);

static bool
r3_ps_next_cb(SiftAggSource *s, SiftAggBatch *out)
{
	bool		got = false;

	SIFT_RS_CALL(NULL, sift_rs_ps_next((void *) s, out, &got, &_sift_eb));
	return got;
}

static bool
r3_ps_fetch_cb(SiftAggSource *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	SiftAggSource *in = *((SiftAggSource **) ((char *) s + sizeof(SiftAggSource)));

	return in->fetch(in, tag, attnos, n, values, isnull);
}

static void
r3_ps_close_cb(SiftAggSource *s)
{
	sift_rs_ps_close((void *) s);
}

void
sift_r3_ps_vtable(bool (**next_out) (SiftAggSource *, SiftAggBatch *),
				  bool (**fetch_out) (SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *),
				  void (**close_out) (SiftAggSource *))
{
	*next_out = r3_ps_next_cb;
	*fetch_out = r3_ps_fetch_cb;
	*close_out = r3_ps_close_cb;
}

static Datum
r3_cand_lazy_tramp(void *ctx, int item, bool *isnull)
{
	uint64		v = 0;

	SIFT_RS_CALL(NULL, sift_rs_topk_cand_lazy_cb(ctx, item, isnull, &v, &_sift_eb));
	return (Datum) v;
}

SiftTopKValue
sift_r3_topk_cand_lazy_fn(void)
{
	return r3_cand_lazy_tramp;
}

static Datum
r3_text_datum_raw(const uint8 *p, uint32 len, char *sbuf)
{
	if (len > SHORT_TEXT_MAX)
		return PointerGetDatum(cstring_to_text_with_len((const char *) p, (int) len));
	SET_VARSIZE_SHORT(sbuf, len + VARHDRSZ_SHORT);
	memcpy(sbuf + VARHDRSZ_SHORT, p, len);
	return PointerGetDatum(sbuf);
}

static Datum
r3_key_datum_raw(const SiftAggSpec *spec, Oid base_typid, int k, const SiftVec *v, uint16 row, bool *isnull, char *sbuf)
{
	const SiftAggCol *c = &spec->key[k];

	if (v->type == SVEC_DICT32 || ((c->typid == TEXTOID || c->typid == VARCHAROID) && v->type == SVEC_STRVIEW))
	{
		uint32		len = 0;
		const uint8 *p = NULL;

		*isnull = !is_valid(v, row);
		if (*isnull)
			return (Datum) 0;
		sift_rs_rows_text_at(v, row, &p, &len);
		return r3_text_datum_raw(p, len, sbuf);
	}
	return sift_agg_vec_datum(v, row, base_typid, c->scale, isnull);
}

static int
r3_rows_cand_compare(void *ctx, int item, Datum worst, bool worst_null, SortSupport order)
{
	R3RowCand  *c = ctx;
	const R3RowsPrefix *r = (const R3RowsPrefix *) c->r;
	const int	pos = r->spec->topk_item[item].pos;
	const SiftVec *v = c->keyvec[pos];
	bool		isnull;
	Datum		a;

	if (((r->text_items >> item) & 1) && (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32))
	{
		uint32		len = 0;
		const uint8 *bytes = NULL;
		const text *other;
		int			result;

		isnull = !is_valid(v, c->row);
		if (isnull || worst_null)
			return ApplySortComparator(0, isnull, worst, worst_null, order);
		sift_rs_rows_text_at(v, c->row, &bytes, &len);
		other = DatumGetTextPP(worst);
		result = varstr_cmp((const char *) bytes, len, VARDATA_ANY(other), VARSIZE_ANY_EXHDR(other), order->ssup_collation);
		return order->ssup_reverse ? INVERT_COMPARE_RESULT(result) : result;
	}
	a = r3_key_datum_raw(r->spec, r->base_typid[pos], pos, v, c->row, &isnull, c->sbuf);
	return ApplySortComparator(a, isnull, worst, worst_null, order);
}

SiftTopKCompare
sift_r3_rows_cand_compare_fn(void)
{
	return r3_rows_cand_compare;
}

static bool
first_same_group(FirstPgState *ps, const SiftAggFirstKeys *k, TupleTableSlot *a, TupleTableSlot *b)
{
	for (int i = 0; i < k->nkey; i++)
	{
		bool		an,
					bn;
		Datum		x = slot_getattr(a, k->key_att[i], &an);
		Datum		y = slot_getattr(b, k->key_att[i], &bn);

		if (an != bn || (!an && !DatumGetBool(FunctionCall2Coll(&ps->eqfn[i], k->key_coll[i], x, y))))
			return false;
	}
	return true;
}

static bool
r3_simd_key0_op(Oid base_typid, Oid opcode, bool *desc)
{
	static const struct
	{
		Oid			typid;
		Oid			lt;
		Oid			gt;
	}			ops[] = {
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
			{
				*desc = (opcode == ops[i].gt);
				return true;
			}
			return false;
		}
	return false;
}


uint64
sift_agg_leaf_query_pg(uint32 op, const void *p0, const void *p1, int64 i0)
{
	(void) i0;
	switch (op)
	{
		case 25:
			return (uint64) MemoryContextMemAllocated((MemoryContext) p0, false) +
				(uint64) ((TupleTableSlot *) p1)->tts_tupleDescriptor->natts * sizeof(Datum) + sizeof(MinimalTupleData);
		case 26:
			MemoryContextReset(((FirstPgState *) p0)->row_cx);
			return 0;
		case 27:
			tuplestore_end((Tuplestorestate *) p0);
			return 0;
		case 28:
			{
				FirstPgState *ps = (FirstPgState *) p0;

				ExecDropSingleTupleTableSlot(ps->held);
				ExecDropSingleTupleTableSlot(ps->spilled);
				ExecDropSingleTupleTableSlot(ps->sput);
				ExecDropSingleTupleTableSlot(ps->sget);
				FreeTupleDesc(ps->sdesc);
				MemoryContextDelete(ps->row_cx);
				pfree(ps);
				return 0;
			}
		case 29:
			if (p1 != NULL)
				sift_bsort_end((SiftBlockSort *) p1);
			MemoryContextDelete((MemoryContext) p0);
			return 0;
		case 30:
			((SiftAggSource *) p0)->close((SiftAggSource *) p0);
			return 0;
		case 31:
			sift_win_spill_end((SiftWinSpill *) p0);
			return 0;
		default:
			return sift_agg_leaf_query_two(op, p0, p1, i0);
	}
}

void
sift_agg_leaf_op_pg(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx)
{
	switch (op)
	{
			case 41: /* LOP_FIRST_INIT */
				{
					const SiftAggFirstKeys *keys = (const SiftAggFirstKeys *) a->p[2];
					TupleDesc	desc = (TupleDesc) a->p[1];
					FirstPgState *ps;

					MemoryContextSwitchTo((MemoryContext) a->p[0]);
					ps = palloc0(sizeof(FirstPgState));
					ps->desc = desc;
					for (int i = 0; i < keys->nkey; i++)
					{
						Oid			lhs,
									rhs;

						SIFT_INVARIANT(get_op_hash_functions(keys->key_eqop[i], &lhs, &rhs),
									   "the planner offers a DISTINCT ON of columns whose equality has a hash function");
						fmgr_info(lhs, &ps->hashfn[i]);
						fmgr_info(get_opcode(keys->key_eqop[i]), &ps->eqfn[i]);
					}
					for (int i = 0; i < keys->nord; i++)
					{
						ps->ss[i] = (SortSupportData) {.ssup_cxt = (MemoryContext) a->p[0], .ssup_collation = keys->ord_coll[i],
							.ssup_nulls_first = keys->ord_nulls_first[i], .ssup_attno = keys->ord_att[i]};
						PrepareSortSupportFromOrderingOp(keys->ord_sortop[i], &ps->ss[i]);
					}
					ps->held = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
					ps->spilled = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
					ps->sdesc = CreateTemplateTupleDesc(desc->natts + 1);
					for (int i = 1; i <= desc->natts; i++)
						TupleDescCopyEntry(ps->sdesc, i, desc, i);
					TupleDescInitEntry(ps->sdesc, desc->natts + 1, "seq", INT8OID, -1, 0);
					sift_tupdesc_finalize(ps->sdesc);
					ps->sput = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsVirtual);
					ps->sget = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsMinimalTuple);
					ps->row_cx = sift_mem_allocset_create((MemoryContext) a->p[0], "sift agg first row");
					a->p[3] = ps;
				}
				break;
			case 42: /* LOP_FIRST_PASS_NEW */
				{
					FirstPgState *ps = (FirstPgState *) a->p[1];
					const SiftAggFirstKeys *k = (const SiftAggFirstKeys *) a->p[2];
					MemoryContext cx = sift_mem_allocset_create((MemoryContext) a->p[0], "sift agg first pass");
					SiftBlockSort *sort = NULL;

					if (a->u[1] != 0)
					{
						const int	n = k->nkey + k->nord + 1;
						AttrNumber	att[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
						Oid			op[SIFT_AGG_FIRST_MAX_COLS * 2 + 1],
									coll[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
						bool		nf[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];

						MemoryContextSwitchTo(cx);
						for (int i = 0; i < k->nkey; i++)
						{
							att[i] = k->key_att[i];
							op[i] = k->key_sortop[i];
							coll[i] = k->key_coll[i];
							nf[i] = k->key_nulls_first[i];
						}
						for (int i = 0; i < k->nord; i++)
						{
							att[k->nkey + i] = k->ord_att[i];
							op[k->nkey + i] = k->ord_sortop[i];
							coll[k->nkey + i] = k->ord_coll[i];
							nf[k->nkey + i] = k->ord_nulls_first[i];
						}
						att[n - 1] = (AttrNumber) ps->sdesc->natts;
						op[n - 1] = Int8LessOperator;
						coll[n - 1] = InvalidOid;
						nf[n - 1] = false;
						sort = sift_bsort_begin_tuple(cx, ps->sdesc, n, att, op, coll, nf, a->u[0], -1, false);
					}
					a->p[3] = cx;
					a->p[4] = sort;
				}
				break;
			case 43: /* LOP_FIRST_ROW_HASH */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];
					const SiftAggFirstKeys *k = (const SiftAggFirstKeys *) a->p[1];
					uint32		h = murmurhash32((uint32) a->i[0] + 1);

					MemoryContextSwitchTo(ps->row_cx);
					for (int i = 0; i < k->nkey; i++)
					{
						bool		isnull;
						Datum		d = slot_getattr((TupleTableSlot *) a->p[2], k->key_att[i], &isnull);
						uint32		x = isnull ? FIRST_NULL_HASH : DatumGetUInt32(FunctionCall1Coll(&ps->hashfn[i], k->key_coll[i], d));

						h = hash_combine(h, x);
					}
					a->u[0] = murmurhash32(h);
				}
				break;
			case 44: /* LOP_FIRST_SAME_HELD */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];

					MemoryContextSwitchTo(ps->row_cx);
					ExecStoreMinimalTuple((MinimalTuple) a->p[3], ps->held, false);
					a->u[0] = (uint64) first_same_group(ps, (const SiftAggFirstKeys *) a->p[1], (TupleTableSlot *) a->p[2], ps->held);
				}
				break;
			case 45: /* LOP_FIRST_BEFORE_HELD */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];
					const SiftAggFirstKeys *k = (const SiftAggFirstKeys *) a->p[1];
					bool		before = false;

					MemoryContextSwitchTo(ps->row_cx);
					for (int i = 0; i < k->nord; i++)
					{
						bool		an,
									bn;
						Datum		x = slot_getattr((TupleTableSlot *) a->p[2], k->ord_att[i], &an);
						Datum		y = slot_getattr(ps->held, k->ord_att[i], &bn);
						int			c = ApplySortComparator(x, an, y, bn, &ps->ss[i]);

						if (c != 0)
						{
							before = c < 0;
							break;
						}
					}
					a->u[0] = (uint64) before;
				}
				break;
			case 46: /* LOP_FIRST_COPY_MIN */
				MemoryContextSwitchTo((MemoryContext) a->p[0]);
				a->p[2] = ExecCopySlotMinimalTuple((TupleTableSlot *) a->p[1]);
				break;
			case 47: /* LOP_FIRST_SPILL_PUT */
				{
					void	  **part_io = (void **) a->p[1];

					MemoryContextSwitchTo((MemoryContext) a->p[0]);
					if (*part_io == NULL)
						*part_io = tuplestore_begin_heap(false, false, (int) a->i[0]);
					tuplestore_puttupleslot((Tuplestorestate *) *part_io, (TupleTableSlot *) a->p[2]);
				}
				break;
			case 48: /* LOP_FIRST_SORT_OFFER */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];
					TupleTableSlot *slot = (TupleTableSlot *) a->p[2];
					const int	natts = slot->tts_tupleDescriptor->natts;

					MemoryContextSwitchTo(ps->row_cx);
					slot_getallattrs(slot);
					ExecClearTuple(ps->sput);
					memcpy(ps->sput->tts_values, slot->tts_values, natts * sizeof(Datum));
					memcpy(ps->sput->tts_isnull, slot->tts_isnull, natts * sizeof(bool));
					ps->sput->tts_values[natts] = Int64GetDatum(a->i[0]);
					ps->sput->tts_isnull[natts] = false;
					ExecStoreVirtualTuple(ps->sput);
					sift_bsort_put_slot((SiftBlockSort *) a->p[1], ps->sput);
				}
				break;
			case 49: /* LOP_FIRST_SORT_NEXT */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];
					const SiftAggFirstKeys *k = (const SiftAggFirstKeys *) a->p[1];
					void	  **last_io = (void **) a->p[4];
					TupleTableSlot *slot = (TupleTableSlot *) a->p[5];
					bool		got = false;

					if (a->u[0] != 0)
						sift_bsort_finish((SiftBlockSort *) a->p[3]);
					for (;;)
					{
						bool		diff;

						if (!sift_bsort_get_slot((SiftBlockSort *) a->p[3], true, ps->sget))
							break;
						CHECK_FOR_INTERRUPTS();
						MemoryContextSwitchTo(ps->row_cx);
						diff = (*last_io == NULL);
						if (!diff)
						{
							ExecStoreMinimalTuple((MinimalTuple) *last_io, ps->held, false);
							diff = !first_same_group(ps, k, ps->sget, ps->held);
						}
						MemoryContextSwitchTo(saved_cx);
						MemoryContextReset(ps->row_cx);
						if (diff)
						{
							ExecClearTuple(ps->held);
							ExecClearTuple(slot);
							MemoryContextSwitchTo((MemoryContext) a->p[2]);
							if (*last_io != NULL)
								pfree(*last_io);
							slot_getallattrs(ps->sget);
							*last_io = sift_form_minimal_tuple(ps->desc, ps->sget->tts_values, ps->sget->tts_isnull);
							MemoryContextSwitchTo(saved_cx);
							ExecStoreMinimalTuple((MinimalTuple) *last_io, slot, false);
							got = true;
							break;
						}
					}
					a->u[1] = (uint64) got;
				}
				break;
			case 50: /* LOP_FIRST_TSTORE_GET */
				{
					FirstPgState *ps = (FirstPgState *) a->p[0];

					a->u[0] = (uint64) tuplestore_gettupleslot((Tuplestorestate *) a->p[1], true, false, ps->spilled);
					a->p[2] = ps->spilled;
				}
				break;
			case 53: /* LOP_PS_VARSTR_CMP */
				a->i[2] = varstr_cmp((const char *) a->p[0], (int) a->i[0], (const char *) a->p[1], (int) a->i[1], (Oid) a->u[0]);
				break;
			case 54: /* LOP_PS_DATUM_CMP */
				a->i[0] = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) a->p[0], (Oid) a->u[0], (Datum) a->u[1], (Datum) a->u[2]));
				break;
			case 55: /* LOP_PS_INIT_DATUM_COL */
				{
					TypeCacheEntry *te = lookup_type_cache(getBaseType((Oid) a->u[0]), TYPECACHE_CMP_PROC_FINFO);
					FmgrInfo   *fn = NULL;

					if (OidIsValid(te->cmp_proc))
					{
						fn = MemoryContextAllocZero((MemoryContext) a->p[0], sizeof(FmgrInfo));
						fmgr_info_copy(fn, &te->cmp_proc_finfo, (MemoryContext) a->p[0]);
					}
					a->i[0] = te->typlen;
					a->u[1] = te->typbyval;
					a->p[1] = fn;
				}
				break;
			case 56: /* LOP_PS_SRC_NEXT */
				a->u[0] = (uint64) ((SiftAggSource *) a->p[0])->next((SiftAggSource *) a->p[0], (SiftAggBatch *) a->p[1]);
				break;
			case 57: /* LOP_PS_SPILL_OP */
				if (a->u[0] == 0)
					a->p[2] = sift_win_spill_begin((MemoryContext) a->p[0], (const SiftWinPsSpec *) a->p[1], a->u[1]);
				else if (a->u[0] == 1)
					sift_win_spill_put((SiftWinSpill *) a->p[0], a->u[1], (const uint8 *) a->p[1], (const char *const *) a->p[2]);
				else if (a->u[0] == 2)
					sift_win_spill_sort((SiftWinSpill *) a->p[0]);
				else
					a->u[2] = sift_win_spill_read((SiftWinSpill *) a->p[0], (uint16) a->u[1], (SiftWinSpillOut *) a->p[1]);
				break;
			case 58: /* LOP_GTOPK_INIT */
				{
					const int	nitems = (int) a->i[0];
					const SiftAggTopKItem *items = (const SiftAggTopKItem *) a->p[2];
					SortSupportData *ss = MemoryContextAllocZero((MemoryContext) a->p[0], Max(nitems, 1) * sizeof(SortSupportData));

					for (int i = 0; i < nitems; i++)
					{
						ss[i] = (SortSupportData) {.ssup_cxt = (MemoryContext) a->p[0], .ssup_collation = items[i].collid,
							.ssup_nulls_first = items[i].nulls_first, .ssup_attno = items[i].pos + 1};
						PrepareSortSupportFromOrderingOp(items[i].sortop, &ss[i]);
					}
					a->i[1] = ((TupleDesc) a->p[1])->natts;
					a->p[3] = ss;
				}
				break;
			case 59: /* LOP_GTOPK_CMP */
				if (a->u[0] == 0)
					a->i[1] = ApplySortComparator((Datum) a->u[1], a->u[2] != 0, (Datum) a->u[3], a->u[4] != 0, &((SortSupportData *) a->p[0])[a->i[0]]);
				else if (a->u[0] == 1)
					a->i[1] = ((SiftTopKCompare) a->p[0])(a->p[1], (int) a->i[0], (Datum) a->u[1], a->u[2] != 0, (SortSupport) a->p[2]);
				else
				{
					bool		an = false;
					Datum		va = ((SiftTopKValue) a->p[0])(a->p[1], (int) a->i[0], &an);

					a->i[1] = ApplySortComparator(va, an, (Datum) a->u[1], a->u[2] != 0, (SortSupport) a->p[2]);
				}
				break;
			case 60: /* LOP_GTOPK_ROW */
				{
					TupleDesc	desc = (TupleDesc) a->p[0];
					const uint64 *values = (const uint64 *) a->p[1];
					const bool *isnull = (const bool *) a->p[2];

					if (a->u[0] == 0)
					{
						uint64		total = 0;

						for (int c = 0; c < desc->natts; c++)
							if (!isnull[c] && !TupleDescAttr(desc, c)->attbyval)
								total += MAXALIGN(datumGetSize((Datum) values[c], false, TupleDescAttr(desc, c)->attlen));
						if (total > MaxAllocSize)
							ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a row of an ORDER BY .. LIMIT of the groups is over 1 GB")));
						a->u[1] = total;
					}
					else
					{
						uint64	   *dv = (uint64 *) a->p[3];
						bool	   *dn = (bool *) a->p[4];
						uint8	   *vbuf = (uint8 *) a->p[5];
						uint32		at = 0;

						for (int c = 0; c < desc->natts; c++)
						{
							const Form_pg_attribute att = TupleDescAttr(desc, c);

							dn[c] = isnull[c];
							if (isnull[c])
								dv[c] = 0;
							else if (att->attbyval)
								dv[c] = values[c];
							else
							{
								const Size	sz = datumGetSize((Datum) values[c], false, att->attlen);

								memcpy(vbuf + at, DatumGetPointer((Datum) values[c]), sz);
								dv[c] = (uint64) PointerGetDatum(vbuf + at);
								at += MAXALIGN(sz);
							}
						}
					}
				}
				break;
			case 61: /* LOP_GTOPK_SORT */
				if (a->u[0] == 0)
				{
					const int	nitems = (int) a->i[0];
					const SiftAggTopKItem *items = (const SiftAggTopKItem *) a->p[2];
					const uint32 k = (uint32) a->u[1];
					const bool	ties = a->u[2] != 0;
					AttrNumber	att[SIFT_AGG_MAX_TOPK_ITEMS];
					Oid			op[SIFT_AGG_MAX_TOPK_ITEMS],
								coll[SIFT_AGG_MAX_TOPK_ITEMS];
					bool		nf[SIFT_AGG_MAX_TOPK_ITEMS];
					Tuplesortstate *s;

					MemoryContextSwitchTo((MemoryContext) a->p[0]);
					for (int i = 0; i < nitems; i++)
					{
						att[i] = (AttrNumber) (items[i].pos + 1);
						op[i] = items[i].sortop;
						coll[i] = items[i].collid;
						nf[i] = items[i].nulls_first;
					}
					s = tuplesort_begin_heap((TupleDesc) a->p[1], nitems, att, op, coll, nf, work_mem, NULL,
											 (ties || k > INT_MAX) ? TUPLESORT_NONE : TUPLESORT_ALLOWBOUNDED);
					if (!ties && k <= INT_MAX)
						tuplesort_set_bound(s, k);
					a->p[3] = s;
					a->p[4] = MakeSingleTupleTableSlot((TupleDesc) a->p[1], &TTSOpsVirtual);
					a->p[5] = MakeSingleTupleTableSlot((TupleDesc) a->p[1], &TTSOpsMinimalTuple);
				}
				else if (a->u[0] == 1)
				{
					TupleTableSlot *in = (TupleTableSlot *) a->p[1];

					ExecClearTuple(in);
					memcpy(in->tts_values, a->p[2], (size_t) a->i[0] * sizeof(Datum));
					memcpy(in->tts_isnull, a->p[3], (size_t) a->i[0] * sizeof(bool));
					ExecStoreVirtualTuple(in);
					tuplesort_puttupleslot((Tuplesortstate *) a->p[0], in);
				}
				else
				{
					TupleTableSlot *sl = (TupleTableSlot *) a->p[1];

					tuplesort_gettupleslot((Tuplesortstate *) a->p[0], true, false, sl, NULL);
					slot_getallattrs(sl);
					a->p[2] = sl->tts_values;
					a->p[3] = sl->tts_isnull;
				}
				break;
			case 62: /* LOP_TOPK_HAVING */
				{
					TupleTableSlot *slot = (TupleTableSlot *) a->p[2];
					ExprContext *ec = (ExprContext *) a->p[1];

					ExecClearTuple(slot);
					memcpy(slot->tts_values, a->p[3], (size_t) a->i[0] * sizeof(Datum));
					memcpy(slot->tts_isnull, a->p[4], (size_t) a->i[0] * sizeof(bool));
					ExecStoreVirtualTuple(slot);
					ec->ecxt_scantuple = slot;
					a->u[0] = (uint64) ExecQual((ExprState *) a->p[0], ec);
					ResetExprContext(ec);
				}
				break;
			case 63: /* LOP_ROWS_INIT */
				{
					const SiftAggSpec *spec = (const SiftAggSpec *) a->p[1];
					Oid		   *base_typid = (Oid *) a->p[2];
					TupleDesc	desc;
					uint32		ti = 0;
					bool		dflag = false;

					MemoryContextSwitchTo((MemoryContext) a->p[0]);
					desc = CreateTemplateTupleDesc(spec->nkeys + 1);
					for (int i = 0; i < spec->nkeys; i++)
					{
						TupleDescInitEntry(desc, i + 1, NULL, spec->key[i].typid, -1, 0);
						base_typid[i] = getBaseType(spec->key[i].typid);
					}
					TupleDescInitEntry(desc, spec->nkeys + 1, NULL, INT8OID, -1, 0);
					sift_tupdesc_finalize(desc);
					for (int i = 0; i < spec->ntopk; i++)
					{
						const SiftAggTopKItem *item = &spec->topk_item[i];
						const Oid	cmp = get_opcode(item->sortop);
						const Oid	kt = spec->key[item->pos].typid;

						if ((kt == TEXTOID || kt == VARCHAROID) && (cmp == F_TEXT_LT || cmp == F_TEXT_GT))
							ti |= UINT32_C(1) << i;
					}
					a->u[2] = ti;
					a->u[3] = (uint64) r3_simd_key0_op(base_typid[spec->topk_item[0].pos], get_opcode(spec->topk_item[0].sortop), &dflag);
					if (a->u[0] != 0 || a->u[1] != 0)
					{
						Oid			opf,
									opci;
						SiftCmpStrategy cmptype;

						get_ordering_op_properties(spec->topk_item[0].sortop, &opf, &opci, &cmptype);
						dflag = (cmptype == SIFT_CMP_GT);
					}
					a->u[4] = (uint64) dflag;
					a->p[3] = desc;
					if (spec->topk == SIFT_AGG_ROWS_ALL)
					{
						AttrNumber	cols[SIFT_AGG_MAX_TOPK_ITEMS];
						Oid			ops[SIFT_AGG_MAX_TOPK_ITEMS],
									colls[SIFT_AGG_MAX_TOPK_ITEMS];
						bool		nf[SIFT_AGG_MAX_TOPK_ITEMS];

						for (int i = 0; i < spec->ntopk; i++)
						{
							cols[i] = (AttrNumber) (spec->topk_item[i].pos + 1);
							ops[i] = spec->topk_item[i].sortop;
							colls[i] = spec->topk_item[i].collid;
							nf[i] = spec->topk_item[i].nulls_first;
						}
						a->p[4] = sift_bsort_begin_tuple((MemoryContext) a->p[0], desc, spec->ntopk, cols, ops, colls, nf, (uint64) work_mem * 1024, -1, false);
						a->p[5] = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
						a->p[6] = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
					}
					a->p[7] = sift_mem_allocset_create((MemoryContext) a->p[0], "sift agg rows");
				}
				break;
			case 64: /* LOP_ROWS_BSORT */
				if (a->u[0] == 0)
				{
					TupleTableSlot *in = (TupleTableSlot *) a->p[1];

					ExecClearTuple(in);
					memcpy(in->tts_values, a->p[2], (size_t) a->i[0] * sizeof(Datum));
					memcpy(in->tts_isnull, a->p[3], (size_t) a->i[0] * sizeof(bool));
					sift_bsort_put_slot((SiftBlockSort *) a->p[0], ExecStoreVirtualTuple(in));
				}
				else if (a->u[0] == 1)
					sift_bsort_finish((SiftBlockSort *) a->p[0]);
				else if (a->u[0] == 2)
				{
					TupleTableSlot *out = (TupleTableSlot *) a->p[1];
					bool		got = sift_bsort_get_slot((SiftBlockSort *) a->p[0], true, out);

					if (got)
					{
						slot_getallattrs(out);
						memcpy(a->p[2], out->tts_values, (size_t) a->i[0] * sizeof(Datum));
						memcpy(a->p[3], out->tts_isnull, (size_t) a->i[0] * sizeof(bool));
					}
					a->u[1] = (uint64) got;
				}
				else
					sift_bsort_skip((SiftBlockSort *) a->p[0], a->i[0]);
				break;
			case 65: /* LOP_ROWS_DATUM */
				if (a->u[0] == 0)
					a->u[2] = (uint64) r3_text_datum_raw((const uint8 *) a->p[0], (uint32) a->u[1], (char *) a->p[1]);
				else
				{
					bool		isn = false;

					a->u[3] = (uint64) r3_key_datum_raw((const SiftAggSpec *) a->p[0], (Oid) a->u[1], (int) a->i[0],
														(const SiftVec *) a->p[1], (uint16) a->u[2], &isn, (char *) a->p[2]);
					a->u[4] = (uint64) isn;
				}
				break;
		default:
			sift_agg_leaf_op_two(op, a, saved_cx);
			break;
	}
}
