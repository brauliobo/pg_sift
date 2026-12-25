#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/col_ks.c - PostgreSQL TableAmRoutine, host hooks, and trampolines for sift-keystore.
 */
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "core/bounds.h"
#include "access/multixact.h"
#include "catalog/dependency.h"
#include "catalog/heap.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "catalog/pg_depend.h"
#include "catalog/storage.h"
#include "commands/comment.h"
#include "commands/matview.h"
#include "commands/tablecmds.h"
#include "commands/tablespace.h"
#include "lib/stringinfo.h"
#include "parser/analyze.h"
#include "parser/parser.h"
#include "rewrite/rewriteDefine.h"
#include "storage/fd.h"
#include "storage/smgr.h"
#include "utils/resowner.h"
#include "utils/wait_event.h"
#include "col/api/journal.h"
#include "col/codec/codec.h"
#include "col/f1/enc/enc.h"
#include "col/f1/seg/int.h"
#include "col/keystore/keystore.h"
#include "core/damage.h"
#include "core/depend.h"
#include "core/extlock.h"
#include "core/f1/store/store.h"
#include "core/maint/maint.h"
#include "core/test_phase.h"
#include "table/f1/table.h"
#define KEYSTORE_LOCK_CLASS 0x5D1C
#define KEYSTORE_COMMENT \
	"Scope key store of column \"%s\" of table \"%s\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. " \
	"It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: " \
	"it goes with the last index that uses it, or with the table."
