/*
 * src/host_pg/f1_pg_wbuf.c - PostgreSQL write-buffer hooks for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "catalog/pg_operator_d.h"
#include "storage/condition_variable.h"
#include "storage/ipc.h"
#include "storage/proc.h"
#include "storage/spin.h"
#include "utils/relfilenumbermap.h"
#include "utils/tuplesort.h"
#include "core/ring.h"
#include "col/f1/wbuf/int.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/waits.h"
#include "storage/buffile.h"
#include "col/codec/codec.h"
#include "col/f1/colspool.h"
#include "col/compress.h"
#include "col/f1/rowfile.h"
#include "col/f1/rowpack.h"
#include "core/hash.h"
#define ARENA_SLOTS			256
#define ARENA_PAGE_SHIFT	14
#define ARENA_PAGE			(1 << ARENA_PAGE_SHIFT)
#define ARENA_SEG_PAGES		64
#define ARENA_SEGS			128
#define ARENA_PAGES			(ARENA_SEGS * ARENA_SEG_PAGES)
#define ARENA_DIR_PAGES		32
#define ARENA_DATA			((Size) 6 << 20)
#define ARENA_DATA_PAGES	(ARENA_DATA >> ARENA_PAGE_SHIFT)
#define ARENA_SLOT_PAGES	(ARENA_DIR_PAGES + ARENA_DATA_PAGES)
#define ARENA_NAME			"sift_col_wbuf_arena_4"
typedef struct ArenaSlot {
	bool used;
	bool seal_wanted;
	Oid db;
	Oid indexoid;
	RelFileNumber rel;
	uint64 gen;
	uint64 epoch;
	uint64 tick;
	Size bytes;
	uint32 rows;
	uint32 ndir;
	uint32 ndata;
	int rebuilder;
} ArenaSlot;
typedef struct Arena {
	slock_t mutex;
	ConditionVariable rebuilt;
	bool gc_wanted;
	bool squeezed;
	bool want_grow;
	int slots_max;
	int nsegs;
	int32 freehead;
	uint32 pages_free;
	uint64 tick;
	uint64 epoch;
	uint64 rows_stored;
	uint64 rows_not_stored;
	uint64 rows_rebuilt;
	uint64 seals_forced;
	ArenaSlot slot[ARENA_SLOTS];
	uint32 pages[ARENA_SLOTS][ARENA_SLOT_PAGES];
	uint32 freenext[ARENA_PAGES];
} Arena;
extern uint64 r3_b_lookup_cache_oldest(void *ctx);
extern bool r3_b_lookup_cache_evict(void *ctx);
extern uint64 r3_b_sets_cache_oldest(void *ctx);
extern bool r3_b_sets_cache_evict(void *ctx);
extern void r3_b_arena_rebuild_release_cb(void);
typedef struct OvfArg {
	uint64 gen;
	uint32 mask;
	uint32 jmask;
} OvfArg;
typedef struct PieceArg {
	const ItemPointerData *tid;
	uint16 flags;
	const char *payload;
	Size len;
	const WbufKey *key;
	bool spans;
} PieceArg;
typedef struct PageWalk {
	Relation index;
	Size hs;
	const SiftColSchema *schema;
} PageWalk;
bool		sift_col_wbuf_ref = true;
bool		sift_col_wbuf_key_range = true;
extern uint32 wbuf_encode_row(StringInfo buf, const SiftColSchema *schema, const SiftColRow *row, uint32 *jnull);
extern uint64 wbuf_count_rows(Relation index, const SiftSegEntry *entry, bool first_only);
extern ArenaPut wbuf_arena_put(Relation index, uint64 gen, const ItemPointerData *tid, TransactionId xmin, const char *vals, Size len, Size limit);
extern bool wbuf_arena_full(Relation index, uint64 gen, Size limit);
#ifdef SIFT_TESTING
int			sift_cwbuf_fail_grow = 0;
int			sift_test_wbuf_key_leaf = -2;
#endif
static void or_ovf_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) {
	const OvfArg *a = arg;
	for (int i = 0; i < d->nsegs; i++)
		if (d->segs[i].gen == a->gen) {
			d->segs[i].reserved |= a->mask;
			d->segs[i].sum_dl |= a->jmask;
		}
}
static void set_ref_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) { for (int i = 0; i < d->nsegs; i++) if (d->segs[i].gen == *(uint64 *) arg) d->segs[i].format = Max(d->segs[i].format, SIFT_COL_FORMAT_REFBUF); }
static void fill_piece_cb(Page cp, Page np, Page hp, void *arg) {
	PieceArg *a = arg;
	wbuf_put_piece(cp, a->tid, a->flags, a->payload, a->len, a->key);
	if (a->spans)
		SiftLaneHead(cp)->flags |= SIFT_WBUFPAGE_SPANS;
}
static int collect_rows_cb(void *arg, Page page, Size *offs, ItemPointerData *tids) {
	const PageWalk *w = arg;
	int n = 0;
	SIFT_RS_CALL(w->index, sift_rs_wbuf_collect_rows(w->index, w->hs, page, offs, tids, &n, &_sift_eb));
	return n;
}
static void verify_page_cb(void *arg, Page page, BlockNumber blk) {
	const PageWalk *w = arg;
	SIFT_RS_CALL(w->index, sift_rs_wbuf_verify_page(w->index, w->hs, w->schema, page, blk, &_sift_eb));
}
static bool has_rows_cb(Relation index, const SiftSegEntry *entry) { return wbuf_count_rows(index, entry, true) > 0; }
static bool quarter_unit_cb(Relation index, const SiftSegEntry *entry) { return wbuf_count_rows(index, entry, false) >= SIFT_COL_UNIT_MAX_ROWS / 4; }
static const SiftCacheKind wbuf_lookup_kind = {"col_wbuf_lookup", r3_b_lookup_cache_oldest, r3_b_lookup_cache_evict, NULL};
static const SiftCacheKind wbuf_sets_kind = {"col_wbuf_batches", r3_b_sets_cache_oldest, r3_b_sets_cache_evict, NULL};
static void arena_init_cb(SIFT_DSM_INIT_ARGS) {
	Arena *a = ptr;
	memset(a, 0, sizeof(Arena));
	SpinLockInit(&a->mutex);
	ConditionVariableInit(&a->rebuilt);
	a->slots_max = (int) sift_limit(arena_slots, ARENA_SLOTS);
	a->freehead = -1;
	for (int i = 0; i < ARENA_SLOTS; i++)
		a->slot[i].rebuilder = -1;
}
static void seg_init_cb(SIFT_DSM_INIT_ARGS) {}
static void arena_exit_cb(int code, Datum arg) { r3_b_arena_rebuild_release_cb(); }
static bool arena_failed_pg = false;
uint64 r3_b_write_buffer_limit_kb(Relation index) { return (uint64) sift_col_options(index)->write_buffer_limit; }
int r3_b_wbuf_key_leaf_pg(Relation index) {
#ifdef SIFT_TESTING
	if (sift_test_wbuf_key_leaf != -2)
		return sift_test_wbuf_key_leaf;
#endif
	const SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
	return !sift_col_wbuf_key_range || r->nscope > 0 ? -1 : sift_col_int_cut_leaf(r);
}
void r3_b_rel_locator(const Relation index, RelFileLocator *loc) { *loc = index->rd_locator; }
Oid r3_b_rel_tablespace(const Relation index) { return index->rd_rel->reltablespace; }
bool r3_b_rel_needs_wal(const Relation index) { return RelationNeedsWAL(index); }
bool r3_b_rel_uses_local_bufs(const Relation index) { return RelationUsesLocalBuffers(index); }
SiftStatus r3_b_rel_schema_and_hint(Relation index, const SiftColSchema **schema_out, SiftCWbufHint *hint_out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColRel *r = sift_col_rel(index); /* check-memory: allow no lock or catalog read before last use */
		*schema_out = r->schema;
		*hint_out = r->f1->hint;
	);
} /* check-memory: allow no lock or catalog read before last use */
void r3_b_rel_set_hint(Relation index, const SiftCWbufHint *hint) { sift_col_rel(index)->f1->hint = *hint; }
SiftStatus r3_b_invalidate_plans_try(Oid heapoid, SiftErrBuf *err) {
	CF_TRY(err,
		SharedInvalidationMessage msg = {.rc = {.id = SHAREDINVALRELCACHE_ID, .dbId = MyDatabaseId, .relId = heapoid}};
		CacheInvalidateRelcacheByRelid(heapoid);
		SendSharedInvalidMessages(&msg, 1);
	);
}
SiftStatus r3_b_flag_overflow_try(Relation index, uint64 gen, uint32 mask, uint32 jmask, uint32 *ovf_known, uint32 *jnull_known, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *snap = sift_dir_read(index);
		for (int i = 0; i < snap->nsegs; i++)
			if (snap->segs[i].gen == gen) {
				if ((mask & ~snap->segs[i].reserved) || (jmask & ~(uint32) snap->segs[i].sum_dl)) {
					sift_dir_update(index, &(SiftDirChange){.fn = or_ovf_cb, .arg = &(OvfArg){gen, mask, jmask}, .extra = InvalidBuffer});
					sift_cwbuf_invalidate_plans(index->rd_index->indrelid);
#ifdef SIFT_TESTING
	sift_col_test_inval(index);
#endif
				}
				*ovf_known = snap->segs[i].reserved | mask;
				*jnull_known = (uint32) snap->segs[i].sum_dl | jmask;
			}
		sift_dir_free(snap);
	);
}
SiftStatus r3_b_flag_ref_try(Relation index, uint64 gen, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *snap = sift_dir_read(index);
		for (int i = 0; i < snap->nsegs; i++)
			if (snap->segs[i].gen == gen && snap->segs[i].format < SIFT_COL_FORMAT_REFBUF)
				sift_dir_update(index, &(SiftDirChange){.fn = set_ref_cb, .arg = &gen, .extra = InvalidBuffer});
		sift_dir_free(snap);
	);
}
SiftStatus r3_b_lane_refresh_try(Relation index, uint32 schema_hash, Size hs, uint16 format, SiftCWbufHint *h, SiftErrBuf *err) {
	CF_TRY(err, sift_lane_refresh(index, schema_hash, "column definitions", hs, format, SIFT_SEG_ROOTS_NOW, sift_col_maint_make_room, &h->gen, &h->hdr, &h->format, h->tail));
}
SiftStatus r3_b_lane_lock_tail_try(Relation index, uint64 gen, const BlockNumber *tails, int *lane_out, Buffer *buf_out, SiftErrBuf *err) {
	CF_TRY(err, *buf_out = sift_lane_lock_tail(index, gen, tails, SIFT_LANES, lane_out));
}
SiftStatus r3_b_write_row_try(Relation index, const SiftCWbufHint *h, int lane, Buffer cur, const ItemPointerData *tid, uint16 flags, const char *payload, Size len, const WbufKey *key, uint32 limit, BlockNumber *tail_out, bool *crossed_out, SiftErrBuf *err) {
	CF_TRY(err,
		bool crossed = false, first = true;
		Size done = 0, hs = wbuf_hs(h->format);
		for (;;) {
			Size rem = len - done, avail = TYPEALIGN_DOWN(4, SiftLaneRoom(BufferGetPage(cur)));
			Size n = avail > sizeof(SiftColRecHead) ? Min(rem, avail - sizeof(SiftColRecHead)) : 0;
			if (n == rem) {
				SiftPageEdit ed;
				sift_page_edit_begin(&ed, cur, SIFT_PAGE_DATA_OFFSET + hs);
				wbuf_put_piece(ed.page, tid, first ? flags : SIFT_COLR_CONT, payload + done, n, first ? key : NULL);
				sift_page_edit_end(index, &ed, 1);
				break;
			}
			bool place = n > 0 && !(first && RECSIZE(len) <= wbuf_room(hs));
			PieceArg pa = {tid, first ? flags : SIFT_COLR_CONT, payload + done, n, first ? key : NULL, done + n < len};
			cur = sift_lane_grow(index, h->gen, h->hdr, lane, cur, hs, limit, place ? fill_piece_cb : NULL, &pa, &crossed);
#ifdef SIFT_TESTING
			if (sift_cwbuf_fail_grow > 0 && --sift_cwbuf_fail_grow == 0)
				elog(ERROR, "sift_col write buffer: injected failure after a page link"); /* check-errors: allow */
#endif
			if (place) {
				first = false;
				done += n;
			}
		}
		*tail_out = BufferGetBlockNumber(cur);
		UnlockReleaseBuffer(cur);
		*crossed_out = crossed;
	);
}
Size r3_b_pend_page_room(Buffer buf) { return SiftLaneRoom(BufferGetPage(buf)); }
SiftStatus r3_b_pend_write_batch_try(Relation index, Buffer buf, Size hs, const ItemPointerData *tids, const uint16 *flags, const char *const *payloads, const Size *lens, const WbufKey *keys, bool has_keys, int n, BlockNumber *tail_out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftPageEdit ed;
		sift_page_edit_begin(&ed, buf, SIFT_PAGE_DATA_OFFSET + hs);
		for (int i = 0; i < n; i++)
			wbuf_put_piece(ed.page, &tids[i], flags[i], payloads[i], lens[i], has_keys ? &keys[i] : NULL);
		sift_page_edit_end(index, &ed, 1);
		*tail_out = BufferGetBlockNumber(buf);
		UnlockReleaseBuffer(buf);
	);
}
SiftStatus r3_b_lane_iter_init_try(SiftLaneIter *it, Relation index, const SiftSegEntry *entry, SiftErrBuf *err) {
	CF_TRY(err, sift_lane_iter_init(it, index, entry));
}
SiftStatus r3_b_lane_iter_next_try(SiftLaneIter *it, Page page, Size hs, bool *has_out, SiftErrBuf *err) {
	CF_TRY(err, *has_out = sift_lane_iter_next(it, page, hs));
}
bool r3_b_def_has_kinds(const SiftColDef *def) { return sift_col_def_has_kinds(def); }
bool r3_b_col_tag_valid(const SiftColValue *v) { return sift_col_tag_valid(v); }
SiftStatus r3_b_ref_fetch_try(SiftCWbufReader *r, RefRow *const *ord, int n, SiftErrBuf *err) {
	CF_TRY(err,
		Relation index = r->cur.index;
		MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer refs", ALLOCSET_DEFAULT_SIZES);
		MemoryContext old = MemoryContextSwitchTo(tmp);
		MemoryContext rowcxt = sift_mem_allocset_create(tmp, "sift col write buffer ref row");
		Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
		SiftColRel *rel = sift_col_rel_private(index, tmp);
		IndexInfo *info = BuildIndexInfo(index);
		EState *estate = CreateExecutorState();
		ExprContext *ec = GetPerTupleExprContext(estate);
		TupleTableSlot *slot = table_slot_create(heap, NULL);
		IndexFetchTableData *fetch = sift_table_index_fetch_begin(heap);
		BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
		for (int i = 0; i < n; i++) {
			RefRow *x = ord[i];
			ItemPointerData t = x->tid;
			bool again = false, dead = false;
			int what = 1;
			if (ItemPointerGetBlockNumber(&t) < nblocks && table_index_fetch_tuple(fetch, &t, SnapshotAny, slot, &again, &dead)) {
				bool root = ItemPointerGetOffsetNumber(&t) == ItemPointerGetOffsetNumber(&x->tid);
				bool sf;
				HeapTupleHeader th = ExecFetchSlotHeapTuple(slot, false, &sf)->t_data;
				what = !root ? 0 : HeapTupleHeaderXminFrozen(th) ? (GlobalVisCheckRemovableXid(heap, x->xmin) ? 0 : 2)
																 : (TransactionIdEquals(HeapTupleHeaderGetRawXmin(th), x->xmin) ? 0 : 1);
			}
			if (what != 0) {
				x->gone = what == 1;
				if (x->gone)
					(void) wbuf_arena_put(index, r->entry.gen, &x->tid, x->xmin, NULL, ARENA_GONE, PG_UINT64_MAX);
				continue;
			}
			Datum values[INDEX_MAX_KEYS];
			bool isnull[INDEX_MAX_KEYS];
			SiftColRow row;
			uint32 jnull;
			ec->ecxt_scantuple = slot;
			FormIndexDatum(info, slot, estate, values, isnull);
			sift_col_make_row(rel, &x->tid, values, isnull, &row, rowcxt);
			x->off = r->refpay.len;
			wbuf_encode_row(&r->refpay, rel->schema, &row, &jnull);
			x->len = r->refpay.len - x->off;
			x->live = true;
			(void) wbuf_arena_put(index, r->entry.gen, &x->tid, x->xmin, r->refpay.data + x->off, x->len, PG_UINT64_MAX);
			ResetPerTupleExprContext(estate);
			MemoryContextReset(rowcxt);
		}
		table_index_fetch_end(fetch);
		ExecDropSingleTupleTableSlot(slot);
		FreeExecutorState(estate);
		table_close(heap, AccessShareLock);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(tmp);
	);
}
SiftStatus r3_b_ref_rebuild_gate_try(SiftErrBuf *err) {
	CF_TRY(err, SIFT_TEST_GATE(sift_test_rebuild_gate, 11));
}
SiftStatus r3_b_tuplesort_begin_try(int budget_kb, Tuplesortstate **out, SiftErrBuf *err) {
	CF_TRY(err, *out = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, budget_kb, NULL, TUPLESORT_RANDOMACCESS));
}
SiftStatus r3_b_tuplesort_put_try(Tuplesortstate *ts, const uint8 *rec, Size len, SiftErrBuf *err) {
	CF_TRY(err,
		bytea *d = palloc(VARHDRSZ + len);
		SET_VARSIZE(d, VARHDRSZ + len);
		memcpy(VARDATA(d), rec, len);
		tuplesort_putdatum(ts, PointerGetDatum(d), false);
		pfree(d);
	);
}
SiftStatus r3_b_tuplesort_sort_try(Tuplesortstate *ts, SiftErrBuf *err) {
	CF_TRY(err, tuplesort_performsort(ts));
}
SiftStatus r3_b_tuplesort_get_try(Tuplesortstate *ts, uint8 **ptr_out, Size *len_out, bool *got_out, SiftErrBuf *err) {
	CF_TRY(err,
		Datum d;
		bool isnull;
		if (!tuplesort_getdatum(ts, true, true, &d, &isnull, NULL)) {
			*got_out = false;
		} else {
			bytea *rec = (bytea *) DatumGetPointer(d);
			Size l = VARSIZE_ANY_EXHDR(rec);
			uint8 *copy = palloc(Max(l, 1));
			memcpy(copy, VARDATA_ANY(rec), l);
			pfree(rec);
			*ptr_out = copy;
			*len_out = l;
			*got_out = true;
		}
	);
}
SiftStatus r3_b_tuplesort_rescan_try(Tuplesortstate *ts, SiftErrBuf *err) {
	CF_TRY(err, tuplesort_rescan(ts));
}
SiftStatus r3_b_tuplesort_end_try(Tuplesortstate *ts, SiftErrBuf *err) {
	CF_TRY(err, tuplesort_end(ts));
}
SiftStatus r3_b_cbatch_create_try(MemoryContext cx, const SiftColSchema *schema, SiftColBatch **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cbatch_create(cx, schema));
}
SiftStatus r3_b_cbatch_reset_try(SiftColBatch *b, uint32 sb, SiftErrBuf *err) {
	CF_TRY(err, sift_cbatch_reset(b, sb));
}
SiftStatus r3_b_cbatch_add_try(SiftColBatch *b, const SiftColRow *row, SiftErrBuf *err) {
	CF_TRY(err, sift_cbatch_add(b, row));
}
SiftStatus r3_b_cbatch_mark_dead_try(SiftColBatch *b, const uint64 *keys, int n, SiftErrBuf *err) {
	CF_TRY(err, sift_cbatch_mark_dead(b, keys, n));
}
SiftStatus r3_b_cache_create_context_try(const char *name, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cache_create_context(name));
}
void r3_b_cache_register_lookup(void) { sift_cache_register(&wbuf_lookup_kind); }
void r3_b_cache_register_sets(void) { sift_cache_register(&wbuf_sets_kind); }
SiftStatus r3_b_cache_commit_try(bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cache_commit());
}
SiftStatus r3_b_allocset_cache_try(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, 8 * 1024, 8 * 1024, 64 * 1024));
}
SiftStatus r3_b_gen_context_create_try(const char *name, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err,
		(void) name;
		*out = GenerationContextCreate(CurrentMemoryContext, "sift col write buffer records", 8192, 65536, 1048576);
	);
}
void r3_b_mcxt_set_parent(MemoryContext child, MemoryContext parent) { MemoryContextSetParent(child, parent); }
int64 r3_b_mcxt_mem_allocated(MemoryContext cx) { return (int64) MemoryContextMemAllocated(cx, true); }
SiftStatus r3_b_lane_bulkdelete_try(Relation index, const SiftSegEntry *entry, Size hs, Size recsize0, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats, int64 *out, SiftErrBuf *err) {
	CF_TRY(err,
		Page page = palloc(BLCKSZ);
		PageWalk w = {index, hs, NULL};
		*out = sift_lane_bulkdelete(index, entry, hs, recsize0, page, collect_rows_cb, sift_rs_wbuf_flag_row, &w, cb, cbstate, stats);
		pfree(page);
	);
}
SiftStatus r3_b_lane_extents_try(Relation index, const SiftSegEntry *entry, int *n, SiftExtent **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_lane_extents(index, entry, n));
}
SiftStatus r3_b_lane_npages_try(Relation index, const SiftSegEntry *entry, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftWbufHeaderData hdr;
		sift_lane_read_header(index, entry, &hdr);
		*out = sift_lane_npages(&hdr);
	);
}
SiftStatus r3_b_lane_verify_try(Relation index, const SiftSegEntry *entry, Size hs, const SiftColSchema *schema, SiftErrBuf *err) {
	CF_TRY(err,
		PageWalk w = {index, hs, schema};
		sift_lane_verify(index, entry, hs, verify_page_cb, &w);
	);
}
bool r3_b_historic_snapshot_active(void) { return HistoricSnapshotActive(); }
SiftStatus r3_b_relid_by_filenumber_try(Oid spc, RelFileNumber relnum, Oid *out, SiftErrBuf *err) {
	CF_TRY(err, *out = RelidByRelfilenumber(spc, relnum));
}
SiftStatus r3_b_reloid_exists_try(Oid oid, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(oid)));
}
SiftStatus r3_b_pend_check_slots_try(Relation index, const char *rows, Size total, SiftErrBuf *err) {
#ifdef USE_ASSERT_CHECKING
	CF_TRY(err,
		Relation heap = relation_open(index->rd_index->indrelid, AccessShareLock);
		Buffer buf = InvalidBuffer;
		for (const char *cur = rows; cur < rows + total;) {
			ItemPointerData tid;
			uint32 len;
			memcpy(&tid, cur, sizeof(tid));
			memcpy(&len, cur + sizeof(tid), sizeof(len));
			len &= ~(0x80000000u | 0x40000000u);
			if (!BufferIsValid(buf) || BufferGetBlockNumber(buf) != ItemPointerGetBlockNumber(&tid)) {
				if (BufferIsValid(buf))
					UnlockReleaseBuffer(buf);
				buf = ReadBuffer(heap, ItemPointerGetBlockNumber(&tid));
				LockBuffer(buf, BUFFER_LOCK_SHARE);
			}
			Assert(ItemIdIsUsed(PageGetItemId(BufferGetPage(buf), ItemPointerGetOffsetNumber(&tid))));
			cur += sizeof(ItemPointerData) + sizeof(uint32) + len;
		}
		if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
		relation_close(heap, NoLock);
	);
#else
	(void) index;
	(void) rows;
	(void) total;
	(void) err;
	return SIFT_STATUS_OK;
#endif
}
SiftStatus r3_b_seal_limit_try(Relation index, uint32 limit_pages, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err,
		SiftDirSnapshot *snap = sift_dir_read(index);
		uint32 limit = limit_pages;
		for (int i = 0; i < snap->nsegs; i++)
			if (snap->segs[i].kind == SIFT_SEG_WBUF_OPEN && wbuf_arena_full(index, snap->segs[i].gen, (Size) limit * BLCKSZ))
				limit = 0;
		sift_dir_free(snap);
		*out = limit;
	);
}
SiftStatus r3_b_lane_seal_try(Relation index, bool force, Size hs, uint16 format, uint32 limit, bool quarter, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_lane_seal(index, force, hs, format, SIFT_SEG_ROOTS_NOW, limit, quarter ? quarter_unit_cb : has_rows_cb));
}
SiftStatus r3_b_lane_rotate_try(Relation index, Size hs, uint16 format, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_lane_rotate(index, hs, format, SIFT_SEG_ROOTS_NOW));
}
SiftStatus r3_b_lane_flag_sealed_try(Relation index, const SiftSegEntry *entry, SiftErrBuf *err) {
	CF_TRY(err, sift_lane_flag_sealed(index, entry));
}
XLogRecPtr r3_b_page_lsn(Page page) { return PageGetLSN(page); }
SiftStatus r3_b_read_wbuf_page_try(Relation index, BlockNumber blk, uint64 gen, Page page_copy, XLogRecPtr *lsn_out, SiftErrBuf *err) {
	CF_TRY(err,
		Buffer buf = sift_lane_read_locked(index, blk, BUFFER_LOCK_SHARE);
		sift_store_check_page(index, buf, SIFT_PT_WBUFDATA, gen);
		memcpy(page_copy, BufferGetPage(buf), BLCKSZ);
		*lsn_out = PageGetLSN(BufferGetPage(buf));
		UnlockReleaseBuffer(buf);
	);
}
SiftStatus r3_b_arena_get_try(void **out, SiftErrBuf *err) {
	CF_TRY(err,
		if (arena_failed_pg) {
			*out = NULL;
		} else {
			void *a = sift_dsm_try(ARENA_NAME, sizeof(Arena), arena_init_cb);
			if (a == NULL) {
				char why[200];
				arena_failed_pg = true;
				strlcpy(why, sift_dsm_why(), sizeof(why));
				if (sift_shm_first(ARENA_NAME, why))
					ereport(LOG, (errmsg("sift: the references of the write buffers are not shared with other backends: %s", why)));
			}
			*out = a;
		}
	);
}
SiftStatus r3_b_arena_seg_map_try(int idx, char **out, SiftErrBuf *err) {
	CF_TRY(err,
		char name[48];
		snprintf(name, sizeof(name), "%s_seg%d", ARENA_NAME, idx);
		*out = sift_dsm_try(name, (Size) ARENA_SEG_PAGES * ARENA_PAGE, seg_init_cb);
	);
}
void r3_b_arena_seg_unmap(int idx) {
	char name[48];
	snprintf(name, sizeof(name), "%s_seg%d", ARENA_NAME, idx);
	sift_dsm_unmap(name, (Size) ARENA_SEG_PAGES * ARENA_PAGE);
}
void r3_b_arena_spin_acquire(void *a) { SpinLockAcquire(&((Arena *) a)->mutex); }
void r3_b_arena_spin_release(void *a) { SpinLockRelease(&((Arena *) a)->mutex); }
void r3_b_arena_cv_prepare(void *a) { ConditionVariablePrepareToSleep(&((Arena *) a)->rebuilt); }
SiftStatus r3_b_arena_cv_sleep_try(void *a, SiftErrBuf *err) {
	CF_TRY(err, ConditionVariableSleep(&((Arena *) a)->rebuilt, sift_wait_event(SIFT_WAIT_ARENA)));
}
void r3_b_arena_cv_cancel(void) { ConditionVariableCancelSleep(); }
void r3_b_arena_cv_broadcast(void *a) { ConditionVariableBroadcast(&((Arena *) a)->rebuilt); }
void r3_b_arena_register_exit(void) { sift_shm_register_before_exit(arena_exit_cb, 0); }
int r3_b_my_proc_number(void) { return MyProcNumber; }
Oid r3_b_my_database_id(void) { return MyDatabaseId; }
TimestampTz r3_b_now_ts(void) { return GetCurrentTimestamp(); }
TimestampTz r3_b_stmt_start_ts(void) { return GetCurrentStatementStartTimestamp(); }
bool r3_b_ts_diff_exceeds(TimestampTz start, TimestampTz stop, int64 ms) { return TimestampDifferenceExceeds(start, stop, ms); }
void r3_b_shm_log_grow_refused(void) {
	char why[200];
	strlcpy(why, sift_dsm_why(), sizeof(why));
	if (sift_shm_first(ARENA_NAME "_seg", why))
		ereport(LOG, (errmsg("sift: the pool of the write buffer references takes no more memory: %s", why)));
}
void sift_cwbuf_invalidate_plans(Oid heapoid) {
	CF_CALL(NULL, sift_rs_cwbuf_invalidate_plans(heapoid, &_sift_eb));
}
#define ARENA_SLOTS			256
SiftStatus r3_b_arena_slot_alive_try(Oid indexoid, RelFileNumber relnum, uint64 gen, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(indexoid));
		Form_pg_class cls = HeapTupleIsValid(tup) ? (Form_pg_class) GETSTRUCT(tup) : NULL;
		bool open = cls != NULL && cls->relpersistence != RELPERSISTENCE_TEMP && cls->relfilenode == relnum;
		Relation index;
		bool alive = false;
		if (HeapTupleIsValid(tup))
			ReleaseSysCache(tup);
		if (open && (index = try_relation_open(indexoid, AccessShareLock)) != NULL) {
			if (index->rd_locator.relNumber == relnum) {
				SiftDirSnapshot *snap = sift_dir_read(index);
				for (int j = 0; j < snap->nsegs; j++)
					alive |= snap->segs[j].gen == gen && (snap->segs[j].kind == SIFT_SEG_WBUF_OPEN || snap->segs[j].kind == SIFT_SEG_WBUF_SEALED);
				sift_dir_free(snap);
			}
			relation_close(index, AccessShareLock);
		}
		*out = alive;
	);
}
SiftStatus r3_b_db_exists_try(Oid db, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum(db)));
}
SiftStatus r3_b_arena_gc_seal_try(Oid indexoid, SiftErrBuf *err) {
	CF_TRY(err,
		Relation index = try_relation_open(indexoid, RowExclusiveLock);
		if (index != NULL) {
			Oid heapoid = index->rd_index->indrelid;
			if (ConditionalLockRelationOid(heapoid, RowExclusiveLock)) {
				sift_col_maint_after_seal(index);
				UnlockRelationOid(heapoid, RowExclusiveLock);
			}
			relation_close(index, RowExclusiveLock);
		}
	);
}
uint32 wbuf_encode_row(StringInfo buf, const SiftColSchema *schema, const SiftColRow *row, uint32 *jnull) {
	CF_RET(NULL, uint32, 0, sift_rs_wbuf_encode_row(buf, schema, row, jnull,&_cf_o, &_sift_eb));
}
bool sift_cwbuf_append(Relation index, SiftCWbufHint *h, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref) {
	CF_RET(index, bool, false, sift_rs_cwbuf_append(index, h, schema, row, xmin, ref,&_cf_o, &_sift_eb));
}
void sift_cwbuf_stream_rewind(SiftCWbufStream *s) { SIFT_RS_CALL(NULL, sift_rs_cwbuf_stream_rewind(s, &_sift_eb)); }
bool sift_cwbuf_stream_next(SiftCWbufStream *s, SiftColBatch *b) {
	CF_RET(NULL, bool, false, sift_rs_cwbuf_stream_next(s, b,&_cf_o, &_sift_eb));
}
SiftCWbufStream *sift_cwbuf_stream_open(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, SiftXWait *stamp) { CF_RET(index, SiftCWbufStream *, NULL, sift_rs_cwbuf_stream_open(index, entry, schema, stamp,&_cf_o, &_sift_eb)); }
void sift_cwbuf_stream_close(SiftCWbufStream *s) { SIFT_RS_CALL(NULL, sift_rs_cwbuf_stream_close(s, &_sift_eb)); }
int64 sift_cwbuf_bulkdelete(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, IndexBulkDeleteCallback cb, void *cbstate, IndexBulkDeleteResult *stats) {
	int64 out = 0;
	(void) schema;
	SIFT_RS_CALL(index, sift_rs_cwbuf_bulkdelete(index, entry, cb, cbstate, stats, &out, &_sift_eb));
	return out;
}
SiftExtent *sift_cwbuf_pages(Relation index, const SiftSegEntry *entry, int *n) { CF_RET(index, SiftExtent *, NULL, sift_rs_cwbuf_pages(index, entry, n,&_cf_o, &_sift_eb)); }
void sift_cwbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *nrows, uint64 *npages) { SIFT_RS_CALL(index, sift_rs_cwbuf_summary(index, entry, nrows, npages, &_sift_eb)); }
bool sift_cwbuf_pending(Oid *index) {
	CF_RET(NULL, bool, false, sift_rs_cwbuf_pending(index,&_cf_o, &_sift_eb));
}
bool sift_cwbuf_flush(Relation index) {
	CF_RET(index, bool, false, sift_rs_cwbuf_flush(index,&_cf_o, &_sift_eb));
}
bool sift_cwbuf_pend(Relation index, SiftCWbufHint *h, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref, bool *crossed) {
	CF_RET(index, bool, false, sift_rs_cwbuf_pend(index, h, schema, row, xmin, ref, crossed,&_cf_o, &_sift_eb));
}
uint64 wbuf_count_rows(Relation index, const SiftSegEntry *entry, bool first_only) {
	CF_RET(index, uint64, 0, sift_rs_wbuf_count_rows(index, entry, first_only,&_cf_o, &_sift_eb));
}
uint64 sift_cwbuf_seal(Relation index, bool force) {
	CF_RET(index, uint64, 0, sift_rs_cwbuf_seal(index, force,&_cf_o, &_sift_eb));
}
uint64 sift_cwbuf_rotate(Relation index) {
	CF_RET(index, uint64, 0, sift_rs_cwbuf_rotate(index,&_cf_o, &_sift_eb));
}
uint64 sift_cwbuf_seal_vacuum(Relation index) {
	CF_RET(index, uint64, 0, sift_rs_cwbuf_seal_vacuum(index,&_cf_o, &_sift_eb));
}
void sift_cwbuf_flag_sealed(Relation index, const SiftSegEntry *entry) { SIFT_RS_CALL(index, sift_rs_cwbuf_flag_sealed(index, entry, &_sift_eb)); }
uint64 sift_cwbuf_inserted_since(Relation index, const SiftSegEntry *entry, const SiftColSchema *schema, TransactionId x) {
	CF_RET(index, uint64, 0, sift_rs_cwbuf_inserted_since(index, entry, schema, x,&_cf_o, &_sift_eb));
}
ArenaPut wbuf_arena_put(Relation index, uint64 gen, const ItemPointerData *tid, TransactionId xmin, const char *vals, Size len, Size limit) { CF_RET(index, int, 0, sift_rs_wbuf_arena_put(index, gen, tid, xmin, vals, len, limit,&_cf_o, &_sift_eb)); }
bool wbuf_arena_full(Relation index, uint64 gen, Size limit) {
	CF_RET(index, bool, false, sift_rs_wbuf_arena_full(index, gen, limit,&_cf_o, &_sift_eb));
}
bool sift_cwbuf_arena_asked_back(Relation index) {
	CF_RET(index, bool, false, sift_rs_cwbuf_arena_asked_back(index,&_cf_o, &_sift_eb));
}
void sift_cwbuf_arena_drop(Relation index, uint64 gen) { SIFT_RS_CALL(index, sift_rs_cwbuf_arena_drop(index, gen, &_sift_eb)); }
void sift_cwbuf_arena_forget(Oid indexoid) { SIFT_RS_CALL(NULL, sift_rs_cwbuf_arena_forget(indexoid, &_sift_eb)); }
void sift_cwbuf_arena_gc(void) { SIFT_RS_CALL(NULL, sift_rs_cwbuf_arena_gc(&_sift_eb)); }
PG_FUNCTION_INFO_V1(sift_col_arena_status);
Datum sift_col_arena_status(PG_FUNCTION_ARGS) {
	int64 v[9] = {0};
	Datum values[9];
	bool nulls[9] = {false};
	SIFT_RS_CALL(NULL, sift_rs_col_arena_status_vals(v, &_sift_eb));
	values[0] = Int32GetDatum((int32) v[0]);
	values[1] = Int32GetDatum((int32) v[1]);
	values[2] = Int64GetDatum(v[2]);
	values[3] = Int64GetDatum(v[3]);
	values[4] = Int64GetDatum(v[4]);
	values[5] = Int64GetDatum(v[5]);
	values[6] = Int64GetDatum(v[6]);
	values[7] = Int32GetDatum((int32) v[7]);
	values[8] = Int64GetDatum(v[8]);
	PG_RETURN_DATUM(sift_result_row(fcinfo, values, nulls));
}
static SiftRing written_ring;
uint32_t r3_b_written_ring_slot(void) { return SIFT_RING_SLOT(written_ring, 4); }
#ifdef SIFT_TESTING
#endif
typedef struct ArrCandResC {
	int idx;
	AttrNumber hatt;
	bool is_int;
	const char *elem_type;
	uint64 seen, rows, elems, bytes, distinct_arrs, distinct_els;
} ArrCandResC;
typedef struct CubeCandC {
	int leaf;
	AttrNumber hatt;
	int rank;
	uint32 fit;
	uint64 groups;
} CubeCandC;
typedef struct RowsPairC {
	uint32 ok;
	uint64 cells;
} RowsPairC;
extern bool sift_rs_kc_rows_pair_count(const uint64 *kx, const uint64 *ky, uint32 rows, uint32 limit,
									   uint64 *tab, uint32 slots, uint32 *cells_out);
