/*
 * bm25/unique.c - UNIQUE on a sift index. The key of a row is a term of its postings (bm25/doc.h), so the rows that may have the same key are the
 * postings of one term; the heap says which of them are live and whether their key is the same (SnapshotDirty, as a btree waits for the transaction of
 * a row it finds that is not yet committed). Inserts of one key are serialized by a tuple lock of the index named by 48 bits of the key's hash (no index
 * tuple has that address, and writers of other keys almost never share it), taken from the check until the row's own posting is written. The rows of a
 * CREATE INDEX are told apart by a table of their keys instead, before anything is written.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/tableam.h"
#include "access/xact.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "catalog/index.h"
#include "miscadmin.h"
#include "utils/acl.h"
#include "executor/executor.h"
#include "mb/pg_wchar.h"
#include "port/pg_bitutils.h"
#include "storage/lmgr.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rls.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"

#include "bm25/doc.h"
#include "bm25/runs.h"
#include "bm25/segment/segment.h"
#include "bm25/wbuf.h"
#include "core/compat.h"
#include "core/f1/store/store.h"
#include "core/memtrack.h"

#define DETAIL_BYTES		256

struct SiftUniqueProbe
{
	Relation	index;
	Relation	heap;
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	IndexFetchTableData *fetch;
	ExprState  *predicate;
	MemoryContext segcx;
	MemoryContextCallback cleanup;
	uint32		dir_version;
	Size		held;
	SiftSegment **segs;
};

typedef SiftUniqueProbe Prober;

typedef enum ProbeResult
{
	PROBE_FREE,
	PROBE_DUPLICATE,
	PROBE_WAIT
} ProbeResult;

static ItemPointerData
key_lock(uint64 key)
{
	ItemPointerData tid;

	ItemPointerSet(&tid, (BlockNumber) (key >> 16), (OffsetNumber) (key % PG_UINT16_MAX + 1));
	return tid;
}

static void
prober_open(Prober *p, Relation heap, Relation index)
{
	p->index = index;
	p->heap = heap;
	p->info = BuildIndexInfo(index);
	p->estate = CreateExecutorState();
	p->slot = p->segcx ? MakeSingleTupleTableSlot(CreateTupleDescCopyConstr(RelationGetDescr(heap)), table_slot_callbacks(heap)) :
		table_slot_create(heap, NULL);
	if (p->segcx == NULL)
		p->fetch = sift_table_index_fetch_begin(heap);
	p->predicate = p->info->ii_Predicate ? ExecPrepareQual(p->info->ii_Predicate, p->estate) : NULL;
}

static void
prober_close(Prober *p)
{
	if (p->fetch != NULL)
		table_index_fetch_end(p->fetch);
	ExecDropSingleTupleTableSlot(p->slot);
	FreeExecutorState(p->estate);
}

static void
prober_cleanup(void *arg)
{
	prober_close(arg);
}

SiftUniqueProbe *
sift_bm25_unique_probe(Relation heap, Relation index, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Prober	   *p = palloc0(sizeof(*p));

	p->segcx = sift_mem_allocset_create(cx, "sift unique segments");
	prober_open(p, heap, index);
	p->cleanup = (MemoryContextCallback) {.func = prober_cleanup,.arg = p};
	MemoryContextRegisterResetCallback(AllocSetContextCreate(cx, "sift unique probe cleanup", ALLOCSET_SMALL_SIZES), &p->cleanup);
	MemoryContextSwitchTo(old);
	return p;
}

static bool
same_key(const Prober *p, const Datum *a, const bool *anull, const Datum *b, const bool *bnull)
{
	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(p->index); k++)
	{
		TypeCacheEntry *tc;

		if (anull[k] || bnull[k])
		{
			if (anull[k] != bnull[k])
				return false;
			continue;
		}
		tc = lookup_type_cache(TupleDescAttr(RelationGetDescr(p->index), k)->atttypid, TYPECACHE_EQ_OPR_FINFO);
		if (!OidIsValid(tc->eq_opr))
			ereport(ERROR,
					(errcode(ERRCODE_UNDEFINED_FUNCTION),
					 errmsg("could not identify an equality operator for type %s", format_type_be(tc->type_id))));
		if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, p->index->rd_indcollation[k], a[k], b[k])))
			return false;
	}
	return true;
}

/*
 * Does the row at cand have the key, in the version a dirty snapshot sees? A version of an open transaction is waited for: the insert of one before its key is read, as a sift_table hands
 * over a row a running insert staged with no values (table/f2/staged.c).
 */
