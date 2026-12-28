/* host_pg/f2_test_pg.c - PG SQL trampolines + SIFT_HOST_TRY leaf adapters for test_sql. */
#include "postgres.h"
#include "storage/lock.h"
#ifdef SIFT_TESTING
#include "access/table.h"
#include "catalog/index.h"
#include "executor/instrument.h"
#include "storage/lmgr.h"
#include "utils/fmgrprotos.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/f2/part/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/journal.h"
#include "col/granule/filter.h"
#include "core/f2/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/ffi.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/cachebudget.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
extern const struct {
	Buffer (*sift_fsm_share_root)(Relation rel);
	FsmCtx (*sift_fsm_ctx_open)(Relation rel);
	void (*sift_fsm_ctx_close)(FsmCtx *c);
	int (*sift_fsm_alloc_below)(Relation rel, uint64 npages, BlockNumber max_blk, bool one_run, SiftExtent *out, int max);
	int (*sift_fsm_alloc_stream)(Relation rel, uint64 nblocks, SiftExtent *out, int max);
} sift_fn_tbl_20_fsm_rt_core;
#define sift_fsm_share_root (sift_fn_tbl_20_fsm_rt_core.sift_fsm_share_root)
#define sift_fsm_ctx_open (sift_fn_tbl_20_fsm_rt_core.sift_fsm_ctx_open)
#define sift_fsm_ctx_close (sift_fn_tbl_20_fsm_rt_core.sift_fsm_ctx_close)
#define sift_fsm_alloc_below (sift_fn_tbl_20_fsm_rt_core.sift_fsm_alloc_below)
#define sift_fsm_alloc_stream (sift_fn_tbl_20_fsm_rt_core.sift_fsm_alloc_stream)

