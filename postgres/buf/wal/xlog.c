/*
 * host_pg/f2_del_uniq_pg.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API leaf
 * primitives for Format 2 deletion vectors, pending deletes, and unique indexes.
 *
 * Replaces f2_del_pg.c, f2_del_pg_bulk.c, f2_del_pg_ops.c, and f2_uniq_pg.c.
 * Zero longjmp crosses a Rust stack frame.
 */
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "postgres.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "access/xlogutils.h"
#include "catalog/index.h"
#include "executor/executor.h"
#include "storage/predicate.h"
#include "utils/acl.h"
#include "utils/rls.h"
#include "col/f2/f2.h"
#include "col/f2/part/ffi.h"
#include "core/runtime.h"
#include "core/sift.h"
#include "utils/hsearch.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "postgres/requests.h"
#include "postgres/callbacks/buf.h"

typedef struct FilterKey
{
	uint64		part_id;
	RelFileLocator locator;
} FilterKey;

typedef struct FilterEntry
{
	FilterKey	key;
	void	   *filter;
	SiftCacheLruNode node;
} FilterEntry;

static inline void
sift_uniq_filter_forget(SiftCacheLru *cache, const RelFileLocator *locator)
{
	dlist_mutable_iter iter;

	if (cache->htab == NULL)
		return;
	SIFT_LINEAR_WALK(walk, hash_get_num_entries(cache->htab));
	dlist_foreach_modify(iter, &cache->lru)
	{
		FilterEntry *e = dlist_container(FilterEntry, node.lru, iter.cur);
		SIFT_WALK_STEP(walk);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			sift_cache_lru_remove(cache, e);
	}
}

extern bool sift_vm_rmgr_active(void);
#define sift_r3_uniq_shm_on_exit ((void (*)(void)) sift_vtbl_f2_storage_host_pg[315])
#define sift_r3_uniq_shm_on_xact_end ((void (*)(void)) sift_vtbl_f2_storage_host_pg[317])
#define sift_r3_uniq_shm_on_subxact ((void (*)(bool is_abort, SubTransactionId mySubid, SubTransactionId parentSubid)) sift_vtbl_f2_storage_host_pg[316])
#define DU_C(T, x) ((const T *) (x))
#define DU_M(T, x) ((T *) (x))
#define PD(p) ((SiftPendDelPageData *) SiftPageGetData(p))

struct SiftDvAppend {
	SiftDvHeaderData header;
	SiftDvCoverage cov;
	uint32		oldlen;
	bool		has_cov;
	uint32		cov_bytes;
	char		data[FLEXIBLE_ARRAY_MEMBER];
};

