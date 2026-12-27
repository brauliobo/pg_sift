#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/multixact.h"
#include "catalog/storage.h"
#include "col/ffi.h"
#include "commands/tablespace.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/maint/maint.h"
#include "utils/wait_event.h"

extern const TableAmRoutine *sift_tbl_routine(void);
extern void sift_rs_ks_tam_fns(void **fns);
PG_FUNCTION_INFO_V1(sift_values_handler);
PG_FUNCTION_INFO_V1(sift_col_value_store_drop_unused);

static TableAmRoutine vs_methods;
typedef struct KsDictInfo
{
	MemoryContext mcxt;
	uint32 n;
	bool stored_order;
	Size nbytes;
} KsDictInfo;
typedef struct KsDirEditArg
{
	SiftSegEntry neu;
	uint64 old[4];
	int nold;
} KsDirEditArg;
static TableScanDesc
vs_scan_begin(Relation rel, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p,
              uint32 f)
{
	TableScanDesc sc = palloc0(sizeof(TableScanDescData));
	*sc = (TableScanDescData){.rs_rd = rel, .rs_snapshot = s, .rs_flags = f, .rs_parallel = p};
	return sc;
}

static void
vs_scan_end(TableScanDesc sc)
{
	if (sc->rs_flags & SO_TEMP_SNAPSHOT)
		UnregisterSnapshot(sc->rs_snapshot);
	pfree(sc);
}

static bool
vs_getnext(TableScanDesc sc, ScanDirection d, TupleTableSlot *sl)
{
	ExecClearTuple(sl);
	return false;
}

static void
vs_new_loc(Relation rel, const RelFileLocator *nl, char pers, TransactionId *fx, MultiXactId *mm)
{
	if (!RelFileLocatorEquals(rel->rd_locator, *nl) && RelationGetNumberOfBlocks(rel) > 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
		                errmsg("\"%s\" is a scope key store, managed by sift",
		                       RelationGetRelationName(rel)),
		                errhint("Create or drop the scope indexes of its table instead.")));
	sift_tbl_routine()->relation_set_new_filelocator(rel, nl, pers, fx, mm);
}

static void
vs_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox,
           SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv,
           double *trd)
{
	*nt = *tv = *trd = 0;
	*xc = ox;
	*mc = GetOldestMultiXactId();
	FlushRelationBuffers(o);
	RelationCopyStorage(RelationGetSmgr(o), RelationGetSmgr(n), MAIN_FORKNUM,
	                    n->rd_rel->relpersistence);
}

static void
vs_est(Relation r, int32 *aw, BlockNumber *p, double *t, double *av)
{
	*p = RelationGetNumberOfBlocks(r);
	*t = *av = 0;
}

Datum
sift_values_handler(PG_FUNCTION_ARGS)
{
	if (vs_methods.type != T_TableAmRoutine)
	{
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

Datum
sift_col_value_store_drop_unused(PG_FUNCTION_ARGS)
{
	SIFT_RS_CALL(NULL, sift_rs_ks_drop_unused(&_sift_eb));
	PG_RETURN_VOID();
}

static uint64
ks_oldest_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_ks_cache_oldest();
}

static bool
ks_evict_cb(void *ctx pg_attribute_unused())
{
	return sift_rs_ks_cache_evict();
}

static const SiftCacheKind ks_runs_kind = {"col_keystore_view", ks_oldest_cb, ks_evict_cb, NULL};
static void
ks_layout_xact_cb(XactEvent ev, void *a)
{
	SIFT_RS_CALL(NULL, sift_rs_ks_layout_xact((int) ev, &_sift_eb));
}

static void
ks_drop_subxact_cb(SubXactEvent ev, SubTransactionId s, SubTransactionId p, void *a)
{
	sift_rs_ks_drop_subxact((int) ev, s, p);
}

static void
ks_dir_edit_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page x, void *arg)
{
	int ns = d->nsegs;
	uint64 ng = m->next_gen;
	sift_rs_ks_dir_edit_apply(d->segs, &ns, &ng, arg);
	d->nsegs = ns;
	m->next_gen = ng;
}

static int
ks_hdr_extents(Relation rel, const SiftSegEntry *e, SiftExtent *out)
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

