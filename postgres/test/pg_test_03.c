/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "storage/lock.h"

/* host_pg/f2_test_pg.c - PG SQL trampolines + SIFT_HOST_TRY leaf adapters for test_sql. */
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
bool		sift_f2_stage_in_validation;
SiftF2StageStats *sift_f2_stage_stats_cur = NULL;
int			sift_test_derived_entity_batches = 0;
typedef struct F2tCall {
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	bool		b[4];
} F2tCall;
extern SiftStatus sift_rs_f2_test_sql(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *err);
extern SiftStatus sift_rs_f2_test_subxact(int32 kind, Relation rel, int32 mode, bool check, SiftErrBuf *err);
SiftStatus	f2t_host_call(int32 op, F2tCall *c, SiftErrBuf *err);
static Datum f2t_sql(int32 id, FunctionCallInfo fcinfo) {
	Datum		out = 0;
	bool		isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_f2_test_sql(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
static void f2t_subxact_cb(void *arg) {
	F2tCall	   *c = (F2tCall *) arg;
	SIFT_RS_CALL(NULL, sift_rs_f2_test_subxact((int32) c->i[0], (Relation) c->p[0], (int32) c->i[1], c->b[0], &_sift_eb));
}
static void f2t_reclaim_batch_cb(FsmCtx *c, void *arg pg_attribute_unused()) { sift_fsm_reclaim_batch(c); }
#define F2T_D(fn, id) \
PG_FUNCTION_INFO_V1(fn); \
Datum \
fn(PG_FUNCTION_ARGS) \
{ \
	return f2t_sql((id), fcinfo); \
}
Datum f2t_record_result(FunctionCallInfo fcinfo, Datum *values, bool *nulls) {
	TupleDesc	td;
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &td) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), values, nulls)));
}
ReturnSetInfo * f2t_srf_begin(FunctionCallInfo fcinfo) {
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	if (rsi == NULL || !IsA(rsi, ReturnSetInfo))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
	InitMaterializedSRF(fcinfo, 0);
	return rsi;
}
void f2t_srf_put(ReturnSetInfo *rsi, Datum *values, bool *nulls) { tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls); }
static void
f2t_host_exec(int32 op, F2tCall *c)
{
	FunctionCallInfo fcinfo = (FunctionCallInfo) c->p[0];
	Relation	rel = (Relation) c->p[0];

	if (op == 1) {
		c->i[1] = PG_NARGS();
		c->b[0] = (int) c->i[0] >= PG_NARGS() || PG_ARGISNULL((int) c->i[0]);
		c->u[0] = c->b[0] ? 0 : (uint64) PG_GETARG_DATUM((int) c->i[0]);
	}
	else if (op == 2) {
		struct varlena *t = PG_GETARG_TEXT_PP((int) c->i[0]);
		c->p[1] = VARDATA_ANY(t);
		c->u[0] = (uint64) VARSIZE_ANY_EXHDR(t);
	}
	else if (op == 3) {
		ArrayType  *a = PG_GETARG_ARRAYTYPE_P((int) c->i[0]);
		if (c->i[1] == 1)
			deconstruct_array_builtin(a, TEXTOID, (Datum **) &c->p[1], NULL, (int *) &c->u[0]);
		else {
			c->p[1] = ARR_DATA_PTR(a);
			c->u[0] = (uint64) ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
			c->b[0] = array_contains_nulls(a);
		}
	}
	else if (op == 4)
		c->u[0] = (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) c->p[0], (int) c->u[0]));
	else if (op == 5) {
		bytea	   *raw = palloc(VARHDRSZ + (Size) c->u[0]);
		SET_VARSIZE(raw, VARHDRSZ + (Size) c->u[0]);
		if (c->u[0] > 0)
			memcpy(VARDATA(raw), c->p[0], (Size) c->u[0]);
		c->u[0] = (uint64) PointerGetDatum(raw);
	}
	else if (op == 6)
		c->u[0] = (uint64) PointerGetDatum(construct_array_builtin((Datum *) c->p[0], (int) c->i[0], INT8OID));
	else if (op == 7)
		c->u[0] = (uint64) f2t_record_result(fcinfo, (Datum *) c->p[1], (bool *) c->p[2]);
	else if (op == 8)
		c->p[1] = f2t_srf_begin(fcinfo);
	else if (op == 9)
		f2t_srf_put((ReturnSetInfo *) c->p[0], (Datum *) c->p[1], (bool *) c->p[2]);
	else if (op == 10) {
		ItemPointerData *tid = palloc(sizeof(*tid));
		sift_f2_tid_set(tid, c->u[0]);
		c->u[0] = (uint64) ItemPointerGetDatum(tid);
	}
	else if (op == 11) {
		char	   *copy = memcpy(palloc((Size) c->u[0]), c->p[0], (Size) c->u[0]);
		char	   *txt = c->b[0] ? JsonbToCString(NULL, &((Jsonb *) copy)->root, (int) c->u[0]) :
			(c->b[1] ? DatumGetCString(DirectFunctionCall1(numeric_out, PointerGetDatum(copy))) : psprintf("bytes:%u", (unsigned) c->u[0]));
		c->u[0] = (uint64) PointerGetDatum(cstring_to_text(txt));
	}
	else if (op == 12) {
		ErrorData  *e = sift_run_in_subxact(f2t_subxact_cb, c, NULL, NULL, SIFT_SUBXACT_ROLLBACK);
		char	   *res = e ? psprintf("%s %s", unpack_sql_state(e->sqlerrcode), e->message) : "ok";
		if (e)
			FreeErrorData(e);
		c->u[0] = (uint64) PointerGetDatum(cstring_to_text(res));
	}
	else if (op == 13 && (c->u[0] = (uint64) pgWalUsage.wal_bytes, true)) {
		c->i[0] = pgBufferUsage.shared_blks_hit;
		c->i[1] = pgBufferUsage.shared_blks_read;
		c->i[2] = pgBufferUsage.shared_blks_dirtied;
		c->i[3] = pgBufferUsage.shared_blks_written;
		c->i[4] = pgBufferUsage.temp_blks_read;
		c->i[5] = pgBufferUsage.temp_blks_written;
	}
	else if (op == 14) {
		c->u[0] = (c->i[0] & 1) ? (uint64) GetCurrentTransactionId() : 0;
		c->u[1] = (c->i[0] & 2) ? U64FromFullTransactionId(GetTopFullTransactionId()) : 0;
		c->u[2] = (c->i[0] & 4) ? U64FromFullTransactionId(ReadNextFullTransactionId()) : 0;
		c->p[0] = (c->i[0] & 8) ? GetActiveSnapshot() : NULL;
		c->p[1] = CurrentMemoryContext;
		c->u[3] = (uint64) MyDatabaseId;
		c->u[4] = (uint64) GetCurrentSubTransactionId();
	}
	else if (op == 15)
		c->p[0] = c->i[0] == 0 ? GetMemoryChunkContext(c->p[0]) :
			(c->i[0] == 1 ? sift_mem_allocset_create((MemoryContext) c->p[0], (const char *) c->p[1]) :
			 MemoryContextSwitchTo((MemoryContext) c->p[0]));
	else if (op == 16)
		c->p[0] = TextDatumGetCString((Datum) c->u[0]);
	else if (op == 20) {
		Oid			relid = sift_rel_must_exist((Oid) c->u[0]);
		if (c->i[1] == 1 || c->i[1] == 2 || c->i[1] == 5)
			sift_inspect_expect(relid, c->i[1] == 2 ? "sift_col" : (c->i[1] == 5 ? "sift_store_test" : NULL), NULL);
		c->p[0] = (c->i[1] == 3 ? index_open : (c->i[1] == 4 ? table_open : relation_open))(relid, (int) c->i[0]);
	}
	else if (op == 21)
		(c->i[1] == 1 ? index_close : (c->i[1] == 2 ? table_close : relation_close))(rel, (int) c->i[0]);
	else if (op == 22) {
		c->u[0] = RelationGetRelid(rel);
		c->u[1] = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
		c->i[0] = rel->rd_rel->relkind;
		c->u[2] = RelationGetNumberOfBlocks(rel);
		c->b[0] = RelationUsesLocalBuffers(rel);
		c->u[3] = rel->rd_lockInfo.lockRelId.dbId;
		c->u[4] = rel->rd_lockInfo.lockRelId.relId;
		c->p[1] = &rel->rd_locator;
		c->p[2] = (void *) RelationGetRelationName(rel);
		c->b[1] = sift_col_is_index(rel);
		c->i[2] = c->b[2] ? sift_meta_resolve_major(rel) : 0;
	}
	else if (op == 23 && c->i[0] <= 2) {
		Buffer		buf = c->i[0] == 0 ? sift_blk_read(rel, (BlockNumber) c->u[0], (int) c->i[1]) :
			(c->i[0] == 2 ? sift_col_meta_lock(rel, (int) c->i[1]) : ReadBuffer(rel, (BlockNumber) c->u[0]));
		if (c->i[0] == 1)
			sift_pg_lock_buffer(buf, (int) c->i[1]);
		c->i[2] = buf;
		c->p[1] = BufferGetPage(buf);
		c->p[2] = SiftPageGetData((Page) c->p[1]);
		c->u[1] = SiftPageGetUsed((Page) c->p[1]);
	}
	else if (op == 23 && c->i[0] == 3) {
		Buffer		buf = (Buffer) c->i[2];
		if (c->b[0])
			sift_page_seal(BufferGetPage(buf));
		if (c->b[1])
			sift_meta_seal(BufferGetPage(buf), (Size) c->u[1]);
		if (c->b[3])
			MarkBufferDirty(buf);
		if (c->b[2])
			START_CRIT_SECTION();
		if (c->b[2])
			log_newpage_buffer(buf, false);
		if (c->b[2])
			END_CRIT_SECTION();
		UnlockReleaseBuffer(buf);
	}
	else if (op == 23)
		UnlockReleaseBuffer(sift_extend_zeroed_to(rel, (BlockNumber) c->u[0]));
	else if (op == 24 && c->i[0] == 0) {
		SiftXlog   *x = palloc(sizeof(*x));
		*x = sift_xlog_start(rel);
		c->p[1] = x;
		c->p[2] = sift_xlog_register(x, (Buffer) c->i[1], 0);
		c->p[3] = SiftPageGetData((Page) c->p[2]);
		c->u[0] = sift_col_meta_base_size(SIFT_COL_META((Page) c->p[2]));
	}
	else if (op == 24) {
		if (c->b[0])
			sift_page_seal((Page) c->p[2]);
		if (c->b[1])
			sift_meta_seal((Page) c->p[2], (Size) c->u[0]);
		sift_xlog_done((SiftXlog *) c->p[1]);
	}
	else if (op == 26) {
		SiftPartBulkWriter w;
		sift_bulk_extend(rel, (const SiftExtent *) c->p[1], (int) c->i[0]);
		sift_bulk_begin(&w, rel);
		Page		pg = sift_bulk_page(&w, ((const SiftExtent *) c->p[1])[0].start);
		sift_page_init_part(pg, SIFT_PT_DATA, c->u[0], 0);
		memcpy(SiftPageGetData(pg), c->p[2], (Size) c->u[1]);
		SiftPageSetUsed(pg, (uint16) c->u[1]);
		sift_bulk_end(&w);
	}
	else if (op == 27) {
		SiftPartStreamWriter *w = palloc0(sizeof(*w));
		uint32		session = InterruptHoldoffCount;
		w->rel = rel;
		w->extlist_blk = w->hdr_blk = InvalidBlockNumber;
		sift_bulk_begin(&w->fallback_w, rel);
		w->fallback_open = true;
		(void) sift_bulk_page(&w->fallback_w, (BlockNumber) c->u[0]);
		(void) sift_bulk_page(&w->fallback_w, (BlockNumber) c->u[0] + 1);
		InterruptHoldoffCount = (uint32) c->u[1];
		sift_part_stream_abort(w);
		c->u[0] = InterruptHoldoffCount;
		InterruptHoldoffCount = session;
		pfree(w);
	}
	else if (op == 28 && c->i[0] == 0)
		DirectFunctionCall1(pg_advisory_xact_lock_int8, Int64GetDatum(c->i[1]));
	else if (op == 28 && c->i[0] == 1)
		sift_test_hold(c->i[1]);
	else if (op == 28 && c->i[0] == 2) {
		LOCKTAG		tag;
		SET_LOCKTAG_PAGE(tag, (Oid) c->u[0], (Oid) c->u[1], (BlockNumber) c->u[2]);
		c->b[0] = LockHeldByMe(&tag, ExclusiveLock, false);
	}
	else if (op == 28 && c->i[0] == 4)
		sift_manifest_lock_pair(rel, c->u[0], c->u[1], c->b[0]);
	else if (op == 28) {
		LOCKTAG		tag = sift_part_lock_tag((LockRelId) {.dbId = (Oid) c->u[0], .relId = (Oid) c->u[1]}, c->u[2], (int) c->i[1]);
		LockAcquire(&tag, ExclusiveLock, false, false);
	}
	else if (op == 29) {
		Datum		vals[1] = {Int32GetDatum((int32) c->i[0])};
		bool		isnull[1] = {false};
		ItemPointerData tid;
		ItemPointerSet(&tid, 1000, 1);
		c->b[0] = index_insert(rel, vals, isnull, &tid, (Relation) c->p[1], UNIQUE_CHECK_PARTIAL, false, BuildIndexInfo(rel));
	}
	else if (op == 40)
		*(SiftColMetaPageData *) c->p[1] = c->b[0] ? sift_col_meta_read_inline(rel, (SiftPartitionEntry **) &c->p[2], (int *) &c->u[0]) : sift_col_meta_read(rel);
	else if (op == 41)
		sift_col_meta_init(rel, (SiftAmKind) c->i[0], (uint32) c->u[0], (uint32) c->u[1], (uint32) c->u[2]);
	else if (op == 42)
		sift_col_meta_upgrade_minor(rel, (uint16) c->i[0], c->u[0]);
	else if (op == 43)
		c->u[0] = sift_manifest_new_gen(rel, (uint32) c->u[0]);
	else if (op == 44)
		sift_col_meta_set_probed(rel, c->u[0], (TransactionId) c->u[1]);
	else if (op == 45) {
		SiftManifestEdit ed = {.part_id = c->u[0],
							   .key_lo = (const uint8 *) c->p[1],
							   .drop_gens = (const uint64 *) c->p[2],
							   .ndrop = (int) c->i[0],
							   .add_parts = (const SiftPartDesc *) c->p[3],
							   .nadd = (int) c->i[1],
							   .key_sig = (uint32) c->u[1],
							   .release = (const SiftExtent *) c->p[4],
							   .nrelease = (int) c->i[2],
							   .update_scopes = (const SiftManifestScopeRef *) c->p[5],
							   .nupdate_scopes = (int) c->i[3]};
		c->u[0] = sift_manifest_commit(rel, &ed);
	}
	else if (op == 46)
		c->u[0] = sift_manifest_check(rel);
	else if (op == 47)
		c->u[0] = sift_manifest_split(rel, c->u[0], (const uint8 *) c->p[1], (const uint8 *) c->p[2]);
	else if (op == 48)
		sift_manifest_merge(rel, c->u[0], (const uint8 *) c->p[1], c->u[1], (const uint8 *) c->p[2]);
	else if (op == 49)
		c->p[2] = sift_manifest_read_scopes(rel, (const SiftColMetaPageData *) c->p[1], (int *) &c->u[0]);
	else if (op == 50)
		sift_manifest_find_key(rel, (const uint8 *) c->p[1], (SiftPartitionEntry *) c->p[2]);
	else if (op == 51)
		c->b[0] = sift_manifest_find_entry_ver(rel, c->u[0], c->p[1] ? (const uint8 *) c->p[1] : sift_mf_zero_bound, (SiftPartitionEntry *) c->p[2], &c->u[1]);
	else if (op == 52)
		c->b[0] = sift_manifest_rehome_owners(rel, (BlockNumber) c->u[0], &c->u[1], (int *) &c->i[0]);
	else if (op == 53)
		sift_manifest_require_owners(rel);
	else if (op == 54)
		*(SiftColDeltaAnchor *) c->p[2] = sift_manifest_read_col_delta(rel, (const SiftPartitionEntry *) c->p[1]);
	else if (op == 55)
		c->p[2] = sift_manifest_batch_begin(rel, (const SiftPartitionEntry *) c->p[1], c->u[0], (uint32) c->u[1]);
	else if (op == 56)
		sift_manifest_batch_expect((SiftManifestBatch *) c->p[0], (const SiftPartDesc *) c->p[1], (uint32) c->u[0]);
	else if (op == 57)
		sift_manifest_batch_retire((SiftManifestBatch *) c->p[0], (const SiftExtent *) c->p[1], (int) c->i[0]);
	else if (op == 58)
		sift_manifest_batch_put((SiftManifestBatch *) c->p[0], (const SiftPartDesc *) c->p[1]);
	else if (op == 59)
		sift_manifest_batch_publish((SiftManifestBatch *) c->p[0], &c->b[0]);
	else if (op == 60)
		sift_manifest_batch_end((SiftManifestBatch *) c->p[0]);
	else if (op == 61)
		(c->b[0] ? sift_struct_read_lock : sift_struct_read_begin)(rel, (SiftStructRead *) (c->p[1] = palloc0(sizeof(SiftStructRead))));
	else if (op == 62)
		sift_struct_read_end((SiftStructRead *) c->p[0]);
	else if (op == 63)
		c->u[0] = sift_mf_recheck_version((const SiftStructRead *) c->p[0]);
	else if (op == 64)
		sift_source_begin((SiftSourceCursor *) (c->p[1] = palloc0(sizeof(SiftSourceCursor))), (const SiftPartitionEntry *) c->p[0]);
	else if (op == 65) {
		c->b[0] = sift_source_next(rel, (const SiftPartitionEntry *) c->p[1], (SiftSourceCursor *) c->p[2], (SiftSourcePage *) c->p[3]);
		c->i[0] = ((SiftSourceCursor *) c->p[2])->depth;
	}
	else if (op == 66)
		sift_source_close((SiftSourceCursor *) c->p[0]);
	else if (op == 70)
		*(SiftExtent *) c->p[1] = sift_fsm_alloc(rel, (uint32) c->i[0]);
	else if (op == 71)
		c->i[1] = sift_fsm_alloc_below(rel, c->u[0], (BlockNumber) c->u[1], c->b[0], (SiftExtent *) c->p[1], (int) c->i[0]);
	else if (op == 72)
		c->i[1] = sift_fsm_alloc_stream(rel, c->u[0], (SiftExtent *) c->p[1], (int) c->i[0]);
	else if (op == 73)
		c->u[0] = sift_fsm_alloc_meta_page(rel);
	else if (op == 74)
		sift_fsm_release(rel, (const SiftExtent *) c->p[1], (int) c->i[0], FullTransactionIdFromU64(c->u[0]));
	else if (op == 75)
		c->u[0] = sift_fsm_reclaim(rel);
	else if (op == 76)
		c->u[0] = sift_fsm_sweep_orphans(rel);
	else if (op == 77)
		sift_fsm_alloc_bulk_extent(rel, (uint32) c->u[0], (SiftExtent *) c->p[1], NULL);
	else if (op == 79)
		sift_fsm_meta_pool_drain(rel);
	else if (op == 80 && c->i[0] == 2)
		sift_fsm_release_unpublished(rel, ((SiftUncommittedGuard *) c->p[1])->ext, &((SiftUncommittedGuard *) c->p[1])->next);
	else if (op == 80)
		SIFT_POINT("sift-test-fsm-release-retry");
	else if (op == 81) {
		uint32		holdoff = InterruptHoldoffCount;
		FsmCtx		fc = {.rel = rel};
		sift_fsm_ctx_horizon(&fc);
		fc.buf0 = sift_fsm_ctx_open(rel).buf0;
		sift_fsm_ctx_try(&fc, f2t_reclaim_batch_cb, NULL, holdoff);
		sift_fsm_ctx_close(&fc);
	}
	else if (op == 82) {
		Buffer		root = sift_fsm_share_root(rel);
		c->i[0] = root;
		c->u[0] = InterruptHoldoffCount;
		c->u[1] = FSMM(BufferGetPage(root))->quarantine_head;
	}
	else if (op == 83 && c->b[0])
		sift_part_tail_read_ver(rel, (const SiftPartitionEntry *) c->p[1], c->u[0], (SiftPartTailView *) c->p[2]);
	else if (op == 83)
		sift_part_tail_read(rel, (const SiftPartitionEntry *) c->p[1], (SiftPartTailView *) c->p[2]);
	else if (op == 85)
		sift_standby_recycled_attach();
	else if (op == 86)
		c->u[0] = c->b[0] ? (uint64) sift_struct_epoch_enter(rel) : sift_struct_epoch_floor(rel);
	else if (op == 87)
		sift_xlog_catch_release(&(SiftXlog) {0}, (uint32) c->u[0], (Buffer) c->i[0]);
	else if (op == 88 && c->i[0] == 0) {
		c->b[0] = sift_test_phase_gate > 0 && sift_progress_begin(rel, SIFT_JOB_VACUUM);
		if (c->b[0])
			sift_progress_phase(rel, "rehome");
		if (c->b[1])
			(void) sift_maint_step_begin();
	}
	else if (op == 88 && c->i[0] == 1)
		sift_f2_tail_relocate(rel, sift_f2_store_open(rel), sift_horizon(rel), sift_f2_hot_cut(sift_f2_rel(rel)));
	else if (op == 88) {
		if (c->b[1])
			sift_maint_step_end();
		sift_progress_end(c->b[0]);
	}
	else if (op == 96)
		c->b[0] = sift_l0_slab_flush(rel, c->u[0], (const uint8 *) c->p[1], (const SiftPartSpec *) c->p[2]);
	else if (op == 97) {
		for (int i = 0; i < 10; i++)
			c->u[0] += sift_cf_cc_stats.node[i];
		if (c->b[0])
			memset(&sift_cf_cc_stats, 0, sizeof(sift_cf_cc_stats));
	}
	else if (op == 98)
		c->p[1] = sift_pend_del_read(rel, c->u[0], (BlockNumber) c->u[1], (int *) &c->i[0], NULL, (int *) &c->i[1]);
	else if (op == 99) {
		SiftXidHorizonCache hc;
		sift_xid_horizon_init(&hc, ReadNextFullTransactionId());
		c->b[0] = sift_part_try_seal(rel, (uint32) c->u[0], (SiftPartDesc *) c->p[1], &hc);
	}
	else if (op == 100)
		(void) sift_preagg_part_open(rel, (const SiftPart *) c->p[1]);
	else if (op == 106) {
		sift_vis_f2_begin((SiftVisF2Guard *) (c->p[1] = palloc0(sizeof(SiftVisF2Guard))), rel, c->u[0]);
		c->p[2] = palloc0(sizeof(SiftVis));
		c->u[1] = offsetof(SiftVis, heap_pages);
	}
	else if (op == 110 && c->i[0] == 0) {
		/* check-memory: allow no lock or catalog read before field reads */
		SiftColRel *r = sift_col_rel(rel);
		c->p[1] = r;
		c->p[2] = r->schema;
		c->p[3] = r->first;
		c->p[4] = r->nleaves;
	}
	else if (op == 110)
		c->p[1] = c->i[0] == 1 ? (void *) sift_f2_rel(rel) : (void *) sift_f2_store_open(rel);
	else if (op == 113)
		c->p[2] = (void *) sift_plan_cache_get(rel, (MemoryContext) c->p[1]);
	else if (op == 114)
		c->b[0] = sift_plan_has_l0(rel, (const SiftPlanSnapshot **) &c->p[1], (MemoryContext) c->p[2]);
	else if (op == 115)
		sift_plan_cache_evict_all();
	else if (op == 116)
		c->p[1] = (void *) sift_f2_scan_plan_get(rel, &(F2Scan) {.cx = CurrentMemoryContext});
	else if (op == 117)
		c->p[1] = sift_f2_check_keys(rel);
	else if (op == 118)
		c->i[0] = sift_compact_pack_tails(rel);
	else if (op == 119)
		c->p[3] = sift_f2_pull_begin(rel, (Snapshot) c->p[1], (const SiftF2PullSpec *) c->p[2]);
	else if (op == 120)
		c->p[1] = (void *) sift_f2_pull_next((SiftF2Pull *) c->p[0]);
	else if (op == 121)
		sift_f2_pull_end((SiftF2Pull *) c->p[0]);
	else if (op == 122)
		c->p[0] = (void *) sift_f2_agg_card_view((Oid) c->u[0], c->b[0]);
	else if (op == 124) {
		c->p[2] = sift_pin_win_new(rel, (Snapshot) c->p[1], NULL, 0, 1, NULL, NULL);
		sift_pin_win_table_preds((SiftPinWin *) c->p[2], (const SiftColSchema *) c->p[3], (const SiftColPred *) c->p[4], (int) c->i[0]);
	}
	else if (op == 126)
		(void) sift_pin_win_take_table((SiftPinWin *) c->p[0], (Relation) c->p[1], (const SiftColSchema *) c->p[2], NULL, (SiftF2PartPin *) c->p[3], 0, true, NULL, NULL);
	else if (op == 127)
		c->u[0] = ((uint64) sift_pin_win_items((const SiftPinWin *) c->p[0])) | ((uint64) sift_pin_win_refused((const SiftPinWin *) c->p[0]) << 32);
	else if (op == 128) {
		SiftErr		se = {0};
		sift_arena_reset((SiftArena *) c->p[1]);
		c->b[0] = sift_pin_win_feed((SiftPinWin *) c->p[0], 0, (uint32) c->u[0]) &&
			sift_pin_slot_filter_a(sift_pin_win_slot((SiftPinWin *) c->p[0], 0), (SiftArena *) c->p[1], &se, sift_pin_memo_new((SiftArena *) c->p[1]), (uint64 *) c->p[2], (uint32 *) &c->u[1]);
	}
	else if (op == 129)
		sift_pin_win_end((SiftPinWin *) c->p[0]);
	else if (op == 130)
		c->p[1] = sift_arena_create((MemoryContext) c->p[0], (Size) c->u[0]);
	else if (op == 132)
		c->p[3] = sift_f2_pin_hold(c->p[1] ? sift_f2_pin_open(rel, (SiftF2Store *) c->p[1], (const SiftPartDesc *) c->p[2], (uint32) c->u[0]) : (SiftF2PartPin *) c->p[2]);
	else if (op == 134)
		(c->b[0] ? (void (*)(void *)) sift_f2_gbuf_unhold : (void (*)(void *)) sift_f2_pin_unhold)(c->p[0]);
	else if (op == 135)
		c->p[3] = sift_f2_gbuf_hold(sift_f2_gbuf_load(rel, (SiftF2Store *) c->p[1], (SiftF2PartPin *) c->p[2], (uint32) c->u[0]));
	else if (op == 143)
		c->p[2] = sift_row_pack_read_block(rel, (const SiftPart *) c->p[1], (uint32) c->u[0]);
	else if (op == 146)
		c->b[0] = sift_preagg_gran_unpack_into((const SiftPreaggCubeDesc *) c->p[0], (const char *) c->p[1], (uint32) c->u[0], (SiftPartBuf *) c->p[2], (uint32 *) &c->u[1]);
	else if (op == 150)
		sift_derived_ledger_read(rel, (const SiftColMetaPageData *) c->p[1], (SiftDerivedLedger *) c->p[2], false);
	else if (op == 151)
		sift_derived_get((const SiftDerivedLedger *) c->p[0], (int) c->i[0], (SiftDerivedRecord *) c->p[1]);
	else if (op == 152)
		c->u[0] = sift_derived_part_id(rel);
	else if (op == 154)
		sift_derived_ledger_write(rel, (const SiftDerivedLedger *) c->p[1], (const SiftDerivedLedger *) c->p[2], (SiftUncommittedGuard *) c->p[3]);
}
SiftStatus f2t_host_call(int32 op, F2tCall *c, SiftErrBuf *err) { SIFT_LEAF_TRY(f2t_host_exec(op, c)); }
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

