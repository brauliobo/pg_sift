/*
 * bm25/step.c - the maintenance steps of a BM25 index: the claims on the segments a step replaces, a step run in a
 * subtransaction, the promotion of a sealed write buffer and the tiered merge.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "core/errctx.h"
#include "core/sift.h"
#include "port/pg_bswap.h"
#include "storage/fd.h"
#include "storage/lmgr.h"
#include "commands/vacuum.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "utils/builtins.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/timestamp.h"

#include "bm25/analyze/analyze.h"
#include "bm25/doc.h"
#include "bm25/build/build.h"
#include "bm25/doctext.h"
#include "core/maint/dir_maint.h"
#include "core/compat.h"
#include "core/f1/lane.h"
#include "core/maint/pacer.h"
#include "core/quarantine/quarantine.h"
#include "core/maint/maint.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "bm25/merge/merge.h"
#include "bm25/wbuf.h"
#include "core/subxact.h"
#include "core/varint.h"
#include "core/visibility/visibility.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "table/dispatch.h"

#define CLAIM_TRIES			8		/* picks of a step whose segments others replaced meanwhile */

bool
claim(Relation index, uint64 gen, bool wait)
{
	LOCKTAG		tag;

	SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid(index), (uint32) gen, (uint16) (gen >> 32));
	return LockAcquire(&tag, ExclusiveLock, false, !wait) != LOCKACQUIRE_NOT_AVAIL;
}

void
unclaim(Relation index, uint64 gen)
{
	LOCKTAG		tag;

	SET_LOCKTAG_OBJECT(tag, MyDatabaseId, RelationGetRelid(index), (uint32) gen, (uint16) (gen >> 32));
	LockRelease(&tag, ExclusiveLock, false);
}

/* Whether the directory still has the segment, as a segment of this kind */
static bool
has_segment(const SiftDirSnapshot *snap, uint64 gen, SiftSegKind kind)
{
	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].gen == gen)
			return snap->segs[i].kind == kind;
	return false;
}

static SiftScoreRef
score_ref(Relation index)
{
	const SiftOptions *opts = sift_index_options(index);

	return (SiftScoreRef) {(float4) opts->k1, (float4) opts->b, 0};
}

/* Counts the failure for the backoff and keeps what sift.workers shows of it */
static bool
stamp_failure(SiftMetaPageData *meta, void *arg)
{
	const ErrorData *err = arg;
	uint32		failures = meta->flags & SIFT_META_FAILURES_MASK;
	TimestampTz now = GetCurrentTimestamp();

	meta->flags = (meta->flags & ~SIFT_META_FAILURES_MASK) | Min(failures + 1, SIFT_META_FAILURES_MASK);
	meta->failures_total = Min(meta->failures_total + 1, PG_UINT32_MAX - 1);
	meta->maint_requested_at = meta->maint_failed_at = now;
	meta->maint_errcode = err->sqlerrcode;
	memset(meta->maint_errmsg, 0, sizeof(meta->maint_errmsg));
	memcpy(meta->maint_errmsg, err->message, pg_mbcliplen(err->message, strlen(err->message), sizeof(meta->maint_errmsg) - 1));
	return true;
}

/* The WARNING of a maintenance step that failed and is retried: kind is "sift" or "sift_col", index the open index for the hint (NULL: it is gone) */
static void
sift_maint_warn_failure(const char *kind, const char *name, Relation index, ErrorData *err)
{
	ereport(WARNING,
			(errcode(err->sqlerrcode),
			 errmsg("%s index \"%s\": maintenance failed: %s", kind, name, err->message),
			 errdetail("It is retried later, after a growing delay."),
			 index ? errhint("Inspect SELECT * FROM sift.health(%s); or retry with SELECT sift.merge(%s);",
							 quote_literal_cstr(sift_index_ident(index)), quote_literal_cstr(sift_index_ident(index))) : 0));
}

/* What a worker that failed says, from a transaction of its own (the one that failed is gone), with the index open for the hint of the warning; the index may be gone as well */
static void
warn_worker_failure(const char *kind, Oid indexoid, const char *name, ErrorData *err)
{
	Relation	index;

	StartTransactionCommand();
	index = sift_try_open_index(indexoid, AccessShareLock);
	if (sift_damage_caught(err))
		ereport(WARNING,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("%s index \"%s\" is quarantined; maintenance stopped", kind, name),
				 index ? errhint("Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;", sift_index_ident(index)) : 0));
	else
		sift_maint_warn_failure(kind, name, index, err);
	if (index != NULL)
		index_close(index, AccessShareLock);
	CommitTransactionCommand();
}

