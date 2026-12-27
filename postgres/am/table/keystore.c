#include "postgres.h"
#include "table/f1/ffi.h"
#include "access/multixact.h"
#include "catalog/storage.h"
#include "col/ffi.h"
#include "commands/tablespace.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "utils/wait_event.h"
#include "postgres/ffi.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/f1/ffi.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "partitioning/partdesc.h"
#include "postmaster/autovacuum.h"
#include "storage/lock.h"
#include "utils/partcache.h"
#include "utils/timestamp.h"
#include "agg/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "core/pg.h"
#include "postgres/callbacks/am.h"
extern const TableAmRoutine *sift_tbl_routine(void);
#define sift_rs_ks_tam_fns ((void (*)(void **fns)) sift_vtbl_col_host_pg[77])
PG_FUNCTION_INFO_V1(sift_values_handler);
PG_FUNCTION_INFO_V1(sift_col_value_store_drop_unused);
static TableAmRoutine vs_methods;
typedef struct KsDictInfo {
	MemoryContext mcxt;
	uint32 n;
	bool stored_order;
	Size nbytes;
} KsDictInfo;
typedef struct KsDirEditArg {
	SiftSegEntry neu;
	uint64 old[4];
	int nold;
} KsDirEditArg;
static TableScanDesc vs_scan_begin(Relation rel, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p, uint32 f)
{
	TableScanDesc sc = palloc0(sizeof(TableScanDescData));
	*sc = (TableScanDescData){.rs_rd = rel, .rs_snapshot = s, .rs_flags = f, .rs_parallel = p};
	return sc;
}
static void vs_scan_end(TableScanDesc sc)
{
	if (sc->rs_flags & SO_TEMP_SNAPSHOT)
		UnregisterSnapshot(sc->rs_snapshot);
	pfree(sc);
}
static bool vs_getnext(TableScanDesc sc, ScanDirection d, TupleTableSlot *sl)
{
	ExecClearTuple(sl);
	return false;
}
static void vs_new_loc(Relation rel, const RelFileLocator *nl, char pers, TransactionId *fx, MultiXactId *mm)
{
	if (!RelFileLocatorEquals(rel->rd_locator, *nl) && RelationGetNumberOfBlocks(rel) > 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
		                errmsg("\"%s\" is a scope key store, managed by sift", RelationGetRelationName(rel)),
		                errhint("Create or drop the scope indexes of its table instead.")));
	sift_tbl_routine()->relation_set_new_filelocator(rel, nl, pers, fx, mm);
}
static void vs_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd)
{
	*nt = *tv = *trd = 0;
	*xc = ox;
	*mc = GetOldestMultiXactId();
	FlushRelationBuffers(o);
	RelationCopyStorage(RelationGetSmgr(o), RelationGetSmgr(n), MAIN_FORKNUM,
	                    n->rd_rel->relpersistence);
}
static void vs_est(Relation r, int32 *aw, BlockNumber *p, double *t, double *av)
{
	*p = RelationGetNumberOfBlocks(r);
	*t = *av = 0;
}
Datum sift_values_handler(PG_FUNCTION_ARGS)
{
	if (vs_methods.type != T_TableAmRoutine) {
		void *fns[14];
		sift_rs_ks_tam_fns(fns);
		vs_methods = *sift_tbl_routine();
		vs_methods.scan_begin = vs_scan_begin;
		vs_methods.scan_end = vs_scan_end;
		vs_methods.scan_rescan = fns[0];
		vs_methods.scan_getnextslot = vs_getnext;
		vs_methods.scan_getnextslot_tidrange = vs_getnext;
		vs_methods.scan_set_tidrange = fns[1];
		vs_methods.relation_vacuum = fns[1];
		vs_methods.parallelscan_estimate = table_block_parallelscan_estimate;
		vs_methods.parallelscan_initialize = table_block_parallelscan_initialize;
		vs_methods.parallelscan_reinitialize = table_block_parallelscan_reinitialize;
		vs_methods.scan_analyze_next_block = fns[2];
		vs_methods.scan_analyze_next_tuple = fns[3];
		vs_methods.scan_sample_next_block = fns[4];
		vs_methods.scan_sample_next_tuple = fns[5];
		vs_methods.scan_bitmap_next_tuple = fns[7];
		vs_methods.tuple_insert = fns[8];
		vs_methods.index_validate_scan = fns[8];
		vs_methods.tuple_insert_speculative = fns[9];
		vs_methods.tuple_complete_speculative = fns[10];
		vs_methods.multi_insert = fns[11];
		vs_methods.relation_nontransactional_truncate = fns[12];
		vs_methods.index_build_range_scan = fns[13];
		vs_methods.relation_set_new_filelocator = vs_new_loc;
		vs_methods.relation_copy_for_cluster = vs_cluster;
		vs_methods.relation_estimate_size = vs_est;
#if PG_VERSION_NUM < 180000
		vs_methods.scan_bitmap_next_block = fns[6];
#endif
	}
	PG_RETURN_POINTER(&vs_methods);
}
Datum sift_col_value_store_drop_unused(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_ks_drop_unused(&_sift_eb));
	PG_RETURN_VOID();
}
static uint64 ks_oldest_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_oldest(); }
static bool ks_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_evict(); }
static const SiftCacheKind ks_runs_kind = {"col_keystore_view", ks_oldest_cb, ks_evict_cb, NULL};
static void ks_layout_xact_cb(XactEvent ev, void *a) { SIFT_RS_CALL(NULL, sift_rs_ks_layout_xact((int) ev, &_sift_eb)); }
static void ks_drop_subxact_cb(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *a) { sift_rs_ks_drop_subxact((int) ev, s, p); }
static void ks_dir_edit_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg)
{
	int ns = d->nsegs;
	uint64 ng = m->next_gen;
	sift_rs_ks_dir_edit_apply(d->segs, &ns, &ng, arg);
	d->nsegs = ns;
	m->next_gen = ng;
}
static int ks_hdr_extents(Relation rel, const SiftSegEntry *e, SiftExtent *out)
{
	uint32 holdoff = InterruptHoldoffCount;
	Buffer buf = ReadBuffer(rel, e->header_blk);
	int n;
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	PG_TRY();
	{
		sift_store_check_page(rel, buf, SIFT_PT_SEGHEADER, e->gen);
		SiftSegHeaderData *hdr = (SiftSegHeaderData *) SiftPageGetData(BufferGetPage(buf));
		n = Min(hdr->nextents, SIFT_MAX_EXTENTS);
		memcpy(out, hdr->extents, n * sizeof(SiftExtent));
	}
	PG_CATCH();
	{
		if (!BufferIsLocal(buf))
			InterruptHoldoffCount = holdoff + 1;
		UnlockReleaseBuffer(buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return n;
}
void sift_ks_cache_register(void) { sift_cache_register(&ks_runs_kind); }
bool sift_ks_cache_resync_commit(MemoryContext mcxt) {
	sift_cache_resync_context(mcxt);
	return sift_cache_commit();
}
void sift_ks_visit(int which)
{
	static const SiftResourceId ids[] = {
	    sift_resource_id(col_keystore_lookup, kview_put_visits, count),
	    sift_resource_id(col_keystore_lookup, refresh_runs_visits, count),
	    sift_resource_id(col_keystore_lookup, merge_current_visits, count),
	    sift_resource_id(col_keystore_lookup, merge_runs_visits, count),
	    sift_resource_id(col_keystore_lookup, keystore_word_codes_visits, count),
	    sift_resource_id(col_index_retire, write_page_visits, count),
	    sift_resource_id(col_index_retire, read_page_visits, count),
	    sift_resource_id(col_index_retire, merge_pair_visits, count),
	    sift_resource_id(col_index_retire, merge_drops_visits, count),
	    sift_resource_id(col_index_retire, clean_heaps_visits, count),
	    sift_resource_id(col_index_retire, new_drops_visits, count),
	};
	int k = which >= 10 ? which - 5 : which;
	if (k >= 0 && k < (int) lengthof(ids))
		sift_phase_visit(ids[k]);
}
SiftStatus sift_ks_open_rel_try(Oid store, LOCKMODE lock, Relation *rel_out, MemoryContext *view_cx_out, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		Relation rel = table_open(sift_rel_must_exist(store), lock);
		if (!sift_keystore_is_store(store))
			ereport(ERROR,
			        (errcode(ERRCODE_WRONG_OBJECT_TYPE),
			         errmsg("\"%s\" is not a scope key store", RelationGetRelationName(rel))));
		*rel_out = rel;
		*view_cx_out =
		    AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES);
	); }
