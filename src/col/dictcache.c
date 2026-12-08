/*
 * col/dictcache.c - the parsed dictionaries of immutable column segments, kept by the backend for the next query.
 *
 * A string leaf's dictionary is one compressed blob: a scan that reads the leaf inflates and indexes all of it, however few of its
 * codes the selected rows hold (60,000 entries of a free text path: a tenth of a millisecond per thousand entries, on every query).
 * A segment never changes, so its generation names the dictionary for good: it is kept, under the relation file, generation, header
 * block, rows and leaf, within sift.backend_cache_kb per backend. A segment pins the entries it uses until its memory context goes (a
 * callback), and eviction only takes unpinned ones, least recently used first. A dictionary that would not fit is parsed into the
 * memory of the scan, as before. The limit of one entry is half of the budget: the dictionary of a free text leaf of 150,000 rows is 18 MB, and a
 * backend that inflates it again for every statement spends most of its time there. Like the docmap directories of bm25/docdir.c.
 */
#include "postgres.h"

#include "lib/ilist.h"
#include "miscadmin.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/relfilenumbermap.h"

#include "agg/stats.h"
#include "col/f1/am.h"
#include "col/dictshm/dictshm.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/hash.h"
#include "core/ring.h"
#include "core/limits.h"
#include "core/shm/budget.h"
#include "col/f1/seg/int.h"

#define CDICT_CACHE_BYTES		sift_cache_limit_bytes()
/* what a lookup adds to a code, built lazily once the dictionary has been searched a few times: the open addressing table (up to 4 slots of 4 bytes) and the sorted order (4) */
#define CDICT_SLOT_BYTES		20

#ifdef SIFT_TESTING
SiftCDictCacheStats sift_cdict_cache_stats;
#define CDICT_STAT(f)		(sift_cdict_cache_stats.f++)
#else
#define CDICT_STAT(f)		((void) 0)
#endif

/* The entries of one index, so that a directory read looks at its own and not at the entries of every index the backend has read */
typedef struct RelEnts
{
	RelFileLocator rel;			/* first: the hash key */
	dlist_head	ents;
} RelEnts;

typedef struct DictEnt
{
	DictKey		key;			/* first: the hash key */
	MemoryContext cx;
	void	   *obj;			/* a SiftCDict, or a SiftCLens */
	Size		size;
	int			pins;
	bool		share_pending;
	bool		stale;			/* retired while pinned: deleted when the last pin goes */
	uint64		used;			/* sift_cache_tick() of the last pin */
	dlist_node	node;			/* in lru: least recently used first */
	dlist_node	rnode;			/* in the entries of its index */
} DictEnt;

typedef struct DictSlot
{
	DictKey		key;			/* first: the hash key */
	DictEnt    *ent;
} DictSlot;

typedef struct Unpin
{
	MemoryContextCallback cb;
	DictEnt    *ent;			/* stays where it is while it is pinned: only an entry nobody pins is dropped */
} Unpin;

static HTAB *cache;
static HTAB *by_rel;
static HTAB *asks;
static MemoryContext cache_cx;
static Size cache_bytes;
static dlist_head lru = DLIST_STATIC_INIT(lru);

#ifdef SIFT_TESTING
SiftStreamDictStats sift_stream_dict_stats;

void
sift_stream_dict_count(int delta)
{
	sift_stream_dict_stats.parsed += delta > 0;
	sift_stream_dict_stats.live += delta;
	sift_stream_dict_stats.peak = Max(sift_stream_dict_stats.peak, sift_stream_dict_stats.live);
}

Size
sift_cdict_cache_bytes(void)
{
	return cache_bytes;
}
#endif

/* unlinks e and removes it from cache; if pinned, moves e->cx to retired cache root until unpinned */
static void
dict_detach(DictEnt *e, bool delete_if_unpinned)
{
	RelEnts    *r = hash_search(by_rel, &e->key.rel, HASH_FIND, NULL);

	if (e->stale)
		return;
	e->stale = true;
	cache_bytes -= Min(cache_bytes, e->size);
	dlist_delete(&e->node);
	dlist_delete(&e->rnode);
	if (r != NULL && dlist_is_empty(&r->ents))
		hash_search(by_rel, &r->rel, HASH_REMOVE, NULL);
	hash_search(cache, &e->key, HASH_REMOVE, NULL);
	if (e->pins == 0 && delete_if_unpinned)
		sift_cache_delete_context(e->cx);
	else if (e->pins > 0)
		sift_cache_retire_context(e->cx);
}

