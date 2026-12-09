/*
 * col/f2/locate.c - the lookups of rows by address over the part pins (col/f2/gbuf/gbuf.h): the parts of a manifest by the envelope of their addresses, the granules of a part by theirs, and the
 * granule of an address.
 *
 * check-memory: allow-allocs every array follows the parts of one manifest or the granules of one part, and the cache around them is bounded by its budget
 */
#include "postgres.h"

#include "core/damage.h"

#include "access/parallel.h"
#include "access/xlog.h"
#include "catalog/pg_class_d.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/cache.h"
#include "col/f2/gbuf/int.h"
#include "col/f2/slab_view.h"
#include "col/f2/tid/dir.h"
#include "col/f2/tid/hash.h"
#include "col/f2/l0/stage.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "table/f2/gcache.h"

/*
 * Intervals [min, max] kept sorted by min with the greatest max of each subtree in a complete binary tree over them (leaf i is node leaves + i, a node holds the greater of its two): the
 * intervals that meet [lo, hi] are those of the first `first` ones (min <= hi) whose subtree holds a max of lo or more, found by a walk that leaves every other subtree unvisited, whatever
 * the intervals before are (one that spans every address does not make the walk linear).
 */
typedef struct IntervalTree
{
	uint32		leaves;			/* a power of two, at least n */
	uint64	   *max;			/* [2 * leaves] */
} IntervalTree;

static IntervalTree
tree_build(MemoryContext cx, const uint64 *maxes, int n)
{
	IntervalTree t = {.leaves = pg_nextpower2_32(Max(n, 1))};
	t.max = MemoryContextAllocZero(cx, 2 * (size_t) t.leaves * sizeof(uint64));
	for (int i = 0; i < n; i++)
		t.max[t.leaves + i] = maxes[i];
	for (uint32 v = t.leaves - 1; v >= 1; v--)
		t.max[v] = Max(t.max[2 * v], t.max[2 * v + 1]);
	return t;
}

typedef struct TreeWalk
{
	uint32		node;
	uint32		from;
	uint32		to;
} TreeWalk;

/* Calls hit(i, arg) for the intervals i < first whose max is lo or more, the last first; hit returns true to stop; true when it did */
static bool
tree_walk(const IntervalTree *t, int first, uint64 lo, bool (*hit) (int i, void *arg), void *arg)
{
	TreeWalk	stack[64];
	int			sp = 0;
	if (first <= 0 || t->max[1] < lo)
		return false;
	stack[sp++] = (TreeWalk) {1, 0, t->leaves};
	while (sp > 0)
	{
		TreeWalk	w = stack[--sp];
		uint32		mid = (w.from + w.to) / 2;

		if ((int) w.from >= first || t->max[w.node] < lo)
			continue;
		if (w.node >= t->leaves)
		{
			if (hit((int) (w.node - t->leaves), arg))
				return true;
			continue;
		}
		stack[sp++] = (TreeWalk) {2 * w.node, w.from, mid};
		stack[sp++] = (TreeWalk) {2 * w.node + 1, mid, w.to};
	}
	return false;
}

/* ---- the granules of a part by address ---- */

typedef struct GranSlot
{
	uint64		tid_min;
	uint64		tid_max;
	uint32		gid;
} GranSlot;

typedef struct SiftGranIntervalIdx
{
	int			n;
	GranSlot   *slots;			/* ascending by tid_min */
	IntervalTree tree;
} SiftGranIntervalIdx;

#define GRAN_INDEX_MIN_GRANULES	16
#define GRAN_DIR_CANDIDATES		4

static int
gran_slot_cmp(const void *a, const void *b)
{
	const GranSlot *x = a,
			   *y = b;

	return x->tid_min != y->tid_min ? (x->tid_min > y->tid_min) - (x->tid_min < y->tid_min) : (x->gid > y->gid) - (x->gid < y->gid);
}

static SiftGranIntervalIdx *
gran_index(SiftF2PartPin *pin)
{
	if (pin->gidx == NULL)
	{
		uint32		ng = pin->part->hdr.ngranules;
		SiftGranIntervalIdx *ix = MemoryContextAlloc(pin->cx, sizeof(SiftGranIntervalIdx));
		uint64	   *maxes = palloc(ng * sizeof(uint64));
		ix->n = (int) ng;
		ix->slots = MemoryContextAlloc(pin->cx, ng * sizeof(GranSlot));
		for (uint32 g = 0; g < ng; g++)
			ix->slots[g] = (GranSlot) {pin->gdir[g].tid_min, pin->gdir[g].tid_max, g};
		qsort(ix->slots, ng, sizeof(GranSlot), gran_slot_cmp);
		for (uint32 g = 0; g < ng; g++)
			maxes[g] = ix->slots[g].tid_max;
		ix->tree = tree_build(pin->cx, maxes, (int) ng);
		pfree(maxes);
		pin->gidx = ix;
		if (!pin->uncached)
		{
			sift_cache_resync_context(pin->cx);
			if (!sift_cache_commit())
				sift_f2_pin_uncache(pin);
		}
	}
	return pin->gidx;
}

