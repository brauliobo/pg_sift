/*
 * col/f2/gbuf/gbuf.c - the part pins and the decoded granules of the shared Format 2.0 cache (col/f2/gbuf/gbuf.h); the lookups of rows by address over them are f2_locate.c's.
 * check-memory: allow-allocs every array follows one granule (at most 65,535 rows) or the parts of one manifest, and the cache around them is bounded by its budget
 */
#include "postgres.h"

#include "access/xact.h"
#include "port/pg_bitutils.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/resowner.h"

#include "col/f2/cache.h"
#include "col/f2/gbuf/int.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/slab_view.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct PinKey
{
	RelFileLocator locator;
	uint64		part_gen;
	BlockNumber header_blk;		/* a part that a tier evicts keeps its generation and loses its blocks */
	uint32		schema_hash;
} PinKey;

typedef struct PinLru
{
	SiftPinLru	queue;
	Size		bytes;
} PinLru;

/* Idle pin LRU buckets: lightweight metadata vs heavy payloads (rescan, tdir, > PIN_META_THRESHOLD), split by full-granule scan use. */
enum { PIN_LRU_META = 0, PIN_LRU_SCAN_META, PIN_LRU_HEAVY, PIN_LRU_SCAN_HEAVY, PIN_LRU_COUNT };

typedef struct PinEntry
{
	PinKey		key;
	Oid			relid;
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the pin is made */
	SiftF2PartPin *pin;
	PinLru	   *idle;
	dlist_node	lru_node;
	Size		idle_bytes;
	bool		scan_touched;
	dlist_node	rel_node;
} PinEntry;

#define PIN_CACHE_INIT		32
#define PIN_CX_MAX_BLOCK	(16 * 1024)
#define PIN_META_THRESHOLD	(64 * 1024)

static struct
{
	HTAB	   *by_key;
	HTAB	   *by_rel;			/* RelList of the pins of each relation */
	MemoryContext cx;
	PinLru		lru[PIN_LRU_COUNT];
} pins;

static PinEntry *
pin_lru_head(PinLru *idle)
{
	return sift_lru_first(&idle->queue, PinEntry, lru_node);
}

static PinEntry *
pin_victim(void)
{
	PinEntry   *victim = NULL;
	for (int i = 0; i < PIN_LRU_COUNT; i++)
	{
		PinEntry   *cand = pin_lru_head(&pins.lru[i]);
		if (cand != NULL && (victim == NULL || cand->pin->lru_tick < victim->pin->lru_tick))
			victim = cand;
	}
	return victim;
}

static Size
pin_total_bytes(void)
{
	return pins.lru[0].bytes + pins.lru[1].bytes + pins.lru[2].bytes + pins.lru[3].bytes;
}

static PinLru *
pin_idle_bucket(const PinEntry *e, Size bytes)
{
	bool		heavy = e->pin->rescan != NULL || e->pin->tdir != NULL || bytes > PIN_META_THRESHOLD;
	return &pins.lru[(heavy ? PIN_LRU_HEAVY : PIN_LRU_META) + (e->scan_touched ? 1 : 0)];
}

static Size
entry_bytes(MemoryContext cx)
{
	return MemoryContextMemAllocated(cx, true);
}

static void
pin_leave_idle(PinEntry *e)
{
	if (e->idle == NULL)
		return;
	dlist_delete(&e->lru_node);
	e->idle->bytes -= e->idle_bytes;
	e->idle_bytes = 0;
	e->idle = NULL;
}

static void
pin_free(PinEntry *e)
{
	PinKey		key = e->key;
	pin_leave_idle(e);
	sift_cache_delete_context(e->pin->cx);
	hash_search(pins.by_key, &key, HASH_REMOVE, NULL);
}

static void
pin_drop(PinEntry *e)
{
	rel_list_unlink(pins.by_rel, e->relid, &e->rel_node);
	pin_free(e);
}

static uint64
pin_oldest(void *ctx pg_attribute_unused())
{
	PinEntry   *victim = pin_victim();
	return victim != NULL ? victim->pin->lru_tick : UINT64_MAX;
}

static bool
pin_evict_one(void *ctx pg_attribute_unused())
{
	PinEntry   *victim = pin_victim();
	if (victim == NULL)
		return false;
	pin_drop(victim);
	return true;
}

static void
pin_trim(void)
{
	const Size	cache = sift_cache_limit_bytes();
	const Size	scan = sift_cache_scan_bytes();
	const Size	cap[PIN_LRU_COUNT] = {(cache * 7) / 8, scan / 2, cache / 8, scan / 8};
	const Size	before = pin_total_bytes();
	for (int i = PIN_LRU_COUNT - 1; i >= 1; i--)
		while (pins.lru[i].bytes > cap[i] && pin_lru_head(&pins.lru[i]) != NULL)
			pin_drop(pin_lru_head(&pins.lru[i]));
	while (pin_total_bytes() > cap[PIN_LRU_META] && pin_evict_one(NULL))
		;
	sift_mem_release_os(before - pin_total_bytes());
}