/* A background worker whose transaction failed (sift_col steps run outside a subtransaction): its own transaction keeps the failure like run_step does */
static void
sift_maint_record_failure(Oid indexoid, ErrorData *err)
{
	Relation	index;

	StartTransactionCommand();
	index = sift_try_open_index(indexoid, RowExclusiveLock);
	if (index != NULL)
	{
		if (sift_meta_peek_format(index).major == SIFT_FORMAT_MAJOR)
			sift_meta_update(index, stamp_failure, err);
		index_close(index, RowExclusiveLock);
	}
	CommitTransactionCommand();
}

/*
 * A worker whose transaction failed (called from its PG_CATCH, in the memory context it was running in): the error is kept where sift.workers and the backoff of the requests find it,
 * warned as a failed BM25 step is, and the worker goes on or ends as its caller says. Cancellation and shutdown go on as they were.
 */
void
sift_maint_worker_failed(const char *kind, Oid indexoid, const char *name, MemoryContext cx)
{
	ErrorData  *err;

	MemoryContextSwitchTo(cx);
	err = CopyErrorData();
	FlushErrorState();
	AbortCurrentTransaction();
	if (ERRCODE_TO_CATEGORY(err->sqlerrcode) == ERRCODE_OPERATOR_INTERVENTION)
		sift_error_rethrow(err);
	warn_worker_failure(kind, indexoid, name, err);
	if (!sift_damage_caught(err))
		sift_maint_record_failure(indexoid, err);
	FreeErrorData(err);
}

typedef struct RunStepCtx
{
	Relation	index;
	SiftWriteTarget *wt;
	StepFn		fn;
	const void *arg;
} RunStepCtx;

static void
run_step_cb(void *arg)
{
	RunStepCtx *ctx = arg;

	SIFT_TEST_GATE(sift_test_step_gate && MyBackendType == B_BG_WORKER, 17);
	ctx->fn(ctx->index, ctx->wt, ctx->arg);
}

/*
 * Runs fn in a subtransaction, so an ERROR rolls back every buffer lock and pin it held and leaves
 * the blocks fn took in wt unreferenced, which are then returned to the free list. propagate: the
 * ERROR goes on to the caller (an explicit sift.promote() or sift.merge()); otherwise it is logged
 * as a WARNING, counted for the backoff and the step reports SIFT_STEP_FAILED. Cancellation and shutdown
 * always go on. Frees recycled extents first, so the step finds contiguous space.
 */
SiftStepResult
run_step(Relation index, bool propagate, StepFn fn, const void *arg)
{
	SiftWriteTarget *wt;
	RunStepCtx	ctx;
	ErrorData  *err = NULL;

	sift_recycle(index);
	wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
	ctx = (RunStepCtx) {.index = index,.wt = wt,.fn = fn,.arg = arg};
	err = sift_run_in_subxact(run_step_cb, &ctx, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL);
	if (err == NULL)
		return SIFT_STEP_DONE;
	sift_wt_abort(wt);
	if (propagate || sift_subxact_must_rethrow(err))
		sift_subxact_rethrow(err);
	if (sift_damage_caught(err))
	{
		sift_quarantine_stopped(index, SIFT_SKIP_VACUUM);
		FreeErrorData(err);
		return SIFT_STEP_FAILED;
	}
	sift_maint_warn_failure("sift", RelationGetRelationName(index), index, err);
	sift_meta_update(index, stamp_failure, err);
	FreeErrorData(err);
	return SIFT_STEP_FAILED;
}

/*
 * The live docs of a write buffer go through a tuplesort, so that promoting a segment of any size stays within
 * the maintenance memory (the excess spills to temporary files). A doc is packed as a bytea: its key and arrival number
 * first, big-endian, so that byte order is key order and the first record of a repeated tid comes first, then its
 * length, its terms' lengths, frequencies and hashes, then the bytes of the terms (none when the terms come from its row).
 */
#define PACK_HEAD	(VARHDRSZ + sizeof(uint64) + sizeof(uint32) + sizeof(uint16) + sizeof(uint32))

typedef struct DocPacker
{
	char	   *buf;
	Size		cap;
} DocPacker;