static ProbeResult
probe_row(Prober *p, const ItemPointerData *cand, const Datum *values, const bool *isnull, TransactionId *xwait, uint32 *token)
{
	SnapshotData dirty;
	ItemPointerData tid = *cand;
	Datum		rvalues[INDEX_MAX_KEYS];
	bool		rnull[INDEX_MAX_KEYS],
				again = false,
				all_dead = false;
	ExprContext *econtext = GetPerTupleExprContext(p->estate);

	InitDirtySnapshot(dirty);
	if (!table_index_fetch_tuple(p->fetch, &tid, &dirty, p->slot, &again, &all_dead))
		return PROBE_FREE;
	if (!TransactionIdIsValid(dirty.xmin))
	{
		ResetExprContext(econtext);
		econtext->ecxt_scantuple = p->slot;
		if (p->predicate && !ExecQual(p->predicate, econtext))
			return PROBE_FREE;
		FormIndexDatum(p->info, p->slot, p->estate, rvalues, rnull);
		if (!same_key(p, values, isnull, rvalues, rnull))
			return PROBE_FREE;
		if (!TransactionIdIsValid(dirty.xmax))
			return PROBE_DUPLICATE;
	}
	*xwait = TransactionIdIsValid(dirty.xmin) ? dirty.xmin : dirty.xmax;
	*token = dirty.speculativeToken;
	return PROBE_WAIT;
}

/*
 * The segments a probe of a key looks at: all of them, the immutable ones (seen NULL), or under the key lock the others: the write buffers, where a row of the key
 * that is being written is, and the immutable segments that were not in seen, which a promotion or a merge wrote since (they may hold a row of a buffer seen gone)
 */
typedef struct SegFilter
{
	bool		all;
	const SiftDirSnapshot *seen;
	uint32		layout;
	const SiftDirSnapshot *read;	/* out: the segments the probe read */
} SegFilter;

static HTAB *
seen_generations(const SiftDirSnapshot *seen, MemoryContext cx)
{
	HASHCTL		ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(uint64), .hcxt = cx};
	HTAB	   *gens = hash_create("sift unique generations", seen->nsegs, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);

	sift_phase_visit(sift_resource_id(bm25_unique_probe, seen_generations_visits, count));
	for (int i = 0; i < seen->nsegs; i++)
		if (seen->segs[i].kind == SIFT_SEG_IMMUTABLE)
			hash_search(gens, &seen->segs[i].gen, HASH_ENTER, NULL);
	return gens;
}

static List *
add_candidate(List *found, SiftKey key)
{
	ItemPointer tid = palloc(sizeof(ItemPointerData));

	sift_key_to_tid(key, tid);
	return lappend(found, tid);
}

static List *
segment_candidates(SiftSegment *seg, const char *term, List *found, MemoryContext cx)
{
	SiftTermInfo info;

	if (sift_seg_lookup(seg, term, SIFT_UNIQUE_TERM_BYTES, &info))
	{
		sift_cur   *cur = sift_post_cursor(sift_seg_post_open(seg, &info, cx));
		const sift_grp *g;

		for (uint32 sb = seg->hdr->sb_lo; (g = sift_seek(cur, sb)) != NULL; sb = g->gid + 1)
		{
			const uint8 *row = g->off;

			for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
				for (uint64 pages = g->pages[w]; pages; pages &= pages - 1, row += g->w)
				{
					int			page = w * 64 + pg_rightmost_one_pos64(pages);
					uint64		mask[SIFT_OFFMASK_WORDS] = {0};
					SiftKey		base = ((SiftKey) g->gid * SIFT_SB_PAGES + page) << 16;

					memcpy(mask, row, g->w);
					sift_seg_live_mask(seg, g->gid, page, mask);
					for (int j = 0; j < SIFT_OFFMASK_WORDS; j++)
						for (uint64 m = mask[j]; m; m &= m - 1)
							found = add_candidate(found, base | (j * 64 + pg_rightmost_one_pos64(m) + 1));
				}
			sift_sr_unlock(&seg->sr);
			CHECK_FOR_INTERRUPTS();
		}
	}
	return found;
}