/* The pin of an invalidated relation is dropped, or marked to go when its last holder lets go */
static void
pin_invalidate_entry(PinEntry *e)
{
	if (e->pin->refcnt == 0)
		pin_drop(e);
	else
		e->pin->stale = true;
}

static void
f2_gbuf_invalidate_pins(Oid relid)
{
	if (pins.by_key == NULL)
		return;
	if (!OidIsValid(relid))
	{
		HASH_SEQ_STATUS seq;
		PinEntry   *e;
		hash_seq_init(&seq, pins.by_key);
		while ((e = hash_seq_search(&seq)) != NULL)
			pin_invalidate_entry(e);
		if (hash_get_num_entries(pins.by_key) == 0)
		{
			sift_cache_destroy_hash(pins.by_key);
			sift_cache_destroy_hash(pins.by_rel);
			pins.by_key = pins.by_rel = NULL;
		}
	}
	else
	{
		dlist_head	mine;
		dlist_mutable_iter it;
		rel_list_detach(pins.by_rel, relid, &mine);
		dlist_foreach_modify(it, &mine)
		{
			PinEntry   *e = dlist_container(PinEntry, rel_node, it.cur);
			if (e->pin->refcnt == 0)
				pin_free(e);
			else
			{
				dlist_delete(&e->rel_node);
				rel_list_link(pins.by_rel, relid, e->relhash, &e->rel_node);
				e->pin->stale = true;
			}
		}
	}
}

static void
pin_invalidate_hits(uint32 hashvalue)
{
	if (pins.by_key == NULL)
		return;
	foreach_oid(relid, rel_lists_hits(pins.by_rel, hashvalue))
		f2_gbuf_invalidate_pins(relid);
}

static void pin_evict_all(void *ctx pg_attribute_unused()) { f2_gbuf_invalidate_pins(InvalidOid); }

/* A pin a granule still holds is deleted by its last release: it is not in the cache any more, so no lookup finds it */
static void
pin_forget(PinEntry *e)
{
	SiftF2PartPin *pin = e->pin;
	if (pin->refcnt == 0)
		pin_free(e);
	else
	{
		hash_search(pins.by_key, &e->key, HASH_REMOVE, NULL);
		pin->entry = NULL;
		pin->uncached = true;
	}
}

void
sift_f2_gbuf_forget(Relation rel)
{
	if (pins.by_key != NULL)
	{
		dlist_head	mine;
		dlist_mutable_iter it;
		rel_list_detach(pins.by_rel, RelationGetRelid(rel), &mine);
		dlist_foreach_modify(it, &mine)
			pin_forget(dlist_container(PinEntry, rel_node, it.cur));
	}
	f2_locate_forget(&rel->rd_locator);
}

static const SiftCacheKind pin_kind = {"f2_part_pins", pin_oldest, pin_evict_one, pin_evict_all};

static void
gbuf_invalidate(uint32 hashvalue)
{
	if (hashvalue == 0)
	{
		f2_gbuf_invalidate_pins(InvalidOid);
		f2_locate_invalidate(InvalidOid);
		return;
	}
	pin_invalidate_hits(hashvalue);
	f2_locate_invalidate_hits(hashvalue);
}

void f2_gbuf_register_invalidation(void) { sift_f2_invalidator_register(gbuf_invalidate); }

static void
pin_cache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(PinKey),.entrysize = sizeof(PinEntry)};
	if (pins.cx == NULL)
	{
		pins.cx = sift_cache_create_context("sift cache f2 table part pins");
		sift_cache_register(&pin_kind);
		f2_gbuf_register_invalidation();
	}
	ctl.hcxt = pins.cx;
	/* MEM[MEM-IDLE-10]: cachebudget f2 part pins HTAB (32 init entries; grows under the backend cache budget) */
	pins.by_key = hash_create("sift cache f2 table part pins", PIN_CACHE_INIT, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	pins.by_rel = rel_lists_create("sift cache f2 table part pins by relation", pins.cx);
}

const SiftTidIndexEntry *
sift_f2_pin_tidx(Relation rel, SiftF2PartPin *pin)
{
	if (pin->tidx == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(pin->cx);
		uint64		len;
		SiftTidIndexEntry *tidx = sift_part_read_section(rel, pin->part, SEC_TID_INDEX, &len);
		if (tidx == NULL || len != (uint64) pin->part->hdr.ngranules * sizeof(SiftTidIndexEntry))
			SIFT_SEG_CORRUPT(rel, pin->part_gen, "The TID index of the part does not hold its granules.");
		pin->tidx = tidx;
		MemoryContextSwitchTo(old);
		if (!pin->uncached)
		{
			sift_cache_resync_context(pin->cx);
			if (!sift_cache_commit())
				sift_f2_pin_uncache(pin);
		}
	}
	return pin->tidx;
}