SiftStatus sift_ks_close_rel_try(Relation rel, MemoryContext view_cx, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		sift_cache_delete_context(view_cx);
		table_close(rel, NoLock);
	); }
SiftStatus sift_ks_rel_uninitialized_try(Relation rel, bool *uninitialized, SiftErrBuf *eb) { CF_TRY(eb, *uninitialized = sift_maint_file_is_new(rel) && RelationGetNumberOfBlocks(rel) == 0); }
SiftStatus sift_ks_empty_dir(SiftDirSnapshot **snap, SiftSegEntry **segs, int *nsegs, uint64 *version, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		*snap = sift_dir_alloc(0);
		*segs = (*snap)->segs;
		*nsegs = (*snap)->nsegs;
		*version = (*snap)->version;
	); }
SiftStatus sift_ks_seg_extents_try(Relation rel, const SiftSegEntry *e, SiftExtent *ext_out, int *n_out, SiftErrBuf *eb) { CF_TRY(eb, *n_out = ks_hdr_extents(rel, e, ext_out)); }
void sift_ks_cdict_info(const SiftCDict *dict, KsDictInfo *out) {
	*out = (KsDictInfo){dict->mcxt, dict->n, dict->stored_order, dict->nbytes};
}
SiftStatus sift_ks_read_run_try(Relation rel, const SiftSegEntry *e, MemoryContext view_cx, uint8 *head, uint32 *header, SiftCDict **dict, KsDictInfo *info, bool *admitted, SiftErrBuf *eb)
{
	SiftStreamReader sr = {0};
	SiftStatus status = SIFT_STATUS_OK;
	SIFT_HOST_TRY(eb, status) {
		SiftExtent *ext = palloc(SIFT_MAX_EXTENTS * sizeof(SiftExtent));
		char sh[32];
		uint32 sc[4], nc;
		Size bytes = e->bytes - 32, used;
		sift_sr_init(&sr, rel, ext, ks_hdr_extents(rel, e, ext), e->gen);
		memcpy(head, sift_sr_get(&sr, 0, 32, sh), 32);
		memcpy(header, sift_sr_get(&sr, 32, 16, (char *) sc), 16);
		sift_sr_release(&sr);
		memcpy(&nc, head + 24, sizeof(uint32));
		*admitted = sift_cache_room(sift_rs_ks_run_cache_bytes(sizeof(SiftCDict), nc, header[3]));
		char *scratch = MemoryContextAllocHuge(CurrentMemoryContext, Max(bytes, 1));
		MemoryContext cx = sift_cache_create_context_in(view_cx, "sift cache scope key store run");
		*dict = sift_cdict_parse(cx, sift_sr_get(&sr, 32, bytes, scratch), bytes, &used);
		sift_sr_release(&sr);
		pfree(scratch);
		pfree(ext);
		if (*dict)
			sift_ks_cdict_info(*dict, info);
		else
			*info = (KsDictInfo){.mcxt = cx};
	}
	SIFT_HOST_CATCH();
	if (status != SIFT_STATUS_OK && sr.index != NULL) {
		if (sr.locked && BufferIsValid(sr.buf) && !BufferIsLocal(sr.buf))
			HOLD_INTERRUPTS();
		sift_sr_release(&sr);
	}
	return status;
}
SiftStatus sift_ks_cdict_create_try(const char *name, MemoryContext *cx, SiftCDict **dict, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		*cx = sift_mem_allocset_create(CurrentMemoryContext, name);
		*dict = sift_cdict_create(*cx);
	); }
