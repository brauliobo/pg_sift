/*
 * col/f2/scope/tid_memo.c - the granules of a part that hold an address, kept across statements. A part does not change while its generation lives, so the granule of an
 * address (or that no granule holds it) is a fact of the part: the pending deletes of a partition are looked up once, through the address hash (SEC_TID_HASH) when the few
 * addresses cost less than the addresses of every granule, and later reads of the part name their granules from memory, on a standby too.
 */
#include "postgres.h"

#include "col/f2/del/pend.h"
#include "col/f2/scope/int.h"
#include "col/f2/store/store.h"
#include "col/f2/tid/hash.h"
#include "core/cachebudget.h"
#include "core/cmp.h"
#include "lib/qunique.h"

#define MEMO_SLOTS		128
#define MEMO_PAIRS_MAX	(1U << 20)
#define MEMO_NONE		UINT32_MAX

typedef struct MemoPair
{
	uint64		tid;
	uint32		gran;			/* MEMO_NONE: no granule of the part holds tid */
} MemoPair;

typedef struct MemoSlot
{
	bool		in_use;
	RelFileLocator locator;
	uint64		part_gen;
	uint32		n;
	MemoPair   *pair;			/* ascending by tid */
	MemoryContext cx;
	uint64		used;
} MemoSlot;

static MemoSlot memo[MEMO_SLOTS];
static bool memo_registered;
static SiftCacheCounts memo_counts;

static void
memo_drop(MemoSlot *e)
{
	if (e->cx != NULL)
		sift_cache_delete_context(e->cx);
	memset(e, 0, sizeof(*e));
}

static MemoSlot *
memo_oldest_slot(void)
{
	MemoSlot   *old = NULL;

	for (int i = 0; i < MEMO_SLOTS; i++)
		if (memo[i].in_use && (old == NULL || memo[i].used < old->used))
			old = &memo[i];
	return old;
}

static uint64
memo_oldest(void)
{
	const MemoSlot *e = memo_oldest_slot();

	return e != NULL ? e->used : UINT64_MAX;
}

static bool
memo_evict_one(void)
{
	MemoSlot   *e = memo_oldest_slot();

	if (e == NULL)
		return false;
	memo_drop(e);
	return true;
}

static void
memo_evict_all(void)
{
	for (int i = 0; i < MEMO_SLOTS; i++)
		if (memo[i].in_use)
			memo_drop(&memo[i]);
}

static void
memo_invalidate(uint32 hashvalue)
{
	(void) hashvalue;
	memo_evict_all();
}

static Size
memo_bytes(void)
{
	Size		bytes = 0;

	for (int i = 0; i < MEMO_SLOTS; i++)
		bytes += sift_cache_cx_bytes(memo[i].cx);
	return bytes;
}

static void
memo_register(void)
{
	static const SiftCacheKind kind = {"scope_tid_memo", memo_oldest, memo_evict_one, memo_evict_all, &memo_counts, memo_bytes};

	if (memo_registered)
		return;
	sift_cache_register(&kind);
	sift_f2_invalidator_register(memo_invalidate);
	memo_registered = true;
}

static MemoSlot *
memo_find(const RelFileLocator *locator, uint64 part_gen)
{
	for (int i = 0; i < MEMO_SLOTS; i++)
		if (memo[i].in_use && memo[i].part_gen == part_gen && RelFileLocatorEquals(memo[i].locator, *locator))
		{
			memo[i].used = sift_cache_tick();
			return &memo[i];
		}
	return NULL;
}

static int
pair_cmp(const void *a, const void *b)
{
	const MemoPair *x = a,
			   *y = b;

	return x->tid != y->tid ? (x->tid > y->tid) - (x->tid < y->tid) : (x->gran > y->gran) - (x->gran < y->gran);
}

static void
push(MemoPair **pr, uint32 *n, uint32 *cap, uint64 tid, uint32 gran)
{
	if (*n == *cap)
		*pr = repalloc(*pr, (*cap *= 2) * sizeof(MemoPair));
	(*pr)[(*n)++] = (MemoPair) {tid, gran};
}

/* Sorts pr[0..n) and drops its repeated pairs, then gives each address of miss[0..nmiss) (ascending, distinct) that none of them holds a MEMO_NONE pair, in order */
static void
push_unmatched(MemoPair **pr, uint32 *n, uint32 *cap, const uint64 *miss, uint32 nmiss)
{
	MemoPair   *hit = *pr,
			   *out;
	uint32		nhit,
				j = 0;

	qsort(hit, *n, sizeof(MemoPair), pair_cmp);
	nhit = (uint32) qunique(hit, *n, sizeof(MemoPair), pair_cmp);
	*cap = nhit + nmiss;
	out = palloc(Max(*cap, 1) * sizeof(MemoPair));
	*n = 0;
	for (uint32 i = 0; i < nmiss; i++)
	{
		if (j == nhit || hit[j].tid != miss[i])
			out[(*n)++] = (MemoPair) {miss[i], MEMO_NONE};
		for (; j < nhit && hit[j].tid == miss[i]; j++)
			out[(*n)++] = hit[j];
	}
	pfree(hit);
	*pr = out;
}

/* The granules of miss[0..nmiss) (ascending, distinct), by the hash when its two reads an address cost less than the addresses of the granules whose SEC_TID_INDEX entry
 * (s->tix, which the caller read) may hold one of them */