static void
pin_gone(void *arg)
{
	SiftF2PartPin *pin = arg;
	dlist_mutable_iter it;
	sift_f2_pin_untrack_xact(pin);
	if (pin->holds.head.next != NULL)
		dlist_foreach_modify(it, &pin->holds)
			sift_f2_pin_slot_detach(dlist_container(SiftF2PinSlot, node, it.cur));
}

static SiftF2PartPin *
pin_build(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	/* MEM[MEM-IDLE-05]: cachebudget f2 part pin ctx (1 KB init / 16 KB max block so the header image and section arrays are exact-fit chunks; evictable LRU) */
	MemoryContext cx = AllocSetContextCreateInternal(CurrentMemoryContext, "sift cache f2 part pin", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, PIN_CX_MAX_BLOCK);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2PartPin *pin = palloc0(sizeof(SiftF2PartPin));
	dlist_init(&pin->holds);
	pin->gone = (MemoryContextCallback) {pin_gone, pin, NULL};
	MemoryContextRegisterResetCallback(cx, &pin->gone);
	pin->locator = rel->rd_locator;
	pin->part_gen = d->part_gen;
	pin->part_id = part_id;
	pin->cx = cx;
	pin->part = sift_f2_slab_desc(d) ? sift_f2_slab_part(rel, store, d, part_id) : sift_part_open_desc(rel, d, part_id);
	pin->part->pin = pin;
	pin->gdir = sift_part_granule_dir(rel, pin->part);
	pin->col_map = store->host->build_col_map != NULL ? store->host->build_col_map(store, rel, pin->part, cx) : NULL;
	pin->tid_min = UINT64_MAX;
	for (uint32 g = 0; g < pin->part->hdr.ngranules; g++)
	{
		pin->tid_min = Min(pin->tid_min, pin->gdir[g].tid_min);
		pin->tid_max = Max(pin->tid_max, pin->gdir[g].tid_max);
	}
	pin->desc = *d;
	pin->dv_blk = InvalidBlockNumber;
	MemoryContextSwitchTo(old);
	return pin;
}

static SiftF2PartPin *
pin_uncached(SiftF2PartPin *pin)
{
	sift_cache_adopt_in(pin->cx, TopTransactionContext);
	pin->uncached = true;
	pin->refcnt = 1;
	pin->lru_tick = sift_cache_tick();
	sift_f2_pin_track_xact(pin);
	return pin;
}

void
sift_f2_pin_uncache(SiftF2PartPin *pin)
{
	PinEntry   *e = pin->entry;
	if (pin->uncached || e == NULL)
		return;
	pin_leave_idle(e);
	rel_list_unlink(pins.by_rel, e->relid, &e->rel_node);
	if (pin->refcnt == 0)
	{
		pin_free(e);
		return;
	}
	pin_forget(e);
	sift_cache_retire_context(pin->cx);
}

SiftF2PartPin *
sift_f2_pin_open_uncached(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	return pin_uncached(pin_build(rel, store, d, part_id));
}

bool
sift_f2_pin_is_cached(Relation rel, const SiftF2Store *store, const SiftPartDesc *d)
{
	PinKey		key;
	if (pins.by_key == NULL || sift_f2_slab_desc(d))
		return false;
	memset(&key, 0, sizeof(key));
	key.locator = rel->rd_locator;
	key.part_gen = d->part_gen;
	key.header_blk = d->header_blk;
	key.schema_hash = store->schema_hash;
	return hash_search(pins.by_key, &key, HASH_FIND, NULL) != NULL;
}

static bool pin_cache_off;

void
sift_f2_pin_cache_off(bool off)
{
	pin_cache_off = off;
}

