/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#ifdef SIFT_TESTING
#include "core/test_phase.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/first/ffi.h"
#include "agg/gen/gen.h"
#include "agg/group/ffi.h"
#include "agg/order/ffi.h"
#include "agg/par/par.h"
#include "agg/plan/ffi.h"
#include "agg/two/ffi.h"
#include "agg/vexpr/ext.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "host_pg/ffi_pg.h"
#include "host_pg/agg_exec_pg_group.h"
#define FIRST_NULL_HASH 0x2545F491
#define SHORT_TEXT_MAX 126
typedef struct R3RowCand
{
	const SiftAggRows *r;
	SiftVec *const *keyvec;
	uint16 row;
	char sbuf[SHORT_TEXT_MAX + 1];
} R3RowCand;
typedef struct R3RowsPrefix
{
	const SiftAggSpec *spec;
	SiftAggTopKRun *run;
	SiftBlockSort *sort;
	TupleTableSlot *in, *out;
	MemoryContext tmp;
	Datum values[SIFT_AGG_MAX_KEYS + 1];
	bool isnull[SIFT_AGG_MAX_KEYS + 1];
	Oid base_typid[SIFT_AGG_MAX_KEYS];
	char sbuf[SIFT_AGG_MAX_KEYS][SHORT_TEXT_MAX + 1];
	SiftF2Bound bound;
	SiftAtomicBound *shared_bound;
	bool bounded, by_code, simd_key0;
	uint32 text_items;
} R3RowsPrefix;
extern void sift_rs_rows_text_at(const SiftVec *v, uint16 row, const uint8 **ptr_out, uint32 *len_out);
extern SiftTopKCompare sift_r3_rows_cand_compare_fn(void);
static Datum
r3_text_datum_raw(const uint8 *p, uint32 len, char *sbuf)
{
	return len > SHORT_TEXT_MAX ? PointerGetDatum(cstring_to_text_with_len((const char *)p, (int)len))
								: (SET_VARSIZE_SHORT(sbuf, len + VARHDRSZ_SHORT),
								   memcpy(sbuf + VARHDRSZ_SHORT, p, len), PointerGetDatum(sbuf));
}
static Datum
r3_key_datum_raw(const SiftAggSpec *spec, Oid base_typid, int k, const SiftVec *v, uint16 row, bool *isnull,
				 char *sbuf)
{
	const SiftAggCol *c = &spec->key[k];
	if (v->type == SVEC_DICT32 ||
		((c->typid == TEXTOID || c->typid == VARCHAROID) && v->type == SVEC_STRVIEW))
	{
		uint32 len = 0;
		const uint8 *p = NULL;
		if ((*isnull = !is_valid(v, row)))
			return (Datum)0;
		return sift_rs_rows_text_at(v, row, &p, &len), r3_text_datum_raw(p, len, sbuf);
	}
	return sift_agg_vec_datum(v, row, base_typid, c->scale, isnull);
}
static int
r3_rows_cand_compare(void *ctx, int item, Datum worst, bool worst_null, SortSupport order)
{
	R3RowCand *c = ctx;
	const R3RowsPrefix *r = (const R3RowsPrefix *)c->r;
	const int pos = r->spec->topk_item[item].pos;
	const SiftVec *v = c->keyvec[pos];
	bool isnull;
	if (((r->text_items >> item) & 1) && (v->type == SVEC_STRVIEW || v->type == SVEC_DICT32))
	{
		uint32 len = 0;
		const uint8 *bytes = NULL;
		const text *other;
		int res;
		if ((isnull = !is_valid(v, c->row)) || worst_null)
			return ApplySortComparator(0, isnull, worst, worst_null, order);
		sift_rs_rows_text_at(v, c->row, &bytes, &len), other = DatumGetTextPP(worst);
		res = varstr_cmp((const char *)bytes, len, VARDATA_ANY(other), VARSIZE_ANY_EXHDR(other),
						 order->ssup_collation);
		return order->ssup_reverse ? INVERT_COMPARE_RESULT(res) : res;
	}
	Datum a = r3_key_datum_raw(r->spec, r->base_typid[pos], pos, v, c->row, &isnull, c->sbuf);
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
		bool an, bn;
		Datum x = slot_getattr(a, k->key_att[i], &an), y = slot_getattr(b, k->key_att[i], &bn);
		if (an != bn || (!an && !DatumGetBool(FunctionCall2Coll(&ps->eqfn[i], k->key_coll[i], x, y))))
			return false;
	}
	return true;
}
static bool
r3_simd_key0_op(Oid base, Oid op, bool *desc)
{
	static const struct
	{
		Oid t, lt, gt;
	} ops[] = {{INT2OID, F_INT2LT, F_INT2GT},
			   {INT4OID, F_INT4LT, F_INT4GT},
			   {DATEOID, F_DATE_LT, F_DATE_GT},
			   {INT8OID, F_INT8LT, F_INT8GT},
			   {TIMESTAMPOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT},
			   {TIMESTAMPTZOID, F_TIMESTAMP_LT, F_TIMESTAMP_GT},
			   {TIMEOID, F_TIME_LT, F_TIME_GT},
			   {FLOAT4OID, F_FLOAT4LT, F_FLOAT4GT},
			   {FLOAT8OID, F_FLOAT8LT, F_FLOAT8GT}};
	for (int i = 0; i < (int)lengthof(ops); i++)
		if (ops[i].t == base)
			return (op == ops[i].lt || op == ops[i].gt) ? ((*desc = (op == ops[i].gt)), true) : false;
	return false;
}