static void
dict_unlink(DictEnt *e)
{
	cache_bytes -= Min(cache_bytes, e->size);
	dlist_delete(&e->node);
	dlist_delete(&e->rnode);
	hash_search(cache, &e->key, HASH_REMOVE, NULL);
	sift_cache_delete_context(e->cx);
}

/* the entries of an index go with its last one */
static void
rel_ents_release(RelEnts *r)
{
	if (r != NULL && dlist_is_empty(&r->ents))
		hash_search(by_rel, &r->rel, HASH_REMOVE, NULL);
}

static void
dict_drop(DictEnt *e)
{
	RelEnts    *r = hash_search(by_rel, &e->key.rel, HASH_FIND, NULL);

	dict_unlink(e);
	rel_ents_release(r);
}

static void
dict_unpin(void *arg)
{
	DictEnt    *e = ((Unpin *) arg)->ent;

	if (--e->pins == 0 && e->stale)
		sift_cache_delete_context(e->cx);
}

static bool relations_changed;

static void
relcache_changed(Datum arg, int cacheid, uint32 hashvalue)
{
	relations_changed = true;
}

#define RETIRE_MEMO		32

typedef struct RetireMemo
{
	RelFileLocator rel;
	uint32		version;
} RetireMemo;

static RetireMemo retire_memo[RETIRE_MEMO];
static SiftRing retire_ring;

/* the generations of the segments of a directory as an open addressing set (gen + 1 in a slot, 0: free), for a directory of more segments than a scan is cheaper than a set */
#define GEN_SCAN_MAX	8

typedef struct GenSet
{
	const SiftDirSnapshot *snap;
	uint64	   *slots;
	uint32		mask;
	uint64		stk[256];
} GenSet;

static void
gens_open(GenSet *g, const SiftDirSnapshot *snap)
{
	uint32		cap = 16;

	g->snap = snap;
	g->slots = NULL;
	if (snap->nsegs <= GEN_SCAN_MAX)
		return;
	while (cap < (uint32) snap->nsegs * 2)
		cap *= 2;
	g->slots = cap <= lengthof(g->stk) ? g->stk : palloc(cap * sizeof(uint64));
	g->mask = cap - 1;
	memset(g->slots, 0, cap * sizeof(uint64));
	for (int i = 0; i < snap->nsegs; i++)
	{
		uint32		h = (uint32) (sift_fib64(snap->segs[i].gen) >> 40) & g->mask;

		while (g->slots[h] != 0 && g->slots[h] != snap->segs[i].gen + 1)
			h = (h + 1) & g->mask;
		g->slots[h] = snap->segs[i].gen + 1;
	}
}

static void
gens_close(GenSet *g)
{
	if (g->slots != NULL && g->slots != g->stk)
		pfree(g->slots);
}

static bool
gens_has(const GenSet *g, uint64 gen)
{
	uint32		h;

	if (g->slots == NULL)
	{
		for (int i = 0; i < g->snap->nsegs; i++)
			if (g->snap->segs[i].gen == gen)
				return true;
		return false;
	}
	for (h = (uint32) (sift_fib64(gen) >> 40) & g->mask; g->slots[h] != 0; h = (h + 1) & g->mask)
		if (g->slots[h] == gen + 1)
			return true;
	return false;
}

static void
rel_ents_drop_unpinned(RelEnts *r, const GenSet *keep)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &r->ents)
	{
		DictEnt    *e = dlist_container(DictEnt, rnode, it.cur);

		if (e->pins == 0 && (keep == NULL || !gens_has(keep, e->key.gen)))
			dict_unlink(e);
	}
	rel_ents_release(r);
}