SiftF2PartPin *
sift_f2_pin_open(Relation rel, SiftF2Store *store, const SiftPartDesc *d, uint32 part_id)
{
	PinKey		key;
	PinEntry   *e;
	bool		built = false;
	if (pin_cache_off)
		return sift_f2_pin_open_uncached(rel, store, d, part_id);
	if (pins.by_key == NULL)
		pin_cache_init();
	if (sift_f2_slab_desc(d))
		return sift_f2_pin_open_uncached(rel, store, d, part_id);
	memset(&key, 0, sizeof(key));
	key.locator = rel->rd_locator;
	key.part_gen = d->part_gen;
	key.header_blk = d->header_blk;
	key.schema_hash = store->schema_hash;
	e = hash_search(pins.by_key, &key, HASH_FIND, NULL);
	sift_cache_stats_note(SIFT_CACHE_CLS_PIN, e != NULL);
	if (e == NULL)
	{
		SiftF2PartPin *pin = pin_build(rel, store, d, part_id);
		uint32		relhash = sift_f2_rel_hash(rel);
		RelList    *l = rel_list_of(pins.by_rel, RelationGetRelid(rel), relhash);
		e = hash_search(pins.by_key, &key, HASH_ENTER, NULL);
		e->pin = pin;
		e->relid = RelationGetRelid(rel);
		e->relhash = relhash;
		e->idle = NULL;
		e->idle_bytes = 0;
		e->scan_touched = false;
		pin->entry = e;
		dlist_push_tail(&l->head, &e->rel_node);
		sift_cache_adopt_in(pin->cx, pins.cx);
		built = true;
	}
	else
		pin_leave_idle(e);
	e->pin->stale = false;
	e->pin->refcnt++;
	e->pin->lru_tick = sift_cache_tick();
	sift_f2_pin_take_desc(e->pin, d);
	if (built && !sift_cache_commit())
	{
		SiftF2PartPin *pin = e->pin;
		rel_list_unlink(pins.by_rel, e->relid, &e->rel_node);
		pin_forget(e);
		return pin_uncached(pin);
	}
	return e->pin;
}

/* A pin that nobody holds waits on the list of the pins to drop, unless its relation was invalidated while it was held or the setting keeps nothing */
void
sift_f2_pin_release(SiftF2PartPin *pin)
{
	PinEntry   *e = pin->entry;
	Assert(pin->refcnt > 0);
	if (--pin->refcnt > 0)
		return;
	sift_cache_delete_context(pin->dv_old);
	pin->dv_old = NULL;
	if (pin->uncached)
	{
		sift_f2_pin_untrack_xact(pin);
		sift_cache_delete_context(pin->cx);
		return;
	}
	if (pin->stale || sift_cache_limit_bytes() == 0)
		pin_drop(e);
	else
	{
		PinKey		key = e->key;
		Size		bytes = entry_bytes(pin->cx);
		sift_cache_resync_context(pin->cx);
		pin->lru_tick = sift_cache_tick();
		e->idle = pin_idle_bucket(e, bytes);
		sift_lru_add(&e->idle->queue, &e->lru_node, false);
		e->idle_bytes = bytes;
		e->idle->bytes += bytes;
		pin_trim();
		if (!sift_cache_commit() && (e = hash_search(pins.by_key, &key, HASH_FIND, NULL)) != NULL && e->pin->refcnt == 0)
			pin_drop(e);
	}
}

static void
gbuf_gone(void *arg)
{
	SiftF2GranuleBuf *gb = arg;
	SiftF2PartPin *pin = gb->pin;
	sift_f2_gbuf_untrack_xact(gb);
	if (pin != NULL)
	{
		sift_f2_pin_slot_detach(&gb->pin_slot);
		pin->ext_holds--;
		sift_f2_pin_release(pin);
	}
}