extern const TableAmRoutine *sift_tbl_routine(void);
typedef struct KsDictInfo {
	MemoryContext mcxt;
	uint32 n;
	bool stored_order;
	Size nbytes;
} KsDictInfo;
typedef struct KsDirSnapView {
	SiftDirSnapshot *snap;
	const SiftSegEntry *segs;
	int nsegs;
	uint32 version;
} KsDirSnapView;
typedef struct KsDirEditArg {
	SiftSegEntry neu;
	uint64 old[4];
	int nold;
} KsDirEditArg;
PG_FUNCTION_INFO_V1(sift_values_handler);
PG_FUNCTION_INFO_V1(sift_col_value_store_drop_unused);
static void vs_refuse(Relation rel) {
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" is a scope key store, managed by sift", RelationGetRelationName(rel)), errhint("Create or drop the scope indexes of its table instead.")));
}
static TableScanDesc vs_scan_begin(Relation rel, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p, uint32 f) {
	TableScanDesc sc = palloc0(sizeof(TableScanDescData));
	sc->rs_rd = rel;
	sc->rs_snapshot = s;
	sc->rs_flags = f;
	sc->rs_parallel = p;
	return sc;
}
static void vs_scan_end(TableScanDesc sc) {
	if (sc->rs_flags & SO_TEMP_SNAPSHOT)
		UnregisterSnapshot(sc->rs_snapshot);
	pfree(sc);
}
static void vs_scan_rescan(TableScanDesc sc, struct ScanKeyData *k, bool sp, bool as, bool ay, bool ap) {}
static bool vs_scan_getnextslot(TableScanDesc sc, ScanDirection d, TupleTableSlot *sl) {
	ExecClearTuple(sl);
	return false;
}
static void vs_scan_set_tidrange(TableScanDesc sc, ItemPointer mi, ItemPointer ma) {}
static bool vs_scan_analyze_nb(TableScanDesc sc, ReadStream *st) { return false; }
static bool vs_scan_analyze_nt(TableScanDesc sc, SIFT_TAM_ANALYZE_XMIN double *l, double *d, TupleTableSlot *sl) { return false; }
static bool vs_scan_sample_nb(TableScanDesc sc, struct SampleScanState *st) { return false; }
static bool vs_scan_sample_nt(TableScanDesc sc, struct SampleScanState *st, TupleTableSlot *sl) { return false; }
#if PG_VERSION_NUM >= 180000
static bool vs_scan_bm_nt(TableScanDesc sc, TupleTableSlot *sl, bool *r, uint64 *lp, uint64 *ep) { return false; }
#else
static bool vs_scan_bm_nb(TableScanDesc sc, TBMIterateResult *t) { return false; }
static bool vs_scan_bm_nt(TableScanDesc sc, TBMIterateResult *t, TupleTableSlot *sl) { return false; }
#endif
static void vs_ins(Relation r, TupleTableSlot *s, CommandId c, SiftTamOptions o, struct BulkInsertStateData *b) { vs_refuse(r); }
static void vs_ins_spec(Relation r, TupleTableSlot *s, CommandId c, SiftTamOptions o, struct BulkInsertStateData *b, uint32 t) { vs_refuse(r); }
static void vs_comp_spec(Relation r, TupleTableSlot *s, uint32 t, bool ok) { vs_refuse(r); }
static void vs_multi_ins(Relation r, TupleTableSlot **s, int n, CommandId c, SiftTamOptions o, struct BulkInsertStateData *b) { vs_refuse(r); }
static void vs_trunc(Relation r) { vs_refuse(r); }
static double vs_idx_build(Relation t, Relation i, struct IndexInfo *ii, bool as, bool av, bool pr, BlockNumber sb, BlockNumber nb, IndexBuildCallback cb, void *cs, TableScanDesc sc) {
	vs_refuse(t);
	return 0;
}
static void vs_idx_val(Relation t, Relation i, struct IndexInfo *ii, Snapshot s, struct ValidateIndexState *st) { vs_refuse(t); }
static void vs_vac(Relation r, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy b) {}
static void vs_new_loc(Relation rel, const RelFileLocator *nl, char pers, TransactionId *fx, MultiXactId *mm) {
	if (!RelFileLocatorEquals(rel->rd_locator, *nl) && RelationGetNumberOfBlocks(rel) > 0)
		vs_refuse(rel);
	sift_tbl_routine()->relation_set_new_filelocator(rel, nl, pers, fx, mm);
}
static void vs_copy_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) {
	*nt = *tv = *trd = 0;
	*xc = ox;
	*mc = GetOldestMultiXactId();
	FlushRelationBuffers(o);
	RelationCopyStorage(RelationGetSmgr(o), RelationGetSmgr(n), MAIN_FORKNUM, n->rd_rel->relpersistence);
}
static void vs_est_size(Relation r, int32 *aw, BlockNumber *p, double *t, double *av) {
	*p = RelationGetNumberOfBlocks(r);
	*t = 0;
	*av = 0;
}
static TableAmRoutine vs_methods;
Datum sift_values_handler(PG_FUNCTION_ARGS) {
	if (vs_methods.type != T_TableAmRoutine) {
		vs_methods = *sift_tbl_routine();
		vs_methods.scan_begin = vs_scan_begin;
		vs_methods.scan_end = vs_scan_end;
		vs_methods.scan_rescan = vs_scan_rescan;
		vs_methods.scan_getnextslot = vs_scan_getnextslot;
		vs_methods.scan_set_tidrange = vs_scan_set_tidrange;
		vs_methods.scan_getnextslot_tidrange = vs_scan_getnextslot;
		vs_methods.parallelscan_estimate = table_block_parallelscan_estimate;
		vs_methods.parallelscan_initialize = table_block_parallelscan_initialize;
		vs_methods.parallelscan_reinitialize = table_block_parallelscan_reinitialize;
		vs_methods.scan_analyze_next_block = vs_scan_analyze_nb;
		vs_methods.scan_analyze_next_tuple = vs_scan_analyze_nt;
		vs_methods.scan_sample_next_block = vs_scan_sample_nb;
		vs_methods.scan_sample_next_tuple = vs_scan_sample_nt;
#if PG_VERSION_NUM < 180000
		vs_methods.scan_bitmap_next_block = vs_scan_bm_nb;
#endif
		vs_methods.scan_bitmap_next_tuple = vs_scan_bm_nt;
		vs_methods.tuple_insert = vs_ins;
		vs_methods.tuple_insert_speculative = vs_ins_spec;
		vs_methods.tuple_complete_speculative = vs_comp_spec;
		vs_methods.multi_insert = vs_multi_ins;
		vs_methods.relation_nontransactional_truncate = vs_trunc;
		vs_methods.index_build_range_scan = vs_idx_build;
		vs_methods.index_validate_scan = vs_idx_val;
		vs_methods.relation_set_new_filelocator = vs_new_loc;
		vs_methods.relation_vacuum = vs_vac;
		vs_methods.relation_copy_for_cluster = vs_copy_cluster;
		vs_methods.relation_estimate_size = vs_est_size;
	}
	PG_RETURN_POINTER(&vs_methods);
}
static uint64 ks_cache_oldest_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_oldest(); }
static bool ks_cache_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_evict(); }
static const SiftCacheKind ks_runs_kind = {"col_keystore_view", ks_cache_oldest_cb, ks_cache_evict_cb, NULL};
void sift_ks_cache_register(void) { sift_cache_register(&ks_runs_kind); }
bool sift_ks_cache_resync_commit(MemoryContext mcxt) {
	sift_cache_resync_context(mcxt);
	return sift_cache_commit();
}
void sift_ks_visit(int which) {
	switch (which) {
	case 0:
		sift_phase_visit(sift_resource_id(col_keystore_lookup, kview_put_visits, count));
		break;
	case 1:
		sift_phase_visit(sift_resource_id(col_keystore_lookup, refresh_runs_visits, count));
		break;
	case 2:
		sift_phase_visit(sift_resource_id(col_keystore_lookup, merge_current_visits, count));
		break;
	case 3:
		sift_phase_visit(sift_resource_id(col_keystore_lookup, merge_runs_visits, count));
		break;
	case 4:
		sift_phase_visit(sift_resource_id(col_keystore_lookup, keystore_word_codes_visits, count));
		break;
	case 10:
		sift_phase_visit(sift_resource_id(col_index_retire, write_page_visits, count));
		break;
	case 11:
		sift_phase_visit(sift_resource_id(col_index_retire, read_page_visits, count));
		break;
	case 12:
		sift_phase_visit(sift_resource_id(col_index_retire, merge_pair_visits, count));
		break;
	case 13:
		sift_phase_visit(sift_resource_id(col_index_retire, merge_drops_visits, count));
		break;
	case 14:
		sift_phase_visit(sift_resource_id(col_index_retire, clean_heaps_visits, count));
		break;
	case 15:
		sift_phase_visit(sift_resource_id(col_index_retire, new_drops_visits, count));
		break;
	}
}
static void ks_dir_edit_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	int nsegs = dir->nsegs;
	uint64 next_gen = meta->next_gen;
	sift_rs_ks_dir_edit_apply(dir->segs, &nsegs, &next_gen, arg);
	dir->nsegs = nsegs;
	meta->next_gen = next_gen;
}
SiftStatus sift_ks_open_rel_try(Oid store, LOCKMODE lock, Relation *rel_out, MemoryContext *view_cx_out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation rel = table_open(sift_rel_must_exist(store), lock);
		if (!sift_keystore_is_store(store))
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a scope key store", RelationGetRelationName(rel))));
		*rel_out = rel;
		*view_cx_out = AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES);
	);
}
SiftStatus sift_ks_own_view(MemoryContext cx, void *ptr, void (*drop_fn)(void *), SiftErrBuf *err) {
	CF_TRY(err, (void) sift_rs_own(cx, ptr, drop_fn));
}
SiftStatus sift_ks_close_rel_try(Relation rel, MemoryContext view_cx, SiftErrBuf *err) {
	CF_TRY(err,
		sift_cache_delete_context(view_cx);
		table_close(rel, NoLock);
	);
}
void sift_ks_rel_info(Relation rel, Oid *oid_out, RelFileNumber *file_out, char *name_buf, size_t name_cap) {
	*oid_out = RelationGetRelid(rel);
	*file_out = rel->rd_locator.relNumber;
	if (name_cap > 0)
		strlcpy(name_buf, RelationGetRelationName(rel), name_cap);
}
SiftStatus sift_ks_rel_uninitialized_try(Relation rel, bool *out_uninit, SiftErrBuf *err) {
	CF_TRY(err, *out_uninit = sift_maint_file_is_new(rel) && RelationGetNumberOfBlocks(rel) == 0);
}
SiftStatus sift_ks_finish_layout_try(Relation rel, SiftErrBuf *err) {
	CF_TRY(err, sift_keystore_finish_layout(rel));
}
SiftStatus sift_ks_dir_read_try(Relation rel, bool empty, KsDirSnapView *out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *snap = empty ? sift_dir_alloc(0) : sift_dir_read(rel);
		*out = (KsDirSnapView) {snap, snap->segs, snap->nsegs, snap->version};
	);
}
void sift_ks_dir_free(SiftDirSnapshot *snap) { if (snap) sift_dir_free(snap); }
static int ks_read_hdr_extents(Relation rel, const SiftSegEntry *e, SiftExtent *ext_out) {
	Buffer buf = ReadBuffer(rel, e->header_blk);
	SiftSegHeaderData *hdr;
	int n;
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(rel, buf, SIFT_PT_SEGHEADER, e->gen);
	hdr = (SiftSegHeaderData *) SiftPageGetData(BufferGetPage(buf));
	n = Min(hdr->nextents, SIFT_MAX_EXTENTS);
	memcpy(ext_out, hdr->extents, n * sizeof(SiftExtent));
	UnlockReleaseBuffer(buf);
	return n;
}
SiftStatus sift_ks_seg_extents_try(Relation rel, const SiftSegEntry *e, SiftExtent *ext_out, int *n_out, SiftErrBuf *err) {
	CF_TRY(err, *n_out = ks_read_hdr_extents(rel, e, ext_out));
}
SiftStatus sift_ks_read_run_try(Relation rel, const SiftSegEntry *e, MemoryContext view_cx, uint8 *vhead_out, uint32 *cdict_hdr_out, SiftCDict **dict_out, KsDictInfo *info_out, bool *admitted_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftExtent *ext = palloc(SIFT_MAX_EXTENTS * sizeof(SiftExtent));
		int next = ks_read_hdr_extents(rel, e, ext);
		SiftStreamReader sr;
		char sh[32];
		uint32 sc[4], n_codes;
		Size bytes = e->bytes - 32, used;
		char *scratch;
		const char *data;
		MemoryContext cx;
		SiftCDict *run;
		sift_sr_init(&sr, rel, ext, next, e->gen);
		memcpy(vhead_out, sift_sr_get(&sr, 0, 32, sh), 32);
		memcpy(cdict_hdr_out, sift_sr_get(&sr, 32, 16, (char *) sc), 16);
		sift_sr_release(&sr);
		memcpy(&n_codes, vhead_out + 24, sizeof(uint32));
		*admitted_out = sift_cache_room(sift_rs_ks_run_cache_bytes(sizeof(SiftCDict), n_codes, cdict_hdr_out[3]));
		scratch = MemoryContextAllocHuge(CurrentMemoryContext, Max(bytes, 1));
		data = sift_sr_get(&sr, 32, bytes, scratch);
		cx = sift_cache_create_context_in(view_cx, "sift cache scope key store run");
		run = sift_cdict_parse(cx, data, bytes, &used);
		sift_sr_release(&sr);
		pfree(scratch);
		pfree(ext);
		*dict_out = run;
		*info_out = run ? (KsDictInfo) {run->mcxt, run->n, run->stored_order, run->nbytes} : (KsDictInfo) {cx, 0, false, 0};
	);
}
void sift_ks_cdict_info(const SiftCDict *d, KsDictInfo *out) { *out = (KsDictInfo) {d->mcxt, d->n, d->stored_order, d->nbytes}; }
SiftStatus sift_ks_cdict_create_try(const char *name, MemoryContext *cx_out, SiftCDict **dict_out, SiftErrBuf *err) {
	CF_TRY(err,
		*cx_out = sift_mem_allocset_create(CurrentMemoryContext, name);
		*dict_out = sift_cdict_create(*cx_out);
	);
}
SiftStatus sift_ks_cdict_intern_try(SiftCDict *d, const char *s, uint32 len, uint32 *code_out, SiftErrBuf *err) {
	CF_TRY(err, *code_out = sift_cdict_intern(d, s, len));
}
SiftStatus sift_ks_write_run_try(Relation rel, SiftCDict *t, const SiftCcPolicy *pol, const uint8 *vhead_bytes, bool bulk, uint32 lo, uint32 n, const SiftSegEntry *old, int nold, uint8 fmt_minor, uint32 meta_flag, SiftErrBuf *err) {
	CF_TRY(err,
		StringInfoData out;
		SiftWriteTarget *wt;
		SiftStreamWriter *sw;
		SiftExtent *ext, *rel_ext = NULL;
		int next, nrel = 0;
		uint64 gen;
		KsDirEditArg ed = {0};
		SiftDirChange chg = {0};
		initStringInfo(&out);
		appendBinaryStringInfo(&out, (const char *) vhead_bytes, 32);
		t->packperm = true;
		sift_cdict_serialize(t, pol, DICT_LOOKUP, &out);
		wt = sift_wt_begin(rel, bulk ? SIFT_WRITE_BULK : SIFT_WRITE_SHARED);
		if (bulk)
			sift_store_init_meta_ex(wt, 0, 0, 0, meta_flag);
		sift_wt_expect(wt, out.len + BLCKSZ);
		gen = bulk ? 1 : sift_store_new_gen(rel);
		sw = sift_sw_begin(wt, gen);
		sift_sw_write(sw, out.data, out.len);
		ext = sift_sw_finish(sw, &next);
		ed.neu = (SiftSegEntry) {.gen = gen, .kind = SIFT_SEG_VALRUN, .format = fmt_minor, .ndocs = n, .sum_dl = lo, .bytes = out.len};
		ed.neu.header_blk = sift_wt_write_seghdr(wt, &(SiftSegHeaderData) {.gen = gen, .ndocs = n}, ext, next, NULL, 0);
		sift_wt_finish(wt);
		ed.nold = nold;
		if (nold > 0) {
			rel_ext = palloc(nold * (SIFT_MAX_EXTENTS + 1) * sizeof(SiftExtent));
			for (int i = 0; i < nold; i++)
				ed.old[i] = old[i].gen;
			SIFT_RS_CALL(rel, sift_rs_ks_collect_old_extents(rel, old, nold, rel_ext, &nrel, &_sift_eb));
		}
		chg = (SiftDirChange) {.fn = ks_dir_edit_cb, .nadd = 1, .arg = &ed, .release = rel_ext, .nrelease = nrel};
		if (nold > 0) {
			SiftDirSnapshot *snap;
			bool current;
			(void) GetCurrentTransactionId();
			sift_extension_lock(rel);
			snap = sift_dir_read(rel);
			current = sift_rs_ks_merge_current_check(snap->segs, snap->nsegs, ed.old, nold);
			sift_dir_free(snap);
			if (current)
				sift_dir_update(rel, &chg);
			else
				sift_wt_abort(wt);
			sift_extension_unlock(rel);
		} else
			sift_dir_update(rel, &chg);
		pfree(out.data);
	);
}
SiftStatus sift_ks_lock_extend_try(Relation rel, SiftErrBuf *err) {
	CF_TRY(err,
		(void) GetCurrentTransactionId();
		sift_extension_lock(rel);
	);
}
SiftStatus sift_ks_try_merge_lock_try(Relation rel, bool *got_out, SiftErrBuf *err) {
	CF_TRY(err, *got_out = ConditionalLockPage(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock));
}
void sift_ks_unlock_merge_lock(Relation rel) { UnlockPage(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock); }
SiftStatus sift_ks_test_intern_gate_try(SiftErrBuf *err) {
	CF_TRY(err, SIFT_TEST_GATE(sift_test_intern_gate, 12));
}
int sift_ks_member_hash_bits(void) {
#ifdef SIFT_TESTING
	return sift_test_member_hash_bits;
#else
	return 0;
#endif
}
SiftStatus sift_ks_repalloc_try(void *ptr, Size bytes, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = repalloc(ptr, bytes));
}
int64 sift_ks_limit_dict_entry(int64 def) { return sift_limit_or(dict_entry, def); }
int64 sift_ks_limit_codes(int64 def) { return sift_limit_or(key_store_codes, def); }
static bool store_of_column(Oid relid, const char *col) {
	char *an;
	return sift_keystore_is_store(relid) && (an = get_attname(relid, 1, true)) != NULL && strcmp(an, col) == 0;
}
static void depend_on(Oid cid, Oid obj, Oid ref, DependencyType t) {
	ObjectAddress a, b;
	ObjectAddressSet(a, cid, obj);
	ObjectAddressSet(b, RelationRelationId, ref);
	sift_depend(&a, &b, t);
}
static char *store_name(Relation heap, const char *col, int pass) {
	return makeObjectName(RelationGetRelationName(heap), col, pass == 0 ? SIFT_KEYSTORE_LABEL : psprintf("%s%d", SIFT_KEYSTORE_LABEL, pass));
}
static List *heap_stores(Oid heapoid) {
	SiftDependScan sc;
	SiftDependEdge e;
	List *found = NIL;
	sift_depend_scan_begin(&sc, RelationRelationId, heapoid, true);
	while (sift_depend_scan_next(&sc, &e))
		if (e.deptype == DEPENDENCY_AUTO && e.rel_subid == 0 && e.subid == 0 && sift_keystore_is_store(e.rel))
			found = lappend_oid(found, e.rel);
	sift_depend_scan_end(&sc);
	return found;
}
static void init_store_oid(Oid store) {
	Relation rel = table_open(store, AccessExclusiveLock);
	sift_keystore_finish_layout(rel);
	table_close(rel, NoLock);
}
int sift_ks_drop_page_events(void) {
	SiftPhaseInputs in = sift_phase_inputs();
	return sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in).value;
}
SiftStatus sift_ks_drop_file_open_try(int *fd_out, SiftErrBuf *err) {
	CF_TRY(err,
		ResourceOwner saved = CurrentResourceOwner;
		PrepareTempTablespaces();
		CurrentResourceOwner = TopTransactionResourceOwner;
		*fd_out = (int) OpenTemporaryFile(false);
		CurrentResourceOwner = saved;
	);
}
void sift_ks_drop_file_close(int fd) { FileClose((File) fd); }
bool sift_ks_is_subxact_xid_current(TransactionId xid) { return TransactionIdIsCurrentTransactionId(xid); }
SubTransactionId sift_ks_current_subxid(void) { return GetCurrentSubTransactionId(); }
bool sift_ks_xact_is_end(int event) { return sift_xact_is_end((XactEvent) event); }
SiftStatus sift_ks_drop_unused_for_heap_try(Oid heapoid, bool *cleaned_out, SiftErrBuf *err) {
	CF_TRY(err,
		Relation heap = try_table_open(heapoid, AccessShareLock);
		*cleaned_out = false;
		if (heap != NULL) {
			List *stores;
			LockDatabaseObject(RelationRelationId, heapoid, KEYSTORE_LOCK_CLASS, ExclusiveLock);
			AcceptInvalidationMessages();
			InvalidateCatalogSnapshot();
			stores = heap_stores(heapoid);
			foreach_oid(store, stores) {
				SiftDependScan sc;
				SiftDependEdge e;
				bool used = false;
				sift_depend_scan_begin(&sc, RelationRelationId, store, true);
				while (!used && sift_depend_scan_next(&sc, &e))
					used = e.deptype == DEPENDENCY_NORMAL;
				sift_depend_scan_end(&sc);
				if (!used) {
					ObjectAddress obj;
					ObjectAddressSet(obj, RelationRelationId, store);
					sift_drop_object(&obj);
				}
			}
			table_close(heap, NoLock);
			*cleaned_out = true;
		}
	);
}
SiftStatus sift_ks_ensure_one_try(Relation heap, Relation index, AttrNumber attno, Oid *pending_out, SiftErrBuf *err) {
	CF_TRY(err,
		const char *col = get_attname(RelationGetRelid(heap), attno, false);
		Oid store;
		bool has_dep = false;
		SiftDependScan sc;
		SiftDependEdge e;
		*pending_out = InvalidOid;
		LockDatabaseObject(RelationRelationId, RelationGetRelid(heap), KEYSTORE_LOCK_CLASS, ExclusiveLock);
		AcceptInvalidationMessages();
		InvalidateCatalogSnapshot();
		store = sift_keystore_find(heap, attno);
		if (!OidIsValid(store)) {
			for (int pass = 0;; pass++) {
				Oid cand = get_relname_relid(store_name(heap, col, pass), RelationGetNamespace(heap));
				if (!OidIsValid(cand) || store_of_column(cand, col)) {
					store = cand;
					break;
				}
			}
			if (OidIsValid(store)) {
				depend_on(RelationRelationId, store, RelationGetRelid(heap), DEPENDENCY_AUTO);
				CommandCounterIncrement();
				init_store_oid(store);
			}
		}
		if (!OidIsValid(store)) {
			char *name = ChooseRelationName(RelationGetRelationName(heap), col, SIFT_KEYSTORE_LABEL, RelationGetNamespace(heap), false);
			TupleDesc td = CreateTemplateTupleDesc(1);
			const char *sql;
			RawStmt *raw;
			Relation mrel;
			TupleDescInitEntry(td, 1, col, TEXTOID, -1, 0);
			sift_tupdesc_finalize(td);
			sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
			PG_TRY();
			{
				store = sift_create_matview(name, RelationGetNamespace(heap), heap->rd_rel->relowner, get_table_am_oid(SIFT_KEYSTORE_AM_NAME, false), td, heap->rd_rel->relpersistence);
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
			CommandCounterIncrement();
			sql = psprintf("SELECT NULL::text AS %s", quote_identifier(col));
			raw = linitial_node(RawStmt, raw_parser(sql, RAW_PARSE_DEFAULT));
			mrel = table_open(store, AccessExclusiveLock);
			DefineQueryRewrite(pstrdup("_RETURN"), store, NULL, CMD_SELECT, true, false, list_make1(parse_analyze_fixedparams(raw, sql, NULL, 0, NULL)));
			CommandCounterIncrement();
			SetMatViewPopulatedState(mrel, false);
			table_close(mrel, NoLock);
			depend_on(RelationRelationId, store, RelationGetRelid(heap), DEPENDENCY_AUTO);
			CreateComments(store, RelationRelationId, 0, psprintf(KEYSTORE_COMMENT, col, RelationGetRelationName(heap)));
			if (index->rd_rel->relam == sift_catalog()->scope_am)
				*pending_out = store;
			else
				init_store_oid(store);
		}
		sift_depend_scan_begin(&sc, RelationRelationId, RelationGetRelid(index), false);
		while (!has_dep && sift_depend_scan_next(&sc, &e))
			has_dep = e.rel == store && e.deptype == DEPENDENCY_NORMAL;
		sift_depend_scan_end(&sc);
		if (!has_dep) {
			depend_on(RelationRelationId, RelationGetRelid(index), store, DEPENDENCY_NORMAL);
			CommandCounterIncrement();
		}
#ifdef SIFT_TESTING
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK);
#endif
	);
}
SiftStatus sift_ks_init_store_if_exists_try(Oid store, SiftErrBuf *err) {
	CF_TRY(err, if (SearchSysCacheExists1(RELOID, ObjectIdGetDatum(store))) init_store_oid(store));
}
SiftStatus sift_ks_follow_owner_try(Oid heapoid, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(heapoid));
		if (HeapTupleIsValid(tp)) {
			Oid owner = ((Form_pg_class) GETSTRUCT(tp))->relowner;
			List *stores;
			ReleaseSysCache(tp);
			stores = heap_stores(heapoid);
			foreach_oid(store, stores) {
				HeapTuple stp = SearchSysCache1(RELOID, ObjectIdGetDatum(store));
				if (HeapTupleIsValid(stp)) {
					bool differs = ((Form_pg_class) GETSTRUCT(stp))->relowner != owner;
					ReleaseSysCache(stp);
					if (differs)
						sift_change_owner(store, owner);
				}
			}
		}
	);
}
SiftStatus sift_ks_follow_names_try(Oid heapoid, SiftErrBuf *err) {
	CF_TRY(err,
		Relation heap = try_table_open(heapoid, AccessShareLock);
		if (heap != NULL) {
			List *stores = heap_stores(heapoid);
			Oid nsp = RelationGetNamespace(heap);
			foreach_oid(store, stores) {
				Oid was = get_rel_namespace(store);
				const char *col = get_attname(store, 1, false);
				char *name = NULL;
				for (int pass = 0; name == NULL; pass++) {
					char *cand = store_name(heap, col, pass);
					if (sift_rs_ks_name_matches(was, nsp, cand, sift_rel_name(store))) {
						name = NULL;
						break;
					}
					if (!OidIsValid(get_relname_relid(cand, nsp)))
						name = cand;
				}
				if (name == NULL)
					continue;
				if (strcmp(name, sift_rel_name(store)) != 0) {
					RenameRelationInternal(store, name, true, false);
					CommandCounterIncrement();
				}
				if (was != nsp) {
					Relation srel = relation_open(store, AccessExclusiveLock);
					ObjectAddresses *moved = new_object_addresses();
					AlterTableNamespaceInternal(srel, was, nsp, moved);
					free_object_addresses(moved);
					relation_close(srel, NoLock);
				}
				CreateComments(store, RelationRelationId, 0, psprintf(KEYSTORE_COMMENT, col, RelationGetRelationName(heap)));
			}
			table_close(heap, AccessShareLock);
		}
	);
}
SiftStatus sift_ks_find_try(Oid heapoid, AttrNumber attno, Oid *out_oid, SiftErrBuf *err) {
	CF_TRY(err,
		const char *col = get_attname(heapoid, attno, false);
		List *stores = heap_stores(heapoid);
		*out_oid = InvalidOid;
		foreach_oid(store, stores)
			if (store_of_column(store, col)) {
				*out_oid = store;
				break;
			}
	);
}
Datum sift_col_value_store_drop_unused(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_ks_drop_unused(&_sift_eb));
	PG_RETURN_VOID();
}
SiftStatus sift_ks_rel_finish_layout_try(Relation rel, uint32 meta_flag, SiftErrBuf *err) {
	CF_TRY(err,
		if (RelationGetNumberOfBlocks(rel) == 0) {
			SiftWriteTarget *wt;
			sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
			PG_TRY();
			{
				wt = sift_wt_begin(rel, sift_maint_file_is_new(rel) ? SIFT_WRITE_BULK : SIFT_WRITE_LAYOUT);
				sift_store_init_meta_ex(wt, 0, 0, 0, meta_flag);
				sift_wt_finish(wt);
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
		}
	);
}
typedef struct KsNeed {
	Relation heap;
	Oid relid;
	AttrNumber attno;
} KsNeed;
extern SiftStatus sift_rs_ks_ensure_all(const KsNeed *needs, size_t nneeds, Relation index, SiftErrBuf *err);
SiftStatus sift_ks_drop_file_write_try(int fd, const uint64 *data, size_t n, uint64 off, SiftErrBuf *err) {
	CF_TRY(err,
		Size bytes = n * sizeof(uint64);
		if (FileWrite((File) fd, (void *) data, bytes, off * sizeof(uint64), WAIT_EVENT_BUFFILE_WRITE) != (ssize_t) bytes)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write index drop events: %m")));
	);
}
SiftStatus sift_ks_drop_file_read_try(int fd, uint64 *data, size_t n, uint64 off, SiftErrBuf *err) {
	CF_TRY(err,
		Size bytes = n * sizeof(uint64);
		if (FileRead((File) fd, data, bytes, off * sizeof(uint64), WAIT_EVENT_BUFFILE_READ) != (ssize_t) bytes)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read index drop events: %m")));
	);
}
SiftStatus sift_ks_check_interrupts_try(SiftErrBuf *err) {
	CF_TRY(err, CHECK_FOR_INTERRUPTS());
}
SiftStatus sift_ks_note_drop_xid_try(TransactionId *xid_out, SiftErrBuf *err) {
	CF_TRY(err, *xid_out = IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId);
}
SiftStatus sift_ks_finish_drops_begin_try(SiftErrBuf *err) {
	CF_TRY(err,
		PushActiveSnapshot(GetTransactionSnapshot());
		sift_scope_journal_drop_unused();
	);
}
SiftStatus sift_ks_finish_drops_end_try(SiftErrBuf *err) {
	CF_TRY(err,
		PopActiveSnapshot();
		CommandCounterIncrement();
	);
}
SiftStatus sift_ks_collect_all_drop_heaps_try(Oid **heaps_out, size_t *n_out, SiftErrBuf *err) {
	CF_TRY(err,
		Oid am;
		Oid *arr = NULL;
		size_t n = 0, cap = 0;
		sift_require_writable("sift._col_value_store_drop_unused()");
		sift_scope_journal_drop_unused();
		am = get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
		if (OidIsValid(am)) {
			Relation drel = table_open(DependRelationId, AccessShareLock);
			ScanKeyData key[2];
			SysScanDesc scan;
			HeapTuple tup;
			ScanKeyEntryInitialize(&key[0], 0, Anum_pg_depend_refclassid, BTEqualStrategyNumber, InvalidOid, InvalidOid, F_OIDEQ, ObjectIdGetDatum(AccessMethodRelationId));
			ScanKeyEntryInitialize(&key[1], 0, Anum_pg_depend_refobjid, BTEqualStrategyNumber, InvalidOid, InvalidOid, F_OIDEQ, ObjectIdGetDatum(am));
			scan = systable_beginscan(drel, DependReferenceIndexId, true, NULL, 2, key);
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
				if (d->classid == RelationRelationId) {
					SiftDependScan ds;
					SiftDependEdge de;
					Oid heap = InvalidOid;
					sift_depend_scan_begin(&ds, RelationRelationId, d->objid, false);
					while (!OidIsValid(heap) && sift_depend_scan_next(&ds, &de))
						if (de.deptype == DEPENDENCY_AUTO)
							heap = de.rel;
					sift_depend_scan_end(&ds);
					if (OidIsValid(heap)) {
						if (n == cap) {
							cap = Max(16, cap * 2);
							SIFT_REGROW(arr, cap * sizeof(Oid));
						}
						arr[n++] = heap;
					}
				}
			}
			systable_endscan(scan);
			table_close(drel, AccessShareLock);
		}
		*heaps_out = arr;
		*n_out = n;
	);
}
bool sift_ks_recovery_in_progress(void) { return RecoveryInProgress(); }
bool sift_ks_xact_is_pre_end(int event) { return sift_xact_is_pre_end((XactEvent) event); }
static void ks_layout_xact_cb(XactEvent ev, void *arg) { SIFT_RS_CALL(NULL, sift_rs_ks_layout_xact((int) ev, &_sift_eb)); }
static void ks_drop_subxact_cb(SubXactEvent ev, SubTransactionId sub, SubTransactionId parent, void *arg) { sift_rs_ks_drop_subxact((int) ev, sub, parent); }
void sift_ks_register_callbacks(void) {
	sift_xact_callback(ks_layout_xact_cb, NULL);
	sift_subxact_callback(ks_drop_subxact_cb, NULL);
}
bool sift_keystore_is_store(Oid relid) {
	HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	bool is = false;
	if (HeapTupleIsValid(tp)) {
		Form_pg_class cls = (Form_pg_class) GETSTRUCT(tp);
		is = sift_rs_ks_is_store_rel(cls->relkind, cls->relam, get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true));
		ReleaseSysCache(tp);
	}
	return is;
}
SiftKeyStore *sift_keystore_open(Oid store, LOCKMODE lock) { CF_RET(NULL, void *, NULL, sift_rs_ks_open_epoch(store, lock, 0,&_cf_o, &_sift_eb)); }
void sift_keystore_close(SiftKeyStore *ks) { SIFT_RS_CALL(NULL, sift_rs_ks_close(ks, &_sift_eb)); }
void sift_keystore_refresh(SiftKeyStore *ks) { SIFT_RS_CALL(NULL, sift_rs_ks_refresh(ks, &_sift_eb)); }
const char *sift_keystore_string(SiftKeyStore *ks, uint32 code, uint32 *len) { CF_RET(NULL, const char *, NULL, sift_rs_ks_string(ks, code, len,&_cf_o, &_sift_eb)); }
int64 sift_keystore_find_code(SiftKeyStore *ks, const char *s, uint32 len) {
	CF_RET(NULL, int64, -1, sift_rs_ks_find_code(ks, s, len,&_cf_o, &_sift_eb));
}
bool sift_keystore_word_codes(SiftKeyStore *ks, const int64 *words, uint32 nwords, int64 **out, uint32 *nout, uint32 *cap, bool *all_matched, uint32 limit) {
	CF_RET(NULL, bool, false, sift_rs_ks_word_codes(ks, words, nwords, out, nout, cap, all_matched, limit,&_cf_o, &_sift_eb));
}
uint32 sift_keystore_intern(SiftKeyStore *ks, const struct SiftCDict *batch, const SiftCcPolicy *pol, uint32 *map) {
	CF_RET(NULL, uint32, 0, sift_rs_ks_intern(ks, batch, pol, map,&_cf_o, &_sift_eb));
}
Oid sift_keystore_find(Relation heap, AttrNumber attno) {
	CF_RET(heap, Oid, InvalidOid, sift_rs_ks_find(RelationGetRelid(heap), attno,&_cf_o, &_sift_eb));
}
void sift_keystore_finish_layout(Relation rel) { SIFT_RS_CALL(rel, sift_rs_ks_finish_layout(rel, &_sift_eb)); }
List *sift_keystore_need(List *needs, Relation heap, AttrNumber attno) {
	KsNeed *n = palloc(sizeof(KsNeed));
	*n = (KsNeed) {heap, RelationGetRelid(heap), attno};
	return lappend(needs, n);
}
void sift_keystore_ensure_all(List *needs, Relation index) {
	int len = list_length(needs), i = 0;
	KsNeed *arr;
	if (len == 0)
		return;
	arr = palloc(len * sizeof(KsNeed));
	foreach_ptr(KsNeed, n, needs)
		arr[i++] = *n;
	SIFT_RS_CALL(index, sift_rs_ks_ensure_all(arr, len, index, &_sift_eb));
	pfree(arr);
}
void sift_keystore_note_drop(Oid heapoid) { SIFT_RS_CALL(NULL, sift_rs_ks_note_drop(heapoid, &_sift_eb)); }
bool sift_keystore_finish_drops(void) {
	CF_RET(NULL, bool, false, sift_rs_ks_finish_drops(&_cf_o, &_sift_eb));
}
void sift_keystore_follow_owner(Oid heapoid) { SIFT_RS_CALL(NULL, sift_rs_ks_follow_owner(heapoid, &_sift_eb)); }
void sift_keystore_follow_names(Oid heapoid) { SIFT_RS_CALL(NULL, sift_rs_ks_follow_names(heapoid, &_sift_eb)); }