typedef struct GranHits
{
	const SiftGranIntervalIdx *ix;
	uint32	   *gids;
	int			n;
} GranHits;

static bool
gran_hit(int i, void *arg)
{
	GranHits   *h = arg;
	h->gids[h->n++] = h->ix->slots[i].gid;
	return false;
}

static int
gid_cmp(const void *a, const void *b)
{
	uint32		x = *(const uint32 *) a,
				y = *(const uint32 *) b;

	return (x > y) - (x < y);
}

/* The granules of the part that may hold an address of [lo, hi], ascending: *gids is a palloc'd array of them (NULL for none). The directory of the part (f2_tid_dir.h) tells those of one
 * address when it has one, and is made for a lookup that the envelopes leave to more than GRAN_DIR_CANDIDATES granules */
static int
part_granules(Relation rel, SiftF2PartPin *pin, uint64 lo, uint64 hi, uint32 **gids)
{
	const SiftGranIntervalIdx *ix = gran_index(pin);
	int			first = 0,
				last = ix->n;
	GranHits	h = {ix, NULL, 0};
	int			n;
	if (lo == hi && sift_f2_tid_dir_granules(rel, pin, lo, false, gids, &n))
		return n;
	while (first < last)
	{
		int			mid = first + (last - first) / 2;
		if (ix->slots[mid].tid_min <= hi)
			first = mid + 1;
		else
			last = mid;
	}
	h.gids = palloc(Max(first, 1) * sizeof(uint32));
	(void) tree_walk(&ix->tree, first, lo, gran_hit, &h);
	if (lo == hi && h.n > GRAN_DIR_CANDIDATES && sift_f2_tid_dir_granules(rel, pin, lo, true, gids, &n))
	{
		pfree(h.gids);
		return n;
	}
	qsort(h.gids, h.n, sizeof(uint32), gid_cmp);
	*gids = h.gids;
	return h.n;
}

/* ---- the parts of a manifest by address ---- */

/* The envelope of the addresses of a part (SiftPartDesc.tid_min, tid_max) */
typedef struct TidSlot
{
	uint64		tid_min;
	uint64		tid_max;
	int32		partition;
	int32		part;
} TidSlot;

typedef struct SlabEnv
{
	BlockNumber head;
	BlockNumber l0_head;
	uint64		appends;
	SiftChainStamp stamp;
	uint64		tid_min;
	uint64		tid_max;
	bool		l0_known;
	bool		known;
} SlabEnv;

/* The parts of the manifest of one version, by address; made when a lookup meets the version first and kept (one for each relation file of the backend) until another version comes */
typedef struct TidIndex
{
	RelFileLocator locator;		/* first: the hash key */
	Oid			relid;
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the index is made */
	uint64		manifest_version;
	uint64		tick;			/* sift_cache_tick() of its last use */
	int			visits;			/* the lookups that walk it now: it is neither evicted nor rebuilt under them */
	MemoryContext cx;			/* what the index holds */
	int			n;
	TidSlot    *slots;			/* the parts with an envelope, ascending by tid_min */
	IntervalTree tree;
	int			nloose;
	TidSlot    *loose;			/* the parts without one: every address may be in them */
	SlabEnv    *slabs;			/* [v->npartitions] cached TID envelopes of un-flushed slabs, lazily filled */
	dlist_node	lru_node;		/* in tid_lru, the one used longest ago first */
	dlist_node	rel_node;		/* in the list of its relation */
} TidIndex;

#define TID_INDEX_MAX	64

static struct
{
	HTAB	   *by_locator;
	HTAB	   *by_rel;
	MemoryContext cx;
	dlist_head	lru;
} tids;

static int
slot_cmp(const void *a, const void *b)
{
	const TidSlot *x = a,
			   *y = b;

	return x->tid_min != y->tid_min ? (x->tid_min > y->tid_min) - (x->tid_min < y->tid_min) : (x->tid_max > y->tid_max) - (x->tid_max < y->tid_max);
}

/* The index goes: it is on no list of a walk that is under way */
static void
tid_index_free(TidIndex *ix)
{
	RelFileLocator locator = ix->locator;
	dlist_delete(&ix->lru_node);
	sift_cache_delete_context(ix->cx);
	hash_search(tids.by_locator, &locator, HASH_REMOVE, NULL);
}

static void
tid_index_drop(TidIndex *ix)
{
	rel_list_unlink(tids.by_rel, ix->relid, &ix->rel_node);
	tid_index_free(ix);
}