static SiftF2GranuleBuf *
gbuf_make(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent, bool lazy, const bool *want, bool load_chunks)
{
	MemoryContext cx = sift_mem_allocset_exact_create(parent, lazy ? "sift cache f2 granule" : "sift f2 granule");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2GranuleBuf *gb = palloc0(sizeof(SiftF2GranuleBuf));
	MemoryContextCallback *gone = palloc(sizeof(MemoryContextCallback));

	gb->refcnt = 1;
	gb->cx = cx;
	gb->store = lazy ? NULL : store;
	sift_f2_pin_slot_attach(pin, &gb->pin_slot, &gb->pin);
	pin->refcnt++;
	pin->ext_holds++;
	*gone = (MemoryContextCallback) {gbuf_gone, gb, NULL};
	MemoryContextRegisterResetCallback(cx, gone);
	gb->granule_id = g;
	if (lazy)
	{
		gb->lazy = palloc(sizeof(SiftLazyGranule));
		sift_lazy_granule_open_desc(rel, pin->part, g, &pin->gdir[g], gb->lazy);
		gb->gdesc = gb->lazy->gd;
		gb->rec = gb->lazy->rec;
		gb->view = sift_granule_open_part(rel, pin->part, gb->rec, gb->gdesc.data_len, &gb->gdesc);
	}
	else
	{
		gb->gdesc = pin->gdir[g];
		sift_f2_gbuf_init_sliced(rel, gb, want, load_chunks);
	}
	gb->nrows = gb->gdesc.nrows;
	gb->ncols = pin->part->hdr.ncols;
	gb->is_all_frozen = (gb->gdesc.flags & SIFT_GDESC_ALL_FROZEN) != 0;
	gb->is_single_xact = (gb->gdesc.flags & SIFT_GDESC_SINGLE_XACT) != 0;
	if (gb->is_single_xact)
	{
		gb->single_xmin = XidFromFullTransactionId(gb->gdesc.min_xid);
		gb->single_cmin = gb->gdesc.single_cmin;
	}
	else if (!gb->is_all_frozen)
		gb->vers = sift_part_read_vers(rel, pin->part, pin->gdir, g);
	gb->is_all_frozen = gb->is_all_frozen || (!gb->is_single_xact && gb->vers == NULL);
	gb->col_decoded = palloc0(sizeof(bool) * gb->ncols);
	gb->col_i = palloc0(sizeof(int64 *) * gb->ncols);
	gb->col_f = palloc0(sizeof(double *) * gb->ncols);
	gb->col_s = palloc0(sizeof(SiftStrCell *) * gb->ncols);
	gb->col_tag = palloc0(sizeof(uint8 *) * gb->ncols);
	gb->col_isnull = palloc0(sizeof(bool *) * gb->ncols);
	if (parent == TopTransactionContext)
		sift_f2_gbuf_track_xact(gb);
	MemoryContextSwitchTo(old);
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_load(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g)
{
	return sift_f2_gbuf_load_cols(rel, store, pin, g, NULL);
}

void
sift_f2_pin_mark_scan(SiftF2PartPin *pin)
{
	if (pin != NULL && !pin->uncached && pin->entry != NULL)
		pin->entry->scan_touched = true;
}

SiftF2GranuleBuf *
sift_f2_gbuf_load_cols(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, const bool *want)
{
	sift_f2_pin_mark_scan(pin);
	return gbuf_make(rel, store, pin, g, TopTransactionContext, false, want, true);
}

SiftF2GranuleBuf *
sift_f2_gbuf_open_sliced(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent)
{
	sift_f2_pin_mark_scan(pin);
	return gbuf_make(rel, store, pin, g, parent != NULL ? parent : TopTransactionContext, false, NULL, false);
}

void
sift_f2_pin_granule_tids(Relation rel, SiftF2PartPin *pin, uint32 g, uint64 *out)
{
	SiftLazyGranule lg;
	const int	tid_chunk = SIFT_COL_TID_IDX;
	SiftGranuleView view;

	sift_lazy_granule_open_desc(rel, pin->part, g, &pin->gdir[g], &lg);
	sift_lazy_granule_load(rel, &lg, &tid_chunk, 1);
	view = sift_granule_open_part(rel, pin->part, lg.rec, lg.gd.data_len, &lg.gd);
	sift_granule_tids(&view, out);
}

SiftF2GranuleBuf *
sift_f2_gbuf_load_lazy(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g, MemoryContext parent)
{
	SiftF2GranuleBuf *gb = gbuf_make(rel, store, pin, g, parent, true, NULL, false);
	const int	tid_chunk = SIFT_COL_TID_IDX;

	sift_lazy_granule_load(rel, gb->lazy, &tid_chunk, 1);
	(void) sift_f2_gbuf_tids(gb);
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_single_row(Relation rel, const SiftPartitionEntry *e, BlockNumber l0_head, const SiftRowBuf *rb, int r)
{
	MemoryContext pin_cx = AllocSetContextCreateInternal(TopTransactionContext, "sift cache f2 part pin", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, PIN_CX_MAX_BLOCK);
	SiftF2PartPin *pin = MemoryContextAllocZero(pin_cx, sizeof(SiftF2PartPin));
	MemoryContext cx = sift_mem_allocset_create(TopTransactionContext, "sift f2 granule");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftF2GranuleBuf *gb = palloc0(sizeof(SiftF2GranuleBuf));
	MemoryContextCallback *gone = palloc(sizeof(MemoryContextCallback));
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + (uint32) (rb->ncols + 1) * sizeof(SiftChunkRef);
	uint32		exc_bytes = 0;
	uint32		off = hdrlen;
	char	   *rec;
	SiftGranuleHeader *hdr;

	pin->locator = rel->rd_locator;
	pin->part_id = (uint32) e->part_id;
	pin->refcnt = 1;
	pin->ext_holds = 1;
	pin->uncached = true;
	pin->lru_tick = sift_cache_tick();
	pin->cx = pin_cx;
	dlist_init(&pin->holds);
	pin->gone = (MemoryContextCallback) {pin_gone, pin, NULL};
	MemoryContextRegisterResetCallback(pin_cx, &pin->gone);
	pin->desc.header_blk = l0_head;
	pin->desc.ext_flags = SIFT_PART_EXT_SLAB;
	pin->desc.dv_blk = InvalidBlockNumber;
	pin->dv_blk = InvalidBlockNumber;
	pin->dv_current = true;
	pin->tid_min = pin->tid_max = rb->tid[r];

	gb->refcnt = 1;
	gb->cx = cx;
	sift_f2_pin_slot_attach(pin, &gb->pin_slot, &gb->pin);
	*gone = (MemoryContextCallback) {gbuf_gone, gb, NULL};
	MemoryContextRegisterResetCallback(cx, gone);
	gb->granule_id = 0;
	gb->nrows = 1;
	gb->ncols = (uint16) rb->ncols;
	gb->tids = palloc(sizeof(uint64));
	gb->tids[0] = rb->tid[r];
	gb->tids_sorted = true;
	gb->is_all_frozen = rb->xmin[r] == FrozenTransactionId;
	if (!gb->is_all_frozen)
	{
		gb->is_single_xact = true;
		gb->single_xmin = rb->xmin[r];
		gb->single_cmin = rb->cmin[r];
	}
	gb->col_decoded = palloc0(sizeof(bool) * gb->ncols);
	gb->col_i = palloc0(sizeof(int64 *) * gb->ncols);
	gb->col_f = palloc0(sizeof(double *) * gb->ncols);
	gb->col_s = palloc0(sizeof(SiftStrCell *) * gb->ncols);
	gb->col_tag = palloc0(sizeof(uint8 *) * gb->ncols);
	gb->col_isnull = palloc0(sizeof(bool *) * gb->ncols);

	for (int c = 0; c < rb->ncols; c++)
		if (!sift_rowbuf_is_child(rb, c) && rb->xpay[c] != NULL && rb->xpay[c][r] != NULL)
			exc_bytes += sizeof(SiftExcHeader) + 2 * sizeof(SiftVariantExcEntry) + TYPEALIGN(8, rb->xplen[c][r]);
	rec = palloc0(hdrlen + exc_bytes);
	hdr = (SiftGranuleHeader *) rec;
	hdr->magic = SIFT_GRANULE_MAGIC;
	hdr->nrows = 1;
	hdr->nchunks = gb->ncols + 1;

	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c))
			continue;
		gb->col_decoded[c] = true;
		gb->col_isnull[c] = palloc(sizeof(bool));
		gb->col_isnull[c][0] = rb->isnull[c][r];
		if (rb->tag[c] != NULL && rb->tag[c][r] != 0)
		{
			gb->col_tag[c] = palloc(1);
			gb->col_tag[c][0] = rb->tag[c][r];
		}
		if (rb->kinds[c] == SIFT_CELL_INT)
		{
			gb->col_i[c] = palloc(sizeof(int64));
			gb->col_i[c][0] = rb->i[c][r];
		}
		else if (rb->kinds[c] == SIFT_CELL_F8)
		{
			gb->col_f[c] = palloc(sizeof(double));
			gb->col_f[c][0] = rb->f[c][r];
		}
		else
		{
			gb->col_s[c] = palloc(sizeof(SiftStrCell));
			if (!rb->isnull[c][r] && rb->slen[c][r] > 0)
			{
				char	   *copy = palloc(rb->slen[c][r]);

				memcpy(copy, rb->s[c][r], rb->slen[c][r]);
				gb->col_s[c][0] = (SiftStrCell) {.p = copy,.len = rb->slen[c][r],.isnull = false};
			}
			else
				gb->col_s[c][0] = (SiftStrCell) {.p = "",.len = 0,.isnull = rb->isnull[c][r]};
		}
		if (rb->xpay[c] != NULL && rb->xpay[c][r] != NULL)
		{
			uint32		xlen = rb->xplen[c][r];
			uint32		block_len = sizeof(SiftExcHeader) + 2 * sizeof(SiftVariantExcEntry) + TYPEALIGN(8, xlen);
			SiftExcHeader *eh = (SiftExcHeader *) (rec + off);
			SiftVariantExcEntry *ee = (SiftVariantExcEntry *) (eh + 1);

			eh->n_entries = 1;
			eh->payload_bytes = xlen;
			ee[1] = (SiftVariantExcEntry) {.row_idx = 0,.payload_off = xlen};
			if (xlen > 0)
				memcpy(ee + 2, rb->xpay[c][r], xlen);
			hdr->chunks[c + 1] = (SiftChunkRef) {.off = off,.len = block_len,.flags = SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_ALL_NULL};
			off += block_len;
		}
	}
	gb->rec = rec;
	gb->view = (SiftGranuleView) {.rec = rec,.len = off,.hdr = hdr};
	sift_f2_gbuf_track_xact(gb);
	MemoryContextSwitchTo(old);
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_ref(SiftF2GranuleBuf *gb)
{
	if (gb->cache_hold && gb->refcnt == 1)
		sift_lru_hold(gb->cache_hold);
	gb->refcnt++;
	return gb;
}