typedef struct DuPdWrite {
	SiftXlog	x;
	Buffer		buf[MAX_GENERIC_XLOG_PAGES];
	int			nlocked;
} DuPdWrite;
StaticAssertDecl(sizeof(SnapshotData) <= 256, "SnapshotData fits in Rust stack buffer");
StaticAssertDecl(sizeof(ScanKeyData) <= 80, "ScanKeyData fits in Rust stack buffer");
extern void sift_pg_f2_du_fast_pg(uint32 op, DeleteMetadata *r);
extern void sift_pg_f2_du_fast_sift(uint32 op, DeleteMetadata *r);
extern SiftStatus sift_pg_f2_du_op_vis(WriteDeletes *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_du_op_del1(WriteDeletes *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_du_op_del2(WriteDeletes *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_du_op_uniq(uint32 op, UniqueIndex *r, SiftErrBuf *err);
#ifdef SIFT_TESTING
extern uint64 sift_test_dv_v2_neg_hits;
extern uint64 sift_test_dv_full_loads;
static uint64 du_image_walks = 0;
uint64		sift_test_dv_appended = 0;
uint64		sift_test_dv_v2_neg_hits = 0;
uint64		sift_test_dv_full_loads = 0;
uint64		sift_pend_del_reads = 0;
PG_FUNCTION_INFO_V1(sift_test_f2_dv_counters);
Datum
sift_test_f2_dv_counters(PG_FUNCTION_ARGS) {
	Datum		counters[] = {Int64GetDatum(du_image_walks), Int64GetDatum(sift_test_dv_appended)};
	du_image_walks = 0;
	sift_test_dv_appended = 0;
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(counters, lengthof(counters), INT8OID));
}
PG_FUNCTION_INFO_V1(sift_test_f2_cddir_dv_v2_counters);
Datum
sift_test_f2_cddir_dv_v2_counters(PG_FUNCTION_ARGS) {
	Datum		counters[] = {Int64GetDatum(sift_test_cddir_v2_neg_hits), Int64GetDatum(sift_test_cddir_dsm_hits), Int64GetDatum(sift_test_dv_v2_neg_hits), Int64GetDatum(sift_test_dv_full_loads)};
	sift_test_cddir_v2_neg_hits = 0;
	sift_test_cddir_dsm_hits = 0;
	sift_test_dv_v2_neg_hits = 0;
	sift_test_dv_full_loads = 0;
	PG_RETURN_ARRAYTYPE_P(construct_array_builtin(counters, lengthof(counters), INT8OID));
}
#endif
static bool
du_horizon_committed(void *ctx, TransactionId xmax) {
	SiftHorizonStatus st = sift_xid_horizon_status(&((SiftDvHorizon *) ctx)->hc, xmax);
	return st == SIFT_H_COMMITTED_OLD || st == SIFT_H_COMMITTED_NEW;
}
static FullTransactionId
du_horizon_fxid(void *ctx, TransactionId xmax) {
	return sift_xid_fxid_at(((SiftDvHorizon *) ctx)->hc.next, xmax);
}
void
sift_dvd_horizon_open(SiftDvHorizon *h) {
	sift_xid_horizon_init(&h->hc, InvalidFullTransactionId);
	h->ops = (SiftDvOps) {.ctx = h, .committed = du_horizon_committed, .fxid = du_horizon_fxid};
}
static pg_noinline void
du_write_queued_try(Relation rel, const SiftDvQPage *q, int nq, SiftXlog *x, uint32 holdoff) {
	PG_TRY();
	{
		*x = sift_xlog_start(rel);
		for (int i = 0; i < nq; i++) {
			Page		pg = sift_xlog_register(x, sift_blk_new(rel, q[i].blk), GENERIC_XLOG_FULL_IMAGE);
			sift_page_init_part(pg, SIFT_PT_DELVEC, q[i].gen, q[i].part_id);
			if (q[i].n > 0)
				memcpy(SiftPageGetData(pg), q[i].bytes, q[i].n);
			SiftPageSetUsed(pg, q[i].n);
		}
		sift_xlog_done(x);
		sift_maint_written((uint64) nq * BLCKSZ);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}
static void
du_write_queued(Relation rel, const SiftDvQPage *q, int nq) {
	SiftXlog	x = {0};
	du_write_queued_try(rel, q, nq, &x, InterruptHoldoffCount);
}
static pg_noinline void
du_dv_write_streams_guarded(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *local_guard) {
	PG_TRY();
	{
		sift_dv_write_streams_body(rel, part_id, streams, descs, n, local_guard, du_write_queued);
	}
	PG_CATCH();
	{
		HOLD_INTERRUPTS();
		sift_uncommitted_guard_abort_quiet(local_guard);
		RESUME_INTERRUPTS();
		PG_RE_THROW();
	}
	PG_END_TRY();
}
void
sift_dv_write_streams(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *guard) {
	if (guard != NULL)
		sift_dv_write_streams_body(rel, part_id, streams, descs, n, guard, du_write_queued);
	else {
		SiftUncommittedGuard local_guard;
		sift_uncommitted_guard_init(&local_guard, rel);
		du_dv_write_streams_guarded(rel, part_id, streams, descs, n, &local_guard);
		sift_uncommitted_guard_disarm(&local_guard);
	}
}

Buffer
sift_pd_lock_page(Relation rel, BlockNumber blk, uint32 part_id, int lockmode) {
	Buffer		buf = sift_blk_read(rel, blk, lockmode);
	Page		page = BufferGetPage(buf);
	int			held = (int) ((SiftPageGetUsed(page) - offsetof(SiftPendDelPageData, recs)) / sizeof(SiftPendDelRec));
	sift_page_expect(rel, page, blk, SIFT_PT_PEND_DEL, 0, part_id);
	if (PD(page)->magic != SIFT_PEND_DEL_MAGIC || !sift_page_sum_ok(page) ||
		SiftPageGetUsed(page) < offsetof(SiftPendDelPageData, recs) ||
		held > (int) SIFT_PEND_DEL_CAP || held > PD(page)->nrecs)
		SIFT_CORRUPT(rel, "Block %u: the pending deletes of partition %u are damaged.", blk, part_id);
	return buf;
}

void
sift_pd_xlog_append(Relation rel, Buffer buf, const SiftXlPdAppend *rec, const SiftPendDelRec *enc) {
	Page		page = BufferGetPage(buf);
	START_CRIT_SECTION();
	sift_pd_apply(page, rec, enc);
	MarkBufferDirty(buf);
	if (RelationNeedsWAL(rel)) {
		XLogBeginInsert();
		XLogRegisterBuffer(0, buf, rec->is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		XLogRegisterData((char *) rec, sizeof(*rec));
		if (rec->held > 0)
			XLogRegisterBufData(0, (char *) enc, (Size) rec->held * sizeof(SiftPendDelRec));
		PageSetLSN(page, XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND));
	}
	END_CRIT_SECTION();
}

static pg_noinline void
du_write_pd_batch(Relation rel, DuPdWrite *volatile w, const SiftMetaNew *meta, SiftXlPdAppend *recs, const SiftPendDelRec **enc, int n) {
	uint32		holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		if (sift_vm_rmgr_active()) {
			Assert(n <= MAX_GENERIC_XLOG_PAGES);
			for (int i = 0; i < n; i++)
				w->buf[w->nlocked++] = sift_blk_new(rel, meta[i].blk);
			recs[0].is_new = n;
			START_CRIT_SECTION();
			for (int i = 0; i < n; i++) {
				sift_pd_apply(BufferGetPage(w->buf[i]), &recs[i], enc[i]);
				MarkBufferDirty(w->buf[i]);
			}
			if (RelationNeedsWAL(rel)) {
				XLogRecPtr	lsn;
				XLogBeginInsert();
				XLogRegisterData((char *) recs, (Size) n * sizeof(SiftXlPdAppend));
				for (int i = 0; i < n; i++) {
					XLogRegisterBuffer((uint8) i, w->buf[i], REGBUF_WILL_INIT);
					if (recs[i].held > 0)
						XLogRegisterBufData((uint8) i, (char *) enc[i], (Size) recs[i].held * sizeof(SiftPendDelRec));
				}
				lsn = XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_PD_APPEND);
				for (int i = 0; i < n; i++)
					PageSetLSN(BufferGetPage(w->buf[i]), lsn);
			}
			END_CRIT_SECTION();
			while (w->nlocked > 0)
				UnlockReleaseBuffer(w->buf[--w->nlocked]);
		}
		else {
			w->x = sift_xlog_start(rel);
			for (int i = 0; i < n; i++)
				sift_pd_apply(sift_xlog_register(&w->x, sift_blk_new(rel, meta[i].blk), GENERIC_XLOG_FULL_IMAGE), &recs[i], enc[i]);
			sift_xlog_done(&w->x);
		}
	}
	PG_CATCH();
	{
		while (w->nlocked > 0)
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, w->buf[--w->nlocked]);
		sift_xlog_catch_release(&w->x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_pd_xlog_desc(StringInfo buf, XLogReaderState *r) {
	if (XLogRecGetDataLen(r) < sizeof(SiftXlPdAppend))
		appendStringInfo(buf, "short record of %u bytes", XLogRecGetDataLen(r));
	else {
		SiftXlPdAppend rec;
		memcpy(&rec, XLogRecGetData(r), sizeof(rec));
		appendStringInfo(buf, "part %u new %u take %u held %u flags 0x%04X", rec.part_id, rec.is_new, rec.take, rec.held, rec.add_flags);
	}
}

static void
du_filter_drop(void *entry) {
	sift_cache_delete_context(*(MemoryContext *) ((FilterEntry *) entry)->filter);
}

static SiftCacheLru du_slab_filters;
static const SiftCacheKind du_slab_kind = SIFT_CACHE_LRU_KIND("col_f2_uniq_slab", &du_slab_filters);
static SiftCacheLru du_slab_filters = {.name = "sift cache unique slab filters",
									   .keysize = offsetof(FilterKey, locator) + sizeof(RelFileLocator),
									   .entrysize = sizeof(FilterEntry),
									   .node_off = offsetof(FilterEntry, node),
									   .drop = du_filter_drop,
									   .hold_in_xact = true,
									   .kind = &du_slab_kind};

static SiftCacheLru du_parts_filters;
static const SiftCacheKind du_parts_kind = SIFT_CACHE_LRU_KIND("col_f2_uniq_parts", &du_parts_filters);
static SiftCacheLru du_parts_filters = {.name = "sift cache unique parts filters",
										.keysize = offsetof(FilterKey, locator) + sizeof(RelFileLocator),
										.entrysize = sizeof(FilterEntry),
										.node_off = offsetof(FilterEntry, node),
										.drop = du_filter_drop,
										.hold_in_xact = true,
										.kind = &du_parts_kind};

static void
du_uniq_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	sift_r3_uniq_shm_on_exit();
}

static void
du_uniq_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) {
	if (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_ABORT)
		sift_r3_uniq_shm_on_xact_end();
}

static void
du_uniq_subxact_cb(SubXactEvent ev, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_r3_uniq_shm_on_subxact(ev == SUBXACT_EVENT_ABORT_SUB, mySubid, parentSubid);
}

static bool
du_part_matches(const SiftPartitionEntry *entry, void *arg) {
	const SiftF2KeyRange *r = arg;
	return sift_manifest_overlaps(entry->key_lo, entry->key_hi, r->has_lo ? r->lo : NULL, r->has_hi ? r->hi : NULL);
}

static void
du_dv_write_delta(Relation rel, const SiftPartDesc *d, const SiftDvAppend *append) {
	const SiftDvHeaderData *h = &append->header;
	const uint32 oldlen = append->oldlen;
	SiftXlog	x = sift_xlog_start(rel);
	const uint32 first = SIFT_PAYLOAD_PAGE(oldlen);
	const uint32 last = SIFT_PAYLOAD_PAGE(h->stream_len - 1);
	Page		pages[MAX_GENERIC_XLOG_PAGES];
	Page		head;
	Buffer		root;
	for (uint32 p = Max(first, 1); p <= last; p++) {
		BlockNumber blk = (BlockNumber) ((uint64) d->dv_blk + p);
		Buffer		buf = sift_blk_read(rel, blk, SIFT_BUF_LOCK_EXCLUSIVE);
		sift_page_expect(rel, BufferGetPage(buf), blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
		pages[p - first] = sift_xlog_register(&x, buf, 0);
	}
	root = sift_blk_read(rel, d->dv_blk, SIFT_BUF_LOCK_EXCLUSIVE);
	sift_page_expect(rel, BufferGetPage(root), d->dv_blk, SIFT_PT_DELVEC, d->dv_gen, SIFT_PART_ID_ANY);
#ifdef SIFT_TESTING
	const uint64 added = h->ndead_total - ((const SiftDvHeaderData *) SiftPageGetData(BufferGetPage(root)))->ndead_total;
#endif
	head = sift_xlog_register(&x, root, 0);
	memcpy(SiftPageGetData(head), h, sizeof(*h));
	if (append->has_cov) {
		memcpy(SiftPageGetData(head) + sizeof(SiftDvHeaderData), &append->cov, sizeof(SiftDvCoverage));
		if (append->cov_bytes > 0)
			memcpy(SiftPageGetData(head) + sizeof(SiftDvHeaderData) + sizeof(SiftDvCoverage), append->data, append->cov_bytes);
	}
	if (first == 0)
		pages[0] = head;
	for (uint32 pos = oldlen; pos < h->stream_len;) {
		uint32		off = SIFT_PAYLOAD_OFF(pos);
		uint32		n = Min(h->stream_len - pos, SIFT_PAGE_PAYLOAD - off);
		Page		at = pages[SIFT_PAYLOAD_PAGE(pos) - first];
		memcpy(SiftPageGetData(at) + off, append->data + append->cov_bytes + pos - oldlen, n);
		SiftPageSetUsed(at, off + n);
		pos += n;
	}
	sift_xlog_done(&x);
#ifdef SIFT_TESTING
	sift_test_dv_appended += added;
#endif
}

static pg_noinline void
du_link_forward_page(Relation rel, uint32 part_id, BlockNumber old, BlockNumber blk) {
	MemoryContext old_cx = CurrentMemoryContext;
	uint32		holdoff = InterruptHoldoffCount;
	SiftXlog   *x = palloc0(sizeof(*x));
	Buffer volatile locked_buf = InvalidBuffer;
	PG_TRY();
	{
		Page		pg;
		locked_buf = sift_pd_lock_page(rel, old, part_id, SIFT_BUF_LOCK_EXCLUSIVE);
		*x = sift_xlog_start(rel);
		pg = sift_xlog_register(x, locked_buf, 0);
		locked_buf = InvalidBuffer;
		PD(pg)->next_blk = blk;
		PD(pg)->flags |= SIFT_PEND_DEL_SEALED;
		sift_page_seal(pg);
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		ErrorData  *edata;
		sift_xlog_catch_release(x, holdoff, locked_buf);
		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (blk != InvalidBlockNumber) {
			HOLD_INTERRUPTS();
			sift_fsm_release_blocks_quiet(rel, &blk, 1);
			RESUME_INTERRUPTS();
		}
		sift_fsm_note_orphans(&rel->rd_locator);
		pfree(x);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	pfree(x);
}

static void
du_key_violation(Relation index, Relation heap, const Datum *values, const bool *isnull, bool building) {
	char	   *key = NULL;
	if (pg_class_aclcheck(RelationGetRelid(heap), GetUserId(), ACL_SELECT) == ACLCHECK_OK &&
		check_enable_rls(RelationGetRelid(heap), InvalidOid, true) != RLS_ENABLED) {
		TupleDesc	desc = RelationGetDescr(index);
		StringInfoData names;
		StringInfoData vals;
		initStringInfo(&names);
		initStringInfo(&vals);
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++) {
			Form_pg_attribute att = TupleDescAttr(desc, i);
			Oid			out;
			bool		varlena;
			getTypeOutputInfo(att->atttypid, &out, &varlena);
			appendStringInfo(&names, "%s%s", i > 0 ? ", " : "", NameStr(att->attname));
			appendStringInfo(&vals, "%s%s", i > 0 ? ", " : "", isnull[i] ? "null" : OidOutputFunctionCall(out, values[i]));
		}
		key = psprintf("(%s)=(%s)", names.data, vals.data);
	}
	ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION),
					building ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(index)) :
					errmsg("duplicate key value violates unique constraint \"%s\"", RelationGetRelationName(index)),
					key ? errdetail(building ? "Key %s is duplicated." : "Key %s already exists.", key) : 0,
					errtableconstraint(heap, RelationGetRelationName(index))));
}