static TidIndex *
tid_index_victim(bool force)
{
	dlist_iter	it;
	if (tids.by_locator == NULL)
		return NULL;
	dlist_foreach(it, &tids.lru)
	{
		TidIndex   *ix = dlist_container(TidIndex, lru_node, it.cur);
		if (ix->visits > 0)
			continue;
		if (!force
#ifdef SIFT_TESTING
			&& !sift_cache_stress
#endif
			&& !dlist_has_next(&tids.lru, &ix->lru_node) &&
			sift_cache_used_in_xact(ix->tick) &&
			MemoryContextMemAllocated(ix->cx, true) <= sift_cache_limit_bytes() / 4)
			return NULL;
		return ix;
	}
	return NULL;
}

static uint64
tid_index_oldest(void *ctx pg_attribute_unused())
{
	TidIndex   *victim = tid_index_victim(false);
	return victim != NULL ? victim->tick : UINT64_MAX;
}

static bool
tid_index_evict_one(void *ctx pg_attribute_unused())
{
	TidIndex   *victim = tid_index_victim(false);
	if (victim == NULL)
		return false;
	tid_index_drop(victim);
	return true;
}

static const SiftCacheKind tid_index_kind = {"f2_tid_indexes", tid_index_oldest, tid_index_evict_one, NULL};

void
f2_locate_invalidate(Oid relid)
{
	dlist_head	mine;
	dlist_mutable_iter it;
	if (tids.by_locator == NULL)
		return;
	if (!OidIsValid(relid))
	{
		dlist_iter	in_use;
		sift_cache_kind_evict_all(&tid_index_kind);
		dlist_foreach(in_use, &tids.lru)
			dlist_container(TidIndex, lru_node, in_use.cur)->manifest_version = UINT64_MAX;
		return;
	}
	rel_list_detach(tids.by_rel, relid, &mine);
	dlist_foreach_modify(it, &mine)
	{
		TidIndex   *ix = dlist_container(TidIndex, rel_node, it.cur);
		if (ix->visits == 0)
			tid_index_free(ix);
		else
		{
			ix->manifest_version = UINT64_MAX;
			rel_list_link(tids.by_rel, ix->relid, ix->relhash, &ix->rel_node);
		}
	}
}

/* The index of a relation file whose generations start again must not be taken for one of the new rows: a visit that reads it keeps it, but no later lookup finds it */
void
f2_locate_forget(const RelFileLocator *locator)
{
	TidIndex   *ix = tids.by_locator != NULL ? hash_search(tids.by_locator, locator, HASH_FIND, NULL) : NULL;
	if (ix == NULL)
		return;
	if (ix->visits > 0)
		ix->manifest_version = UINT64_MAX;
	else
		tid_index_drop(ix);
}

void
f2_locate_invalidate_hits(uint32 hashvalue)
{
	if (tids.by_locator == NULL)
		return;
	foreach_oid(relid, rel_lists_hits(tids.by_rel, hashvalue))
		f2_locate_invalidate(relid);
}

static TidIndex
tid_index_build(const SiftPlanSnapshot *v, MemoryContext parent)
{
	TidIndex	ix = {.locator = v->locator,.manifest_version = v->manifest_version,.cx = sift_mem_allocset_create(CurrentMemoryContext, "sift cache f2 tid index")};
	int			total = 0;
	uint64	   *maxes;
	for (int i = 0; i < v->npartitions; i++)
		total += v->partlists[i].nparts;
	ix.slots = MemoryContextAlloc(ix.cx, sizeof(TidSlot) * Max(total, 1));
	ix.loose = MemoryContextAlloc(ix.cx, sizeof(TidSlot) * Max(total, 1));
	for (int i = 0; i < v->npartitions; i++)
	{
		CHECK_FOR_INTERRUPTS();
		for (int j = 0; j < v->partlists[i].nparts; j++)
		{
			const SiftPartDesc *d = &v->partlists[i].parts[j];
			TidSlot		slot = {.tid_min = d->tid_min,.tid_max = d->tid_max,.partition = i,.part = j};
			if (d->tid_max != 0)
				ix.slots[ix.n++] = slot;
			else
				ix.loose[ix.nloose++] = slot;
		}
	}
	qsort(ix.slots, ix.n, sizeof(TidSlot), slot_cmp);
	maxes = palloc(Max(ix.n, 1) * sizeof(uint64));
	for (int k = 0; k < ix.n; k++)
		maxes[k] = ix.slots[k].tid_max;
	ix.tree = tree_build(ix.cx, maxes, ix.n);
	pfree(maxes);
	sift_cache_adopt_in(ix.cx, parent);
	return ix;
}

static void
tid_visit_done(void *arg)
{
	((TidIndex *) arg)->visits--;
}