static bool
key_bloom(void *arg, const uint64 *bloom, int nwords)
{
	return sift_wbuf_bloom_has(bloom, nwords, *(const uint32 *) arg);
}

static List *
wbuf_candidates(Relation index, const SiftSegEntry *entry, const char *term, uint32 hash, List *found, MemoryContext cx)
{
	SiftWbufReader *r = sift_wbuf_open(index, entry, cx, key_bloom, &hash);
	SiftWbufDoc	doc;

	while (sift_wbuf_next(r, &doc))
	{
		const char *at = doc.terms;

		CHECK_FOR_INTERRUPTS();
		if (doc.deleted)
			continue;
		for (uint32 j = 0; j < doc.nterms && doc.hash[j] <= hash; at += doc.len[j++])
			if (doc.hash[j] == hash && doc.len[j] == SIFT_UNIQUE_TERM_BYTES && memcmp(at, term, SIFT_UNIQUE_TERM_BYTES) == 0)
			{
				found = add_candidate(found, sift_key_from_tid(&doc.tid));
				break;
			}
	}
	sift_wbuf_close(r);
	return found;
}

static List *
candidates(Prober *p, uint64 key, SegFilter *f, MemoryContext cx)
{
	Relation	index = p->index;
	SiftDirSnapshot *dir = sift_dir_read_memo(index);
	MemoryContext segcx = sift_mem_allocset_create(cx, "sift unique key probe");
	char		term[SIFT_UNIQUE_TERM_BYTES];
	uint32		hash;
	List	   *found = NIL;
	const Size	budget = (Size) work_mem * 1024;
	HTAB	   *seen = f->seen && f->seen->version != dir->version ? seen_generations(f->seen, cx) : NULL;

	sift_phase_visit(sift_resource_id(bm25_unique_probe, candidates_visits, count));
	sift_bm25_unique_term(key, term);
	hash = sift_term_hash(term, sizeof(term));
	f->read = dir;
	if (sift_dir_layout_differs(dir, f->layout))
		sift_lane_layout_error(index, "analyzer options");
	if (p->segcx && (p->segs == NULL || p->dir_version != dir->version))
	{
		Size		bytes = Max(1, dir->nsegs) * sizeof(SiftSegment *);

		MemoryContextReset(p->segcx);
		p->segs = bytes <= budget ? MemoryContextAllocZero(p->segcx, bytes) : NULL;
		p->held = MemoryContextMemAllocated(p->segcx, false);
		p->dir_version = dir->version;
	}
	for (int i = 0; i < dir->nsegs; i++)
	{
		const SiftSegEntry *e = &dir->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE)
		{
			SiftSegment *seg;
			Size		bytes;

			if (f->seen && (!seen || hash_search(seen, &e->gen, HASH_FIND, NULL)))
				continue;
			seg = p->segs ? p->segs[i] : NULL;
			if (seg)
				p->held -= MemoryContextMemAllocated(seg->mcxt, false);
			else if (p->segs && p->held < budget)
				seg = sift_seg_open(index, e, AllocSetContextCreate(segcx, "sift unique reader", ALLOCSET_SMALL_SIZES));
			else
				seg = sift_seg_open_once(index, e, segcx);
			found = segment_candidates(seg, term, found, segcx);
			sift_seg_close(seg);
			if (seg->mcxt != segcx)
			{
				bytes = MemoryContextMemAllocated(seg->mcxt, false);
				if (p->held + bytes <= budget)
				{
					MemoryContextSetParent(seg->mcxt, p->segcx);
					p->segs[i] = seg;
					p->held += bytes;
				}
				else
				{
					p->segs[i] = NULL;
					MemoryContextDelete(seg->mcxt);
				}
			}
		}
		else if (f->all || f->seen)
			found = wbuf_candidates(index, e, term, hash, found, segcx);
		MemoryContextReset(segcx);
	}
	MemoryContextDelete(segcx);
	return found;
}

