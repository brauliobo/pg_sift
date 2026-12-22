/*
 * bm25/step.c - the maintenance steps of a BM25 index: the claims on the segments a step replaces, the
 * promotion of a sealed write buffer and the tiered merge.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "miscadmin.h"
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
#include "utils/timestamp.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"

#include "bm25/analyze/analyze.h"
#include "bm25/doc.h"
#include "bm25/build/build.h"
#include "bm25/doctext.h"
#include "core/maint/dir_maint.h"
#include "core/compat.h"
#include "core/f1/lane.h"
#include "core/maint/pacer.h"
#include "core/maint/maint.h"
#include "core/maint/int.h"
#include "core/maint/vacuum.h"
#include "bm25/merge/merge.h"
#include "bm25/wbuf.h"
#include "core/varint.h"
#include "core/visibility/visibility.h"
#include "core/memtrack.h"
#include "core/bounds.h"
#include "table/dispatch.h"

#ifdef SIFT_TESTING
#include "core/catname.h"
#include "core/sql/sql.h"
#include "executor/instrument.h"

SiftMergeWork sift_merge_work;
static BufferUsage selection_io;
static WalUsage selection_wal;

PG_FUNCTION_INFO_V1(sift_test_merge_work);
PG_FUNCTION_INFO_V1(sift_test_merge_claim);

Datum
sift_test_merge_claim(PG_FUNCTION_ARGS)
{
	Relation	index = index_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	bool		claimed = claim(index, PG_GETARG_INT64(1), false);

	index_close(index, RowExclusiveLock);
	PG_RETURN_BOOL(claimed);
}

Datum
sift_test_merge_work(PG_FUNCTION_ARGS)
{
	Datum		v[] = {
		Int64GetDatum(sift_merge_work.loads),
		Int64GetDatum(sift_merge_work.visits),
		Int64GetDatum(sift_merge_work.orderings),
		Int64GetDatum(sift_merge_work.comparisons),
		Int64GetDatum(sift_merge_work.additions),
		Int64GetDatum(sift_merge_work.removals),
		Int64GetDatum(sift_merge_work.rechecks),
		Int64GetDatum(sift_merge_work.publications),
		Int64GetDatum(sift_merge_work.recycles),
		Int64GetDatum(sift_merge_work.max_inputs),
		Int64GetDatum(sift_merge_work.workspace),
		Int64GetDatum(selection_io.shared_blks_hit),
		Int64GetDatum(selection_io.shared_blks_read),
		Int64GetDatum(selection_io.shared_blks_dirtied),
		Int64GetDatum(selection_io.shared_blks_written),
		Int64GetDatum(selection_io.temp_blks_read),
		Int64GetDatum(selection_io.temp_blks_written),
		Int64GetDatum(selection_wal.wal_bytes)
	};
	bool		nulls[lengthof(v)] = {0};

	if (PG_GETARG_BOOL(0))
	{
		sift_merge_work = (SiftMergeWork) {0};
		selection_io = (BufferUsage) {0};
		selection_wal = (WalUsage) {0};
	}
	return sift_result_row(fcinfo, v, nulls);
}
#endif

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
	SiftAnalyzer *pfx_an = NULL;

	if (with_pos || dt == NULL)
	{
		SiftAnalyzerConfig cfg;

		sift_analyzer_config_from_index(index, &cfg);
		if (cfg.prefix_len)
			pfx_an = sift_analyzer_create(&cfg, CurrentMemoryContext);
	}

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
		if (pfx_an != NULL)
			nterms = sift_analyzer_expand_prefixes(pfx_an, terms, nterms, &terms);
		inv_add_doc(inv, &runs, with_pos ? NULL : dt, &tid, terms, nterms, dl, len);
		if (pfx_an != NULL)
			sift_analyzer_reset(pfx_an);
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
	MemoryContext selection;
	int			n;
	int			nworkers;		/* admitted parallel range workers (reduced before fan-in) */
	bool		stream;			/* true when even the minimum group exceeds direct-read budget */
	bool		cut;			/* the pick holds more segments than the merge reads at once: the rest wait for another */
	SiftSegEntry *seg;
	SiftDirSnapshot *snap;
	SiftMergeQueue *queue;
	uint64		busy;
} MergeSel;

