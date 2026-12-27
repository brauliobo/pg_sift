#include "postgres.h"
#include "common/hashfn.h"
#include "core/compat.h"
#include "executor/executor.h"
#include "executor/instrument.h"
#include "executor/nodeNestloop.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "host_pg/ffi_pg.h"

typedef struct KeyedDimShm
{
	dsa_handle area_handle;
	int tranche;
	pg_atomic_uint64 next_gen, expr_epoch, type_epoch, scope_tick;
	LWLock scope_lock;
	uint64 scopes_raw[(64U * 8U * 144U) / sizeof(uint64)];
	SiftShmDHashCtrl probes;
} KeyedDimShm;
static KeyedDimShm *keyed_shm_ctrl = NULL;
static SiftShmDHashLocal keyed_probes_loc;

static void
keyed_init(SIFT_DSM_INIT_ARGS)
{
	KeyedDimShm *s = (KeyedDimShm *)TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);

	memset(s, 0, sizeof(*s));
	s->area_handle = DSA_HANDLE_INVALID;
	s->tranche = sift_tranche_new("SiftKeyedDim");
	pg_atomic_init_u64(&s->expr_epoch, 1);
	pg_atomic_init_u64(&s->type_epoch, 1);
	LWLockInitialize(&s->scope_lock, s->tranche);
	sift_shm_dhash_ctrl_init(&s->probes, s->tranche, 32U, 520U);
}

static bool
keyed_attach(bool create)
{
	bool fresh;

	if (!keyed_shm_ctrl)
	{
		void *raw =
			sift_dsm_try_warm("sift_keyed_dim_1", sizeof(KeyedDimShm) + PG_CACHE_LINE_SIZE, keyed_init, true);

		if (!raw)
			return false;
		keyed_shm_ctrl = (KeyedDimShm *)TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
		sift_tranche_register(keyed_shm_ctrl->tranche, "SiftKeyedDim");
	}
	fresh = !keyed_probes_loc.area;
	if (!sift_shm_dhash_attach(&keyed_probes_loc, &keyed_shm_ctrl->probes, create,
							   "sift cache keyed dim probes"))
		return false;
	if (fresh)
	{
		LWLockAcquire(&keyed_shm_ctrl->probes.dsa.lock, LW_EXCLUSIVE);
		if (keyed_shm_ctrl->area_handle == DSA_HANDLE_INVALID)
			keyed_shm_ctrl->area_handle = keyed_shm_ctrl->probes.dsa.handle;
		LWLockRelease(&keyed_shm_ctrl->probes.dsa.lock);
	}
	return true;
}

extern SiftStatus sift_keyed_attach(bool create, bool *attached, SiftErrBuf *err);

SiftStatus
sift_keyed_attach(bool create, bool *attached, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		*attached = keyed_attach(create);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftShmDHashLocal *sift_keyed_probes(void);

SiftShmDHashLocal *
sift_keyed_probes(void)
{
	return &keyed_probes_loc;
}

extern SiftStatus sift_keyed_size(uint64 *bytes, SiftErrBuf *err);

SiftStatus
sift_keyed_size(uint64 *bytes, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		*bytes = keyed_probes_loc.area ? dsa_get_total_size(keyed_probes_loc.area) : 0;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern bool sift_keyed_epochs(uint64 *expr, uint64 *type);

bool
sift_keyed_epochs(uint64 *expr, uint64 *type)
{
	if (!keyed_shm_ctrl || !keyed_probes_loc.area)
		return false;
	*expr = pg_atomic_read_u64(&keyed_shm_ctrl->expr_epoch);
	*type = pg_atomic_read_u64(&keyed_shm_ctrl->type_epoch);
	return true;
}

extern void sift_keyed_bump_expr(void);

void
sift_keyed_bump_expr(void)
{
	if (keyed_shm_ctrl)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->expr_epoch, 1);
}

extern void sift_keyed_bump_type(void);

void
sift_keyed_bump_type(void)
{
	if (keyed_shm_ctrl)
		pg_atomic_fetch_add_u64(&keyed_shm_ctrl->type_epoch, 1);
}

extern SiftStatus sift_keyed_scope_lock(uint32 set, bool exclusive, void **ways, SiftErrBuf *err);

SiftStatus
sift_keyed_scope_lock(uint32 set, bool exclusive, void **ways, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		LWLockAcquire(&keyed_shm_ctrl->scope_lock, exclusive ? LW_EXCLUSIVE : LW_SHARED);
		*ways = (char *)keyed_shm_ctrl->scopes_raw + (Size)set * 8 * 144;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_keyed_scope_unlock(void);

void
sift_keyed_scope_unlock(void)
{
	LWLockRelease(&keyed_shm_ctrl->scope_lock);
}

extern void sift_keyed_generation(uint64 *generation, uint64 *tick);

void
sift_keyed_generation(uint64 *generation, uint64 *tick)
{
	*generation = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->next_gen, 1);
	*tick = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->scope_tick, 1);
}