void
sift_ks_cache_register(void)
{
	sift_cache_register(&ks_runs_kind);
}

bool
sift_ks_cache_resync_commit(MemoryContext mcxt)
{
	sift_cache_resync_context(mcxt);
	return sift_cache_commit();
}

void
sift_ks_visit(int which)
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

SiftStatus
sift_ks_open_rel_try(Oid store, LOCKMODE lock, Relation *rel_out, MemoryContext *view_cx_out,
                     SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Relation rel = table_open(sift_rel_must_exist(store), lock);
		if (!sift_keystore_is_store(store))
			ereport(ERROR,
			        (errcode(ERRCODE_WRONG_OBJECT_TYPE),
			         errmsg("\"%s\" is not a scope key store", RelationGetRelationName(rel))));
		*rel_out = rel;
		*view_cx_out =
		    AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_close_rel_try(Relation rel, MemoryContext view_cx, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		sift_cache_delete_context(view_cx);
		table_close(rel, NoLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_rel_uninitialized_try(Relation rel, bool *uninitialized, SiftErrBuf *eb)
{
	CF_TRY(eb, *uninitialized = sift_maint_file_is_new(rel) && RelationGetNumberOfBlocks(rel) == 0);
}

SiftStatus
sift_ks_empty_dir(SiftDirSnapshot **snap, SiftSegEntry **segs, int *nsegs, uint64 *version,
                  SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		*snap = sift_dir_alloc(0);
		*segs = (*snap)->segs;
		*nsegs = (*snap)->nsegs;
		*version = (*snap)->version;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_seg_extents_try(Relation rel, const SiftSegEntry *e, SiftExtent *ext_out, int *n_out,
                        SiftErrBuf *eb)
{
	CF_TRY(eb, *n_out = ks_hdr_extents(rel, e, ext_out));
}

void
sift_ks_cdict_info(const SiftCDict *dict, KsDictInfo *out)
{
	*out = (KsDictInfo){dict->mcxt, dict->n, dict->stored_order, dict->nbytes};
}

SiftStatus
sift_ks_read_run_try(Relation rel, const SiftSegEntry *e, MemoryContext view_cx, uint8 *head,
                     uint32 *header, SiftCDict **dict, KsDictInfo *info, bool *admitted,
                     SiftErrBuf *eb)
{
	SiftStreamReader sr = {0};
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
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
	if (status != SIFT_STATUS_OK && sr.index != NULL)
	{
		if (sr.locked && BufferIsValid(sr.buf) && !BufferIsLocal(sr.buf))
			HOLD_INTERRUPTS();
		sift_sr_release(&sr);
	}
	return status;
}

SiftStatus
sift_ks_cdict_create_try(const char *name, MemoryContext *cx, SiftCDict **dict, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		*cx = sift_mem_allocset_create(CurrentMemoryContext, name);
		*dict = sift_cdict_create(*cx);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_cdict_intern_try(SiftCDict *dict, const char *s, uint32 len, uint32 *code, SiftErrBuf *eb)
{
	CF_TRY(eb, *code = sift_cdict_intern(dict, s, len));
}

SiftStatus
sift_ks_write_segment(SiftWriteTarget *wt, SiftCDict *dict, const SiftCcPolicy *pol,
                      const uint8 *head, StringInfo out, bool bulk, uint64 gen, uint32 n,
                      uint32 flags, uint32 *blk, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{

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
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_publish_segment(Relation rel, SiftExtent *release, int nrelease, const uint64 *old,
                        int nold, uint64 gen, uint32 blk, uint8 format, uint32 n, uint32 lo,
                        uint32 bytes, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{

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
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_abort_segment(SiftWriteTarget *wt, SiftErrBuf *eb)
{
	CF_TRY(eb, sift_wt_abort(wt));
}

SiftStatus
sift_ks_lock_extend_try(Relation rel, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		(void) GetCurrentTransactionId();
		sift_extension_lock(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_try_merge_lock_try(Relation rel, bool *got, SiftErrBuf *eb)
{
	CF_TRY(eb, *got = ConditionalLockPage(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, ExclusiveLock));
}

SiftStatus
sift_ks_test_intern_gate_try(SiftErrBuf *eb)
{
	CF_TRY(eb, SIFT_TEST_GATE(sift_test_intern_gate, 12));
}

int
sift_ks_member_hash_bits(void)
{
#ifdef SIFT_TESTING
	return sift_test_member_hash_bits;
#else
	return 0;
#endif
}

SiftStatus
sift_ks_repalloc_try(void *ptr_v, Size bytes, void **out, SiftErrBuf *eb)
{
	CF_TRY(eb, *out = repalloc(ptr_v, bytes));
}

int64
sift_ks_limit_dict_entry(int64 def)
{
	return sift_limit_or(dict_entry, def);
}

int64
sift_ks_limit_codes(int64 def)
{
	return sift_limit_or(key_store_codes, def);
}

int
sift_ks_drop_page_events(void)
{
	SiftPhaseInputs in = sift_phase_inputs();
	return sift_resource_bound(sift_resource_id(col_index_drop_cleanup, page_events, count), &in)
	    .value;
}

SiftStatus
sift_ks_drop_file_open_try(File *fd, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		ResourceOwner saved = CurrentResourceOwner;
		PrepareTempTablespaces();
		CurrentResourceOwner = TopTransactionResourceOwner;
		*fd = OpenTemporaryFile(false);
		CurrentResourceOwner = saved;
	}
	SIFT_HOST_CATCH();
	return status;
}

static void
ks_check_io(ssize_t transferred, Size expected, const char *action)
{
	if (transferred != (ssize_t) expected)
		ereport(ERROR,
		        (errcode(ERRCODE_IO_ERROR), errmsg("could not %s index drop events: %m", action)));
}

SiftStatus
sift_ks_drop_file_write_try(File fd, const uint64 *data, Size n, uint64 offset_elems,
                            SiftErrBuf *eb)
{
	Size bytes = n * sizeof(uint64);
	off_t offset = offset_elems * sizeof(uint64);

	CF_TRY(eb, ks_check_io(FileWrite(fd, (void *) data, bytes, offset, WAIT_EVENT_BUFFILE_WRITE),
	                       bytes, "write"));
}

SiftStatus
sift_ks_drop_file_read_try(File fd, uint64 *data, Size n, uint64 offset_elems, SiftErrBuf *eb)
{
	Size bytes = n * sizeof(uint64);
	off_t offset = offset_elems * sizeof(uint64);

	CF_TRY(eb,
	       ks_check_io(FileRead(fd, data, bytes, offset, WAIT_EVENT_BUFFILE_READ), bytes, "read"));
}

void
sift_ks_drop_file_close(File fd)
{
	FileClose(fd);
}

bool
sift_ks_is_subxact_xid_current(TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid);
}

SubTransactionId
sift_ks_current_subxid(void)
{
	return GetCurrentSubTransactionId();
}

bool
sift_ks_recovery_in_progress(void)
{
	return RecoveryInProgress();
}

bool
sift_ks_top_xid_valid(void)
{
	return TransactionIdIsValid(GetTopTransactionIdIfAny());
}

bool
sift_ks_binary_upgrade(void)
{
	return IsBinaryUpgrade;
}

bool
sift_ks_xact_is_end(int event)
{
	return sift_xact_is_end((XactEvent) event);
}

bool
sift_ks_xact_is_pre_end(int event)
{
	return sift_xact_is_pre_end((XactEvent) event);
}

void
sift_ks_register_callbacks(void)
{
	sift_xact_callback(ks_layout_xact_cb, NULL);
	sift_subxact_callback(ks_drop_subxact_cb, NULL);
}

SiftStatus
sift_ks_note_drop_xid_try(TransactionId *xid, SiftErrBuf *eb)
{
	CF_TRY(eb, *xid = IsSubTransaction() ? GetCurrentTransactionId() : InvalidTransactionId);
}

SiftStatus
sift_ks_finish_drops_begin_try(SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		PushActiveSnapshot(GetTransactionSnapshot());
		sift_scope_journal_drop_unused();
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_ks_finish_drops_end_try(SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		PopActiveSnapshot();
		CommandCounterIncrement();
	}
	SIFT_HOST_CATCH();
	return status;
}