SiftStatus sift_ks_cdict_intern_try(SiftCDict *dict, const char *s, uint32 len, uint32 *code, SiftErrBuf *eb) { CF_TRY(eb, *code = sift_cdict_intern(dict, s, len)); }
SiftStatus sift_ks_write_segment(SiftWriteTarget *wt, SiftCDict *dict, const SiftCcPolicy *pol, const uint8 *head, StringInfo out, bool bulk, uint64 gen, uint32 n, uint32 flags, uint32 *blk, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		int next = 0;
		appendBinaryStringInfo(out, (const char *) head, 32);
		dict->packperm = true;
		sift_cdict_serialize(dict, pol, DICT_LOOKUP, out);
		if (bulk)
			sift_store_init_meta_ex(wt, 0, 0, 0, flags);
		sift_wt_expect(wt, out->len + BLCKSZ);
		SiftStreamWriter *sw = sift_sw_begin(wt, gen);
		sift_sw_write(sw, out->data, out->len);
		SiftExtent *ext = sift_sw_finish(sw, &next);
		*blk = sift_wt_write_seghdr(wt, &(SiftSegHeaderData){.gen = gen, .ndocs = n}, ext, next,
		                            NULL, 0);
	); }
SiftStatus sift_ks_publish_segment(Relation rel, SiftExtent *release, int nrelease, const uint64 *old, int nold, uint64 gen, uint32 blk, uint8 format, uint32 n, uint32 lo, uint32 bytes, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		KsDirEditArg ed = {.neu = {.gen = gen,
		                           .header_blk = blk,
		                           .kind = SIFT_SEG_VALRUN,
		                           .format = format,
		                           .ndocs = n,
		                           .sum_dl = lo,
		                           .bytes = bytes},
		                   .nold = nold};
		memcpy(ed.old, old, sizeof(ed.old));
		sift_dir_update(rel, &(SiftDirChange){.fn = ks_dir_edit_cb,
		                                      .nadd = 1,
		                                      .arg = &ed,
		                                      .release = release,
		                                      .nrelease = nrelease});
	); }
SiftStatus sift_ks_abort_segment(SiftWriteTarget *wt, SiftErrBuf *eb) { CF_TRY(eb, sift_wt_abort(wt)); }
SiftStatus sift_ks_lock_extend_try(Relation rel, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
		(void) GetCurrentTransactionId();
		sift_extension_lock(rel);
	); }
SiftStatus sift_ks_try_merge_lock_try(Relation rel, bool *got, SiftErrBuf *eb)
{
	CF_TRY(eb, *got = ConditionalLockPage(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock));
}
SiftStatus sift_ks_test_intern_gate_try(SiftErrBuf *eb) { CF_TRY(eb, SIFT_TEST_GATE(sift_test_intern_gate, 12)); }
int sift_ks_member_hash_bits(void) {
#ifdef SIFT_TESTING
	return sift_test_member_hash_bits;
#else
	return 0;
#endif
}
SiftStatus sift_ks_repalloc_try(void *ptr_v, Size bytes, void **out, SiftErrBuf *eb)
{
	CF_TRY(eb, *out = repalloc(ptr_v, bytes));
}
int64 sift_ks_limit_dict_entry(int64 def) { return sift_limit_or(dict_entry, def); }
int64 sift_ks_limit_codes(int64 def) { return sift_limit_or(key_store_codes, def); }
int sift_ks_drop_page_events(void)
{
	SiftPhaseInputs in = sift_phase_inputs();
	return sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in)
	    .value;
}
SiftStatus sift_ks_drop_file_open_try(File *fd, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		ResourceOwner saved = CurrentResourceOwner;
		PrepareTempTablespaces();
		CurrentResourceOwner = TopTransactionResourceOwner;
		*fd = OpenTemporaryFile(false);
		CurrentResourceOwner = saved;
	); }
static void ks_check_io(ssize_t transferred, Size expected, const char *action) {
	if (transferred != (ssize_t) expected)
		ereport(ERROR,
		        (errcode(ERRCODE_IO_ERROR), errmsg("could not %s index drop events: %m", action)));
}
SiftStatus sift_ks_drop_file_write_try(File fd, const uint64 *data, Size n, uint64 offset_elems, SiftErrBuf *eb)
{
	Size bytes = n * sizeof(uint64);
	off_t offset = offset_elems * sizeof(uint64);
	CF_TRY(eb, ks_check_io(FileWrite(fd, (void *) data, bytes, offset, WAIT_EVENT_BUFFILE_WRITE),
	                       bytes, "write"));
}
SiftStatus sift_ks_drop_file_read_try(File fd, uint64 *data, Size n, uint64 offset_elems, SiftErrBuf *eb)
{
	Size bytes = n * sizeof(uint64);
	off_t offset = offset_elems * sizeof(uint64);
	CF_TRY(eb,
	       ks_check_io(FileRead(fd, data, bytes, offset, WAIT_EVENT_BUFFILE_READ), bytes, "read"));
}
void sift_ks_drop_file_close(File fd) { FileClose(fd); }
bool sift_ks_top_xid_valid(void) { return TransactionIdIsValid(GetTopTransactionIdIfAny()); }
bool sift_ks_binary_upgrade(void) { return IsBinaryUpgrade; }
bool sift_ks_xact_is_end(int event) { return sift_xact_is_end((XactEvent) event); }
bool sift_ks_xact_is_pre_end(int event) { return sift_xact_is_pre_end((XactEvent) event); }
void sift_ks_register_callbacks(void) {
	sift_xact_callback(ks_layout_xact_cb, NULL);
	sift_subxact_callback(ks_drop_subxact_cb, NULL);
}
SiftStatus sift_ks_note_drop_xid_try(TransactionId *xid, SiftErrBuf *eb) { CF_TRY(eb, *xid = IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId); }
SiftStatus sift_ks_finish_drops_begin_try(SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		PushActiveSnapshot(GetTransactionSnapshot());
		sift_scope_journal_drop_unused();
	); }
SiftStatus sift_ks_finish_drops_end_try(SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		PopActiveSnapshot();
		CommandCounterIncrement();
	); }