/* terms: the doc keeps its terms; a doc whose terms come from its row (DocText) is packed without them */
static bytea *
pack_doc(DocPacker *pk, SiftWbufDoc *d, uint32 seq, bool terms)
{
	Size		bytes = 0,
				pbytes = 0,
				size;
	uint32		nterms = terms ? d->nterms : 0;
	bool		with_pos = terms && d->has_pos;
	uint32		raw_nterms = nterms | (with_pos ? PACK_FLAG_POS : 0);
	uint64		key = pg_hton64(sift_key_from_tid(&d->tid));
	char	   *p;

	for (uint32 i = 0; i < nterms; i++)
	{
		bytes += d->len[i];
		if (with_pos)
			pbytes += d->poslen[i];
	}
	size = PACK_HEAD + (Size) nterms * (with_pos ? PACK_TERM_POS : PACK_TERM) + bytes + pbytes;
	if (size > pk->cap)
	{
		pk->cap = Max(size, pk->cap <= SIZE_MAX / 2 ? pk->cap * 2 : size);
		/* check-memory: allow single packed document buffer bounded by doc size */
		pk->buf = pk->buf ? repalloc_huge(pk->buf, pk->cap) : MemoryContextAllocHuge(CurrentMemoryContext, pk->cap);
	}
	seq = pg_hton32(seq);
	p = pk->buf + VARHDRSZ;
	memcpy(p, &key, sizeof(key));
	memcpy(p += sizeof(key), &seq, sizeof(seq));
	memcpy(p += sizeof(seq), &d->dl, sizeof(d->dl));
	memcpy(p += sizeof(d->dl), &raw_nterms, sizeof(raw_nterms));
	p += sizeof(raw_nterms);
	for (uint32 i = 0; i < nterms; i++)
	{
		*p++ = d->len[i];
		*p++ = d->tf[i];
		memcpy(p, &d->hash[i], sizeof(uint32));
		p += sizeof(uint32);
		if (with_pos)
		{
			memcpy(p, &d->poslen[i], sizeof(uint16));
			p += sizeof(uint16);
		}
	}
	memcpy(p, d->terms, bytes);
	if (with_pos && pbytes > 0)
		memcpy(p + bytes, d->pos, pbytes);
	SET_VARSIZE(pk->buf, size);
	return (bytea *) pk->buf;
}

/* Sorts the live docs of a write buffer by key; *all_pos is set true iff every live doc carried inline positions */
static Tuplesortstate *
sort_docs(Relation index, const SiftSegEntry *seg, const DocText *dt, bool *all_pos)
{
	SiftWbufReader *r = sift_wbuf_open(index, seg, CurrentMemoryContext, NULL, NULL);
	Tuplesortstate *sort = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, sift_mem_maint_kb() / 2,
												 NULL, TUPLESORT_RANDOMACCESS);
	DocPacker	pk = {palloc(1024), 1024};
	SiftWbufDoc	d;
	uint32		seq = 0;
	bool		pos_ok = seg->format >= SIFT_WBUF_FORMAT_POS;

	while (sift_wbuf_next(r, &d))
		if (!d.deleted)
		{
			pos_ok &= d.has_pos;
			tuplesort_putdatum(sort, PointerGetDatum(pack_doc(&pk, &d, seq++, dt == NULL)), false);
		}
	sift_wbuf_close(r);
	pfree(pk.buf);
	tuplesort_performsort(sort);
	if (all_pos)
		*all_pos = pos_ok;
	return sort;
}

/* The memory the inverted buffer may take: what the sort left of the maintenance memory when it kept its docs in memory, the half it does not take when it spilled (the sort has half of it) */
static Size
inv_budget(Tuplesortstate *sort)
{
	TuplesortInstrumentation st;
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);

	tuplesort_get_stats(sort, &st);
	if (st.sortMethod == SORT_TYPE_QUICKSORT)
		budget -= Min(budget - budget / 4, (Size) st.spaceUsed * 1024);
	else
		budget /= 2;
	return budget;
}

typedef struct RunList
{
	SiftRun   **run;
	int			n;
	int			max;
} RunList;

static void
runlist_push(RunList *l, SiftRun *r)
{
	if (l->n == l->max)
		l->run = repalloc(l->run, (l->max *= 2) * sizeof(SiftRun *));
	l->run[l->n++] = r;
}