void
sift_pg_f2_du_fast_pg(uint32 op, DeleteMetadata *r) {
	int32		k = r->kind;
	if (op == 1)
		r->mode = k == 0	  ? (DU_M(RelationData, r->relation)->rd_rel->relkind == RELKIND_INDEX &&
								 !DU_M(RelationData, r->relation)->rd_index->indisvalid)
					 : k == 1 ? TransactionIdIsInProgress(r->oid)
					 : k == 2 ? GlobalVisCheckRemovableFullXid(NULL, (FullTransactionId){r->value})
					 : k == 3 ? GlobalVisCheckRemovableXid(NULL, r->oid)
							  : DU_M(RelationData, r->relation)->rd_rel->relkind == RELKIND_INDEX;
	else if (op == 3) {
#ifdef SIFT_TESTING
		if (k == 0)
			du_image_walks++;
		else if (k == 1)
			sift_pend_del_reads++;
		else
			r->mode = r->oid != InvalidBlockNumber && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "dv_replace_write") != NULL;
#else
		r->mode = 0;
#endif
	}
	else if (op == 4) {
		if (k == 0)
			MemoryContextReset((MemoryContext) r->relation);
		else if (k == 1)
			UnlockReleaseBuffer((Buffer) r->mode);
		else if (k == 2)
			*r = (DeleteMetadata) {.relation = BufferGetPage((Buffer) r->mode), .oid = BufferGetBlockNumber((Buffer) r->mode)};
		else if (k == 6)
			r->relation = r->mode != 0 ? (void *) &du_parts_filters : (void *) &du_slab_filters;
		else
			((FilterEntry *) r->relation)->filter = r->state;
	}
	else if (op == 5) {
		Relation	idx = (Relation) r->relation;
		int32		n = IndexRelationGetNumberOfKeyAttributes(idx);
		Form_pg_attribute att = k >= 0 && k < n ? TupleDescAttr(RelationGetDescr(idx), k) : NULL;
		*r = (DeleteMetadata){
			.relation = idx,
			.state = att ? (void *) NameStr(att->attname) : NULL,
			.oid = att ? att->atttypid : 0,
			.block = att ? idx->rd_indcollation[k] : 0,
			.kind = k,
			.mode = n,
			.result_code = idx->rd_index->indnullsnotdistinct,
			.count = idx->rd_index->indisunique,
			.detail = att ? att->attlen : 0,
			.ordinal = att ? att->attbyval : 0,
			.width = att ? att->atttypmod : 0,
			.status = att ? idx->rd_index->indkey.values[k] : 0
		};
	}
	else if (op == 6) {
		IndexScanDesc s = (IndexScanDesc) r->relation;
		*r = k < 0 ? (DeleteMetadata){
			.relation = s,
			.state = s->indexRelation,
			.context = s->heapRelation,
			.descriptor = s->xs_snapshot,
			.kind = k,
			.mode = s->xs_snapshot ? (int32) s->xs_snapshot->snapshot_type : -1,
			.result_code = s->xs_want_itup,
			.count = s->numberOfKeys
		}
				   : (DeleteMetadata){
						 .value = (uint64) s->keyData[k].sk_argument,
						 .kind = k, .mode = s->keyData[k].sk_attno, .result_code = s->keyData[k].sk_strategy, .count = s->keyData[k].sk_flags};
	}
	else if (op == 7) {
		TupleTableSlot *sl = DU_M(TupleTableSlot, r->relation);
		if (r->descriptor != NULL)
			*DU_M(ItemPointerData, r->descriptor) = sl->tts_tid;
		*r = (DeleteMetadata) {.relation = sl, .state = sl->tts_values, .context = sl->tts_isnull, .descriptor = r->descriptor, .kind = TupIsNull(sl)};
	}
	else if (op == 8) {
		if (k == 0)
			InitDirtySnapshot(*DU_M(SnapshotData, r->relation));
		else if (k == 1)
			*r = (DeleteMetadata) {.oid = DU_C(SnapshotData, r->relation)->xmin, .block = DU_C(SnapshotData, r->relation)->xmax, .part_id = DU_C(SnapshotData, r->relation)->speculativeToken};
		else if (k == 2)
			*r = (DeleteMetadata) {
				.relation = r->relation,
				.state = DU_M(IndexInfo, r->relation)->ii_AmCache,
				.context = DU_M(IndexInfo, r->relation)->ii_Context,
				.kind = k,
				.mode = DU_M(IndexInfo, r->relation)->ii_Expressions != NIL,
				.result_code = DU_M(IndexInfo, r->relation)->ii_Concurrent
			};
		else if (k == 3)
			DU_M(IndexInfo, r->relation)->ii_AmCache = r->state;
		else
			*r = (DeleteMetadata) {.relation = r->relation, .state = XLogRecGetData(DU_M(XLogReaderState, r->relation)), .oid = XLogRecGetDataLen(DU_M(XLogReaderState, r->relation)), .value = DU_M(XLogReaderState, r->relation)->EndRecPtr};
	}
}