/* The index read by a lookup until the context of its visit goes */
static TidIndex *
tid_visit(TidIndex *ix, MemoryContext visit)
{
	MemoryContextCallback *done = MemoryContextAlloc(visit, sizeof(MemoryContextCallback));

	*done = (MemoryContextCallback) {tid_visit_done, ix, NULL};
	MemoryContextRegisterResetCallback(visit, done);
	ix->visits++;
	return ix;
}

static TidIndex *
tid_index_private(const SiftPlanSnapshot *v, MemoryContext mcxt)
{
	TidIndex   *own = MemoryContextAlloc(mcxt, sizeof(TidIndex));

	*own = tid_index_build(v, mcxt);
	return own;
}

/* The index of the version of the manifest the view has, read by the visit of mcxt and kept for the next lookup; one of a view that lists micro-slabs, or of a version another visit's index of the file is not, is made for the lookup, in mcxt */
static TidIndex *
tid_index_of(Relation rel, const SiftPlanSnapshot *v, MemoryContext mcxt)
{
	TidIndex   *e;
	TidIndex	built;
	if (tids.by_locator == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(TidIndex),.hcxt = sift_cache_create_context("sift cache f2 tid indexes")};
		tids.cx = ctl.hcxt;
		tids.by_locator = hash_create("sift cache f2 tid indexes", TID_INDEX_MAX, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		tids.by_rel = rel_lists_create("sift cache f2 tid indexes by relation", tids.cx);
		dlist_init(&tids.lru);
		sift_cache_register(&tid_index_kind);
		f2_gbuf_register_invalidation();
	}
	if (v->slabs_in_memory || sift_cache_limit_bytes() == 0)
		return tid_index_private(v, mcxt);
	e = hash_search(tids.by_locator, &v->locator, HASH_FIND, NULL);
	if (e != NULL && e->manifest_version == v->manifest_version)
	{
		e->tick = sift_cache_tick();
		dlist_move_tail(&tids.lru, &e->lru_node);
		return tid_visit(e, mcxt);
	}
	if (e != NULL && e->visits > 0)
		return tid_index_private(v, mcxt);
	if (e != NULL)
		tid_index_drop(e);
	built = tid_index_build(v, CurrentMemoryContext);
	if (MemoryContextMemAllocated(built.cx, true) > sift_cache_limit_bytes() || !sift_cache_room(MemoryContextMemAllocated(built.cx, true)))
	{
		TidIndex   *own = MemoryContextAlloc(mcxt, sizeof(TidIndex));
		sift_cache_adopt_in(built.cx, mcxt);
		*own = built;
		return own;
	}
	sift_cache_adopt_in(built.cx, tids.cx);
	built.relid = RelationGetRelid(rel);
	built.relhash = sift_f2_rel_hash(rel);
	built.tick = sift_cache_tick();
	while (hash_get_num_entries(tids.by_locator) >= sift_limit(tid_index_max, TID_INDEX_MAX) && tid_index_evict_one(NULL))
		;
	e = hash_search(tids.by_locator, &v->locator, HASH_ENTER, NULL);
	*e = built;
	dlist_push_tail(&tids.lru, &e->lru_node);
	rel_list_link(tids.by_rel, e->relid, e->relhash, &e->rel_node);
	if (!sift_cache_commit())
	{
		TidIndex   *own = MemoryContextAlloc(mcxt, sizeof(TidIndex));

		*own = *e;
		own->cx = e->cx;
		dlist_delete(&e->lru_node);
		rel_list_unlink(tids.by_rel, e->relid, &e->rel_node);
		hash_search(tids.by_locator, &v->locator, HASH_REMOVE, NULL);
		sift_cache_adopt_in(own->cx, mcxt);
		return own;
	}
	return tid_visit(e, mcxt);
}

typedef bool (*TidSlotVisit) (const TidSlot *slot, void *arg);

typedef struct SlotWalk
{
	const TidIndex *ix;
	TidSlotVisit visit;
	void	   *arg;
} SlotWalk;

static bool
slot_hit(int i, void *arg)
{
	SlotWalk   *w = arg;
	return w->visit(&w->ix->slots[i], w->arg);
}

/* Calls visit for the parts that may hold an address of [lo, hi], the latest by tid_min first: by the envelope of each, in O(log parts + the parts that overlap), and the parts without an envelope; visit returns true to stop */
static void
tid_index_visit(const TidIndex *ix, uint64 lo, uint64 hi, TidSlotVisit visit, void *arg)
{
	int			first = 0,
				last = ix->n;
	SlotWalk	w = {ix, visit, arg};
	while (first < last)
	{
		int			mid = first + (last - first) / 2;

		if (ix->slots[mid].tid_min <= hi)
			first = mid + 1;
		else
			last = mid;
	}
	if (tree_walk(&ix->tree, first, lo, slot_hit, &w))
		return;
	for (int k = 0; k < ix->nloose; k++)
		if (visit(&ix->loose[k], arg))
			return;
}