void
sift_f2_gbuf_unref(SiftF2GranuleBuf *gb)
{
	if (sift_f2_gbuf_drop_ref(gb))
	{
		Size		freed = sift_f2_gbuf_bytes(gb);

		sift_cache_delete_context(gb->cx);
		sift_mem_release_os(freed);
	}
}

static void
gbuf_resync(SiftF2GranuleBuf *gb)
{
	if (!gb->cached)
		return;
	sift_cache_resync_context(gb->cx);
	if (gb->on_idle != NULL)
		gb->on_idle(gb->cache_entry, false);
}

const uint64 *
sift_f2_gbuf_tids(SiftF2GranuleBuf *gb)
{
	if (gb->tids == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(gb->cx);

		gb->tids = palloc(sizeof(uint64) * gb->nrows);
		sift_granule_tids(&gb->view, gb->tids);
		MemoryContextSwitchTo(old);
		gbuf_resync(gb);
		gb->tids_sorted = true;
		for (uint16 r = 1; r < gb->nrows && gb->tids_sorted; r++)
			gb->tids_sorted = gb->tids[r - 1] <= gb->tids[r];
	}
	return gb->tids;
}

static uint32
tid_slot(const SiftF2GranuleBuf *gb, uint64 tid)
{
	return (uint32) (sift_fmix64(tid) & gb->tid_ht_mask);
}