void
sift_pg_f2_du_fast_sift(uint32 op, DeleteMetadata *r) {
	int32		k = r->kind;
	if (op == 1)
		r->mode = k == 4 ? sift_maint_step_can_write_est(r->value, r->size, r->mode != 0) : sift_vm_rmgr_active();
	else if (op == 2)
		sift_phase_visit(k == 0	  ? sift_resource_id(table_delta_coverage, dv_read_cov_pages_visits, count)
						 : k == 1 ? sift_resource_id(table_delta_coverage, dv_read_coverage_visits, count)
						 : k == 2 ? sift_resource_id(table_delta_coverage, dv_v2_dirty_granules_visits, count)
						 : k == 3 ? sift_resource_id(table_delta_coverage, dv_prepare_delta_visits, count)
								  : sift_resource_id(col_slab_grace, slab_grace_visits, count));
	else if (op == 4) {
		if (k == 3) {
			sift_part_gen_idx_free(DU_M(SiftPartGenIndex, r->relation));
			pfree(r->relation);
			r->relation = NULL;
		}
		else if (k == 4)
			r->value = sift_part_appends(&((Relation) r->relation)->rd_locator, (uint32) r->value);
		else if (k == 5) {
			HOLD_INTERRUPTS();
			if (r->mode > 0)
				sift_fsm_release_blocks_quiet((Relation) r->relation, DU_C(BlockNumber, r->state), r->mode);
			RESUME_INTERRUPTS();
			if (r->result_code != 0)
				sift_fsm_note_orphans(&((Relation) r->relation)->rd_locator);
		}
		else if (k == 7)
			sift_uniq_filter_forget(r->mode != 0 ? &du_parts_filters : &du_slab_filters, DU_C(RelFileLocator, r->relation));
	}
}