/* ---- the manifest ---- */

/* The view of a scan: the slabs of the partitions are read where they are, as parts made in memory (col/f2/slab_view.h), so that a reader writes nothing and takes no lock of a partition */
static const SiftPlanSnapshot *
view_with_slabs(Relation rel, SiftF2Store *store, SiftPlanPartMatch match, void *arg, bool load_cddir, MemoryContext mcxt)
{
	MemoryContext caller = MemoryContextSwitchTo(mcxt);
	const SiftPlanSnapshot *snap = sift_f2_slab_view(rel, store, sift_plan_hydrated_get_matching(rel, mcxt, load_cddir, match, arg), mcxt);

	MemoryContextSwitchTo(caller);
	return snap;
}
const SiftPlanSnapshot *sift_f2_view_matching(Relation rel, SiftF2Store *store, SiftPlanPartMatch match, void *arg, bool load_cddir, MemoryContext mcxt)
{
	if (sift_stage_has_pending(rel))
		sift_stage_flush(rel);
	return view_with_slabs(rel, store, match, arg, load_cddir, mcxt);
}
const SiftPlanSnapshot *sift_f2_view(Relation rel, SiftF2Store *store, MemoryContext mcxt) { return sift_f2_view_matching(rel, store, NULL, NULL, true, mcxt); }

typedef struct VisitPart
{
	Relation	rel;
	SiftF2Store *store;
	const SiftPlanSnapshot *view;
	uint64		lo;
	uint64		hi;
	bool		one_block;
	SiftF2GranuleLoader load;
	SiftF2GranuleVisit cb;
	void	   *arg;
	SiftF2PackedHit packed;		/* offered the rows of a part with a row pack before its granules are visited; NULL: none is */
	void	   *packed_arg;
	bool		packed_taken;
} VisitPart;

/* Whether the visit of the granule stops */
static bool
visit_granule(const VisitPart *vp, SiftF2PartPin *pin, const SiftPartitionEntry *entry, uint32 g)
{
	const SiftGranuleDesc *gd = &pin->gdir[g];
	SiftF2GranuleBuf *gb;
	bool		stop;

	if (vp->load == NULL || gd->tid_max < vp->lo || gd->tid_min > vp->hi || (vp->one_block && (sift_f2_pin_tidx(vp->rel, pin)[g].blk_bloom & sift_tid_block_bit(vp->lo)) == 0))
		return false;
	gb = vp->load(vp->rel, vp->store, pin, g);
	stop = vp->cb(gb, entry, vp->arg);
	sift_f2_gbuf_unref(gb);
	return stop;
}

/* The granules the address hash of the part names for the address, ascending (n of them); a part with a row pack first offers the rows to the caller's hit, which stops the visit when it takes one */
static int
hashed_granules(VisitPart *vp, SiftF2PartPin *pin, const SiftPartitionEntry *entry, uint32 **gids)
{
	SiftTidHashHit *hits;
	int			nhits = sift_tid_hash_find(vp->rel, pin->part, pin->desc.nrows, vp->lo, &pin->tid_hash, &hits),
				n = 0;

	for (int i = 0; i < nhits; i++)
	{
		const SiftTidHashHit *h = &hits[i];
		const bool	has_row = h->row_idx != SIFT_TID_HASH_NO_ROW;

		if (h->granule_id >= pin->part->hdr.ngranules || (!has_row && (pin->desc.ext_flags & SIFT_PART_EXT_ROW_PACK)) ||
			(has_row && (h->row_idx < pin->gdir[h->granule_id].row_base || h->row_idx - pin->gdir[h->granule_id].row_base >= pin->gdir[h->granule_id].nrows)))
			SIFT_DAMAGE_DATA(vp->rel, errmsg("sift: an address hash entry names a row outside its granule"));
	}
	vp->packed_taken = vp->packed != NULL && (pin->desc.ext_flags & SIFT_PART_EXT_ROW_PACK) && vp->packed(pin, entry, hits, nhits, vp->packed_arg);
	*gids = palloc(Max(nhits, 1) * sizeof(uint32));
	for (int i = 0; i < nhits; i++)
		if (n == 0 || (*gids)[n - 1] != hits[i].granule_id)
			(*gids)[n++] = hits[i].granule_id;
	pfree(hits);
	return n;
}

enum
{
	POINT_NO_GRANULE = -1,
	POINT_MULTIPLE_GRANULES = -2
};

static int
point_granule(Relation rel, SiftF2PartPin *pin, uint64 tid)
{
	const uint64 bit = sift_tid_block_bit(tid);
	int			sole = POINT_NO_GRANULE;

	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		const SiftTidIndexEntry *t = &sift_f2_pin_tidx(rel, pin)[g];

		if (tid < t->tid_min || tid > t->tid_max || (t->blk_bloom & bit) == 0)
			continue;
		if (sole != POINT_NO_GRANULE)
			return POINT_MULTIPLE_GRANULES;
		sole = (int) g;
	}
	return sole;
}

