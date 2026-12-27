#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"
#include "datatype/timestamp.h"

typedef struct F2eField
{
	uint8 tag;
	bool isnull;
	uint64 val;
} F2eField;

typedef struct CInspRelInfo
{
	Relation rel;
	int am;
	bool is_derived, is_empty, is_col;
	int ncols;
	uint16 major;
	bool is_bm25, is_proj;
} CInspRelInfo;

typedef struct CInspScopeLens
{
	bool cow;
	uint64 em, total, l0, l1, l2, dayblocks, topk, monthmap;
} CInspScopeLens;

typedef struct MtDerivedParts
{
	Relation index;
	SiftF2Counts count;
} MtDerivedParts;

#ifdef SIFT_TESTING
extern Datum sift_f2s3_test_stats_sql_rs(FunctionCallInfo fcinfo, int32 which, bool reset);
extern int32 sift_f2s3_loc_cache_count_rs(void);
#endif
extern Datum sift_f2s3_inspect_breakdown_rs(FunctionCallInfo fcinfo, Oid relid, bool exact);
extern Datum sift_f2s3_inspect_sections_rs(FunctionCallInfo fcinfo, Oid relid, bool exact);
extern Datum sift_f2s3_inspect_shrink_detail_rs(FunctionCallInfo fcinfo, Oid relid, bool *isnull);
extern Datum sift_f2s3_inspect_granules_rs(FunctionCallInfo fcinfo, Oid relid);
PG_FUNCTION_INFO_V1(sift_index_size_breakdown);
Datum
sift_index_size_breakdown(PG_FUNCTION_ARGS)
{
	return sift_f2s3_inspect_breakdown_rs(fcinfo, PG_GETARG_OID(0),
										  PG_NARGS() > 1 && PG_GETARG_BOOL(1));
}

Datum
sift_f2_sections(PG_FUNCTION_ARGS)
{
	return sift_f2s3_inspect_sections_rs(fcinfo, PG_GETARG_OID(0),
										 PG_NARGS() > 1 && PG_GETARG_BOOL(1));
}

PG_FUNCTION_INFO_V1(sift_shrink_detail);
Datum
sift_shrink_detail(PG_FUNCTION_ARGS)
{
	bool isnull = false;
	Datum d = sift_f2s3_inspect_shrink_detail_rs(fcinfo, PG_GETARG_OID(0), &isnull);
	if (isnull)
		PG_RETURN_NULL();
	return d;
}

PG_FUNCTION_INFO_V1(sift_col_granules);
Datum
sift_col_granules(PG_FUNCTION_ARGS)
{
	return sift_f2s3_inspect_granules_rs(fcinfo, PG_GETARG_OID(0));
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_probe_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_vac_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_tid_indexes);
Datum
sift_test_f2_tid_indexes(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(sift_f2s3_loc_cache_count_rs());
}

Datum
sift_test_f2_probe_stats(PG_FUNCTION_ARGS)
{
	return sift_f2s3_test_stats_sql_rs(fcinfo, 0, PG_GETARG_BOOL(0));
}

Datum
sift_test_f2_vac_stats(PG_FUNCTION_ARGS)
{
	return sift_f2s3_test_stats_sql_rs(fcinfo, 1, PG_GETARG_BOOL(0));
}
#endif

static void
mt_derived_parts_cb(void *arg)
{
	MtDerivedParts *c = arg;
	bool g = sift_horizon_read_guard(c->index);
	SiftColMetaPageData m = sift_col_meta_read(c->index);
	SiftDerivedLedger l;
	sift_derived_ledger_read(c->index, &m, &l, false);
	sift_horizon_read_unguard(c->index, g);
	for (int i = 0; i < l.n; i++)
		c->count.parts += l.records[i].link.derived_gen != 0;
}