static pg_attribute_always_inline void
du_op_del(uint32 op, WriteDeletes *r) {
	int32		k = r->kind;
	Relation	rel = (Relation) r->relation;
	if (op == 1) {
		if (k == 2 && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_3)
			sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_DV_V2);
		else if (k == 3)
			((void (*) (Relation, const SiftDvQPage *, int)) r->snapshot)(rel, DU_C(SiftDvQPage, r->page), r->mode);
		else if (k == 4)
			sift_dv_write_streams(rel, r->oid, DU_C(SiftDvStream, r->snapshot), (SiftPartDesc **) r->page, r->mode, DU_M(SiftUncommittedGuard, r->records));
		else if (k == 7)
			sift_wal_snapshot_conflict(rel, r->oid, (FullTransactionId) {r->value});
		else if (k == 8) {
			sift_phase_visit(sift_resource_id(col_wire_build, dv_set_meta_visits, count));
			r->mode = !sift_am_oid_is_derived(rel->rd_rel->relam) && sift_f2_store_open(rel) != NULL ? sift_f2_store_open(rel)->spec.time_cols[0] - 1 : -1;
		}
		else if (k == 9)
			du_dv_write_delta(rel, DU_C(SiftPartDesc, r->snapshot), DU_C(SiftDvAppend, r->page));
		else if (k == 10) {
			SiftPartGenIndex *idx = palloc0(sizeof(*idx));
			sift_part_gen_idx_init(idx, DU_C(SiftPartDesc, r->snapshot), r->mode);
			r->relation = idx;
		}
		else if (k == 11 || k == 12)
			r->snapshot = k == 11 ? (void *) sift_part_gen_idx_find(DU_C(SiftPartGenIndex, r->relation), r->value) : (void *) sift_part_granule_dir(rel, DU_M(SiftPart, r->snapshot));
		else if (k == 14) {
			Buffer		buf = sift_blk_read(rel, r->oid, SIFT_BUF_LOCK_SHARE);
			sift_page_expect(rel, BufferGetPage(buf), r->oid, SIFT_PT_DELVEC, r->value, SIFT_PART_ID_ANY);
			memcpy(r->snapshot, SiftPageGetData(BufferGetPage(buf)), sizeof(SiftDvHeaderData));
			r->size = PageGetLSN(BufferGetPage(buf));
			UnlockReleaseBuffer(buf);
		}
		else if (k == 15)
			sift_derived_request_for_base_part(rel, r->mode ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, r->result_code);
		else if (k == 16) {
			if (r->mode == 0)
				SIFT_DEL_FOLD_GATE();
			else if (r->mode == 1)
				SIFT_F2_GATE(SIFT_F2_GATE_DEL_PREP);
			else
				SIFT_F2_GATE(SIFT_F2_GATE_DEL_FINISH);
		}
	}
	else if (op == 2) {
		if (k == 0) {
			DuPdWrite	w = {0};
			du_write_pd_batch(rel, &w, DU_C(SiftMetaNew, r->snapshot), DU_M(SiftXlPdAppend, r->page), (const SiftPendDelRec **) r->records, r->mode);
		}
		else if (k == 1 || k == 2) {
			Buffer		buf = sift_pd_lock_page(rel, r->oid, r->block, k == 1 ? SIFT_BUF_LOCK_SHARE : r->mode);
			if (k == 1) {
				memcpy(r->snapshot, BufferGetPage(buf), BLCKSZ);
				UnlockReleaseBuffer(buf);
			}
			else {
				r->result_code = (int32) buf;
				r->snapshot = BufferGetPage(buf);
			}
		}
		else if (k == 3) {
			SiftXlog	x = sift_xlog_start(rel);
			Page		pg = sift_xlog_register(&x, sift_pd_lock_page(rel, r->oid, r->block, SIFT_BUF_LOCK_EXCLUSIVE), 0);
			PD(pg)->prev_blk = InvalidBlockNumber;
			sift_page_seal(pg);
			sift_xlog_done(&x);
		}
		else if (k == 4 || k == 5) {
			Buffer		buf = k == 4 ? (Buffer) r->mode : sift_blk_new(rel, r->oid);
			if (k == 4 && sift_vm_rmgr_active()) {
				sift_pd_xlog_append(rel, buf, DU_C(SiftXlPdAppend, r->snapshot), DU_C(SiftPendDelRec, r->page));
				UnlockReleaseBuffer(buf);
			}
			else {
				SiftXlog	x = sift_xlog_start(rel);
				sift_pd_apply(sift_xlog_register(&x, buf, k == 4 ? 0 : GENERIC_XLOG_FULL_IMAGE), DU_C(SiftXlPdAppend, r->snapshot), DU_C(SiftPendDelRec, r->page));
				sift_xlog_done(&x);
			}
		}
		else if (k == 6)
			du_link_forward_page(rel, r->oid, r->block, r->part_id);
		else if (k == 7) {
			Buffer		buf = r->mode != 0 ? (Buffer) r->result_code : sift_blk_new(rel, r->oid);
			Page		pg = sift_xlog_register(DU_M(SiftXlog, r->snapshot), buf, r->mode != 0 ? 0 : GENERIC_XLOG_FULL_IMAGE);
			sift_pd_apply(pg, DU_C(SiftXlPdAppend, r->page), DU_C(SiftPendDelRec, r->records));
			r->source = pg;
		}
		else if (k == 8) {
			XLogReaderState *xr = DU_M(XLogReaderState, r->relation);
			const SiftXlPdAppend *rec = DU_C(SiftXlPdAppend, r->snapshot);
			uint8		bi = (uint8) r->oid;
			Buffer		buf;
			XLogRedoAction act;
			if (r->mode == 0 && !XLogRecHasBlockRef(xr, bi))
				SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append record missing block %u", bi));
			act = rec->is_new ? XLogReadBufferForRedoExtended(xr, bi, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(xr, bi, &buf);
			if (act == BLK_NEEDS_REDO) {
				Size		blen = 0;
				const char *bd = rec->held == 0 ? NULL : r->mode != 0 ? (const char *) r->page : XLogRecGetBlockData(xr, bi, &blen);
				if (rec->held > 0 && r->mode == 0 && (bd == NULL || blen != (Size) rec->held * sizeof(SiftPendDelRec)))
					SIFT_DAMAGE_OTHER_DATA(errmsg("sift pend_del append block %u data length %zu mismatches held %u", bi, blen, rec->held));
				sift_pd_apply(BufferGetPage(buf), rec, (const SiftPendDelRec *) bd);
				PageSetLSN(BufferGetPage(buf), xr->EndRecPtr);
				MarkBufferDirty(buf);
			}
			if (BufferIsValid(buf))
				UnlockReleaseBuffer(buf);
		}
		else if (k == 9)
			SIFT_DAMAGE_OTHER_DATA(errmsg("%s", DU_C(char, r->relation)));
		else if (k == 10)
			r->mode = r->result_code ? sift_f2_maint_wake(rel, SIFT_MK_PEND_DEL_FOLD, r->value, DU_C(uint8, r->snapshot)) : sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, r->value, DU_C(uint8, r->snapshot));
		else if (k == 11)
			sift_f2_maint_note_parts(rel, DU_C(SiftPartitionEntry, r->snapshot), 1, false);
		else if (k == 12)
			sift_f2_maint_note_flushes(rel, DU_C(SiftPartitionEntry, r->snapshot), 1);
	}
}