static uint64
r3_cube_key(Datum d, bool isnull, const Form_pg_attribute att) {
	uint64		k;
	if (isnull)
		return 1;
	if (att->attbyval)
		k = sift_fib64((uint64) DatumGetInt64(d));
	else if (att->attlen == -1) {
		struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
		k = DatumGetUInt64(hash_any_extended((unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v), 0));
	}
	else
		k = DatumGetUInt64(hash_any_extended((unsigned char *) DatumGetPointer(d), att->attlen, 0));
	return k | 2;
}
#define R3_CUBE_STRETCHES		8
#define R3_CUBE_STRETCH_BLOCKS	256
#define R3_CUBE_SET_SLOTS		1024
#define R3_ROWS_CAP				(1 << 16)
#define R3_ROWS_SLOTS			(4 * SIFT_PAGG_ROWS_CELLS)
#define R3_ARR_SET_BITS			19
#define R3_ARR_SAMPLE_ROWS		4096
#define R3_ARR_SAMPLE_ELEMS		200000
SiftStatus
sift_r3_kc_cube_sample(Relation heap, CubeCandC *cands, int n, int *nst_out, SiftErrBuf *err) {
	CF_TRY(err,
		BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
		int			nst = (int) Min(R3_CUBE_STRETCHES, (nblocks + R3_CUBE_STRETCH_BLOCKS - 1) / R3_CUBE_STRETCH_BLOCKS);
		uint32		lim = (uint32) sift_limit(cube_groups, SIFT_PAGG_DEF_GROUPS);
		*nst_out = nst;
		if (nst > 0) {
			uint64	   *sets = palloc((size_t) n * R3_CUBE_SET_SLOTS * sizeof(uint64));
			uint32	   *seen = palloc((size_t) n * sizeof(uint32));
			MemoryContext row_cx = AllocSetContextCreate(CurrentMemoryContext, "sift cube ranking row", ALLOCSET_SMALL_SIZES);
			for (int s = 0; s < nst; s++) {
				BlockNumber start = (BlockNumber) ((uint64) s * nblocks / nst);
				BlockNumber len = Min(R3_CUBE_STRETCH_BLOCKS, nblocks / nst);
				TableScanDesc scan = table_beginscan_strat(heap, GetActiveSnapshot(), 0, NULL, true, false);
				TupleTableSlot *slot = table_slot_create(heap, NULL);
				memset(sets, 0, (size_t) n * R3_CUBE_SET_SLOTS * sizeof(uint64));
				memset(seen, 0, (size_t) n * sizeof(uint32));
				heap_setscanlimits(scan, start, len);
				while (table_scan_getnextslot(scan, ForwardScanDirection, slot)) {
					MemoryContext old = MemoryContextSwitchTo(row_cx);
					CHECK_FOR_INTERRUPTS();
					for (int i = 0; i < n; i++) {
						uint64	   *set = sets + (size_t) i * R3_CUBE_SET_SLOTS;
						bool		isnull;
						Datum		d;
						uint64		k;
						if (seen[i] > lim)
							continue;
						d = slot_getattr(slot, cands[i].hatt, &isnull);
						k = r3_cube_key(d, isnull, TupleDescAttr(RelationGetDescr(heap), cands[i].hatt - 1));
						sift_rs_kc_cube_set_insert(set, R3_CUBE_SET_SLOTS, &seen[i], k);
					}
					MemoryContextSwitchTo(old);
					MemoryContextReset(row_cx);
				}
				ExecDropSingleTupleTableSlot(slot);
				table_endscan(scan);
				for (int i = 0; i < n; i++) {
					cands[i].fit += seen[i] <= lim;
					cands[i].groups += seen[i];
				}
			}
			MemoryContextDelete(row_cx);
			pfree(seen);
			pfree(sets);
		}
	);
}
SiftStatus
sift_r3_kc_rows_sample(Relation heap, const CubeCandC *cands, int m, int nst, RowsPairC *pr_out, SiftErrBuf *err) {
	CF_TRY(err,
		BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
		uint64	   *keys[SIFT_PAGG_MAX_RDIMS];
		uint64	   *tab = palloc(R3_ROWS_SLOTS * sizeof(uint64));
		MemoryContext row_cx = AllocSetContextCreate(CurrentMemoryContext, "sift rows rollup row", ALLOCSET_SMALL_SIZES);
		for (int k = 0; k < m; k++)
			keys[k] = palloc(R3_ROWS_CAP * sizeof(uint64));
		for (int s = 0; s < nst; s++) {
			BlockNumber start = (BlockNumber) ((uint64) s * nblocks / nst);
			BlockNumber len = Min(R3_CUBE_STRETCH_BLOCKS, nblocks / nst);
			TableScanDesc scan = table_beginscan_strat(heap, GetActiveSnapshot(), 0, NULL, true, false);
			TupleTableSlot *slot = table_slot_create(heap, NULL);
			uint32		rows = 0;
			heap_setscanlimits(scan, start, len);
			while (rows < R3_ROWS_CAP && table_scan_getnextslot(scan, ForwardScanDirection, slot)) {
				MemoryContext old = MemoryContextSwitchTo(row_cx);
				CHECK_FOR_INTERRUPTS();
				for (int k = 0; k < m; k++) {
					bool		isnull;
					Datum		d = slot_getattr(slot, cands[k].hatt, &isnull);
					keys[k][rows] = r3_cube_key(d, isnull, TupleDescAttr(RelationGetDescr(heap), cands[k].hatt - 1));
				}
				rows++;
				MemoryContextSwitchTo(old);
				MemoryContextReset(row_cx);
			}
			for (int x = 0; x < m; x++)
				for (int y = x + 1; y < m; y++) {
					uint32		limit = Min(rows / 10, SIFT_PAGG_ROWS_CELLS);
					uint32		cells = 0;
					if (sift_rs_kc_rows_pair_count(keys[x], keys[y], rows, limit, tab, R3_ROWS_SLOTS, &cells)) {
						pr_out[x * m + y].ok++;
						pr_out[x * m + y].cells += cells;
					}
				}
			ExecDropSingleTupleTableSlot(slot);
			table_endscan(scan);
		}
		for (int k = 0; k < m; k++)
			pfree(keys[k]);
		pfree(tab);
		MemoryContextDelete(row_cx);
	);
}
static bool
r3_arr_set_add(uint64 *slot, uint64 *n, uint64 h) {
	return sift_rs_kc_arr_set_add(slot, UINT64CONST(1) << R3_ARR_SET_BITS, n, h);
}
static void
r3_arr_row(TupleTableSlot *slot, ArrCandResC *cands, uint64 **arrs, uint64 **els, Oid *elems, int n, MemoryContext row_cx) {
	MemoryContext old = MemoryContextSwitchTo(row_cx);
	CHECK_FOR_INTERRUPTS();
	for (int k = 0; k < n; k++) {
		ArrCandResC *c = &cands[k];
		bool		isnull;
		Datum		d = slot_getattr(slot, c->hatt, &isnull);
		c->seen++;
		if (isnull)
			continue;
		{
			ArrayType  *a = DatumGetArrayTypeP(d);
			bool		byval = get_typbyval(elems[k]);
			ArrayIterator it = array_create_iterator(a, 0, NULL);
			Datum		val;
			c->rows++;
			c->bytes += VARSIZE(a);
			r3_arr_set_add(arrs[k], &c->distinct_arrs, DatumGetUInt64(hash_any_extended((unsigned char *) a, VARSIZE(a), 0)));
			while (c->distinct_els < R3_ARR_SAMPLE_ELEMS && array_iterate(it, &val, &isnull)) {
				c->elems++;
				if (isnull)
					continue;
				if (byval)
					r3_arr_set_add(els[k], &c->distinct_els, sift_fib64((uint64) DatumGetInt64(val)));
				else {
					text	   *t = DatumGetTextPP(val);
					r3_arr_set_add(els[k], &c->distinct_els, DatumGetUInt64(hash_any_extended((unsigned char *) VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t), 0)));
				}
			}
			array_free_iterator(it);
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(row_cx);
}
SiftStatus
sift_r3_kc_arr_sample(Relation heap, Relation index, const SiftColSample *sample, ArrCandResC *cands_out, int *n_out, SiftErrBuf *err) {
	CF_TRY(err,
		uint64	   *arrs[16], *els[16];
		Oid			elems[16];
		int			n = 0;
		BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
		int			nst = (int) Min(R3_CUBE_STRETCHES, (nblocks + R3_CUBE_STRETCH_BLOCKS - 1) / R3_CUBE_STRETCH_BLOCKS);
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index) && n < 16; i++) {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);
			Oid			elem = sift_col_is_array_type(att->atttypid) ? get_element_type(att->atttypid) : InvalidOid;
			if (!OidIsValid(elem) || !sift_shred_array_elem_ok(elem) || index->rd_index->indkey.values[i] == 0 ||
				strcmp(quote_identifier(NameStr(att->attname)), NameStr(att->attname)) != 0)
				continue;
			memset(&cands_out[n], 0, sizeof(ArrCandResC));
			cands_out[n].idx = i;
			cands_out[n].hatt = index->rd_index->indkey.values[i];
			cands_out[n].is_int = elem == INT2OID || elem == INT4OID || elem == INT8OID;
			cands_out[n].elem_type = elem == INT2OID ? "int2" : elem == INT4OID ? "int4" : elem == INT8OID ? "int8" : "text";
			elems[n] = elem;
			arrs[n] = palloc0(sizeof(uint64) << R3_ARR_SET_BITS);
			els[n] = palloc0(sizeof(uint64) << R3_ARR_SET_BITS);
			n++;
		}
		*n_out = n;
		if (n > 0) {
			MemoryContext row_cx = AllocSetContextCreate(CurrentMemoryContext, "sift array sample row", ALLOCSET_DEFAULT_SIZES);
			if (sample != NULL) {
				TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
				int			rows = Min(sample->nrows, R3_ARR_SAMPLE_ROWS);
				for (int r = 0; r < rows; r++) {
					ExecStoreHeapTuple(sample->rows[(uint64) r * sample->nrows / rows].tuple, slot, false);
					r3_arr_row(slot, cands_out, arrs, els, elems, n, row_cx);
				}
				ExecDropSingleTupleTableSlot(slot);
			}
			else
				for (int s = 0; s < nst; s++) {
					BlockNumber start = (BlockNumber) ((uint64) s * nblocks / nst);
					BlockNumber len = Min(R3_CUBE_STRETCH_BLOCKS, nblocks / nst);
					TableScanDesc scan = table_beginscan_strat(heap, GetActiveSnapshot(), 0, NULL, true, false);
					TupleTableSlot *slot = table_slot_create(heap, NULL);
					heap_setscanlimits(scan, start, len);
					for (uint32 r = 0; r < (uint32) (R3_ARR_SAMPLE_ROWS / nst) && table_scan_getnextslot(scan, ForwardScanDirection, slot); r++)
						r3_arr_row(slot, cands_out, arrs, els, elems, n, row_cx);
					ExecDropSingleTupleTableSlot(slot);
					table_endscan(scan);
				}
			MemoryContextDelete(row_cx);
			for (int k = 0; k < n; k++) {
				pfree(arrs[k]);
				pfree(els[k]);
			}
		}
	);
}