/*
 * The entries of an index that was dropped or got a new file (REINDEX, a rewrite) belong to no relation any more: looked for once after the relation cache changed. The indexes are
 * listed before any is looked up, as a lookup takes invalidations that drop entries of by_rel under a walk of it
 */
static void
dict_drop_gone_relations(void)
{
	HASH_SEQ_STATUS seq;
	RelEnts    *r;
	RelFileLocator *rels = palloc(Max(hash_get_num_entries(by_rel), 1) * sizeof(RelFileLocator));
	int			nrels = 0;

	relations_changed = false;
	hash_seq_init(&seq, by_rel);
	while ((r = hash_seq_search(&seq)) != NULL)
		rels[nrels++] = r->rel;
	for (int i = 0; i < nrels; i++)
		if (!OidIsValid(RelidByRelfilenumber(rels[i].spcOid == MyDatabaseTableSpace ? InvalidOid : rels[i].spcOid, rels[i].relNumber)) &&
			(r = hash_search(by_rel, &rels[i], HASH_FIND, NULL)) != NULL)
			rel_ents_drop_unpinned(r, NULL);
	pfree(rels);
}

/*
 * The directory a backend reads names the segments that exist: the entries kept for another generation of the index belong to segments a merge or a rewrite retired, which nobody
 * reads again, so they go (the ones a scan pins stay until it ends). Done once for each directory version a backend sees (the last 32 indexes are remembered), before the snapshot is cut to a family.
 */
void
sift_cdict_retire(Relation index, const SiftDirSnapshot *snap)
{
	RelEnts    *r;
	RetireMemo *m = NULL;
	GenSet		gens;

	if (cache == NULL)
		return;
	if (relations_changed)
		dict_drop_gone_relations();
	for (int i = 0; i < RETIRE_MEMO; i++)
		if (RelFileLocatorEquals(retire_memo[i].rel, index->rd_locator))
			m = &retire_memo[i];
	if (m != NULL && (int32) (snap->version - m->version) <= 0)
		return;
	if (m == NULL)
	{
		m = &retire_memo[SIFT_RING_SLOT(retire_ring, RETIRE_MEMO)];
		m->rel = index->rd_locator;
	}
	m->version = snap->version;
	if ((r = hash_search(by_rel, &index->rd_locator, HASH_FIND, NULL)) == NULL)
		return;
	gens_open(&gens, snap);
	rel_ents_drop_unpinned(r, &gens);
	gens_close(&gens);
}

/* a pinned entry was used by the scan that holds it, so it is at the tail: the walk is as long as the entries dropped */
static DictEnt *
dict_victim(void)
{
	dlist_iter	it;

	dlist_foreach(it, &lru)
	{
		DictEnt    *e = dlist_container(DictEnt, node, it.cur);

		if (e->pins == 0)
			return e;
	}
	return NULL;
}

static uint64
dict_oldest(void *ctx pg_attribute_unused())
{
	DictEnt    *e = dict_victim();

	return e ? e->used : UINT64_MAX;
}

static bool
dict_evict_one(void *ctx pg_attribute_unused())
{
	DictEnt    *victim = dict_victim();

	if (victim == NULL)
		return false;
	dict_drop(victim);
	return true;
}

/* A cache that keeps nothing more gives its tables back, and the counters of the dictionaries asked go with it */
static void
dict_evict_all(void *ctx pg_attribute_unused())
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &lru)
	{
		DictEnt    *e = dlist_container(DictEnt, node, it.cur);

		if (e->pins == 0)
			dict_drop(e);
	}
	if (asks != NULL)
		sift_cache_destroy_hash(asks);
	asks = NULL;
	if (cache == NULL || hash_get_num_entries(cache) > 0)
		return;
	sift_cache_destroy_hash(cache);
	sift_cache_destroy_hash(by_rel);
	cache = by_rel = NULL;
}

static SiftCacheCounts dict_counts;

static Size dict_bytes(void *ctx pg_attribute_unused()) { return sift_cache_cx_bytes(cache_cx); }

static const SiftCacheKind dict_kind = {"col_dictcache", dict_oldest, dict_evict_one, dict_evict_all, &dict_counts, dict_bytes};