static pg_attribute_always_inline void
du_op_uniq(uint32 op, UniqueIndex *r) {
	int32		k = r->kind;
	Relation	rel = (Relation) r->index;
	if (op == 10) {
		if (k == 0) {
			static bool registered = false;
			sift_xact_touch();
			if (!registered) {
				sift_shm_register_before_exit(du_uniq_exit_cb, 0);
				sift_xact_callback(du_uniq_xact_cb, NULL);
				sift_subxact_callback(du_uniq_subxact_cb, NULL);
				registered = true;
			}
		}
		else if (k == 1)
			*DU_M(SiftF2KeyRange, r->key) = sift_f2_scan_lead_range(rel, (ScanKey) r->heap, r->mode);
		else if (k == 2)
			r->value = (uint64) sift_col_values_datum(DU_C(SiftColDef, r->index), r->oid, (int16) r->mode, r->result_code != 0, DU_C(SiftColValue, r->heap), CurrentMemoryContext);
		else if (k == 3 || k == 4 || k == 5)
			r->heap = k == 3 ? (void *) (ActiveSnapshotSet() ? GetActiveSnapshot() : NULL) : k == 4 ? (void *) sift_col_rel(rel)->schema : (void *) sift_plan_hydrated_get_matching(rel, (MemoryContext) r->heap, du_part_matches, r->key);
		else if (k == 6)
			r->heap = (void *) sift_plan_hydrated_get(rel, (MemoryContext) r->heap);
		else if (k == 7)
			r->heap = (void *) &sift_f2_rel(rel)->spec;
		else if (k == 8) {
			SiftCacheLru *lru = r->mode != 0 ? &du_parts_filters : &du_slab_filters;
			FilterKey	key = {.part_id = r->value, .locator = *DU_C(RelFileLocator, r->index)};
			FilterEntry *e = sift_cache_lru_enter(lru, &key);
			e->filter = r->heap;
			r->key = e;
			r->size = e->node.used;
		}
		else if (k == 9) {
			SiftCacheLru *lru = r->mode != 0 ? &du_parts_filters : &du_slab_filters;
			FilterKey	key = {.part_id = r->value, .locator = *DU_C(RelFileLocator, r->index)};
			FilterEntry *e = sift_cache_lru_find(lru, &key);
			if (e != NULL)
				sift_cache_lru_touch(lru, e);
			*r = (UniqueIndex) {.index = NULL, .heap = e ? e->filter : NULL, .key = e, .value = 0, .size = e ? e->node.used : 0};
		}
	}
	else if (op == 11) {
		if (k == 0) {
			int			n = r->mode;
			FmgrInfo   *fm = palloc0(mul_size(mul_size((Size) n, 3), sizeof(FmgrInfo)));
			TupleDesc	desc = RelationGetDescr(rel);
			for (int i = 0; i < n; i++) {
				Form_pg_attribute att = TupleDescAttr(desc, i);
				Oid			base = getBaseType(att->atttypid);
				TypeCacheEntry *tc = lookup_type_cache(base, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO | TYPECACHE_HASH_EXTENDED_PROC_FINFO | TYPECACHE_LT_OPR);
				DU_M(Oid, r->heap)[i] = base == VARCHAROID ? TEXTOID : base;
				DU_M(Oid, r->key)[i] = tc->lt_opr;
				DU_M(Oid, r->slot)[i] = tc->eq_opr_finfo.fn_oid;
				DU_M(int16, r->context)[i] = base == NUMERICOID ? 0 : att->attlen;
				fmgr_info_copy(&fm[i], &tc->eq_opr_finfo, CurrentMemoryContext);
				fmgr_info_copy(&fm[n + i], &tc->hash_proc_finfo, CurrentMemoryContext);
				fmgr_info_copy(&fm[2 * n + i], &tc->hash_extended_proc_finfo, CurrentMemoryContext);
			}
			r->values = fm;
		}
		else if (k == 1)
			r->offset = (uint64) FunctionCall2Coll(&DU_M(FmgrInfo, r->index)[r->mode], r->oid, (Datum) r->value, (Datum) r->size);
		else if (k == 2)
			r->part_id = hash_combine(r->part_id, DatumGetUInt32(FunctionCall1Coll(&DU_M(FmgrInfo, r->index)[r->mode], r->oid, (Datum) r->value)));
		else if (k == 3)
			r->block = getBaseType(r->oid);
		else if (k == 4)
			du_key_violation(rel, (Relation) r->heap, DU_C(Datum, r->key), DU_C(bool, r->slot), r->mode != 0);
		else if (k == 5)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a UNIQUE sift_col index cannot have the key column \"%s\" of type %s", DU_C(char, r->index), format_type_be(r->oid)), errhint("The key of a unique index is made of smallint, integer, bigint, boolean, date, timestamp, timestamptz, numeric, uuid, text and varchar (deterministic collation) columns; put other columns in INCLUDE.")));
	}
	else if (op == 12) {
		if (k == 0)
			r->heap = r->mode == 0	? (void *) CreateExecutorState()
					  : r->mode == 2 ? (void *) BuildIndexInfo(rel)
					  : r->mode == 4
						  ? (void *) sift_mem_allocset_create((MemoryContext) r->index, DU_C(char, r->heap))
						  : MemoryContextAllocZero((MemoryContext) r->index, (Size) r->value);
		else if (k == 1)
			FreeExecutorState(DU_M(EState, r->index));
		else if (k == 2)
			ResetExprContext(GetPerTupleExprContext(DU_M(EState, r->index)));
		else if (k == 3) {
			IndexInfo  *info = DU_M(IndexInfo, r->heap);
			TupleTableSlot *slot = DU_M(TupleTableSlot, r->key);
			if (info->ii_Expressions == NIL) {
				for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(rel); i++)
					DU_M(Datum, r->context)[i] = slot_getattr(slot, rel->rd_index->indkey.values[i], &DU_M(bool, r->values)[i]);
			}
			else {
				GetPerTupleExprContext(DU_M(EState, r->slot))->ecxt_scantuple = slot;
				FormIndexDatum(info, slot, DU_M(EState, r->slot), DU_M(Datum, r->context), DU_M(bool, r->values));
			}
		}
		else if (k == 4)
			sift_f2_stage_row(rel, DU_M(Datum, r->heap), DU_M(bool, r->key), (ItemPointer) r->slot, sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true)));
		else if (k == 5 && r->block != 0)
			SpeculativeInsertionWait(r->oid, r->block);
		else if (k == 5)
			XactLockTableWait(r->oid, rel, (ItemPointer) r->heap, XLTW_InsertIndex);
	}
	else if (op == 13) {
		if (k == 0)
			*r = (UniqueIndex) {.index = rel, .heap = sift_table_index_fetch_begin(rel), .key = table_slot_create(rel, NULL)};
		else if (k == 1) {
			bool		again = r->result_code != 0;
			bool		dead = false;
			r->mode = table_index_fetch_tuple(DU_M(IndexFetchTableData, r->index), (ItemPointer) r->heap, r->key ? (Snapshot) r->key : SnapshotAny, DU_M(TupleTableSlot, r->slot), &again, &dead);
			r->result_code = again;
		}
		else if (k == 2) {
			if (r->index != NULL)
				table_index_fetch_end(DU_M(IndexFetchTableData, r->index));
			if (r->heap != NULL)
				ExecDropSingleTupleTableSlot(DU_M(TupleTableSlot, r->heap));
		}
		else if (k == 3)
			r->mode = table_index_fetch_tuple_check(rel, (ItemPointer) r->heap, SnapshotSelf, NULL);
		else if (k == 4)
			ScanKeyEntryInitialize(&((ScanKey) r->index)[r->result_code - 1], r->mode, (AttrNumber) r->result_code, BTEqualStrategyNumber, r->oid, r->block, r->part_id, (Datum) r->value);
		else if (k == 5) {
			IndexScanDesc scan = sift_index_beginscan(rel, (Relation) r->heap, (Snapshot) r->key, r->mode);
			index_rescan(scan, (ScanKey) r->slot, r->mode, NULL, 0);
			sift_f2_scan_set_plan(scan, DU_C(SiftPlanSnapshot, r->context));
			r->values = scan;
		}
		else if (k == 6)
			r->mode = index_getnext_slot((IndexScanDesc) r->index, ForwardScanDirection, DU_M(TupleTableSlot, r->heap));
		else if (k == 7)
			index_endscan((IndexScanDesc) r->index);
		else if (k == 8 || k == 10 || k == 11)
			r->key =
				k == 8 ? (void *) sift_f2_pin_hold(sift_f2_scan_pin(rel, DU_C(SiftPartDesc, r->heap), r->oid))
				: k == 10 ? (void *) sift_part_read_tids(rel, DU_M(SiftPart, r->heap),
														 DU_C(SiftGranuleDesc, r->key), r->oid)
						  : sift_part_read_section(rel, DU_M(SiftPart, r->heap), SEC_UNIQUE_FILTER, &r->value);
		else if (k == 9)
			sift_f2_pin_unhold(DU_M(SiftF2PartPin, r->index));
	}
	else if (op == 14) {
		if (k == 0) {
			int			n = r->mode;
			TupleDesc	desc = CreateTemplateTupleDesc(n);
			AttrNumber	cols[INDEX_MAX_KEYS];
			bool		nulls_first[INDEX_MAX_KEYS] = {false};
			for (int i = 0; i < n; i++) {
				Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), i);
				cols[i] = i + 1;
				TupleDescInitEntry(desc, i + 1, "k", att->atttypid, att->atttypmod, 0);
				TupleDescInitEntryCollation(desc, i + 1, DU_C(Oid, r->key)[i]);
			}
			sift_tupdesc_finalize(desc);
			r->slot = desc;
			r->context = tuplesort_begin_heap(desc, n, cols, DU_M(Oid, r->heap), DU_M(Oid, r->key), nulls_first, r->result_code, (SortCoordinate) r->values, TUPLESORT_NONE);
			r->nulls = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		}
		else if (k == 1) {
			TupleTableSlot *put = DU_M(TupleTableSlot, r->heap);
			ExecClearTuple(put);
			if (r->mode > 0) {
				memcpy(put->tts_values, r->key, (Size) r->mode * sizeof(Datum));
				memcpy(put->tts_isnull, r->slot, (Size) r->mode * sizeof(bool));
			}
			ExecStoreVirtualTuple(put);
			tuplesort_puttupleslot(DU_M(Tuplesortstate, r->index), put);
		}
		else if (k == 2)
			tuplesort_performsort(DU_M(Tuplesortstate, r->index));
		else if (k == 3)
			r->heap = MakeSingleTupleTableSlot((TupleDesc) r->index, &TTSOpsMinimalTuple);
		else if (k == 4) {
			TupleTableSlot *cur = DU_M(TupleTableSlot, r->heap);
			r->mode = tuplesort_gettupleslot(DU_M(Tuplesortstate, r->index), true, true, cur, NULL);
			if (r->mode)
				slot_getallattrs(cur);
		}
		else if (k == 5) {
			ExecDropSingleTupleTableSlot(DU_M(TupleTableSlot, r->heap));
			tuplesort_end(DU_M(Tuplesortstate, r->index));
		}
	}
}