extern const struct {
	SiftPinWin * (*sift_pin_win_new)(Relation rel, Snapshot snap, const int *leaves, int nleaves, uint32 nslots, SiftPinPartOk part_ok, void *part_arg);
	uint32 (*sift_pin_win_items)(const SiftPinWin *w);
	uint32 (*sift_pin_win_refused)(const SiftPinWin *w);
	const SiftPinSlot * (*sift_pin_win_slot)(const SiftPinWin *w, uint32 item);
	struct SiftStrMemo * (*sift_pin_memo_new)(SiftArena *a);
	void (*sift_pin_win_table_preds)(SiftPinWin *w, const SiftColSchema *schema, const SiftColPred *preds, int npreds);
	bool (*sift_pin_win_take_table)(SiftPinWin *w, Relation rel, const SiftColSchema *schema, const void *host, SiftF2PartPin *pin, uint32 g, bool eligible, SiftPinReplay replay, void *replay_arg);
} sift_fn_tbl_7_pin_win;
#define sift_pin_win_new (sift_fn_tbl_7_pin_win.sift_pin_win_new)
#define sift_pin_win_items (sift_fn_tbl_7_pin_win.sift_pin_win_items)
#define sift_pin_win_refused (sift_fn_tbl_7_pin_win.sift_pin_win_refused)
#define sift_pin_win_slot (sift_fn_tbl_7_pin_win.sift_pin_win_slot)
#define sift_pin_memo_new (sift_fn_tbl_7_pin_win.sift_pin_memo_new)
#define sift_pin_win_table_preds (sift_fn_tbl_7_pin_win.sift_pin_win_table_preds)
#define sift_pin_win_take_table (sift_fn_tbl_7_pin_win.sift_pin_win_take_table)
int64		sift_l0_events[SIFT_L0_NEVENTS];
int64		sift_l0_events[SIFT_L0_NEVENTS];
bool		sift_f2_stage_in_validation;
SiftF2StageStats *sift_f2_stage_stats_cur = NULL;
int			sift_test_derived_entity_batches = 0;
#include "postgres/requests.h"
#include "postgres/callbacks/test.h"
extern SiftStatus sift_rs_f2_test_sql(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_f2_test_subxact(int32 kind, Relation rel, int32 mode, bool check, SiftErrBuf *err);
static Datum
f2t_sql(int32 id, FunctionCallInfo fcinfo)
{
	Datum		out = 0;
	bool		isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_f2_test_sql(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
static void
f2t_subxact_cb(void *arg)
{
	F2tSubtransaction *c = arg;
	SIFT_RS_CALL(NULL, sift_rs_f2_test_subxact((int32) c->kind, (Relation) c->relation, (int32) c->mode, c->check, &_sift_eb));
}
static void
f2t_reclaim_batch_cb(FsmCtx *c, void *arg pg_attribute_unused())
{
	sift_fsm_reclaim_batch(c);
}
#define F2T_D(fn, id) \
PG_FUNCTION_INFO_V1(fn); \
Datum \
fn(PG_FUNCTION_ARGS) \
{ \
	return f2t_sql((id), fcinfo); \
}
Datum
f2t_record_result(FunctionCallInfo fcinfo, Datum *values, bool *nulls)
{
	TupleDesc	td;
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), values, nulls)));
}
ReturnSetInfo *
f2t_srf_begin(FunctionCallInfo fcinfo)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	if (rsi == NULL || !IsA(rsi, ReturnSetInfo))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
	InitMaterializedSRF(fcinfo, 0);
	return rsi;
}
void
f2t_srf_put(ReturnSetInfo *rsi, Datum *values, bool *nulls)
{
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
}
SiftStatus sift_f2t_argument(F2tArgument *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = c->fcinfo;
		c->nargs = PG_NARGS();
		c->is_null = (int) c->index >= PG_NARGS() || PG_ARGISNULL((int) c->index);
		c->datum = c->is_null ? 0 : (uint64) PG_GETARG_DATUM((int) c->index);
	);
}
SiftStatus sift_f2t_text_argument(F2tTextArgument *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = c->fcinfo;
		struct varlena *t = PG_GETARG_TEXT_PP((int) c->index);
		c->data = VARDATA_ANY(t);
		c->length = (uint64) VARSIZE_ANY_EXHDR(t);
	);
}
SiftStatus sift_f2t_array_argument(F2tArrayArgument *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = c->fcinfo;
		ArrayType  *a = PG_GETARG_ARRAYTYPE_P((int) c->index);
		if (c->text_array == 1)
			deconstruct_array_builtin(a, TEXTOID, (Datum **) &c->elements, NULL, (int *) &c->count);
		else
		{
			c->elements = ARR_DATA_PTR(a);
			c->count = (uint64) ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
			c->has_nulls = array_contains_nulls(a);
		}
	);
}
SiftStatus sift_f2t_text_datum(F2tTextDatum *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->length_or_datum = (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) c->bytes, (int) c->length_or_datum)));
}
SiftStatus sift_f2t_bytea_datum(F2tByteaDatum *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bytea	   *raw = palloc(VARHDRSZ + (Size) c->length_or_datum);
		SET_VARSIZE(raw, VARHDRSZ + (Size) c->length_or_datum);
		if (c->length_or_datum > 0)
			memcpy(VARDATA(raw), c->bytes, (Size) c->length_or_datum);
		c->length_or_datum = (uint64) PointerGetDatum(raw);
	);
}
SiftStatus sift_f2t_integer_array(F2tIntegerArray *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->datum = (uint64) PointerGetDatum(construct_array_builtin((Datum *) c->values, (int) c->count, INT8OID)));
}
SiftStatus sift_f2t_record_datum(F2tRecordDatum *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = c->fcinfo;
		c->datum = (uint64) f2t_record_result(fcinfo, (Datum *) c->values, (bool *) c->nulls);
	);
}
SiftStatus sift_f2t_begin_set(F2tBeginSet *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		FunctionCallInfo fcinfo = c->fcinfo;
		c->result = f2t_srf_begin(fcinfo);
	);
}
SiftStatus sift_f2t_append_row(F2tAppendRow *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(f2t_srf_put((ReturnSetInfo *) c->result, (Datum *) c->values, (bool *) c->nulls));
}
SiftStatus sift_f2t_item_pointer(F2tItemPointer *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ItemPointerData *tid = palloc(sizeof(*tid));
		sift_f2_tid_set(tid, c->tid);
		c->tid = (uint64) ItemPointerGetDatum(tid);
	);
}
SiftStatus sift_f2t_payload_text(F2tPayloadText *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		char	   *copy = memcpy(palloc((Size) c->length_or_datum), c->bytes, (Size) c->length_or_datum);
		char	   *txt = c->path ? JsonbToCString(NULL, &((Jsonb *) copy)->root, (int) c->length_or_datum) :
			(c->numeric ? DatumGetCString(DirectFunctionCall1(numeric_out, PointerGetDatum(copy))) : psprintf("bytes:%u", (unsigned) c->length_or_datum));
		c->length_or_datum = (uint64) PointerGetDatum(cstring_to_text(txt));
	);
}
SiftStatus sift_f2t_subtransaction(F2tSubtransaction *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ErrorData  *e = sift_run_in_subxact(f2t_subxact_cb, c, NULL, NULL, SIFT_SUBXACT_ROLLBACK);
		char	   *res = e ? psprintf("%s %s", unpack_sql_state(e->sqlerrcode), e->message) : "ok";
		if (e)
			FreeErrorData(e);
		c->result = (uint64) PointerGetDatum(cstring_to_text(res));
	);
}
SiftStatus sift_f2t_usage(F2tUsage *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		c->wal_bytes = (uint64) pgWalUsage.wal_bytes;
		c->hits = pgBufferUsage.shared_blks_hit;
		c->reads = pgBufferUsage.shared_blks_read;
		c->dirtied = pgBufferUsage.shared_blks_dirtied;
		c->written = pgBufferUsage.shared_blks_written;
		c->temp_reads = pgBufferUsage.temp_blks_read;
		c->temp_writes = pgBufferUsage.temp_blks_written;
	);
}
SiftStatus sift_f2t_transaction(F2tTransaction *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		c->xid = (c->flags & 1) ? (uint64) GetCurrentTransactionId() : 0;
		c->top_xid = (c->flags & 2) ? U64FromFullTransactionId(GetTopFullTransactionId()) : 0;
		c->next_xid = (c->flags & 4) ? U64FromFullTransactionId(ReadNextFullTransactionId()) : 0;
		c->snapshot = (c->flags & 8) ? GetActiveSnapshot() : NULL;
		c->context = CurrentMemoryContext;
		c->database = (uint64) MyDatabaseId;
		c->sub_xid = (uint64) GetCurrentSubTransactionId();
	);
}
SiftStatus sift_f2t_memory_context(F2tMemoryContext *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		c->context = c->action == 0 ? GetMemoryChunkContext(c->context) :
			(c->action == 1 ? sift_mem_allocset_create((MemoryContext) c->context, (const char *) c->name) :
			 MemoryContextSwitchTo((MemoryContext) c->context));
	);
}
SiftStatus sift_f2t_c_string(F2tCString *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->text = TextDatumGetCString((Datum) c->datum));
}
SiftStatus sift_f2t_open_relation(F2tOpenRelation *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Oid			relid = sift_rel_must_exist((Oid) c->oid);
		if (c->kind == 1 || c->kind == 2 || c->kind == 5)
			sift_inspect_expect(relid, c->kind == 2 ? "sift_col" : (c->kind == 5 ? "sift_store_test" : NULL), NULL);
		c->relation = (c->kind == 3 ? index_open : (c->kind == 4 ? table_open : relation_open))(relid, (int) c->lock);
	);
}
SiftStatus sift_f2t_close_relation(F2tCloseRelation *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((c->kind == 1 ? index_close : (c->kind == 2 ? table_close : relation_close))((Relation) c->relation, (int) c->lock));
}
SiftStatus sift_f2t_relation_info(F2tRelationInfo *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		c->oid = RelationGetRelid(rel);
		c->heap = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
		c->kind = rel->rd_rel->relkind;
		c->blocks = RelationGetNumberOfBlocks(rel);
		c->local = RelationUsesLocalBuffers(rel);
		c->database = rel->rd_lockInfo.lockRelId.dbId;
		c->lock_id = rel->rd_lockInfo.lockRelId.relId;
		c->locator = &rel->rd_locator;
		c->name = (void *) RelationGetRelationName(rel);
		c->column_index = sift_col_is_index(rel);
		c->major = c->resolve_major ? sift_meta_resolve_major(rel) : 0;
	);
}
SiftStatus sift_f2t_buffer(F2tBuffer *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->mode <= 2)
	{
		Buffer		buf = c->mode == 0 ? sift_blk_read(rel, (BlockNumber) c->block, (int) c->lock) :
			(c->mode == 2 ? sift_col_meta_lock(rel, (int) c->lock) : ReadBuffer(rel, (BlockNumber) c->block));
		if (c->mode == 1)
			sift_pg_lock_buffer(buf, (int) c->lock);
		c->buffer = buf;
		c->page = BufferGetPage(buf);
		c->data = SiftPageGetData((Page) c->page);
		c->used = SiftPageGetUsed((Page) c->page);
	}
	else if (c->mode == 3)
	{
		Buffer		buf = (Buffer) c->buffer;
		if (c->seal)
			sift_page_seal(BufferGetPage(buf));
		if (c->meta)
			sift_meta_seal(BufferGetPage(buf), (Size) c->used);
		if (c->dirty)
			MarkBufferDirty(buf);
		if (c->wal)
			START_CRIT_SECTION();
		if (c->wal)
			log_newpage_buffer(buf, false);
		if (c->wal)
			END_CRIT_SECTION();
		UnlockReleaseBuffer(buf);
	}
	else
		UnlockReleaseBuffer(sift_extend_zeroed_to(rel, (BlockNumber) c->block));
	);
}
SiftStatus sift_f2t_page_update(F2tPageUpdate *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->mode == 0)
	{
		SiftXlog   *x = palloc(sizeof(*x));
		*x = sift_xlog_start(rel);
		c->log = x;
		c->page = sift_xlog_register(x, (Buffer) c->buffer, 0);
		c->data = SiftPageGetData((Page) c->page);
		c->size = sift_col_meta_base_size(SIFT_COL_META((Page) c->page));
	}
	else
	{
		if (c->seal)
			sift_page_seal((Page) c->page);
		if (c->meta)
			sift_meta_seal((Page) c->page, (Size) c->size);
		sift_xlog_done((SiftXlog *) c->log);
	}
	);
}
SiftStatus sift_f2t_bulk_write(F2tBulkWrite *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		SiftPartBulkWriter w;
		sift_bulk_extend(rel, (const SiftExtent *) c->extents, (int) c->count);
		sift_bulk_begin(&w, rel);
		Page		pg = sift_bulk_page(&w, ((const SiftExtent *) c->extents)[0].start);
		sift_page_init_part(pg, SIFT_PT_DATA, c->generation, 0);
		memcpy(SiftPageGetData(pg), c->data, (Size) c->length);
		SiftPageSetUsed(pg, (uint16) c->length);
		sift_bulk_end(&w);
	);
}
SiftStatus sift_f2t_abort_stream(F2tAbortStream *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		SiftPartStreamWriter *w = palloc0(sizeof(*w));
		uint32		session = InterruptHoldoffCount;
		w->rel = rel;
		w->extlist_blk = w->hdr_blk = InvalidBlockNumber;
		sift_bulk_begin(&w->fallback_w, rel);
		w->fallback_open = true;
		(void) sift_bulk_page(&w->fallback_w, (BlockNumber) c->block);
		(void) sift_bulk_page(&w->fallback_w, (BlockNumber) c->block + 1);
		InterruptHoldoffCount = (uint32) c->holdoff;
		sift_part_stream_abort(w);
		c->block = InterruptHoldoffCount;
		InterruptHoldoffCount = session;
		pfree(w);
	);
}
SiftStatus sift_f2t_lock(F2tLock *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->action == 0)
		DirectFunctionCall1(pg_advisory_xact_lock_int8, Int64GetDatum(c->key));
	else if (c->action == 1)
		sift_test_hold(c->key);
	else if (c->action == 2)
	{
		LOCKTAG		tag;
		SET_LOCKTAG_PAGE(tag, (Oid) c->database, (Oid) c->oid, (BlockNumber) c->block);
		c->held = LockHeldByMe(&tag, ExclusiveLock, false);
	}
	else if (c->action == 4)
		sift_manifest_lock_pair(rel, c->database, c->oid, c->held);
	else
	{
		LOCKTAG		tag = sift_part_lock_tag((LockRelId) {.dbId = (Oid) c->database, .relId = (Oid) c->oid}, c->block, (int) c->key);
		LockAcquire(&tag, ExclusiveLock, false, false);
	}
	);
}
SiftStatus sift_f2t_insert(F2tInsert *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->index;
		Datum		vals[1] = {Int32GetDatum((int32) c->value)};
		bool		isnull[1] = {false};
		ItemPointerData tid;
		ItemPointerSet(&tid, 1000, 1);
		c->unique = index_insert(rel, vals, isnull, &tid, (Relation) c->heap, UNIQUE_CHECK_PARTIAL, false, BuildIndexInfo(rel));
	);
}
SiftStatus sift_f2t_read_meta(F2tReadMeta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*(SiftColMetaPageData *) c->meta = c->inline_entries ? sift_col_meta_read_inline((Relation) c->relation, (SiftPartitionEntry **) &c->entries, (int *) &c->count) : sift_col_meta_read((Relation) c->relation));
}
SiftStatus sift_f2t_init_meta(F2tInitMeta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_col_meta_init((Relation) c->relation, (SiftAmKind) c->kind, (uint32) c->major, (uint32) c->minor, (uint32) c->flags));
}
SiftStatus sift_f2t_upgrade_meta(F2tUpgradeMeta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_col_meta_upgrade_minor((Relation) c->relation, (uint16) c->minor, c->flags));
}
SiftStatus sift_f2t_next_generation(F2tNextGeneration *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->generation = sift_manifest_new_gen((Relation) c->relation, (uint32) c->generation));
}
SiftStatus sift_f2t_set_probed(F2tSetProbed *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_col_meta_set_probed((Relation) c->relation, c->generation, (TransactionId) c->xid));
}
SiftStatus sift_f2t_commit_manifest(F2tCommitManifest *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		SiftManifestEdit ed = {.part_id = c->part_id,
							   .key_lo = (const uint8 *) c->key,
							   .drop_gens = (const uint64 *) c->drop_gens,
							   .ndrop = (int) c->drop_count,
							   .add_parts = (const SiftPartDesc *) c->parts,
							   .nadd = (int) c->add_count,
							   .key_sig = (uint32) c->signature,
							   .release = (const SiftExtent *) c->release,
							   .nrelease = (int) c->release_count,
							   .update_scopes = (const SiftManifestScopeRef *) c->scopes,
							   .nupdate_scopes = (int) c->update_count};
		c->part_id = sift_manifest_commit(rel, &ed);
	);
}
SiftStatus sift_f2t_check_manifest(F2tCheckManifest *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_manifest_check((Relation) c->relation));
}
SiftStatus sift_f2t_split_manifest(F2tSplitManifest *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->part_id = sift_manifest_split((Relation) c->relation, c->part_id, (const uint8 *) c->low, (const uint8 *) c->high));
}
SiftStatus sift_f2t_merge_manifest(F2tMergeManifest *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_merge((Relation) c->relation, c->left_id, (const uint8 *) c->left_key, c->right_id, (const uint8 *) c->right_key));
}
SiftStatus sift_f2t_read_scopes(F2tReadScopes *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->scopes = sift_manifest_read_scopes((Relation) c->relation, (const SiftColMetaPageData *) c->meta, (int *) &c->count));
}
SiftStatus sift_f2t_find_key(F2tFindKey *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_find_key((Relation) c->relation, (const uint8 *) c->key, (SiftPartitionEntry *) c->entry));
}
SiftStatus sift_f2t_find_version(F2tFindVersion *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->found = sift_manifest_find_entry_ver((Relation) c->relation, c->part_id, c->key ? (const uint8 *) c->key : sift_mf_zero_bound, (SiftPartitionEntry *) c->entry, &c->version));
}
SiftStatus sift_f2t_rehome_owners(F2tRehomeOwners *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->changed = sift_manifest_rehome_owners((Relation) c->relation, (BlockNumber) c->block, &c->version, (int *) &c->count));
}
SiftStatus sift_f2t_require_owners(F2tRequireOwners *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_require_owners((Relation) c->relation));
}
SiftStatus sift_f2t_read_delta(F2tReadDelta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*(SiftColDeltaAnchor *) c->anchor = sift_manifest_read_col_delta((Relation) c->relation, (const SiftPartitionEntry *) c->entry));
}
SiftStatus sift_f2t_begin_batch(F2tBeginBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->batch = sift_manifest_batch_begin((Relation) c->relation, (const SiftPartitionEntry *) c->entry, c->version, (uint32) c->flags));
}
SiftStatus sift_f2t_expect_batch(F2tExpectBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_batch_expect((SiftManifestBatch *) c->batch, (const SiftPartDesc *) c->part, (uint32) c->flags));
}
SiftStatus sift_f2t_retire_batch(F2tRetireBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_batch_retire((SiftManifestBatch *) c->batch, (const SiftExtent *) c->extents, (int) c->count));
}
SiftStatus sift_f2t_put_batch(F2tPutBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_batch_put((SiftManifestBatch *) c->batch, (const SiftPartDesc *) c->part));
}
SiftStatus sift_f2t_publish_batch(F2tPublishBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_batch_publish((SiftManifestBatch *) c->batch, &c->changed));
}
SiftStatus sift_f2t_end_batch(F2tEndBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_manifest_batch_end((SiftManifestBatch *) c->batch));
}
SiftStatus sift_f2t_begin_read(F2tBeginRead *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((c->lock ? sift_struct_read_lock : sift_struct_read_begin)((Relation) c->relation, (SiftStructRead *) (c->reader = palloc0(sizeof(SiftStructRead)))));
}
SiftStatus sift_f2t_end_read(F2tEndRead *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_struct_read_end((SiftStructRead *) c->reader));
}
SiftStatus sift_f2t_recheck_version(F2tRecheckVersion *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->version = sift_mf_recheck_version((const SiftStructRead *) c->reader));
}
SiftStatus sift_f2t_open_source(F2tOpenSource *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_source_begin((SiftSourceCursor *) (c->cursor = palloc0(sizeof(SiftSourceCursor))), (const SiftPartitionEntry *) c->entry));
}
SiftStatus sift_f2t_next_source(F2tNextSource *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		c->found = sift_source_next(rel, (const SiftPartitionEntry *) c->entry, (SiftSourceCursor *) c->cursor, (SiftSourcePage *) c->page);
		c->depth = ((SiftSourceCursor *) c->cursor)->depth;
	);
}
SiftStatus sift_f2t_close_source(F2tCloseSource *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_source_close((SiftSourceCursor *) c->cursor));
}
SiftStatus sift_f2t_allocate(F2tAllocate *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*(SiftExtent *) c->extent = sift_fsm_alloc((Relation) c->relation, (uint32) c->blocks));
}
SiftStatus sift_f2t_allocate_below(F2tAllocateBelow *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_fsm_alloc_below((Relation) c->relation, c->blocks, (BlockNumber) c->limit, c->exact, (SiftExtent *) c->extents, (int) c->capacity));
}
SiftStatus sift_f2t_allocate_stream(F2tAllocateStream *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_fsm_alloc_stream((Relation) c->relation, c->blocks, (SiftExtent *) c->extents, (int) c->capacity));
}
SiftStatus sift_f2t_allocate_meta(F2tAllocateMeta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->block = sift_fsm_alloc_meta_page((Relation) c->relation));
}
SiftStatus sift_f2t_release(F2tRelease *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_fsm_release((Relation) c->relation, (const SiftExtent *) c->extents, (int) c->count, FullTransactionIdFromU64(c->xid)));
}
SiftStatus sift_f2t_reclaim(F2tReclaim *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_fsm_reclaim((Relation) c->relation));
}
SiftStatus sift_f2t_sweep(F2tSweep *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_fsm_sweep_orphans((Relation) c->relation));
}
SiftStatus sift_f2t_bulk_extent(F2tBulkExtent *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_fsm_alloc_bulk_extent((Relation) c->relation, (uint32) c->blocks, (SiftExtent *) c->extent, NULL));
}
SiftStatus sift_f2t_drain_meta(F2tDrainMeta *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_fsm_meta_pool_drain((Relation) c->relation));
}
SiftStatus sift_f2t_release_unpublished(F2tReleaseUnpublished *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->mode == 2)
		sift_fsm_release_unpublished(rel, ((SiftUncommittedGuard *) c->guard)->ext, &((SiftUncommittedGuard *) c->guard)->next);
	else
		SIFT_POINT("sift-test-fsm-release-retry");
	);
}
SiftStatus sift_f2t_reclaim_batch(F2tReclaimBatch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		uint32		holdoff = InterruptHoldoffCount;
		FsmCtx		fc = {.rel = rel};
		sift_fsm_ctx_horizon(&fc);
		fc.buf0 = sift_fsm_ctx_open(rel).buf0;
		sift_fsm_ctx_try(&fc, f2t_reclaim_batch_cb, NULL, holdoff);
		sift_fsm_ctx_close(&fc);
	);
}
SiftStatus sift_f2t_share_root(F2tShareRoot *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		Buffer		root = sift_fsm_share_root(rel);
		c->buffer = root;
		c->holdoff = InterruptHoldoffCount;
		c->head = FSMM(BufferGetPage(root))->quarantine_head;
	);
}
SiftStatus sift_f2t_read_tail(F2tReadTail *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->versioned)
		sift_part_tail_read_ver(rel, (const SiftPartitionEntry *) c->entry, c->version, (SiftPartTailView *) c->view);
	else
		sift_part_tail_read(rel, (const SiftPartitionEntry *) c->entry, (SiftPartTailView *) c->view);
	);
}
SiftStatus sift_f2t_attach_standby(SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_standby_recycled_attach());
}
SiftStatus sift_f2t_epoch(F2tEpoch *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->epoch = c->enter ? (uint64) sift_struct_epoch_enter((Relation) c->relation) : sift_struct_epoch_floor((Relation) c->relation));
}
SiftStatus sift_f2t_catch_release(F2tCatchRelease *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_xlog_catch_release(&(SiftXlog) {0}, (uint32) c->holdoff, (Buffer) c->buffer));
}
SiftStatus sift_f2t_maintenance(F2tMaintenance *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->phase == 0)
	{
		c->progress = sift_test_phase_gate > 0 && sift_progress_begin(rel, SIFT_JOB_VACUUM);
		if (c->progress)
			sift_progress_phase(rel, "rehome");
		if (c->step)
			(void) sift_maint_step_begin();
	}
	else if (c->phase == 1)
		sift_f2_tail_relocate(rel, sift_f2_store_open(rel), sift_horizon(rel), sift_f2_hot_cut(sift_f2_rel(rel)));
	else
	{
		if (c->step)
			sift_maint_step_end();
		sift_progress_end(c->progress);
	}
	);
}
SiftStatus sift_f2t_flush_slab(F2tFlushSlab *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->flushed = sift_l0_slab_flush((Relation) c->relation, c->generation, (const uint8 *) c->key, (const SiftPartSpec *) c->spec));
}
SiftStatus sift_f2t_cache_stats(F2tCacheStats *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		for (int i = 0; i < 10; i++)
			c->count += sift_cf_cc_stats.node[i];
		if (c->reset)
			memset(&sift_cf_cc_stats, 0, sizeof(sift_cf_cc_stats));
	);
}
SiftStatus sift_f2t_read_deletes(F2tReadDeletes *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->data = sift_pend_del_read((Relation) c->relation, c->generation, (BlockNumber) c->block, (int *) &c->count, NULL, (int *) &c->pages));
}
SiftStatus sift_f2t_try_seal(F2tTrySeal *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		SiftXidHorizonCache hc;
		sift_xid_horizon_init(&hc, ReadNextFullTransactionId());
		c->sealed = sift_part_try_seal(rel, (uint32) c->flags, (SiftPartDesc *) c->part, &hc);
	);
}
SiftStatus sift_f2t_open_preagg(F2tOpenPreagg *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) sift_preagg_part_open((Relation) c->relation, (const SiftPart *) c->part));
}
SiftStatus sift_f2t_visibility(F2tVisibility *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		sift_vis_f2_begin((SiftVisF2Guard *) (c->guard = palloc0(sizeof(SiftVisF2Guard))), rel, c->generation);
		c->visibility = palloc0(sizeof(SiftVis));
		c->heap_pages_offset = offsetof(SiftVis, heap_pages);
	);
}
SiftStatus sift_f2t_storage(F2tStorage *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		if (c->kind == 0)
	{
		/* check-memory: allow no lock or catalog read before field reads */
		SiftColRel *r = sift_col_rel(rel);
		c->store = r;
		c->schema = r->schema;
		c->first = r->first;
		c->leaves = r->nleaves;
	}
	else
		c->store = c->kind == 1 ? (void *) sift_f2_rel(rel) : (void *) sift_f2_store_open(rel);
	);
}
SiftStatus sift_f2t_plan_cache(F2tPlanCache *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->plan = (void *) sift_plan_cache_get((Relation) c->relation, (MemoryContext) c->context));
}
SiftStatus sift_f2t_has_level_zero(F2tHasLevelZero *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->found = sift_plan_has_l0((Relation) c->relation, (const SiftPlanSnapshot **) &c->plan, (MemoryContext) c->context));
}
SiftStatus sift_f2t_evict_plans(SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_plan_cache_evict_all());
}
SiftStatus sift_f2t_scan_plan(F2tScanPlan *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->plan = (void *) sift_f2_scan_plan_get((Relation) c->relation, &(F2Scan) {.cx = CurrentMemoryContext}));
}
SiftStatus sift_f2t_check_keys(F2tCheckKeys *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->result = sift_f2_check_keys((Relation) c->relation));
}
SiftStatus sift_f2t_pack_tails(F2tPackTails *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->count = sift_compact_pack_tails((Relation) c->relation));
}
SiftStatus sift_f2t_begin_pull(F2tBeginPull *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->pull = sift_f2_pull_begin((Relation) c->relation, (Snapshot) c->snapshot, (const SiftF2PullSpec *) c->spec));
}
SiftStatus sift_f2t_next_pull(F2tNextPull *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->batch = (void *) sift_f2_pull_next((SiftF2Pull *) c->pull));
}
SiftStatus sift_f2t_end_pull(F2tEndPull *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_f2_pull_end((SiftF2Pull *) c->pull));
}
SiftStatus sift_f2t_card_view(F2tCardView *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->view = (void *) sift_f2_agg_card_view((Oid) c->oid, c->exact));
}
SiftStatus sift_f2t_pin_window(F2tPinWindow *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = c->relation;
		c->window = sift_pin_win_new(rel, (Snapshot) c->snapshot, NULL, 0, 1, NULL, NULL);
		sift_pin_win_table_preds((SiftPinWin *) c->window, (const SiftColSchema *) c->schema, (const SiftColPred *) c->predicates, (int) c->count);
	);
}
SiftStatus sift_f2t_take_table(F2tTakeTable *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) sift_pin_win_take_table((SiftPinWin *) c->window, (Relation) c->relation, (const SiftColSchema *) c->schema, NULL, (SiftF2PartPin *) c->pin, 0, true, NULL, NULL));
}
SiftStatus sift_f2t_window_stats(F2tWindowStats *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->stats = ((uint64) sift_pin_win_items((const SiftPinWin *) c->window)) | ((uint64) sift_pin_win_refused((const SiftPinWin *) c->window) << 32));
}
SiftStatus sift_f2t_feed_window(F2tFeedWindow *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftErr		se = {0};
		sift_arena_reset((SiftArena *) c->arena);
		c->found = sift_pin_win_feed((SiftPinWin *) c->window, 0, (uint32) c->rows) &&
			sift_pin_slot_filter_a(sift_pin_win_slot((SiftPinWin *) c->window, 0), (SiftArena *) c->arena, &se, sift_pin_memo_new((SiftArena *) c->arena), (uint64 *) c->selection, (uint32 *) &c->count);
	);
}
SiftStatus sift_f2t_end_window(F2tEndWindow *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_pin_win_end((SiftPinWin *) c->window));
}
SiftStatus sift_f2t_create_arena(F2tCreateArena *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->arena = sift_arena_create((MemoryContext) c->context, (Size) c->bytes));
}
SiftStatus sift_f2t_hold_pin(F2tHoldPin *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->pin = sift_f2_pin_hold(c->store ? sift_f2_pin_open((Relation) c->relation, (SiftF2Store *) c->store, (const SiftPartDesc *) c->part, (uint32) c->generation) : (SiftF2PartPin *) c->part));
}
SiftStatus sift_f2t_unhold(F2tUnhold *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((c->buffer ? (void (*)(void *)) sift_f2_gbuf_unhold : (void (*)(void *)) sift_f2_pin_unhold)(c->handle));
}
SiftStatus sift_f2t_hold_buffer(F2tHoldBuffer *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->buffer = sift_f2_gbuf_hold(sift_f2_gbuf_load((Relation) c->relation, (SiftF2Store *) c->store, (SiftF2PartPin *) c->pin, (uint32) c->index)));
}
SiftStatus sift_f2t_read_block(F2tReadBlock *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->data = sift_row_pack_read_block((Relation) c->relation, (const SiftPart *) c->part, (uint32) c->block));
}
SiftStatus sift_f2t_unpack_granule(F2tUnpackGranule *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->valid = sift_preagg_gran_unpack_into((const SiftPreaggCubeDesc *) c->cube, (const char *) c->data, (uint32) c->size, (SiftPartBuf *) c->buffer, (uint32 *) &c->count));
}
SiftStatus sift_f2t_read_ledger(F2tReadLedger *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_derived_ledger_read((Relation) c->relation, (const SiftColMetaPageData *) c->meta, (SiftDerivedLedger *) c->ledger, false));
}
SiftStatus sift_f2t_ledger_record(F2tLedgerRecord *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_derived_get((const SiftDerivedLedger *) c->ledger, (int) c->index, (SiftDerivedRecord *) c->record));
}
SiftStatus sift_f2t_derived_part(F2tDerivedPart *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(c->part_id = sift_derived_part_id((Relation) c->relation));
}
SiftStatus sift_f2t_write_ledger(F2tWriteLedger *c, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_derived_ledger_write((Relation) c->relation, (const SiftDerivedLedger *) c->before, (const SiftDerivedLedger *) c->after, (SiftUncommittedGuard *) c->guard));
}
F2T_D(sift_test_f2_alloc, 0)
F2T_D(sift_test_f2_pin_scale, 1)
F2T_D(sift_test_f2_pin_codec, 2)
F2T_D(sift_test_f2_pack_tails, 3)
F2T_D(sift_test_f2_state_flags, 4)
F2T_D(sift_test_f2_pack_info, 5)
F2T_D(sift_test_f2_alloc_stream, 6)
F2T_D(sift_test_f2_alloc_below, 7)
F2T_D(sift_test_f2_release, 8)
F2T_D(sift_test_f2_release_retry, 9)
F2T_D(sift_test_f2_epoch_unwind, 10)
F2T_D(sift_test_f2_reclaim, 11)
F2T_D(sift_test_f2_reclaim_batch, 12)
F2T_D(sift_test_f2_sweep, 13)
F2T_D(sift_test_f2_extend_file, 14)
F2T_D(sift_test_f2_bulk_extent, 15)
F2T_D(sift_test_f2_tail_shrink, 16)
F2T_D(sift_test_f2_tail_relocate, 17)
F2T_D(sift_test_f2_part_blocks, 18)
F2T_D(sift_test_f2_meta_inline, 19)
F2T_D(sift_test_f2_fsm, 20)
F2T_D(sift_test_f2_fsm_recycle_stats, 21)
F2T_D(sift_test_f2_meta_alloc, 22)
F2T_D(sift_test_f2_lease_evict, 23)
F2T_D(sift_test_f2_dump, 24)
F2T_D(sift_test_f2_encs, 25)
F2T_D(sift_test_f2_leaf_zones, 26)
F2T_D(sift_test_f2_stage, 27)
F2T_D(sift_test_f2_stage_flush, 28)
F2T_D(sift_test_f2_stage_rows, 29)
F2T_D(sift_test_f2_slab, 30)
F2T_D(sift_test_f2_slab_flush, 31)
F2T_D(sift_test_f2_delete, 32)
F2T_D(sift_test_f2_dv_append, 33)
F2T_D(sift_test_f2_pending, 34)
F2T_D(sift_test_f2_dv, 35)
F2T_D(sift_test_f2_visible, 36)
F2T_D(sift_test_build_unique_stats, 37)
F2T_D(sift_test_build_stats, 38)
F2T_D(sift_test_check_flip, 39)
F2T_D(sift_test_check_legacy_delvec, 40)
F2T_D(sift_test_check_rewrite, 41)
F2T_D(sift_test_f2_compact_stats, 42)
F2T_D(sift_test_f2_partition_lock, 43)
F2T_D(sift_test_f2_partition_lock_tag, 44)
F2T_D(sift_test_f2_init, 45)
F2T_D(sift_test_f2_meta_resize, 46)
F2T_D(sift_test_f2_scan_counters, 47)
F2T_D(sift_test_f2_prune_counters, 48)
F2T_D(sift_test_f2_plan_cache, 49)
F2T_D(sift_test_f2_plan_snapshot, 50)
F2T_D(sift_test_f2_scan_owns_cddir, 51)
F2T_D(sift_test_f2_meta, 52)
F2T_D(sift_test_f2_scopes, 53)
F2T_D(sift_test_f2_plan_cache_shm, 54)
F2T_D(sift_test_f2_plan_cache_drop, 55)
F2T_D(sift_test_f2_scope_dir, 56)
F2T_D(sift_test_f2_sections, 57)
F2T_D(sift_test_f2_add_part, 58)
F2T_D(sift_test_f2_drop_part, 59)
F2T_D(sift_test_f2_split, 60)
F2T_D(sift_test_f2_split_many, 61)
F2T_D(sift_test_f2_merge, 62)
F2T_D(sift_test_f2_partitions, 63)
F2T_D(sift_test_f2_parts, 64)
F2T_D(sift_test_f2_range, 65)
F2T_D(sift_test_stage_flushes, 66)
F2T_D(sift_test_pend_del_reads, 67)
F2T_D(sift_test_f2_check, 68)
F2T_D(sift_test_f2_check_keys, 69)
F2T_D(sift_test_f2_leaves, 70)
F2T_D(sift_test_f2_pending_dead, 71)
F2T_D(sift_test_f2_array_layout, 72)
F2T_D(sift_test_dec_row_pack, 73)
F2T_D(sift_test_dec_row_pack_check, 74)
F2T_D(sift_test_dec_blob, 75)
F2T_D(sift_test_dec_chunk, 76)
F2T_D(sift_test_dec_schema_nsort, 77)
F2T_D(sift_test_dec_tid_hash, 78)
F2T_D(sift_test_dec_preagg, 79)
F2T_D(sift_test_dec_meta_totals, 80)
F2T_D(sift_test_dec_own, 81)
F2T_D(sift_test_dec_damage, 82)
F2T_D(sift_test_dec_section, 83)
F2T_D(sift_test_f2_enc, 84)
F2T_D(sift_test_f2_sparse, 85)
F2T_D(sift_test_f2_key, 86)
F2T_D(sift_test_f2_fsst, 87)
F2T_D(sift_test_f2_fsst_len_decoded, 88)
F2T_D(sift_test_f2_col_codec_stats, 89)
F2T_D(sift_test_f2_zstd_dict_count, 90)
F2T_D(sift_test_f2_upgrade_format, 91)
F2T_D(sift_test_f2_meta_caps, 92)
F2T_D(sift_test_f2_unallocated_compat_bit, 93)
F2T_D(sift_test_f2_part_versions, 94)
F2T_D(sift_test_f23_section_known, 95)
F2T_D(sift_test_f23_part_meta, 96)
F2T_D(sift_test_f2_set_meta_flags, 97)
F2T_D(sift_test_f2_clear_meta_flags, 98)
F2T_D(sift_test_f2_corrupt_cost_synopsis, 99)
F2T_D(sift_test_source_pages, 100)
F2T_D(sift_test_f2_spec_owns_declarations, 101)
F2T_D(sift_test_f2_stage_spec_abort, 102)
F2T_D(sift_test_f2_l0_hot_dirs, 103)
F2T_D(sift_test_f2_l0_hot_hold_fatal, 104)
F2T_D(sift_test_f2_l0_hot_holders, 105)
F2T_D(sift_test_f2_l0_hot_promote, 106)
F2T_D(sift_test_f2_l0_totals, 107)
F2T_D(sift_test_f2_stage_sub_scans, 108)
F2T_D(sift_test_f2_stage_routes, 109)
F2T_D(sift_test_f2_l0_stats, 110)
F2T_D(sift_test_f2_l0_plan_probe, 111)
F2T_D(sift_test_f2_pack_drain, 112)
F2T_D(sift_test_f2_pack_pending, 113)
F2T_D(sift_test_f2_pack_stats, 114)
F2T_D(sift_test_f2_pack_rehome, 115)
F2T_D(sift_test_f2_pend_loop, 116)
F2T_D(sift_test_f2_poke_sealed, 117)
F2T_D(sift_test_s55_point_dir, 118)
F2T_D(sift_test_f2_point_keys, 119)
F2T_D(sift_test_f2_pull, 120)
F2T_D(sift_test_part_stream_abort_holdoff, 121)
F2T_D(sift_test_f2_tail_snapshot, 122)
F2T_D(sift_test_f2_tail_read, 123)
F2T_D(sift_test_f2_rehome_stats, 124)
F2T_D(sift_test_f2_tid_offsets, 125)
F2T_D(sift_test_f2_tid_hash_stats, 126)
F2T_D(sift_test_f2_hold_track_meta, 127)
F2T_D(sift_test_f2_track_read, 128)
F2T_D(sift_test_unique_partial_insert, 129)
F2T_D(sift_test_f2_seal, 130)
F2T_D(sift_test_f2_vis_count, 131)
F2T_D(sift_test_f2_part_xids, 132)
F2T_D(sift_test_f2_vers, 133)
F2T_D(sift_test_wide_io_stats, 134)
F2T_D(sift_test_wide_part_bytes, 135)
F2T_D(sift_test_meta_compat_flags, 136)
F2T_D(sift_test_part_dyn_inspect, 137)
F2T_D(sift_test_part_desc_flags, 138)
F2T_D(sift_test_part_corrupt, 139)
F2T_D(sift_test_blocked_sec_stats, 140)
F2T_D(sift_test_blocked_sec_info, 141)
F2T_D(sift_test_zone_verdict_f8, 142)
F2T_D(sift_test_zone_verdict_i8, 143)
F2T_D(sift_test_f2_zone_dump, 144)
F2T_D(sift_test_f2_zone_census, 145)
F2T_D(sift_test_f2_release_uncommitted, 146)
#endif							/* SIFT_TESTING */
