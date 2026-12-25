/*
 * host_pg/agg_exec_leaf_ops.c - unified PG C-API leaf dispatcher (group/spill/rows/stream/vet/gpu).
 */
#include "postgres.h"

#include <errno.h>
#include <signal.h>
#include <stdalign.h>
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "access/xact.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/sortsupport.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/tuplestore.h"
#include "utils/varlena.h"
#include "utils/wait_event.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/fifo.h"
#include "agg/gen/gen.h"
#include "agg/gpu/cfg.h"
#include "agg/gpu/scan.h"
#include "agg/gpu/slot.h"
#include "agg/group/compact.h"
#include "agg/group/ext.h"
#include "agg/group/int.h"
#include "agg/group/nan.h"
#include "agg/group/rows.h"
#include "agg/ht/ht.h"
#include "agg/order/bsort.h"
#include "agg/spill.h"
#include "agg/stream_exec.h"
#include "agg/vet.h"
#include "agg/win/spill.h"
#include "agg/window.h"
#include "col/am.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/int_key.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/nan_fold.h"
#include "core/wide_datum.h"
#include "host_pg/ffi_pg.h"

typedef struct SiftAggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
} SiftAggLeafArgs;

StaticAssertDecl(offsetof(SiftAggGroup, budget) == 208, "G_BUDGET offset mismatch");
StaticAssertDecl(offsetof(SiftAggGroup, dist_budget) == 160, "G_DIST_BUDGET offset mismatch");
StaticAssertDecl(offsetof(SiftAggGroup, spilled) == 480, "G_SPILLED offset mismatch");
StaticAssertDecl(offsetof(SiftAggGroup, wb) == 520, "G_WB offset mismatch");
StaticAssertDecl(offsetof(SiftWideBatch, cap) == 8, "WB_CAP offset mismatch");
StaticAssertDecl(offsetof(SiftTextArena, cap) == 16, "TARENA_CAP offset mismatch");
StaticAssertDecl(offsetof(SiftHugeBytes, buf) == 8, "HB_BUF offset mismatch");
StaticAssertDecl(offsetof(SiftHugeBytes, len) == 16, "HB_LEN offset mismatch");

extern SiftStatus sift_rs_group_own_flush(const void *sh, const void *ht, void *put_fn, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_merge(const void *sh, void *m, const uint8 *rec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_begin(const void *sh, SiftErrBuf *err);
extern uint64 sift_rs_group_own_held(const void *sh);
extern void sift_rs_wide_acc_decimal(const AggAcc *acc, int scale, char *out_buf);
extern uint64 sift_agg_leaf_query_pg(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_agg_leaf_op_pg(uint32 op, SiftAggLeafArgs *a, MemoryContext saved_cx);
extern SiftStatus sift_agg_leaf_op(uint32 op, SiftAggLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_agg_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0);
extern void sift_r3_mcxt_reset(void *cx);
extern void sift_r3_mcxt_delete(void *cx);

void
sift_r3_mcxt_reset(void *cx)
{
	MemoryContextReset((MemoryContext) cx);
}

void
sift_r3_mcxt_delete(void *cx)
{
	MemoryContextDelete((MemoryContext) cx);
}

static void
r3_own_flush(const SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *buf, SiftRecPut put, void *arg)
{
	(void) buf;
	SIFT_RS_CALL(NULL, sift_rs_group_own_flush(sh, ht, (void *) put, arg, &_sift_eb));
}

static void
r3_own_merge(const SiftRadixShape *sh, SiftRecMerge *m, const uint8 *rec)
{
	SIFT_RS_CALL(NULL, sift_rs_group_own_merge(sh, m, rec, &_sift_eb));
}

static void
r3_own_begin(const SiftRadixShape *sh)
{
	SIFT_RS_CALL(NULL, sift_rs_group_own_begin(sh, &_sift_eb));
}

static uint64
r3_own_held(const SiftRadixShape *sh)
{
	return sift_rs_group_own_held(sh);
}

static Datum
out_sum_f64_datum(const SiftAggCall *a, const AggAcc *acc, bool *isnull)
{
	const int64 n = sift_agg_exact_float ? acc->n : fsum_count(acc);
	const double sum = sift_agg_exact_float ? acc_f64(acc) : fsum_value(acc);
	const int64 fsum_max = sift_limit(float_sum_rows, SIFT_AGG_FSUM_MAX_ROWS);

	*isnull = (n == 0);
	if (n == 0)
		return (Datum) 0;
	if ((uint64) n >= (uint64) fsum_max && !sift_agg_exact_float)
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("float8 sum over more than %lld rows", (long long) fsum_max)));
	if (sift_agg_kind_base(a->kind) == SAGG_SUM && a->arg.typid == FLOAT4OID)
		return DirectFunctionCall1(dtof, Float8GetDatum(sum));
	return Float8GetDatum(sift_agg_kind_base(a->kind) == SAGG_SUM ? sum : (sum + 0.0) / (double) n);
}

static Datum
out_wide_numeric(const AggAcc *acc, int scale)
{
	char		out[96];

	if (acc_wide_fits_i128(acc))
		return sift_agg_scaled_numeric(acc_i128(acc), scale);
	sift_rs_wide_acc_decimal(acc, scale, out);
	return DirectFunctionCall3(numeric_in, CStringGetDatum(out), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

static Datum
leaf_group_agg_datum_rest(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, bool *isnull)
{
	*isnull = false;
	if (group_is_gen(a))
		return agg_gen_datum(g->gen, (int) (a - g->spec->agg), (AggAcc *) acc, isnull);
	switch (a->kind)
	{
		case SAGG_SUM:
		case SAGG_AVG:
		case SAGG_SUM_DISTINCT:
		case SAGG_AVG_DISTINCT:
			if (sift_agg_class(a->arg.typid) == SAGG_C_F64)
				return out_sum_f64_datum(a, acc, isnull);
			if (group_sum_wide(a))
			{
				if (acc_wide_is_nan(acc))
					return sift_agg_numeric_nan();
				*isnull = (acc->n == 0);
				if (acc->n == 0)
					return (Datum) 0;
				if (sift_agg_kind_base(a->kind) == SAGG_AVG)
					return DirectFunctionCall2(numeric_div, out_wide_numeric(acc, a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n)));
				return out_wide_numeric(acc, a->arg.scale);
			}
			if (acc_is_nan(a, acc))
				return sift_agg_numeric_nan();
			*isnull = (acc->n == 0);
			if (acc->n == 0)
				return (Datum) 0;
			if (sift_agg_kind_base(a->kind) == SAGG_AVG)
				return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale), NumericGetDatum(int64_to_numeric(acc->n)));
			if (a->restype == INT8OID)
			{
				const SiftI128 s = acc_i128(acc);

				if ((s.hi == 0 && (int64) s.lo >= 0) || (s.hi == -1 && (int64) s.lo < 0))
					return Int64GetDatum((int64) s.lo);
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
			}
			return sift_agg_scaled_numeric(acc_i128(acc), a->arg.scale);
		default:
			if (acc_is_nan(a, acc))
				return sift_agg_numeric_nan();
			*isnull = (acc->n == 0);
			if (acc->n == 0)
				return (Datum) 0;
			if (a->arg.typid == FLOAT4OID)
				return sift_f4_datum(acc_f64(acc));
			if (a->arg.typid == FLOAT8OID)
				return Float8GetDatum(acc_f64(acc));
			if (a->arg.typid == NUMERICOID)
				return sift_agg_scaled_numeric((SiftI128) {.lo = acc->v0, .hi = (int64) acc->v0 < 0 ? -1 : 0}, a->arg.scale);
			return group_int_datum(a->arg.typid, (int64) acc->v0);
	}
}