static uint32
resolve(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const uint64 *miss, uint32 nmiss, MemoPair **out)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);
	const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
	uint32		n = 0,
				cap = nmiss + 16;
	MemoPair   *pr = palloc(((Size) nmiss + 16) * sizeof(MemoPair));

	if (sift_part_section(part, SEC_TID_HASH) != NULL && (uint64) nmiss * 2 < s->ng)
	{
		SiftTidHashHdr hdr = {0};

		SIFT_XS_ADD(pd_hash, nmiss);
		for (uint32 i = 0; i < nmiss; i++)
		{
			SiftTidHashHit *hits;
			const int	nh = sift_tid_hash_find(p->rel, part, s->d.nrows, miss[i], &hdr, &hits);

			for (int h = 0; h < nh; h++)
				push(&pr, &n, &cap, miss[i], hits[h].granule_id);
			pfree(hits);
		}
	}
	else
	{
		SiftPendDelIndex *set = sift_pdel_idx_build(miss, (int) nmiss);

		SIFT_XS_ADD(pd_scan, nmiss);
		for (uint32 g = 0; g < s->ng; g++)
		{
			uint64	   *tids;

			if (!sift_pdel_idx_may_hit_granule(set, &s->tix[g]))
				continue;
			tids = sift_part_read_tids(p->rel, part, dir, g);
			for (uint32 r = 0; r < dir[g].nrows; r++)
				if (sift_pdel_idx_has(set, tids[r]))
					push(&pr, &n, &cap, tids[r], g);
			pfree(tids);
		}
		sift_pdel_idx_free(set);
	}
	push_unmatched(&pr, &n, &cap, miss, nmiss);
	*out = pr;
	return n;
}

static MemoSlot *
memo_claim(const RelFileLocator *locator, uint64 part_gen)
{
	MemoSlot   *e = memo_find(locator, part_gen);

	for (int i = 0; e == NULL && i < MEMO_SLOTS; i++)
		if (!memo[i].in_use)
			e = &memo[i];
	if (e == NULL)
		e = memo_oldest_slot();
	if (e->in_use)
		memo_drop(e);
	return e;
}

/* The memo of the part: the pairs it had (ascending) merged with add[0..nadd) (ascending, of addresses it had none of) in one pass, before making room can evict them */
static void
memo_put(const RelFileLocator *locator, uint64 part_gen, const MemoSlot *had, const MemoPair *add, uint32 nadd)
{
	const uint32 nhad = had != NULL ? had->n : 0;
	const uint64 n = (uint64) nhad + nadd;
	MemoryContext cx;
	MemoPair   *kept;
	MemoSlot   *e;
	uint32		i = 0,
				j = 0;

	if (n > MEMO_PAIRS_MAX)
		return;
	cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope tid memo");
	kept = MemoryContextAlloc(cx, n * sizeof(MemoPair));
	for (uint32 k = 0; k < n; k++)
		kept[k] = j == nadd || (i < nhad && pair_cmp(&had->pair[i], &add[j]) <= 0) ? had->pair[i++] : add[j++];
	if (!sift_cache_room(n * sizeof(MemoPair)))
	{
		sift_cache_delete_context(cx);
		return;
	}
	memo_register();
	sift_cache_adopt(cx);
	e = memo_claim(locator, part_gen);
	*e = (MemoSlot) {.in_use = true,.locator = *locator,.part_gen = part_gen,.n = (uint32) n,.pair = kept,.cx = cx,.used = sift_cache_tick()};
	if (!sift_cache_commit())
		memo_drop(e);
}

/* The first pair of tid or past it */
static uint32
pair_at(const MemoPair *pair, uint32 npair, uint64 tid)
{
	uint32		lo = 0,
				hi = npair;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (pair[mid].tid < tid)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static void
push_gran(uint32 **gran, uint32 *n, uint32 *cap, uint32 g)
{
	if (g == MEMO_NONE)
		return;
	if (*n == *cap)
		*gran = repalloc(*gran, (*cap *= 2) * sizeof(uint32));
	(*gran)[(*n)++] = g;
}

uint32
sift_f2s_tid_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *tids, uint32 n, uint32 **gran)
{
	const RelFileLocator *locator = &p->rel->rd_locator;
	const MemoSlot *e = memo_find(locator, s->part_gen);
	uint64	   *miss = palloc(Max(n, 1) * sizeof(uint64));
	uint32		nmiss = 0,
				ngran = 0,
				cap = Max(n, 1) * 2;

	sift_cache_counted(&memo_counts, e != NULL);
	*gran = palloc(cap * sizeof(uint32));
	sift_sort_u64(tids, n);
	n = (uint32) qunique(tids, n, sizeof(uint64), sift_cmp_u64);
	for (uint32 i = 0; i < n; i++)
	{
		uint32		at = e != NULL ? pair_at(e->pair, e->n, tids[i]) : 0;

		if (e == NULL || at == e->n || e->pair[at].tid != tids[i])
			miss[nmiss++] = tids[i];
		for (; e != NULL && at < e->n && e->pair[at].tid == tids[i]; at++)
			push_gran(gran, &ngran, &cap, e->pair[at].gran);
	}
	SIFT_XS_ADD(pd_memo, n - nmiss);
	if (nmiss > 0)
	{
		MemoPair   *add;
		const uint32 nadd = resolve(p, s, miss, nmiss, &add);

		for (uint32 i = 0; i < nadd; i++)
			push_gran(gran, &ngran, &cap, add[i].gran);
		memo_put(locator, s->part_gen, e, add, nadd);
		pfree(add);
	}
	pfree(miss);
	sift_sort_u32(*gran, ngran);
	return (uint32) qunique(*gran, ngran, sizeof(uint32), sift_cmp_u32);
}