typedef struct SiftTblSlot {
	VirtualTupleTableSlot base;
	void **owned;
	int nowned;
	int capowned;
	Relation rel;
	SiftTblGroupScan *g;
	uint32 token;
	uint32 pos;
} SiftTblSlot;
StaticAssertDecl(sizeof(SiftTblSlot) - offsetof(SiftTblSlot, owned) == 40, "SiftTblSlot tail layout must match Rust");
StaticAssertDecl(sizeof(SiftTblScan) - offsetof(SiftTblScan, ops) == 4400, "SiftTblScan tail layout must match Rust");
static const size_t f1_pg_off[12] = {
	offsetof(TableScanDescData, rs_flags), offsetof(TableScanDescData, rs_parallel), offsetof(SiftTblScan, ops), sizeof(SiftTblScan),
	offsetof(SiftTblParallel, next), offsetof(TupleTableSlot, tts_mcxt), offsetof(TupleTableSlot, tts_tid), offsetof(TupleTableSlot, tts_tableOid),
	offsetof(SiftTblSlot, owned),
#if PG_VERSION_NUM >= 180000
	offsetof(TupleDescData, compact_attrs), sizeof(CompactAttribute),
#else
	offsetof(TupleDescData, attrs), 0,
#endif
	sizeof(FormData_pg_attribute),
};
const size_t *sift_f1_pg_off(void) { return f1_pg_off; }
char *sift_tbl_compression_spec = "";
#define sift_rs_f1_slot_release ((void (*)(TupleTableSlot *sl)) sift_vtbl_f1_host_pg[83])
#define sift_rs_f1_slot_clear ((void (*)(TupleTableSlot *sl)) sift_vtbl_f1_host_pg[75])
#define sift_rs_f1_slot_getsomeattrs ((void (*)(TupleTableSlot *sl, int natts)) sift_vtbl_f1_host_pg[77])
#define sift_rs_f1_slot_getsysattr ((Datum (*)(TupleTableSlot *sl, int attnum, bool *isnull)) sift_vtbl_f1_host_pg[78])
#define sift_rs_f1_slot_is_curr ((bool (*)(TupleTableSlot *sl)) sift_vtbl_f1_host_pg[80])
#define sift_rs_f1_slot_mat ((void (*)(TupleTableSlot *sl)) sift_vtbl_f1_host_pg[81])
#define sift_rs_f1_slot_cpy ((void (*)(TupleTableSlot *dst, TupleTableSlot *src)) sift_vtbl_f1_host_pg[76])
#define sift_rs_f1_slot_htup ((HeapTuple (*)(TupleTableSlot *sl)) sift_vtbl_f1_host_pg[79])
#define sift_rs_f1_slot_mtup ((MinimalTuple (*)(TupleTableSlot *sl, uint32 extra)) sift_vtbl_f1_host_pg[82])
extern void sift_rs_f1_tbl_ins(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_ins_spec(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b, uint32 t);
extern void sift_rs_f1_tbl_multi_ins(Relation r, TupleTableSlot **sl, int n, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_finish_bulk(Relation r, SiftTamOptions o);
extern void sift_rs_f1_tbl_new_loc(Relation r, const RelFileLocator *n, char p, TransactionId *fx, MultiXactId *mm);
extern void sift_rs_f1_tbl_trunc(Relation r);
extern void sift_rs_f1_tbl_copy_data(Relation r, const RelFileLocator *n);
extern void sift_rs_f1_tbl_est_size(Relation r, int32 *aw, BlockNumber *p, double *t, double *av);
#define sift_rs_f1_index_fetch_begin ((IndexFetchTableData *(*)(Relation r)) sift_vtbl_f1_host_pg[71])
#define sift_tbl_scan_analyze_next_tuple_rs ((bool (*)(TableScanDesc scan, double *lr, double *dr, TupleTableSlot *sl)) sift_vtbl_f1_host_pg[117])
#define sift_tbl_relation_copy_for_cluster_rs ((void (*)(Relation o, Relation n, Relation oi, TransactionId ox, TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd)) sift_vtbl_f1_host_pg[116])
extern uint64 sift_f1_tbl_cache_oldest_cb(void *arg);
extern bool sift_f1_tbl_cache_evict_cb(void *arg);
extern const SiftCacheKind sift_f1_tbl_cache_kind;
extern void sift_tbl_f1_complete_spec_rs(Relation r, TupleTableSlot *sl, uint32 st, bool ok);
extern TM_Result sift_tbl_f1_tuple_delete_rs(Relation r, ItemPointer t, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, bool cp);
extern TM_Result sift_tbl_f1_tuple_update_rs(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui);
extern TM_Result sift_tbl_f1_tuple_lock_rs(Relation r, ItemPointer t, Snapshot s, TupleTableSlot *sl, CommandId c, LockTupleMode m, LockWaitPolicy wp, uint8 fl, TM_FailureData *f);
SIFT_TAM_DELETE_ADAPTER(sift_tbl_f1_tuple_delete_rs)
SIFT_TAM_UPDATE_ADAPTER(sift_tbl_f1_tuple_update_rs)
extern void *sift_rs_f1_rdr_open(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view);
extern Size sift_rs_f1_rdr_view_size(void *impl);
extern void sift_rs_f1_rdr_view_export(void *impl, void *buf);
extern void sift_rs_f1_rdr_close(void *impl);
extern void sift_rs_f1_rdr_pruned(void *impl, SiftAggGranCounts *out);
extern const SiftSrcLayout *sift_rs_f1_rdr_source_layout(const void *impl);
extern uint32 sift_rs_f1_rdr_nsb(void *impl);
extern void sift_rs_f1_rdr_begin(void *impl, uint32 lo, uint32 hi, const SiftSrcPrune *p, int np);
extern bool sift_rs_f1_rdr_next(void *impl, SiftSrcUnit *unit);
extern void sift_rs_f1_rdr_select(void *impl, const SiftFilter *keep);
extern void sift_rs_f1_rdr_live(void *impl, const SiftSrcUnit *unit, uint64 *bits);
extern void sift_rs_f1_rdr_vet(void *impl, const SiftSrcUnit *unit, uint64 *bits);
extern bool sift_rs_f1_rdr_vet_needed(void *impl, const SiftSrcUnit *unit);
extern void sift_rs_f1_rdr_tids(void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids);
extern bool sift_rs_f1_rdr_filter_types(void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known);
extern int sift_rs_f1_rdr_unit_rows(void *impl, const SiftSrcUnit *unit);
extern bool sift_rs_f1_rdr_unit_head(void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out);
extern bool sift_rs_f1_rdr_unit_agg(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg);
extern bool sift_rs_f1_rdr_unit_hist(void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h);
extern bool sift_rs_f1_rdr_unit_rollup(void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *r);
extern bool sift_rs_f1_rdr_unit_presence(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p);
extern const void *sift_rs_f1_rdr_unit_seg(void *impl, const SiftSrcUnit *unit);
extern bool sift_rs_f1_rdr_seg_hist(void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h);
static TupleTableSlotOps sift_slot_ops;
const SiftCacheKind sift_f1_tbl_cache_kind = {"table_f1_store", sift_f1_tbl_cache_oldest_cb, sift_f1_tbl_cache_evict_cb, NULL};
const TupleTableSlotOps *sift_tbl_slot_ops(void) { return &sift_slot_ops; }
static MinimalTuple slot_mtup_wrap(TupleTableSlot *sl SIFT_SLOT_COPY_EXTRA_PARAM) {
#if PG_VERSION_NUM >= 180000
	return sift_rs_f1_slot_mtup(sl, extra);
#else
	return sift_rs_f1_slot_mtup(sl, 0);
#endif
}
void sift_tbl_slot_init(void) {
	sift_slot_ops = TTSOpsVirtual;
	sift_slot_ops.base_slot_size = sizeof(SiftTblSlot);
	sift_slot_ops.release = sift_rs_f1_slot_release;
	sift_slot_ops.clear = sift_rs_f1_slot_clear;
	sift_slot_ops.getsomeattrs = sift_rs_f1_slot_getsomeattrs;
	sift_slot_ops.getsysattr = sift_rs_f1_slot_getsysattr;
	sift_slot_ops.is_current_xact_tuple = sift_rs_f1_slot_is_curr;
	sift_slot_ops.materialize = sift_rs_f1_slot_mat;
	sift_slot_ops.copyslot = sift_rs_f1_slot_cpy;
	sift_slot_ops.copy_heap_tuple = sift_rs_f1_slot_htup;
	sift_slot_ops.copy_minimal_tuple = slot_mtup_wrap;
}
static const TupleTableSlotOps *f1_slot_cbs(Relation rel pg_attribute_unused()) { return &sift_slot_ops; }
static IndexFetchTableData *f1_fetch_begin(Relation r SIFT_TAM_FLAGS_PARAM) { return sift_rs_f1_index_fetch_begin(r); }
static bool f1_ana_tup(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *lr, double *dr, TupleTableSlot *sl) { return sift_tbl_scan_analyze_next_tuple_rs(scan, lr, dr, sl); }
static void f1_cluster_wrap(Relation o, Relation n, Relation oi, bool us pg_attribute_unused(), TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd)
{
	sift_tbl_relation_copy_for_cluster_rs(o, n, oi, ox, xc, mc, nt, tv, trd);
}
void sift_tbl_f1_init(void) {
#ifdef SIFT_TESTING
	DefineCustomIntVariable("sift.table_max_segments", "Test only: the directory entries a sift_table may use.", NULL, &sift_tbl_max_segments, SIFT_DIR_POLICY_MAX, 8, SIFT_DIR_POLICY_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_vblock_floor", "Test only: the first virtual block a new write buffer of a sift_table may take.", NULL, &sift_tbl_vblock_floor, 0, 0, 1 << 30, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_init_gate", "Test only: the first write of a sift_table waits for the advisory lock of this number before it creates the tombstone segment (0 = no gate).", NULL, &sift_tbl_init_gate, 0, 0, INT_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_seal_gate", "Test only: the writer that closed a write buffer of a sift_table waits for the advisory lock of this number before it flags the pages sealed (0 = no gate).", NULL, &sift_tbl_seal_gate, 0, 0, INT_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	sift_tbl_slot_init();
	sift_tbl_f1_cost_init();
}
const TableAmRoutine sift_tbl_f1_methods = {
	.type = T_TableAmRoutine, .slot_callbacks = f1_slot_cbs, .scan_begin = sift_tbl_scan_begin, .scan_end = sift_tbl_scan_end,
	.scan_rescan = sift_tbl_scan_rescan, .scan_getnextslot = sift_tbl_scan_getnextslot, .scan_set_tidrange = sift_tbl_scan_set_tidrange,
	.scan_getnextslot_tidrange = sift_tbl_scan_getnextslot, .parallelscan_estimate = sift_tbl_parallelscan_estimate,
	.parallelscan_initialize = sift_tbl_parallelscan_initialize, .parallelscan_reinitialize = sift_tbl_parallelscan_reinitialize,
	.index_fetch_begin = f1_fetch_begin, .index_fetch_reset = sift_tbl_index_fetch_reset, .index_fetch_end = sift_tbl_index_fetch_end,
	.index_fetch_tuple = sift_tbl_index_fetch_tuple, .tuple_fetch_row_version = sift_tbl_tuple_fetch_row_version,
	.tuple_tid_valid = sift_tbl_tuple_tid_valid, .tuple_get_latest_tid = sift_tbl_tuple_get_latest_tid,
	.tuple_satisfies_snapshot = sift_tbl_tuple_satisfies_snapshot, .index_delete_tuples = sift_tbl_index_delete_tuples,
	.tuple_insert = sift_rs_f1_tbl_ins, .tuple_insert_speculative = sift_rs_f1_tbl_ins_spec,
	.tuple_complete_speculative = sift_tbl_f1_complete_spec_rs, .multi_insert = sift_rs_f1_tbl_multi_ins,
	.tuple_delete = SIFT_TAM(sift_tbl_f1_tuple_delete_rs), .tuple_update = SIFT_TAM(sift_tbl_f1_tuple_update_rs), .tuple_lock = sift_tbl_f1_tuple_lock_rs,
	.finish_bulk_insert = sift_rs_f1_tbl_finish_bulk, .relation_set_new_filelocator = sift_rs_f1_tbl_new_loc,
	.relation_nontransactional_truncate = sift_rs_f1_tbl_trunc, .relation_copy_data = sift_rs_f1_tbl_copy_data,
	.relation_copy_for_cluster = f1_cluster_wrap, .relation_vacuum = sift_tbl_relation_vacuum,
	.scan_analyze_next_block = sift_tbl_scan_analyze_next_block, .scan_analyze_next_tuple = f1_ana_tup,
	.index_build_range_scan = sift_tbl_index_build_range_scan, .index_validate_scan = sift_tbl_index_validate_scan,
	.relation_estimate_size = sift_rs_f1_tbl_est_size, SIFT_TAM_BITMAP_TUPLE(sift_tbl_scan_bitmap_next_tuple)
	.scan_sample_next_block = sift_tbl_scan_sample_next_block, .scan_sample_next_tuple = sift_tbl_scan_sample_next_tuple,
};
static bool calls_fn_c(Node *node, void *ctx) {
	bool par = ctx != NULL;
	Oid fid = InvalidOid;
	if (!node)
		return false;
	if (IsA(node, FuncExpr))
		fid = ((FuncExpr *) node)->funcid;
	else if (IsA(node, OpExpr) || IsA(node, DistinctExpr) || IsA(node, NullIfExpr)) {
		set_opfuncid((OpExpr *) node);
		fid = ((OpExpr *) node)->opfuncid;
	} else if (!par && IsA(node, ScalarArrayOpExpr)) {
		set_sa_opfuncid((ScalarArrayOpExpr *) node);
		fid = ((ScalarArrayOpExpr *) node)->opfuncid;
	}
	if (OidIsValid(fid) && (par ? func_parallel(fid) == PROPARALLEL_UNSAFE : fid >= FirstNormalObjectId))
		return true;
	return expression_tree_walker(node, calls_fn_c, ctx);
}
void sift_table_pg_buffer_page(Buffer in_buffer, Page *out_page, BlockNumber *out_block) {
	*out_block = BufferGetBlockNumber(in_buffer);
	*out_page = BufferGetPage(in_buffer);
}
void sift_table_pg_page_init(Page in_page, uint16 in_uint16, uint64 in_amount) { sift_page_init(in_page, in_uint16, in_amount); }
SiftStatus sift_table_pg_edit_begin(SiftPageEdit *pageedit, Size in_size, Buffer in_buffer, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_page_edit_begin(pageedit, in_buffer, in_size)); }
SiftStatus sift_table_pg_edit_end(Relation in_relation, SiftPageEdit *pageedit, int in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_page_edit_end(in_relation, pageedit, in_number)); }
SiftStatus sift_table_pg_edit_extra(SiftPageEdit *pageedit, Size in_size, Size in_size2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_page_edit_extra(pageedit, in_size, in_size2)); }
SiftStatus sift_table_pg_xlog_start(Relation in_relation, SiftXlog *in_xlog, SiftErrBuf *err) { SIFT_LEAF_TRY(*in_xlog = sift_xlog_start(in_relation)); }
SiftStatus sift_table_pg_xlog_register(SiftXlog *in_xlog, int in_number, Buffer in_buffer, Page *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out_value = sift_xlog_register(in_xlog, in_buffer, in_number));
}
SiftStatus sift_table_pg_xlog_finish(SiftXlog *in_xlog, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_xlog_finish(in_xlog)); }
void sift_table_pg_xlog_abort(SiftXlog *in_xlog) { sift_xlog_abort(in_xlog); }
SiftStatus sift_table_pg_create_storage(const RelFileLocator *relfilelocator, char in_kind, TransactionId *out_xmin, MultiXactId *out_oldest, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const RelFileLocator *nl = relfilelocator;
		char pers = in_kind;
		SMgrRelation sr = RelationCreateStorage(*nl, pers, true);
		if (pers == RELPERSISTENCE_UNLOGGED) {
			smgrcreate(sr, INIT_FORKNUM, false);
			log_smgrcreate(nl, INIT_FORKNUM);
		}
		smgrclose(sr);
		*out_oldest = GetOldestMultiXactId();
		*out_xmin = RecentXmin;
	); }
