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

static inline void
sift_fused_drain(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	SiftFusedIter it;
	uint32		gid;
	uint64		val;
	uint64		mask;

	sift_fused_iter_init(f, &it, true);
	while (sift_fused_iter_next(f, &it, &gid, &val, &mask))
		fn(arg, gid, val, mask);
	sift_fused_free(f);
}

static inline void
sift_hbytes_init(SiftHugeBytes *b, MemoryContext cx)
{
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}

static inline void
sift_hbytes_free(SiftHugeBytes *b)
{
	if (b->buf != NULL)
		pfree(b->buf);
	memset(b, 0, sizeof(*b));
}

static inline void
sift_hbytes_put(SiftHugeBytes *b, const void *p, Size n)
{
	if (n > 0)
		memcpy(sift_hbytes_room(b, n), p, n);
	b->len += n;
}

static inline void
sift_hbytes_align(SiftHugeBytes *b)
{
	const Size	pad = MAXALIGN(b->len) - b->len;

	if (pad > 0)
		memset(sift_hbytes_room(b, pad), 0, pad);
	b->len += pad;
}

static inline void
sift_hbytes_put1(SiftHugeBytes *b, uint8 c)
{
	*sift_hbytes_room(b, 1) = c;
	b->len++;
}

extern SiftStatus sift_pg_put_datum_byref(int64 num0, void *ptr0, uint64 value0, SiftErrBuf *err);
SiftStatus
sift_pg_put_datum_byref(int64 num0, void *ptr0, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Datum d = (Datum)value0;
		int16 tl = (int16)num0;
		struct varlena *fl = (tl == -1 && VARATT_IS_EXTERNAL(DatumGetPointer(d)))
								 ? pg_detoast_datum((struct varlena *)DatumGetPointer(d))
								 : NULL;
		const void *p = fl ? (const void *)fl : DatumGetPointer(d);
		const uint32 len = (uint32)datumGetSize(PointerGetDatum(p), false, tl);
		{
			sift_hbytes_put(ptr0, &len, sizeof(len));
			sift_hbytes_put(ptr0, p, len);
		}
		if (fl && (Pointer)fl != DatumGetPointer(d))
			pfree(fl);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rw_fifo(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, void **ptr5,
								  uint64 value0, uint64 *value1, SiftErrBuf *err);
SiftStatus
sift_pg_rw_fifo(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, void **ptr5, uint64 value0,
				uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		if (value0 == 0)
		{
			SiftAggGroup *g = ptr0;
			SiftAggFifo *h = ptr2;
			const SiftAggSpec *sp = g->spec;
			TupleDesc d;
			{
				MemoryContextSwitchTo(ptr1);
				d = CreateTemplateTupleDesc(sp->nkeys + sp->naggs);
			}
			for (int i = 0; i < sp->nkeys; i++)
				TupleDescInitEntry(d, i + 1, NULL,
								   (g->gkeys && sift_agg_genkeys_is(g->gkeys, i))
									   ? sift_agg_genkeys_typid(g->gkeys, i)
									   : sp->key[i].typid,
								   -1, 0);
			for (int j = 0; j < sp->naggs; j++)
				TupleDescInitEntry(d, sp->nkeys + j + 1, NULL, sp->agg[j].restype, -1, 0);
			{
				sift_tupdesc_finalize(d);
				sift_agg_fifo_open(h, ptr1);
				(*ptr5) = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
				MemoryContextSwitchTo(h->row_cx);
			}
			while (group_tables_next(g, ptr3, ptr4))
				sift_agg_fifo_put(h, d, ptr3, ptr4);
		}
		else
		{
			TupleTableSlot *sl = sift_agg_fifo_get(ptr0, ptr1);
			(*value1) = sl != NULL;
			if (sl)
			{
				const TupleDesc d = sl->tts_tupleDescriptor;
				slot_getallattrs(sl);
				for (int c = 0; c < d->natts; c++)
				{
					((bool *)ptr3)[c] = sl->tts_isnull[c];
					((Datum *)ptr2)[c] = sl->tts_isnull[c]
											 ? (Datum)0
											 : datumCopy(sl->tts_values[c], TupleDescAttr(d, c)->attbyval,
														 TupleDescAttr(d, c)->attlen);
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_vet_fetch(void *ptr0, uint64 value0, uint64 value1, uint64 *value2, uint64 *value3,
									SiftErrBuf *err);
SiftStatus
sift_pg_vet_fetch(void *ptr0, uint64 value0, uint64 value1, uint64 *value2, uint64 *value3, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SiftAggVet *v = ptr0;
		if (value0 == 3)
		{
			ItemPointerData ptr;
			bool ag = false, dd = false;
			{
				ItemPointerSet(&ptr, (BlockNumber)value1, (OffsetNumber)(*value2));
				(*value3) = table_index_fetch_tuple(v->fetch, &ptr, v->snap, v->slot, &ag, &dd);
			}
		}
		else if (((*value2) = sift_agg_vet_fetch(v, value1)))
			(*value3) = ((uint64)ItemPointerGetBlockNumberNoCheck(&v->slot->tts_tid) << 16) |
						ItemPointerGetOffsetNumberNoCheck(&v->slot->tts_tid);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_gpu(int64 num0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_gpu(int64 num0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (value1 != 0)
			ResetLatch(MyLatch);
		(void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (int)num0,
						PG_WAIT_EXTENSION);
		if (value1 == 0)
			ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_win_cb(uint64 value1, uint64 value2, uint64 value3, uint64 value4, uint64 *value5,
								 SiftErrBuf *err);
SiftStatus
sift_pg_win_cb(uint64 value1, uint64 value2, uint64 value3, uint64 value4, uint64 *value5, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		double va, vb, r;
		{
			memcpy(&va, &value3, sizeof(va));
			memcpy(&vb, &value4, sizeof(vb));
			r = sift_f8_add(sift_nan_op(value1 != 0, value2 != 0), va, vb);
			memcpy(&(*value5), &r, sizeof(r));
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_dist_callback_sum(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_dist_callback_sum(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		double d;
		{
			memcpy(&d, &value1, sizeof(d));
			group_sum_f64(ptr0, d, sift_agg_nan_op(ptr1));
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_mem(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_mem(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (value0 == 0)
			sift_mem_init_slice(&((SiftAggGroup *)ptr0)->mt, value1 != 0 ? "agg_group" : "agg_group_nospill",
								((SiftAggGroup *)ptr0)->cx, false, SIFT_BUDGET_HASH_MEM,
								((SiftAggGroup *)ptr0)->budget);
		else if (value1 != 0)
			sift_mem_assert_within(ptr0);
		else
			sift_mem_assert_sampled((SiftMemTracker *)ptr0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_mcxt_create(int64 num0, int64 *num1, void *ptr0, void **ptr1, void **ptr2,
									  SiftErrBuf *err);
SiftStatus
sift_pg_mcxt_create(int64 num0, int64 *num1, void *ptr0, void **ptr1, void **ptr2, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (num0 == 4)
		{
			(*ptr2) = sift_mem_allocset_create(ptr0, "sift agg top k");
			(*num1) = ((TupleDesc)(*ptr1))->natts;
		}
		else
		{
			(*ptr1) = num0 == 1 ? AllocSetContextCreate(ptr0, "sift window frame emit", ALLOCSET_SMALL_SIZES)
					  : num0 == 2
						  ? AllocSetContextCreate(ptr0, "sift window spill batch", ALLOCSET_SMALL_SIZES)
					  : num0 == 3 ? sift_mem_allocset_create(ptr0, "sift window partsort mem")
								  : sift_mem_allocset_create(ptr0, "sift window frame");
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_exec_proc_node(void *ptr0, void **ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_exec_proc_node(void *ptr0, void **ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		TupleTableSlot *ts;
		ts = ExecProcNode(ptr0);
		(*ptr1) = TupIsNull(ts) ? NULL : ts;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_fused_create(void *ptr0, void **ptr1, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_fused_create(void *ptr0, void **ptr1, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*ptr1) = sift_fused_create(ptr0, value1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_fused_add(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value1,
									uint64 *value2, SiftErrBuf *err);
SiftStatus
sift_pg_fused_add(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value1, uint64 *value2,
				  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*value2) = sift_fused_add_batch(ptr0, ptr1, ptr2, ptr3, (uint32)value1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_fused_each(void *ptr0, void *ptr1, void *ptr2, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_fused_each(void *ptr0, void *ptr1, void *ptr2, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_fused_set_budget(ptr0, value1);
		sift_fused_each(ptr0, (SiftFusedVisitFn)ptr1, ptr2);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_fused_drain(void *ptr0, void *ptr1, void *ptr2, SiftErrBuf *err);
SiftStatus
sift_pg_fused_drain(void *ptr0, void *ptr1, void *ptr2, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_fused_drain(ptr0, (SiftFusedVisitFn)ptr1, ptr2);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_init(void *ptr0, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_init(void *ptr0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_init(ptr0, CurrentMemoryContext);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_init_context(void *ptr0, void *ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_init_context(void *ptr0, void *ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_init(ptr0, ptr1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_free(void *ptr0, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_free(void *ptr0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_free(ptr0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_put(ptr0, ptr1, (size_t)value1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_byte(void *ptr0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_byte(void *ptr0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_put1(ptr0, (uint8)value1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_zero(void *ptr0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_zero(void *ptr0, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		memset(sift_hbytes_room(ptr0, (size_t)value1), 0, (size_t)value1);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_hbytes_align(void *ptr0, SiftErrBuf *err);
SiftStatus
sift_pg_hbytes_align(void *ptr0, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_hbytes_align(ptr0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_cells_enter(void *ptr0, void *ptr1, void **ptr2, void *ptr3, void **ptr4,
									  uint64 value0, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_cells_enter(void *ptr0, void *ptr1, void **ptr2, void *ptr3, void **ptr4, uint64 value0,
					uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextSwitchTo(((SiftAggGroup *)ptr0)->cx);
		if (value1 != 0)
		{
			if (value0 == UINT64_MAX)
			{
				group_filter_use(ptr0, ptr1, ptr3);
			}
			else
			{
				group_filter_use_mask(ptr0, ptr1, ptr3, value0);
			}
		}
		else
		{
			(void)0;
		}
		if ((((SiftAggGroup *)ptr0)->spec->nkeys > 0 && ((SiftAggGroup *)ptr0)->gkeys))
		{
			(void)(*(SiftVec *const **)(*ptr2) = sift_agg_genkeys_apply(((SiftAggGroup *)ptr0)->gkeys, ptr1,
																		*(SiftVec *const **)(*ptr2), true));
		}
		else
		{
			(void)0;
		}
		(*ptr4) = saved_cx;
		saved_cx = ((SiftAggGroup *)ptr0)->cx;
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_rw_init_slot(void *ptr0, void *ptr1, void **ptr2, uint64 value0, SiftErrBuf *err);
SiftStatus
sift_pg_rw_init_slot(void *ptr0, void *ptr1, void **ptr2, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextSwitchTo(ptr0);
		(*ptr2) = (void *)TYPEALIGN(SIFT_VEC_ALIGN, palloc0((Size)value0));
		sift_hbytes_init(ptr1, ptr0);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_rw_sort_begin(int64 num0, void *ptr0, void **ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_rw_sort_begin(int64 num0, void *ptr0, void **ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextSwitchTo(ptr0);
		(*ptr1) = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int)num0, NULL,
										TUPLESORT_NONE);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}

extern SiftStatus sift_pg_rw_sort_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err);
SiftStatus
sift_pg_rw_sort_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SET_VARSIZE(ptr1, (uint32)value1);
		tuplesort_putdatum(ptr0, PointerGetDatum(ptr1), false);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_rw_sort_get(void *ptr0, void **ptr1, SiftErrBuf *err);
SiftStatus
sift_pg_rw_sort_get(void *ptr0, void **ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Datum dm = 0;
		bool nl = false;
		(*ptr1) = tuplesort_getdatum(ptr0, true, false, &dm, &nl, NULL)
					  ? (void *)VARDATA_ANY(DatumGetByteaPP(dm))
					  : NULL;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_pg_vet(void *ptr0, uint64 value1, uint64 *value2, SiftErrBuf *err);
SiftStatus
sift_pg_vet(void *ptr0, uint64 value1, uint64 *value2, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		(*value2) =
			VM_ALL_VISIBLE(((SiftAggVet *)ptr0)->heap, (BlockNumber)value1, &((SiftAggVet *)ptr0)->vmbuf);
	}
	SIFT_HOST_CATCH();
	return st;
}