/* The key as BuildIndexValueDescription writes it, which cannot write a column of a class of any type; for a user who may read the table and whom no row-level security policy limits */
static char *
key_detail(Relation heap, Relation index, const Datum *values, const bool *isnull)
{
	StringInfoData cols,
				vals;
	char	   *d;

	if (check_enable_rls(RelationGetRelid(heap), InvalidOid, true) == RLS_ENABLED ||
		pg_class_aclcheck(RelationGetRelid(heap), GetUserId(), ACL_SELECT) != ACLCHECK_OK)
		return NULL;
	initStringInfo(&cols);
	initStringInfo(&vals);
	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(index); k++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), k);
		Oid			outfunc;
		bool		isvarlena;

		appendStringInfo(&cols, "%s%s", k ? ", " : "", NameStr(att->attname));
		if (isnull[k])
			appendStringInfo(&vals, "%snull", k ? ", " : "");
		else
		{
			getTypeOutputInfo(att->atttypid, &outfunc, &isvarlena);
			appendStringInfo(&vals, "%s%s", k ? ", " : "", OidOutputFunctionCall(outfunc, values[k]));
		}
	}
	d = psprintf("(%s)=(%s)", cols.data, vals.data);
	if (strlen(d) > DETAIL_BYTES)
	{
		d[pg_mbcliplen(d, strlen(d), DETAIL_BYTES)] = '\0';
		d = psprintf("%s...", d);
	}
	return d;
}

static void
duplicate(Relation heap, Relation index, const Datum *values, const bool *isnull, bool building)
{
	char	   *detail = key_detail(heap, index, values, isnull);

	ereport(ERROR,
			(errcode(ERRCODE_UNIQUE_VIOLATION),
			 building ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(index))
			 : errmsg("duplicate key value violates unique constraint \"%s\"", RelationGetRelationName(index)),
			 detail ? errdetail(building ? "Key %s is duplicated." : "Key %s already exists.", detail) : 0,
			 errtableconstraint(heap, RelationGetRelationName(index))));
}

/* A live duplicate of the row in the segments of f (the first found), or the transaction to wait for, and the row it inserted, when the only ones are not committed */
static bool
find_duplicate(Prober *p, uint64 key, SegFilter *f, const Datum *values, const bool *isnull, ItemPointer self, TransactionId *xwait, ItemPointer at, uint32 *token)
{
	foreach_ptr(ItemPointerData, cand, candidates(p, key, f, CurrentMemoryContext))
	{
		const TransactionId before = *xwait;
		ProbeResult r;

		if (ItemPointerEquals(cand, self))
			continue;
		r = probe_row(p, cand, values, isnull, xwait, token);
		if (*xwait != before)
			*at = *cand;
		if (r == PROBE_DUPLICATE)
		{
			*xwait = InvalidTransactionId;
			return true;
		}
	}
	return false;
}

/*
 * The immutable segments are probed before the key lock is taken: a row enters them only from a write buffer, where the probe under the lock finds it, or by a promotion or a
 * merge that writes a segment the first probe did not see, which the probe under the lock reads too. The key lock is held over the write buffers only.
 */