SiftStatus sift_table_pg_truncate(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(RelationTruncate(in_relation, 0)); }
SiftStatus sift_table_pg_copy_storage(Relation in_relation, const RelFileLocator *relfilelocator, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = in_relation;
		const RelFileLocator *nl = relfilelocator;
		SMgrRelation d = smgropen(*nl, rel->rd_backend);
		char pers = rel->rd_rel->relpersistence;
		RelationCreateStorage(*nl, pers, true);
		FlushRelationBuffers(rel);
		RelationCopyStorage(RelationGetSmgr(rel), d, MAIN_FORKNUM, pers);
		for (ForkNumber f = MAIN_FORKNUM + 1; f <= MAX_FORKNUM; f++) {
			if (smgrexists(RelationGetSmgr(rel), f)) {
				smgrcreate(d, f, false);
				if (pers == RELPERSISTENCE_PERMANENT || (pers == RELPERSISTENCE_UNLOGGED && f == INIT_FORKNUM))
					log_smgrcreate(nl, f);
				RelationCopyStorage(RelationGetSmgr(rel), d, f, pers);
			}
		}
		RelationDropStorage(rel);
		smgrclose(d);
	); }
SiftStatus sift_table_pg_estimate_size(Relation in_relation, int32 *in_int32, BlockNumber *blocknumber, double *in_double, double *in_double2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		table_block_relation_estimate_size(in_relation, in_int32, blocknumber, in_double, in_double2,
		                                   MAXALIGN(sizeof(SiftTblRec)) + sizeof(uint16),
		                                   BLCKSZ - SizeOfPageHeaderData);
	); }