/* The table of the rows by address of a granule whose addresses do not ascend: made when the first row is asked for, rows in their order so that of equal addresses the first row is the first found */
static void
tid_table_build(SiftF2GranuleBuf *gb)
{
	MemoryContext old = MemoryContextSwitchTo(gb->cx);

	gb->tid_ht_mask = pg_nextpower2_32(Max(2 * (uint32) gb->nrows, 16)) - 1;
	/* check-memory: allow bounded by SIFT_GRANULE_ROWS */
	gb->tid_ht = palloc0((gb->tid_ht_mask + 1) * sizeof(uint16));
	for (uint32 r = 0; r < gb->nrows; r++)
	{
		uint32		h = tid_slot(gb, gb->tids[r]);

		while (gb->tid_ht[h] != 0)
			h = (h + 1) & gb->tid_ht_mask;
		gb->tid_ht[h] = (uint16) (r + 1);
	}
	MemoryContextSwitchTo(old);
	gbuf_resync(gb);
}

/* The first row of the granule at or after which the addresses are not below tid, when they ascend */
static int
tid_lower_bound(const SiftF2GranuleBuf *gb, uint64 tid)
{
	int			lo = 0,
				hi = gb->nrows;

	SIFT_BISECT(int, m, lo, hi, gb->tids[m] < tid);
	return lo;
}

int
sift_f2_gbuf_row_of(SiftF2GranuleBuf *gb, uint64 tid)
{
	return sift_f2_gbuf_row_next(gb, tid, -1);
}

int
sift_f2_gbuf_row_next(SiftF2GranuleBuf *gb, uint64 tid, int after)
{
	const uint64 *tids = sift_f2_gbuf_tids(gb);

	if (gb->tids_sorted)
	{
		int			r = after < 0 ? tid_lower_bound(gb, tid) : after + 1;

		return r < gb->nrows && tids[r] == tid ? r : -1;
	}
	if (gb->tid_ht == NULL)
		tid_table_build(gb);
	for (uint32 h = tid_slot(gb, tid); gb->tid_ht[h] != 0; h = (h + 1) & gb->tid_ht_mask)
	{
		int			r = gb->tid_ht[h] - 1;

		if (r > after && tids[r] == tid)
			return r;
	}
	return -1;
}

/* The bytes of the arrays a decoded column takes in its granule, its strings aside */
static Size
column_bytes(const SiftF2GranuleBuf *gb, SiftCellKind kind, bool tagged)
{
	Size		value = kind == SIFT_CELL_INT ? sizeof(int64) : kind == SIFT_CELL_F8 ? sizeof(double) : sizeof(SiftStrCell);

	return (Size) gb->nrows * (sizeof(bool) + value + tagged);
}

static bool
column_has_tags(const SiftF2GranuleBuf *gb, int phys)
{
	return (gb->view.hdr->chunks[phys + 1].flags & (SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW)) != 0;
}