/* Adds a doc to the buffer, which spills to a run of the list when the doc does not fit or the buffer is full */
static void
inv_add_doc(SiftInvBuf *inv, RunList *runs, DocText *dt, ItemPointerData *tid, SiftTermFreq *terms, int nterms, uint32 dl, int len)
{
	if (dt != NULL && len >= sift_inv_small_doc(inv) && !sift_inv_empty(inv) && !sift_inv_fits(inv, nterms, len))
		runlist_push(runs, sift_inv_spill(inv));
	sift_inv_add(inv, tid, terms, nterms, dl);
	if (dt != NULL)
		sift_analyzer_reset(dt->an);
	if (sift_inv_full(inv))
		runlist_push(runs, sift_inv_spill(inv));
}

/* An inverted buffer for the docs of the index, which keep the length of each of its fields */
static SiftInvBuf *
inv_create_for(Relation index, Size budget, MemoryContext cx, bool positions)
{
	SiftInvBuf *inv = sift_inv_create(budget, cx, positions);
	SiftAnalyzerConfig cfg;

	sift_inv_f21(inv, sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT));
	sift_analyzer_config_from_index(index, &cfg);
	if (cfg.nfields)
		sift_inv_fields(inv, cfg.nfields);
	return inv;
}

/* Writes the sorted docs as one immutable segment, but for those whose row is gone (dead for every snapshot); false when there are none */
static bool
write_docs(Relation index, SiftWriteTarget *wt, Tuplesortstate *sort, DocText *dt, bool with_pos, uint64 gen, SiftSegEntry *entry)
{
	SiftScoreRef ref = score_ref(index);
	SiftInvBuf *inv = inv_create_for(index, inv_budget(sort), CurrentMemoryContext, dt != NULL || with_pos);
	RunList		runs = {.run = palloc(sizeof(SiftRun *)),.max = 1};
	DocCursor	c = {.sort = sort,.terms = palloc(sizeof(SiftTermFreq)),.maxterms = 1};

	for (;;)
	{
		ItemPointerData tid;
		SiftTermFreq *terms;
		int			nterms,
					len = 0;
		uint32		dl;

		if (dt != NULL && !with_pos && dt->wcx != NULL && dt->wpos == dt->nwin)
			sift_doctext_prime(dt, &c);
		if (!sift_doc_next(&c))
			break;
		CHECK_FOR_INTERRUPTS();
		terms = c.terms;
		nterms = c.nterms;
		dl = c.dl;
		sift_key_to_tid(c.key, &tid);
		if (with_pos)
		{
			if (dt != NULL && !sift_doctext_exists(dt, &tid))
				continue;
		}
		else if (dt != NULL && !sift_doctext_terms(dt, &tid, &terms, &nterms, &dl, &len))
			continue;
		inv_add_doc(inv, &runs, with_pos ? NULL : dt, &tid, terms, nterms, dl, len);
	}
	sift_doctext_close(dt);
	if (runs.n == 0 && sift_inv_empty(inv))
		return false;
	if (runs.n == 0)
		sift_inv_write(inv, wt, gen, &ref, entry);
	else
	{
		if (!sift_inv_empty(inv))
			runlist_push(&runs, sift_inv_spill(inv));
		sift_runs_write(runs.run, runs.n, wt, gen, &ref, entry);
	}
	return true;
}

static uint64
extents_bytes(const SiftExtent *ext, int n)
{
	uint64		blocks = 0;

	for (int i = 0; i < n; i++)
		blocks += ext[i].nblocks;
	return blocks * BLCKSZ;
}

