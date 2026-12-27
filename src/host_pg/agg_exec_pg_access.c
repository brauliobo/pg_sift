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

extern SiftStatus sift_rs_group_own_flush(const void *sh, const void *ht, void *put_fn, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_merge(const void *sh, void *m, const uint8 *rec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_begin(const void *sh, SiftErrBuf *err);
extern uint64 sift_rs_group_own_held(const void *sh);
static void r3_own_flush(const SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *b pg_attribute_unused(), SiftRecPut p, void *a) { SIFT_RS_CALL(NULL, sift_rs_group_own_flush(sh, ht, (void *) p, a, &_sift_eb)); }
static void r3_own_merge(const SiftRadixShape *sh, SiftRecMerge *m, const uint8 *rec) { SIFT_RS_CALL(NULL, sift_rs_group_own_merge(sh, m, rec, &_sift_eb)); }
static void r3_own_begin(const SiftRadixShape *sh) { SIFT_RS_CALL(NULL, sift_rs_group_own_begin(sh, &_sift_eb)); }
static uint64 r3_own_held(const SiftRadixShape *sh) { return sift_rs_group_own_held(sh); }

extern uint64 sift_leaf_spill_limit(void);

uint64
sift_leaf_spill_limit(void)
{
	return sift_spill_arena_limit();
}

extern bool sift_leaf_mvcc(Snapshot snap);

bool
sift_leaf_mvcc(Snapshot snap)
{
	return IsMVCCSnapshot(snap);
}

extern int sift_leaf_prefetch(Relation heap, int limit);

int
sift_leaf_prefetch(Relation heap, int limit)
{
	return heap->rd_rel->relam == HEAP_TABLE_AM_OID ? Min(limit, effective_io_concurrency) : 0;
}

extern void sift_leaf_latch(int procno);

void
sift_leaf_latch(int procno)
{
	SetLatch(&GetPGProcByNumber((ProcNumber) procno)->procLatch);
}

extern double sift_leaf_rows(const PlanState *ps);

double
sift_leaf_rows(const PlanState *ps)
{
	return ps && ps->plan ? ps->plan->plan_rows : 0;
}

extern void sift_leaf_store(MinimalTuple tuple, TupleTableSlot *slot);

void
sift_leaf_store(MinimalTuple tuple, TupleTableSlot *slot)
{
	ExecStoreMinimalTuple(tuple, slot, false);
}

extern void sift_leaf_outer(ExprContext *ec, TupleTableSlot *slot);

void
sift_leaf_outer(ExprContext *ec, TupleTableSlot *slot)
{
	ec->ecxt_outertuple = slot;
}

extern uint64 sift_leaf_int_key(Oid type, int64 value);

uint64
sift_leaf_int_key(Oid type, int64 value)
{
	return sift_int_key_datum(type, value);
}

extern SortSupport sift_leaf_sort_key(SortSupport ss, int i);

SortSupport
sift_leaf_sort_key(SortSupport ss, int i)
{
	return &ss[i];
}

extern uint64 sift_leaf_first_bytes(MemoryContext cx, TupleTableSlot *slot);

uint64
sift_leaf_first_bytes(MemoryContext cx, TupleTableSlot *slot)
{
	return MemoryContextMemAllocated(cx, false) + slot->tts_tupleDescriptor->natts * sizeof(Datum) + sizeof(MinimalTupleData);
}

extern void sift_leaf_reset_row(FirstPgState *ps);

void
sift_leaf_reset_row(FirstPgState *ps)
{
	MemoryContextReset(ps->row_cx);
}

extern void sift_leaf_first_free(FirstPgState *ps);

void
sift_leaf_first_free(FirstPgState *ps)
{
	ExecDropSingleTupleTableSlot(ps->held);
	ExecDropSingleTupleTableSlot(ps->spilled);
	ExecDropSingleTupleTableSlot(ps->sput);
	ExecDropSingleTupleTableSlot(ps->sget);
	FreeTupleDesc(ps->sdesc);
	MemoryContextDelete(ps->row_cx);
	pfree(ps);
}

extern void sift_leaf_source_close(SiftAggSource *s);

void
sift_leaf_source_close(SiftAggSource *s)
{
	s->close(s);
}

extern void sift_leaf_finish_eval(R3TwoHash *h);

void
sift_leaf_finish_eval(R3TwoHash *h)
{
	MemoryContextReset(h->eval_cx);
	ResetExprContext(h->pg_keys->econtext);
}

extern void sift_leaf_close_hash(R3TwoHash *h);

void
sift_leaf_close_hash(R3TwoHash *h)
{
	ExecDropSingleTupleTableSlot(h->slot);
	ResetExprContext(h->pg_keys->econtext);
	MemoryContextDelete(h->rows_cx);
	MemoryContextDelete(h->eval_cx);
	MemoryContextDelete(h->probe_cx);
}

extern TupleTableSlot * sift_leaf_hash_slot(R3TwoHash *h, MinimalTuple tup);

TupleTableSlot *
sift_leaf_hash_slot(R3TwoHash *h, MinimalTuple tup)
{
	return ExecStoreMinimalTuple(tup, h->slot, false);
}

extern SiftStatus sift_leaf_own(MemoryContext cx, void *ptr, void (*drop)(void *), SiftRsOwned **out, SiftErrBuf *err);

SiftStatus
sift_leaf_own(MemoryContext cx, void *ptr, void (*drop)(void *), SiftRsOwned **out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = sift_rs_own(cx, ptr, drop);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_leaf_install(AggSet *s);

void
sift_leaf_install(AggSet *s)
{
	s->shape.flush = r3_own_flush;
	s->shape.merge_rec = r3_own_merge;
	s->shape.part_begin = r3_own_begin;
	s->shape.held = r3_own_held;
}

extern SiftStatus sift_leaf_text(Datum d, const uint8 **ptr, uint32 *len, SiftErrBuf *err);

SiftStatus
sift_leaf_text(Datum d, const uint8 **ptr, uint32 *len, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		const text *t = DatumGetTextPP(d);

		*ptr = (const uint8 *) VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern int sift_leaf_nvec(const SiftAggSpec *s);

int
sift_leaf_nvec(const SiftAggSpec *s)
{
	return sift_agg_spec_nvec(s);
}

extern bool sift_leaf_takes(const SiftAggGroup *g, const SiftAggCall *call, uint16 row);

bool
sift_leaf_takes(const SiftAggGroup *g, const SiftAggCall *call, uint16 row)
{
	return group_row_takes(g, call, row);
}

extern bool sift_leaf_needs_check(const SiftAggGroup *g, const AggSet *set, uint64 bytes, bool near_limit, uint16 cap);

bool
sift_leaf_needs_check(const SiftAggGroup *g, const AggSet *set, uint64 bytes, bool near_limit, uint16 cap)
{
	return group_set_needs_check(g, set, bytes, near_limit, cap);
}

extern uint64 sift_leaf_bytes(const AggSet *set);

uint64
sift_leaf_bytes(const AggSet *set)
{
	return agg_set_bytes(set);
}