/* check-memory: allow-allocs test-only SQL fixture */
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
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/ffi.h"
#include "agg/gen/gen.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "agg/par/ffi.h"
#include "agg/two/ffi.h"
#include "agg/vec.h"
#include "agg/par/ffi.h"
#include "core/ffi.h"
#include "core/compat.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "core/span.h"
#include "postgres/ffi.h"

SiftStatus sift_check_arg(FunctionCallInfo fc, int index, int *count, bool *isnull, Datum *value) {
	*count = fc->nargs;
	*isnull = index >= fc->nargs || fc->args[index].isnull;
	*value = *isnull ? 0 : fc->args[index].value;
	return SIFT_STATUS_OK;
}
SiftStatus sift_check_cstring(Datum value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = text_to_cstring(DatumGetTextPP(value))); }
SiftStatus sift_check_text(const char *str, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = PointerGetDatum(cstring_to_text(str))); }
SiftStatus sift_check_unpack(Datum value, int element, Datum **values, bool **nulls, int *count, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
	); }

SiftStatus sift_check_srf(FunctionCallInfo fc, ReturnSetInfo **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		InitMaterializedSRF(fc, 0);
		*result = (ReturnSetInfo *)fc->resultinfo;
	); }

SiftStatus sift_check_put(ReturnSetInfo *set, Datum *values, bool *nulls, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplestore_putvalues(set->setResult, set->setDesc, values, nulls)); }
SiftStatus sift_check_record(FunctionCallInfo fc, Datum *values, bool *nulls, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleDesc td;
		if (get_call_result_type((FunctionCallInfo)fc, NULL, &td) != TYPEFUNC_COMPOSITE)
			ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("return type must be a row type")));
		*result =
			(uint64)HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), (Datum *)values, (bool *)nulls));
	); }