extern SiftStatus sift_keyed_start(PlanState *ps, PlanState *const *wrappers, Size count, SiftErrBuf *err);

SiftStatus
sift_keyed_start(PlanState *ps, PlanState *const *wrappers, Size count, SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		for (Size i = 0; i < count; i++)
			if (wrappers[i]->instrument)
				InstrStartNode(wrappers[i]->instrument);
		if (ps->instrument)
			InstrStartNode(ps->instrument);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_outer(PlanState *ps, TupleTableSlot *hit, TupleTableSlot **outer,
								   TupleTableSlot **empty, SiftErrBuf *err);

SiftStatus
sift_keyed_outer(PlanState *ps, TupleTableSlot *hit, TupleTableSlot **outer, TupleTableSlot **empty,
				 SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
		ResetExprContext(ps->ps_ExprContext);
		ExecClearTuple(hit);
		*outer = ExecProcNode(outerPlanState(ps));
		ps->ps_ExprContext->ecxt_outertuple = *outer;
		*empty = ((NestLoopState *)ps)->nl_NullInnerTupleSlot;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_project(PlanState *loop, PlanState *const *wrappers, Size count,
									 TupleTableSlot **slot, SiftErrBuf *err);

SiftStatus
sift_keyed_project(PlanState *loop, PlanState *const *wrappers, Size count, TupleTableSlot **slot,
				   SiftErrBuf *err)
{
	SiftStatus st;

	SIFT_HOST_TRY(err, st)
	{
		for (Size i = 0; i <= count; i++)
		{
			PlanState *ps = i == 0 ? loop : wrappers[i - 1];

			if (i != 0)
				ResetExprContext(ps->ps_ExprContext);
			if (!TupIsNull(*slot))
			{
				if (i == 0)
					ps->ps_ExprContext->ecxt_innertuple = *slot;
				else
					ps->ps_ExprContext->ecxt_scantuple = *slot;
				if (ps->ps_ProjInfo)
					*slot = ExecProject(ps->ps_ProjInfo);
			}
			if (ps->instrument)
				InstrStopNode(ps->instrument, TupIsNull(*slot) ? 0.0 : 1.0);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

typedef struct KeyedProbe
{
	MinimalTuple key, row;
} KeyedProbe;
static uint32
keyed_hash(const void *k, Size sz)
{
	return hash_bytes((const unsigned char *)*(MinimalTuple const *)k, (*(MinimalTuple const *)k)->t_len);
}
static int
keyed_cmp(const void *a, const void *b, Size sz)
{
	const MinimalTuple l = *(MinimalTuple const *)a, r = *(MinimalTuple const *)b;
	return l->t_len != r->t_len || memcmp(l, r, l->t_len) != 0;
}
static MinimalTuple
keyed_tuple(TupleTableSlot *s)
{
	TupleDesc d = s->tts_tupleDescriptor;
	Datum *v = palloc_array(Datum, d->natts);
	for (int i = 0; i < d->natts; i++)
		v[i] = !s->tts_isnull[i] && TupleDescAttr(d, i)->attlen == -1
				   ? PointerGetDatum(PG_DETOAST_DATUM(s->tts_values[i]))
				   : s->tts_values[i];
	return sift_form_minimal_tuple(d, v, s->tts_isnull);
}

extern SiftStatus sift_keyed_slots(List *params, PlanState *inner, TupleTableSlot **key, TupleTableSlot **hit,
								   SiftErrBuf *err);
SiftStatus
sift_keyed_slots(List *params, PlanState *inner, TupleTableSlot **key, TupleTableSlot **hit, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool fixed;
		const TupleTableSlotOps *ops = ExecGetResultSlotOps(inner, &fixed);
		TupleDesc desc = CreateTemplateTupleDesc(list_length(params));
		int i = 0;
		*hit = MakeSingleTupleTableSlot(CreateTupleDescCopy(ExecGetResultType(inner)),
										ops ? ops : &TTSOpsVirtual);
		foreach_node(NestLoopParam, param, params)
		{
			Var *v = param->paramval;
			TupleDescInitEntry(desc, ++i, NULL, v->vartype, v->vartypmod, 0);
		}
		sift_tupdesc_finalize(desc);
		*key = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_table(MemoryContext ctx, HTAB **table, SiftErrBuf *err);
SiftStatus
sift_keyed_table(MemoryContext ctx, HTAB **table, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		HASHCTL ctl = {.keysize = sizeof(MinimalTuple),
					   .entrysize = sizeof(KeyedProbe),
					   .hash = keyed_hash,
					   .match = keyed_cmp,
					   .hcxt = ctx};
		*table = hash_create("sift keyed dimension probes", 32, &ctl,
							 HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_find(HTAB *table, const uint8 *bytes, TupleTableSlot *slot, bool *found,
								  TupleTableSlot **result, SiftErrBuf *err);
SiftStatus
sift_keyed_find(HTAB *table, const uint8 *bytes, TupleTableSlot *slot, bool *found, TupleTableSlot **result,
				SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MinimalTuple key = (MinimalTuple)bytes;
		KeyedProbe *probe = hash_search(table, &key, HASH_FIND, NULL);
		*found = probe != NULL;
		*result = NULL;
		if (probe && probe->row)
		{
			ExecForceStoreMinimalTuple(probe->row, slot, false);
			*result = slot;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_insert(HTAB *table, MemoryContext ctx, const uint8 *bytes, uint32 len,
									const uint8 *row, uint32 size, SiftErrBuf *err);
SiftStatus
sift_keyed_insert(HTAB *table, MemoryContext ctx, const uint8 *bytes, uint32 len, const uint8 *row,
				  uint32 size, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MinimalTuple key = (MinimalTuple)bytes;
		KeyedProbe *probe = hash_search(table, &key, HASH_ENTER, NULL);
		probe->key = memcpy(MemoryContextAlloc(ctx, len), bytes, len);
		probe->row = row ? memcpy(MemoryContextAlloc(ctx, size), row, size) : NULL;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_build(PlanState *loop, TupleTableSlot *outer, TupleTableSlot *key,
								   MemoryContext scratch, const uint8 **bytes, uint32 *len, SiftErrBuf *err);
SiftStatus
sift_keyed_build(PlanState *loop, TupleTableSlot *outer, TupleTableSlot *key, MemoryContext scratch,
				 const uint8 **bytes, uint32 *len, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const NestLoop *plan = (const NestLoop *)loop->plan;
		int i = 0;
		MemoryContext old;
		MinimalTuple tuple;
		MemoryContextReset(scratch);
		foreach_node(NestLoopParam, param, plan->nestParams)
		{
			key->tts_values[i] = slot_getattr(outer, param->paramval->varattno, &key->tts_isnull[i]);
			i++;
		}
		old = MemoryContextSwitchTo(scratch);
		tuple = keyed_tuple(key);
		MemoryContextSwitchTo(old);
		*bytes = (const uint8 *)tuple;
		*len = tuple->t_len;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_restore(MemoryContext scratch, const uint8 *bytes, uint32 len,
									 TupleTableSlot *slot, SiftErrBuf *err);
SiftStatus
sift_keyed_restore(MemoryContext scratch, const uint8 *bytes, uint32 len, TupleTableSlot *slot,
				   SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ExecForceStoreMinimalTuple(memcpy(MemoryContextAlloc(scratch, len), bytes, len), slot, false);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_rescan(PlanState *loop, PlanState *inner, TupleTableSlot *key,
									TupleTableSlot **result, SiftErrBuf *err);
SiftStatus
sift_keyed_rescan(PlanState *loop, PlanState *inner, TupleTableSlot *key, TupleTableSlot **result,
				  SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const NestLoop *plan = (const NestLoop *)loop->plan;
		int i = 0;
		foreach_node(NestLoopParam, param, plan->nestParams)
		{
			int id = param->paramno;
			inner->state->es_param_exec_vals[id] =
				(ParamExecData){.value = key->tts_values[i], .isnull = key->tts_isnull[i]};
			inner->chgParam = bms_add_member(inner->chgParam, id);
			i++;
		}
		ExecReScan(inner);
		*result = ExecProcNode(inner);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_keyed_flatten(TupleTableSlot *slot, MemoryContext scratch, const uint8 **bytes,
									 uint32 *len, SiftErrBuf *err);
SiftStatus
sift_keyed_flatten(TupleTableSlot *slot, MemoryContext scratch, const uint8 **bytes, uint32 *len,
				   SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(scratch);
		MinimalTuple tuple;
		slot_getallattrs(slot);
		tuple = keyed_tuple(slot);
		MemoryContextSwitchTo(old);
		*bytes = (const uint8 *)tuple;
		*len = tuple->t_len;
	}
	SIFT_HOST_CATCH();
	return st;
}