/* ---- Non-throwing query / teardown dispatcher ---- */

uint64
sift_agg_leaf_query(uint32 op, const void *p0, const void *p1, int64 i0)
{
	switch (op)
	{
		case 1:
			return sift_hash_budget();
		case 2:
			return sift_work_budget();
		case 3:
			return sift_spill_arena_limit();
		case 4:
			return (uint64) (int) sift_gpu_mode;
		case 5:
			return (uint64) sift_collate_is_c((Oid) i0);
		case 6:
			return (uint64) IsMVCCSnapshot((Snapshot) p0);
		case 7:
			return (uint64) (((Relation) p0)->rd_rel->relam != HEAP_TABLE_AM_OID ? 0 : Min((int) i0, effective_io_concurrency));
		case 8:
			return (uint64) (kill((pid_t) i0, 0) == 0 || errno != ESRCH);
		case 9:
			return (uint64) (kill((pid_t) i0, 0) != 0 && errno == ESRCH);
		case 10:
			return (uint64) GetCurrentTimestamp();
		case 11:
			return (uint64) (uint32) MyProcPid;
		case 12:
			return (uint64) (uint32) MyProcNumber;
		case 13:
			SetLatch(&GetPGProcByNumber((ProcNumber) i0)->procLatch);
			return 0;
		case 14:
			MemoryContextReset((MemoryContext) p0);
			return 0;
		case 15:
			MemoryContextDelete((MemoryContext) p0);
			return 0;
		case 16:
			return (uint64) MemoryContextMemAllocated((MemoryContext) p0, i0 != 0);
		case 17:
			{
				const PlanState *ps = (const PlanState *) p0;
				double		r = (ps != NULL && ps->plan != NULL) ? ps->plan->plan_rows : 0.0;
				uint64		bits;

				memcpy(&bits, &r, sizeof(bits));
				return bits;
			}
		case 18:
			return (uint64) sift_agg_genkeys_is(p0, (int) i0);
		case 19:
			{
				uint32	   *uses = (uint32 *) p1;

				if (++(*uses) >= 64 || MemoryContextMemAllocated((MemoryContext) p0, false) > 65536)
				{
					MemoryContextReset((MemoryContext) p0);
					*uses = 0;
				}
				return 0;
			}
		case 20:
			return (uint64) (uintptr_t) ExecStoreMinimalTuple((MinimalTuple) p0, (TupleTableSlot *) p1, false);
		case 21:
			((ExprContext *) p0)->ecxt_outertuple = (TupleTableSlot *) p1;
			return 0;
		case 22:
			{
				double		r = sift_f4_datum_wide((Datum) i0);
				uint64		bits;

				memcpy(&bits, &r, sizeof(bits));
				return bits;
			}
		case 23:
			return (uint64) sift_int_key_datum((Oid) (uintptr_t) p0, i0);
		case 24:
			return (uint64) (uintptr_t) &((SortSupportData *) p0)[i0];
		case 35:
			tuplesort_end((Tuplesortstate *) p0);
			ExecDropSingleTupleTableSlot((TupleTableSlot *) p1);
			return 0;
		case 36:
			if (p0 != NULL)
				ExecDropSingleTupleTableSlot((TupleTableSlot *) p0);
			return 0;
		case 37:
			if (p0 != NULL)
				sift_bsort_end((SiftBlockSort *) p0);
			return 0;
		case 38:
			return (uint64) (uintptr_t) sift_rs_own((MemoryContext) p0, (void *) p1, (void (*) (void *)) (uintptr_t) i0);
		case 39:
			if (p0 != NULL)
				sift_rs_owned_drop((SiftRsOwned *) p0);
			return 0;
		case 40:
			return (uint64) (IsTransactionState() && !proc_exit_inprogress);
		case 41:
			sift_tarena_reset((SiftTextArena *) p0);
			return 0;
		case 42:
			{
				AggSet	   *set = (AggSet *) p0;

				set->shape.flush = r3_own_flush;
				set->shape.merge_rec = r3_own_merge;
				set->shape.part_begin = r3_own_begin;
				set->shape.held = r3_own_held;
				return 0;
			}
		case 43:
			{
				const text *t = DatumGetTextPP((Datum) (uintptr_t) p0);

				*(const uint8 **) p1 = (const uint8 *) VARDATA_ANY(t);
				return (uint64) VARSIZE_ANY_EXHDR(t);
			}
		case 44:
			sift_spill_drop((SiftSpillSet *) p0, (uint32) i0);
			return 0;
		case 46:
			return (uint64) group_acc_op((const SiftAggCall *) p0);
		case 47:
			return (uint64) sift_agg_spec_nvec((const SiftAggSpec *) p0);
		case 48:
			return (uint64) group_row_takes((const SiftAggGroup *) p0, (const SiftAggCall *) p1, (uint16) i0);
		case 49:
			return (uint64) (uintptr_t) sift_fmasks_rows((SiftFilterMasks *) p0);
		case 50:
			{
				const SiftAggLeafArgs *la = (const SiftAggLeafArgs *) p0;

				return (uint64) group_set_needs_check((const SiftAggGroup *) la->p[0], (const AggSet *) la->p[1],
													  la->u[0], la->u[1] != 0, (uint16) la->u[2]);
			}
		case 51:
			return agg_set_bytes((const AggSet *) p0);
		case 52:
			CHECK_FOR_INTERRUPTS();
			return 0;
		default:
			return sift_agg_leaf_query_pg(op, p0, p1, i0);
	}
}