SiftStatus sift_check_array(Datum *values, bool *nulls, int count, int oid, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int dims[1] = {count}, lbs[1] = {1};
		*result = (uint64)PointerGetDatum(oid == INT8OID
											  ? construct_array_builtin((Datum *)values, count, INT8OID)
											  : construct_md_array((Datum *)values, (bool *)nulls, 1, dims,
																   lbs, TEXTOID, -1, false, TYPALIGN_INT));
	); }

SiftStatus sift_check_numeric(Datum value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = DatumGetCString(DirectFunctionCall1(numeric_out, value))); }
SiftStatus sift_check_timestamp(Datum value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = DatumGetCString(DirectFunctionCall1(timestamp_out, value))); }
SiftStatus sift_check_timestamptz(Datum value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = DatumGetCString(DirectFunctionCall1(timestamptz_out, value))); }
SiftStatus sift_check_float(double value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = float8out_internal(value)); }
SiftStatus sift_check_output(int oid, Datum value, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = OidOutputFunctionCall(oid, value)); }
SiftStatus sift_check_exists(Datum value, const char *str, bool *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = DatumGetBool(DirectFunctionCall2(jsonb_exists, value, CStringGetTextDatum(str)))); }
SiftStatus sift_check_nan(Datum value, bool *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = numeric_is_nan(DatumGetNumeric(value))); }
SiftStatus sift_check_divide(int64 value, int scale, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = NumericGetDatum(int64_div_fast_to_numeric(value, scale))); }