static Relation
mt_open_f2(Oid relid, LOCKMODE lock, bool worker)
{
	Relation rel;
	sift_inspect_expect(relid, worker ? NULL : "sift_col", NULL);
	if (worker)
	{
		if (!ConditionalLockRelationOid(relid, AccessShareLock))
			return NULL;
		rel = try_relation_open(relid, NoLock);
		if (!rel)
		{
			UnlockRelationOid(relid, AccessShareLock);
			return NULL;
		}
	}
	else
	{
		rel = sift_try_open_index_under(relid, lock, AccessShareLock);
		if (!rel)
			sift_rel_missing(relid);
	}
	sift_check_inspect(RelationGetRelid(rel));
	if (!worker)
		sift_inspect_require_ready(rel);
	return rel;
}

static void
check_fsm(void *arg)
{
	(void) sift_fsm_check(arg);
}

static void
check_manifest(void *arg)
{
	(void) sift_manifest_check(arg);
}

static void
check_delta(void *arg)
{
	SiftManifestRead mr = sift_manifest_read_range(arg, NULL, NULL);
	for (int i = 0; i < mr.n; i++)
		sift_col_delta_check(arg, &mr.entries[i]);
}

static void
check_tier(void *arg)
{
	(void) sift_tier_check_remote(arg);
}

static void
check_blocks(void *arg)
{
	(void) sift_f2_check_blocks(arg);
}

static void
check_keys(void *arg)
{
	(void) sift_f2_check_keys(arg);
}

static void
check_journal(void *arg)
{
	(void) sift_f2_journal_check(arg);
}

static void
check_heap(void *arg)
{
	(void) sift_f2_check_heap(arg);
}

