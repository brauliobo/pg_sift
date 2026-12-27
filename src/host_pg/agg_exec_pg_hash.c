/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include "core/pg.h"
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
#include "agg/gen/gen.h"
#include "agg/group/ffi.h"
#include "agg/par/par.h"
#include "agg/plan/ffi.h"
#include "agg/two/ffi.h"
#include "agg/expr/pg.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "host_pg/ffi_pg.h"
#include "host_pg/agg_exec_pg_group.h"

static inline uint32
sift_spill_part_of(uint64 hash, uint32 nparts)
{
	return (uint32) (hash >> 32) & (nparts - 1);
}


static inline uint32
sift_spill_level_part(uint64 hash, uint32 level, uint32 nparts)
{
	const uint64 mixed = level == 0 ? hash : sift_fmix64(hash + (uint64) level * SIFT_FIB64);

	return sift_spill_part_of(mixed, nparts);
}

static uint64
th_keys_hash(const R3TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull)
{
	uint64 hash = 0;
	for (int k = 0; k < h->nkeys; k++)
		out[k] = ExecEvalExpr(keys[k], h->pg_keys->econtext, &isnull[k]),
		hash = sift_fold64(
			hash, (uint64)(isnull[k] ? 0u : DatumGetUInt32(FunctionCall1Coll(&fns[k], h->coll[k], out[k]))));
	return sift_fmix64(hash);
}
static bool
th_can_match(const R3TwoHash *h, const bool *isnull)
{
	for (int k = 0; k < h->nkeys; k++)
		if (isnull[k] && !h->null_safe[k])
			return false;
	return true;
}
static bool
th_spine_eq_raw(const R3TwoHash *h, const R3HashRow *r0, const R3HashRow *r1)
{
	if (r0->hash != r1->hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
		if (r0->isnull[k] || r1->isnull[k])
		{
			if (!(h->null_safe[k] && r0->isnull[k] && r1->isnull[k]))
				return false;
		}
		else if (OidIsValid(h->pg_keys->spine_eq[k].fn_oid) &&
				 !DatumGetBool(
					 FunctionCall2Coll(&h->pg_keys->spine_eq[k], h->coll[k], r0->key[k], r1->key[k])))
			return false;
	return true;
}

extern SiftStatus sift_pg_th_init(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4,
								  SiftErrBuf *err);
SiftStatus
sift_pg_th_init(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		List *dim = ptr0, *ck = lsecond(dim), *sk = lthird(dim), *ol = lfourth(dim), *ops = linitial(ol),
			 *colls = lsecond(ol), *ns = lthird(ol);
		R3TwoHash *h = ptr4;
		R3TwoHashPg *pg;
		int nk = list_length(ck);
		{
			MemoryContextSwitchTo(ptr3);
			pg = palloc0(sizeof(R3TwoHashPg));
		}
		{
			h->left = (intVal(linitial(dim)) == TWO_DIM_SPINE_LEFT);
			h->budget = sift_hash_budget();
			h->rows_cx = sift_mem_allocset_create(ptr3, "sift spine rows");
			h->eval_cx = AllocSetContextCreate(ptr3, "sift spine keys", ALLOCSET_SMALL_SIZES);
			h->probe_cx = AllocSetContextCreate(ptr3, "sift spine probe", ALLOCSET_SMALL_SIZES);
		}
		{
			h->nkeys = nk;
			h->pg_keys = pg;
			pg->econtext = ptr2;
			pg->cell_key = palloc(nk * sizeof(ExprState *));
			pg->spine_key = palloc(nk * sizeof(ExprState *));
			pg->eq = palloc0(nk * sizeof(FmgrInfo));
			pg->spine_eq = palloc0(nk * sizeof(FmgrInfo));
			pg->cell_hash = palloc(nk * sizeof(FmgrInfo));
			pg->spine_hash = palloc(nk * sizeof(FmgrInfo));
		}
		{
			h->coll = palloc(nk * sizeof(Oid));
			h->null_safe = palloc(nk * sizeof(bool));
			h->key_len = palloc(nk * sizeof(int16));
			h->key_byval = palloc(nk * sizeof(bool));
			h->spine_typid = palloc(nk * sizeof(Oid));
			h->cell_len = palloc(nk * sizeof(int16));
			h->cell_byval = palloc(nk * sizeof(bool));
			h->probe = palloc(nk * sizeof(Datum));
			h->probe_null = palloc(nk * sizeof(bool));
			h->keys = palloc0(nk * sizeof(Datum));
			h->key_nulls = palloc(nk * sizeof(bool));
		}
		for (int k = 0; k < nk; k++)
		{
			const Oid o = list_nth_oid(ops, k);
			Oid l, r, req = InvalidOid;
			{
				pg->cell_key[k] = ExecInitExpr(list_nth(ck, k), NULL);
				pg->spine_key[k] = ExecInitExpr(list_nth(sk, k), NULL);
				h->spine_typid[k] = exprType(list_nth(sk, k));
			}
			{
				get_typlenbyval(h->spine_typid[k], &h->key_len[k], &h->key_byval[k]);
				get_typlenbyval(exprType(list_nth(ck, k)), &h->cell_len[k], &h->cell_byval[k]);
			}
			fmgr_info(get_opcode(o), &pg->eq[k]);
			if (get_compatible_hash_operators(o, NULL, &req))
				fmgr_info(get_opcode(req), &pg->spine_eq[k]);
			SIFT_INVARIANT(get_op_hash_functions(o, &l, &r),
						   "an equality of the spine of a two-level aggregate has no hash function");
			{
				fmgr_info(l, &pg->cell_hash[k]);
				fmgr_info(r, &pg->spine_hash[k]);
				h->coll[k] = list_nth_oid(colls, k);
				h->null_safe[k] = (list_nth_int(ns, k) != 0);
			}
		}
		{
			pg->match = ExecInitQual(lfourth(ol), NULL);
			h->has_match = (pg->match != NULL);
			h->slot = MakeSingleTupleTableSlot(ExecGetResultType(ptr1), &TTSOpsMinimalTuple);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_eval_spine(void *ptr0, void *ptr1, void **ptr2, uint64 *value0, uint64 *value1,
										uint64 *value2, uint64 *value3, SiftErrBuf *err);
SiftStatus
sift_pg_th_eval_spine(void *ptr0, void *ptr1, void **ptr2, uint64 *value0, uint64 *value1, uint64 *value2,
					  uint64 *value3, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		TupleTableSlot *s = ptr1;
		{
			MemoryContextSwitchTo(h->eval_cx);
			h->pg_keys->econtext->ecxt_outertuple = s;
		}
		{
			(*value0) = th_keys_hash(h, h->pg_keys->spine_key, h->pg_keys->spine_hash, h->keys, h->key_nulls);
			(*value3) = (h->left || th_can_match(h, h->key_nulls));
		}
		if ((*value3))
		{
			MinimalTuple mt = ExecCopySlotMinimalTuple(s);
			Size b =
				sizeof(R3HashRow) + mt->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(int64);
			for (int k = 0; k < h->nkeys; k++)
				if (!h->key_nulls[k] && !h->key_byval[k])
					b = add_size(b, datumGetSize(h->keys[k], false, h->key_len[k]));
			{
				(*ptr2) = mt;
				(*value1) = mt->t_len;
				(*value2) = (uint64)b;
			}
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_eq_probe(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_th_eq_probe(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const R3TwoHash *h = ptr0;
		const R3HashRow *r = ptr1;
		bool eq = (r->hash == h->probe_hash);
		for (int k = 0; eq && k < h->nkeys; k++)
			eq =
				(h->probe_null[k] || r->isnull[k])
					? (h->null_safe[k] && h->probe_null[k] && r->isnull[k])
					: DatumGetBool(FunctionCall2Coll(&h->pg_keys->eq[k], h->coll[k], h->probe[k], r->key[k]));
		(*value1) = eq;
	}
	SIFT_HOST_CATCH();
	return st;
}

static void
th_prepare_probe(R3TwoHash *h, TupleTableSlot *slot)
{
	MemoryContextReset(h->probe_cx);
	MemoryContextSwitchTo(h->probe_cx);
	h->pg_keys->econtext->ecxt_scantuple = slot;
	h->probe_hash = th_keys_hash(h, h->pg_keys->cell_key, h->pg_keys->cell_hash, h->probe, h->probe_null);
}
extern SiftStatus sift_pg_th_probe_eval(void *ptr0, void *ptr1, uint64 *value0, SiftErrBuf *err);
SiftStatus
sift_pg_th_probe_eval(void *ptr0, void *ptr1, uint64 *value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		th_prepare_probe(h, ptr1);
		for (int k = 0; k < h->nkeys; k++)
			if (!h->probe_null[k] && !h->cell_byval[k])
				h->probe[k] = datumCopy(h->probe[k], false, h->cell_len[k]);
		{
			(*value0) = th_can_match(h, h->probe_null);
			ResetExprContext(h->pg_keys->econtext);
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_spill_row(void *ptr0, void *ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_th_spill_row(void *ptr0, void *ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		const R3HashRow *r = ptr1;
		Size sz = r->tuple->t_len;
		char *at;
		for (int k = 0; k < h->nkeys; k++)
			sz = add_size(sz, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
		if (sz > h->record_cap)
		{
			h->record = sift_pg_resize_huge(h->cx, h->record, sz);
			h->record_cap = sz;
		}
		{
			memcpy(h->record, r->tuple, r->tuple->t_len);
			at = (char *)h->record + r->tuple->t_len;
		}
		for (int k = 0; k < h->nkeys; k++)
			datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
		sift_spill_put(h->spill, sift_spill_level_part(r->hash, 0, h->nparts), r->hash, h->record, sz);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_th_put_cell(void *ptr0, void *ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_th_put_cell(void *ptr0, void *ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		th_prepare_probe(h, ptr1);
		if (th_can_match(h, h->probe_null))
		{
			bool sf = false;
			MinimalTuple mt = ExecFetchSlotMinimalTuple(ptr1, &sf);
			MemoryContextSwitchTo(h->cx);
			if (!h->cell_spill)
				h->cell_spill = sift_spill_create(h->cx, h->nparts);
			sift_spill_put(h->cell_spill, sift_spill_level_part(h->probe_hash, 0, h->nparts), h->probe_hash,
						   mt, mt->t_len);
			if (sf)
				pfree(mt);
		}
		ResetExprContext(h->pg_keys->econtext);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_save_row(void *ptr0, void *ptr1, void *ptr2, uint64 value0, SiftErrBuf *err);
SiftStatus
sift_pg_th_save_row(void *ptr0, void *ptr1, void *ptr2, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		R3HashRow *dst = ptr2;
		Size tlen = (Size)value0;

		{
			MemoryContextSwitchTo(h->rows_cx);
			dst->tuple = palloc(tlen);
			memcpy(dst->tuple, ptr1, tlen);
			dst->key = palloc(h->nkeys * sizeof(Datum));
			dst->isnull = palloc(h->nkeys * sizeof(bool));
		}
		memcpy(dst->isnull, h->key_nulls, h->nkeys * sizeof(bool));
		for (int k = 0; k < h->nkeys; k++)
			dst->key[k] = h->key_nulls[k] ? (Datum)0 : datumCopy(h->keys[k], h->key_byval[k], h->key_len[k]);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_restore_row(void *ptr0, void *ptr1, uint64 value0, SiftErrBuf *err);
SiftStatus
sift_pg_th_restore_row(void *ptr0, void *ptr1, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		R3TwoHash *h = ptr0;
		R3HashRow *dst = ptr1;
		Size tlen = ((MinimalTuple)h->buf)->t_len;
		char *at = (char *)h->buf + tlen;
		{
			MemoryContextSwitchTo(h->rows_cx);
			dst->tuple = palloc(tlen);
			memcpy(dst->tuple, h->buf, tlen);
			dst->key = palloc(h->nkeys * sizeof(Datum));
			dst->isnull = palloc(h->nkeys * sizeof(bool));
		}
		{
			dst->hash = value0;
			dst->matched = false;
			dst->next = -1;
		}
		for (int k = 0; k < h->nkeys; k++)
			dst->key[k] = datumRestore(&at, &dst->isnull[k]);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_th_eq_spine(void *ptr0, void *ptr1, void *ptr2, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_th_eq_spine(void *ptr0, void *ptr1, void *ptr2, uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*value1) = th_spine_eq_raw(ptr0, ptr1, ptr2);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_th_eq_match(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_th_eq_match(void *ptr0, void *ptr1, uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		((R3TwoHash *)ptr0)->pg_keys->econtext->ecxt_outertuple =
			ExecStoreMinimalTuple(ptr1, ((R3TwoHash *)ptr0)->slot, false);
		(*value1) = ExecQual(((R3TwoHash *)ptr0)->pg_keys->match, ((R3TwoHash *)ptr0)->pg_keys->econtext);
		ResetExprContext(((R3TwoHash *)ptr0)->pg_keys->econtext);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_tf_put_strview(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_tf_put_strview(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_agg_result_put(TEXTOID, ptr0, (uint16)value0, datumCopy((Datum)value1, false, -1));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_tf_eval_expr(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value0,
									   uint64 *value1, uint64 *value2, SiftErrBuf *err);
SiftStatus
sift_pg_tf_eval_expr(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value0, uint64 *value1,
					 uint64 *value2, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool nl = false;
		if (ptr1)
		{
			(void)(((ExprContext *)ptr0)->ecxt_scantuple = ptr1);
		}
		else
		{
			(void)0;
		}
		if ((ptr2 || ptr1))
		{
			(void)(((ExprContext *)ptr0)->ecxt_outertuple = ptr2);
		}
		else
		{
			(void)0;
		}
		(*value1) = (uint64)ExecEvalExpr(ptr3, ptr0, &nl);
		(*value2) = nl;
		if (value0)
		{
			ResetExprContext((ExprContext *)ptr0);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_tf_slot_getattr(int64 num0, void *ptr0, uint64 *value0, uint64 *value1,
										  SiftErrBuf *err);
SiftStatus
sift_pg_tf_slot_getattr(int64 num0, void *ptr0, uint64 *value0, uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool nl = false;
		(*value0) = (uint64)slot_getattr(ptr0, (int)num0, &nl);
		(*value1) = nl;
	}
	SIFT_HOST_CATCH();
	return st;
}