SiftStatus
sift_check_scale(Datum value, int scale, int64 *result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bool bad = false;
		int64 p10 = 1;
		for (int i = 0; i < scale; i++)
			p10 *= 10;
		*result = sift_numeric_int8(
			sift_numeric_mul(DatumGetNumeric((Datum)value), int64_to_numeric(p10), &bad), &bad);
	); }

SiftStatus sift_check_output_info(int oid, uint64 *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool varlena;
		Oid output;
		getTypeOutputInfo(oid, &output, &varlena);
		*result = output;
	); }

SiftStatus sift_check_float4(double value, Datum *result) {
	*result = sift_f4_datum(value);
	return SIFT_STATUS_OK;
}

SiftStatus sift_check_error(int code, const char *message, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(ERROR, (errcode(code ? code : ERRCODE_INTERNAL_ERROR), errmsg("%s", message)))); }

SiftStatus
sift_check_alloc(uint64 size, uint64 alignment, bool zero, void **result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*result = palloc_aligned(size, alignment ? alignment : 8, zero ? MCXT_ALLOC_ZERO : 0));
}
SiftStatus sift_check_context(MemoryContext *result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = AllocSetContextCreate(CurrentMemoryContext, "sift test ctx", ALLOCSET_SMALL_SIZES)); }
SiftStatus sift_check_delete(MemoryContext ctx, SiftErrBuf *err) { SIFT_LEAF_TRY(MemoryContextDelete(ctx)); }
SiftStatus sift_check_memory(int64 *size) {
	*size = work_mem;
	return SIFT_STATUS_OK;
}
SiftStatus sift_check_zone(void **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = zone_open(CurrentMemoryContext, session_timezone)); }
SiftStatus sift_check_current(MemoryContext *ctx) {
	*ctx = CurrentMemoryContext;
	return SIFT_STATUS_OK;
}
SiftStatus sift_check_explain(bool verbose, bool json, const SiftAggExplainStats *stats, int count, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ExplainState *es = NewExplainState();
		es->analyze = true;
		es->verbose = verbose;
		es->format = json ? EXPLAIN_FORMAT_JSON : EXPLAIN_FORMAT_TEXT;
		es->indent = 1;
		ExplainBeginOutput(es);
		sift_agg_explain(es, (const SiftAggExplainStats *)stats, "avx512", count, count);
		ExplainEndOutput(es);
		*result = es->str->data;
	); }