static void
forget_selection(MergeSel *sel)
{
	if (sel->queue && sel->queue->order)
	{
		pfree(sel->queue->order);
		*sel->queue = (SiftMergeQueue) {0};
	}
	pfree(sel->seg);
	sift_dir_free(sel->snap);
	*sel = (MergeSel) {.selection = sel->selection,.queue = sel->queue};
}

/*
 * The segments to merge, by the policy shared with the other hosts (bm25/merge/merge.h); tiers start at the write buffer limit.
 * dead_only: just a segment mostly dead, as an index with no entries over vacuum_segments has no merge for the count to make.
 */
static int
pick_policy(Relation index, const SiftDirSnapshot *snap, bool force, bool dead_only, bool subtier_ratio, uint64 hard, MergeSel *msel)
{
	SiftMergePolicy pol = {.tier_base = (uint64) sift_index_options(index)->write_buffer_limit * 1024, .fanin = sift_index_options(index)->merge_fanin,
						   .dead_pct = sift_index_options(index)->dead_rewrite_pct, .max_merge_bytes = hard, .subtier_ratio = subtier_ratio,
						   .queue = msel->queue};

	if (dead_only)
		return sift_merge_pick_dead(index, &pol, snap, msel->seg);
	return sift_merge_pick(index, &pol, snap, force, msel->seg);
}

static inline int
seg_rel_tier(const SiftSegEntry *s, uint64 floor_bytes, uint64 floor_docs, int fanin)
{
	int			tb = sift_merge_tier(s->bytes, floor_bytes, fanin);

	if (s->flags & SIFT_SEG_DIRTY)
		return tb;
	return Max(tb, sift_merge_tier(s->ndocs, floor_docs, fanin));
}

/*
 * The lowest size tier (bucketed by floor(log_fanin(bytes / floor_bytes)) and doc-count tier) that holds enough
 * immutable segments to merge, taking up to want (capped at fanin) segments from that tier so a small segment is
 * never merged into a large one across tiers. A lower tier below a larger segment waits for a full fanin batch
 * (unless vacuum_segments == 1) to avoid quadratic rewrites of a growing delta segment.
 */
static int
pick_smallest(const SiftDirSnapshot *snap, int want, int fanin, int vacuum_segments, uint64 hard, MergeSel *sel)
{
	SiftSegEntry *imm = palloc(Max(snap->nsegs, 1) * sizeof(SiftSegEntry));
	uint64		floor_bytes;
	uint64		floor_docs = PG_UINT64_MAX;
	int			n = 0;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
		{
			imm[n++] = snap->segs[i];
			if (snap->segs[i].ndocs > 0 && (uint64) snap->segs[i].ndocs < floor_docs)
				floor_docs = (uint64) snap->segs[i].ndocs;
		}
	qsort(imm, n, sizeof(SiftSegEntry), sift_seg_bytes_cmp);
	floor_bytes = n > 0 ? Max(imm[0].bytes, 1) : 1;
	if (floor_docs == PG_UINT64_MAX)
		floor_docs = 1;
	for (int i = 0; i + 1 < n; i++)
	{
		int			tier = seg_rel_tier(&imm[i], floor_bytes, floor_docs, fanin);
		uint64		sum = 0;
		int			k = 0;
		int			j;
		bool		any_dirty = false;
		bool		has_higher_tier;
		int			min_k;

		for (j = i; j < n && k < Min(want, fanin) &&
			 seg_rel_tier(&imm[j], floor_bytes, floor_docs, fanin) == tier &&
			 imm[j].bytes <= hard - sum; j++)
		{
			if (imm[j].flags & SIFT_SEG_DIRTY)
				any_dirty = true;
			sel->seg[k++] = imm[j];
			sum += imm[j].bytes;
		}
		has_higher_tier = j < n && seg_rel_tier(&imm[j], floor_bytes, floor_docs, fanin) != tier;
		min_k = (has_higher_tier && vacuum_segments > 1 && !any_dirty) ? Min(want, fanin) : 2;
		if (k >= min_k)
		{
			pfree(imm);
			return k;
		}
	}
	pfree(imm);
	return 0;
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

/* The maintenance memory of one process of a merge with nparticipants processes */
static Size
merge_budget_for(int nparticipants)
{
	return sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, nparticipants, 1);
}