static bool
visit_desc(VisitPart *vp, const SiftPartitionEntry *entry, const SiftPartDesc *desc)
{
	bool		packed = vp->packed != NULL && (desc->ext_flags & SIFT_PART_EXT_ROW_PACK) != 0;
	SiftF2PartPin *pin;
	bool		stop = false;

	if (vp->load == NULL && !packed)
		return false;
	pin = sift_f2_pin_open(vp->rel, vp->store, desc, (uint32) entry->part_id);
	PG_TRY();
	{
		uint32		ng = pin->part->hdr.ngranules;
		bool		in_part = pin->tid_max >= vp->lo && pin->tid_min <= vp->hi;
		bool		point = vp->lo == vp->hi;
		bool		hashed = point && sift_part_section(pin->part, SEC_TID_HASH) != NULL;
		int			candidate = in_part && point && !packed && ng <= GRAN_INDEX_MIN_GRANULES ?
			point_granule(vp->rel, pin, vp->lo) : POINT_MULTIPLE_GRANULES;
		bool		possible = in_part && candidate != POINT_NO_GRANULE;

		if (candidate >= 0 && (!hashed || (vp->load == sift_f2_gcache_get && sift_f2_gcache_has(vp->rel, vp->store, pin, (uint32) candidate))))
			stop = visit_granule(vp, pin, entry, (uint32) candidate);
		else if (possible && (hashed || (vp->load != NULL && ng > GRAN_INDEX_MIN_GRANULES)))
		{
			uint32	   *gids;
			int			n = hashed ? hashed_granules(vp, pin, entry, &gids) : part_granules(vp->rel, pin, vp->lo, vp->hi, &gids);

			stop = vp->packed_taken;
			for (int k = 0; k < n && !stop; k++)
				stop = visit_granule(vp, pin, entry, gids[k]);
			if (gids != NULL)
				pfree(gids);
		}
		else
			for (uint32 g = 0; possible && g < ng && !stop; g++)
				stop = visit_granule(vp, pin, entry, g);
	}
	PG_FINALLY();
	{
		sift_f2_pin_release(pin);
	}
	PG_END_TRY();
	return stop;
}

static bool
visit_part(const TidSlot *slot, void *arg)
{
	VisitPart *vp = arg;

	return visit_desc(vp, &vp->view->partitions[slot->partition], &vp->view->partlists[slot->partition].parts[slot->part]);
}

struct SiftF2TidScan
{
	Relation rel;
	SiftF2Store *store;
	const SiftPlanSnapshot *view;
	const TidIndex *index;
};

SiftF2TidScan *
sift_f2_tid_scan_open(Relation rel, SiftF2Store *store, MemoryContext cx)
{
	SiftF2TidScan *scan = MemoryContextAllocZero(cx, sizeof(*scan));

	scan->rel = rel;
	scan->store = store;
	scan->view = sift_f2_view(rel, store, cx);
	if (scan->view->slabs_in_memory)
		scan->index = tid_index_of(rel, scan->view, cx);
	return scan;
}

const struct SiftPlanSnapshot *
sift_f2_tid_scan_view(const SiftF2TidScan *scan)
{
	return scan->view;
}

void
sift_f2_tid_scan_visit(const SiftF2TidScan *scan, uint64 lo, uint64 hi, SiftF2GranuleLoader load, SiftF2GranuleVisit cb, void *arg)
{
	MemoryContext pins = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 visit");
	VisitPart vp = {scan->rel, scan->store, scan->view, lo, hi, (lo >> 16) == (hi >> 16), load, cb, arg};

	tid_index_visit(scan->index != NULL ? scan->index : tid_index_of(scan->rel, scan->view, pins), lo, hi, visit_part, &vp);
	MemoryContextDelete(pins);
}

void
sift_f2_visit_granules(Relation rel, SiftF2Store *store, uint64 lo, uint64 hi, SiftF2GranuleVisit cb, void *arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 tid scan");

	sift_f2_tid_scan_visit(sift_f2_tid_scan_open(rel, store, cx), lo, hi, sift_f2_gbuf_load, cb, arg);
	MemoryContextDelete(cx);
}

typedef struct LocateArg
{
	Relation	rel;
	uint64		tid;
	SiftF2Loc  *loc;
	bool		found;
	bool		live_only;
	SiftF2RowAccept accept;
	void	   *accept_arg;
} LocateArg;

/* An index has no versions of its own: after a VACUUM the heap gives an address to a later row, so a part may hold a row of the address that is dead already and a live one after it */
static bool
row_removed(Relation rel, const SiftF2GranuleBuf *gb, int row)
{
	const SiftDvGran *dg = sift_f2_pin_dv_granule(rel, gb->pin, gb->granule_id);
	bool		dead = false;

	if (dg != NULL)
		(void) sift_dv_find(dg, (uint16) row, &dead);
	return dead;
}