/* ---- Unified throwing PG leaf-op dispatcher ---- */

SiftStatus
sift_agg_leaf_op(uint32 op, SiftAggLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;

	SIFT_HOST_TRY(err, st)
	{
		switch (op)
		{
			case 1: /* LOP_MCXT_CREATE */
				if (a->i[0] == 4)
				{
					a->p[2] = sift_mem_allocset_create((MemoryContext) a->p[0], "sift agg top k");
					a->i[1] = ((TupleDesc) a->p[1])->natts;
				}
				else
					a->p[1] = a->i[0] == 1 ? AllocSetContextCreate((MemoryContext) a->p[0], "sift window frame emit", ALLOCSET_SMALL_SIZES)
						: a->i[0] == 2 ? AllocSetContextCreate((MemoryContext) a->p[0], "sift window spill batch", ALLOCSET_SMALL_SIZES)
						: a->i[0] == 3 ? sift_mem_allocset_create((MemoryContext) a->p[0], "sift window partsort mem")
						: sift_mem_allocset_create((MemoryContext) a->p[0], "sift window frame");
				break;
			case 2: /* LOP_GET_TYPLENBYVAL */
				{
					int16		tl = 0;
					bool		bv = false;

					get_typlenbyval((Oid) a->u[0], &tl, &bv);
					a->i[0] = tl;
					a->u[1] = bv;
				}
				break;
			case 3: /* LOP_DATUM_COPY */
				if (a->p[0] != NULL)
					MemoryContextSwitchTo((MemoryContext) a->p[0]);
				a->u[2] = (uint64) datumCopy((Datum) a->u[0], a->u[1] != 0, (int16) a->i[0]);
				break;
			case 4: /* LOP_DATUM_SIZE */
				a->u[2] = (uint64) datumGetSize((Datum) a->u[0], a->u[1] != 0, (int16) a->i[0]);
				break;
			case 5: /* LOP_CSTRING_TO_TEXT */
				if (a->p[0] != NULL)
					MemoryContextSwitchTo((MemoryContext) a->p[0]);
				a->u[1] = (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) a->p[1], (int) a->u[0]));
				break;
			case 6: /* LOP_BUFFILE_READ_MAYBE_EOF */
				a->u[2] = (uint64) BufFileReadMaybeEOF((BufFile *) a->p[0], a->p[1], (size_t) a->u[0], a->u[1] != 0);
				break;
			case 7: /* LOP_BUFFILE_READ_REC */
				{
					SiftHugeBytes *hb = (SiftHugeBytes *) a->p[1];
					uint32		len = 0;

					if (BufFileReadMaybeEOF((BufFile *) a->p[0], &len, sizeof(len), true) == 0)
					{
						a->u[0] = 0;
						a->u[1] = 0;
					}
					else
					{
						sift_hbytes_reset(hb);
						sift_hbytes_room(hb, len);
						memcpy(hb->buf, &len, sizeof(len));
						BufFileReadExact((BufFile *) a->p[0], hb->buf + sizeof(len), len - sizeof(len));
						hb->len = len;
						a->u[0] = 1;
						a->u[1] = len;
					}
				}
				break;
			case 8: /* LOP_TARENA_RESIZE */
				a->p[2] = sift_tarena_resize((SiftTextArena *) a->p[0], a->p[1], (Size) a->u[0], (Size) a->u[1]);
				break;
			case 9: /* LOP_TX_RESET */
				{
					SiftAggGroup *g = (SiftAggGroup *) a->p[0];
					const SiftAggSpec *spec = g->spec;
					MemoryContext tmp = AllocSetContextCreate(g->cx, "sift agg text winners", ALLOCSET_SMALL_SIZES);
					char	  **keep = MemoryContextAllocZero(tmp, Max(g->nsets * spec->naggs, 1) * sizeof(char *));

					for (int s = 0; s < g->nsets; s++)
						for (int j = 0; j < spec->naggs && g->set[s].nk == 0; j++)
						{
							AggAcc	   *acc = &g->set[s].plain[j];

							if (group_is_text_slot(&spec->agg[j]) && acc->n > 0 && !(((const SiftTextSlot *) acc)->pad & SIFT_TSLOT_INLINE))
								keep[s * spec->naggs + j] = memcpy(MemoryContextAlloc(tmp, (uint32) acc->v1), (const void *) (uintptr_t) acc->v0, (uint32) acc->v1);
						}
					sift_tarena_reset(&g->tx);
					for (int s = 0; s < g->nsets; s++)
						for (int j = 0; j < spec->naggs && g->set[s].nk == 0; j++)
							if (keep[s * spec->naggs + j] != NULL)
							{
								SiftTextSlot *t = (SiftTextSlot *) &g->set[s].plain[j];
								const int64 n = t->n;

								t->pad = 0;
								sift_tslot_set(&g->tx, t, keep[s * spec->naggs + j], (uint32) t->v1);
								t->n = n;
							}
					MemoryContextDelete(tmp);
				}
				break;
			case 10: /* LOP_WIN_VAR_WRITE */
				{
					BufFile   **sp = (BufFile **) a->p[1];
					int64	   *off = (int64 *) a->p[2];
					const bool	is_str = a->u[0] != 0;
					Size		sz;
					char	   *buf;

					if (*sp == NULL)
					{
						MemoryContextSwitchTo((MemoryContext) a->p[0]);
						*sp = BufFileCreateTemp(false);
						MemoryContextSwitchTo(saved_cx);
					}
					if (is_str)
					{
						const text *t = (const text *) DatumGetPointer((Datum) a->u[2]);

						sz = VARSIZE_ANY(t);
						buf = (char *) t;
					}
					else
					{
						char	   *at;

						sz = datumEstimateSpace((Datum) a->u[2], false, a->u[1] != 0, (int16) a->i[0]);
						buf = palloc(sz);
						at = buf;
						datumSerialize((Datum) a->u[2], false, a->u[1] != 0, (int16) a->i[0], &at);
						sz = (Size) (at - buf);
					}
					if (a->u[3] != 0)
						BufFileSeek(*sp, 0, *off, SEEK_SET);
					BufFileWrite(*sp, buf, sz);
					if (!is_str)
						pfree(buf);
					a->i[1] = *off;
					a->u[4] = (uint32) sz;
					*off += (int64) sz;
				}
				break;
			case 11: /* LOP_WIN_VAR_READ */
				{
					char	   *buf;
					Datum		res;

					SIFT_INVARIANT(BufFileSeek((BufFile *) a->p[0], 0, a->i[0], SEEK_SET) == 0,
								   "window: could not seek frame varlena spill");
					MemoryContextSwitchTo((MemoryContext) a->p[1]);
					buf = palloc((Size) a->u[1]);
					BufFileReadExact((BufFile *) a->p[0], buf, (Size) a->u[1]);
					if (a->u[0] != 0)
						res = PointerGetDatum(buf);
					else
					{
						bool		isnull = false;
						char	   *p = buf;

						res = datumRestore(&p, &isnull);
						pfree(buf);
					}
					a->u[2] = (uint64) res;
				}
				break;
			case 12: /* LOP_EXEC_PROC_NODE */
				{
					TupleTableSlot *s = ExecProcNode((PlanState *) a->p[0]);

					a->p[1] = TupIsNull(s) ? NULL : s;
				}
				break;
			case 13: /* LOP_TUPLESORT_PERFORM */
				tuplesort_performsort((Tuplesortstate *) a->p[0]);
				break;
			case 14: /* LOP_TUPLESORT_END */
				tuplesort_end((Tuplesortstate *) a->p[0]);
				break;
			case 15: /* LOP_PUT_DATUM_BYREF */
				{
					Datum		d = (Datum) a->u[0];
					int16		tl = (int16) a->i[0];
					struct varlena *flat = (tl == -1 && VARATT_IS_EXTERNAL(DatumGetPointer(d)))
						? pg_detoast_datum((struct varlena *) DatumGetPointer(d)) : NULL;
					const void *p = flat != NULL ? (const void *) flat : DatumGetPointer(d);
					const uint32 len = (uint32) datumGetSize(PointerGetDatum(p), false, tl);

					sift_hbytes_put((SiftHugeBytes *) a->p[0], &len, sizeof(len));
					sift_hbytes_put((SiftHugeBytes *) a->p[0], p, len);
					if (flat != NULL && (Pointer) flat != DatumGetPointer(d))
						pfree(flat);
				}
				break;
			case 16: /* LOP_GENKEYS_OP */
				if (a->u[0] == 0)
					a->u[1] = (uint64) sift_agg_genkeys_equal((struct SiftAggGenKeys *) a->p[0], (int) a->i[0], (const char **) a->p[1], (const char **) a->p[2]);
				else if (a->u[0] == 1)
					sift_agg_genkeys_put((const struct SiftAggGenKeys *) a->p[0], (int) a->i[0], a->i[1], (SiftHugeBytes *) a->p[1]);
				else if (a->u[0] == 2)
					a->i[1] = sift_agg_genkeys_get((struct SiftAggGenKeys *) a->p[0], (int) a->i[0], (const char **) a->p[1]);
				else if (a->u[0] == 4)
					sift_agg_genkeys_resolve((const struct SiftAggGenKeys *) a->p[0], (Datum *) a->p[1], (bool *) a->p[2], (uint32) a->u[1]);
				break;
			case 17: /* LOP_AGG_GEN_OP */
				if (a->u[0] == 0)
					agg_gen_state_put(a->p[0], (int) a->i[0], a->p[1], a->p[2]);
				else if (a->u[0] == 1)
					a->p[4] = (void *) agg_gen_state_take(a->p[0], (int) a->i[0], a->p[1], a->p[2], (const char *) a->p[3]);
				else if (a->u[0] == 2)
					agg_gen_restart(a->p[0]);
				else if (a->u[0] == 3)
					agg_gen_release(a->p[0]);
				else if (a->u[0] == 4)
					agg_gen_fold(a->p[0], (int) a->i[0], (AggAcc *) a->p[1], (SiftVec *const *) a->p[2], (uint16) a->u[1]);
				break;
			case 18: /* LOP_DU64_OP */
				if (a->u[0] == 0)
					a->p[1] = sift_du64_create((MemoryContext) a->p[0], a->u[1]);
				else if (a->u[0] == 1)
					a->u[2] = sift_du64_add((SiftDistinctU64 *) a->p[0], (const uint64 *) a->p[1], (uint32) a->u[1]);
				else if (a->u[0] == 2)
					sift_du64_each((SiftDistinctU64 *) a->p[0], (void (*) (void *, uint64)) a->p[1], a->p[2]);
				else if (a->u[0] == 3)
					sift_du64_free((SiftDistinctU64 *) a->p[0]);
				break;
			case 19: /* LOP_DU64G_OP */
				if (a->u[0] == 0)
					a->p[1] = sift_du64g_create((MemoryContext) a->p[0], a->u[1]);
				else if (a->u[0] == 1)
					a->u[2] = sift_du64g_add_batch((SiftDu64G *) a->p[0], (const uint32 *) a->p[1], (const uint64 *) a->p[2], (uint32) a->u[1]);
				else if (a->u[0] == 2)
					sift_du64g_pairs((SiftDu64G *) a->p[0], (SiftDu64GPair) a->p[1], a->p[2]);
				else if (a->u[0] == 3)
				{
					sift_du64g_set_budget((SiftDu64G *) a->p[0], a->u[1]);
					sift_du64g_groups((SiftDu64G *) a->p[0], (SiftDu64GGroup) a->p[1], a->p[2]);
				}
				else if (a->u[0] == 4)
					sift_du64g_free((SiftDu64G *) a->p[0]);
				else if (a->u[0] == 5)
				{
					sift_du64g_set_budget((SiftDu64G *) a->p[0], sift_du64g_bytes((SiftDu64G *) a->p[0]));
					sift_du64g_pairs((SiftDu64G *) a->p[0], (SiftDu64GPair) a->p[1], a->p[2]);
				}
				break;
			case 20: /* LOP_DICTSEEN_OP */
				if (a->u[0] == 0)
					a->p[1] = sift_dictseen_create((MemoryContext) a->p[0], a->u[1]);
				else if (a->u[0] == 1)
					a->u[2] = (uint64) sift_dictseen_batch((SiftDictSeen *) a->p[0], (const SiftDictSrc *) a->p[1], (const uint32 *) a->p[2],
														   (const uint64 *) a->p[3], (const uint64 *) a->p[4], (uint16) a->u[1],
														   (SiftDictSeenEmit) a->p[5], a->p[6]);
				else if (a->u[0] == 2)
					sift_dictseen_part((SiftDictSeen *) a->p[0], (const SiftDictSrc *) a->p[1], (SiftDictSeenEmit) a->p[2], a->p[3]);
				else if (a->u[0] == 3)
				{
					uint64		n = 0;

					a->u[1] = (uint64) sift_dictseen_exact((SiftDictSeen *) a->p[0], (SiftDictSeenEmit) a->p[1], a->p[2], &n);
					a->u[2] = n;
				}
				else if (a->u[0] == 4)
					sift_dictseen_drain((SiftDictSeen *) a->p[0], (SiftDictSeenEmit) a->p[1], a->p[2]);
				break;
			case 21: /* LOP_TIERED_OP */
				if (a->u[0] == 0)
					a->u[4] = (uint64) sift_tiered_add_slow((MemoryContext) a->p[0], a->u[1], (SiftTieredSet **) a->p[1],
															(SiftDu64G **) a->p[2], (AggAcc *) a->p[3], (uint32) a->u[2], a->u[3]);
				else if (a->u[0] == 1)
					sift_tiered_drain_acc((SiftTieredSet *) a->p[0], (AggAcc *) a->p[1], (SiftTieredEmitFn) a->p[2], a->p[3]);
				else if (a->u[0] == 2)
					sift_tiered_free((SiftTieredSet *) a->p[0]);
				break;
			case 22: /* LOP_FUSED_OP */
				if (a->u[0] == 0)
					a->p[1] = sift_fused_create((MemoryContext) a->p[0], a->u[1]);
				else if (a->u[0] == 1)
					a->u[2] = sift_fused_add_batch((SiftFusedDistinct *) a->p[0], (const uint32 *) a->p[1],
												   (const uint64 *) a->p[2], (const uint64 *) a->p[3], (uint32) a->u[1]);
				else if (a->u[0] == 2)
				{
					sift_fused_set_budget((SiftFusedDistinct *) a->p[0], a->u[1]);
					sift_fused_each((SiftFusedDistinct *) a->p[0], (SiftFusedVisitFn) a->p[1], a->p[2]);
				}
				else if (a->u[0] == 3)
					sift_fused_drain((SiftFusedDistinct *) a->p[0], (SiftFusedVisitFn) a->p[1], a->p[2]);
				break;
			case 23: /* LOP_HBYTES_OP */
				if (a->u[0] == 0)
					sift_hbytes_init((SiftHugeBytes *) a->p[0], CurrentMemoryContext);
				else if (a->u[0] == 1)
					sift_hbytes_init((SiftHugeBytes *) a->p[0], (MemoryContext) a->p[1]);
				else if (a->u[0] == 2)
					sift_hbytes_free((SiftHugeBytes *) a->p[0]);
				else if (a->u[0] == 3)
					sift_hbytes_put((SiftHugeBytes *) a->p[0], a->p[1], (size_t) a->u[1]);
				else if (a->u[0] == 4)
					sift_hbytes_put1((SiftHugeBytes *) a->p[0], (uint8) a->u[1]);
				else if (a->u[0] == 5)
					memset(sift_hbytes_room((SiftHugeBytes *) a->p[0], (size_t) a->u[1]), 0, (size_t) a->u[1]);
				else if (a->u[0] == 6)
					sift_hbytes_align((SiftHugeBytes *) a->p[0]);
				break;
			case 24: /* LOP_DKEY_DATUM */
				sift_dkey_vec((SiftDistinctKey *) a->p[0], (const SiftVec *) a->p[1], (uint16) a->u[0], NULL);
				break;
			case 25: /* LOP_MEM_OP */
				if (a->u[0] == 0)
				{
					SiftAggGroup *g = (SiftAggGroup *) a->p[0];

					sift_mem_init_slice(&g->mt, a->u[1] != 0 ? "agg_group" : "agg_group_nospill", g->cx, false, SIFT_BUDGET_HASH_MEM, g->budget);
				}
				else if (a->u[1] != 0)
					sift_mem_assert_within((SiftMemTracker *) a->p[0]);
				else
					sift_mem_assert_sampled((SiftMemTracker *) a->p[0]);
				break;
			case 26: /* LOP_TLHT_GSPILL_OP */
				{
					AggSet	   *set = (AggSet *) a->p[1];

					if (a->u[0] == 0)
					{
						SiftAggGroup *g = (SiftAggGroup *) a->p[0];

						MemoryContextSwitchTo(g->cx);
						set->tlht = MemoryContextAllocZero(g->cx, sizeof(SiftTwoLevelHT));
						sift_tlht_init_from_ht(set->tlht, &set->shape, &set->ht);
					}
					else if (a->u[0] == 1)
					{
						SiftAggGroup *g = (SiftAggGroup *) a->p[0];

						MemoryContextSwitchTo(g->cx);
						set->spill = sift_gspill_new(&set->shape, a->u[1]);
					}
					else if (a->u[0] == 2)
						sift_tlht_evict_coldest(((AggSet *) a->p[0])->tlht, ((AggSet *) a->p[0])->spill, a->u[1]);
					else if (a->u[0] == 3)
						sift_tlht_flush_to_spill(((AggSet *) a->p[0])->tlht, ((AggSet *) a->p[0])->spill, false);
					else if (a->u[0] == 4)
					{
						AggSet	   *s0 = (AggSet *) a->p[0];

						sift_tlht_destroy(s0->tlht);
						pfree(s0->tlht);
						s0->tlht = NULL;
					}
					else if (a->u[0] == 5)
						sift_gspill_put_ht((SiftGroupSpill *) a->p[0], (const SiftSaltedHT *) a->p[1]);
					else if (a->u[0] == 6)
						a->p[1] = sift_gspill_iter_begin((SiftGroupSpill *) a->p[0], a->u[1], a->u[2] != 0);
					else if (a->u[0] == 7)
						a->p[1] = (void *) sift_gspill_iter_next((SiftGroupSpillIter *) a->p[0]);
					else if (a->u[0] == 8)
						sift_gspill_iter_end((SiftGroupSpillIter *) a->p[0]);
					else if (a->u[0] == 9)
						sift_gspill_flush((SiftGroupSpill *) a->p[0]);
				}
				break;
			case 27: /* LOP_CELLS_ENTER */
				{
					SiftAggGroup *g = (SiftAggGroup *) a->p[0];
					SiftVec   *const **kv_io = (SiftVec *const **) a->p[2];

					MemoryContextSwitchTo(g->cx);
					if (a->u[1] != 0)
					{
						if (a->u[0] == UINT64_MAX)
							group_filter_use(g, (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[3]);
						else
							group_filter_use_mask(g, (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[3], a->u[0]);
					}
					if (g->spec->nkeys > 0 && g->gkeys != NULL)
						*kv_io = sift_agg_genkeys_apply(g->gkeys, (const SiftBatchSel *) a->p[1], *kv_io, true);
					a->p[4] = (void *) saved_cx;
					saved_cx = g->cx;
				}
				break;
			case 28: /* LOP_CELLS_GROUPED_SLOTS */
				(void) group_grouped_slots((SiftAggGroup *) a->p[0], (AggSet *) a->p[1], (uint16) a->u[0], (SiftVec *const *) a->p[2]);
				break;
			case 29: /* LOP_CELLS_PRESIZE */
				group_presize_set((SiftAggGroup *) a->p[0], (AggSet *) a->p[1]);
				break;
			case 30: /* LOP_OWN_PUT_CB */
				((SiftRecPut) a->p[0])(a->p[1], a->u[0], (const uint8 *) a->p[2], (uint32) a->u[1]);
				break;
			case 31: /* LOP_RW_ALLOC_ROWS */
				{
					SiftAggGroup *g = (SiftAggGroup *) a->p[0];
					MemoryContext cx = AllocSetContextCreate(g->cx, "sift agg group rows", ALLOCSET_SMALL_SIZES);

					MemoryContextSwitchTo(cx);
					a->p[2] = cx;
					a->p[1] = palloc0((Size) a->u[0]);
					a->p[3] = palloc0((Size) a->i[0] * (Size) a->u[1]);
					a->p[4] = palloc((Size) a->i[0] * (Size) a->u[2]);
					a->p[5] = palloc0((Size) Max(a->i[1], 1) * sizeof(SiftVec *));
					a->p[6] = palloc0((Size) Max(a->i[2], 1) * sizeof(SiftVec *));
				}
				break;
			case 32: /* LOP_RW_INIT_SLOT */
				MemoryContextSwitchTo((MemoryContext) a->p[0]);
				a->p[2] = (void *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0((Size) a->u[0]));
				sift_hbytes_init((SiftHugeBytes *) a->p[1], (MemoryContext) a->p[0]);
				break;
			case 33: /* LOP_RW_SORT_OP */
				if (a->u[0] == 0)
				{
					MemoryContextSwitchTo((MemoryContext) a->p[0]);
					a->p[1] = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) a->i[0], NULL, TUPLESORT_NONE);
				}
				else if (a->u[0] == 1)
				{
					SET_VARSIZE(a->p[1], (uint32) a->u[1]);
					tuplesort_putdatum((Tuplesortstate *) a->p[0], PointerGetDatum(a->p[1]), false);
				}
				else
				{
					Datum		d;
					bool		isnull;

					a->p[1] = tuplesort_getdatum((Tuplesortstate *) a->p[0], true, false, &d, &isnull, NULL)
						? (void *) VARDATA_ANY(DatumGetByteaPP(d)) : NULL;
				}
				break;
			case 34: /* LOP_RW_FIFO_OP */
				if (a->u[0] == 0)
				{
					SiftAggGroup *g = (SiftAggGroup *) a->p[0];
					SiftAggFifo *held = (SiftAggFifo *) a->p[2];
					const SiftAggSpec *spec = g->spec;
					TupleDesc	d;

					MemoryContextSwitchTo((MemoryContext) a->p[1]);
					d = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);
					for (int i = 0; i < spec->nkeys; i++)
					{
						const Oid	typid = (g->gkeys != NULL && sift_agg_genkeys_is(g->gkeys, i))
							? sift_agg_genkeys_typid(g->gkeys, i) : spec->key[i].typid;

						TupleDescInitEntry(d, i + 1, NULL, typid, -1, 0);
					}
					for (int j = 0; j < spec->naggs; j++)
						TupleDescInitEntry(d, spec->nkeys + j + 1, NULL, spec->agg[j].restype, -1, 0);
					sift_tupdesc_finalize(d);
					sift_agg_fifo_open(held, (MemoryContext) a->p[1]);
					a->p[5] = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
					MemoryContextSwitchTo(held->row_cx);
					while (group_tables_next(g, (Datum *) a->p[3], (bool *) a->p[4]))
						sift_agg_fifo_put(held, d, (Datum *) a->p[3], (bool *) a->p[4]);
				}
				else if (a->u[0] == 1)
				{
					TupleTableSlot *slot = sift_agg_fifo_get((SiftAggFifo *) a->p[0], (TupleTableSlot *) a->p[1]);

					if (slot == NULL)
						a->u[1] = 0;
					else
					{
						const TupleDesc desc = slot->tts_tupleDescriptor;
						Datum	   *vals = (Datum *) a->p[2];
						bool	   *nulls = (bool *) a->p[3];

						slot_getallattrs(slot);
						for (int c = 0; c < desc->natts; c++)
						{
							const Form_pg_attribute att = TupleDescAttr(desc, c);

							nulls[c] = slot->tts_isnull[c];
							vals[c] = nulls[c] ? (Datum) 0 : datumCopy(slot->tts_values[c], att->attbyval, att->attlen);
						}
						a->u[1] = 1;
					}
				}
				else
				{
					if (a->p[0] != NULL)
						ExecDropSingleTupleTableSlot((TupleTableSlot *) a->p[0]);
					sift_agg_fifo_close((SiftAggFifo *) a->p[1]);
					MemoryContextDelete((MemoryContext) a->p[2]);
				}
				break;
			case 35: /* LOP_RW_PREPARE_CB */
				((SiftAggRowPrepareFn) a->p[0])(a->p[1]);
				break;
			case 36: /* LOP_GROUP_LIFECYCLE */
				if (a->u[0] == 0)
					sift_agg_group_finish((SiftAggGroup *) a->p[0]);
				else
					a->u[1] = (uint64) sift_agg_group_next((SiftAggGroup *) a->p[0], (Datum *) a->p[1], (bool *) a->p[2]);
				break;
			case 82: /* LOP_WIN_CB */
				if (a->u[0] == 0)
					a->u[1] = (uint64) ((SiftWinNext) a->p[0])(a->p[1], (SiftWinBatch *) a->p[2]);
				else if (a->u[0] == 1)
					((SiftWinSkip) a->p[0])(a->p[1], (const int64 *) a->p[2], (const bool *) a->p[3]);
				else if (a->u[0] == 2)
					((SiftWinEmit) a->p[0])(a->p[1], (const SiftWinRow *) a->p[2]);
				else
				{
					double		va,
								vb,
								r;

					memcpy(&va, &a->u[3], sizeof(va));
					memcpy(&vb, &a->u[4], sizeof(vb));
					r = sift_f8_add(sift_nan_op(a->u[1] != 0, a->u[2] != 0), va, vb);
					memcpy(&a->u[5], &r, sizeof(r));
				}
				break;
			case 83: /* LOP_STREAM_CB */
				if (a->u[0] == 0)
					a->u[1] = (uint64) ((SiftStreamNext) a->p[0])(a->p[1], (SiftStreamBatch *) a->p[2]);
				else if (a->u[0] == 1)
					((void (*) (void *, const SiftStreamGroup *)) a->p[0])(a->p[1], (const SiftStreamGroup *) a->p[2]);
				else
					((void (*) (void *, const SiftStreamRow *)) a->p[0])(a->p[1], (const SiftStreamRow *) a->p[2]);
				break;
			case 84: /* LOP_VET_OP */
				if (a->u[0] == 0)
					a->u[2] = (uint64) VM_ALL_VISIBLE(((SiftAggVet *) a->p[0])->heap, (BlockNumber) a->u[1], &((SiftAggVet *) a->p[0])->vmbuf);
				else if (a->u[0] == 1)
					a->u[1] = (uint64) ((bool (*) (void *)) a->p[0])(a->p[1]);
				else if (a->u[0] == 2)
					PrefetchBuffer((Relation) a->p[0], MAIN_FORKNUM, (BlockNumber) a->u[1]);
				else if (a->u[0] == 3)
				{
					SiftAggVet *v = (SiftAggVet *) a->p[0];
					ItemPointerData ptr;
					bool		again = false,
								dead = false;

					ItemPointerSet(&ptr, (BlockNumber) a->u[1], (OffsetNumber) a->u[2]);
					a->u[3] = (uint64) table_index_fetch_tuple(v->fetch, &ptr, v->snap, v->slot, &again, &dead);
				}
				else
				{
					SiftAggVet *v = (SiftAggVet *) a->p[0];
					bool		found = sift_agg_vet_fetch(v, a->u[1]);

					a->u[2] = (uint64) found;
					if (found)
					{
						ItemPointerData tid = v->slot->tts_tid;

						a->u[3] = ((uint64) ItemPointerGetBlockNumberNoCheck(&tid) << 16) | ItemPointerGetOffsetNumberNoCheck(&tid);
					}
				}
				break;
			case 85: /* LOP_GPU_OP */
				if (a->u[0] == 0)
				{
					if (a->u[1] != 0)
						ResetLatch(MyLatch);
					(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (int) a->i[0], PG_WAIT_EXTENSION);
					if (a->u[1] == 0)
						ResetLatch(MyLatch);
					CHECK_FOR_INTERRUPTS();
				}
				else
					((SiftGpuResSink) a->p[0])((SiftGpuResPart) a->u[1], a->p[1], (uint32) a->u[2], a->u[3], a->p[2]);
				break;
			case 86: /* LOP_GROUP_DATUM_OP */
				if (a->u[0] == 6)
					a->u[1] = (uint64) NumericGetDatum(int64_to_numeric(a->i[0]));
				else if (a->u[0] == 8)
				{
					bool		isnull = false;

					a->u[2] = (uint64) leaf_group_agg_datum_rest((const SiftAggGroup *) a->p[0], (const SiftAggCall *) a->p[1], (const AggAcc *) a->p[2], &isnull);
					a->u[3] = (uint64) isnull;
				}
				break;
			case 88: /* LOP_GROUP_CALL_CB */
				if (a->u[0] == 0)
					((SiftAggDistPut) a->p[0])(a->p[1], (uint32) a->u[1], (uint32) a->u[2], a->p[2], (uint32) a->u[3]);
				else if (a->u[0] == 1)
					((void (*) (void *, uint32, uint32, const SiftAggSlot64 *, uint64, uint64)) a->p[0])(a->p[1], (uint32) a->u[1], (uint32) a->u[2], (const SiftAggSlot64 *) a->p[2], a->u[3], a->u[4]);
				else if (a->u[0] == 2)
					((AggCompactFn) a->p[0])(a->p[1], (const uint64 *) a->p[2]);
				else if (a->u[0] == 3)
					a->u[2] = (uint64) ((GroupAccFn) a->p[0])((const SiftAggGroup *) a->p[1], (uint32) a->u[1], (const AggAcc *) a->p[2]);
				break;
			case 92: /* LOP_GROUP_FILTER_TAKE */
				{
					uint16		taken = 0;

					a->p[3] = (void *) group_filter_take((const SiftAggGroup *) a->p[0], (const SiftAggCall *) a->p[1],
														 (const SiftBatchSel *) a->p[2], &taken);
					a->u[0] = taken;
				}
				break;
			case 94: /* LOP_DIST_CALLBACK_OP */
				if (a->u[0] == 0)
				{
					double		d;

					memcpy(&d, &a->u[1], sizeof(d));
					group_sum_f64((AggAcc *) a->p[0], d, sift_agg_nan_op((const SiftAggCall *) a->p[1]));
				}
				else if (a->u[0] == 1)
					sift_tslot_offer((SiftTextArena *) a->p[0], (SiftTextSlot *) a->p[1], a->u[1] != 0,
									 (const char *) a->p[2], (uint32) a->u[2], NULL, NULL);
				break;
			case 95: /* LOP_GROUP_HT_OVERFLOW */
				a->u[1] = (uint64) group_ht_any((const SiftAggGroup *) a->p[0], (uint32) a->u[0], (const SiftSaltedHT *) a->p[1], group_acc_may_overflow);
				break;
			default:
				sift_agg_leaf_op_pg(op, a, saved_cx);
				break;
		}
	}
	SIFT_HOST_CATCH();
	if (CurrentMemoryContext != saved_cx)
		MemoryContextSwitchTo(saved_cx);
	return st;
}