SiftStatus sift_check_workers(const SiftCostInputs *input, double rows, bool parallel, bool force, int max_workers, int *workers, double *startup, double *total, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*workers = sift_agg_choose_workers(input, rows, parallel, force, 0.0, max_workers, startup, total));
}

SiftStatus
sift_check_group(SiftAggSpec *spec, SiftAggGroup **result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TupleDesc td = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);
		if (spec->nkeys > 0)
			TupleDescInitEntry(td, 1, "k", INT4OID, -1, 0);
		for (int j = 0; j < spec->naggs; j++)
			TupleDescInitEntry(td, spec->nkeys + 1 + j, "n", INT8OID, -1, 0);
		sift_tupdesc_finalize(td);
		*result = sift_agg_group_new(spec, CurrentMemoryContext, BlessTupleDesc(td));
	); }

SiftStatus sift_check_eval(const SiftVexprProg *prog, const SiftVexprIn *input, const uint64 *mask, int count, SiftVexprOut *out, SiftVexprCtx **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_aggkern_init();
		*result = sift_vexpr_ctx_new(CurrentMemoryContext);
		sift_vexpr_eval(*result, prog, input, mask, count, out);
	); }

SiftStatus sift_check_free(SiftVexprCtx *ctx, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vexpr_ctx_free(ctx)); }

