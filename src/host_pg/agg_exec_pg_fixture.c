/* check-memory: allow-allocs test-only SQL fixture */
#include "postgres.h"
#ifdef SIFT_TESTING
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "parser/analyze.h"
#include "rewrite/rewriteHandler.h"
#include "storage/lmgr.h"
#include "tcop/tcopprot.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"
#include "agg/cost/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/ffi.h"
#include "agg/group/ffi.h"
#include "agg/ht/ffi.h"
#include "agg/join/ffi.h"
#include "agg/par/ffi.h"
#include "agg/topn/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "agg/win/ffi.h"
#include "core/ffi.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#include "host_pg/ffi_pg.h"

extern SiftStatus sift_check_arg(FunctionCallInfo fc, int index, int *count, bool *isnull, Datum *value);
SiftStatus
sift_check_arg(FunctionCallInfo fc, int index, int *count, bool *isnull, Datum *value)
{
	*count = fc->nargs;
	*isnull = index >= fc->nargs || fc->args[index].isnull;
	*value = *isnull ? 0 : fc->args[index].value;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_cstring(Datum value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_cstring(Datum value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = text_to_cstring(DatumGetTextPP(value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_text(const char *str, Datum *result, SiftErrBuf *err);
SiftStatus
sift_check_text(const char *str, Datum *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = PointerGetDatum(cstring_to_text(str));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_unpack(Datum value, int element, Datum **values, bool **nulls, int *count,
									SiftErrBuf *err);
SiftStatus
sift_check_unpack(Datum value, int element, Datum **values, bool **nulls, int *count, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Oid oid = (Oid)element;
		int16 len = (oid == INT4OID || oid == DATEOID)						   ? 4
					: oid == BOOLOID										   ? 1
					: (oid == TEXTOID || oid == JSONBOID || oid == NUMERICOID) ? -1
																			   : 8;
		deconstruct_array(DatumGetArrayTypeP((Datum)value), oid, len, len > 0,
						  len == 8	 ? 'd'
						  : len == 1 ? 'c'
									 : 'i',
						  values, nulls, count);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_srf(FunctionCallInfo fc, ReturnSetInfo **result, SiftErrBuf *err);
SiftStatus
sift_check_srf(FunctionCallInfo fc, ReturnSetInfo **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		InitMaterializedSRF(fc, 0);
		*result = (ReturnSetInfo *)fc->resultinfo;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_put(ReturnSetInfo *set, Datum *values, bool *nulls, SiftErrBuf *err);
SiftStatus
sift_check_put(ReturnSetInfo *set, Datum *values, bool *nulls, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		tuplestore_putvalues(set->setResult, set->setDesc, values, nulls);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_record(FunctionCallInfo fc, Datum *values, bool *nulls, Datum *result,
									SiftErrBuf *err);
SiftStatus
sift_check_record(FunctionCallInfo fc, Datum *values, bool *nulls, Datum *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		TupleDesc td;
		if (get_call_result_type((FunctionCallInfo)fc, NULL, &td) != TYPEFUNC_COMPOSITE)
			elog(ERROR, "return type must be a row type");
		*result =
			(uint64)HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), (Datum *)values, (bool *)nulls));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_array(Datum *values, bool *nulls, int count, int oid, Datum *result,
								   SiftErrBuf *err);
SiftStatus
sift_check_array(Datum *values, bool *nulls, int count, int oid, Datum *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		int dims[1] = {count}, lbs[1] = {1};
		*result = (uint64)PointerGetDatum(oid == INT8OID
											  ? construct_array_builtin((Datum *)values, count, INT8OID)
											  : construct_md_array((Datum *)values, (bool *)nulls, 1, dims,
																   lbs, TEXTOID, -1, false, TYPALIGN_INT));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_numeric(Datum value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_numeric(Datum value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = DatumGetCString(DirectFunctionCall1(numeric_out, value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_timestamp(Datum value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_timestamp(Datum value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = DatumGetCString(DirectFunctionCall1(timestamp_out, value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_timestamptz(Datum value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_timestamptz(Datum value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = DatumGetCString(DirectFunctionCall1(timestamptz_out, value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_float(double value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_float(double value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = float8out_internal(value);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_output(int oid, Datum value, char **result, SiftErrBuf *err);
SiftStatus
sift_check_output(int oid, Datum value, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = OidOutputFunctionCall(oid, value);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_exists(Datum value, const char *str, bool *result, SiftErrBuf *err);
SiftStatus
sift_check_exists(Datum value, const char *str, bool *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = DatumGetBool(DirectFunctionCall2(jsonb_exists, value, CStringGetTextDatum(str)));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_nan(Datum value, bool *result, SiftErrBuf *err);
SiftStatus
sift_check_nan(Datum value, bool *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = numeric_is_nan(DatumGetNumeric(value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_divide(int64 value, int scale, Datum *result, SiftErrBuf *err);
SiftStatus
sift_check_divide(int64 value, int scale, Datum *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = NumericGetDatum(int64_div_fast_to_numeric(value, scale));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_scale(Datum value, int scale, int64 *result, SiftErrBuf *err);
SiftStatus
sift_check_scale(Datum value, int scale, int64 *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool bad = false;
		int64 p10 = 1;
		for (int i = 0; i < scale; i++)
			p10 *= 10;
		*result = sift_numeric_int8(
			sift_numeric_mul(DatumGetNumeric((Datum)value), int64_to_numeric(p10), &bad), &bad);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_output_info(int oid, uint64 *result, SiftErrBuf *err);
SiftStatus
sift_check_output_info(int oid, uint64 *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		bool varlena;
		Oid output;
		getTypeOutputInfo(oid, &output, &varlena);
		*result = output;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_float4(double value, Datum *result);
SiftStatus
sift_check_float4(double value, Datum *result)
{
	*result = sift_f4_datum(value);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_interrupt(SiftErrBuf *err);
SiftStatus
sift_check_interrupt(SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_error(int code, const char *message, SiftErrBuf *err);
SiftStatus
sift_check_error(int code, const char *message, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ereport(ERROR, (errcode(code ? code : ERRCODE_INTERNAL_ERROR), errmsg("%s", message)));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_alloc(uint64 size, uint64 alignment, bool zero, void **result, SiftErrBuf *err);
SiftStatus
sift_check_alloc(uint64 size, uint64 alignment, bool zero, void **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = palloc_aligned(size, alignment ? alignment : 8, zero ? MCXT_ALLOC_ZERO : 0);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_context(MemoryContext *result, SiftErrBuf *err);
SiftStatus
sift_check_context(MemoryContext *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = AllocSetContextCreate(CurrentMemoryContext, "sift test ctx", ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_delete(MemoryContext ctx, SiftErrBuf *err);
SiftStatus
sift_check_delete(MemoryContext ctx, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextDelete(ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_switch(MemoryContext ctx, MemoryContext *old);
SiftStatus
sift_check_switch(MemoryContext ctx, MemoryContext *old)
{
	*old = MemoryContextSwitchTo(ctx);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_memory(int64 *size);
SiftStatus
sift_check_memory(int64 *size)
{
	*size = work_mem;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_zone(void **result, SiftErrBuf *err);
SiftStatus
sift_check_zone(void **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = zone_open(CurrentMemoryContext, session_timezone);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_current(MemoryContext *ctx);
SiftStatus
sift_check_current(MemoryContext *ctx)
{
	*ctx = CurrentMemoryContext;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_explain(bool verbose, bool json, const SiftAggExplainStats *stats, int count,
									 char **result, SiftErrBuf *err);
SiftStatus
sift_check_explain(bool verbose, bool json, const SiftAggExplainStats *stats, int count, char **result,
				   SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ExplainState *es = NewExplainState();
		es->analyze = true;
		es->verbose = verbose;
		es->format = json ? EXPLAIN_FORMAT_JSON : EXPLAIN_FORMAT_TEXT;
		es->indent = 1;
		ExplainBeginOutput(es);
		sift_agg_explain(es, (const SiftAggExplainStats *)stats, "avx512", count, count);
		ExplainEndOutput(es);
		*result = es->str->data;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_workers(const SiftCostInputs *input, double rows, bool parallel, bool force,
									 int max_workers, int *workers, double *startup, double *total,
									 SiftErrBuf *err);
SiftStatus
sift_check_workers(const SiftCostInputs *input, double rows, bool parallel, bool force, int max_workers,
				   int *workers, double *startup, double *total, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*workers = sift_agg_choose_workers(input, rows, parallel, force, 0.0, max_workers, startup, total);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_group(SiftAggSpec *spec, SiftAggGroup **result, SiftErrBuf *err);
SiftStatus
sift_check_group(SiftAggSpec *spec, SiftAggGroup **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		TupleDesc td = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);
		if (spec->nkeys > 0)
			TupleDescInitEntry(td, 1, "k", INT4OID, -1, 0);
		for (int j = 0; j < spec->naggs; j++)
			TupleDescInitEntry(td, spec->nkeys + 1 + j, "n", INT8OID, -1, 0);
		sift_tupdesc_finalize(td);
		*result = sift_agg_group_new(spec, CurrentMemoryContext, BlessTupleDesc(td));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_eval(const SiftVexprProg *prog, const SiftVexprIn *input, const uint64 *mask,
								  int count, SiftVexprOut *out, SiftVexprCtx **result, SiftErrBuf *err);
SiftStatus
sift_check_eval(const SiftVexprProg *prog, const SiftVexprIn *input, const uint64 *mask, int count,
				SiftVexprOut *out, SiftVexprCtx **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_aggkern_init();
		*result = sift_vexpr_ctx_new(CurrentMemoryContext);
		sift_vexpr_eval(*result, prog, input, mask, count, out);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_free(SiftVexprCtx *ctx, SiftErrBuf *err);
SiftStatus
sift_check_free(SiftVexprCtx *ctx, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_vexpr_ctx_free(ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_launch(int workers, uint64 coord_size, uint64 bytes, uint64 chunks, int64 parts,
									int64 batch, const void *data, ParallelContext **context, void **shared,
									shm_mq_handle ***queues, int *launched, SiftErrBuf *err);
SiftStatus
sift_check_launch(int workers, uint64 coord_size, uint64 bytes, uint64 chunks, int64 parts, int64 batch,
				  const void *data, ParallelContext **context, void **shared, shm_mq_handle ***queues,
				  int *launched, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		ParallelContext *pcxt;
		void *sh_p, *coord;
		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_radix_test_worker", workers);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size)coord_size);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size)bytes + SIFT_PAR_SHM_ALIGN);
		shm_toc_estimate_keys(&pcxt->estimator, 2);
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			elog(ERROR, "no shared memory for the parallel test");
		sh_p = (void *)TYPEALIGN(SIFT_PAR_SHM_ALIGN,
								 (uintptr_t)shm_toc_allocate(pcxt->toc, (Size)bytes + SIFT_PAR_SHM_ALIGN));
		memcpy(sh_p, data, (Size)bytes);
		coord = sift_par_coord_init(shm_toc_allocate(pcxt->toc, (Size)coord_size), pcxt->seg, (uint32)chunks,
									workers, (uint32)parts, (uint32)batch);
		shm_toc_insert(pcxt->toc, UINT64CONST(0x5200000000000001), coord);
		shm_toc_insert(pcxt->toc, UINT64CONST(0x5200000000000002), sh_p);
		LaunchParallelWorkers(pcxt);
		*context = pcxt;
		*shared = coord;
		*queues = sift_par_leader_queues((SiftParCoord *)coord, pcxt->seg, pcxt);
		*launched = pcxt->nworkers_launched;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_finish(ParallelContext *ctx, SiftParCoord *coord, uint64 *rows, uint64 *groups,
									uint64 *chunks, int64 *parts, int64 *spills, SiftErrBuf *err);
SiftStatus
sift_check_finish(ParallelContext *ctx, SiftParCoord *coord, uint64 *rows, uint64 *groups, uint64 *chunks,
				  int64 *parts, int64 *spills, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		int spilled = 0;
		WaitForParallelWorkersToFinish((ParallelContext *)ctx);
		for (uint32 i = 0; i < coord->n_parts; i++)
			spilled += (int)pg_atomic_read_u32(&coord->parts[i].spilled);
		*rows = pg_atomic_read_u64(&coord->total_rows_scanned);
		*groups = pg_atomic_read_u64(&coord->total_groups_out);
		*chunks = (uint64)Min(pg_atomic_read_u32(&coord->next_free_chunk), coord->max_chunks);
		*parts = (int64)coord->n_parts;
		*spills = (int64)spilled;
		DestroyParallelContext((ParallelContext *)ctx);
		ExitParallelMode();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_attach(dsm_segment *seg, shm_toc *toc, void **coord, void **data, uint64 *queue,
									SiftErrBuf *err);
SiftStatus
sift_check_attach(dsm_segment *seg, shm_toc *toc, void **coord, void **data, uint64 *queue, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*coord = shm_toc_lookup((shm_toc *)toc, UINT64CONST(0x5200000000000001), false);
		*data = shm_toc_lookup((shm_toc *)toc, UINT64CONST(0x5200000000000002), false);
		*queue = (uint64)(uintptr_t)sift_par_worker_attach((SiftParCoord *)*coord, (dsm_segment *)seg);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_detach(uint64 queue, SiftErrBuf *err);
SiftStatus
sift_check_detach(uint64 queue, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		shm_mq_detach((shm_mq_handle *)(uintptr_t)queue);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_drain(shm_mq_handle **queues, int workers, void *consume, void *ctx,
								   SiftErrBuf *err);
SiftStatus
sift_check_drain(shm_mq_handle **queues, int workers, void *consume, void *ctx, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_radix_drain(queues, workers, (SiftRadixConsume)consume, ctx);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_rows_scanned(SiftParCoord *coord, uint64 count);
SiftStatus
sift_check_rows_scanned(SiftParCoord *coord, uint64 count)
{
	pg_atomic_fetch_add_u64(&coord->total_rows_scanned, count);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_groups_out(SiftParCoord *coord, uint64 count);
SiftStatus
sift_check_groups_out(SiftParCoord *coord, uint64 count)
{
	pg_atomic_fetch_add_u64(&coord->total_groups_out, count);
	return SIFT_STATUS_OK;
}

#endif