static void
promote_one(Relation index, SiftWriteTarget *wt, const void *arg)
{
	const SiftSegEntry *sealed = arg;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift promote");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftMemTracker mt_bm25_promote;

	sift_mem_init_sub(&mt_bm25_promote, "bm25_promote", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	Tuplesortstate *sort;
	DocText    *dt = NULL;
	SiftSegEntry neu;
	bool		any,
				wbuf_pos = false;
	SiftExtent *pages;
	int			npages;
	TimestampTz start = GetCurrentTimestamp();

	sift_vacuum_delay_point();
	sift_lane_flag_sealed(index, sealed);
	pages = sift_lane_extents(index, sealed, &npages);
	sift_wt_expect(wt, extents_bytes(pages, npages));
	{
		uint64		wbuf_bytes = extents_bytes(pages, npages);
		/* Packing full term + position payloads into tuplesort can spill past temp_file_limit; fall back to key-only heap streaming when bounded. */
		bool		use_wbuf_pos = sealed->format >= SIFT_WBUF_FORMAT_POS
#ifdef SIFT_TESTING
			&& !sift_test_no_heap_positions
#endif
			&& (temp_file_limit < 0 || wbuf_bytes * 2 <= (uint64) sift_mem_maint_kb() * 1024 / 2);

		if (use_wbuf_pos)
		{
			sort = sort_docs(index, sealed, NULL, &wbuf_pos);
			dt = sift_doctext_open(index, true, !wbuf_pos);
		}
		else
		{
			/* once no doc can join the buffer: the text reader bounds its rows by the table's blocks, and a late appender's doc may name a block added before the seal */
			dt = sift_doctext_open(index, true, true);
			sort = sort_docs(index, sealed, dt, NULL);
		}
	}
	sift_mem_assert_within(&mt_bm25_promote);
	any = write_docs(index, wt, sort, dt, wbuf_pos, sift_store_new_gen(index), &neu);
	sift_mem_assert_within(&mt_bm25_promote);
	tuplesort_end(sort);
	sift_wt_finish(wt);
	sift_maint_replace(index, wt, &sealed->gen, 1, any ? &neu : NULL, pages, npages, "promoted a sealed segment of", start, sealed->ndocs);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* Re-reads the directory, as the segments claimed from an older snapshot may have been replaced meanwhile */
static bool
still_there(Relation index, uint64 gen, SiftSegKind kind)
{
	SiftDirSnapshot *snap;
	bool		found;

	snap = sift_dir_read(index);
	found = has_segment(snap, gen, kind);
	sift_dir_free(snap);
	return found;
}

/* Promotes the oldest sealed segment nobody else is at; busy: the generation of one that is. A writer leaves them to others while the table has other writers (sift_doctext_writers_busy) */
SiftStepResult
promote_next(Relation index, bool propagate, uint64 *busy)
{
	SiftDirSnapshot *snap;
	SiftStepResult	r = SIFT_STEP_IDLE;

	if (sift_doctext_writers_busy(index))
		return r;
	snap = sift_dir_read(index);
	for (int i = 0; i < snap->nsegs && r == SIFT_STEP_IDLE; i++)
	{
		SiftSegEntry s = snap->segs[i];

		if (s.kind != SIFT_SEG_WBUF_SEALED)
			continue;
		if (!claim(index, s.gen, false))
			*busy = s.gen;
		else
		{
			if (still_there(index, s.gen, SIFT_SEG_WBUF_SEALED))
				r = run_step(index, propagate, promote_one, &s);
			unclaim(index, s.gen);
		}
	}
	sift_dir_free(snap);
	return r;
}

typedef struct MergeSel
{
	int			n;
	bool		cut;			/* the pick holds more segments than the merge reads at once: the rest wait for another */
	int			cap;			/* the entries seg has room for: those of the directory last read */
	SiftSegEntry *seg;
	int			nbusy;			/* generations others claimed: the policy leaves them out */
	int			busycap;
	uint64	   *busy;
} MergeSel;

static void
merge_sel_room(MergeSel *sel, int nsegs)
{
	if (nsegs <= sel->cap)
		return;
	sel->cap = Max(nsegs, 2 * sel->cap);
	sel->seg = sel->seg ? repalloc(sel->seg, (Size) sel->cap * sizeof(SiftSegEntry)) : palloc((Size) sel->cap * sizeof(SiftSegEntry));
}

static void
merge_sel_busy_add(MergeSel *sel, uint64 gen)
{
	if (sel->nbusy == sel->busycap)
	{
		sel->busycap = Max(8, 2 * sel->busycap);
		sel->busy = sel->busy ? repalloc(sel->busy, (Size) sel->busycap * sizeof(uint64)) : palloc((Size) sel->busycap * sizeof(uint64));
	}
	sel->busy[sel->nbusy++] = gen;
}

static bool
is_busy(const MergeSel *sel, uint64 gen)
{
	for (int i = 0; i < sel->nbusy; i++)
		if (sel->busy[i] == gen)
			return true;
	return false;
}

/*
 * The segments to merge, by the policy shared with the other hosts (bm25/merge/merge.h); tiers start at the write buffer limit.
 * dead_only: just a segment mostly dead, as an index with no entries over vacuum_segments has no merge for the count to make.
 */
static int
pick_policy(Relation index, const SiftDirSnapshot *snap, bool force, bool dead_only, uint64 hard, MergeSel *msel)
{
	SiftMergePolicy pol = {.tier_base = (uint64) sift_index_options(index)->write_buffer_limit * 1024, .fanin = sift_index_options(index)->merge_fanin,
						   .dead_pct = sift_index_options(index)->dead_rewrite_pct, .max_merge_bytes = hard};
	SiftDirSnapshot *view = NULL;
	int			n;

	if (msel->nbusy > 0)
	{
		/* a segment another step claimed is still an entry of the directory but is not offered */
		view = sift_dir_copy(snap);
		for (int i = 0; i < view->nsegs; i++)
			if (is_busy(msel, view->segs[i].gen))
				view->segs[i].kind = SIFT_SEG_WBUF_SEALED;
	}
	if (dead_only)
		n = sift_merge_pick_dead(index, &pol, view ? view : snap, msel->seg);
	else
		n = sift_merge_pick(index, &pol, view ? view : snap, force, msel->seg);
	if (view)
		pfree(view);
	return n;
}

/*
 * The smallest segments, up to want of them, that are worth merging for the count: each after the first is at most
 * merge_fanin times the size of the ones before it, so a segment past the tier of the others stays (its rewrite would
 * cost more than the count gains: a 0.1 MB segment next to one of 11 MB would rewrite the 11 MB at every VACUUM).
 */
static int
pick_smallest(const SiftDirSnapshot *snap, int want, int fanin, uint64 hard, MergeSel *sel)
{
	SiftSegEntry *imm = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	uint64		sum = 0;
	int			n = 0,
				k = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE && snap->segs[i].bytes <= hard / 2 && !is_busy(sel, snap->segs[i].gen))
			imm[n++] = snap->segs[i];
	qsort(imm, n, sizeof(SiftSegEntry), sift_seg_bytes_cmp);
	for (; k < Min(n, want) && (k < 1 || imm[k].bytes <= fanin * sum); k++)
	{
		sel->seg[k] = imm[k];
		sum += imm[k].bytes;
	}
	pfree(imm);
	return k < 2 ? 0 : k;
}

/*
 * A merge caps its input bytes at the posting and dictionary limits.
 * It also uses at most half of temp_file_limit for its input (the live docs, dictionary and staged terms take temporary files).
 * A VACUUM also stops at sift.vacuum_rewrite_limit for one merge (it goes on to another until the limit is written), but takes the two smallest segments whatever they are,
 * as it would never merge them otherwise.
 */
/* Format 2.1 decouples BM25 segment merge cap from 4 GiB up to 256 GiB */
#define MERGE_MAX_BYTES_F21		(UINT64CONST(256) << 30)

static uint64
merge_hard_cap(Relation index)
{
	bool		f21 = sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT);
	uint64		mcap = merge_max_bytes();
	uint64		cap;

	if (f21 && mcap == MERGE_MAX_BYTES)
		mcap = MERGE_MAX_BYTES_F21;
	cap = Min(mcap, Min(sift_blob_max(f21), sift_dict_max(f21)));

	if (temp_file_limit >= 0)
		cap = Min(cap, Max((uint64) temp_file_limit * 1024 / 2, (uint64) 4 << 20));
	return cap;
}