extern SiftStatus sift_pg_first_init(void *ptr0, TupleDesc ptr1, void *ptr2, void **ptr3, SiftErrBuf *err);
SiftStatus
sift_pg_first_init(void *ptr0, TupleDesc ptr1, void *ptr2, void **ptr3, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		const SiftAggFirstKeys *k = ptr2;
		TupleDesc td = ptr1;
		FirstPgState *ps;
		{
			MemoryContextSwitchTo(ptr0);
			ps = palloc0(sizeof(FirstPgState));
			ps->desc = td;
		}
		for (int i = 0; i < k->nkey; i++)
		{
			Oid l, r;
			SIFT_INVARIANT(get_op_hash_functions(k->key_eqop[i], &l, &r),
						   "the planner offers a DISTINCT ON of columns whose equality has a hash function");
			{
				fmgr_info(l, &ps->hashfn[i]);
				fmgr_info(get_opcode(k->key_eqop[i]), &ps->eqfn[i]);
			}
		}
		for (int i = 0; i < k->nord; i++)
		{
			ps->ss[i] = (SortSupportData){.ssup_cxt = ptr0,
										  .ssup_collation = k->ord_coll[i],
										  .ssup_nulls_first = k->ord_nulls_first[i],
										  .ssup_attno = k->ord_att[i]};
			PrepareSortSupportFromOrderingOp(k->ord_sortop[i], &ps->ss[i]);
		}
		{
			ps->held = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
			ps->spilled = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
			ps->sdesc = CreateTemplateTupleDesc(td->natts + 1);
		}
		for (int i = 1; i <= td->natts; i++)
			TupleDescCopyEntry(ps->sdesc, i, td, i);
		{
			TupleDescInitEntry(ps->sdesc, td->natts + 1, "seq", INT8OID, -1, 0);
			sift_tupdesc_finalize(ps->sdesc);
		}
		{
			ps->sput = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsVirtual);
			ps->sget = MakeSingleTupleTableSlot(ps->sdesc, &TTSOpsMinimalTuple);
			ps->row_cx = sift_mem_allocset_create(ptr0, "sift agg first row");
			(*ptr3) = ps;
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_pass_new(void *ptr0, void *ptr1, void *ptr2, void **ptr3, void **ptr4,
										 uint64 value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_first_pass_new(void *ptr0, void *ptr1, void *ptr2, void **ptr3, void **ptr4, uint64 value0,
					   uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		FirstPgState *ps = ptr1;
		const SiftAggFirstKeys *k = ptr2;
		MemoryContext cx = sift_mem_allocset_create(ptr0, "sift agg first pass");
		SiftBlockSort *sort = NULL;
		if (value1 != 0)
		{
			const int n = k->nkey + k->nord + 1;
			AttrNumber att[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			Oid sop[SIFT_AGG_FIRST_MAX_COLS * 2 + 1], coll[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			bool nf[SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
			MemoryContextSwitchTo(cx);
			for (int i = 0; i < k->nkey; i++)
			{
				att[i] = k->key_att[i];
				sop[i] = k->key_sortop[i];
				coll[i] = k->key_coll[i];
				nf[i] = k->key_nulls_first[i];
			}
			for (int i = 0; i < k->nord; i++)
			{
				att[k->nkey + i] = k->ord_att[i];
				sop[k->nkey + i] = k->ord_sortop[i];
				coll[k->nkey + i] = k->ord_coll[i];
				nf[k->nkey + i] = k->ord_nulls_first[i];
			}
			{
				att[n - 1] = (AttrNumber)ps->sdesc->natts;
				sop[n - 1] = Int8LessOperator;
				coll[n - 1] = InvalidOid;
				nf[n - 1] = false;
			}
			sort = sift_bsort_begin_tuple(cx, ps->sdesc, n, att, sop, coll, nf, value0, -1, false);
		}
		{
			(*ptr3) = cx;
			(*ptr4) = sort;
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_row_hash(int64 num0, void *ptr0, void *ptr1, void *ptr2, uint64 *value0,
										 SiftErrBuf *err);
SiftStatus
sift_pg_first_row_hash(int64 num0, void *ptr0, void *ptr1, void *ptr2, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		FirstPgState *ps = ptr0;
		const SiftAggFirstKeys *k = ptr1;
		uint32 h = murmurhash32((uint32)num0 + 1);
		MemoryContextSwitchTo(ps->row_cx);
		for (int i = 0; i < k->nkey; i++)
		{
			bool isn;
			Datum d = slot_getattr(ptr2, k->key_att[i], &isn);
			h = hash_combine(h, isn ? FIRST_NULL_HASH
									: DatumGetUInt32(FunctionCall1Coll(&ps->hashfn[i], k->key_coll[i], d)));
		}
		(*value0) = murmurhash32(h);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_before_held(void *ptr0, void *ptr1, void *ptr2, uint64 *value0,
											SiftErrBuf *err);
SiftStatus
sift_pg_first_before_held(void *ptr0, void *ptr1, void *ptr2, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		FirstPgState *ps = ptr0;
		const SiftAggFirstKeys *k = ptr1;
		bool bef = false;
		MemoryContextSwitchTo(ps->row_cx);
		for (int i = 0; i < k->nord; i++)
		{
			bool an, bn;
			Datum x = slot_getattr(ptr2, k->ord_att[i], &an), y = slot_getattr(ps->held, k->ord_att[i], &bn);
			int c = ApplySortComparator(x, an, y, bn, &ps->ss[i]);
			if (c != 0)
			{
				bef = c < 0;
				break;
			}
		}
		(*value0) = bef;
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_sort_offer(int64 num0, void *ptr0, void *ptr1, void *ptr2, SiftErrBuf *err);
SiftStatus
sift_pg_first_sort_offer(int64 num0, void *ptr0, void *ptr1, void *ptr2, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		FirstPgState *ps = ptr0;
		TupleTableSlot *sl = ptr2;
		const int na = sl->tts_tupleDescriptor->natts;
		{
			MemoryContextSwitchTo(ps->row_cx);
			slot_getallattrs(sl);
			ExecClearTuple(ps->sput);
		}
		{
			memcpy(ps->sput->tts_values, sl->tts_values, na * sizeof(Datum));
			memcpy(ps->sput->tts_isnull, sl->tts_isnull, na * sizeof(bool));
		}
		{
			ps->sput->tts_values[na] = Int64GetDatum(num0);
			ps->sput->tts_isnull[na] = false;
			ExecStoreVirtualTuple(ps->sput);
			sift_bsort_put_slot(ptr1, ps->sput);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_sort_next(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4,
										  void *ptr5, uint64 value0, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_first_sort_next(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, void *ptr5, uint64 value0,
						uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		FirstPgState *ps = ptr0;
		void **last = ptr4;
		TupleTableSlot *sl = ptr5;
		bool got = false;
		if (value0 != 0)
			sift_bsort_finish(ptr3);
		while (sift_bsort_get_slot(ptr3, true, ps->sget))
		{
			bool diff;
			CHECK_FOR_INTERRUPTS();
			MemoryContextSwitchTo(ps->row_cx);
			diff = *last == NULL || (ExecStoreMinimalTuple(*last, ps->held, false),
									 !first_same_group(ps, ptr1, ps->sget, ps->held));
			{
				MemoryContextSwitchTo(saved_cx);
				MemoryContextReset(ps->row_cx);
			}
			if (diff)
			{
				{
					ExecClearTuple(ps->held);
					ExecClearTuple(sl);
					MemoryContextSwitchTo(ptr2);
				}
				if (*last)
					pfree(*last);
				{
					slot_getallattrs(ps->sget);
					*last = sift_form_minimal_tuple(ps->desc, ps->sget->tts_values, ps->sget->tts_isnull);
				}
				{
					MemoryContextSwitchTo(saved_cx);
					ExecStoreMinimalTuple(*last, sl, false);
					got = true;
				}
				break;
			}
		}
		(*value1) = got;
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_gtopk_init(int64 num0, int64 *num1, void *ptr0, void *ptr1, void *ptr2, void **ptr3,
									 SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_init(int64 num0, int64 *num1, void *ptr0, void *ptr1, void *ptr2, void **ptr3, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const SiftAggTopKItem *it = ptr2;
		SortSupportData *ss = MemoryContextAllocZero(ptr0, Max((int)num0, 1) * sizeof(SortSupportData));
		for (int i = 0; i < (int)num0; i++)
		{
			ss[i] = (SortSupportData){.ssup_cxt = ptr0,
									  .ssup_collation = it[i].collid,
									  .ssup_nulls_first = it[i].nulls_first,
									  .ssup_attno = it[i].pos + 1};
			PrepareSortSupportFromOrderingOp(it[i].sortop, &ss[i]);
		}
		{
			(*num1) = ((TupleDesc)ptr1)->natts;
			(*ptr3) = ss;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gtopk_row(TupleDesc ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4,
									void *ptr5, uint64 value0, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_row(TupleDesc ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, void *ptr5, uint64 value0,
				  uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		TupleDesc d = ptr0;
		const uint64 *v = ptr1;
		const bool *nl = ptr2;
		if (value0 == 0)
		{
			uint64 tot = 0;
			for (int c = 0; c < d->natts; c++)
				if (!nl[c] && !TupleDescAttr(d, c)->attbyval)
					tot += MAXALIGN(datumGetSize((Datum)v[c], false, TupleDescAttr(d, c)->attlen));
			if (tot > MaxAllocSize)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("a row of an ORDER BY .. LIMIT of the groups is over 1 GB"),
								errhint("Select fewer or narrower columns.")));
			(*value1) = tot;
		}
		else
		{
			uint64 *dv = ptr3;
			bool *dn = ptr4;
			uint8 *vb = ptr5;
			uint32 at = 0;
			for (int c = 0; c < d->natts; c++)
			{
				const Form_pg_attribute att = TupleDescAttr(d, c);
				dn[c] = nl[c];
				if (nl[c] || att->attbyval)
					dv[c] = nl[c] ? 0 : v[c];
				else
				{
					const Size sz = datumGetSize((Datum)v[c], false, att->attlen);
					{
						memcpy(vb + at, DatumGetPointer((Datum)v[c]), sz);
						dv[c] = (uint64)PointerGetDatum(vb + at);
						at += MAXALIGN(sz);
					}
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gtopk_sort_init(int64 num0, void *ptr0, void *ptr1, void *ptr2, void **ptr3,
										  void **ptr4, void **ptr5, uint64 value1, uint64 value2,
										  SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_sort_init(int64 num0, void *ptr0, void *ptr1, void *ptr2, void **ptr3, void **ptr4, void **ptr5,
						uint64 value1, uint64 value2, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		const SiftAggTopKItem *it = ptr2;
		const uint32 k = (uint32)value1;
		const bool ties = value2 != 0;
		AttrNumber att[SIFT_AGG_MAX_TOPK_ITEMS];
		Oid sop[SIFT_AGG_MAX_TOPK_ITEMS], coll[SIFT_AGG_MAX_TOPK_ITEMS];
		bool nf[SIFT_AGG_MAX_TOPK_ITEMS];
		Tuplesortstate *s;
		MemoryContextSwitchTo(ptr0);
		for (int i = 0; i < (int)num0; i++)
		{
			att[i] = (AttrNumber)(it[i].pos + 1);
			sop[i] = it[i].sortop;
			coll[i] = it[i].collid;
			nf[i] = it[i].nulls_first;
		}
		s = tuplesort_begin_heap(ptr1, (int)num0, att, sop, coll, nf, work_mem, NULL,
								 (ties || k > INT_MAX) ? TUPLESORT_NONE : TUPLESORT_ALLOWBOUNDED);
		if (!ties && k <= INT_MAX)
			tuplesort_set_bound(s, k);
		{
			(*ptr3) = s;
			(*ptr4) = MakeSingleTupleTableSlot(ptr1, &TTSOpsVirtual);
			(*ptr5) = MakeSingleTupleTableSlot(ptr1, &TTSOpsMinimalTuple);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_rows_init(void *ptr0, void *ptr1, void *ptr2, void **ptr3, void **ptr4, void **ptr5,
									void **ptr6, void **ptr7, uint64 value0, uint64 value1, uint64 *value2,
									uint64 *value3, uint64 *value4, SiftErrBuf *err);
SiftStatus
sift_pg_rows_init(void *ptr0, void *ptr1, void *ptr2, void **ptr3, void **ptr4, void **ptr5, void **ptr6,
				  void **ptr7, uint64 value0, uint64 value1, uint64 *value2, uint64 *value3, uint64 *value4,
				  SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		const SiftAggSpec *sp = ptr1;
		Oid *bt = ptr2;
		TupleDesc d;
		uint32 ti = 0;
		bool df = false;
		{
			MemoryContextSwitchTo(ptr0);
			d = CreateTemplateTupleDesc(sp->nkeys + 1);
		}
		for (int i = 0; i < sp->nkeys; i++)
		{
			TupleDescInitEntry(d, i + 1, NULL, sp->key[i].typid, -1, 0);
			bt[i] = getBaseType(sp->key[i].typid);
		}
		{
			TupleDescInitEntry(d, sp->nkeys + 1, NULL, INT8OID, -1, 0);
			sift_tupdesc_finalize(d);
		}
		for (int i = 0; i < sp->ntopk; i++)
		{
			const Oid cmp = get_opcode(sp->topk_item[i].sortop), kt = sp->key[sp->topk_item[i].pos].typid;
			if ((kt == TEXTOID || kt == VARCHAROID) && (cmp == F_TEXT_LT || cmp == F_TEXT_GT))
				ti |= UINT32_C(1) << i;
		}
		{
			(*value2) = ti;
			(*value3) = r3_simd_key0_op(bt[sp->topk_item[0].pos], get_opcode(sp->topk_item[0].sortop), &df);
		}
		if (value0 != 0 || value1 != 0)
		{
			Oid of, oc;
			SiftCmpStrategy ct;
			{
				get_ordering_op_properties(sp->topk_item[0].sortop, &of, &oc, &ct);
				df = (ct == SIFT_CMP_GT);
			}
		}
		{
			(*value4) = df;
			(*ptr3) = d;
			(*ptr7) = sift_mem_allocset_create(ptr0, "sift agg rows");
		}
		if (sp->topk == SIFT_AGG_ROWS_ALL)
		{
			AttrNumber cols[SIFT_AGG_MAX_TOPK_ITEMS];
			Oid ops[SIFT_AGG_MAX_TOPK_ITEMS], colls[SIFT_AGG_MAX_TOPK_ITEMS];
			bool nf[SIFT_AGG_MAX_TOPK_ITEMS];
			for (int i = 0; i < sp->ntopk; i++)
			{
				cols[i] = (AttrNumber)(sp->topk_item[i].pos + 1);
				ops[i] = sp->topk_item[i].sortop;
				colls[i] = sp->topk_item[i].collid;
				nf[i] = sp->topk_item[i].nulls_first;
			}
			{
				(*ptr4) = sift_bsort_begin_tuple(ptr0, d, sp->ntopk, cols, ops, colls, nf,
												 (uint64)work_mem * 1024, -1, false);
				(*ptr5) = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
				(*ptr6) = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
			}
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_ps_init_datum_col(int64 *num0, void *ptr0, void **ptr1, uint64 value0,
											uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_ps_init_datum_col(int64 *num0, void *ptr0, void **ptr1, uint64 value0, uint64 *value1,
						  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		TypeCacheEntry *te = lookup_type_cache(getBaseType((Oid)value0), TYPECACHE_CMP_PROC_FINFO);
		FmgrInfo *fn = OidIsValid(te->cmp_proc) ? MemoryContextAllocZero(ptr0, sizeof(FmgrInfo)) : NULL;
		if (fn)
			fmgr_info_copy(fn, &te->cmp_proc_finfo, ptr0);
		{
			(*num0) = te->typlen;
			(*value1) = te->typbyval;
			(*ptr1) = fn;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gtopk_cmp(int64 num0, int64 *num1, void *ptr0, void *ptr1, void *ptr2,
									uint64 value0, uint64 value1, uint64 value2, uint64 value3, uint64 value4,
									SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_cmp(int64 num0, int64 *num1, void *ptr0, void *ptr1, void *ptr2, uint64 value0, uint64 value1,
				  uint64 value2, uint64 value3, uint64 value4, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool an = false;
		Datum av = value0 > 1 ? ((SiftTopKValue)ptr0)(ptr1, (int)num0, &an) : (Datum)0;
		(*num1) = value0 == 0	? ApplySortComparator((Datum)value1, value2 != 0, (Datum)value3, value4 != 0,
													  &((SortSupportData *)ptr0)[num0])
				  : value0 == 1 ? ((SiftTopKCompare)ptr0)(ptr1, (int)num0, (Datum)value1, value2 != 0, ptr2)
								: ApplySortComparator(av, an, (Datum)value1, value2 != 0, ptr2);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_first_same_held(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 *value0,
										  SiftErrBuf *err);
SiftStatus
sift_pg_first_same_held(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextSwitchTo(((FirstPgState *)ptr0)->row_cx);
		ExecStoreMinimalTuple(ptr3, ((FirstPgState *)ptr0)->held, false);
		(*value0) = first_same_group(ptr0, ptr1, ptr2, ((FirstPgState *)ptr0)->held);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_first_tstore_get(void *ptr0, void *ptr1, void **ptr2, uint64 *value0,
										   SiftErrBuf *err);
SiftStatus
sift_pg_first_tstore_get(void *ptr0, void *ptr1, void **ptr2, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*value0) = tuplestore_gettupleslot(ptr1, true, false, ((FirstPgState *)ptr0)->spilled);
		(*ptr2) = ((FirstPgState *)ptr0)->spilled;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gtopk_sort_put(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3,
										 SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_sort_put(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ExecClearTuple(ptr1);
		memcpy(((TupleTableSlot *)ptr1)->tts_values, ptr2, (size_t)num0 * sizeof(Datum));
		memcpy(((TupleTableSlot *)ptr1)->tts_isnull, ptr3, (size_t)num0 * sizeof(bool));
		ExecStoreVirtualTuple(ptr1);
		tuplesort_puttupleslot(ptr0, ptr1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gtopk_sort_get(void *ptr0, void *ptr1, void **ptr2, void **ptr3, SiftErrBuf *err);
SiftStatus
sift_pg_gtopk_sort_get(void *ptr0, void *ptr1, void **ptr2, void **ptr3, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		tuplesort_gettupleslot(ptr0, true, false, ptr1, NULL);
		slot_getallattrs(ptr1);
		(*ptr2) = ((TupleTableSlot *)ptr1)->tts_values;
		(*ptr3) = ((TupleTableSlot *)ptr1)->tts_isnull;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_topk_having(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4,
									  uint64 *value0, SiftErrBuf *err);
SiftStatus
sift_pg_topk_having(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, uint64 *value0,
					SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ExecClearTuple(ptr2);
		memcpy(((TupleTableSlot *)ptr2)->tts_values, ptr3, (size_t)num0 * sizeof(Datum));
		memcpy(((TupleTableSlot *)ptr2)->tts_isnull, ptr4, (size_t)num0 * sizeof(bool));
		ExecStoreVirtualTuple(ptr2);
		((ExprContext *)ptr1)->ecxt_scantuple = ptr2;
		(*value0) = ExecQual(ptr0, ptr1);
		ResetExprContext((ExprContext *)ptr1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_bsort_put(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3,
										 SiftErrBuf *err);
SiftStatus
sift_pg_rows_bsort_put(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ExecClearTuple(ptr1);
		memcpy(((TupleTableSlot *)ptr1)->tts_values, ptr2, (size_t)num0 * sizeof(Datum));
		memcpy(((TupleTableSlot *)ptr1)->tts_isnull, ptr3, (size_t)num0 * sizeof(bool));
		sift_bsort_put_slot(ptr0, ExecStoreVirtualTuple(ptr1));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_bsort_finish(void *ptr0, SiftErrBuf *err);
SiftStatus
sift_pg_rows_bsort_finish(void *ptr0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_bsort_finish(ptr0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_bsort_get(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3,
										 uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_rows_bsort_get(int64 num0, void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 *value1,
					   SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		((*value1) = sift_bsort_get_slot(ptr0, true, ptr1))
			? (slot_getallattrs(ptr1),
			   memcpy(ptr2, ((TupleTableSlot *)ptr1)->tts_values, (size_t)num0 * sizeof(Datum)),
			   memcpy(ptr3, ((TupleTableSlot *)ptr1)->tts_isnull, (size_t)num0 * sizeof(bool)), 0)
			: 0;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_bsort_skip(int64 num0, void *ptr0, SiftErrBuf *err);
SiftStatus
sift_pg_rows_bsort_skip(int64 num0, void *ptr0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_bsort_skip(ptr0, num0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_datum_text(void *ptr0, void *ptr1, uint64 value1, uint64 *value2,
										  SiftErrBuf *err);
SiftStatus
sift_pg_rows_datum_text(void *ptr0, void *ptr1, uint64 value1, uint64 *value2, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*value2) = (uint64)r3_text_datum_raw(ptr0, (uint32)value1, ptr1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rows_datum_key(int64 num0, void *ptr0, void *ptr1, void *ptr2, uint64 value1,
										 uint64 value2, uint64 *value3, uint64 *value4, SiftErrBuf *err);
SiftStatus
sift_pg_rows_datum_key(int64 num0, void *ptr0, void *ptr1, void *ptr2, uint64 value1, uint64 value2,
					   uint64 *value3, uint64 *value4, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool an = false;
		(*value3) = (uint64)r3_key_datum_raw(ptr0, (Oid)value1, (int)num0, ptr1, (uint16)value2, &an, ptr2);
		(*value4) = an;
	}
	SIFT_HOST_CATCH();
	return st;
}
