/*
 * src/host_pg/col_misc_pg_keystore.c - Flat SIFT_HOST_TRY PG leaf dispatchers and workers
 * for keystore and scope decl/journal/make.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "catalog/pg_class.h"
#include "catalog/pg_description.h"
#include "catalog/pg_operator_d.h"
#include "catalog/storage.h"
#include "col/am/conn_route.h"
#include "col/am/preds.h"
#include "col/keystore/keystore.h"
#include "col/scope/journal_fill.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/matview.h"
#include "commands/progress.h"
#include "commands/tablecmds.h"
#include "commands/tablespace.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catmemo.h"
#include "core/depend.h"
#include "core/extlock.h"
#include "core/maint/maint.h"
#include "core/parbuild.h"
#include "core/subxact.h"
#include "core/test_phase.h"
#include "parser/analyze.h"
#include "parser/parse_utilcmd.h"
#include "parser/parser.h"
#include "rewrite/rewriteDefine.h"
#include "storage/proc.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"

#define KEYSTORE_LOCK_CLASS 0x5D1C
#define JOURNAL_QUEUE_BYTES (64 * 1024)
#define JOURNAL_LABEL "sift_journal"
#define JOURNAL_COMMENT "Journal of the pairs of \"%s\" (%s, %s), made by CREATE INDEX of a scope index and managed by sift: it records the pairs that change, and goes with the last scope index that uses it."

extern const TableAmRoutine *sift_tbl_routine(void);
extern void sift_rs_ks_tam_fns(void **fns);
PGDLLEXPORT void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc);
PG_FUNCTION_INFO_V1(sift_values_handler);
PG_FUNCTION_INFO_V1(sift_col_value_store_drop_unused);

bool sift_agg_scope = true;
double sift_scope_max_multiplicity = 3.0;
int sift_col_scope_refresh_pct = 10;
bool sift_col_journal_empty = false;
bool sift_col_journal_validating = false;
static TableAmRoutine vs_methods;
static bool btree_memo_hooked, pending_hooked;
static SiftCatMemo sj_memo_ring, sg_memo_ring, sm_managed_ring;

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
typedef struct KsNeed {
	Relation heap;
	Oid relid;
	AttrNumber attno;
} KsNeed;
typedef struct GmBuf {
	int64 *m;
	uint32 n, space, cap;
	bool over;
	AttrNumber member;
} GmBuf;
typedef struct JournalIndex {
	Relation rel;
	IndexInfo *info;
	Tuplesortstate *tids;
	AttrNumber lanes[2];
	int64 next;
	bool present[MaxHeapTuplesPerPage];
} JournalIndex;
typedef struct JournalScan {
	SiftParCommon common;
	BlockNumber blocks;
	int workers, nattrs;
	AttrNumber attrs[FLEXIBLE_ARRAY_MEMBER];
} JournalScan;
typedef struct JournalFill {
	Relation heap;
	JournalIndex *indexes;
	int nindexes;
	BlockNumber page;
} JournalFill;
typedef struct PendingJournal {
	Oid index;
	MemoryContextCallback gone;
} PendingJournal;
typedef struct JournalProgress {
	ProgressCommandType command;
	Oid target;
	int64 params[PGSTAT_NUM_PROGRESS_PARAM];
} JournalProgress;
typedef struct JournalPhase {
	const char *what;
	Oid journal;
} JournalPhase;
typedef bool (*JournalRow)(TupleTableSlot *slot, void *arg);

/* ---- 1. Keystore TableAM & Leaves ---- */
static TableScanDesc vs_scan_begin(Relation rel, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p, uint32 f) {
	TableScanDesc sc = palloc0(sizeof(TableScanDescData));
	*sc = (TableScanDescData) {.rs_rd = rel, .rs_snapshot = s, .rs_flags = f, .rs_parallel = p};
	return sc;
}
static void vs_scan_end(TableScanDesc sc) { (void) (sc->rs_flags & SO_TEMP_SNAPSHOT ? (UnregisterSnapshot(sc->rs_snapshot), 0) : 0, pfree(sc)); }
static bool vs_getnext(TableScanDesc sc, ScanDirection d, TupleTableSlot *sl) { return ExecClearTuple(sl), false; }
static void vs_new_loc(Relation rel, const RelFileLocator *nl, char pers, TransactionId *fx, MultiXactId *mm) {
	if (!RelFileLocatorEquals(rel->rd_locator, *nl) && RelationGetNumberOfBlocks(rel) > 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" is a scope key store, managed by sift", RelationGetRelationName(rel)), errhint("Create or drop the scope indexes of its table instead.")));
	sift_tbl_routine()->relation_set_new_filelocator(rel, nl, pers, fx, mm);
}
static void vs_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) { (void) ((*nt = *tv = *trd = 0), (*xc = ox), (*mc = GetOldestMultiXactId()), FlushRelationBuffers(o), RelationCopyStorage(RelationGetSmgr(o), RelationGetSmgr(n), MAIN_FORKNUM, n->rd_rel->relpersistence)); }
static void vs_est(Relation r, int32 *aw, BlockNumber *p, double *t, double *av) { (void) ((*p = RelationGetNumberOfBlocks(r)), (*t = *av = 0)); }
Datum sift_values_handler(PG_FUNCTION_ARGS) {
	if (vs_methods.type != T_TableAmRoutine) {
		void *fns[14];
		(void) (sift_rs_ks_tam_fns(fns), (vs_methods = *sift_tbl_routine()), (vs_methods.scan_begin = vs_scan_begin), (vs_methods.scan_end = vs_scan_end), (vs_methods.scan_rescan = fns[0]), (vs_methods.scan_getnextslot = vs_getnext), (vs_methods.scan_getnextslot_tidrange = vs_getnext), (vs_methods.scan_set_tidrange = fns[1]), (vs_methods.relation_vacuum = fns[1]), (vs_methods.parallelscan_estimate = table_block_parallelscan_estimate), (vs_methods.parallelscan_initialize = table_block_parallelscan_initialize), (vs_methods.parallelscan_reinitialize = table_block_parallelscan_reinitialize), (vs_methods.scan_analyze_next_block = fns[2]), (vs_methods.scan_analyze_next_tuple = fns[3]), (vs_methods.scan_sample_next_block = fns[4]), (vs_methods.scan_sample_next_tuple = fns[5]), (vs_methods.scan_bitmap_next_tuple = fns[7]), (vs_methods.tuple_insert = fns[8]), (vs_methods.index_validate_scan = fns[8]), (vs_methods.tuple_insert_speculative = fns[9]), (vs_methods.tuple_complete_speculative = fns[10]), (vs_methods.multi_insert = fns[11]), (vs_methods.relation_nontransactional_truncate = fns[12]), (vs_methods.index_build_range_scan = fns[13]), (vs_methods.relation_set_new_filelocator = vs_new_loc), (vs_methods.relation_copy_for_cluster = vs_cluster), (vs_methods.relation_estimate_size = vs_est));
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
static uint64 ks_oldest_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_oldest(); }
static bool ks_evict_cb(void *ctx pg_attribute_unused()) { return sift_rs_ks_cache_evict(); }
static const SiftCacheKind ks_runs_kind = {"col_keystore_view", ks_oldest_cb, ks_evict_cb, NULL};
static void ks_layout_xact_cb(XactEvent ev, void *a) { SIFT_RS_CALL(NULL, sift_rs_ks_layout_xact((int) ev, &_sift_eb)); }
static void ks_drop_subxact_cb(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *a) { sift_rs_ks_drop_subxact((int) ev, s, p); }
static void ks_dir_edit_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg) {
	int ns = d->nsegs;
	uint64 ng = m->next_gen;
	(void) (sift_rs_ks_dir_edit_apply(d->segs, &ns, &ng, arg), (d->nsegs = ns), (m->next_gen = ng));
}
static int ks_hdr_extents(Relation rel, const SiftSegEntry *e, SiftExtent *out) {
	Buffer buf = ReadBuffer(rel, e->header_blk);
	(void) (LockBuffer(buf, BUFFER_LOCK_SHARE), sift_store_check_page(rel, buf, SIFT_PT_SEGHEADER, e->gen));
	SiftSegHeaderData *hdr = (SiftSegHeaderData *) SiftPageGetData(BufferGetPage(buf));
	int n = Min(hdr->nextents, SIFT_MAX_EXTENTS);
	return memcpy(out, hdr->extents, n * sizeof(SiftExtent)), UnlockReleaseBuffer(buf), n;
}
Oid *sift_cm_dep_scan(Oid cid, Oid oid, bool rev, char deptype, bool zsub, bool zrsub, int *n_out) {
	SiftDependScan sc;
	SiftDependEdge e;
	int n = 0, cap = 0;
	Oid *arr = NULL;
	sift_depend_scan_begin(&sc, cid, oid, rev);
	while (sift_depend_scan_next(&sc, &e))
		if ((deptype == 0 || e.deptype == deptype) && (!zsub || e.subid == 0) && (!zrsub || e.rel_subid == 0))
			(void) (n == cap ? (arr = arr ? repalloc(arr, (cap = Max(8, cap * 2)) * sizeof(Oid)) : palloc((cap = 8) * sizeof(Oid))) : NULL, (arr[n++] = e.rel));
	return sift_depend_scan_end(&sc), (*n_out = n), arr;
}
void sift_cm_ks_q(int32 op, CpgCall *c) {
	if (op == 3) {
		static const SiftResourceId ids[] = {
			sift_resource_id(col_keystore_lookup, kview_put_visits, count), sift_resource_id(col_keystore_lookup, refresh_runs_visits, count), sift_resource_id(col_keystore_lookup, merge_current_visits, count), sift_resource_id(col_keystore_lookup, merge_runs_visits, count), sift_resource_id(col_keystore_lookup, keystore_word_codes_visits, count),
			sift_resource_id(col_index_retire, write_page_visits, count), sift_resource_id(col_index_retire, read_page_visits, count), sift_resource_id(col_index_retire, merge_pair_visits, count), sift_resource_id(col_index_retire, merge_drops_visits, count), sift_resource_id(col_index_retire, clean_heaps_visits, count), sift_resource_id(col_index_retire, new_drops_visits, count),
		};
		int k = c->i[0] >= 10 ? (int) c->i[0] - 5 : (int) c->i[0];
		if (k >= 0 && k < (int) lengthof(ids))
			sift_phase_visit(ids[k]);
	} else if (op == 6) {
		SiftPhaseInputs in = sift_phase_inputs();
		c->i[2] = c->i[0] == 0 ? sift_limit_or(dict_entry, c->i[1]) : c->i[0] == 1 ? sift_limit_or(key_store_codes, c->i[1]) : sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in).value;
	} else if (op == 11) {
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) c->u[0]));
		if ((c->b[0] = HeapTupleIsValid(tp))) {
			Form_pg_class cls = (Form_pg_class) GETSTRUCT(tp);
			(void) ((c->u[1] = cls->relowner), (c->u[2] = cls->relnamespace), (c->u[3] = cls->relam), (c->i[0] = cls->relkind), (c->b[1] = sift_rs_ks_is_store_rel(cls->relkind, cls->relam, get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true))), ReleaseSysCache(tp));
		}
	} else {
		const SiftCDict *d = c->p[0];
		(void) (op == 1 ? (sift_cache_register(&ks_runs_kind), 0) : op == 2 ? (sift_cache_resync_context(c->p[0]), (c->b[0] = sift_cache_commit())) : op == 4 ? (*(KsDictInfo *) c->p[1] = (KsDictInfo) {d->mcxt, d->n, d->stored_order, d->nbytes}, 0) : op == 5 ? (int) (c->i[0] =
#ifdef SIFT_TESTING
			sift_test_member_hash_bits
#else
			0
#endif
		) : op == 7 ? (FileClose((File) c->i[0]), 0) : op == 8 ? ((c->b[0] = TransactionIdIsCurrentTransactionId((TransactionId) c->u[0])), (c->u[1] = GetCurrentSubTransactionId()), (c->b[1] = RecoveryInProgress()), (c->b[2] = TransactionIdIsValid(GetTopTransactionIdIfAny())), (c->b[3] = IsBinaryUpgrade)) : op == 9 ? ((c->b[0] = sift_xact_is_end((XactEvent) c->i[0])), (c->b[1] = sift_xact_is_pre_end((XactEvent) c->i[0]))) : (sift_xact_callback(ks_layout_xact_cb, NULL), sift_subxact_callback(ks_drop_subxact_cb, NULL), 0));
	}
}
static void ks_op_body(int32 op, CpgCall *c) {
	if (op == 1) {
		Relation rel = table_open(sift_rel_must_exist((Oid) c->u[0]), (LOCKMODE) c->i[0]);
		if (!sift_keystore_is_store((Oid) c->u[0]))
			ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a scope key store", RelationGetRelationName(rel))));
		(void) ((c->p[0] = rel), (c->p[1] = AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES)));
	} else if (op == 7) {
		const SiftSegEntry *e = c->p[1];
		SiftExtent *ext = palloc(SIFT_MAX_EXTENTS * sizeof(SiftExtent));
		SiftStreamReader sr;
		char sh[32];
		uint32 sc[4], nc;
		Size bytes = e->bytes - 32, used;
		(void) (sift_sr_init(&sr, c->p[0], ext, ks_hdr_extents(c->p[0], e, ext), e->gen), memcpy(c->p[3], sift_sr_get(&sr, 0, 32, sh), 32), memcpy(c->p[4], sift_sr_get(&sr, 32, 16, (char *) sc), 16), sift_sr_release(&sr), memcpy(&nc, (const char *) c->p[3] + 24, sizeof(uint32)), (c->b[0] = sift_cache_room(sift_rs_ks_run_cache_bytes(sizeof(SiftCDict), nc, ((const uint32 *) c->p[4])[3]))));
		char *scratch = MemoryContextAllocHuge(CurrentMemoryContext, Max(bytes, 1));
		MemoryContext cx = sift_cache_create_context_in(c->p[2], "sift cache scope key store run");
		SiftCDict *run = sift_cdict_parse(cx, sift_sr_get(&sr, 32, bytes, scratch), bytes, &used);
		(void) (sift_sr_release(&sr), pfree(scratch), pfree(ext), (c->p[0] = run), (*(KsDictInfo *) c->p[5] = run ? (KsDictInfo) {run->mcxt, run->n, run->stored_order, run->nbytes} : (KsDictInfo) {cx, 0, false, 0}));
	} else if (op == 10) {
		if (c->i[0] == 0) {
			SiftCDict *t = c->p[1];
			StringInfo out = c->p[4];
			int next = 0;
			(void) (appendBinaryStringInfo(out, c->p[3], 32), (t->packperm = true), sift_cdict_serialize(t, c->p[2], DICT_LOOKUP, out), (c->b[0] ? (sift_store_init_meta_ex(c->p[0], 0, 0, 0, (uint32) c->u[3]), 0) : 0), sift_wt_expect(c->p[0], out->len + BLCKSZ));
			SiftStreamWriter *sw = sift_sw_begin(c->p[0], c->u[0]);
			sift_sw_write(sw, out->data, out->len);
			SiftExtent *ext = sift_sw_finish(sw, &next);
			c->u[2] = sift_wt_write_seghdr(c->p[0], &(SiftSegHeaderData) {.gen = c->u[0], .ndocs = (uint32) c->u[1]}, ext, next, NULL, 0);
		} else if (c->b[0]) {
			KsDirEditArg ed = {.neu = {.gen = c->u[0], .header_blk = (BlockNumber) c->u[1], .kind = SIFT_SEG_VALRUN, .format = (uint8) (c->u[2] >> 32), .ndocs = (uint32) c->u[2], .sum_dl = (uint32) (c->u[3] >> 32), .bytes = (uint32) c->u[3]}, .nold = (int) c->i[1]};
			(void) (memcpy(ed.old, c->p[3], sizeof(ed.old)), sift_dir_update(c->p[0], &(SiftDirChange) {.fn = ks_dir_edit_cb, .nadd = 1, .arg = &ed, .release = c->p[2], .nrelease = (int) c->i[2]}));
		} else
			sift_wt_abort(c->p[1]);
	} else if (op == 13)
		SIFT_TEST_GATE(sift_test_intern_gate, 12);
	else if (op == 15) {
		if (c->i[0] == 0) {
			ResourceOwner saved = CurrentResourceOwner;
			(void) (PrepareTempTablespaces(), (CurrentResourceOwner = TopTransactionResourceOwner), (c->i[1] = (int) OpenTemporaryFile(false)), (CurrentResourceOwner = saved));
		} else if ((c->i[0] == 1 ? FileWrite((File) c->i[1], c->p[0], (Size) c->u[0] * sizeof(uint64), c->u[1] * sizeof(uint64), WAIT_EVENT_BUFFILE_WRITE) : FileRead((File) c->i[1], c->p[0], (Size) c->u[0] * sizeof(uint64), c->u[1] * sizeof(uint64), WAIT_EVENT_BUFFILE_READ)) != (ssize_t) ((Size) c->u[0] * sizeof(uint64)))
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not %s index drop events: %m", c->i[0] == 1 ? "write" : "read")));
	} else if (op == 16) {
		int w = (int) c->i[0];
		if (w == 4) {
			ObjectAddress a, b;
			ObjectAddressSet(a, RelationRelationId, (Oid) c->u[0]);
			ObjectAddressSet(b, RelationRelationId, (Oid) c->u[1]);
			(void) (c->i[1] == 0 ? (sift_drop_object(&a), 0) : c->i[1] == 1 ? (sift_depend(&a, &b, (DependencyType) c->i[2]), 0) : c->i[1] == 2 ? (sift_undepend(RelationRelationId, (Oid) c->u[0], (DependencyType) c->i[2], RelationRelationId, (Oid) c->u[1]), 0) : c->i[1] == 3 ? (sift_change_owner((Oid) c->u[0], (Oid) c->u[1]), 0) : c->i[1] == 4 ? (LockDatabaseObject(RelationRelationId, (Oid) c->u[0], KEYSTORE_LOCK_CLASS, ExclusiveLock), AcceptInvalidationMessages(), InvalidateCatalogSnapshot(), 0) : c->i[1] == 5 ? (CommandCounterIncrement(), 0) : (CreateComments((Oid) c->u[0], RelationRelationId, 0, c->p[0]), 0));
		} else if (w == 5 && RelationGetNumberOfBlocks(c->p[0]) == 0) {
			sift_tbl_push_new_format(SIFT_FORMAT_MAJOR);
			PG_TRY();
			{
				SiftWriteTarget *wt = sift_wt_begin(c->p[0], sift_maint_file_is_new(c->p[0]) ? SIFT_WRITE_BULK : SIFT_WRITE_LAYOUT);
				(void) (sift_store_init_meta_ex(wt, 0, 0, 0, (uint32) c->u[0]), sift_wt_finish(wt));
			}
			PG_FINALLY();
			{
				sift_tbl_pop_new_format();
			}
			PG_END_TRY();
		} else if (w == 7) {
			int len = list_length(c->p[0]), i = 0;
			KsNeed *arr = len > 0 ? palloc(len * sizeof(KsNeed)) : NULL;
			foreach_ptr(KsNeed, n, (List *) c->p[0])
				arr[i++] = *n;
			(void) ((c->p[1] = arr), (c->i[1] = len));
		} else if (w == 9) {
			Oid store = (Oid) c->u[0], was = (Oid) c->u[1], nsp = (Oid) c->u[2];
			if (c->p[0])
				(void) (RenameRelationInternal(store, c->p[0], true, false), CommandCounterIncrement());
			if (was != nsp) {
				Relation srel = relation_open(store, AccessExclusiveLock);
				ObjectAddresses *moved = new_object_addresses();
				(void) (AlterTableNamespaceInternal(srel, was, nsp, moved), free_object_addresses(moved), relation_close(srel, NoLock));
			}
		} else {
			int n = 0;
			(void) (w == 0 ? (int) (c->u[0] = IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId) : w == 1 ? (PushActiveSnapshot(GetTransactionSnapshot()), sift_scope_journal_drop_unused(), 0) : w == 2 ? (PopActiveSnapshot(), CommandCounterIncrement(), 0) : w == 3 ? ((c->p[0] = sift_cm_dep_scan(c->u[2] ? (Oid) c->u[2] : RelationRelationId, (Oid) c->u[0], c->b[0], (char) c->i[1], c->b[1], c->b[2], &n)), (int) (c->i[2] = n)) : w == 6 ? (int) (uintptr_t) (c->p[2] = lappend(c->p[0], c->p[1])) : ((c->p[2] = makeObjectName(RelationGetRelationName((Relation) c->p[0]), c->p[1], c->i[1] == 0 ? SIFT_KEYSTORE_LABEL : psprintf("%s%d", SIFT_KEYSTORE_LABEL, (int) c->i[1]))), (int) (c->u[0] = get_relname_relid(c->p[2], (Oid) c->u[1]))));
		}
	} else if (op == 18) {
		Relation heap = c->p[0];
		const char *col = c->p[1];
		char *name = ChooseRelationName(RelationGetRelationName(heap), col, SIFT_KEYSTORE_LABEL, RelationGetNamespace(heap), false);
		TupleDesc td = CreateTemplateTupleDesc(1);
		Oid store = InvalidOid;
		(void) (TupleDescInitEntry(td, 1, col, TEXTOID, -1, 0), sift_tupdesc_finalize(td), sift_tbl_push_new_format(SIFT_FORMAT_MAJOR));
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
		const char *sql = psprintf("SELECT NULL::text AS %s", quote_identifier(col));
		Relation mrel = table_open(store, AccessExclusiveLock);
		(void) (DefineQueryRewrite(pstrdup("_RETURN"), store, NULL, CMD_SELECT, true, false, list_make1(parse_analyze_fixedparams(linitial_node(RawStmt, raw_parser(sql, RAW_PARSE_DEFAULT)), sql, NULL, 0, NULL))), CommandCounterIncrement(), SetMatViewPopulatedState(mrel, false), table_close(mrel, NoLock), (c->u[0] = store), (c->b[0] = ((Relation) c->p[2])->rd_rel->relam == sift_catalog()->scope_am));
	} else if (op == 21) {
		(void) (sift_require_writable("sift._col_value_store_drop_unused()"), sift_scope_journal_drop_unused());
		Oid am = get_table_am_oid(SIFT_KEYSTORE_AM_NAME, true);
		int n = 0;
		(void) ((c->p[0] = OidIsValid(am) ? sift_cm_dep_scan(AccessMethodRelationId, am, true, 0, false, false, &n) : NULL), (c->i[0] = n));
#ifdef SIFT_TESTING
	} else if (op == 22) {
		sift_test_phase_wait(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK);
#endif
	} else {
		SiftDirSnapshot *snap = op == 5 ? sift_dir_alloc(0) : NULL;
		(void) (op == 3 ? (sift_cache_delete_context(c->p[1]), table_close(c->p[0], NoLock), 0) : op == 4 ? (c->b[0] = sift_maint_file_is_new(c->p[0]) && RelationGetNumberOfBlocks(c->p[0]) == 0) : op == 5 ? ((c->p[1] = snap), (c->p[2] = snap->segs), (c->i[0] = snap->nsegs), (int) (c->u[0] = snap->version)) : op == 6 ? (int) (c->i[0] = ks_hdr_extents(c->p[0], c->p[1], c->p[2])) : op == 8 ? ((c->p[1] = sift_mem_allocset_create(CurrentMemoryContext, c->p[0])), (int) (uintptr_t) (c->p[2] = sift_cdict_create(c->p[1]))) : op == 9 ? (int) (c->u[1] = sift_cdict_intern(c->p[0], c->p[1], (uint32) c->u[0])) : op == 11 ? ((void) GetCurrentTransactionId(), sift_extension_lock(c->p[0]), 0) : op == 12 ? (c->b[0] = ConditionalLockPage(c->p[0], SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock)) : (int) (uintptr_t) (c->p[1] = repalloc(c->p[0], (Size) c->u[0])));
	}
}
SiftStatus sift_cm_ks_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, ks_op_body(op, c)); }