/* A granule of a cache asks the budget for the room of the column before it decodes it, so that the cache drops the granules nobody holds first */
static void
decode_column(SiftF2GranuleBuf *gb, int phys, SiftCellKind kind)
{
	const bool	tagged = column_has_tags(gb, phys);
	MemoryContext old;

	if (gb->cached)
		(void) sift_cache_room(column_bytes(gb, kind, tagged));
	old = MemoryContextSwitchTo(gb->cx);
	gb->col_isnull[phys] = palloc(sizeof(bool) * gb->nrows);
	if (kind == SIFT_CELL_INT)
	{
		gb->col_i[phys] = palloc(sizeof(int64) * gb->nrows);
		sift_granule_ints(&gb->view, phys, gb->col_i[phys], gb->col_isnull[phys]);
	}
	else if (kind == SIFT_CELL_F8)
	{
		gb->col_f[phys] = palloc(sizeof(double) * gb->nrows);
		sift_granule_f8(&gb->view, phys, gb->col_f[phys], gb->col_isnull[phys]);
	}
	else
	{
		SiftStrCell *cells = palloc(sizeof(SiftStrCell) * gb->nrows);

		sift_granule_strs(&gb->view, phys, cells);
		gb->col_s[phys] = cells;
		for (uint16 r = 0; r < gb->nrows; r++)
			gb->col_isnull[phys][r] = cells[r].isnull;
	}
	if (tagged)
	{
		gb->col_tag[phys] = palloc(gb->nrows);
		sift_granule_tags(&gb->view, phys, gb->col_tag[phys]);
	}
	gb->col_decoded[phys] = true;
	MemoryContextSwitchTo(old);
	gbuf_resync(gb);
}

void
sift_f2_gbuf_decode(SiftF2GranuleBuf *gb, int phys, SiftCellKind kind)
{
	decode_column(gb, phys, kind);
	if (gb->patch != NULL)
		gb->patch(gb, phys);
}

static void
load_column(Relation rel, SiftF2GranuleBuf *gb, int phys, SiftCellKind kind)
{
	const int	chunk = phys + 1;

	if (gb->lazy == NULL)
	{
		sift_f2_gbuf_decode(gb, phys, kind);
		return;
	}
	sift_lazy_granule_load(rel, gb->lazy, &chunk, 1);
	decode_column(gb, phys, kind);
}

static void
cell_from_column(const SiftF2GranuleBuf *gb, int phys, SiftCellKind kind, uint16 row, SiftF2Cell *c)
{
	c->isnull = gb->col_isnull[phys][row];
	c->tag = gb->col_tag[phys] != NULL ? gb->col_tag[phys][row] : 0;
	if (kind == SIFT_CELL_INT)
		c->i = gb->col_i[phys][row];
	else if (kind == SIFT_CELL_F8)
		c->f = gb->col_f[phys][row];
	else
		c->s = gb->col_s[phys][row];
}

static void
cell_alone(SiftF2GranuleBuf *gb, int phys, SiftCellKind kind, uint16 row, SiftF2Cell *c)
{
	if (kind == SIFT_CELL_INT)
		sift_granule_point_ints(&gb->view, phys, &row, 1, &c->i, &c->isnull);
	else if (kind == SIFT_CELL_F8)
		sift_granule_point_f8(&gb->view, phys, &row, 1, &c->f, &c->isnull);
	else
	{
		c->isnull = !sift_granule_point_str(&gb->view, phys, row, &c->s.p, &c->s.len);
		c->s.isnull = c->isnull;
	}
	c->tag = column_has_tags(gb, phys) ? sift_granule_point_tag(&gb->view, phys, row) : 0;
}

bool
sift_f2_gbuf_cell(Relation rel, SiftF2GranuleBuf *gb, int phys, SiftCellKind kind, uint16 row, SiftF2Cell *cell)
{
	const SiftChunkRef *ref = &gb->view.hdr->chunks[phys + 1];
	bool		decoded = false;

	gb->view.dict_rel = rel;
	*cell = (SiftF2Cell) {0};
	if (gb->lazy != NULL && ref->flags == SIFT_CHUNK_ALL_NULL && ref->len == 0 && ref->nnonnull == 0 && (ref->enc & SIFT_ENC_MASK) == SIFT_CENC_ALL_NULL)
	{
		cell->isnull = true;
		return false;
	}
	if (!gb->col_decoded[phys] && gb->lazy != NULL && gb->point_reads < SIFT_F2_POINT_READS)
	{
		const int	chunk = phys + 1;

		sift_lazy_granule_load(rel, gb->lazy, &chunk, 1);
		gbuf_resync(gb);
		gb->point_reads++;
		cell_alone(gb, phys, kind, row, cell);
		return false;
	}
	if (!gb->col_decoded[phys])
	{
		load_column(rel, gb, phys, kind);
		decoded = true;
	}
	cell_from_column(gb, phys, kind, row, cell);
	return decoded;
}

Size
sift_f2_gbuf_bytes(const SiftF2GranuleBuf *gb)
{
	return entry_bytes(gb->cx);
}