SiftStatus
sift_check_launch(int workers, uint64 coord_size, uint64 bytes, uint64 chunks, int64 parts, int64 batch,
				  const void *data, ParallelContext **context, void **shared, shm_mq_handle ***queues,
				  int *launched, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ParallelContext *pcxt;
		void *sh_p, *coord;
		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_radix_test_worker", workers);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size)coord_size);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size)bytes + SIFT_PAR_SHM_ALIGN);
		shm_toc_estimate_keys(&pcxt->estimator, 2);
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("no shared memory for the parallel test")));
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
	); }

SiftStatus
sift_check_finish(ParallelContext *ctx, SiftParCoord *coord, uint64 *rows, uint64 *groups, uint64 *chunks,
				  int64 *parts, int64 *spills, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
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
	); }

SiftStatus sift_check_attach(dsm_segment *seg, shm_toc *toc, void **coord, void **data, uint64 *queue, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*coord = shm_toc_lookup((shm_toc *)toc, UINT64CONST(0x5200000000000001), false);
		*data = shm_toc_lookup((shm_toc *)toc, UINT64CONST(0x5200000000000002), false);
		*queue = (uint64)(uintptr_t)sift_par_worker_attach((SiftParCoord *)*coord, (dsm_segment *)seg);
	); }

SiftStatus sift_check_detach(uint64 queue, SiftErrBuf *err) { SIFT_LEAF_TRY(shm_mq_detach((shm_mq_handle *)(uintptr_t)queue)); }
SiftStatus sift_check_drain(shm_mq_handle **queues, int workers, void *consume, void *ctx, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_radix_drain(queues, workers, (SiftRadixConsume)consume, ctx)); }
SiftStatus sift_check_rows_scanned(SiftParCoord *coord, uint64 count) {
	pg_atomic_fetch_add_u64(&coord->total_rows_scanned, count);
	return SIFT_STATUS_OK;
}
SiftStatus sift_check_groups_out(SiftParCoord *coord, uint64 count) {
	pg_atomic_fetch_add_u64(&coord->total_groups_out, count);
	return SIFT_STATUS_OK;
}

#endif