static uint64
merge_soft_cap(SiftMergeGoal goal)
{
	return goal == SIFT_GOAL_VACUUM ? sift_vacuum_rewrite_budget(false) : PG_UINT64_MAX;
}

/* The maintenance memory of one process of a merge */
static Size
merge_budget(void)
{
	return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, sift_merge_range_workers() + 1, 1);
}

/*
 * Of the want segments a merge of VACUUM would bring down to one, the smallest it takes when it reads at most fanin: all of them when it
 * can (each doc rewritten once), else the fewest that leave one full merge for the rest, else fanin. How many segments a merge reads
 * follows their overlap, so no tree of later merges is planned.
 */
static int
vacuum_round(int want, int fanin)
{
	return want <= fanin ? want : Min(fanin, Max(2, want + 1 - fanin));
}

/* The policy's choice (smallest first) cut to the smallest segments whose bytes fit one merge; a merge of fewer than two is none */
static int
pick_merge(Relation index, const SiftDirSnapshot *snap, bool force, SiftMergeGoal goal, MergeSel *sel)
{
	int			excess = snap->nsegs - sift_index_options(index)->vacuum_segments;
	bool		counted = goal != SIFT_GOAL_ANY && !force;
	int			n = 0;
	uint64		total = 0,
				hard = merge_hard_cap(index),
				soft = merge_soft_cap(goal);
	Size		budget = merge_budget();
	SiftSegReadPlan plan = {0};
	int			k = 0;
	bool		vacuum = counted && goal == SIFT_GOAL_VACUUM;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE && snap->segs[i].bytes > hard / 2)
			excess--;
	if (vacuum && excess > 0)
		n = pick_smallest(snap, Min(excess + 1, MAX_MERGE_FANIN), sift_index_options(index)->merge_fanin, hard, sel);
	if (n == 0)
		n = pick_policy(index, snap, force, counted && excess <= 0, hard, sel);
	if (vacuum && n > 1)
		n = Min(n, excess + 1);

	/*
	 * A pair always goes through, so a merge makes progress at any budget and past the rewrite limit: its two readers hold a fixed amount
	 * whatever the segments. The readers' share and the limit only cap the inputs past the second.
	 */
	for (; k < Min(n, MAX_MERGE_FANIN) && sel->seg[k].bytes <= hard - total; k++)
	{
		total += sel->seg[k].bytes;
		sift_seg_read_plan_add(&plan, &sel->seg[k]);
		if (k >= 2 && (!sift_seg_read_plan_fits(&plan, budget) || total > soft))
			break;
	}
	if (vacuum && k > 1)
		k = vacuum_round(n, k);
	sel->cut = k < n;
	return k < Min(n, 2) ? 0 : k;
}

