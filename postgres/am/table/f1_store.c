#include "postgres.h"
#include "table/f1/ffi.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "access/visibilitymap.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_trigger.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/tablespace.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/pquery.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/f1/lane.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/sift.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "postgres/callbacks/am.h"
extern const TableAmRoutine *sift_tbl_routine(void);
#define sift_rs_ks_tam_fns ((void (*)(void **fns)) sift_vtbl_col_host_pg[71])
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
static TableScanDesc vs_scan_begin(Relation rel, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p, uint32 f) {
	TableScanDesc sc = palloc0(sizeof(TableScanDescData));
	*sc = (TableScanDescData){.rs_rd = rel, .rs_snapshot = s, .rs_flags = f, .rs_parallel = p};
	return sc;
}
static void vs_scan_end(TableScanDesc sc) {
	if (sc->rs_flags & SO_TEMP_SNAPSHOT)
		UnregisterSnapshot(sc->rs_snapshot);
	pfree(sc);
}
static bool vs_getnext(TableScanDesc sc, ScanDirection d, TupleTableSlot *sl) {
	ExecClearTuple(sl);
	return false;
}
static void vs_new_loc(Relation rel, const RelFileLocator *nl, char pers, TransactionId *fx, MultiXactId *mm) {
	if (!RelFileLocatorEquals(rel->rd_locator, *nl) && RelationGetNumberOfBlocks(rel) > 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" is a scope key store, managed by sift", RelationGetRelationName(rel)), errhint("Create or drop the scope indexes of its table instead.")));
	sift_tbl_routine()->relation_set_new_filelocator(rel, nl, pers, fx, mm);
}
static void vs_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) {
	*nt = *tv = *trd = 0;
	*xc = ox;
	*mc = GetOldestMultiXactId();
	FlushRelationBuffers(o);
	RelationCopyStorage(RelationGetSmgr(o), RelationGetSmgr(n), MAIN_FORKNUM, n->rd_rel->relpersistence);
}
static void vs_est(Relation r, int32 *aw, BlockNumber *p, double *t, double *av) {
	*p = RelationGetNumberOfBlocks(r);
	*t = *av = 0;
}
Datum sift_values_handler(PG_FUNCTION_ARGS) {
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
Datum sift_col_value_store_drop_unused(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_ks_drop_unused(&_sift_eb));
	PG_RETURN_VOID();
}
static uint64 ks_oldest_cb(void *ctx pg_attribute_unused()) {
	return sift_rs_ks_cache_oldest();
}
static bool ks_evict_cb(void *ctx pg_attribute_unused()) {
	return sift_rs_ks_cache_evict();
}
static const SiftCacheKind ks_runs_kind = {"col_keystore_view", ks_oldest_cb, ks_evict_cb, NULL};
static void ks_layout_xact_cb(XactEvent ev, void *a) {
	SIFT_RS_CALL(NULL, sift_rs_ks_layout_xact((int)ev, &_sift_eb));
}
static void ks_drop_subxact_cb(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *a) {
	sift_rs_ks_drop_subxact((int)ev, s, p);
}
static void ks_dir_edit_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) {
	int ns = d->nsegs;
	uint64 ng = m->next_gen;
	sift_rs_ks_dir_edit_apply(d->segs, &ns, &ng, arg);
	d->nsegs = ns;
	m->next_gen = ng;
}
static int ks_hdr_extents(Relation rel, const SiftSegEntry *e, SiftExtent *out) {
	uint32 holdoff = InterruptHoldoffCount;
	Buffer buf = ReadBuffer(rel, e->header_blk);
	int n;
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	PG_TRY();
	{
		sift_store_check_page(rel, buf, SIFT_PT_SEGHEADER, e->gen);
		SiftSegHeaderData *hdr = (SiftSegHeaderData *)SiftPageGetData(BufferGetPage(buf));
		n = Min(hdr->nextents, SIFT_MAX_EXTENTS);
		if (n > 0 && out != NULL)
			memcpy(out, hdr->extents, (Size)n * sizeof(SiftExtent));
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
void sift_ks_cache_register(void) {
	sift_cache_register(&ks_runs_kind);
}
bool sift_ks_cache_resync_commit(MemoryContext mcxt) {
	sift_cache_resync_context(mcxt);
	return sift_cache_commit();
}
void sift_ks_visit(int which) {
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
	if (k >= 0 && k < (int)lengthof(ids))
		sift_phase_visit(ids[k]);
}
SiftStatus sift_ks_open_rel_try(Oid store, LOCKMODE lock, Relation *rel_out, MemoryContext *view_cx_out, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, Relation rel = table_open(sift_rel_must_exist(store), lock);
					  if (!sift_keystore_is_store(store))
					  	ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a scope key store", RelationGetRelationName(rel))));
					  *rel_out = rel;
					  *view_cx_out = AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES);
					  );
}
SiftStatus sift_ks_close_rel_try(Relation rel, MemoryContext view_cx, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, sift_cache_delete_context(view_cx);
	table_close(rel, NoLock);
	);
}
SiftStatus sift_ks_rel_uninitialized_try(Relation rel, bool *u, SiftErrBuf *eb) {
	CF_TRY(eb, *u = sift_maint_file_is_new(rel) && RelationGetNumberOfBlocks(rel) == 0);
}
SiftStatus sift_ks_empty_dir(SiftDirSnapshot **snap, SiftSegEntry **segs, int *nsegs, uint64 *ver, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, *snap = sift_dir_alloc(0);
	*segs = (*snap)->segs;
	*nsegs = (*snap)->nsegs;
	*ver = (*snap)->version;
	);
}
SiftStatus sift_ks_seg_extents_try(Relation rel, const SiftSegEntry *e, SiftExtent *ext, int *n, SiftErrBuf *eb) {
	CF_TRY(eb, *n = ks_hdr_extents(rel, e, ext));
}
void sift_ks_cdict_info(const SiftCDict *dict, KsDictInfo *out) {
	*out = (KsDictInfo){dict->mcxt, dict->n, dict->stored_order, dict->nbytes};
}
SiftStatus sift_ks_read_run_try(Relation rel, const SiftSegEntry *e, MemoryContext view_cx, uint8 *head, uint32 *header, SiftCDict **dict, KsDictInfo *info, bool *admitted, SiftErrBuf *eb) {
	SiftStreamReader sr = {0};
	SiftStatus status = SIFT_STATUS_OK;
	SIFT_HOST_TRY(eb, status) {
		SiftExtent *ext = palloc_array(SiftExtent, SIFT_MAX_EXTENTS);
		char sh[32];
		uint32 sc[4], nc;
		Size bytes = e->bytes - 32, used;
		sift_sr_init(&sr, rel, ext, ks_hdr_extents(rel, e, ext), e->gen);
		memcpy(head, sift_sr_get(&sr, 0, 32, sh), 32);
		memcpy(header, sift_sr_get(&sr, 32, 16, (char *)sc), 16);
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
SiftStatus sift_ks_cdict_create_try(const char *name, MemoryContext *cx, SiftCDict **dict, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, *cx = sift_mem_allocset_create(CurrentMemoryContext, name);
	*dict = sift_cdict_create(*cx);
	);
}
SiftStatus sift_ks_cdict_intern_try(SiftCDict *d, const char *s, uint32 l, uint32 *c, SiftErrBuf *eb) {
	CF_TRY(eb, *c = sift_cdict_intern(d, s, l));
}
SiftStatus sift_ks_write_segment(SiftWriteTarget *wt, SiftCDict *dict, const SiftCcPolicy *pol, const uint8 *head, StringInfo out, bool bulk, uint64 gen, uint32 n, uint32 flags, uint32 *blk, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, int next = 0;
	appendBinaryStringInfo(out, (const char *)head, 32);
	dict->packperm = true;
	sift_cdict_serialize(dict, pol, DICT_LOOKUP, out);
					  if (bulk)
					  	sift_store_init_meta_ex(wt, 0, 0, 0, flags);
					  sift_wt_expect(wt, out->len + BLCKSZ);
					  SiftStreamWriter *sw = sift_sw_begin(wt, gen);
					  sift_sw_write(sw, out->data, out->len);
					  SiftExtent *ext = sift_sw_finish(sw, &next);
					  *blk = sift_wt_write_seghdr(wt, &(SiftSegHeaderData){.gen = gen, .ndocs = n}, ext, next, NULL, 0);
					  );
}
SiftStatus sift_ks_publish_segment(Relation rel, SiftExtent *rel_e, int nrel, const uint64 *old, int nold, uint64 gen, uint32 blk, uint8 fmt, uint32 n, uint32 lo, uint32 bytes, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, KsDirEditArg ed = {.neu = {.gen = gen, .header_blk = blk, .kind = SIFT_SEG_VALRUN, .format = fmt, .ndocs = n, .sum_dl = lo, .bytes = bytes}, .nold = nold};
	memcpy(ed.old, old, sizeof(ed.old));
					  sift_dir_update(rel, &(SiftDirChange){.fn = ks_dir_edit_cb, .nadd = 1, .arg = &ed, .release = rel_e, .nrelease = nrel});
					  );
}
SiftStatus sift_ks_abort_segment(SiftWriteTarget *wt, SiftErrBuf *eb) {
	CF_TRY(eb, sift_wt_abort(wt));
}
SiftStatus sift_ks_lock_extend_try(Relation rel, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, (void)GetCurrentTransactionId();
	sift_extension_lock(rel);
	);
}
int64 sift_ks_limit_dict_entry(int64 def) {
	return sift_limit_or(dict_entry, def);
}
int64 sift_ks_limit_codes(int64 def) {
	return sift_limit_or(key_store_codes, def);
}
int sift_ks_drop_page_events(void) {
	SiftPhaseInputs in = sift_phase_inputs();
	return sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in).value;
}
SiftStatus sift_ks_drop_file_open_try(File *fd, SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(
		eb, ResourceOwner volatile saved = CurrentResourceOwner;
		PrepareTempTablespaces();
		PG_TRY();
		{
			CurrentResourceOwner = TopTransactionResourceOwner;
			*fd = OpenTemporaryFile(false);
		} PG_FINALLY();
		{ CurrentResourceOwner = saved;
		} PG_END_TRY();
		);
}
static void ks_check_io(ssize_t tr, Size exp, const char *act) {
	if (tr != (ssize_t)exp)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not %s index drop events: %m", act)));
}
static SiftStatus ks_drop_file_io(File fd, void *d, Size n, uint64 off, bool write, SiftErrBuf *eb) {
	CF_TRY(eb, Size b = mul_size(n, sizeof(uint64));
	off_t pos = (off_t)mul_size((Size)off, sizeof(uint64));
		   ks_check_io(write ? FileWrite(fd, d, b, pos, WAIT_EVENT_BUFFILE_WRITE) : FileRead(fd, d, b, pos, WAIT_EVENT_BUFFILE_READ), b, write ? "write" : "read"));
}
SiftStatus sift_ks_drop_file_write_try(File fd, const uint64 *d, Size n, uint64 off, SiftErrBuf *eb) {
	return ks_drop_file_io(fd, (void *)d, n, off, true, eb);
}
SiftStatus sift_ks_drop_file_read_try(File fd, uint64 *d, Size n, uint64 off, SiftErrBuf *eb) {
	return ks_drop_file_io(fd, d, n, off, false, eb);
}
bool sift_ks_xact_is_end(int ev) {
	return sift_xact_is_end((XactEvent)ev);
}
bool sift_ks_xact_is_pre_end(int ev) {
	return sift_xact_is_pre_end((XactEvent)ev);
}
void sift_ks_register_callbacks(void) {
	sift_xact_callback(ks_layout_xact_cb, NULL);
	sift_subxact_callback(ks_drop_subxact_cb, NULL);
}
SiftStatus sift_ks_note_drop_xid_try(TransactionId *xid, SiftErrBuf *eb) {
	CF_TRY(eb, *xid = IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId);
}
SiftStatus sift_ks_finish_drops_begin_try(SiftErrBuf *eb) {
	SIFT_LEAF_TRY_ERR(eb, PushActiveSnapshot(GetTransactionSnapshot());
	sift_scope_journal_drop_unused();
	);
}
SiftStatus sift_pg_f1_check_for_interrupts(void *ptr, int64 num, uint64 value, void *offs, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(
		err, *out_num = num;
		Relation heap = ptr;
		Buffer vmbuf = (Buffer)*out_num;
		BlockNumber blk = (BlockNumber)value;
		OffsetNumber *out = offs;
		int nout = 0;
		CHECK_FOR_INTERRUPTS();
		if (!VM_ALL_VISIBLE(heap, blk, &vmbuf)) {
			Buffer buf = ReadBuffer(heap, blk);
			SnapshotData dirty;
			InitDirtySnapshot(dirty);
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			Page page = BufferGetPage(buf);
			for (OffsetNumber off = FirstOffsetNumber, mx = PageGetMaxOffsetNumber(page); off <= mx; off++) {
				ItemId lp = PageGetItemId(page, off);
				ItemPointerData tid;
				HeapTupleData tup;
				bool ad;
				if (!ItemIdIsUsed(lp) || (ItemIdIsNormal(lp) && HeapTupleHeaderIsHeapOnly((HeapTupleHeader)PageGetItem(page, lp))))
					continue;
				ItemPointerSet(&tid, blk, off);
				if (ItemIdIsDead(lp) || !heap_hot_search_buffer(&tid, heap, buf, &dirty, &tup, &ad, true))
					out[nout++] = off;
			}
			UnlockReleaseBuffer(buf);
		} *out_result = (*out_num = vmbuf, (uint64)nout));
}
SiftStatus sift_pg_f1_maint_relation_get_index_list(bool flag, void *heap, uint64 relid, void *tbls, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, List *l = flag ? RelationGetIndexList((Relation)heap) : find_all_inheritors((Oid)relid, NoLock, NULL);
	Oid *out = tbls;
	int n = 0;
	foreach_oid(oid, l) if (n < (int)num) out[n++] = oid;
		   *out_result = (uint64)n);
}
SiftStatus sift_pg_f1_object_address_set(uint64 trigger, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress obj;
	ObjectAddressSet(obj, TriggerRelationId, (Oid)trigger);
	sift_drop_object(&obj));
}
SiftStatus sift_pg_f1_note_drop(uint64 heapoid, SiftErrBuf *err) {
	CF_TRY(err, sift_xact_touch(), sift_keystore_note_drop((Oid)heapoid));
}
SiftStatus sift_pg_f1_keystore_finish_drops(uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_keystore_finish_drops());
}
SiftStatus sift_pg_f1_worker_register(uint64 xid, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum((TransactionId)xid)));
}
SiftStatus sift_pg_f1_worker_nap(int64 nap_ms, SiftErrBuf *err) {
	CF_TRY(err, sift_worker_nap((int)nap_ms));
}
SiftStatus sift_pg_f1_shm_wake(int64 p, SiftErrBuf *err) {
	CF_TRY(err, sift_shm_wake((int)p));
}
SiftStatus sift_pg_f1_undepend(uint64 v, uint64 idx, SiftErrBuf *err) {
	CF_TRY(err, ObjectAddress trig, idxa;
	sift_undepend(TriggerRelationId, (Oid)v, DEPENDENCY_AUTO, RelationRelationId, (Oid)idx);
	ObjectAddressSet(trig, TriggerRelationId, (Oid)v);
		   ObjectAddressSet(idxa, RelationRelationId, (Oid)idx);
		   sift_depend(&idxa, &trig, DEPENDENCY_NORMAL));
}
SiftStatus sift_pg_f1_report_invariant(uint64 v, SiftErrBuf *err) {
	CF_TRY(err, SIFT_INVARIANT(false, "segment %llu left the directory while its partitions were recorded", (unsigned long long)v));
}
void sift_pg_f1_trk_naptime_ms(uint64 *out) {
	*out = (uint64)(int64)sift_maintenance_naptime;
}
void sift_pg_f1_is_parallel_worker(void *ptr, uint64 *out) {
	*out = (sift_async_maintenance && IsUnderPostmaster && !IsParallelWorker() && !RecoveryInProgress() && ((Relation)ptr)->rd_rel->relpersistence != RELPERSISTENCE_TEMP && sift_col_track_on(ptr));
}
void sift_pg_f1_quarantine_skips(void *ptr, uint64 *out) {
	*out = sift_quarantine_skips((Relation)ptr, SIFT_SKIP_WRITE);
}
void sift_pg_f1_xact_is_pre_end(int64 ev, uint64 *out) {
	*out = sift_xact_is_pre_end((XactEvent)ev);
}
void sift_pg_f1_spin_acquire(void *lock) {
	SpinLockAcquire((slock_t *)lock);
}
void sift_pg_f1_spin_release(void *lock) {
	SpinLockRelease((slock_t *)lock);
}
void sift_pg_f1_worker_env(uint64 *out, int64 *n, int64 *n2, bool *f1, bool *f2, bool *f3, bool *f4) {
	*out = (*n = MyProcPid, *n2 = MyProcNumber, *f1 = IsUnderPostmaster, *f2 = IsParallelWorker(), *f3 = sift_async_maintenance, *f4 = IsInParallelMode(), MyDatabaseId);
}
void sift_pg_f1_index_state(void *ptr, uint64 *out, bool *f1, bool *f2, void **p2) {
	Relation idx = ptr;
	*f1 = sift_col_is_index(idx) && sift_maint_worker_options(idx) && !sift_index_quarantined(idx) && sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR;
	*f2 = idx->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(idx) && !sift_index_quarantined(idx) && sift_col_format_major(idx) == SIFT_FORMAT_MAJOR && sift_col_track_on(idx);
	*out = (*p2 = (void *)RelationGetRelationName(idx), idx->rd_rel->relkind);
}
void sift_pg_f1_maintenance_settings(void *ptr, int64 n5, int64 n6, uint64 *out, uint64 *v1, uint64 *v2, uint64 *v3, int64 *n1, int64 *n2, int64 *n3, int64 *n4, bool *f1, bool *f2) {
	Relation idx = ptr;
	*v1 = sift_vacuum_rewrite_cap(), *v2 = sift_limit(merge_fanin, MERGE_MAX_FANIN), *v3 = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
	*out = (*n1 = sift_vacuum_rewrite_limit, *n2 = max_wal_size_mb, *n3 = max_parallel_maintenance_workers, *n4 = idx ? sift_col_options(idx)->dead_rewrite_pct : 0, *f1 = idx ? sift_col_is_index(idx) : false,
			*f2 = idx && *f1 ? sift_col_key_cut(sift_col_rel(idx)) : false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, n5 > 0 ? (int)n5 : 1, n6 > 0 ? (int)n6 : 1));
}
void sift_pg_f1_maint_requested_at(void *snap, uint64 *out, uint64 *v1, uint64 *v2, int64 *n1, int64 *n2) {
	const SiftMetaPageData *m = snap;
	*out = (*v1 = m->high_water, *v2 = m->shrink_blocked, *n1 = m->last_shrink, *n2 = m->maint_requested_at, 0);
}
void sift_pg_f1_parent(void *m2, void *m1) {
	((SiftMemTracker *)m2)->parent = m1;
}
bool sift_r3_trk_index_ready(void *index) {
	return sift_index_ready((Relation)index);
}
SiftStatus sift_table_pg_worker_nap(int n, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_worker_nap(n));
}
SiftStatus sift_table_pg_flush_reads(Relation r, SiftMetaPageData *m, SiftMetaReads *mr, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_scans_note(r, m);
	sift_reads_flush(r, NULL, NULL, mr);
	);
}
SiftStatus sift_table_pg_count_scan(Relation r, SiftErrBuf *err) {
	SIFT_LEAF_TRY(pgstat_count_heap_scan(r));
}
SiftStatus sift_table_pg_vacuum_deferred(uint64 a, int n, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_vacuum_say_deferred(n, a));
}
SiftStatus sift_table_pg_tomb_entries(Relation r, const SiftDirSnapshot *d, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out = sift_tomb_entries(r, d));
}
SiftStatus sift_table_pg_dir_copy(const SiftDirSnapshot *s, SiftDirSnapshot **out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out = sift_dir_copy(s));
}
SiftStatus sift_table_pg_dir_update(Relation r, const SiftDirChange *c, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_dir_update(r, c));
}
SiftStatus sift_table_pg_phase_wait(int n, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_test_phase_wait_id((SiftTestPhase)n);
#endif
	);
}
SiftStatus sift_table_pg_test_gate(int n, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_tbl_gate(n);
#endif
	);
}
SiftStatus sift_table_pg_missing_relation(Oid oid, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_rel_missing(oid));
}
void sift_table_pg_maint_unlock(Relation r) {
	sift_maint_unlock(r);
}
SiftStatus sift_table_pg_check_inspect(Oid oid, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_check_inspect(oid));
}
SiftStatus sift_table_pg_batch_add(SiftColBatch *b, const SiftColRow *r, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_cbatch_add(b, r));
}
SiftStatus sift_table_pg_batch_version(SiftColBatch *b, const SiftColRow *r, TransactionId x, CommandId c, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_cbatch_add_ver(b, r, x, c));
}
SiftStatus sift_table_pg_batch_create(MemoryContext p, const SiftColSchema *s, SiftColBatch **out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out = sift_cbatch_create(p, s));
}
SIFT_PG_LEAF(sift_root_pg_column, (int32 arg_i320, void **arg_p1, int32 *arg_i322, void **arg_p0, void **arg_p2, int32 arg_i323, int32 arg_i324, uint32 *arg_u320, uint64 *arg_u640, uint64 *arg_u641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0 || k == 1) {
		SiftColRel *rel = (*arg_p1);
		if (k == 0) {
			rel->f1 = palloc0(sizeof(SiftColF1Rel));
			(*arg_i322) = sift_conn_leaves((*arg_p0), (*arg_p2), arg_i323, arg_i324, rel->f1->conn_found, &rel->f1->nconn);
		} else {
			rel->f1->policy = palloc_array(SiftCcPolicy, rel->schema->ncols);
			sift_col_parse_compression((*arg_p0), (*arg_p2), rel->schema->ncols, rel->f1->policy);
		}
	} else if (k == 3) {
		const char *p = (*arg_p0);
		(*arg_p1) = sift_ident_take(&p, ",");
		(*arg_p0) = (void *)p;
	} else if (k == 4 || k == 5)
		(k == 4 ? (sift_col_alter_reconcile((*arg_p0)), sift_list_lookup_format1((*arg_p0))) : sift_conn_route_check_parents((*arg_p0), (*arg_p1), SIFT_FORMAT_MAJOR));
	else if (k == 6) {
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
		*m = *sift_col_index_defs((*arg_p0));
		m->cols = sift_col_rel_private((*arg_p0), CurrentMemoryContext)->meta.cols;
		(*arg_p1) = m;
		(*arg_p2) = &m->stats;
		(*arg_u320) = m->heapoid;
	} else if (k == 7) {
		SiftColIndexStats *ms = (*arg_p2);
		BlockNumber rp = RelationGetNumberOfBlocks((*arg_p0)), vis = 0, cln = 0;
		ms->heap_pages = rp;
		sift_vis_count((*arg_p0), rp, &vis, &cln);
		ms->allvisible_frac = rp > 0 ? (double)vis / rp : 0;
		ms->clean_frac = rp > 0 ? (double)cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
	} else
		sift_cwbuf_summary((*arg_p0), (*arg_p1), &(*arg_u640), &(*arg_u641));
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_command, (int32 arg_i320, uint32 *arg_u320, bool *arg_b0, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
		(*arg_u320) = GetCurrentCommandId(true);
	else if (k == 1)
		(*arg_u320) = GetCurrentTransactionId();
	else if (k == 2)
		(*arg_u320) = GetCurrentSubTransactionId();
	else if (k == 3)
		(*arg_u320) = ReadNextTransactionId();
	else if (k == 4)
		(*arg_u320) = GetOldestNonRemovableTransactionId(NULL);
	else
		(*arg_b0) = TransactionIdIsCurrentTransactionId((*arg_u320));
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_query, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4, bool *arg_b0, bool *arg_b1, uint32 *arg_u320, int32 *arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0) {
		QueryDesc *qd = arg_p0;
		PlannedStmt *ps = qd->plannedstmt;
		(*arg_p1) = qd->estate;
		(*arg_p2) = ps->planTree;
		(*arg_p3) = ps->subplans;
		(*arg_p4) = ps;
		(*arg_b0) = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
		(*arg_b1) = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	} else if (k == 1) {
		ModifyTable *mt = (arg_p0 != NULL && IsA(arg_p0, ModifyTable)) ? (ModifyTable *)arg_p0 : NULL;
		(*arg_b0) = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
		(*arg_b1) = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
		(*arg_u320) = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *)(*arg_p1))->rtable)->relid : InvalidOid;
	} else if (k == 2) {
		PlannedStmt *ps = arg_p0;
		int n = sift_result_rel_count(ps), i = 0;
		Oid *arr = n > 0 ? palloc_array(Oid, n) : NULL;
		if (n > 0)
			sift_result_rel_collect(ps, arr, i);
		(*arg_p1) = arr;
		(*arg_i322) = n;
	} else if (k == 3) {
		(*arg_b0) = IsTransactionState() && ActivePortal != NULL;
		(*arg_b1) = (*arg_b0) && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
		(*arg_u320) = InvalidOid;
		if ((*arg_b1)) {
			PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
			if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *)ps->utilityStmt)->is_from)
				(*arg_u320) = RangeVarGetRelid(((CopyStmt *)ps->utilityStmt)->relation, NoLock, true);
		}
	} else {
		Relation tr = NULL;
		SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, (*arg_u320), &tr);
		HeapTuple tp;
		bool found = false;
		while (!found && HeapTupleIsValid(tp = systable_getnext(sc))) {
			int16 t = ((Form_pg_trigger)GETSTRUCT(tp))->tgtype;
			found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
		}
		systable_endscan(sc);
		table_close(tr, AccessShareLock);
		(*arg_b0) = found;
	}
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_owner,
			 (int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, bool *arg_b0, bool arg_b1, uint64 arg_u640, void **arg_p2, void **arg_p3, void **arg_p4, int32 arg_i322, int64 arg_i641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	ResourceOwner saved = CurrentResourceOwner;
	if (arg_p0 != NULL)
		CurrentResourceOwner = arg_p0;
	PG_TRY();
	{
		if (k == 0)
			(*arg_p1) = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
		else if (k == 1)
			tuplesort_putdatum((*arg_p1), Int64GetDatum((*arg_i640)), false);
		else if (k == 2)
			((*arg_b0) ? tuplesort_rescan : arg_b1 ? tuplesort_end : tuplesort_performsort)((*arg_p1));
		else if (k == 3) {
			Datum d = 0;
			bool isn = false;
			(*arg_b0) = tuplesort_getdatum((*arg_p1), true, false, &d, &isn, NULL);
			(*arg_i640) = DatumGetInt64(d);
		} else if (k == 4) {
			AttrNumber att[] = {1, 2, 3};
			Oid ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator}, coll[] = {InvalidOid, InvalidOid, InvalidOid}, tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
			bool nf[] = {false, false, false};
			TupleDesc desc = CreateTemplateTupleDesc(4);
			bytea *img = palloc(VARHDRSZ + (Size)arg_u640);
			for (int i = 0; i < 4; i++)
				TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
			sift_tupdesc_finalize(desc);
			SET_VARSIZE(img, VARHDRSZ + (Size)arg_u640);
			(*arg_p2) = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
			(*arg_p3) = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
			(*arg_p4) = img;
			(*arg_p1) = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, (*arg_b0) ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
		} else if (k == 5) {
			TupleTableSlot *put = (*arg_p2);
			if (arg_u640 > 0 && (*arg_p4) != NULL)
				memcpy(VARDATA((bytea *)(*arg_p3)), (*arg_p4), (Size)arg_u640);
			ExecClearTuple(put);
			put->tts_values[0] = Int64GetDatum((*arg_i640));
			put->tts_values[1] = Int32GetDatum(arg_i322);
			put->tts_values[2] = Int64GetDatum(arg_i641);
			put->tts_values[3] = PointerGetDatum((*arg_p3));
			memset(put->tts_isnull, false, 4);
			ExecStoreVirtualTuple(put);
			tuplesort_puttupleslot((*arg_p1), put);
		} else {
			bool isn = false;
			(*arg_b0) = tuplesort_gettupleslot((*arg_p1), true, false, (*arg_p2), NULL);
			if ((*arg_b0) && arg_u640 > 0 && (*arg_p3) != NULL)
				memcpy((*arg_p3), VARDATA_ANY(DatumGetByteaPP(slot_getattr((*arg_p2), 4, &isn))), (Size)arg_u640);
		}
	}
	PG_FINALLY();
	{
		CurrentResourceOwner = saved;
	}
	PG_END_TRY();
}
SIFT_PG_END
static bool calls_fn_c(Node *node, void *ctx) {
	bool par = ctx != NULL;
	Oid fid = InvalidOid;
	if (!node)
		return false;
	if (IsA(node, FuncExpr))
		fid = ((FuncExpr *)node)->funcid;
	else if (IsA(node, OpExpr) || IsA(node, DistinctExpr) || IsA(node, NullIfExpr)) {
		set_opfuncid((OpExpr *)node);
		fid = ((OpExpr *)node)->opfuncid;
	} else if (!par && IsA(node, ScalarArrayOpExpr)) {
		set_sa_opfuncid((ScalarArrayOpExpr *)node);
		fid = ((ScalarArrayOpExpr *)node)->opfuncid;
	}
	if (OidIsValid(fid) && (par ? func_parallel(fid) == PROPARALLEL_UNSAFE : fid >= FirstNormalObjectId))
		return true;
	return expression_tree_walker(node, calls_fn_c, ctx);
}
void sift_table_pg_page_init(Page in_page, uint16 in_uint16, uint64 in_amount) {
	sift_page_init(in_page, in_uint16, in_amount);
}
SiftStatus sift_table_pg_edit_begin(SiftPageEdit *pageedit, Size in_size, Buffer in_buffer, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_page_edit_begin(pageedit, in_buffer, in_size));
}
SiftStatus sift_table_pg_edit_extra(SiftPageEdit *pageedit, Size in_size, Size in_size2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_page_edit_extra(pageedit, in_size, in_size2));
}
SiftStatus sift_table_pg_xlog_start(Relation in_relation, SiftXlog *in_xlog, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*in_xlog = sift_xlog_start(in_relation));
}
SiftStatus sift_table_pg_xlog_register(SiftXlog *in_xlog, int in_number, Buffer in_buffer, Page *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = sift_xlog_register(in_xlog, in_buffer, in_number));
}
SiftStatus sift_table_pg_xlog_finish(SiftXlog *in_xlog, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_xlog_finish(in_xlog));
}
SiftStatus sift_table_pg_create_storage(const RelFileLocator *nl, char pers, TransactionId *out_xmin, MultiXactId *out_oldest, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SMgrRelation sr = RelationCreateStorage(*nl, pers, true); if (pers == RELPERSISTENCE_UNLOGGED) {
		smgrcreate(sr, INIT_FORKNUM, false);
		log_smgrcreate(nl, INIT_FORKNUM);
	} smgrclose(sr);
				  *out_oldest = GetOldestMultiXactId();
				  *out_xmin = RecentXmin;
				  );
}
SiftStatus sift_table_pg_copy_storage(Relation rel, const RelFileLocator *nl, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SMgrRelation d = smgropen(*nl, rel->rd_backend);
	char pers = rel->rd_rel->relpersistence;
	RelationCreateStorage(*nl, pers, true);
	FlushRelationBuffers(rel);
				  RelationCopyStorage(RelationGetSmgr(rel), d, MAIN_FORKNUM, pers); for (ForkNumber f = MAIN_FORKNUM + 1; f <= MAX_FORKNUM; f++) if (smgrexists(RelationGetSmgr(rel), f)) {
					  smgrcreate(d, f, false);
					  if (pers == RELPERSISTENCE_PERMANENT || (pers == RELPERSISTENCE_UNLOGGED && f == INIT_FORKNUM))
						  log_smgrcreate(nl, f);
					  RelationCopyStorage(RelationGetSmgr(rel), d, f, pers);
				  } RelationDropStorage(rel);
				  smgrclose(d);
				  );
}
SiftStatus sift_table_pg_estimate_size(Relation r, int32 *w, BlockNumber *b, double *d1, double *d2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(table_block_relation_estimate_size(r, w, b, d1, d2, MAXALIGN(sizeof(SiftTblRec)) + sizeof(uint16), BLCKSZ - SizeOfPageHeaderData);
	);
}
SiftStatus sift_table_pg_read_next(ReadStream *rs, bool *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(Buffer buf = read_stream_next_buffer(rs, NULL);
	if (BufferIsValid(buf))
		ReleaseBuffer(buf);
	*out = BufferIsValid(buf);
	);
}
SiftStatus sift_table_pg_calls_function(const char *s, bool b, bool *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out = calls_fn_c(stringToNode(s), b ? (void *)1 : NULL));
}
SiftStatus sift_table_pg_index_restrictions(Oid ixoid, bool in_bool, int *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		if (in_bool) {
			Relation ix = index_open(ixoid, NoLock);
			*out_value = ix->rd_rel->relam != BTREE_AM_OID || RelationGetIndexExpressions(ix) || RelationGetIndexPredicate(ix);
			index_close(ix, NoLock);
		} else {
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ixoid));
			uint64 code = HeapTupleIsValid(tup) ? (((Form_pg_index)GETSTRUCT(tup))->indisunique ? 2 : ((Form_pg_index)GETSTRUCT(tup))->indisexclusion ? 3 : 0) : 0;
			if (HeapTupleIsValid(tup))
				ReleaseSysCache(tup);
			if (code)
				*out_value = code;
			else {
				Relation idx = index_open(ixoid, AccessShareLock);
				bool bad = calls_fn_c((Node *)RelationGetIndexExpressions(idx), NULL) || calls_fn_c((Node *)RelationGetIndexPredicate(idx), NULL);
				index_close(idx, AccessShareLock);
				*out_value = bad ? 4 : 0;
			}
		});
}