SiftStatus sift_table_pg_read_next(ReadStream *readstream, bool *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Buffer buf = read_stream_next_buffer(readstream, NULL);
		if (BufferIsValid(buf))
			ReleaseBuffer(buf);
		*out_value = BufferIsValid(buf);
	); }
SiftStatus sift_table_pg_calls_function(const char *in_str, bool in_bool, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = calls_fn_c(stringToNode(in_str), in_bool ? (void *)1 : NULL)); }
SiftStatus sift_table_pg_index_restrictions(Oid in_oid, bool in_bool, int *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid ixoid = in_oid;
		if (in_bool) {
			Relation ix = index_open(ixoid, NoLock);
			bool bad = ix->rd_rel->relam != BTREE_AM_OID || RelationGetIndexExpressions(ix) ||
			           RelationGetIndexPredicate(ix);
			index_close(ix, NoLock);
			{
				*out_value = bad;
				goto done;
			}
		} {
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ixoid));
			uint64 code = HeapTupleIsValid(tup) ? (((Form_pg_index)GETSTRUCT(tup))->indisunique      ? 2
			                                       : ((Form_pg_index)GETSTRUCT(tup))->indisexclusion ? 3
			                                                                                         : 0)
			                                    : 0;
			if (HeapTupleIsValid(tup))
				ReleaseSysCache(tup);
			if (code) {
				*out_value = code;
				goto done;
			} {
				Relation idx = index_open(ixoid, AccessShareLock);
				bool bad = calls_fn_c((Node *)RelationGetIndexExpressions(idx), NULL) ||
				           calls_fn_c((Node *)RelationGetIndexPredicate(idx), NULL);
				index_close(idx, AccessShareLock);
				{
					*out_value = bad ? 4 : 0;
					goto done;
				}
			}
		}
	done:
		(void)0;
	); }