/* The first row of the address that is not dead: the rows of the address are the adjacent ones of a granule whose addresses ascend, else those the table of the granule names in order */
static int
live_row_of(SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const LocateArg *a)
{
	for (int row = sift_f2_gbuf_row_of(gb, a->tid); row >= 0; row = sift_f2_gbuf_row_next(gb, a->tid, row))
		if (!row_removed(a->rel, gb, row) && (a->accept == NULL || a->accept(gb, entry, row, a->accept_arg)))
			return row;
	return -1;
}

static bool
locate_cb(SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, void *arg)
{
	LocateArg  *a = arg;
	int			row = a->live_only ? live_row_of(gb, entry, a) : sift_f2_gbuf_row_of(gb, a->tid);

	if (row < 0)
		return false;
	a->loc->entry = *entry;
	a->loc->gb = sift_f2_gbuf_ref(gb);
	a->loc->row = (uint16) row;
	a->found = true;
	return true;
}

bool
sift_f2_locate_published_if(Relation rel, SiftF2Store *store, uint64 tid, SiftF2RowAccept accept, void *arg, SiftF2Loc *loc)
{
	MemoryContext pinned = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 visit");
	LocateArg	a = {.rel = rel,.tid = tid,.loc = loc,.live_only = rel->rd_rel->relkind == RELKIND_INDEX,.accept = accept,.accept_arg = arg};
	const SiftPlanSnapshot *v = sift_plan_cache_get(rel, pinned);
	VisitPart	vp = {rel, store, v, tid, tid, true, sift_f2_gcache_get, locate_cb, &a};

	tid_index_visit(tid_index_of(rel, v, pinned), tid, tid, visit_part, &vp);
	MemoryContextDelete(pinned);
	return a.found;
}

bool
sift_f2_locate_published(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc)
{
	return sift_f2_locate_published_if(rel, store, tid, NULL, NULL, loc);
}

bool
sift_f2_locate_packed(Relation rel, SiftF2Store *store, uint64 tid, SiftF2PackedHit hit, void *arg)
{
	MemoryContext pinned;
	const SiftPlanSnapshot *v;
	VisitPart	vp;

	if (sift_stage_holds_in(rel, tid, tid))
		return false;
	pinned = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 visit");
	v = sift_plan_cache_get(rel, pinned);
	vp = (VisitPart) {.rel = rel,.store = store,.view = v,.lo = tid,.hi = tid,.one_block = true,.packed = hit,.packed_arg = arg};
	tid_index_visit(tid_index_of(rel, v, pinned), tid, tid, visit_part, &vp);
	MemoryContextDelete(pinned);
	return vp.packed_taken;
}

/* The first part that holds the address: its place in the manifest and its granule, as the key of the lookup of rows in the order they lie */
static bool
order_part(const TidSlot *slot, void *arg)
{
	VisitPart  *vp = arg;
	SiftF2PartPin *pin = sift_f2_pin_open(vp->rel, vp->store, &vp->view->partlists[slot->partition].parts[slot->part], (uint32) vp->view->partitions[slot->partition].part_id);
	bool		found = false;

	PG_TRY();
	{
		uint32	   *gids = NULL;
		const bool	in_part = pin->tid_max >= vp->lo && pin->tid_min <= vp->hi;
		const bool	indexed = pin->part->hdr.ngranules > GRAN_INDEX_MIN_GRANULES;
		int			n = in_part && indexed ? part_granules(vp->rel, pin, vp->lo, vp->hi, &gids) : in_part;

		if (n > 0)
		{
			*(uint64 *) vp->arg = (uint64) slot->partition << 48 | (uint64) slot->part << 32 | (indexed ? gids[0] : 0);
			found = true;
		}
	}
	PG_FINALLY();
	{
		sift_f2_pin_release(pin);
	}
	PG_END_TRY();
	return found;
}

uint64
sift_f2_locate_order(Relation rel, SiftF2Store *store, uint64 tid)
{
	MemoryContext pinned = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 visit");
	const SiftPlanSnapshot *v = sift_plan_cache_get(rel, pinned);
	uint64		key = UINT64_MAX;
	VisitPart	vp = {rel, store, v, tid, tid, true, sift_f2_gbuf_load, NULL, &key};

	tid_index_visit(tid_index_of(rel, v, pinned), tid, tid, order_part, &vp);
	MemoryContextDelete(pinned);
	return key;
}