static bool
probe_locked(Prober *p, const Datum *values, const bool *isnull, ItemPointer tid, ItemPointer lock, uint64 key, uint32 layout)
{
	Relation	index = p->index;
	MemoryContext probe = sift_mem_allocset_create(CurrentMemoryContext, "sift unique attempt");
	MemoryContext old = MemoryContextSwitchTo(probe);
	bool		duplicated;

	for (;;)
	{
		TransactionId xwait = InvalidTransactionId;
		ItemPointerData at;
		uint32		token = 0;
		SegFilter	immutable = {.layout = layout};

		MemoryContextReset(probe);
		CHECK_FOR_INTERRUPTS();
		duplicated = find_duplicate(p, key, &immutable, values, isnull, tid, &xwait, &at, &token);
		if (!TransactionIdIsValid(xwait))
		{
			LockTuple(index, lock, ExclusiveLock);
			if (!duplicated)
				duplicated = find_duplicate(p, key, &(SegFilter) {.seen = immutable.read,.layout = layout}, values, isnull, tid, &xwait, &at, &token);
			if (!TransactionIdIsValid(xwait))
				break;
			UnlockTuple(index, lock, ExclusiveLock);
		}
		if (token != 0)
			SpeculativeInsertionWait(xwait, token);
		else
			XactLockTableWait(xwait, p->heap, &at, XLTW_InsertIndex);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(probe);
	return duplicated;
}

bool
sift_bm25_unique_check(SiftUniqueProbe *p, const Datum *values, const bool *isnull,
					   ItemPointer tid, IndexUniqueCheck check, uint64 key, uint32 layout)
{
	ItemPointerData lock = key_lock(key);
	bool		duplicated;

	p->fetch = sift_table_index_fetch_begin(p->heap);
	PG_TRY();
	{
		duplicated = probe_locked(p, values, isnull, tid, &lock, key, layout);
	}
	PG_FINALLY();
	{
		ExecClearTuple(p->slot);
		table_index_fetch_end(p->fetch);
		p->fetch = NULL;
	}
	PG_END_TRY();
	if (check == UNIQUE_CHECK_EXISTING)
		UnlockTuple(p->index, &lock, ExclusiveLock);
	if (duplicated && (check == UNIQUE_CHECK_YES || check == UNIQUE_CHECK_EXISTING))
		duplicate(p->heap, p->index, values, isnull, false);
	return !duplicated;
}

/* The rows a speculative pre-check (INSERT ... ON CONFLICT) must look at: those a dirty snapshot sees with the key of the row about to be inserted, a row of an open transaction included */
List *
sift_bm25_unique_twins(Relation index, Relation heap, const ScanKeyData *keys, int nkeys)
{
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	List	   *twins = NIL;
	uint64		key;
	Prober		p = {0};
	SiftAnalyzerConfig cfg;

	for (int k = 0; k < nkeys; k++)
	{
		values[keys[k].sk_attno - 1] = keys[k].sk_argument;
		isnull[keys[k].sk_attno - 1] = (keys[k].sk_flags & SK_ISNULL) != 0;
	}
	if (!sift_bm25_unique_key(index, values, isnull, &key))
		return NIL;
	sift_analyzer_config_from_index(index, &cfg);
	prober_open(&p, heap, index);
	foreach_ptr(ItemPointerData, cand, candidates(&p, key, &(SegFilter) {.all = true,.layout = cfg.hash}, CurrentMemoryContext))
	{
		TransactionId xwait;
		uint32		token;

		if (probe_row(&p, cand, values, isnull, &xwait, &token) != PROBE_FREE)
			twins = lappend(twins, cand);
	}
	prober_close(&p);
	return twins;
}

void
sift_bm25_unique_release(Relation index, uint64 key)
{
	ItemPointerData lock = key_lock(key);

	UnlockTuple(index, &lock, ExclusiveLock);
}

/* The rows of a build sorted by key, in a share of the maintenance memory beside the buffers of the build: a key two rows have is checked once the scan ends */
struct SiftUniqueBuild
{
	Prober		p;
	Prober		row;			/* fetches the row whose key an earlier row had */
	TupleDesc	desc;			/* (key, tid) */
	Tuplesortstate *sort;
	TupleTableSlot *put;
};

SiftUniqueBuild *
sift_unique_build_begin(Relation heap, Relation index, MemoryContext cx, Size budget)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftUniqueBuild *ub = palloc0(sizeof(SiftUniqueBuild));
	AttrNumber	col = 1;
	Oid			lt = Int8LessOperator,
				coll = InvalidOid;
	bool		nulls_first = false;

	ub->desc = CreateTemplateTupleDesc(2);
	TupleDescInitEntry(ub->desc, 1, "key", INT8OID, -1, 0);
	TupleDescInitEntry(ub->desc, 2, "tid", TIDOID, -1, 0);
	sift_tupdesc_finalize(ub->desc);
	/* work_mem is KB. A slice of 256 kB cannot also keep a sort that grows several times past it. */
	int			work_kb = budget <= ((Size) 256 << 10) ? 64 : (int) Max(budget / 1024, (Size) 64);
	ub->sort = tuplesort_begin_heap(ub->desc, 1, &col, &lt, &coll, &nulls_first,
									work_kb, NULL, TUPLESORT_NONE);
	ub->put = MakeSingleTupleTableSlot(ub->desc, &TTSOpsVirtual);
	ub->p.heap = heap;
	ub->p.index = index;
	ub->row.heap = heap;
	ub->row.index = index;
	MemoryContextSwitchTo(old);
	return ub;
}