#define sift_rs_col_stamps_sql ((SiftStatus (*)(FunctionCallInfo fcinfo, SiftErrBuf *eb)) sift_vtbl_f1_host_pg[63])
SiftStatus sift_pg_f1_check_for_interrupts(void *ptr, int64 num, uint64 value, void *offs, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation	heap = ptr;
	Buffer		vmbuf = (Buffer) *out_num;
	BlockNumber blk = (BlockNumber) value;
	OffsetNumber *out = offs;
	int			nout = 0;
	CHECK_FOR_INTERRUPTS();
	if (!VM_ALL_VISIBLE(heap, blk, &vmbuf)) {
		Buffer		buf = ReadBuffer(heap, blk);
		Page		page;
		SnapshotData dirty;
		InitDirtySnapshot(dirty);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		for (OffsetNumber off = FirstOffsetNumber, mx = PageGetMaxOffsetNumber(page); off <= mx; off++) {
			ItemId		lp = PageGetItemId(page, off);
			ItemPointerData tid;
			HeapTupleData tup;
			bool		ad;
			if (!ItemIdIsUsed(lp) || (ItemIdIsNormal(lp) && HeapTupleHeaderIsHeapOnly((HeapTupleHeader) PageGetItem(page, lp))))
			continue;
			ItemPointerSet(&tid, blk, off);
			if (ItemIdIsDead(lp) || !heap_hot_search_buffer(&tid, heap, buf, &dirty, &tup, &ad, true))
			out[nout++] = off;
		}
		UnlockReleaseBuffer(buf);
	}
	*out_result = (*out_num = vmbuf, (uint64) nout));
}
SiftStatus sift_pg_f1_maint_relation_get_index_list(bool flag, void *heap, uint64 relid, void *tbls, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, List	   *l = flag ? RelationGetIndexList((Relation) heap) : find_all_inheritors((Oid) relid, NoLock, NULL);
	Oid		   *out = tbls;
	int			n = 0;
	foreach_oid(oid, l)
	if (n < (int) num)
	out[n++] = oid;
	*out_result = (uint64) n);
}
SiftStatus sift_pg_f1_object_address_set(uint64 trigger, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress obj;
	ObjectAddressSet(obj, TriggerRelationId, (Oid) trigger);
	sift_drop_object(&obj));
}
SiftStatus sift_pg_f1_search_sys_cache_exists1(uint64 oid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = SearchSysCacheExists1(RELOID, ObjectIdGetDatum((Oid) oid))); }
SiftStatus sift_pg_f1_note_drop(uint64 heapoid, SiftErrBuf *err) { CF_TRY(err, sift_xact_touch(), sift_keystore_note_drop((Oid) heapoid)); }
SiftStatus sift_pg_f1_keystore_finish_drops(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_keystore_finish_drops()); }
SiftStatus sift_pg_f1_worker_register(uint64 xid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum((TransactionId) xid))); }
SiftStatus sift_pg_f1_worker_nap(int64 nap_ms, SiftErrBuf *err) { CF_TRY(err, sift_worker_nap((int) nap_ms)); }
SiftStatus sift_pg_f1_shm_wake(int64 wake_procno, SiftErrBuf *err) { CF_TRY(err, sift_shm_wake((int) wake_procno)); }
SiftStatus sift_pg_f1_xact_lock_table_wait(uint64 value, SiftErrBuf *err) { CF_TRY(err, XactLockTableWait((TransactionId) value, NULL, NULL, XLTW_None)); }
SiftStatus sift_pg_f1_reset_latch(SiftErrBuf *err) {
	CF_TRY(err, ResetLatch(MyLatch);
	CHECK_FOR_INTERRUPTS());
}
SiftStatus sift_pg_f1_undepend(uint64 value, uint64 idx, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress trig, idxa;
	sift_undepend(TriggerRelationId, (Oid) value, DEPENDENCY_AUTO, RelationRelationId, (Oid) idx);
	ObjectAddressSet(trig, TriggerRelationId, (Oid) value);
	ObjectAddressSet(idxa, RelationRelationId, (Oid) idx);
	sift_depend(&idxa, &trig, DEPENDENCY_NORMAL));
}
SiftStatus sift_pg_f1_superuser(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = superuser()); }
SiftStatus sift_pg_f1_report(int64 elevel, int64 num, void *msg, void *ptr, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, ereport((int) elevel, (errcode((int) num), errmsg("%s", (const char *) msg),
									   ptr ? errdetail("%s", (const char *) ptr) : 0,
									   ptr2 ? errhint("%s", (const char *) ptr2) : 0)));
}
SiftStatus sift_pg_f1_report_invariant(uint64 value, SiftErrBuf *err) { CF_TRY(err, SIFT_INVARIANT(false, "segment %llu left the directory while its partitions were recorded", (unsigned long long) value)); }
void sift_pg_f1_recovery_in_progress(uint64 *out_result) { *out_result = RecoveryInProgress(); }
void sift_pg_f1_relam(void *rel, uint64 *out_result) { *out_result = ((Relation) rel)->rd_rel->relam == HEAP_TABLE_AM_OID; }
void sift_pg_f1_relpersistence(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_rel->relpersistence == RELPERSISTENCE_TEMP; }
void sift_pg_f1_indisvalid(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_index->indisvalid; }
void sift_pg_f1_index_ready(void *ptr, uint64 *out_result) { *out_result = sift_index_ready((Relation) ptr); }
void sift_pg_f1_trk_naptime_ms(uint64 *out_result) { *out_result = (uint64) (int64) sift_maintenance_naptime; }
void sift_pg_f1_is_parallel_worker(void *ptr, uint64 *out_result) {
	*out_result = (sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() &&
				   ((Relation) ptr)->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(ptr));
}
void sift_pg_f1_transaction_id_is_current_transaction_id(uint64 xid, uint64 *out_result) { *out_result = TransactionIdIsCurrentTransactionId((TransactionId) xid); }
void sift_pg_f1_quarantine_skips(void *ptr, uint64 *out_result) { *out_result = sift_quarantine_skips((Relation) ptr, SIFT_SKIP_WRITE); }
void sift_pg_f1_get_top_transaction_id_if_any(uint64 *out_result) { *out_result = GetTopTransactionIdIfAny(); }
void sift_pg_f1_get_current_statement_start_timestamp(uint64 *out_result) { *out_result = (uint64) GetCurrentStatementStartTimestamp(); }
void sift_pg_f1_xact_is_pre_end(int64 event, uint64 *out_result) { *out_result = sift_xact_is_pre_end((XactEvent) event); }
void sift_pg_f1_spin_acquire(void *lock) { SpinLockAcquire((slock_t *) lock); }
void sift_pg_f1_spin_release(void *lock) { SpinLockRelease((slock_t *) lock); }
void sift_pg_f1_worker_env(uint64 *out_result, int64 *out_num, int64 *out_num2, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4) {
	*out_result = (*out_num = MyProcPid, *out_num2 = MyProcNumber, *out_flag = IsUnderPostmaster,
				   *out_flag2 = IsParallelWorker(), *out_flag3 = sift_async_maintenance,
				   *out_flag4 = IsInParallelMode(), MyDatabaseId);
}
void sift_pg_f1_index_state(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, void **out_ptr2) {
	Relation	idx = ptr;
	*out_flag = sift_col_is_index(idx) && sift_maint_worker_options(idx) && !sift_index_quarantined(idx) && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
	*out_flag2 = idx->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(idx) && !sift_index_quarantined(idx) && sift_col_format_major(idx) == SIFT_FORMAT_MAJOR && sift_col_track_on(idx);
	*out_result = (*out_ptr2 = (void *) RelationGetRelationName(idx), idx->rd_rel->relkind);
}
void sift_pg_f1_maintenance_settings(void *ptr, int64 num5, int64 num6, uint64 *out_result, uint64 *out_value,
								uint64 *out_value2, uint64 *out_value3, int64 *out_num, int64 *out_num2,
								int64 *out_num3, int64 *out_num4, bool *out_flag, bool *out_flag2)
{
	Relation	idx = ptr;
	*out_value = sift_vacuum_rewrite_cap(), *out_value2 = sift_limit(merge_fanin, MERGE_MAX_FANIN);
	*out_value3 = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
	*out_result =
		(*out_num = sift_vacuum_rewrite_limit, *out_num2 = max_wal_size_mb,
		 *out_num3 = max_parallel_maintenance_workers,
		 *out_num4 = idx ? sift_col_options(idx)->dead_rewrite_pct : 0,
		 *out_flag = idx ? sift_col_is_index(idx) : false,
		 *out_flag2 = idx && *out_flag ? sift_col_key_cut(sift_col_rel(idx)) : false,
		 sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, num5 > 0 ? (int) num5 : 1, num6 > 0 ? (int) num6 : 1));
}
void sift_pg_f1_dvecs(void *log, void *ch, uint64 *out_result, void **out_ch, uint64 *out_value, uint64 *out_value2, uint64 *out_value3, bool *out_flag) {
	*out_ch = ch;
	SiftTombLog *l = log;
	*out_result = (*(SiftTombChan *) *out_ch = l->chan, *out_value = l->gen, *out_value2 = l->foldable, *out_value3 = l->foldable_dv, *out_flag = l->fold_due, l->dvecs);
}
void sift_pg_f1_fold_due(void *log_p, uint64 value, uint64 value2, bool due) {
	((SiftTombLog *) log_p)->foldable = value;
	((SiftTombLog *) log_p)->foldable_dv = value2;
	((SiftTombLog *) log_p)->fold_due = due;
}
void sift_pg_f1_maint_atttypid(void *ptr, uint64 *out_result) {
	Relation	idx = ptr;
	for (int i = 0; i < RelationGetDescr(idx)->natts; i++)
	if (TupleDescAttr(RelationGetDescr(idx), i)->atttypid == JSONBOID) {
		*out_result = 1;
		goto done;
	}
	*out_result = 0;
	done: ;
}
void sift_pg_f1_isnull(void *ptr) { ((FunctionCallInfo) ptr)->isnull = true; }
void sift_pg_f1_maint_requested_at(void *snap, uint64 *out_result, uint64 *out_value, uint64 *out_value2, int64 *out_num, int64 *out_num2) {
	const SiftMetaPageData *m = snap;
	*out_result = (*out_value = m->high_water, *out_value2 = m->shrink_blocked, *out_num = m->last_shrink, *out_num2 = m->maint_requested_at, 0);
}
void sift_pg_f1_parent(void *m2, void *m1) { ((SiftMemTracker *) m2)->parent = m1; }
bool sift_r3_trk_index_ready(void *index) { return sift_index_ready((Relation) index); }
PG_FUNCTION_INFO_V1(sift_col_stamps);
Datum sift_col_stamps(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_col_stamps_sql(fcinfo, &_sift_eb));
	return (Datum) 0;
}
PG_FUNCTION_INFO_V1(sift_col_track_convert);
Datum sift_col_track_convert(PG_FUNCTION_ARGS) {
	int			n = 0;
	SIFT_RS_CALL(NULL, sift_rs_col_track_convert(&n, &_sift_eb));
	PG_RETURN_INT32(n);
}