static bool
slab_env_check(Relation rel, const SiftF2Store *store, uint64 part_id, BlockNumber l0_head, SlabEnv *env, uint64 tid, bool refresh)
{
	if (!env->known || env->head != l0_head)
	{
		sift_l0_slab_tid_bounds(rel, part_id, l0_head, &store->spec, &env->stamp, &env->tid_min, &env->tid_max);
		env->head = l0_head;
		env->known = true;
	}
	else if (refresh)
	{
		SiftChainStamp stamp = sift_l0_slab_stamp(rel, part_id, l0_head);

		if (env->stamp.lsn == stamp.lsn && env->stamp.count == stamp.count && env->stamp.pages == stamp.pages)
			return false;
		sift_l0_slab_tid_bounds(rel, part_id, l0_head, &store->spec, &env->stamp, &env->tid_min, &env->tid_max);
	}
	return env->tid_max != 0 && tid >= env->tid_min && tid <= env->tid_max;
}

static BlockNumber
slab_l0_head(Relation rel, uint64 snap_ver, const SiftPartitionEntry *entry, SlabEnv *env)
{
	uint64		appends;

	if (!sift_partentry_is_tail_backed(entry))
		return entry->l0_slab_blk;
	appends = !RecoveryInProgress() ? sift_part_appends(&rel->rd_locator, (uint32) entry->part_id) : 0;
	if (!env->l0_known || RecoveryInProgress() || env->appends != appends)
	{
		SiftPartTailView tv;
		env->appends = appends;
		env->l0_head = sift_part_tail_read_ver(rel, entry, snap_ver, &tv) ? tv.l0_head : sift_part_l0_head(rel, entry);
		env->l0_known = true;
	}
	return env->l0_head;
}
static bool
locate_in_slabs(Relation rel, const SiftF2Store *store, const SiftPlanSnapshot *v, TidIndex *ix, uint64 tid, SiftF2Loc *loc)
{
	bool		any = false;
	for (int pass = 0; pass < 2 && (pass == 0 || any); pass++)
		for (int i = 0; i < v->npartitions; i++)
		{
			const SiftPartitionEntry *entry = &v->partitions[i];
			BlockNumber l0_head;
			CHECK_FOR_INTERRUPTS();
			if (sift_partentry_is_tail_backed(entry) ? sift_partentry_disk_tail_blk(entry) == InvalidBlockNumber : entry->l0_slab_blk == InvalidBlockNumber)
				continue;
			if (ix->slabs == NULL)
			{
				ix->slabs = MemoryContextAllocZero(ix->cx, Max(v->npartitions, 1) * sizeof(SlabEnv));
				sift_cache_resync_context(ix->cx);
				(void) sift_cache_commit();
			}
			if ((l0_head = slab_l0_head(rel, v->manifest_version, entry, &ix->slabs[i])) == InvalidBlockNumber)
				continue;
			any = true;
			if (slab_env_check(rel, store, entry->part_id, l0_head, &ix->slabs[i], tid, pass == 1) &&
				sift_f2_slab_locate_tid(rel, store, entry, l0_head, tid, loc))
				return true;
		}
	return false;
}

bool
sift_f2_locate_read(Relation rel, SiftF2Store *store, uint64 tid, SiftF2GranuleLoader load, SiftF2Loc *loc)
{
	LocateArg	a = {.rel = rel,.tid = tid,.loc = loc,.live_only = rel->rd_rel->relkind == RELKIND_INDEX};
	MemoryContext pins;
	const SiftPlanSnapshot *v;
	TidIndex   *ix;
	VisitPart	vp;

	if (sift_stage_holds_in(rel, tid, tid))
		sift_stage_flush(rel);
	pins = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 visit");
	for (uint32 tries = 0;; tries++)
	{
		uint64		ver;
		uint32		backoff_us;

		v = sift_plan_cache_get(rel, pins);
		ver = v->manifest_version;
		ix = tid_index_of(rel, v, pins);
		vp = (VisitPart) {rel, store, v, tid, tid, true, load, locate_cb, &a};
		tid_index_visit(ix, tid, tid, visit_part, &vp);
		if (!a.found)
			a.found = locate_in_slabs(rel, store, v, ix, tid, loc);
		if (a.found || sift_f2_manifest_meta(rel).manifest_version == ver)
			break;
		MemoryContextReset(pins);
		CHECK_FOR_INTERRUPTS();
		backoff_us = Min(100U << Min(tries, 7U), 10000U);
		pg_usleep((long) (backoff_us / 2 + (sift_fmix64((uint64) MyProcPid ^ tries) % (backoff_us / 2 + 1))));
		CHECK_FOR_INTERRUPTS();
	}
	MemoryContextDelete(pins);
	return a.found;
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_tid_indexes);
/* The indexes of the manifests by address the backend keeps (at most TID_INDEX_MAX) */
Datum
sift_test_f2_tid_indexes(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(tids.by_locator != NULL ? (int32) hash_get_num_entries(tids.by_locator) : 0);
}
#endif