static DictEnt *
dict_find(const DictKey *k)
{
	DictSlot   *s = cache == NULL ? NULL : hash_search(cache, k, HASH_FIND, NULL);
	DictEnt    *e = s != NULL ? s->ent : NULL;

	sift_cache_counted(&dict_counts, e != NULL);
	return e;
}

static void
dict_pin_with(DictEnt *e, Unpin *u, MemoryContext mcxt)
{
	e->pins++;
	e->used = sift_cache_tick();
	dlist_move_tail(&lru, &e->node);
	u->cb = (MemoryContextCallback) {dict_unpin, u, NULL};
	u->ent = e;
	MemoryContextRegisterResetCallback(mcxt, &u->cb);
}

static void
dict_pin(DictEnt *e, MemoryContext mcxt)
{
	dict_pin_with(e, MemoryContextAlloc(mcxt, sizeof(Unpin)), mcxt);
}

/*
 * Enters obj, made in cx, under k and pins it for mcxt (NULL: no pin): what may fail (the list of its index, the table entry, the pin) comes first, and cx is adopted last, so an error
 * leaves cx where it was made and no entry half linked
 */
static DictEnt *
dict_insert(const DictKey *k, MemoryContext cx, void *obj, Size size, MemoryContext mcxt)
{
	bool		found;
	Unpin	   *u = mcxt != NULL ? MemoryContextAlloc(mcxt, sizeof(Unpin)) : NULL;
	RelEnts    *r = hash_search(by_rel, &k->rel, HASH_ENTER, &found);
	DictSlot   *s;
	DictEnt    *e;

	if (!found)
		dlist_init(&r->ents);
	e = MemoryContextAllocZero(cx, sizeof(DictEnt));
	e->key = *k;
	e->cx = cx;
	e->obj = obj;
	e->size = size;
	e->used = sift_cache_tick();
	s = hash_search(cache, k, HASH_ENTER, NULL);
	s->ent = e;
	dlist_push_tail(&r->ents, &e->rnode);
	dlist_push_tail(&lru, &e->node);
	cache_bytes += size;
	e->pins = 1;
	sift_cache_adopt_in(cx, cache_cx);
	if (!sift_cache_commit())
	{
		e->pins = 0;
		dict_detach(e, false);
		sift_cache_adopt_in(cx, mcxt != NULL ? mcxt : CurrentMemoryContext);
		if (u != NULL)
			pfree(u);
		return e;
	}
	e->pins = 0;
	if (u != NULL)
		dict_pin_with(e, u, mcxt);
	return e;
}