/* ---- 2. Scope Decl / Journal / Make Leaves & Parallel Worker ---- */
static void btree_memo_inval(Datum a, int c, uint32 h) { sift_rs_f2b_btree_memo_inval(h); }
static bool is_pair_btree(Relation idx, AttrNumber m, AttrNumber k) {
	const FormData_pg_index *i = idx->rd_index;
	return idx->rd_rel->relam == BTREE_AM_OID && i->indimmediate && i->indisvalid && i->indisready && i->indnatts == 2 && i->indnkeyatts == 2 && ((i->indkey.values[0] == m && i->indkey.values[1] == k) || (i->indkey.values[0] == k && i->indkey.values[1] == m));
}
static uint64 groups_oldest_cb(void *a pg_attribute_unused()) { return sift_rs_sj_groups_oldest(); }
static bool groups_evict_one_cb(void *a pg_attribute_unused()) { return sift_rs_sj_groups_evict_one(); }
static void groups_evict_all_cb(void *a pg_attribute_unused()) { sift_rs_sj_groups_evict_all(); }
static const SiftCacheKind groups_kind = {"col_scope_groups", groups_oldest_cb, groups_evict_one_cb, groups_evict_all_cb, NULL};
static void groups_fill_cb(SiftConnTags *t, void *arg) { CF_CALL(NULL, sift_rs_sj_groups_fill(t, arg, &_sift_eb)); }
static bool member_of_group(void *arg, TupleTableSlot *slot) {
	GmBuf *buf = arg;
	int64 m;
	if (sift_conn_slot_word(slot, buf->member, &m))
		(void) ((buf->n == buf->space ? (buf->m = !buf->m ? palloc_array(int64, buf->space = 64U) : repalloc_array(buf->m, int64, buf->space *= 2)) : NULL), (buf->m[buf->n++] = m));
	return !buf->over;
}
static void journal_gone(void *arg) { sift_rs_f2b_pending_journal_forget(((PendingJournal *) arg)->index); }
static void journal_subxact(SubXactEvent ev, SubTransactionId sub, SubTransactionId par, void *arg) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_pending_journal_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, par);
}
static JournalProgress jprog_save(void) {
	JournalProgress s = {0};
	if (MyBEEntry)
		(void) ((s.command = MyBEEntry->st_progress_command), (s.target = MyBEEntry->st_progress_command_target), memcpy(s.params, MyBEEntry->st_progress_param, sizeof(s.params)));
	return s;
}
static void jprog_restore(const JournalProgress *s) {
	int p[PGSTAT_NUM_PROGRESS_PARAM];
	if (s->command == PROGRESS_COMMAND_INVALID)
		return;
	for (int i = 0; i < PGSTAT_NUM_PROGRESS_PARAM; i++)
		p[i] = i;
	(void) (pgstat_progress_start_command(s->command, s->target), pgstat_progress_update_multi_param(PGSTAT_NUM_PROGRESS_PARAM, p, s->params));
}
static void jphase_ctx(void *arg) {
	const JournalPhase *p = arg;
	char *nm = OidIsValid(p->journal) ? sift_errctx_name(p->journal) : NULL;
	(void) (nm ? (errcontext("scope journal \"%s\": %s", nm, p->what), pfree(nm), 0) : (errcontext("scope journals: %s", p->what), 0));
}
static bool collect_tid(ItemPointer tid, void *arg) { return tuplesort_putdatum(arg, Int64GetDatum(itemptr_encode(tid)), false), false; }
static bool fill_row(TupleTableSlot *slot, void *arg) {
	JournalFill *fill = arg;
	ItemPointerData tid;
	bool nl;
	CHECK_FOR_INTERRUPTS();
	itemptr_decode(&tid, DatumGetInt64(slot_getattr(slot, 1, &nl)));
	BlockNumber page = ItemPointerGetBlockNumber(&tid);
	OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
	for (int i = 0; i < fill->nindexes; i++) {
		JournalIndex *j = &fill->indexes[i];
		Datum vals[2];
		bool nls[2];
		if (fill->page != page) {
			memset(j->present, 0, sizeof(j->present));
			while (j->next != PG_INT64_MAX) {
				ItemPointerData xt;
				Datum xv;
				if (j->next != 0) {
					itemptr_decode(&xt, j->next);
					if (ItemPointerGetBlockNumber(&xt) > page)
						break;
					if (ItemPointerGetBlockNumber(&xt) == page)
						j->present[ItemPointerGetOffsetNumber(&xt) - 1] = true;
				}
				j->next = tuplesort_getdatum(j->tids, true, false, &xv, &nl, NULL) ? DatumGetInt64(xv) : PG_INT64_MAX;
			}
		}
		if (!j->present[off - 1])
			(void) ((vals[0] = slot_getattr(slot, j->lanes[0], &nls[0])), (vals[1] = slot_getattr(slot, j->lanes[1], &nls[1])), index_insert(j->rel, vals, nls, &tid, fill->heap, UNIQUE_CHECK_NO, false, j->info), (j->present[off - 1] = true));
	}
	return (fill->page != page ? (pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, page), 0) : 0), (fill->page = page), true;
}
static TupleDesc row_desc(Relation heap, const JournalScan *plan) {
	TupleDesc desc = CreateTemplateTupleDesc(plan->nattrs + 1);
	TupleDescInitEntry(desc, 1, NULL, INT8OID, -1, 0);
	for (int i = 0; i < plan->nattrs; i++)
		TupleDescInitEntry(desc, i + 2, NULL, TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->atttypid, TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->atttypmod, TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->attndims);
	return sift_tupdesc_finalize(desc), desc;
}
static uint64 scan_journal_rows(Relation heap, Snapshot snap, const JournalScan *plan, BlockNumber first, BlockNumber end, JournalRow consume, void *arg) {
	TableScanDesc scan = table_beginscan_strat(heap, snap, 0, NULL, true, false);
	TupleTableSlot *in = table_slot_create(heap, NULL), *out = MakeSingleTupleTableSlot(row_desc(heap, plan), &TTSOpsVirtual);
	TupleDesc desc = out->tts_tupleDescriptor;
	BlockNumber root_page = InvalidBlockNumber;
	OffsetNumber roots[MaxHeapTuplesPerPage];
	uint64 rows = 0;
	heap_setscanlimits(scan, first, end - first);
	while (table_scan_getnextslot(scan, ForwardScanDirection, in)) {
		HeapTuple tuple = ExecFetchSlotHeapTuple(in, false, NULL);
		ItemPointerData root = tuple->t_self;
		CHECK_FOR_INTERRUPTS();
		rows++;
		if (HeapTupleIsHeapOnly(tuple)) {
			BlockNumber page = ItemPointerGetBlockNumber(&root);
			OffsetNumber off = ItemPointerGetOffsetNumber(&root);
			if (root_page != page) {
				Buffer buf = ((HeapScanDesc) scan)->rs_cbuf;
				(void) (LockBuffer(buf, BUFFER_LOCK_SHARE), heap_get_root_tuples(BufferGetPage(buf), roots), LockBuffer(buf, BUFFER_LOCK_UNLOCK), (root_page = page));
			}
			if (!OffsetNumberIsValid(roots[off - 1]))
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", page, off, RelationGetRelationName(heap)));
			ItemPointerSetOffsetNumber(&root, roots[off - 1]);
		}
		(void) (ExecClearTuple(out), (out->tts_values[0] = Int64GetDatum(itemptr_encode(&root))), (out->tts_isnull[0] = false));
		for (int i = 0; i < plan->nattrs; i++)
			out->tts_values[i + 1] = slot_getattr(in, plan->attrs[i], &out->tts_isnull[i + 1]);
		ExecStoreVirtualTuple(out);
		if (!consume(out, arg))
			break;
	}
	return ExecDropSingleTupleTableSlot(out), FreeTupleDesc(desc), ExecDropSingleTupleTableSlot(in), table_endscan(scan), rows;
}
static void *queue_at(void *parts, int w) { return (char *) parts + (Size) w * JOURNAL_QUEUE_BYTES; }
static bool send_row(TupleTableSlot *slot, void *arg) {
	MinimalTuple t = ExecCopySlotMinimalTuple(slot);
	shm_mq_result st = shm_mq_send(arg, t->t_len, t, false, false);
	return pfree(t), st == SHM_MQ_SUCCESS;
}
void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc) {
	SiftParWorker w;
	int id = ParallelWorkerNumber;
	sift_par_worker_begin(&w, toc);
	JournalScan *plan = w.shared;
	shm_mq *q = queue_at(w.parts, id);
	shm_mq_set_sender(q, MyProc);
	shm_mq_handle *h = shm_mq_attach(q, seg, NULL);
	(void) (scan_journal_rows(w.heap, w.snapshot, plan, sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, id), sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, id + 1), send_row, h), shm_mq_detach(h), sift_par_worker_end(&w));
}
void sift_scope_journal_fill(Oid heapid, const List *journals, Snapshot snap) {
	Relation heap = table_open(heapid, NoLock);
	Oid uid;
	int sec, nest;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope journal validation"), parent = MemoryContextSwitchTo(cx);
	(void) (GetUserIdAndSecContext(&uid, &sec), SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION), (nest = NewGUCNestLevel()), RestrictSearchPath(), (sift_col_journal_validating = true));
	PG_TRY();
	{
		int n = list_length(journals), launched = 0;
		int32 nattrs = 0, workers = 0, work_kb = 0;
		JournalIndex *indexes = palloc0_array(JournalIndex, n);
		int16 (*indkeys)[2] = palloc(sizeof(*indkeys) * Max(n, 1)), (*lanes)[2] = palloc(sizeof(*lanes) * Max(n, 1)), *attrs = palloc_array(int16, Max((Size) n * 2, (Size) 1));
		BlockNumber blocks = RelationGetNumberOfBlocks(heap), first = 0;
		uint64 rows = 0;
		foreach_oid(oid, journals) {
			int idx = foreach_current_index(oid);
			(void) ((indexes[idx].rel = index_open(oid, RowExclusiveLock)), (indkeys[idx][0] = indexes[idx].rel->rd_index->indkey.values[0]), (indkeys[idx][1] = indexes[idx].rel->rd_index->indkey.values[1]));
		}
		sift_rs_f2b_plan_journal_fill(indkeys, (uint32) n, blocks, !RelationUsesLocalBuffers(heap) && !IsInParallelMode() && !IsSubTransaction(), max_parallel_workers, max_parallel_maintenance_workers, sift_mem_maint_kb(), attrs, &nattrs, lanes, &workers, &work_kb);
		for (int i = 0; i < n; i++) {
			IndexVacuumInfo iv = {.index = indexes[i].rel, .heaprel = heap, .report_progress = true, .estimated_count = true, .message_level = DEBUG2, .num_heap_tuples = heap->rd_rel->reltuples};
			(void) ((indexes[i].lanes[0] = lanes[i][0]), (indexes[i].lanes[1] = lanes[i][1]), pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN), (indexes[i].info = BuildIndexInfo(indexes[i].rel)), (indexes[i].info->ii_Concurrent = true), (indexes[i].tids = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, work_kb, NULL, TUPLESORT_NONE)), pfree(index_bulk_delete(&iv, NULL, collect_tid, indexes[i].tids)), tuplesort_performsort(indexes[i].tids));
		}
		Size psz = offsetof(JournalScan, attrs) + mul_size(nattrs, sizeof(AttrNumber));
		JournalScan *plan = palloc0(psz);
		*plan = (JournalScan) {.common = {RelationGetRelid(heap), linitial_oid(journals), true}, .blocks = blocks, .workers = workers, .nattrs = nattrs};
		memcpy(plan->attrs, attrs, (Size) nattrs * sizeof(AttrNumber));
		JournalFill fill = {heap, indexes, n, InvalidBlockNumber};
		(void) (pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN), pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, blocks), pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0));
	if (workers > 0) {
		SiftParLeader *ldr = sift_par_enter(false);
		Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_kb);
		TupleDesc desc = row_desc(heap, plan);
		TupleTableSlot *sl = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
		if (sift_par_setup(ldr, "sift_scope_journal_worker", workers, psz, mul_size(workers, JOURNAL_QUEUE_BYTES), snap)) {
			memcpy(ldr->shared, plan, psz);
			for (int w = 0; w < workers; w++)
				shm_mq_set_receiver(shm_mq_create(queue_at(ldr->parts, w), JOURNAL_QUEUE_BYTES), MyProc);
			if (sift_par_launch(ldr, "scope journal validation", indexes[0].rel, workers, NULL)) {
				PG_TRY();
				{
					launched = ldr->pcxt->nworkers_launched;
					for (int w = 0; w < launched; w++) {
						shm_mq_handle *h = shm_mq_attach(queue_at(ldr->parts, w), ldr->pcxt->seg, ldr->pcxt->worker[w].bgwhandle);
						Size nb;
						void *dt;
						while (shm_mq_receive(h, &nb, &dt, false) == SHM_MQ_SUCCESS)
							(void) (ExecStoreMinimalTuple(memcpy(palloc(nb), dt, nb), sl, true), tuplestore_puttupleslot(ts, sl), rows++);
						(void) (ExecClearTuple(sl), shm_mq_detach(h));
					}
					sift_par_wait(ldr);
				}
				PG_FINALLY();
				{
					sift_par_end(ldr);
				}
				PG_END_TRY();
			}
		}
		while (tuplestore_gettupleslot(ts, true, false, sl))
			(void) fill_row(sl, &fill);
		(void) (ExecDropSingleTupleTableSlot(sl), FreeTupleDesc(desc), tuplestore_end(ts), (first = sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, launched)));
	}
		if (first < blocks)
			rows += scan_journal_rows(heap, snap, plan, first, blocks, fill_row, &fill);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, blocks);
		elog(DEBUG1, "sift scope journal validation: pairs_heap_scans=%d workers_launched=%d rows_examined=" UINT64_FORMAT " journals=%d", blocks != 0, launched, rows, n);
		for (int i = 0; i < n; i++)
			(void) (tuplesort_end(indexes[i].tids), index_insert_cleanup(indexes[i].rel, indexes[i].info), index_close(indexes[i].rel, NoLock));
	}
	PG_FINALLY();
	{
		(void) ((sift_col_journal_validating = false), AtEOXact_GUC(false, nest), SetUserIdAndSecContext(uid, sec));
	}
	PG_END_TRY();
	(void) (MemoryContextSwitchTo(parent), MemoryContextDelete(cx), table_close(heap, NoLock));
}
List *sift_scope_index_predicate(Oid indexoid) {
	Relation idx = index_open(indexoid, AccessShareLock);
	List *pred = list_copy(RelationGetIndexPredicate(idx));
	return index_close(idx, AccessShareLock), pred;
}
#ifdef SIFT_TESTING
static void probe_journals_cb(void *arg) { CF_CALL(((void **) arg)[0], sift_rs_scope_probe_open_close(((void **) arg)[0], (int) (uintptr_t) ((void **) arg)[1], ((void **) arg)[2], &_sift_eb)); }
int sift_scope_journals_probe(Relation index, int scope, int fail_at, bool *failed) {
	int counted = 0;
	void *a[3] = {index, (void *) (uintptr_t) scope, &counted};
	(void) ((*failed = false), sift_rs_scope_probe_arm(fail_at));
	ErrorData *e = sift_run_in_subxact(probe_journals_cb, a, NULL, NULL, 0);
	return e ? (FreeErrorData(e), (*failed = true), counted) : counted;
}
#endif
/* The scope option of the sift_col index or sift_table owner and the table it is over, from the catalogs alone: owner may be dropped or rebuilt meanwhile, so nothing is opened or locked */
static char *owner_scope_text(Oid owner, Oid am, Oid *fact) {
	HeapTuple itup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(owner));
	if (!HeapTupleIsValid(itup))
		return NULL;
	Form_pg_index ix = (Form_pg_index) GETSTRUCT(itup);
	*fact = ix->indrelid;
	AttrNumber member = ix->indnatts > 0 ? ix->indkey.values[0] : InvalidAttrNumber;
	HeapTuple ctup = ix->indisvalid && ix->indisready ? SearchSysCache1(RELOID, ObjectIdGetDatum(owner)) : NULL;
	ReleaseSysCache(itup);
	if (!HeapTupleIsValid(ctup))
		return NULL;
	Oid owner_am = ((Form_pg_class) GETSTRUCT(ctup))->relam;
	bool isnull;
	Datum opts = SysCacheGetAttr(RELOID, ctup, Anum_pg_class_reloptions, &isnull);
	char *text = NULL;
	if (!isnull && (owner_am == am || owner_am == sift_catalog()->scope_am)) {
		const char *opt = owner_am == sift_catalog()->scope_am ? "pairs" : "scope";
		foreach_node(DefElem, d, untransformRelOptions(opts))
			if (strcmp(d->defname, opt) == 0)
				text = defGetString(d);
	}
	ReleaseSysCache(ctup);
	if (text == NULL || owner_am != sift_catalog()->scope_am)
		return text;
	char *attname = member > 0 ? get_attname(*fact, member, true) : NULL;
	return attname != NULL ? psprintf("_scope: %s -> %s", quote_identifier(attname), text) : NULL;
}
static void scope_leaf_op(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 1) {
		const SiftScopeSpec *s = c->p[1];
		const SiftScopeRel *r = s ? (w == 0 ? &s->rel : w == 1 ? s->joined : s->via) : NULL;
		SiftScopeSpecs *sp = c->p[0] ? sift_scope_specs(c->p[0]) : NULL;
		(void) ((c->p[2] = sp), (c->i[1] = sp ? sp->n : 0), (c->p[3] = sp && w >= 0 && w < sp->n ? sp->s[w] : (void *) r));
		if (r)
			(void) ((c->p[4] = (void *) (c->b[3] ? s->key_name : r->schema)), (c->p[5] = (void *) (c->b[3] ? s->fk : r->name)), (c->u[0] = (uintptr_t) r->a), (c->u[1] = (uintptr_t) r->b), (c->u[2] = (uintptr_t) r->index_name), (c->u[3] = (uintptr_t) s->text), (c->u[4] = (uintptr_t) s->cols), (c->d[0] = s->max_multiplicity), (c->b[0] = r->index_name != NULL), (c->b[1] = s->joined != NULL), (c->b[2] = s->cols != NIL));
	} else if (op == 3) {
		Relation rel = c->p[0];
		Oid rid = RelationGetRelid(rel), role = GetUserId();
		AttrNumber a = (AttrNumber) w;
		Form_pg_attribute fa = a > 0 ? TupleDescAttr(RelationGetDescr(rel), a - 1) : NULL;
		(void) ((c->b[0] = a > 0 && sift_attr_is_virtual(fa)), (c->b[1] = pg_class_aclcheck(rid, role, ACL_SELECT) == ACLCHECK_OK || (a > 0 && pg_attribute_aclcheck(rid, a, role, ACL_SELECT) == ACLCHECK_OK)), (c->b[2] = check_enable_rls(rid, InvalidOid, true) == RLS_ENABLED), (c->b[3] = rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP), (c->p[1] = a > 0 ? (void *) sift_keymap_column_refusal(fa->atttypid, fa->attcollation) : NULL), (c->p[2] = a > 0 ? format_type_be(fa->atttypid) : (void *) GetUserNameFromId(role, false)), (c->p[3] = (void *) get_namespace_name(RelationGetNamespace(rel))), (c->u[0] = a > 0 ? fa->atttypid : 0), (c->i[1] = rel->rd_rel->relispartition), (c->i[2] = rel->rd_rel->relrowsecurity));
	} else if (op == 5) {
		if (!btree_memo_hooked && (btree_memo_hooked = true))
			sift_syscache_register(RELOID, btree_memo_inval, 0);
		(void) ((c->u[2] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid) c->u[0]))), (c->u[3] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((Oid) c->u[1]))));
	} else if (op == 6) {
		List *pred = sift_scope_index_predicate((Oid) c->u[0]);
		(void) ((c->p[2] = pred), (c->p[3] = pred != NIL && c->p[1] ? deparse_expression((Node *) make_ands_explicit(pred), deparse_context_for(RelationGetRelationName((Relation) c->p[1]), RelationGetRelid((Relation) c->p[1])), false, false) : NULL));
		if (c->b[0]) {
			Bitmapset *atts = NULL;
			int x = -1, n = 0;
			int16 *arr = palloc(32 * sizeof(int16));
			pull_varattnos((Node *) pred, 1, &atts);
			while ((x = bms_next_member(atts, x)) >= 0 && n < 32)
				arr[n++] = x + FirstLowInvalidHeapAttributeNumber;
			(void) ((c->p[4] = arr), (c->i[1] = n));
		}
	} else if (op == 7) {
		if (w == 4) {
			Relation rel = c->p[0], ei = c->p[1], par = table_open(ei->rd_index->indrelid, AccessShareLock);
			(void) (sift_phase_visit(sift_resource_id(col_journal_connect, keep_parent_key_visits, count)), (c->u[0] = sift_f2_journal_bind_lock(par, ei, sift_conn_parent_key(rel, ei->rd_index->indrelid), "connect").unique_oid), table_close(par, NoLock));
		} else if (w == 6) {
			SIFT_PLAN_COUNT(btrees);
		} else if (w == 8) {
			int n = list_length(c->p[0]), k = 0;
			const char **arr = n > 0 ? palloc(n * sizeof(const char *)) : NULL;
			foreach_ptr(char, nm, (List *) c->p[0])
				arr[k++] = nm;
			(void) ((c->p[1] = arr), (c->i[1] = n));
		} else
			(void) (w == 0 ? (int) (uintptr_t) (c->p[0] = sift_scope_keystore_needs(c->p[0], c->p[1], (AttrNumber) c->i[1], (AttrNumber) c->i[2])) : w == 1 ? (sift_keystore_ensure_all(c->p[0], c->p[1]), list_free_deep(c->p[0]), 0) : w == 2 ? (sift_col_set_option(c->p[0], "scope", c->p[1]), 0) : w == 3 ? ((c->b[0] = is_pair_btree(c->p[0], (AttrNumber) c->i[1], (AttrNumber) c->i[2])), (c->b[1] = ((Relation) c->p[0])->rd_index->indisunique)) : w == 5 ? (int) (uintptr_t) (c->p[2] = (void *) sift_col_index_ref(c->p[0])) : w == 7 ? (int) (c->u[1] = IndexGetRelation((Oid) c->u[0], c->b[0])) : (int) (c->u[1] = sift_catalog()->scope_am));
	} else if (op == 8) {
		SiftCatMemo *ring = c->i[1] == 0 ? &sj_memo_ring : c->i[1] == 1 ? &sg_memo_ring : &sm_managed_ring;
		if (w == 3) {
			SiftConnStamp from = sift_scope_journal_read_stamp(c->p[0], c->p[3], c->p[4]);
			c->i[1] = c->b[0] ? (int64) sift_conn_changed_by(c->p[1], c->p[2], &from, c->p[4], (uint32) c->u[0], true, c->p[5], (SiftConnKeys *) (uintptr_t) c->u[1]) : (int64) sift_conn_vouches(c->p[1], c->p[2], &from, c->p[4]);
		} else if (w == 4) {
			const SiftConnKeys *groups = c->p[2];
			GmBuf buf = {.cap = (uint32) c->u[1], .member = (AttrNumber) c->i[2]};
			if (groups->n > 0) {
				SiftConnProbe *p = sift_conn_probe_begin_on(CurrentMemoryContext, c->p[0], (Oid) c->u[0], (AttrNumber) c->i[1], c->p[1]);
				SiftConnProbeScan sc;
				(void) (sift_conn_probe_reads(p, buf.member, InvalidAttrNumber), sift_conn_probe_open(p, &sc));
				for (uint32 i = 0; i < groups->n && !buf.over; i++)
					sift_conn_probe_key(p, &sc, groups->keys[i], member_of_group, &buf);
				sift_conn_probe_close(&sc);
			}
			(void) ((c->p[3] = buf.m), (c->u[2] = buf.n));
		} else if (w == 5) {
			Relation idx = c->p[0], heap = table_open(sift_scope_fact_oid(idx), AccessShareLock);
			uint32 n = 0;
			(void) ((c->p[4] = sift_scope_groups(heap, idx, (int) c->i[1], c->p[1], c->p[2], c->p[3], (uint32) c->u[0], &n)), table_close(heap, NoLock), (c->u[1] = n));
		} else if (w == 9) {
			int kept = 0, all = 0;
			(void) (c->b[0] ? (sift_scope_floor_get(c->p[0], (int) c->i[1], c->p[1]), 0) : c->b[1] ? (int) (c->u[0] = sift_scope_paid(c->p[0], c->p[1], (int) c->i[1])) : (sift_scope_columns(c->p[0], sift_scope_specs(c->p[0])->s[(int) c->i[1]]->key_name, &kept, &all), (c->i[2] = kept)));
		} else
			(void) (w == 0 ? (int) (c->u[0] = sift_catmemo_begin(ring)) : w == 1 ? (c->b[0] = sift_catmemo_valid(ring, c->u[0])) : w == 2 ? (int) (c->i[1] = (int64) sift_conn_take(c->p[0], c->p[1], c->p[2], c->p[3], NULL)) : w == 6 ? (int) (uintptr_t) (c->p[2] = c->i[1] == 2 ? sift_conn_tags_lazy((AttrNumber) c->i[2], groups_fill_cb, c->p[0]) : sift_conn_tags((AttrNumber) c->i[2], c->p[0], (uint32) c->u[0], c->p[1])) : w == 7 ? (LockRelationOid(RelationGetRelid((Relation) c->p[1]), ShareUpdateExclusiveLock), (void) sift_conn_enable(c->p[0], c->p[1], c->b[0], (AttrNumber) c->i[1]), 0) : w == 8 ? (int) (uintptr_t) (c->p[1] = c->b[0] ? (UnregisterSnapshot(c->p[0]), NULL) : RegisterSnapshot(IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot())) : c->i[1] == 0 ? (sift_cache_register(&groups_kind), 0) : (int) (c->d[0] = sift_conn_rows_of(c->p[0])));
	} else if (op == 10) {
		Oid fact = InvalidOid;
		const char *text = owner_scope_text((Oid) c->u[0], ((Relation) c->p[1])->rd_rel->relam, &fact);
		const char *err = NULL;
		SiftScopeSpecs *specs = text != NULL && strcmp(text, "off") != 0 ? sift_scope_parse(text, &err) : NULL;
		c->u[1] = fact;
		c->i[1] = specs != NULL ? specs->n : 0;
		c->p[2] = specs != NULL ? specs->s : NULL;
	} else if (op == 9) {
		if (w == 2) {
			Relation rel = c->p[1];
			Oid relid = RelationGetRelid(rel);
			const char *m = c->p[2], *k = c->p[3];
			bool empty = c->b[0];
			char *name = c->p[5] ? c->p[5] : ChooseRelationName(RelationGetRelationName(rel), psprintf("%s_%s", m, k), JOURNAL_LABEL, RelationGetNamespace(rel), false);
			IndexStmt *stmt = makeNode(IndexStmt);
			IndexElem *em = makeNode(IndexElem), *ek = makeNode(IndexElem);
			(void) ((em->name = pstrdup(m)), (ek->name = pstrdup(k)), (stmt->idxname = name), (stmt->relation = makeRangeVar(get_namespace_name(RelationGetNamespace(rel)), pstrdup(RelationGetRelationName(rel)), -1)), (stmt->accessMethod = "sift_col"), (stmt->indexParams = list_make2(em, ek)), (stmt->options = list_make2(makeDefElem("track_changes", (Node *) makeString("ctid"), -1), makeDefElem("connect", (Node *) makeString("off"), -1))), (stmt = transformIndexStmt(relid, stmt, c->p[4])), (c->p[5] = name));
			JournalProgress prog = jprog_save();
			ObjectAddress addr;
			(void) ((sift_col_journal_empty = empty), (sift_new_format_journal = true));
			PG_TRY();
			{
				addr = sift_create_index(relid, stmt);
			}
			PG_FINALLY();
			{
				sift_col_journal_empty = sift_new_format_journal = false;
			}
			PG_END_TRY();
			(void) (jprog_restore(&prog), CommandCounterIncrement());
			if (empty) {
				MemoryContext cx = PortalContext ? PortalContext : TopTransactionContext;
				PendingJournal *p = MemoryContextAlloc(cx, sizeof(PendingJournal));
				(void) (sift_index_set_state(addr.objectId, INDEX_DROP_CLEAR_VALID), CommandCounterIncrement(), sift_xact_touch(), (!pending_hooked && (pending_hooked = true) ? (sift_subxact_callback(journal_subxact, NULL), 0) : 0), (*p = (PendingJournal) {addr.objectId, {journal_gone, p, NULL}}), sift_rs_f2b_pending_journal_add(addr.objectId, GetCurrentSubTransactionId()), MemoryContextRegisterResetCallback(cx, &p->gone));
			}
			(void) (sift_col_track_made(addr.objectId), CreateComments(addr.objectId, RelationRelationId, 0, psprintf(JOURNAL_COMMENT, RelationGetRelationName(rel), m, k)), (c->u[0] = addr.objectId));
		} else if (w == 10) {
			Relation rel = c->p[1];
			c->p[5] = ChooseRelationName(RelationGetRelationName(rel), psprintf("%s_%s", (const char *) c->p[2], (const char *) c->p[3]), JOURNAL_LABEL, RelationGetNamespace(rel), false);
		} else if (w == 3) {
			Relation drel = table_open(DescriptionRelationId, AccessShareLock);
			ScanKeyData key[2];
			int n = 0, cap = 0;
			Oid *arr = NULL;
			ScanKeyInit(&key[0], Anum_pg_description_classoid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
			ScanKeyInit(&key[1], Anum_pg_description_objsubid, BTEqualStrategyNumber, F_INT4EQ, Int32GetDatum(0));
			SysScanDesc scan = systable_beginscan(drel, InvalidOid, false, NULL, 2, key);
			HeapTuple tup;
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				Form_pg_description d = (Form_pg_description) GETSTRUCT(tup);
				bool nl;
				Datum ds = heap_getattr(tup, Anum_pg_description_description, RelationGetDescr(drel), &nl);
				if (!nl && sift_rs_f2b_managed_journal_comment(TextDatumGetCString(ds)) && get_rel_relkind(d->objoid) == RELKIND_INDEX) {
					if (n == cap)
						SIFT_REGROW(arr, (cap = Max(8, cap * 2)) * sizeof(Oid));
					arr[n++] = d->objoid;
				}
			}
			(void) (systable_endscan(scan), table_close(drel, AccessShareLock), (c->p[0] = arr), (c->u[0] = n));
		} else if (w == 5 || w == 6) {
			List *group = NIL;
			for (uint64 k = 0; w == 5 && k < c->u[1]; k++)
				group = lappend_oid(group, ((const uint32 *) c->p[0])[k]);
			JournalPhase phase = {w == 5 ? "waiting for the writers of the table" : "waiting for the transactions with older snapshots", w == 5 ? linitial_oid(group) : InvalidOid};
			ErrorContextCallback cb = {.previous = error_context_stack, .callback = jphase_ctx, .arg = &phase};
			error_context_stack = &cb;
			PG_TRY();
			{
				if (w == 5) {
					(void) (LockRelationOid((Oid) c->u[0], ShareUpdateExclusiveLock), sift_col_drain_writers((Oid) c->u[0], ShareLock));
#ifdef SIFT_TESTING
					sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL);
#endif
					phase.what = "filling";
					Snapshot snap = RegisterSnapshot(GetLatestSnapshot());
					JournalProgress prog = jprog_save();
					(void) (PushActiveSnapshot(snap), sift_scope_journal_fill((Oid) c->u[0], group, snap), jprog_restore(&prog), PopActiveSnapshot());
					if (!TransactionIdIsValid((TransactionId) c->u[2]) || TransactionIdFollows(snap->xmin, (TransactionId) c->u[2]))
						c->u[2] = snap->xmin;
					UnregisterSnapshot(snap);
				} else
					WaitForOlderSnapshots((TransactionId) c->u[0], false);
			}
			PG_FINALLY();
			{
				error_context_stack = cb.previous;
			}
			PG_END_TRY();
			if (w == 5)
				list_free(group);
			else
				for (uint64 i = 0; i < c->u[1]; i++)
					(void) (sift_index_set_state(((const uint32 *) c->p[0])[i], INDEX_CREATE_SET_VALID), CommandCounterIncrement());
		} else if (w == 9) {
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL_LOCK);
#endif
		} else {
			List *jp = w == 7 ? RelationGetIndexPredicate(c->p[0]) : NIL;
			(void) (w == 0 ? (int) (uintptr_t) (c->p[0] = GetComment((Oid) c->u[0], RelationRelationId, 0)) : w == 1 ? (c->b[0] = object_ownercheck(RelationRelationId, (Oid) c->u[0], GetUserId())) : w == 4 ? (c->b[0] = sift_conn_children((Oid) c->u[0]) != NIL || sift_scope_users((Oid) c->u[0]) != NIL) : w == 7 ? (c->b[0] = jp == NIL || predicate_implied_by(jp, c->p[1], false)) : (int) (c->i[1] = sift_conn_journal_tagatt(c->p[0])));
		}
	}
}
SiftStatus sift_cm_scope_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, scope_leaf_op(op, c)); }