typedef struct Heal
{
	DocText    *dt;
	SiftInvBuf *inv;
	RunList    *runs;
} Heal;

static void
heal_docs(void *arg, const SiftKey *keys, const uint16 *dl, const uint16 *fdl, int n)
{
	Heal	   *h = arg;

	for (int i = 0; i < n; i++)
	{
		ItemPointerData tid;
		SiftTermFreq *terms;
		int			nterms,
					len;
		uint32		doclen;

		sift_key_to_tid(keys[i], &tid);
		/* a row that is gone is dead for every snapshot: its doc is left out, as a vacuum would */
		if (sift_doctext_terms(h->dt, &tid, &terms, &nterms, &doclen, &len))
			inv_add_doc(h->inv, h->runs, h->dt, &tid, terms, nterms, doclen, len);
	}
}

/*
 * The runs of a segment without positions (written before promotions had them), analyzed again from the heap: one segment without
 * would take the positions from every segment it merges with, and the index would keep paying the rechecks of its phrases.
 */
static void
heal_runs(DocText *dt, SiftInvBuf *inv, SiftSegment *seg, RunList *runs)
{
	Heal		h = {.dt = dt,.inv = inv,.runs = runs};

	sift_seg_stream(seg, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, &(SiftSegSink) {.docs = heal_docs}, &h);
	if (!sift_inv_empty(h.inv))
		runlist_push(runs, sift_inv_spill(h.inv));
}

/* The merge that re-analyzes the segments that lack positions: the others are dumped to runs beside the docs of the heap, as the inverted buffer's */
static bool
merge_healing(Relation index, SiftWriteTarget *wt, const MergeSel *in, DocText *dt, MemoryContext cx, const SiftScoreRef *ref, SiftSegEntry *neu)
{
	RunList		runs = {.run = palloc(in->n * sizeof(SiftRun *)),.max = in->n};
	SiftInvBuf *inv = inv_create_for(index, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, cx, true);
	bool		written;

	for (int i = 0; i < in->n; i++)
	{
		SiftSegment *seg = sift_seg_open_once(index, &in->seg[i], cx);
		SiftRun    *run;

		if (!(in->seg[i].flags & SIFT_SEG_POSITIONS))
			heal_runs(dt, inv, seg, &runs);
		else if ((run = sift_run_from_segment(seg, ref, cx)) != NULL)
			runlist_push(&runs, run);
		sift_seg_close(seg);
	}
	sift_doctext_close(dt);
	if ((written = runs.n > 0))
		sift_runs_write(runs.run, runs.n, wt, sift_store_new_gen(index), ref, neu);
	return written;
}

