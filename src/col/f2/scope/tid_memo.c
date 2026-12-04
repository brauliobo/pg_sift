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
#include "core/cache_slot.h"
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
	SiftCacheSlot slot;
	RelFileLocator locator;
	uint64		part_gen;
	uint32		n;
	MemoPair   *pair;			/* ascending by tid */
} MemoSlot;

static MemoSlot memo[MEMO_SLOTS];
static const SiftPinCache memo_cache = SIFT_PIN_CACHE(memo, NULL);
static bool memo_registered;
static SiftCacheCounts memo_counts;

static uint64
memo_oldest(void)
{
	return sift_pin_cache_oldest(&memo_cache);
}

static bool
memo_evict_one(void)
{
	return sift_pin_cache_evict_one(&memo_cache);
}

static void
memo_evict_all(void)
{
	sift_pin_cache_drop_all(&memo_cache);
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
	return sift_pin_cache_bytes(&memo_cache);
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

static bool
memo_same(const SiftCacheSlot *s, const void *key)
{
	const MemoSlot *e = (const MemoSlot *) s;
	const MemoSlot *k = key;

	return e->part_gen == k->part_gen && RelFileLocatorEquals(e->locator, k->locator);
}

static MemoSlot *
memo_find(const RelFileLocator *locator, uint64 part_gen)
{
	const MemoSlot k = {.locator = *locator,.part_gen = part_gen};

	for (int i = 0; i < MEMO_SLOTS; i++)
		if (sift_cache_slot_live(&memo[i].slot) && memo_same(&memo[i].slot, &k))
			return &memo[i];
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

/* The memo of the part: the pairs it had (ascending, pinned by the caller) merged with add[0..nadd) (ascending, of addresses it had none of) in one pass */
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
	memo_register();
	if (!sift_cache_room(n * sizeof(MemoPair)) ||
		(e = (MemoSlot *) sift_pin_cache_replace(&memo_cache, memo_same, &(MemoSlot) {.locator = *locator,.part_gen = part_gen})) == NULL)
	{
		sift_cache_delete_context(cx);
		return;
	}
	sift_cache_adopt(cx);
	sift_pin_cache_fill(&e->slot, cx);
	e->locator = *locator;
	e->part_gen = part_gen;
	e->n = (uint32) n;
	e->pair = kept;
	if (!sift_cache_commit())
		sift_pin_cache_drop(&memo_cache, &e->slot);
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
	MemoSlot   *e = memo_find(locator, s->part_gen);
	SiftCachePin *pin = e != NULL ? sift_pin_cache_pin(&memo_cache, &e->slot, CurrentMemoryContext) : NULL;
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
	if (pin != NULL)
		sift_pin_cache_unpin(pin);
	pfree(miss);
	sift_sort_u32(*gran, ngran);
	return (uint32) qunique(*gran, ngran, sizeof(uint32), sift_cmp_u32);
}