SiftStatus
sift_pg_f2_du_op_vis(WriteDeletes *r, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		int32		k = r->kind;
		if (k == 0 || k == 1)
			r->value = k == 0 ? DU_C(SiftDvOps, r->relation)->fxid(DU_C(SiftDvOps, r->relation)->ctx, r->oid).value : (uint64) DU_C(SiftDvOps, r->relation)->committed(DU_C(SiftDvOps, r->relation)->ctx, r->oid);
		else if (k == 5)
			sift_dvd_horizon_open(DU_M(SiftDvHorizon, r->relation));
		else if (k == 6)
			CheckForSerializableConflictOut((Relation) r->relation, r->oid, (Snapshot) r->snapshot);
		else if (k == 13)
			r->snapshot = (void *) AllocSetContextCreateInternal((MemoryContext) r->relation, DU_C(char, r->page), ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}

#define DU_OP_WRAP(fn, params, call) \
SiftStatus fn params { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
DU_OP_WRAP(sift_pg_f2_du_op_del1, (WriteDeletes *r, SiftErrBuf *err), du_op_del(1, r))
DU_OP_WRAP(sift_pg_f2_du_op_del2, (WriteDeletes *r, SiftErrBuf *err), du_op_del(2, r))
DU_OP_WRAP(sift_pg_f2_du_op_uniq, (uint32 op, UniqueIndex *r, SiftErrBuf *err), du_op_uniq(op, r))