SiftStatus
f2e_check_relation(SiftCheck *ck, Relation rel, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftCheckStep steps[] = {check_fsm,	 check_manifest, check_delta,
								 check_tier, check_blocks,	 check_keys};
		for (int i = 0; i < lengthof(steps); i++)
			if (!sift_check_step(ck, SIFT_CHECK_WHOLE, steps[i], rel))
				break;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_check_journal(SiftCheck *ck, Relation rel, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_journal, rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_check_heap(SiftCheck *ck, Relation rel, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_check_step(ck, SIFT_CHECK_WHOLE, check_heap, rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_verify(Relation rel, bool heap, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		check_fsm(rel);
		check_manifest(rel);
		check_delta(rel);
		check_tier(rel);
		check_blocks(rel);
		ereport(NOTICE, (errmsg("sift_col index \"%s\": %s", RelationGetRelationName(rel),
								sift_f2_check_keys(rel))));
		check_journal(rel);
		if (heap)
			check_heap(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_diagnostic_open(FunctionCallInfo fcinfo, Oid indexoid, SiftErrCtx *ctx, Relation *index,
					bool *heap, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid rid = fcinfo ? PG_GETARG_OID(0) : indexoid;
		*index = mt_open_f2(rid, AccessShareLock, false);
		sift_check_maintain(RelationGetRelid(*index));
		if (fcinfo)
			*heap = PG_GETARG_BOOL(1);
	}
	SIFT_HOST_CATCH();
	if (status == SIFT_STATUS_OK)
		sift_errctx_push_diagnostic(ctx, RelationGetRelid(*index));
	return status;
}

SiftStatus
f2e_open(FunctionCallInfo fcinfo, int mode, Relation *index, BlockNumber *blocks, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid rid = PG_GETARG_OID(0);
		if (mode == 3 &&
			(get_rel_relkind(rid) != RELKIND_INDEX || sift_am_oid_is_derived(get_rel_relam(rid))))
		{
			sift_inspect_expect(rid, NULL, NULL);
			sift_check_inspect(rid);
			*index = try_relation_open(rid, AccessShareLock);
			if (!*index)
				sift_rel_missing(rid);
		}
		else
			*index = mt_open_f2(rid, AccessShareLock, mode == 2);
		*blocks = *index ? RelationGetNumberOfBlocks(*index) : 0;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_close(Relation rel, bool is_index, SiftErrCtx *ctx)
{
	if (is_index)
		index_close(rel, AccessShareLock);
	else
		relation_close(rel, AccessShareLock);
	if (ctx)
		sift_errctx_pop(ctx);
}

static Datum
field_datum(const F2eField *field)
{
	uint64 value = field->val;
	switch (field->tag)
	{
		case 1:
			return Int64GetDatum((int64) value);
		case 2:
			return Int32GetDatum((int32) value);
		case 3:
			return BoolGetDatum(value != 0);
		case 4:
			return CStringGetTextDatum((const char *) (uintptr_t) value);
		case 5:
			return ObjectIdGetDatum((Oid) value);
		case 6:
			return TimestampTzGetDatum((TimestampTz) value);
		case 7:
			return TransactionIdGetDatum((TransactionId) value);
		case 8:
			return FullTransactionIdGetDatum(FullTransactionIdFromU64(value));
		case 9:
		{
			double number;
			memcpy(&number, &value, sizeof(number));
			return DirectFunctionCall1(float8_numeric, Float8GetDatum(number));
		}
		default:
			return (Datum) value;
	}
}

SiftStatus
f2e_emit(FunctionCallInfo fcinfo, ReturnSetInfo *rsi, const F2eField *fields, Size n, Datum *result,
		 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Datum values[16] = {0};
		bool nulls[16] = {false};
		for (Size i = 0; i < n; i++)
		{
			nulls[i] = fields[i].isnull;
			if (!nulls[i])
				values[i] = field_datum(&fields[i]);
		}
		if (rsi)
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
		else
			*result = sift_result_row(fcinfo, values, nulls);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_srf(FunctionCallInfo fcinfo, int shape, ReturnSetInfo **result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		static const Oid breakdown[] = {TEXTOID, INT8OID, NUMERICOID, NUMERICOID};
		static const Oid sections[] = {TEXTOID, TEXTOID, INT8OID};
		static const Oid granules[] = {INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID,
									   BOOLOID, BOOLOID, BOOLOID, XIDOID,  XIDOID};
		InitMaterializedSRF(fcinfo, 0);
		*result = (ReturnSetInfo *) fcinfo->resultinfo;
		if (shape == 1)
			sift_api_check_desc((*result)->setDesc, breakdown, 4, 4);
		else if (shape == 2)
			sift_api_check_desc((*result)->setDesc, sections, 3, 3);
		else if (shape == 3)
			sift_api_check_desc((*result)->setDesc, granules, 11, 11);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_schema(Relation rel, int *ncols, const char **simd, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*ncols = sift_col_rel(rel)->schema->ncols;
		*simd = sift_simd_level_name(sift_cpu.active);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_shrink_name(int reason, const char **name)
{
	*name = sift_shrink_block_name(reason);
}

void
f2e_job_name(int job, const char **name)
{
	*name = sift_job_name(job);
	if (!*name)
		*name = "";
}

void
f2e_set_null(FunctionCallInfo fcinfo)
{
	fcinfo->isnull = true;
}

SiftStatus
f2e_text(const char *name, Datum *result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*result = PointerGetDatum(cstring_to_text(name));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_check_maintain(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_check_maintain(RelationGetRelid(rel));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_clustering(FunctionCallInfo fcinfo, Datum *result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*result = sift_f2_col_clustering(fcinfo);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_maintain(FunctionCallInfo fcinfo, Datum *result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		IndexVacuumInfo info = {0};
		SiftF2Trace trace;
		PreventCommandIfReadOnly("sift.col_maintain()");
		PreventCommandDuringRecovery("sift.col_maintain()");
		info.index = mt_open_f2(PG_GETARG_OID(0), ShareUpdateExclusiveLock, false);
		sift_check_maintain(RelationGetRelid(info.index));
		sift_f2_trace_begin(&trace, info.index, SIFT_JOB_NONE, true);
		sift_f2_vacuum_run(&info, NULL, SIFT_F2_VACUUM_FULL);
		sift_f2_say_maintain(&trace);
		index_close(info.index, AccessShareLock);
		*result = BoolGetDatum(true);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_result_info(FunctionCallInfo fcinfo, ReturnSetInfo **result)
{
	*result = (ReturnSetInfo *) fcinfo->resultinfo;
}

SiftStatus
f2e_leaf(Relation rel, int col, bool *scalar, const char **path, const char **type_name,
		 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		*scalar = d->kind == SIFT_COLK_SCALAR;
		*path = sift_col_leaf_path(rel->rd_att, d);
		*type_name = sift_col_leaf_type(rel->rd_att, d);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_column_name(Relation rel, int col, const char **name, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		*name = sift_col_def_has_path(d)
					? d->path
					: NameStr(TupleDescAttr(rel->rd_att, d->attno - 1)->attname);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_tracking(Relation rel, bool *enabled, bool *active, bool *sealed, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SIFT_COL_OPEN_GATE();
		sift_f2_track_state(rel, active, sealed);
		*enabled = sift_col_track_on(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_plan_cut(Relation rel, const SiftPartDesc *parts, int n, uint64 part_id, bool crowded,
			 int *groups, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftCompactChain chain = {.policy = sift_f2_compact_policy(rel),
								  .l0_crowded = crowded,
								  .rel = rel,
								  .part_id = part_id};
		SiftCompactCut cut = sift_f2_rel_cut(sift_f2_rel(rel));
		sift_compact_plan_chained_cut(parts, n, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1),
									  &cut, &chain, groups);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_maint_status(Relation rel, Oid *heap, uint64 *blockers, bool *has_stats, bool *vacuumed,
				 int64 *last_vacuum, int64 *changes, int64 *threshold, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Oid oid = rel->rd_index->indrelid;
		const PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry(oid);
		Datum blk[6];
		*heap = oid;
		*blockers = PointerGetDatum(construct_array(blk, sift_maint_collect_blockers(rel, blk),
													TEXTOID, -1, false, TYPALIGN_INT));
		*has_stats = tab != NULL;
		if (tab)
		{
			double scaled = (double) autovacuum_vac_scale * Max(tab->live_tuples, 0);
			*vacuumed = tab->last_vacuum_time || tab->last_autovacuum_time;
			*last_vacuum = Max(tab->last_vacuum_time, tab->last_autovacuum_time);
			*changes = Max(tab->dead_tuples, 0) + Max(tab->ins_since_vacuum, 0);
			*threshold = autovacuum_vac_thresh + (int64) scaled;
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_worker_state(Relation rel, bool derived, uint32 failures, uint32 last_error,
				 const char *message, int64 *parts, int64 *slabs, int64 *retry, uint32 *code,
				 bool *running, bool *skipped, const char **detail, const char **sqlstate,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftMaintShmem *ms = sift_maint_table();
		SiftMaintRelState q = {0};
		uint32 caught = 0;
		const char *reason = "";
		if (ms)
			q = sift_maint_rel_state(ms, MyDatabaseId, RelationGetRelid(rel));
		if (derived)
		{
			MtDerivedParts dctx = {.index = rel};
			ErrorData *e = sift_run_in_subxact(mt_derived_parts_cb, &dctx, NULL, NULL, 0);
			if (e)
			{
				char *buf = palloc(SIFT_COL_MAINT_ERR_LEN);
				sift_damage_caught(e);
				caught = e->sqlerrcode;
				snprintf(buf, SIFT_COL_MAINT_ERR_LEN, (e->detail && e->detail[0]) ? "%s: %s" : "%s",
						 e->message ? e->message : "", e->detail ? e->detail : "");
				reason = buf;
				FreeErrorData(e);
			}
			else
			{
				*parts = dctx.count.parts;
				*slabs = dctx.count.slabs;
			}
		}
		*code = q.last_sqlstate ? q.last_sqlstate : caught;
		if (failures)
			*code = last_error;
		*retry = q.next_retry;
		*running = q.running || sift_f2_maintenance_busy(rel);
		*skipped = q.next_retry && q.last_skip != SIFT_SKIP_NONE;
		if (failures && message[0])
			*detail = message;
		else if (q.err_detail[0])
			*detail = pstrdup(q.err_detail);
		else
			*detail = reason;
		*sqlstate = unpack_sql_state(*code);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_shrink(FunctionCallInfo fcinfo, Relation rel, bool empty, uint64 *blocks, uint64 *min_safe,
		   uint64 *horizon, uint64 *standby_hz, bool *vac_reading, bool *standby_blocks,
		   const char **blocker, const char **tail, const char **policy, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		static const Oid types[] = {INT8OID, XID8OID, XID8OID, XID8OID,
									BOOLOID, TEXTOID, TEXTOID, TEXTOID};
		TupleDesc desc;
		SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE,
					   "sift_internal.shrink_detail must return a row");
		sift_api_check_desc(desc, types, 6, 8);
		if (!empty)
		{
			SiftFsmQuarantinePeek p = sift_fsm_quarantine_peek(rel);
			*blocks = p.blocks;
			*min_safe = U64FromFullTransactionId(p.min_safexid);
			*horizon = U64FromFullTransactionId(p.horizon);
			*standby_hz = U64FromFullTransactionId(p.standby_horizon);
			*vac_reading = p.vacuum_reading;
			*standby_blocks = sift_maint_standby_blocks_tail();
			*blocker = sift_fsm_reclaim_blocker(rel, &p);
			*tail = sift_shrink_block_name(sift_fsm_tail_blocker(rel));
			*policy = sift_fsm_tail_policy();
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_inspect_open(SiftApiRel *handle, CInspRelInfo *info, Oid relid, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*handle = sift_api_open(relid, AccessShareLock);
		info->rel = handle->rel;
		info->am = handle->am;
		info->is_derived = sift_api_am_is_derived(handle->am);
		info->is_empty = handle->peek.status == SIFT_FMT_EMPTY;
		info->is_col = handle->am == SIFT_API_COL;
		info->ncols = info->is_col ? sift_col_rel(handle->rel)->schema->ncols : 0;
		info->major = handle->peek.major;
		info->is_bm25 = handle->am == SIFT_API_BM25;
		info->is_proj = handle->am == SIFT_API_PROJ;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_insp_close(SiftApiRel *handle_buf)
{
	sift_api_close(handle_buf, AccessShareLock);
}

SiftStatus
f2e_guard(Relation rel, bool derived, bool *guarded, BlockNumber *blocks, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*guarded = derived && sift_horizon_read_guard(rel);
		*blocks = RelationGetNumberOfBlocks(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_unguard(Relation rel, bool guarded)
{
	sift_horizon_read_unguard(rel, guarded);
}

SiftStatus
f2e_scope_lens(Relation rel, const SiftPart *part, CInspScopeLens *lens, bool *opened,
			   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftScopeMeta m;
		*opened = sift_f2_scope_open_part(rel, part, &m, SIFT_SMETA_OPEN_LAZY_TOPK);
		if (*opened)
		{
			ScopeChunkReader *cr = m.chunk_reader;
			lens->cow = cr->cow != NULL;
			lens->em = cr->em_len;
			lens->total = m.len;
			lens->l0 = m.l0.len;
			lens->l1 = m.l1.len;
			lens->l2 = m.l2.len + m.l2_year.len;
			lens->dayblocks = m.dayblocks.len;
			lens->topk = m.topk_packed ? m.topk_stored : m.topk.len;
			lens->monthmap = m.monthmap.len;
			sift_scope_meta_close(&m);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_derived_parts(Relation rel, SiftDerivedPartFn visit, void *arg, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		sift_derived_inspect_parts(rel, &meta, visit, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}