void
sift_unique_build_add(SiftUniqueBuild *ub, ItemPointer tid, uint64 key)
{
	ExecClearTuple(ub->put);
	ub->put->tts_values[0] = Int64GetDatum((int64) key);
	ub->put->tts_values[1] = ItemPointerGetDatum(tid);
	ub->put->tts_isnull[0] = ub->put->tts_isnull[1] = false;
	ExecStoreVirtualTuple(ub->put);
	tuplesort_puttupleslot(ub->sort, ub->put);
}

/* The row at tid against the rows before it with its key: one that has its values too is a duplicate */
static void
check_twins(SiftUniqueBuild *ub, ItemPointerData tid, const List *same)
{
	SnapshotData dirty;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS],
				again = false,
				all_dead = false;
	ExprContext *econtext = GetPerTupleExprContext(ub->row.estate);

	InitDirtySnapshot(dirty);
	if (!table_index_fetch_tuple(ub->row.fetch, &tid, &dirty, ub->row.slot, &again, &all_dead))
		return;
	ResetExprContext(econtext);
	econtext->ecxt_scantuple = ub->row.slot;
	FormIndexDatum(ub->row.info, ub->row.slot, ub->row.estate, values, isnull);
	foreach_ptr(ItemPointerData, twin, same)
	{
		TransactionId xwait;
		uint32		token;

		if (probe_row(&ub->p, twin, values, isnull, &xwait, &token) != PROBE_FREE)
			duplicate(ub->p.heap, ub->p.index, values, isnull, true);
	}
}

void
sift_unique_build_end(SiftUniqueBuild *ub)
{
	TupleTableSlot *got = MakeSingleTupleTableSlot(ub->desc, &TTSOpsMinimalTuple);
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift unique key"),
				old;
	List	   *same = NIL;
	ItemPointer twin;
	int64		key = 0;
	bool		isnull;

	prober_open(&ub->p, ub->p.heap, ub->p.index);
	prober_open(&ub->row, ub->row.heap, ub->row.index);
	MEM_SAMPLE();
	tuplesort_performsort(ub->sort);
	MEM_SAMPLE();
	while (tuplesort_gettupleslot(ub->sort, true, false, got, NULL))
	{
		int64		k = DatumGetInt64(slot_getattr(got, 1, &isnull));
		ItemPointerData tid = *DatumGetItemPointer(slot_getattr(got, 2, &isnull));

		CHECK_FOR_INTERRUPTS();
		if (same != NIL && k == key)
			check_twins(ub, tid, same);
		else
		{
			MemoryContextReset(cx);
			same = NIL;
			key = k;
		}
		old = MemoryContextSwitchTo(cx);
		twin = palloc(sizeof(ItemPointerData));
		*twin = tid;
		same = lappend(same, twin);
		MemoryContextSwitchTo(old);
	}
	MemoryContextDelete(cx);
	ExecDropSingleTupleTableSlot(got);
	ExecDropSingleTupleTableSlot(ub->put);
	tuplesort_end(ub->sort);
	prober_close(&ub->row);
	prober_close(&ub->p);
}