void
sift_bm25_report_exhaustion(Relation index)
{
	SiftDirSnapshot *snap = sift_dir_read(index);
	uint64		hard = merge_hard_cap(index);
	int			irred = sift_merge_irreducible(snap, hard);
	int			nsegs = snap->nsegs;

	sift_dir_free(snap);
	if (irred > 0)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift index \"%s\" directory exhausted: %d of %d segments are irreducible under the merge size cap (%llu bytes)",
						RelationGetRelationName(index), irred, nsegs, (unsigned long long) hard),
				 errdetail("No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed."),
				 errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.")));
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
	int			nimm = 0;
	int			excess;
	bool		counted = goal != SIFT_GOAL_ANY && !force;
	int			n = 0;
	uint64		total = 0,
				hard = merge_hard_cap(index),
				soft = merge_soft_cap(goal);
	SiftPhaseInputs inputs = sift_phase_inputs();
	int			m = 0,
				k = 0;
	bool		vacuum = counted && goal == SIFT_GOAL_VACUUM;

	int			fanin = sift_index_options(index)->merge_fanin;

	for (int i = 0; i < snap->nsegs; i++)
		if (snap->segs[i].kind == SIFT_SEG_IMMUTABLE)
			nimm++;
	excess = nimm - sift_index_options(index)->vacuum_segments;
	if (counted)
		excess -= sift_merge_irreducible(snap, hard);
	if (vacuum && excess > 0)
		n = pick_smallest(snap, Min(fanin, MAX_MERGE_FANIN), fanin,
						  sift_index_options(index)->vacuum_segments, hard, sel);
	if (n == 0)
		n = pick_policy(index, snap, force, counted && (vacuum || excess <= 0), counted, hard, sel);

	/* Cap by byte limits (hard cap and VACUUM soft rewrite budget; a pair always passes soft for progress). */
	for (; m < Min(n, MAX_MERGE_FANIN) && sel->seg[m].bytes <= hard - total; m++)
	{
		total += sel->seg[m].bytes;
		if (m >= 2 && total > soft)
			break;
	}
	/* Enforce overlap-aware memory admission on every merge including pairs: reduce workers before fan-in, stream oversized groups. */
	sel->nworkers = 0;
	sel->stream = false;
	if (m > 0)
		k = sift_seg_read_plan_admit(sel->seg, m, sift_merge_range_workers(), merge_budget_for, &sel->nworkers, &sel->stream);
	if (!force && !vacuum && n > 1)
	{
		inputs.fanin = sift_bound_value(sift_index_options(index)->merge_fanin);
		inputs.feasible_readers = sift_bound_value(k);
		k = (int) sift_resource_bound(sift_resource_id(bm25_merge_step_select, inputs_segments, segments), &inputs).value;
	}
	else
		k = Min(k, (int) inputs.lim_bm25_merge_inputs.value);
	if (k < Min(n, 2) && k == inputs.lim_bm25_merge_inputs.value)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("insufficient capacity for the minimum BM25 merge inputs"),
				 errhint("Increase maintenance_work_mem or reduce max_parallel_maintenance_workers.")));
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
	MERGE_WORK(publications++);
	MERGE_WORK(max_inputs = Max(sift_merge_work.max_inputs, in->n));
	if (in->selection)
	{
		sift_merge_replace(in->queue, in->snap, in->n, written ? &neu : NULL);
		in->snap->version++;
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* A busy generation still counts towards the directory bound but cannot be offered again. */
static bool
claim_all(Relation index, MergeSel *sel)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, claim_all_visits, count));
	for (int i = 0; i < sel->n; i++)
		if (!claim(index, sel->seg[i].gen, false))
		{
			uint64		gen = sel->seg[i].gen;

			if (!sel->busy)
				sel->busy = gen;
			for (int j = 0; j < i; j++)
				unclaim(index, sel->seg[j].gen);
			if (sel->queue && sel->queue->order)
				sift_merge_exclude(sel->queue, i);
			else
				for (int j = 0; j < sel->snap->nsegs; j++)
					if (sel->snap->segs[j].gen == gen)
						sel->snap->segs[j].kind = SIFT_SEG_WBUF_SEALED;
			return false;
		}
	return true;
}

static bool
all_there(Relation index, const MergeSel *sel)
{
	SiftDirSnapshot *snap;
	bool		all;

	snap = sift_dir_read(index);
	all = !sel->selection || snap->version == sel->snap->version;
	for (int i = 0; i < sel->n; i++)
		all &= has_segment(snap, sel->seg[i].gen, SIFT_SEG_IMMUTABLE);
	sift_dir_free(snap);
	return all;
}