static void
cache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(DictKey),.entrysize = sizeof(DictSlot)};

	if (cache_cx == NULL)
	{
		cache_cx = sift_cache_create_context("sift cache dictionaries");
		sift_cache_register(&dict_kind);
		sift_syscache_register(RELOID, relcache_changed, (Datum) 0);
	}
	ctl.hcxt = cache_cx;
	cache = hash_create("sift column dictionaries", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	ctl.keysize = sizeof(RelFileLocator);
	ctl.entrysize = sizeof(RelEnts);
	by_rel = hash_create("sift column dictionaries by index", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static void
entry_key(DictKey *k, Relation index, const SiftSegEntry *entry, int col, uint32 unit)
{
	/* the table hashes the bytes of the key, padding included */
	memset(k, 0, sizeof(*k));
	k->rel = index->rd_locator;
	k->gen = entry->gen;
	k->ndocs = entry->ndocs;
	k->header_blk = entry->header_blk;
	k->col = col;
	k->unit = unit;
}

static void
dict_key(DictKey *k, SiftColSegment *seg, int col, uint32 unit)
{
	entry_key(k, seg->index, &seg->entry, col, unit);
}

/* The head of a segment is the entry of leaf -1 */
#define HEAD_COL	(-1)

/*
 * The schema and unit directory of a segment that open checked, found when the header page read again is the one they were made under (the
 * extents, rows and sections are in it, so a segment rewritten in place or a damaged header misses). The pages of the schema and of the
 * directory are not read again.
 */
const SegHead *
sift_cseg_head_find(Relation index, const SiftSegEntry *entry, const SiftSegHeaderData *h, MemoryContext mcxt)
{
	DictKey		k;
	DictEnt    *e;
	const SegHead *hd;

	if (cache == NULL)
		return NULL;
	entry_key(&k, index, entry, HEAD_COL, UINT32_MAX);
	if ((e = dict_find(&k)) == NULL)
		return NULL;
	hd = e->obj;
	if (hd->hdrlen != SEG_HDRLEN(h) || memcmp(hd->hdr, h, hd->hdrlen) != 0)
		return NULL;
	CDICT_STAT(head_hits);
	dict_pin(e, mcxt);
	return hd;
}

/* Room under k for an entry that is about to be added: the entry of k that nobody pins goes (a header that has changed since, or a read that came back), one that is pinned stays and false is given. An entry
 * of a key that is in the table would be linked into the lists twice */
static bool
dict_vacate(const DictKey *k)
{
	DictSlot   *s = hash_search(cache, k, HASH_FIND, NULL);
	DictEnt    *e = s != NULL ? s->ent : NULL;

	if (e == NULL)
		return true;
	if (e->pins > 0)
		return false;
	dict_drop(e);
	return true;
}

/* Keeps obj, made in cx (a child of mcxt: it stays there when the cache has no room), under k, and pins it for mcxt; an entry of k that nobody pins is replaced */
static void
obj_keep(const DictKey *k, MemoryContext cx, void *obj, MemoryContext mcxt)
{
	Size		size = MemoryContextMemAllocated(cx, true);

	if (cache == NULL)
		cache_init();
	if (!dict_vacate(k) || size > CDICT_CACHE_BYTES / 2 || !sift_cache_room(size))
		return;
	(void) dict_insert(k, cx, obj, size, mcxt);
}

void
sift_cseg_head_keep(Relation index, const SiftSegEntry *entry, MemoryContext cx, SegHead *hd, MemoryContext mcxt)
{
	DictKey		k;

	CDICT_STAT(head_loads);
	entry_key(&k, index, entry, HEAD_COL, UINT32_MAX);
	obj_keep(&k, cx, hd, mcxt);
}

/*
 * What a scan keeps of a leaf of a segment whatever few units it reads is the entry of the leaf at a unit number past the last unit: the zone arrays (min, max, sums,
 * counts, flags, filters of every unit) at UINT32_MAX - 1, the small-set summaries of the units (sets.c) at UINT32_MAX - 3, the bisect table at UINT32_MAX - 2. They are found without the header: a scan has
 * opened the segment, whose head was checked against it.
 */
#define ZONES_UNIT	(UINT32_MAX - 1)
#define BISECT_UNIT	(UINT32_MAX - 2)
#define SETS_UNIT	(UINT32_MAX - 3)
#define PTS_UNIT	(UINT32_MAX - 4)
#define GORDH_UNIT	(UINT32_MAX - 5)
#define SLOTS_UNIT	(UINT32_MAX - 6)

static void *
leaf_find(SiftColSegment *seg, int col, uint32 unit)
{
	DictKey		k;
	DictEnt    *e;

	if (cache == NULL)
		return NULL;
	dict_key(&k, seg, col, unit);
	if ((e = dict_find(&k)) == NULL)
		return NULL;
	dict_pin(e, seg->mcxt);
	return e->obj;
}

static void
leaf_keep(SiftColSegment *seg, int col, uint32 unit, MemoryContext cx, void *obj)
{
	DictKey		k;

	dict_key(&k, seg, col, unit);
	obj_keep(&k, cx, obj, seg->mcxt);
}

ZoneArrays *
sift_cseg_zones_find(SiftColSegment *seg, int col)
{
	ZoneArrays *z = leaf_find(seg, col, ZONES_UNIT);

	if (z != NULL)
		CDICT_STAT(zone_hits);
	return z;
}

void
sift_cseg_zones_keep(SiftColSegment *seg, int col, MemoryContext cx, ZoneArrays *z)
{
	CDICT_STAT(zone_loads);
	leaf_keep(seg, col, ZONES_UNIT, cx, z);
}

SegPts *
sift_cseg_pts_find(SiftColSegment *seg)
{
	return leaf_find(seg, HEAD_COL, PTS_UNIT);
}

void
sift_cseg_pts_keep(SiftColSegment *seg, MemoryContext cx, SegPts *p)
{
	leaf_keep(seg, HEAD_COL, PTS_UNIT, cx, p);
}

SegGOrdHead *
sift_cseg_gordh_find(SiftColSegment *seg, int col)
{
	return leaf_find(seg, col, GORDH_UNIT);
}

void
sift_cseg_gordh_keep(SiftColSegment *seg, int col, MemoryContext cx, SegGOrdHead *h)
{
	leaf_keep(seg, col, GORDH_UNIT, cx, h);
}

/* The header's entry holds bytes more than it was kept with (they were allocated in its context since): resync cachebudget and enforce the budget */
void
sift_cseg_gordh_grew(SiftColSegment *seg, int col, Size bytes)
{
	DictKey		k;
	DictSlot   *s;

	if (cache == NULL)
		return;
	dict_key(&k, seg, col, GORDH_UNIT);
	if ((s = hash_search(cache, &k, HASH_FIND, NULL)) != NULL)
	{
		DictEnt    *e = s->ent;

		e->size += bytes;
		cache_bytes += bytes;
		sift_cache_resync_context(e->cx);
		if (e->size > CDICT_CACHE_BYTES / 2 || !sift_cache_commit())
			dict_detach(e, true);
	}
}

void *
sift_cseg_sets_find(SiftColSegment *seg, int col)
{
	return leaf_find(seg, col, SETS_UNIT);
}

void
sift_cseg_sets_keep(SiftColSegment *seg, int col, MemoryContext cx, void *sets)
{
	leaf_keep(seg, col, SETS_UNIT, cx, sets);
}

/*
 * How many tests the backend made of a dictionary it searched in the stream, over all its queries: a dictionary asked often is parsed and kept (the
 * parse costs about as much as DICT_PARSE_AFTER searches of the stream, and the cache then answers an equality in a hash probe). The counters of
 * 1,024 dictionaries are kept; the table is emptied when it is full.
 */
#define DICT_ASKS_KEPT	1024

typedef struct AskEnt
{
	DictKey		key;
	uint32		asks;
	uint64		spent;			/* instructions the checks of strings found by the hash of a dictionary in the stream cost (sift_cseg_dict_spend) */
	bool		nokeep;			/* the parsed dictionary did not fit the cache: parsing it again for every query would cost more than all the searches of the stream */
} AskEnt;

static AskEnt *
ask_ent(SiftColSegment *seg, int col)
{
	DictKey		k;
	AskEnt	   *e;
	bool		found;

	if (asks == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(DictKey),.entrysize = sizeof(AskEnt)};

		if (cache == NULL)
			cache_init();
		ctl.hcxt = cache_cx;
		asks = hash_create("sift column dictionary asks", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	else if (hash_get_num_entries(asks) >= DICT_ASKS_KEPT)
	{
		hash_destroy(asks);
		asks = NULL;
		return ask_ent(seg, col);
	}
	dict_key(&k, seg, col, UINT32_MAX);
	e = hash_search(asks, &k, HASH_ENTER, &found);
	if (!found)
	{
		e->asks = 0;
		e->spent = 0;
		e->nokeep = false;
	}
	return e;
}

uint32
sift_cseg_dict_asked(SiftColSegment *seg, int col)
{
	return ++ask_ent(seg, col)->asks;
}

uint64
sift_cseg_dict_spent(SiftColSegment *seg, int col, uint64 add)
{
	AskEnt	   *e = ask_ent(seg, col);

	e->spent += add;
	return e->spent;
}

bool
sift_cseg_dict_nokeep(SiftColSegment *seg, int col)
{
	return ask_ent(seg, col)->nokeep;
}

Size
sift_cdict_cache_budget(void)
{
	if (!sift_cache_budget_explicit() && sift_backend_cache_kb > 0)
		return Max(CDICT_CACHE_BYTES, sift_shm_pool_bytes(SIFT_SHM_COL_DICT));
	return CDICT_CACHE_BYTES;
}

Size
sift_cdict_parsed_bytes(Size nbytes, uint32 n)
{
	return nbytes + (Size) n * (sizeof(uint32) + CDICT_SLOT_BYTES);
}

void
sift_cseg_dict_heavy(SiftColSegment *seg, int col, uint64 spent)
{
	AskEnt	   *e = ask_ent(seg, col);

	e->asks = Max(e->asks, DICT_PARSE_AFTER);
	e->spent = Max(e->spent, spent);
}

static void
dict_cached_built(SiftCDict *d, void *arg)
{
	DictEnt    *e = arg;

	if (e->share_pending)
	{
		(void) sift_dictshm_write(&e->key, d);
		e->share_pending = false;
	}
	if (!e->stale)
	{
		Size		now = MemoryContextMemAllocated(e->cx, true);

		if (now > e->size)
		{
			cache_bytes += now - e->size;
			e->size = now;
		}
		sift_cache_resync_context(e->cx);
		if (e->size > CDICT_CACHE_BYTES / 2 || !sift_cache_commit())
			dict_detach(e, true);
	}
}

/* Keeps d, made in cx (a child of the scan's context), under k as the cache has room for it, and pins it for the scan */
static SiftCDict *
dict_keep(SiftColSegment *seg, int col, const DictKey *k, MemoryContext cx, SiftCDict *d, bool share_pending)
{
	Size		size = MemoryContextMemAllocated(cx, true) + (Size) d->n * CDICT_SLOT_BYTES;
	DictEnt    *e;

	if (size > CDICT_CACHE_BYTES / 2 || !sift_cache_room(size))
	{
		if (!share_pending)
			ask_ent(seg, col)->nokeep = true;
		return d;
	}
	e = dict_insert(k, cx, d, size, seg->mcxt);
	if (e->stale)
		return d;
	e->share_pending = share_pending;
	if (d->slots == NULL || d->sorted == NULL)
	{
		d->built_arg = e;
		d->built = dict_cached_built;
	}
	return d;
}

/* The hash table or the sorted order of a dictionary read in place has just been made: the backends that read it next find them in the ring (a record that has them already is left alone) */
static void
dict_built(SiftCDict *d, void *arg)
{
	sift_dictshm_write(arg, d);
}

/* d, read in place from a record that lacks its lookup structures, shares them when it makes them */
static SiftCDict *
dict_hook(SiftCDict *d, const DictKey *k)
{
	if (d != NULL && (d->slots == NULL || d->sorted == NULL))
	{
		d->built_arg = MemoryContextAlloc(d->mcxt, sizeof(*k));
		memcpy(d->built_arg, k, sizeof(*k));
		d->built = dict_built;
	}
	return d;
}

static SiftCDict *
dict_shared(SiftCDict *d, const DictKey *k)
{
	if (d != NULL)
	{
		CDICT_STAT(hits);
		sift_stat_add(SIFT_STAT_DICT_SHARED_HITS, 1);
	}
	return dict_hook(d, k);
}

static MemoryContext
dict_cx(SiftColSegment *seg)
{
	return AllocSetContextCreate(seg->mcxt, "sift cache segment dictionary", ALLOCSET_SMALL_SIZES);
}

static SiftCDict *
dict_lookup(SiftColSegment *seg, const DictKey *k)
{
	DictEnt    *e = dict_find(k);

	if (e == NULL)
		return dict_shared(sift_dictshm_read(k, seg->mcxt), k);
	if (e->share_pending && e->pins == 0)
	{
		SiftDictShmWrite result = sift_dictshm_write(k, e->obj);
		SiftCDict  *shared;

		if (result == SIFT_DICTSHM_KEPT && (shared = sift_dictshm_read(k, seg->mcxt)) != NULL)
		{
			dict_drop(e);
			return dict_hook(shared, k);
		}
		e->share_pending = result != SIFT_DICTSHM_SKIPPED;
	}
	CDICT_STAT(hits);
	dict_pin(e, seg->mcxt);
	return e->obj;
}

SiftCDict *
sift_cseg_dict_peek(SiftColSegment *seg, int col)
{
	DictKey		k;

	dict_key(&k, seg, col, UINT32_MAX);
	return dict_lookup(seg, &k);
}

SiftCDict *
sift_cseg_dict_cached(SiftColSegment *seg, int col, SiftCDictLoad load)
{
	DictKey		k;
	MemoryContext cx;
	SiftCDict  *d,
			   *shared;
	SiftDictShmWrite result;

	dict_key(&k, seg, col, UINT32_MAX);
	if ((d = dict_lookup(seg, &k)) != NULL)
		return d;
	if (cache == NULL)
		cache_init();
	cx = dict_cx(seg);
	d = load(seg, col, cx);
	CDICT_STAT(loads);
	result = sift_dictshm_write(&k, d);
	if (result == SIFT_DICTSHM_KEPT && (shared = sift_dictshm_read(&k, seg->mcxt)) != NULL)
	{
		MemoryContextDelete(cx);
		return dict_hook(shared, &k);
	}
	return dict_keep(seg, col, &k, cx, d, result != SIFT_DICTSHM_SKIPPED);
}

SiftCBisect *
sift_cseg_bisect_find(SiftColSegment *seg, int col)
{
	return leaf_find(seg, col, BISECT_UNIT);
}

SiftCBisect *
sift_cseg_bisect(SiftColSegment *seg, int col)
{
	SiftCBisect *b = sift_cseg_bisect_find(seg, col);
	MemoryContext cx;

	if (b != NULL)
		return b;
	cx = AllocSetContextCreate(seg->mcxt, "sift cache segment bisection", ALLOCSET_SMALL_SIZES);
	b = MemoryContextAllocZero(cx, sizeof(SiftCBisect));
	leaf_keep(seg, col, BISECT_UNIT, cx, b);
	return b;
}

SiftCBisectSlots *
sift_cseg_bisect_slots(SiftColSegment *seg, int col, uint32 n)
{
	SiftCBisectSlots *t = leaf_find(seg, col, SLOTS_UNIT);
	MemoryContext cx;
	uint32		slots = 256;

	if (t != NULL)
		return t;
	while (slots < BISECT_SLOTS_MAX && slots < n / 4)
		slots *= 2;
	cx = AllocSetContextCreate(seg->mcxt, "sift cache segment bisection slots", ALLOCSET_SMALL_SIZES);
	t = MemoryContextAllocZero(cx, offsetof(SiftCBisectSlots, slot) + (Size) slots * sizeof(BisectSlot));
	t->mask = slots - 1;
	leaf_keep(seg, col, SLOTS_UNIT, cx, t);
	return t;
}

const SiftCLens *
sift_cseg_lens_find(SiftColSegment *seg, uint32 unit, int col, MemoryContext arena)
{
	DictKey		k;
	DictEnt    *e;

	if (cache == NULL)
		return NULL;
	dict_key(&k, seg, col, unit);
	if ((e = dict_find(&k)) == NULL)
		return NULL;
	CDICT_STAT(hits);
	dict_pin(e, arena);
	return e->obj;
}

void
sift_cseg_lens_keep(SiftColSegment *seg, uint32 unit, int col, uint32 n, const uint32 *counts, uint32 nelems)
{
	DictKey		k;
	MemoryContext cx;
	SiftCLens  *l;
	uint16	   *kept;
	Size		size = sizeof(SiftCLens) + (Size) n * sizeof(uint16);

	if (cache == NULL)
		cache_init();
	dict_key(&k, seg, col, unit);
	if (size > CDICT_CACHE_BYTES / 2 || !sift_cache_room(size) || !dict_vacate(&k))
		return;
	for (uint32 i = 0; i < n; i++)
		if (counts[i] > PG_UINT16_MAX)
			return;
	cx = AllocSetContextCreate(CurrentMemoryContext, "sift cache segment lengths", ALLOCSET_SMALL_SIZES);
	l = MemoryContextAlloc(cx, size);
	kept = (uint16 *) (l + 1);
	for (uint32 i = 0; i < n; i++)
		kept[i] = (uint16) counts[i];
	l->counts = kept;
	l->nelems = nelems;
	CDICT_STAT(loads);
	(void) dict_insert(&k, cx, l, size, NULL);
}