static void
merge_segments(Relation index, SiftWriteTarget *wt, const void *arg)
{
	const MergeSel *in = arg;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift merge");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftMemTracker mt_bm25_merge;

	sift_mem_init_sub(&mt_bm25_merge, "bm25_merge", cx, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	SiftScoreRef ref = score_ref(index);
	SiftMaintInputs mi = sift_maint_inputs(index, in->seg, in->n);
	bool		written;
	DocText    *dt = NULL;
	SiftSegEntry neu;
	TimestampTz start = GetCurrentTimestamp();

	sift_wt_expect(wt, mi.bytes);
	sift_wt_pace_worker(wt);
	/* a long merge of the worker, the segments claimed */
	SIFT_TEST_GATE(sift_test_merge_gate && MyBackendType == B_BG_WORKER, 4);
	for (int i = 0; i < in->n; i++)
	{
		sift_vacuum_delay_point();
		sift_wt_charge(wt, in->seg[i].bytes / BLCKSZ);	/* the read of each segment */
	}
	for (int i = 0; i < in->n && dt == NULL; i++)
		if (!(in->seg[i].flags & SIFT_SEG_POSITIONS))
			dt = sift_doctext_open(index, false, false);
	/* the segments that get their positions from the heap are merged by this process */
	if (dt == NULL)
		written = sift_merge_ranges(index, wt, in->seg, in->n, &ref, &neu) > 0;
	else
		written = merge_healing(index, wt, in, dt, cx, &ref, &neu);
	sift_mem_assert_within(&mt_bm25_merge);
	sift_wt_finish(wt);
	sift_maint_replace(index, wt, mi.gens, in->n, written ? &neu : NULL, mi.release, mi.nrelease,
					   psprintf("merged %d segments of", in->n), start, written ? neu.ndocs : 0);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* Claims the selected segments; false when another step has some, which the next pick then leaves out */
static bool
claim_all(Relation index, MergeSel *sel)
{
	int			nbusy = sel->nbusy;

	for (int i = 0; i < sel->n; i++)
		if (!claim(index, sel->seg[i].gen, false))
			merge_sel_busy_add(sel, sel->seg[i].gen);
	if (sel->nbusy == nbusy)
		return true;
	for (int i = 0; i < sel->n; i++)
		if (!is_busy(sel, sel->seg[i].gen))
			unclaim(index, sel->seg[i].gen);
	return false;
}

static bool
all_there(Relation index, const MergeSel *sel)
{
	SiftDirSnapshot *snap;
	bool		all = true;

	snap = sift_dir_read(index);
	for (int i = 0; i < sel->n; i++)
		all &= has_segment(snap, sel->seg[i].gen, SIFT_SEG_IMMUTABLE);
	sift_dir_free(snap);
	return all;
}

/* One merge of segments nobody else is at; busy: the generation of one that is, when that left nothing to merge; cut: the merge left segments of the pick for another */
static SiftStepResult
merge_once(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy, bool *cut)
{
	SiftDirSnapshot *snap = NULL;
	MergeSel   *sel = palloc0(sizeof(MergeSel));
	SiftStepResult	r = SIFT_STEP_IDLE;

	for (int tries = 0; tries < CLAIM_TRIES && r == SIFT_STEP_IDLE; tries++)
	{
		if (snap != NULL)
			sift_dir_free(snap);
		snap = sift_dir_read(index);
		merge_sel_room(sel, snap->nsegs);
		if ((sel->n = pick_merge(index, snap, force, goal, sel)) == 0)
			break;
		/* a pick that met claimed segments learned them (at least one more), so it is not a try: the policy offers the rest next, and a step that leaves the claimed ones to their owners reaches a merge of its own */
		if (!claim_all(index, sel))
		{
			tries--;
			continue;
		}
		if (all_there(index, sel))
			r = run_step(index, propagate, merge_segments, sel);
		/* STOR[STOR-BM25-13]: post-merge freelist recycle + tail truncate check (bounds 2.5x peak merge high_water) */
		if (r == SIFT_STEP_DONE)
			sift_recycle(index);
		for (int i = 0; i < sel->n; i++)
			unclaim(index, sel->seg[i].gen);
	}
	if (r == SIFT_STEP_IDLE && sel->nbusy > 0)
		*busy = sel->busy[0];
	*cut = sel->cut;
	if (sel->seg)
		pfree(sel->seg);
	if (sel->busy)
		pfree(sel->busy);
	pfree(sel);
	sift_dir_free(snap);
	return r;
}

/* One merge, or for force every merge it takes to bring all the immutable segments into one when the memory reads fewer at once */
SiftStepResult
merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy)
{
	bool		cut;
	SiftStepResult r = merge_once(index, force, goal, propagate, busy, &cut);

	while (force && cut && r == SIFT_STEP_DONE && merge_once(index, true, goal, propagate, busy, &cut) == SIFT_STEP_DONE)
		CHECK_FOR_INTERRUPTS();
	return r;
}