static SiftStepResult
merge_once(Relation index, bool force, SiftMergeGoal goal, bool propagate, MergeSel *sel)
{
	SiftStepResult r = SIFT_STEP_IDLE;

	for (;;)
	{
		MemoryContext parent = CurrentMemoryContext;
#ifdef SIFT_TESTING
		BufferUsage io = pgBufferUsage;
		WalUsage	wal = pgWalUsage;
#endif

		CHECK_FOR_INTERRUPTS();
		if (sel->selection)
			MemoryContextSwitchTo(sel->selection);
		if (sel->snap && sift_dir_version(index) != sel->snap->version)
			forget_selection(sel);
		if (!sel->snap)
		{
			sel->snap = sift_dir_read(index);
			MERGE_WORK(loads++);
			sel->seg = palloc(Max(sel->snap->nsegs, 1) * sizeof(*sel->seg));
		}
		sel->n = pick_merge(index, sel->snap, force, goal, sel);
#ifdef SIFT_TESTING
		if (sel->selection)
		{
			int64		bytes = MemoryContextMemAllocated(sel->selection, false) + sizeof(*sel) + sizeof(*sel->queue) +
				sizeof(SiftSegReadPlan) + sizeof(SiftPhaseInputs) + sizeof(BufferUsage) + sizeof(WalUsage);

			sift_merge_work.workspace = Max(sift_merge_work.workspace, bytes);
			BufferUsageAccumDiff(&selection_io, &pgBufferUsage, &io);
			WalUsageAccumDiff(&selection_wal, &pgWalUsage, &wal);
		}
#endif
		MemoryContextSwitchTo(parent);
		if (!sel->n)
		{
			if (!sel->busy && sel->snap->nsegs > SIFT_MERGE_ENTRIES(sift_index_options(index)->merge_fanin))
			{
				uint64		hard = merge_hard_cap(index);
				int			irred = sel->queue ? sel->queue->irreducible : sift_merge_irreducible(sel->snap, hard);

				if (irred > 0)
					ereport(WARNING,
							(errmsg("sift index \"%s\" merge exhausted: %d/%d segments irreducible under the merge size cap (%llu B)",
									RelationGetRelationName(index), irred, sel->snap->nsegs, (unsigned long long) hard),
							 errdetail("Remaining directory entries exceed the merge pressure threshold, but no pair fits within the merge size cap."),
							 errhint("Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.")));
			}
			return SIFT_STEP_IDLE;
		}
		if (!claim_all(index, sel))
			continue;
		MERGE_WORK(rechecks++);
		if (all_there(index, sel))
			r = run_step(index, propagate, merge_segments, sel);
		if (r == SIFT_STEP_DONE)
		{
			MERGE_WORK(recycles++);
			sift_recycle(index);
		}
		for (int i = 0; i < sel->n; i++)
			unclaim(index, sel->seg[i].gen);
		if (r != SIFT_STEP_IDLE)
			return r;
		forget_selection(sel);
	}
}

/* Force may take several passes but counts as one SQL merge. */
int
merge_locked(Relation index, bool force)
{
	sift_phase_visit(sift_resource_id(bm25_merge_choose, merge_locked_visits, count));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift merge selection");
	SiftMergeQueue queue = {0};
	MergeSel	sel = {.selection = cx,.queue = &queue};
	int			n = 0;

	while (merge_once(index, force, SIFT_GOAL_ANY, true, &sel) == SIFT_STEP_DONE)
	{
		if (!force || n == 0)
			n++;
		force = force && sel.cut;
		if (sel.busy)
			forget_selection(&sel);
	}
	MemoryContextDelete(cx);
	return n;
}

SiftStepResult
merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy)
{
	SiftMergeQueue queue = {0};
	MergeSel	sel = {.queue = goal == SIFT_GOAL_VACUUM ? NULL : &queue};
	SiftStepResult r = SIFT_STEP_IDLE;
	bool		more;

	do
	{
		SiftStepResult step = merge_once(index, force, goal, propagate, &sel);

		if (r == SIFT_STEP_IDLE)
			r = step;
		if (step == SIFT_STEP_IDLE && sel.busy)
			*busy = sel.busy;
		more = force && sel.cut && step == SIFT_STEP_DONE;
		forget_selection(&sel);
	} while (more);
	return r;
}
