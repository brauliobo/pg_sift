/*
 * src/host_pg/f1_pg_maint_fold.c - Thin PG leaf primitives for Format 1 tombstone fold,
 * DV settle, and net pre-aggregate write (orchestration in r3_f1_bm_ffi/maint/{fold,dv_net_orch}.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/f1/tomb/dv.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "commands/vacuum.h"
#include "storage/buffile.h"
#include "storage/procarray.h"
#include "col/f1/maint/int.h"
#include "core/maint/dir_maint.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "core/subxact.h"
#include "core/wal_conflict.h"
#include "access/xlog.h"
#include "bm25/merge/merge.h"
#include "col/f1/build.h"
#include "col/f1/order/bound.h"
#include "col/f1/order/sort.h"
#include "core/cmp.h"
#include "core/f1/dirpart.h"
#include "core/maint/pacer.h"
#include "core/test_phase.h"
#include "core/worker.h"
struct DvSettle {
	Relation	index;
	MemoryContext cxt,
				segcx;
	void	   *rs;
	SiftDvRec  *rec;
};
typedef struct R3Mark {
	uint64		key;
	uint32		xid,
				rows;
	uint16		kind;
} R3Mark;
typedef struct R3Marks {
	bool		ordered;
	SiftTombWalk walk;
	SiftTombEach each;
	const SiftTomb *a;
	uint32		n,
				i;
} R3Marks;
typedef struct R3Fold {
	R3Marks		marks;
	MemoryContext cxt;
	Relation	index,
				heap;
	SiftTombLog *log;
	SiftKey	   *keys;
	uint32		n;
	BufFile	   *spill;
	BlockNumber nblocks;
	Buffer		buf;
	IndexBulkDeleteResult stats;
	uint64		removed;
	SiftMemTracker mt;
} R3Fold;
typedef struct R3NetStep {
	const SiftSegEntry *entry;
	StringInfo	net;
	uint64		written;
} R3NetStep;
void sift_cpg_mnt_dv_or_bits_cb(const void *rec, uint64 *mask) { sift_dv_or_bits((const SiftDvRec *) rec, mask); }
void sift_cpg_mnt_dv_rows_cb(const void *rec, uint32 *rows) { sift_dv_rows((const SiftDvRec *) rec, rows); }
DvSettle *sift_col_dv_settle_begin(Relation index) {
	MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift deletion records", ALLOCSET_DEFAULT_SIZES), old;
	DvSettle   *st = MemoryContextAllocZero(cxt, sizeof(DvSettle));
	SiftDirSnapshot *dir;
	st->index = index;
	st->cxt = cxt;
	st->segcx = sift_mem_allocset_create(cxt, "sift deletion records segment");
	old = MemoryContextSwitchTo(cxt);
	dir = sift_dir_read(index);
	MemoryContextSwitchTo(old);
	st->rs = sift_rs_dv_settle_new(index, st->segcx, dir->segs, dir->nsegs);
	st->rec = MemoryContextAlloc(cxt, sizeof(SiftDvRec));
	return st;
}
void sift_col_dv_settle_end(DvSettle *st) {
	CF_CALL(st->index, sift_rs_dv_settle_free(st->rs, &_sift_eb));
	MemoryContextDelete(st->cxt);
}
bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n) {
	bool		live = false;
	sift_dv_decode(slots, n, st->rec);
	if (TransactionIdIsNormal(st->rec->xid) && sift_xid_state(st->rec->xid) == SIFT_XID_ABORTED)
		return true;
	CF_CALL(st->index, sift_rs_dv_settle_rec_live(st->rs, st->rec->gen, st->rec->desc.part, st->rec->desc.row_lo, st->rec->desc.span, sift_cpg_mnt_dv_or_bits_cb, st->rec, NULL, &live, &_sift_eb));
	return !live;
}
uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys) {
	uint32		nk = 0;
	sift_dv_decode(slots, n, st->rec);
	*keys = palloc(Max(st->rec->desc.count, 1) * sizeof(SiftKey));
	CF_CALL(st->index, sift_rs_dv_settle_rec_keys(st->rs, st->rec->gen, st->rec->desc.part, st->rec->desc.row_lo, st->rec->desc.span, st->rec->desc.count, false, sift_cpg_mnt_dv_rows_cb, st->rec, *keys, &nk, &_sift_eb));
	return nk;
}
void *sift_cpg_dv_settle_rs(DvSettle *st) { return st->rs; }
SiftDvRec *sift_cpg_dv_settle_rec(DvSettle *st) { return st->rec; }
static int r3_key_cmp(const void *a, const void *b) {
	SiftKey		x = *(const SiftKey *) a,
				y = *(const SiftKey *) b;
	return x < y ? -1 : x > y;
}
static bool r3_fold_dead(ItemPointer tid, void *arg) {
	R3Fold	   *f = arg;
	SiftKey		k = sift_key_from_tid(tid);
	return bsearch(&k, f->keys, f->n, sizeof(SiftKey), r3_key_cmp) != NULL;
}
static R3Marks *r3_marks_each(SiftTombLog *log) {
	R3Marks	   *m = palloc0(sizeof(R3Marks));
	sift_tomb_each_begin(&m->each, log, CurrentMemoryContext);
	return m;
}
SiftStatus sift_r3_fold_committed(uint32 xid, bool *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_xid_state(xid) == SIFT_XID_COMMITTED); }
SiftStatus sift_r3_marks_next(void *marks, R3Mark *out, uint32 max, uint32 *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Marks *m = marks;
		uint32 n = 0;
		while (n < max) {
			const SiftTomb *t;
			if (m->ordered) {
				if ((t = sift_tomb_walk_next(&m->walk)) == NULL)
					break;
			}
			else {
				if (m->i == m->n) {
					m->i = 0;
					if ((m->a = sift_tomb_each_next(&m->each, &m->n)) == NULL) {
						m->n = 0;
						break;
					}
				}
				t = &m->a[m->i++];
			}
			out[n++] = (R3Mark) {t->key, t->xid, !m->ordered && t->kind == SIFT_TOMB_DVEC ? sift_dv_head_rows(t) : 0, t->kind};
		}
		*out_n = n;
	);
}
SiftStatus sift_r3_dv_fold_marks(void *log_p, void **out, SiftErrBuf *eb) {
	CF_TRY(eb,
		*out = ((SiftTombLog *) log_p)->dvecs > 0 && !RecoveryInProgress() ? r3_marks_each(log_p) : NULL;
	);
}
SiftStatus sift_r3_marks_end(void *marks, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_tomb_each_end(&((R3Marks *) marks)->each);
		pfree(marks);
	);
}
SiftStatus sift_r3_fold_begin(void *index_p, void **out, uint32 *hz, uint32 *cap, uint32 *space, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		*out = NULL;
		if (!RecoveryInProgress() && sift_maint_lock(index, false)) {
			SiftTombLog *log = sift_col_log(index);
			if (log == NULL)
				sift_maint_unlock(index);
			else {
				MemoryContext cxt = AllocSetContextCreate(CurrentMemoryContext, "sift fold keys", ALLOCSET_DEFAULT_SIZES);
				R3Fold *f = MemoryContextAllocZero(cxt, sizeof(R3Fold));
				sift_tomb_sync_all(index, log);
				*hz = GetOldestNonRemovableTransactionId(NULL);
				*cap = (uint32) Min((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2 / sizeof(SiftKey), PG_INT32_MAX);
				*space = Min(1024, *cap);
				f->cxt = cxt;
				f->index = index;
				f->log = log;
				sift_mem_init_sub(&f->mt, "col_fold_keys", cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
				f->keys = MemoryContextAllocHuge(cxt, (Size) (*space) * sizeof(SiftKey));
				f->heap = table_open(index->rd_index->indrelid, AccessShareLock);
				f->nblocks = RelationGetNumberOfBlocks(f->heap);
				f->marks.ordered = true;
				sift_tomb_walk_begin(&f->marks.walk, log);
				*out = f;
			}
		}
	);
}
SiftStatus sift_r3_fold_keys(void *st, uint32 space, SiftKey **out, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		if (space > 0)
			f->keys = repalloc_huge(f->keys, (Size) space * sizeof(SiftKey));
		*out = f->keys;
	);
}
SiftStatus sift_r3_fold_item_dead(void *st, uint64 key, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		BlockNumber blk = (BlockNumber) (key >> 16);
		OffsetNumber off = (OffsetNumber) (key & 0xFFFF);
		*out = blk >= f->nblocks;
		if (!*out) {
			if (!BufferIsValid(f->buf) || BufferGetBlockNumber(f->buf) != blk) {
				if (BufferIsValid(f->buf))
					ReleaseBuffer(f->buf);
				f->buf = ReadBuffer(f->heap, blk);
			}
			LockBuffer(f->buf, BUFFER_LOCK_SHARE);
			Page pg = BufferGetPage(f->buf);
			*out = off <= PageGetMaxOffsetNumber(pg) && ItemIdIsDead(PageGetItemId(pg, off));
			LockBuffer(f->buf, BUFFER_LOCK_UNLOCK);
		}
	);
}
SiftStatus sift_r3_fold_spill(void *st, uint32 n, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		if (f->spill == NULL) {
			MemoryContext old = MemoryContextSwitchTo(f->cxt);
			f->spill = BufFileCreateTemp(false);
			MemoryContextSwitchTo(old);
		}
		BufFileWrite(f->spill, f->keys, (size_t) n * sizeof(SiftKey));
	);
}
SiftStatus sift_r3_fold_unspill(void *st, uint32 n, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		if (n == 0)
			BufFileSeek(f->spill, 0, 0, SEEK_SET);
		else
			BufFileReadExact(f->spill, f->keys, (size_t) n * sizeof(SiftKey));
	);
}
SiftStatus sift_r3_fold_walked(void *st, uint32 newest, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		sift_tomb_walk_end(&f->marks.walk);
		if (BufferIsValid(f->buf))
			ReleaseBuffer(f->buf);
		table_close(f->heap, AccessShareLock);
		if (TransactionIdIsValid(newest))
			(void) sift_wal_snapshot_conflict(f->index, InvalidBlockNumber, FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), newest));
	);
}
SiftStatus sift_r3_fold_clear(void *st, uint32 n, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		f->n = n;
		sift_mem_assert_within(&f->mt);
		SiftDirSnapshot *sn = sift_dir_read(f->index);
		int *ord = palloc(Max(sn->nsegs, 1) * sizeof(int));
		MemoryContext scx = maint_segment_cx();
		for (int k = 0, nn = sift_dir_clear_order(sn, ord); k < nn; k++) {
			if (sn->segs[ord[k]].kind == SIFT_SEG_IMMUTABLE) {
				f->removed += sift_cseg_clear_keys(sift_cseg_open(f->index, &sn->segs[ord[k]], scx), f->keys, f->n);
				MemoryContextReset(scx);
			}
			else
				maint_bulkdelete_wbuf(f->index, &sn->segs[ord[k]], r3_fold_dead, f, &f->stats);
			SIFT_CLEAR_TEST_POINT();
		}
		for (int i = 0; i < sn->nsegs; i++)
			if (sn->segs[i].kind == SIFT_SEG_TOMB)
				maint_bulkdelete_tomb(f->index, &sn->segs[i], r3_fold_dead, f, &f->stats);
		MemoryContextDelete(scx);
		pfree(ord);
		sift_dir_free(sn);
	);
}
SiftStatus sift_r3_fold_end(void *st, bool dropped, uint64 *out_rem, SiftErrBuf *eb) {
	CF_TRY(eb,
		R3Fold *f = st;
		Relation index = f->index;
		if (!dropped && f->log->dvecs > 0) {
			SiftDirSnapshot *sn = sift_dir_read(index);
			for (int i = 0; i < sn->nsegs; i++)
				if (sn->segs[i].kind == SIFT_SEG_TOMB)
					maint_bulkdelete_tomb(index, &sn->segs[i], NULL, NULL, &f->stats);
			sift_dir_free(sn);
		}
		*out_rem = f->removed + (uint64) f->stats.tuples_removed;
		if (*out_rem > 0)
			sift_dir_update(index, &(SiftDirChange){.extra = InvalidBuffer});
		if (f->spill != NULL)
			BufFileClose(f->spill);
		MemoryContextDelete(f->cxt);
		sift_maint_unlock(index);
	);
}
SiftStatus sift_r3_fold_due_probe(void *index_p, void **log_out, int *state, uint64 *foldable, uint64 *foldable_dv, uint64 *rows, uint64 *paid, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) index_p;
		SiftTombLog *log = sift_col_log(index);
		*log_out = log;
		*state = log == NULL ? 0 : log->fold_due ? 1 : 2;
		*rows = *paid = *foldable = *foldable_dv = 0;
		if (*state == 2) {
			SiftDirSnapshot *snap = sift_col_dir_read(index, false);
			for (int i = 0; i < snap->nsegs; i++)
				if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
					*rows += snap->segs[i].ndocs;
			*paid = sift_col_marks_paid(index, &snap->meta, log->gen);
			*foldable = log->foldable;
			*foldable_dv = log->foldable_dv;
			sift_dir_free(snap);
		}
	);
}
SiftStatus sift_r3_fold_due_marks(void *log_p, void **out, uint32 *hz, SiftErrBuf *eb) {
	CF_TRY(eb,
		*hz = GetOldestNonRemovableTransactionId(NULL);
		*out = r3_marks_each(log_p);
	);
}
SiftStatus sift_r3_fold_due_set(void *log_p, uint64 foldable, uint64 foldable_dv, bool due, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftTombLog *log = log_p;
		log->foldable = foldable;
		log->foldable_dv = foldable_dv;
		log->fold_due = due;
	);
}
uint64 sift_col_net_write(SiftWriteTarget *wt, SiftColSegment *seg, const SiftSegEntry *entry, StringInfo net, int *nextents) {
	const SiftSegHeaderData *old = seg->hdr;
	uint64		at,
				blocks = 0;
	uint32		keep_pages = seg->sr.npages - sift_cseg_net_pages(seg, &at),
				mlen;
	SiftStreamWriter *sw;
	int			nadd,
				nlist = 0,
				nrel = 0;
	SiftExtent *add,
			   *list,
			   *rel;
	const void *mir;
	SiftSegEntry fresh;
	SiftMaintSwitch swd;
	sift_cseg_net_finish(net, at);
	sw = sift_sw_begin(wt, entry->gen);
	sift_sw_write(sw, net->data, net->len);
	add = sift_sw_finish(sw, &nadd);
	list = palloc((old->nextents + nadd) * sizeof(SiftExtent));
	rel = palloc((old->nextents + 1) * sizeof(SiftExtent));
	if (!sift_rs_net_split_extents(old->extents, old->nextents, keep_pages, add, nadd, list, &nlist, rel, &nrel, &blocks)) {
		*nextents = nlist;
		return 0;
	}
	mir = sift_cseg_mirror_for(seg, nlist, &mlen);
	fresh = *entry;
	fresh.header_blk = sift_wt_write_seghdr(wt, old, list, nlist, mir, mlen);
	rel[nrel++] = (SiftExtent){entry->header_blk, 1};
	fresh.flags |= SIFT_SEG_NET;
	fresh.bytes = entry->bytes + (blocks - (seg->sr.npages - keep_pages)) * BLCKSZ;
	swd = (SiftMaintSwitch){.old = &entry->gen, .nold = 1, .neu = &fresh};
	sift_wt_finish(wt);
	sift_wt_publish(wt, &(SiftDirChange){.fn = sift_maint_switch_segments, .arg = &swd, .nadd = 1, .release = rel, .nrelease = nrel, .extra = InvalidBuffer});
	return blocks + 1;
}
static void r3_net_write_cb(Relation idx, SiftWriteTarget *wt, const void *arg) {
	R3NetStep  *st = (R3NetStep *) arg;
	SiftColSegment *seg = sift_cseg_open(idx, st->entry, CurrentMemoryContext);
	int			ne;
	st->written = sift_col_net_write(wt, seg, st->entry, st->net, &ne);
	if (st->written == 0)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the net pre-aggregates need %d extents, the header holds %d", ne, (int) SIFT_MAX_EXTENTS), errhint("Merge the segments first (sift.col_merge) so that the segment is written in fewer extents.")));
	sift_cseg_close(seg);
}
SiftStatus sift_cpg_mnt_net_write_cb(void *idx_p, const SiftSegEntry *e, StringInfo net, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation index = (Relation) idx_p;
		R3NetStep st = {.entry = e, .net = net};
		TimestampTz start = GetCurrentTimestamp();
		if (run_step(index, false, r3_net_write_cb, &st) == SIFT_STEP_DONE && st.written > 0)
			sift_log_maint(index, "wrote the net pre-aggregates of", start, e->ndocs, st.written * BLCKSZ);
	);
}
typedef struct R3RootsG {
	uint64	   *gen;
	int			n;
} R3RootsG;
typedef struct R3RootsCtx {
	Relation	index,
				heap;
	bool		found;
} R3RootsCtx;
static void r3_set_roots(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *a) {
	const R3RootsG *g = a;
	(void) m;
	(void) e;
	for (int i = 0; i < d->nsegs; i++)
		for (int k = 0; k < g->n; k++)
			if (d->segs[i].gen == g->gen[k] && d->segs[i].kind == SIFT_SEG_IMMUTABLE)
				d->segs[i].flags |= SIFT_SEG_ROOTS;
}
static void r3_str_root_cb(void *arg) {
	R3RootsCtx *c = arg;
	TupleDesc desc = RelationGetDescr(c->index);
	IndexInfo *info = BuildIndexInfo(c->index);
	EState *es = CreateExecutorState();
	TupleTableSlot *sl = table_slot_create(c->heap, NULL);
	TableScanDesc sc = sift_table_beginscan(c->heap, SnapshotAny, 0, NULL);
	SiftMemTracker mt;
	sift_mem_init_sub(&mt, "col_roots_verify", CurrentMemoryContext, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	bool found = false;
	uint64 n = 0;
	GetPerTupleExprContext(es)->ecxt_scantuple = sl;
	while (!found && table_scan_getnextslot(sc, ForwardScanDirection, sl)) {
		Datum vals[INDEX_MAX_KEYS];
		bool nulls[INDEX_MAX_KEYS];
		if ((++n & 255) == 0)
			sift_mem_assert_within(&mt);
		if ((n & 1023) == 0)
			sift_vacuum_delay_point();
		FormIndexDatum(info, sl, es, vals, nulls);
		for (int i = 0; !found && i < info->ii_NumIndexAttrs; i++)
			if (TupleDescAttr(desc, i)->atttypid == JSONBOID && !nulls[i]) {
				MemoryContext old = MemoryContextSwitchTo(GetPerTupleMemoryContext(es));
				JsonbValue v;
				found = JsonbExtractScalar(&DatumGetJsonbP(vals[i])->root, &v) && v.type == jbvString;
				MemoryContextSwitchTo(old);
			}
		ResetPerTupleExprContext(es);
	}
	table_endscan(sc);
	ExecDropSingleTupleTableSlot(sl);
	FreeExecutorState(es);
	c->found = found;
}
void sift_cpg_mnt_roots_check_commit(Relation index, Relation heap, uint64 *gens, int ngens, uint64 nd) {
	R3RootsG g = {gens, ngens};
	TimestampTz st = GetCurrentTimestamp();
	bool has_j = false, found = false;
	for (int i = 0; i < RelationGetDescr(index)->natts; i++)
		if (TupleDescAttr(RelationGetDescr(index), i)->atttypid == JSONBOID) {
			has_j = true;
			break;
		}
	if (has_j) {
		R3RootsCtx ctx = {index, heap, true};
		ErrorData *e = sift_run_in_subxact(r3_str_root_cb, &ctx, NULL, NULL, 0);
		if (e == NULL)
			found = ctx.found;
		else {
			found = true;
			ereport(LOG, (errmsg("sift_col index \"%s\": the string roots of its documents could not be looked for: %s", RelationGetRelationName(index), e->message)));
			FreeErrorData(e);
		}
	}
	if (!found) {
		sift_dir_update(index, &(SiftDirChange){.fn = r3_set_roots, .arg = &g, .extra = InvalidBuffer});
		sift_log_maint(index, "flagged the string roots of", st, nd, 0);
	}
}
typedef struct R3HeapDead {
	IndexFetchTableData *scan;
	TupleTableSlot *slot;
	BlockNumber nblocks;
	SiftDirSnapshot *snap;
	int *ord;
	MemoryContext scx;
} R3HeapDead;
static bool r3_heap_dead(const ItemPointerData *tid, void *arg) {
	R3HeapDead *h = arg;
	ItemPointerData t = *tid;
	bool ag = false, ad = false;
	if (ItemPointerGetBlockNumber(tid) >= h->nblocks)
		return true;
	table_index_fetch_tuple(h->scan, &t, SnapshotAny, h->slot, &ag, &ad);
	return ad;
}
void sift_cpg_mnt_reap_begin(CpgCall *c) {
	Relation index = c->p[0], heap = c->p[1];
	const SiftColLeafStats *ls = sift_col_leaf_stats(index, false);
	bool fl = false;
	for (int k = 0; k < sift_col_index_defs(index)->ncols; k++)
		fl |= ls[k].has_ovf;
	c->b[0] = fl;
	if (fl) {
		R3HeapDead *h = palloc0(sizeof(R3HeapDead));
		h->scan = sift_table_index_fetch_begin(heap);
		h->slot = table_slot_create(heap, NULL);
		h->nblocks = RelationGetNumberOfBlocks(heap);
		h->snap = sift_dir_read(index);
		h->ord = palloc(Max(h->snap->nsegs, 1) * sizeof(int));
		h->scx = maint_segment_cx();
		c->p[0] = h->scx;
		c->p[1] = h->snap->segs;
		c->p[2] = h->ord;
		c->p[3] = (void *) r3_heap_dead;
		c->p[4] = h;
		c->i[0] = sift_dir_clear_order(h->snap, h->ord);
	}
}
void sift_cpg_mnt_reap_end(void *state) {
	R3HeapDead *h = state;
	MemoryContextDelete(h->scx);
	ExecDropSingleTupleTableSlot(h->slot);
	table_index_fetch_end(h->scan);
	pfree(h->ord);
	sift_dir_free(h->snap);
	pfree(h);
}
extern void sift_rs_maint_keycut_spans(const SiftColSegment *seg, MemoryContext mcxt, SbSpans *out);
extern SiftStatus sift_rs_maint_view_open_segs(void *index, MemoryContext cx, const SiftSegEntry *segs, int nsegs, RewriteView *v, uint32 *units, bool key_cut, int cut_leaf, void *conn, void *scope, SiftStatus (*spans_cb)(SiftColSegment *, SbSpans *, SiftErrBuf *), SiftStatus (*conn_stale_cb)(void *, SiftColSegment *, bool *, SiftErrBuf *), SiftStatus (*scope_stale_cb)(void *, SiftColSegment *, bool *, SiftErrBuf *), const SiftSegEntry *entries, const SiftDirPart *parts, int nrec, SiftErrBuf *err);
extern SiftStatus sift_rs_maint_merge_segments(void *index, const SiftColSchema *schema, const void *policy, const SiftCPaggSpec *pagg, const SiftSegEntry *in, int n, int format, const void *freeze, void *freeze_arg, uint64 part_bytes, int window_parts, const MergeSlice *slice, int *out_n, SiftErrBuf *eb);
typedef struct MergeRelInfoC {
	bool		is_index,
				key_cut;
	const void *r;
	const SiftColSchema *schema;
	const void *policy;
	const SiftCPaggSpec *pagg;
	int			ncut,
				nscope,
				nconn;
	int			cut[SIFT_COL_CUT_MAX];
	int			scope_leaf[SIFT_SCOPE_MAX];
	const bool *scope_cols[SIFT_SCOPE_MAX];
	uint32		aim_rows;
	uint64		heap_sbs;
} MergeRelInfoC;
typedef struct R3Refill {
	const uint64 *old;
	int			nold;
	const SiftSegEntry *neu;
	int			nneu;
	const uint64 *ents;
	int			nents;
	const SiftScopeStamps *mine;
} R3Refill;
static void r3_refill_switch(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) {
	R3Refill   *rf = arg;
	int			n = 0;
	(void) extra;
	for (int i = 0; i < dir->nsegs; i++) {
		bool		drop = false;
		for (int k = 0; k < rf->nold; k++)
			if (rf->old[k] == dir->segs[i].gen) {
				drop = true;
				break;
			}
		if (!drop)
			dir->segs[n++] = dir->segs[i];
	}
	if (n + rf->nneu > SIFT_DIR_WIDE_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the directory has no room for the %d scope segments this refill wrote", rf->nneu), errhint("Merge the segments first (sift.col_merge()).")));
	sift_scope_floor_raise(meta, dir, rf->mine, rf->ents, rf->nents);
	memcpy(dir->segs + n, rf->neu, rf->nneu * sizeof(SiftSegEntry));
	dir->nsegs = n + rf->nneu;
	meta->flags &= ~SIFT_META_FAILURES_MASK;
}
static SbSpans seg_spans(SiftColSegment *seg) {
	SbSpans		sp = {0};
	if (!(sift_col_is_index(seg->index) && sift_col_key_cut(sift_col_rel(seg->index)))) {
		sp.n = sift_cseg_sb_spans(seg, &sp.r);
		sp.by_tid = sift_cseg_keyed(&seg->entry) && sift_cseg_tid_ordered(&seg->entry);
		return sp;
	}
	sift_rs_maint_keycut_spans(seg, CurrentMemoryContext, &sp);
	return sp;
}
static SiftStatus r3_vo_spans_cb(SiftColSegment *seg, SbSpans *out, SiftErrBuf *eb) { CF_TRY(eb, *out = seg_spans(seg)); }
static SiftStatus r3_vo_conn_cb(void *c, SiftColSegment *seg, bool *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_conn_stale((SiftConnStale *) c, seg)); }
static SiftStatus r3_vo_scope_cb(void *s, SiftColSegment *seg, bool *out, SiftErrBuf *eb) { CF_TRY(eb, *out = sift_scope_stale((SiftScopeStale *) s, seg)); }
bool sift_cpg_mrg_same_leaves_cb(const SiftColSchema *a, const SiftColSchema *b, void *idx) { return sift_cschema_same_leaves(a, b, RelationGetDescr((Relation) idx)); }
static bool mrg_mostly_dead(Relation index, const SiftSegEntry *e) { CF_RET(index, bool, false, sift_rs_maint_mostly_dead_idx(index, e, &_cf_o, &_sift_eb)); }
uint64 sift_cpg_mrg_wbuf_decoded_cb(void *idx, const void *meta, uint64 gen) { return sift_cwbuf_decoded((Relation) idx, (const SiftMetaPageData *) meta, gen); }
void sift_cpg_mrg_spans_cb(SiftColSegment *seg, SbSpans *out) { *out = seg_spans(seg); }
bool sift_cpg_mrg_same_tier_cb(const void *pol, const SiftSegEntry *e, int k) { return sift_merge_same_tier((const SiftMergePolicy *) pol, e, k); }
bool sift_cpg_mrg_mostly_dead_cb(void *idx, const SiftSegEntry *e) { return mrg_mostly_dead((Relation) idx, e); }
SiftStatus sift_cpg_mrg_sw_bound_cb(SiftColSegment *seg, bool hi, SiftBound *b, bool *ok, SiftErrBuf *eb) { CF_TRY(eb, *ok = sift_colk_segment_bound(seg, hi, b)); }
SiftStatus sift_cpg_mrg_rel_info(void *idx_p, MemoryContext cx, MergeRelInfoC *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		Relation idx = (Relation) idx_p;
		memset(out, 0, sizeof(*out));
		out->is_index = sift_col_is_index(idx);
		if (out->is_index) {
			const SiftColRel *r = sift_col_rel_private(idx, cx);
			out->r = r;
			out->schema = r->schema;
			out->policy = r->f1->policy;
			out->pagg = &r->f1->pagg;
			out->key_cut = sift_col_key_cut(r);
			out->ncut = r->f1->ncut;
			out->nscope = r->nscope;
			out->nconn = r->f1->nconn;
			for (int i = 0; i < r->f1->ncut && i < SIFT_COL_CUT_MAX; i++)
				out->cut[i] = r->f1->cut[i];
			for (int s = 0; s < r->nscope && s < SIFT_SCOPE_MAX; s++) {
				out->scope_leaf[s] = r->scope_leaf[s];
				out->scope_cols[s] = r->scope_cols[s];
			}
			out->aim_rows = sift_colk_aim_rows(idx);
			out->heap_sbs = sift_colk_heap_sbs(idx);
		}
	);
}
SiftStatus sift_cpg_mrg_exec_op(int op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (op == 1) {
			struct SiftScopeFill *sf = NULL;
			c->p[2] = maint_scope_fill_begin(c->p[0], c->p[1], c->u[0], &sf);
			c->p[3] = sf;
		} else if (op == 2)
			c->i[1] = sift_scope_cut(c->p[0], (int) c->i[0], c->p[1]);
		else if (op == 3)
			sift_scope_report(c->p[0], c->p[1], (int) c->i[0], c->u[0], c->u[1], c->u[2], c->u[3]);
		else if (op == 4) {
			SiftScopeStamps stamps;
			sift_scope_fill_stamps(c->p[1], &stamps);
			sift_conn_fill_end(c->p[2]);
			SiftMaintInputs mi = sift_maint_inputs(c->p[0], c->p[3], (int) c->i[0]);
			R3Refill rf = {mi.gens, (int) c->i[0], c->p[4], (int) c->i[1], c->p[5], (int) c->i[2], &stamps};
			sift_dir_update(c->p[0], &(SiftDirChange){.fn = r3_refill_switch, .arg = &rf, .release = mi.release, .nrelease = mi.nrelease, .nadd = (int) c->i[1], .extra = InvalidBuffer});
		} else if (op == 5)
			sift_wt_pace_worker(c->p[0]);
		else if (op == 6) {
			SiftColFill *fill = sift_conn_fill_begin(c->p[0], c->p[1], c->u[0]);
			if (c->b[0])
				fill = sift_scope_fill_hook(sift_scope_fill_carry(c->p[0], c->p[1], c->p[2]), fill, (int) c->i[0]);
			c->p[3] = fill;
		} else if (op == 7)
			sift_conn_fill_end(c->p[0]);
		else if (op == 8) {
#ifdef SIFT_TESTING
			sift_col_test_inval(c->p[0]);
#endif
		} else if (op == 9) {
#ifdef SIFT_TESTING
			if (c->i[0] == 1)
				elog(PANIC, "sift test: the merge stops after its first partition, before the segments replace the old ones");
			else if (c->i[0] == 2) {
				if (sift_test_col_merge_panic && c->b[0])
					elog(PANIC, "sift test: a slice of the merge of a build stops before the segments replace the old ones");
				if (sift_test_col_refresh_sleep_ms > 0) {
					pg_usleep(sift_test_col_refresh_sleep_ms * 1000L);
					CHECK_FOR_INTERRUPTS();
				}
			} else {
				if (sift_test_col_rollup_panic_armed || sift_test_col_merge_panic)
					elog(PANIC, "sift test: the merge stops before the new segment replaces the old ones");
				if (sift_test_col_merge_error)
					ereport(ERROR, (errcode(sift_test_col_merge_error == 2 ? ERRCODE_ADMIN_SHUTDOWN : ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift test: the merge stops before the new segment replaces the old ones")));
				if (sift_test_col_refresh_sleep_armed > 0)
					pg_usleep(sift_test_col_refresh_sleep_armed * 1000L);
			}
#endif
		} else if (op == 10) {
			if (c->p[0] != NULL)
				sift_mem_assert_within(c->p[0]);
			if (c->p[1] != NULL)
				sift_mem_assert_within(c->p[1]);
		} else if (op == 11)
			c->u[0] = sift_maint_inputs(c->p[0], c->p[1], (int) c->i[0]).bytes;
		else if (op == 12) {
			SiftDirSnapshot *d = c->p[0];
			c->p[1] = d->segs;
			c->i[0] = d->nsegs;
		} else if (op == 13) {
			SiftMemTracker *mt_m = palloc0(sizeof(SiftMemTracker)), *mt_i = palloc0(sizeof(SiftMemTracker)), *mt_w = palloc0(sizeof(SiftMemTracker));
			sift_mem_init_sub(mt_m, "col_merge", c->p[0], false, (Size) c->u[0]);
			sift_mem_init_sub(mt_i, "col_merge_inputs", c->p[1], false, (Size) c->u[0] * 2 / 5);
			mt_i->parent = mt_m;
			sift_mem_init_sub(mt_w, "col_merge_window", c->p[2], false, (Size) c->u[0] / 5);
			c->p[3] = mt_i;
			c->p[4] = mt_w;
		}
	);
}
static RewriteView *view_open(Relation index, const SiftDirSnapshot *snap, MemoryContext cx) {
	RewriteView *v = MemoryContextAllocZero(cx, sizeof(RewriteView));
	int			room = Max(snap->nsegs, 1),
				nrec = 0;
	bool		kc = sift_col_is_index(index) && sift_col_key_cut(sift_col_rel(index));
	SiftConnStale *conn = sift_conn_stale_begin(index, cx);
	SiftScopeStale *scope = sift_scope_stale_begin(index, cx);
	SiftSegEntry *entries = NULL;
	SiftDirPart *part = NULL;
	v->imm = MemoryContextAllocZero(cx, room * sizeof(SiftSegEntry));
	v->seg = MemoryContextAllocZero(cx, room * sizeof(SiftColSegment *));
	v->span = MemoryContextAllocZero(cx, room * sizeof(SbSpans));
	v->over = MemoryContextAllocZero(cx, room * sizeof(bool));
	v->stale = MemoryContextAllocZero(cx, room * sizeof(bool));
	v->kover = MemoryContextAllocZero(cx, room * sizeof(bool));
	v->klo = MemoryContextAllocZero(cx, room * sizeof(int64));
	v->khi = MemoryContextAllocZero(cx, room * sizeof(int64));
	v->part = MemoryContextAlloc(cx, room * sizeof(int));
	for (int i = 0; i < room; i++)
		v->part[i] = -1;
	uint32 *units = MemoryContextAlloc(cx, room * sizeof(uint32));
	if (maint_part_kb > 0 && kc) {
		MemoryContext old = MemoryContextSwitchTo(cx);
		nrec = sift_dir_parts_read(index, snap, &entries, &part);
		v->lo = palloc(Max(nrec, 1) * sizeof(SiftBound));
		MemoryContextSwitchTo(old);
	}
	CF_CALL(index, sift_rs_maint_view_open_segs(index, cx, snap->segs, snap->nsegs, v, units, kc, kc ? sift_col_rel(index)->f1->cut[0] : 0, conn, scope, r3_vo_spans_cb, r3_vo_conn_cb, r3_vo_scope_cb, entries, part, nrec, &_sift_eb));
	if (conn != NULL)
		sift_conn_stale_end(conn);
	if (scope != NULL)
		sift_scope_stale_end(scope);
	return v;
}
SiftStatus sift_cpg_mrg_op(int op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
			case 1: {
				Relation index = c->p[0];
				int p = c->i[0] > 0 ? (int) c->i[0] : 1;
				bool is_idx = sift_col_is_index(index);
				const SiftColRel *r = is_idx ? sift_col_rel(index) : NULL;
				bool kc = is_idx && sift_col_key_cut(r);
				c->u[0] = sift_vacuum_rewrite_cap();
				c->u[1] = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, p, 1);
				c->u[2] = sift_limit(merge_fanin, MERGE_MAX_FANIN);
				c->u[3] = sift_limit(unit_rows, SIFT_COL_UNIT_MAX_ROWS);
				c->u[4] = RelationGetRelid(index);
				c->u[5] = sift_col_options(index)->dead_rewrite_pct;
				c->i[0] = kc ? r->f1->cut[0] : 0;
				c->i[1] = is_idx ? r->nscope : 0;
				c->i[2] = sift_vacuum_rewrite_limit;
				c->i[3] = max_wal_size_mb;
				c->i[4] = max_parallel_maintenance_workers;
				c->b[0] = is_idx;
				c->b[1] = kc;
				c->b[2] = IsInParallelMode();
				break;
			}
			case 2: {
				SiftDirSnapshot *snap = c->b[0] ? sift_col_dir_read(c->p[0], false) : sift_dir_read(c->p[0]);
				c->p[0] = snap;
				c->p[1] = snap->segs;
				c->p[2] = &snap->meta;
				c->i[0] = snap->nsegs;
				break;
			}
			case 3:
				if (c->b[0])
					((SiftDirSnapshot *) c->p[0])->nsegs = (int) c->i[0];
				else
					sift_dir_free(c->p[0]);
				break;
			case 4:
				c->p[0] = view_open(c->p[0], c->p[1], c->p[2]);
				c->u[0] = sift_cseg_dir_units(c->p[1]);
				break;
			case 5: {
				uint64 shared_listed = 0;
				c->u[0] = sift_scans_paid(c->p[0], &((SiftDirSnapshot *) c->p[1])->meta);
				c->u[1] = sift_cseg_dir_units(c->p[1]);
				c->u[2] = sift_dir_shared_sbs(c->p[1], NULL, NULL, &shared_listed);
				c->u[3] = shared_listed;
				break;
			}
			case 6:
				sift_mem_assert_within(c->p[0]);
				break;
			case 7:
				c->p[0] = maint_segment_cx();
				break;
			case 8: {
				Relation index = c->p[0];
				SiftSegEntry *ents = NULL;
				SiftDirPart *part = NULL;
				SiftMergePolicy *pol = palloc(sizeof(SiftMergePolicy));
				*pol = (SiftMergePolicy){.tier_base = (uint64) sift_col_options(index)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = mrg_mostly_dead};
				c->i[0] = sift_dir_parts_read(index, c->p[1], &ents, &part);
				c->p[0] = ents;
				c->p[1] = part;
				c->p[2] = pol;
				break;
			}
			case 9:
			case 10: {
				Relation index = c->p[0];
				SiftMergePolicy pol = {.tier_base = (uint64) sift_col_options(index)->write_buffer_limit * 1024, .fanin = SIFT_MERGE_FANIN, .mostly_dead = mrg_mostly_dead};
				c->i[0] = op == 9 ? sift_merge_pick(index, &pol, c->p[1], c->b[0], c->p[2]) : sift_merge_pick_dead(index, &pol, c->p[1], c->p[2]);
				break;
			}
			case 11: {
				SiftDirSnapshot *ov = sift_dir_copy(c->p[0]);
				c->p[0] = ov;
				c->p[1] = ov->segs;
				c->p[2] = &ov->nsegs;
				break;
			}
			case 12: {
				SiftMaintInputs mi = sift_maint_inputs(c->p[0], c->p[1], (int) c->i[0]);
				sift_maint_replace_partitions(c->p[0], mi.gens, (int) c->i[0], c->p[2], (int) c->i[1], mi.release, mi.nrelease, psprintf("merged %d column segments into %d of", (int) c->i[0], (int) c->i[1]), (TimestampTz) c->i[2], c->i[3], (int) c->i[4], (int) c->i[5], c->p[3]);
				break;
			}
			case 13:
				if (c->b[0])
					c->i[0] = GetCurrentTimestamp();
				else {
					MemoryContext step = sift_mem_allocset_create(CurrentMemoryContext, "sift col maint step");
					c->p[0] = step;
					c->p[1] = MemoryContextSwitchTo(step);
				}
				break;
			case 14:
				if (c->b[0])
					c->b[0] = sift_col_redecide_busy(c->p[0]);
				else
					sift_col_auto_redecide(c->p[0]);
				break;
			case 15:
				if (c->b[0])
					sift_col_auto_keys_report(c->p[0]);
				else
					c->b[0] = sift_col_auto_keys_merge(c->p[0], c->p[1], (int) c->i[0]);
				break;
			case 17: {
				bool rec = sift_colk_recorded(c->p[0], c->p[1], (int) c->i[0]);
				c->b[1] = rec;
				c->b[0] = rec && sift_colp_merge(c->p[0], c->p[1], (int) c->i[0], (int) c->i[1], (int) c->i[2], GetCurrentTimestamp(), c->b[0]);
				break;
			}
			case 18: {
				SiftScopeStale *st = sift_scope_stale_begin(c->p[0], CurrentMemoryContext);
				c->b[0] = st != NULL && sift_scope_floor_stale(st);
				if (st != NULL)
					sift_scope_stale_end(st);
				break;
			}
			case 20: {
				Relation index = c->p[0];
				int s = (int) c->i[0];
				c->i[0] = sift_col_rel(index)->scope_leaf[s];
				if (!c->b[0]) {
					const SiftDirSnapshot *all = c->p[1];
					SiftDirSnapshot *f = sift_dir_alloc(all->nsegs);
					for (int i = 0; i < all->nsegs; i++)
						if (sift_seg_is_scope(&all->segs[i]) && sift_seg_scope_ordinal(&all->segs[i]) == s)
							f->segs[f->nsegs++] = all->segs[i];
					maint_use_partitions(index, f);
					c->p[0] = f;
					c->p[1] = f->segs;
					c->p[2] = &f->nsegs;
				}
				break;
			}
			case 22:
				if (c->b[0]) {
					void *cp = palloc(c->u[0]);
					memcpy(cp, c->p[0], c->u[0]);
					c->p[0] = cp;
				} else {
					MemoryContext cx = AllocSetContextCreateInternal(CurrentMemoryContext, c->p[0], ALLOCSET_SMALL_SIZES);
					c->p[0] = cx;
					if (c->i[0] == 1) {
						SiftMemTracker *mt = palloc0(sizeof(SiftMemTracker));
						sift_mem_init_sub(mt, "col_rewrite", cx, false, (Size) c->u[0]);
						c->p[1] = mt;
					}
				}
				break;
		}
	);
}
SiftColFill *maint_scope_fill_begin(Relation index, MemoryContext cx, uint64 rows, struct SiftScopeFill **sf) {
	SiftColFill *c = sift_conn_fill_begin(index, cx, rows);
	*sf = sift_scope_fill_begin(index, cx, rows);
	return *sf ? sift_scope_fill_hook(*sf, c, sift_col_rel_private(index, cx)->f1->nconn) : c;
}
ScopeRun *maint_scope_run_begin(Relation index, struct SiftScopeFill *sf, MemoryContext p) { CF_RET(index, ScopeRun *, NULL, sift_rs_maint_scope_run_begin(index, sf, p, (void **) &_cf_o, &_sift_eb)); }
void maint_scope_run_end(ScopeRun *r) { CF_CALL(NULL, sift_rs_maint_scope_run_end(r, &_sift_eb)); }
void maint_scope_run_batch(ScopeRun *r, const SiftColBatch *b) { CF_CALL(NULL, sift_rs_maint_scope_run_batch(r, b, &_sift_eb)); }
void maint_scope_run_add(ScopeRun *r, const SiftColBatch *b, uint32 from, uint32 to) { CF_CALL(NULL, sift_rs_maint_scope_run_add(r, b, from, to, &_sift_eb)); }
int maint_scope_run_write(ScopeRun *run, SiftWriteTarget *wt, SiftColFill *fill, uint64 idx_rows, int fmt, SiftSegEntry *out) { CF_RET(NULL, int, 0, sift_rs_maint_scope_run_write_wrap(run, wt, fill, idx_rows, fmt, out, &_cf_o, &_sift_eb)); }
bool maint_scope_refill(Relation index, bool report) { CF_RET(index, bool, false, sift_rs_maint_scope_refill(index, report, &_cf_o, &_sift_eb)); }
void sift_col_scan_note(Relation index, const struct SiftColSource *src) { if (sift_col_key_cut(sift_col_rel(index))) sift_scans_note(index, sift_col_source_meta(src)); }
bool maint_wbuf_read_due(Relation index) { CF_RET(index, bool, false, sift_rs_maint_wbuf_read_due_idx(index, &_cf_o, &_sift_eb)); }
bool maint_wbuf_share_due(Relation index) { CF_RET(index, bool, false, sift_rs_maint_wbuf_share_due_idx(index, &_cf_o, &_sift_eb)); }
void maint_buffer_request(Relation index) { if (sift_async_maintenance && !RecoveryInProgress() && index->rd_rel->relpersistence != RELPERSISTENCE_TEMP && maint_wbuf_share_due(index)) sift_maint_register_worker(index, SIFT_WK_COL_READ_PROMOTE); }
void sift_col_reads_flush(Relation index) { sift_reads_flush(index, maint_wbuf_read_due, sift_col_fold_due, NULL); }
bool sift_col_promote_tick(Relation index) { return sift_async_maintenance && !RecoveryInProgress() && index->rd_rel->relpersistence != RELPERSISTENCE_TEMP && maint_wbuf_read_due(index) && sift_maint_request_worker(index, SIFT_WK_COL_READ_PROMOTE); }
const char *maint_rewrite_due(Relation index) { CF_RET(index, const char *, NULL, sift_rs_maint_rewrite_due_idx(index, &_cf_o, &_sift_eb)); }
bool maint_rewrite_all(const char *why) { return sift_rs_maint_rewrite_all(why); }
Size sift_col_merge_writer_budget(int np) { return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, np, 1) * 2 / 5; }
void sift_col_merge_segments(Relation idx, const SiftColSchema *sc, const SiftCcPolicy *pol, const SiftCPaggSpec *pagg, const SiftSegEntry *in, int n, int fmt, SiftColFreezeFn fr, void *fa) { CF_CALL(idx, sift_rs_maint_merge_segments(idx, sift_col_is_index(idx) ? NULL : sc, pol, pagg, in, n, fmt, (const void *) fr, fa, 0, 1, NULL, NULL, &_sift_eb)); }
void sift_col_merge_slice(Relation idx, const SiftSegEntry *in, int n, int i, int ns, int np, int nm, SiftSegEntry *out) {
	MergeSlice	sl = {.i = i, .nslices = ns, .out = out, .nparticipants = np, .nmax = nm};
	CF_CALL(idx, sift_rs_maint_merge_segments(idx, NULL, NULL, NULL, in, n, sift_col_format_minor, NULL, NULL, 0, 1, &sl, NULL, &_sift_eb));
}
SiftSegEntry *sift_col_merge_from(Relation idx, Relation from, const SiftSegEntry *in, int n, int nf, int *nout) {
	SiftSegEntry *made = NULL;
	MergeSlice	sl = {.made = &made, .nout = nout, .from = from, .nfrom = nf};
	CF_CALL(idx, sift_rs_maint_merge_segments(idx, NULL, NULL, NULL, in, n, sift_col_format_minor, NULL, NULL, 0, 1, &sl, NULL, &_sift_eb));
	return made;
}
void sift_col_merge_switch(Relation index, const SiftSegEntry *in, int n, const SiftSegEntry *out, int nout, TimestampTz start, int pf, int pn, const SiftBound *lo0, const uint8 (*known)[SIFT_BOUND_BYTES]) { CF_CALL(index, sift_rs_col_merge_switch_idx(index, in, n, out, nout, start, pf, pn, lo0, known, &_sift_eb)); }
SiftStepResult maint_merge_next(Relation index, bool force, SiftMergeGoal goal, bool prop pg_attribute_unused(), uint64 *busy pg_attribute_unused()) { CF_RET(index, int, SIFT_STEP_IDLE, sift_rs_maint_merge_next(index, force, (int) goal, &_cf_o, &_sift_eb)); }
bool maint_scope_merge_step(Relation index, bool force) { CF_RET(index, bool, false, sift_rs_maint_scope_merge_step(index, force, &_cf_o, &_sift_eb)); }
void sift_scope_stamp_concurrent(Relation index) { CF_CALL(NULL, sift_rs_scope_stamp_concurrent(index, &_sift_eb)); }
