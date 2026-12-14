/*
 * table/f2/gcache.c - the point cache of a sift_table (f2_gcache.h) and the lookup of a row by address through it.
 *
 * check-memory: allow-allocs the granule and frame caches are bounded by sift.backend_cache_kb and core/cachebudget.h
 */
#include "postgres.h"
#include "core/steps.h"
#include "fmgr.h"
#include "core/bounds.h"

#include "access/table.h"

#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/gbuf/int.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/f2/meta.h"
#include "core/catname.h"
#include "table/dispatch.h"
#include "table/f2/gcache.h"
#include "table/f2/row/pack.h"
#include "table/f2/tbl.h"

typedef struct GKey
{
	RelFileLocator locator;
	uint64		part_gen;
	BlockNumber header_blk;
	uint32		granule_id;
	uint32		schema_hash;
} GKey;

typedef struct GEntry
{
	GKey		key;
	uint32		relhash;		/* sift_f2_rel_hash of the relation, taken when the granule is cached */
	SiftF2GranuleBuf *gb;
	Size		bytes;
	SiftLruHold hold;
	dlist_node	lru;			/* the least recently used first: the order of the ticks */
} GEntry;

static void invalidate_all(uint32 hashvalue);

/* The caches of a backend's fetches share one invalidator: the number of them a backend has is bounded (col/f2/store/store.h) */
static void
register_invalidator(void)
{
	static bool registered = false;

	if (registered)
		return;
	sift_f2_invalidator_register(invalidate_all);
	registered = true;
}

static HTAB *gcache = NULL;
static MemoryContext gcache_cx = NULL;
static SiftPinLru eviction;
static dlist_head gcache_lru = DLIST_STATIC_INIT(gcache_lru);
static Size gcache_cached_bytes = 0;

/* The least recently used granule that no scan holds */
static GEntry *
victim(void)
{
	SIFT_STEP(GCACHE_VICTIM_INSPECT);
	return sift_lru_first(&eviction, GEntry, hold.node);
}

static void
drop_entry(GEntry *e)
{
	GKey		key = e->key;

	gcache_cached_bytes -= Min(gcache_cached_bytes, e->bytes);
	dlist_delete(&e->lru);
	dlist_delete(&e->hold.node);
	e->gb->cache_hold = NULL;
	e->gb->on_idle = NULL;
	e->gb->cache_entry = NULL;
	e->gb->cached = false;
	sift_f2_gbuf_unref(e->gb);
	hash_search(gcache, &key, HASH_REMOVE, NULL);
}

static uint64
gcache_oldest(void *ctx pg_attribute_unused())
{
	GEntry	   *e = victim();

	return e != NULL ? e->hold.tick : UINT64_MAX;
}

static bool
gcache_evict_one(void *ctx pg_attribute_unused())
{
	GEntry	   *e = victim();

	if (e == NULL)
		return false;
	drop_entry(e);
	return true;
}

static void
gcache_invalidate(uint32 hashvalue)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &gcache_lru)
	{
		GEntry	   *e = dlist_container(GEntry, lru, it.cur);

		if (sift_f2_inval_hits(e->relhash, hashvalue))
			drop_entry(e);
	}
}

static const SiftCacheKind gcache_kind = {"table_f2_point_cache", gcache_oldest, gcache_evict_one, NULL};

/* MEM[MEM-TBL-08]: cachebudget f2 table granule cache (no 8 MiB floor; calls sift_cache_commit) */
static void
gcache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(GKey),.entrysize = sizeof(GEntry)};

	gcache_cx = sift_cache_create_context("sift cache f2 table granules");
	ctl.hcxt = gcache_cx;
	gcache = hash_create("sift cache f2 table granules", 128, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&gcache_kind);
	register_invalidator();
}

static void
granule_key(GKey *key, Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g)
{
	memset(key, 0, sizeof(*key));
	key->locator = rel->rd_locator;
	key->part_gen = pin->part_gen;
	key->header_blk = pin->desc.header_blk;
	key->granule_id = g;
	key->schema_hash = store->schema_hash;
}

bool
sift_f2_gcache_has(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g)
{
	GKey		key;
	GEntry	   *e;

	if (gcache == NULL || pin->uncached)
		return false;
	granule_key(&key, rel, store, pin, g);
	e = hash_search(gcache, &key, HASH_FIND, NULL);
	return e != NULL && e->gb->pin == pin;
}

/* The bytes a cached granule holds: its real context allocation, or the struct estimate in unit tests without a context */
static Size
granule_bytes(const SiftF2GranuleBuf *gb)
{
	Size		n;

	if (gb->cx != NULL)
		return sift_f2_gbuf_bytes(gb);
	n = sizeof(SiftF2GranuleBuf) + gb->gdesc.data_len +
		(gb->tids != NULL ? (Size) gb->nrows * sizeof(uint64) : 0) +
		(gb->vers != NULL ? (Size) gb->nrows * sizeof(SiftRowVer) : 0);
	for (uint16 c = 0; c < gb->ncols; c++)
		if (gb->col_decoded[c])
			n += (Size) gb->nrows * (sizeof(bool) + (gb->col_i[c] != NULL ? sizeof(int64) :
													 gb->col_f[c] != NULL ? sizeof(double) : sizeof(SiftStrCell)) +
									(gb->col_tag[c] != NULL ? 1 : 0));
	return n;
}

static void
refresh_entry_bytes(GEntry *e)
{
	Size		now = granule_bytes(e->gb);

	gcache_cached_bytes = gcache_cached_bytes - Min(gcache_cached_bytes, e->bytes) + now;
	e->bytes = now;
}

static void
gcache_evict_to(Size limit, Size extra, const GEntry *keep)
{
	while (sift_cache_limit_bytes() != 0 && gcache_cached_bytes + extra > limit)
	{
		GEntry	   *v = victim();

		if (v == NULL || v == keep)
			break;
		drop_entry(v);
	}
}

static void
granule_idle(void *entry, bool idle)
{
	GEntry *e = entry;

	sift_phase_visit(sift_resource_id(core_cache_point, granule_idle_visits, count));
	refresh_entry_bytes(e);
	if (idle)
		sift_lru_release(&e->hold);
	gcache_evict_to(Min(sift_cache_limit_bytes() / 2, sift_cache_scan_bytes()), 0, e);
	if (!idle)
		(void) sift_cache_commit();
}

SiftF2GranuleBuf *
sift_f2_gcache_get(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g)
{
	GKey		key;
	GEntry	   *e;
	SiftF2GranuleBuf *gb;
	Size		cache_limit = sift_cache_limit_bytes();
	Size		limit = Min(cache_limit / 2, sift_cache_scan_bytes());
	Size		entry_bytes;
	uint32		relhash;

	if (gcache == NULL)
		gcache_init();
	granule_key(&key, rel, store, pin, g);
	e = pin->uncached ? NULL : hash_search(gcache, &key, HASH_FIND, NULL);
	if (e != NULL && e->gb->pin == pin)
	{
		gb = sift_f2_gbuf_ref(e->gb);
		gcache_evict_to(limit, 0, NULL);
		return gb;
	}
	/* a granule decoded under an older pin of the part reads that pin's deletion vector, not the one the part has now */
	if (e != NULL)
		drop_entry(e);
	gb = sift_f2_gbuf_load_lazy(rel, store, pin, g, CurrentMemoryContext);
	entry_bytes = granule_bytes(gb);
	gcache_evict_to(limit, entry_bytes, NULL);
	if (cache_limit == 0 || pin->uncached || gcache_cached_bytes + entry_bytes > limit || !sift_cache_room(entry_bytes))
	{
		sift_cache_adopt_in(gb->cx, TopTransactionContext);
		sift_f2_gbuf_track_xact(gb);
		return gb;
	}
	relhash = sift_f2_rel_hash(rel);
	e = hash_search(gcache, &key, HASH_ENTER, NULL);
	PG_TRY();
	{
		sift_cache_adopt_in(gb->cx, gcache_cx);
	}
	PG_CATCH();
	{
		hash_search(gcache, &key, HASH_REMOVE, NULL);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_f2_gbuf_untrack_xact(gb);
	gb->cached = true;
	e->gb = sift_f2_gbuf_ref(gb);
	e->bytes = entry_bytes;
	e->relhash = relhash;
	e->hold = (SiftLruHold) {.queue = &eviction,.refs = 1};
	gb->cache_hold = &e->hold;
	sift_lru_add(&eviction, &e->hold.node, true);
	gcache_cached_bytes += entry_bytes;
	dlist_push_tail(&gcache_lru, &e->lru);
	if (sift_cache_commit())
	{
		gb->cache_entry = e;
		gb->on_idle = granule_idle;
	}
	else
	{
		drop_entry(e);
		sift_cache_adopt_in(gb->cx, TopTransactionContext);
		sift_f2_gbuf_track_xact(gb);
	}
	return gb;
}

/* ---- the frames of the framed chunks of the cached granules ---- */

typedef struct FKey
{
	GKey		granule;
	uint32		col;
	uint32		frame;
} FKey;

typedef struct FEntry
{
	FKey		key;
	uint32		relhash;
	uint64		tick;
	Size		bytes;
	uint32	   *off;			/* strings: nstr + 1 offsets into bytes */
	char	   *bytes_buf;
	uint32		nstr;
	double	   *f8;				/* doubles: SIFT_FRAME_ROWS values */
	dlist_node	lru;
} FEntry;

/* A copy of a frame a reader keeps (palloc'd in cx), which no eviction of the cache reaches */
struct SiftF2Frame
{
	MemoryContext cx;
	FKey		key;			/* the frame the reader read last */
	bool		seen;			/* key is set */
	bool		valid;			/* the copy holds the frame of key */
	uint32	   *off;
	char	   *bytes;
	double	   *f8;
};

static HTAB *fcache = NULL;
static MemoryContext fcache_cx = NULL;
static SiftPinLru fcache_lru;
static Size fcache_cached_bytes = 0;
static FEntry funkept = {0};
static MemoryContext funkept_cx = NULL;
static MemoryContextCallback funkept_cb;

static void
funkept_gone(void *arg pg_attribute_unused())
{
	funkept = (FEntry) {0};
	funkept_cx = NULL;
}

static void
drop_funkept(void)
{
	if (funkept_cx != NULL)
	{
		MemoryContext cx = funkept_cx;

		funkept = (FEntry) {0};
		funkept_cx = NULL;
		MemoryContextDelete(cx);
	}
}

static Size
frame_entry_bytes(const FEntry *e)
{
	Size		n = sizeof(FEntry);

	if (e->f8 != NULL)
		n += SIFT_FRAME_ROWS * sizeof(double);
	else if (e->off != NULL)
		n += (Size) (e->nstr + 1) * sizeof(uint32) + (Size) e->off[e->nstr];
	return n;
}

static void
fdrop_entry(FEntry *e)
{
	FKey		key = e->key;

	fcache_cached_bytes -= Min(fcache_cached_bytes, e->bytes);
	dlist_delete(&e->lru);
	if (e->bytes_buf != NULL)
	{
		sift_cache_free(e->off);
		sift_cache_free(e->bytes_buf);
	}
	if (e->f8 != NULL)
		sift_cache_free(e->f8);
	hash_search(fcache, &key, HASH_REMOVE, NULL);
}

static FEntry *
fvictim(void)
{
	return sift_lru_first(&fcache_lru, FEntry, lru);
}

static uint64
fcache_oldest(void *ctx pg_attribute_unused())
{
	FEntry	   *e = fvictim();

	return e != NULL ? e->tick : UINT64_MAX;
}

static bool
fcache_evict_one(void *ctx pg_attribute_unused())
{
	FEntry	   *e = fvictim();

	if (e == NULL)
		return false;
	fdrop_entry(e);
	return true;
}

static void
fcache_evict_all(void *ctx pg_attribute_unused())
{
	while (fcache_evict_one(NULL))
		;
	drop_funkept();
}

static void
fcache_invalidate(uint32 hashvalue)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &fcache_lru.eligible)
	{
		FEntry	   *e = dlist_container(FEntry, lru, it.cur);

		if (sift_f2_inval_hits(e->relhash, hashvalue))
			fdrop_entry(e);
	}
}

static const SiftCacheKind fcache_kind = {"table_f2_frame_cache", fcache_oldest, fcache_evict_one, fcache_evict_all};

static void
fcache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(FKey),.entrysize = sizeof(FEntry)};

	fcache_cx = sift_cache_create_context("sift cache f2 table frames");
	ctl.hcxt = fcache_cx;
	fcache = hash_create("sift cache f2 table frames", 256, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&fcache_kind);
	register_invalidator();
}

/* The frame of column phys that the row of the granule lies in (false: the column of the row is not in a frame, or no cache is kept) and the row's place in it */
static bool
frame_key(Relation rel, const SiftF2GranuleBuf *gb, int phys, uint16 row, FKey *key, uint16 *within)
{
	SiftFrameRef ref;

	if (sift_cache_limit_bytes() == 0 || !sift_granule_frame_ref(&gb->view, phys, row, &ref))
		return false;
	memset(key, 0, sizeof(*key));
	key->granule.locator = rel->rd_locator;
	key->granule.part_gen = gb->pin->part_gen;
	key->granule.header_blk = gb->pin->desc.header_blk;
	key->granule.granule_id = gb->granule_id;
	key->col = phys;
	key->frame = ref.frame;
	*within = ref.within;
	return true;
}

/* The frame from the cache or inflated now (in the context of the cache, or funkept when over budget) */
static FEntry *
frame_get(Relation rel, const SiftF2GranuleBuf *gb, SiftCellKind kind, const FKey *key)
{
	FEntry	   *e;
	FEntry		made = {0};
	MemoryContext old;
	Size		limit;

	if (fcache == NULL)
		fcache_init();
	e = hash_search(fcache, key, HASH_FIND, NULL);
	if (e != NULL)
	{
		e->tick = sift_cache_tick();
		sift_lru_move(&fcache_lru, &e->lru, false);
		return e;
	}
	old = MemoryContextSwitchTo(fcache_cx);
	if (kind == SIFT_CELL_F8)
	{
		made.f8 = palloc(SIFT_FRAME_ROWS * sizeof(double));
		sift_granule_frame_f8(&gb->view, key->col, key->frame, made.f8);
	}
	else
		made.nstr = (uint32) sift_granule_frame_str(&gb->view, key->col, key->frame, &made.off, &made.bytes_buf);
	MemoryContextSwitchTo(old);
	made.bytes = frame_entry_bytes(&made);
	limit = sift_cache_limit_bytes() / 2;
	while (fcache_cached_bytes + made.bytes > limit && fcache_evict_one(NULL))
		;
	e = hash_search(fcache, key, HASH_ENTER, NULL);
	made.key = *key;
	made.relhash = sift_f2_rel_hash(rel);
	made.tick = sift_cache_tick();
	*e = made;
	fcache_cached_bytes += e->bytes;
	sift_lru_add(&fcache_lru, &e->lru, false);
	if (!sift_cache_commit())
	{
		drop_funkept();
		funkept_cx = AllocSetContextCreate(TopTransactionContext, "sift f2 unkept frame", ALLOCSET_SMALL_SIZES);
		funkept_cb = (MemoryContextCallback) {funkept_gone, NULL, NULL};
		MemoryContextRegisterResetCallback(funkept_cx, &funkept_cb);
		funkept = *e;
		if (e->f8 != NULL)
			funkept.f8 = memcpy(MemoryContextAlloc(funkept_cx, SIFT_FRAME_ROWS * sizeof(double)), e->f8, SIFT_FRAME_ROWS * sizeof(double));
		else if (e->off != NULL)
		{
			funkept.off = memcpy(MemoryContextAlloc(funkept_cx, (e->nstr + 1) * sizeof(uint32)), e->off, (e->nstr + 1) * sizeof(uint32));
			funkept.bytes_buf = e->off[e->nstr] > 0 ? memcpy(MemoryContextAlloc(funkept_cx, e->off[e->nstr]), e->bytes_buf, e->off[e->nstr]) : NULL;
		}
		fdrop_entry(e);
		return &funkept;
	}
	return e;
}

SiftF2Frame *
sift_f2_gcache_frame_new(MemoryContext cx)
{
	SiftF2Frame *f = MemoryContextAllocZero(cx, sizeof(SiftF2Frame));

	f->cx = cx;
	return f;
}

static void
frame_drop(SiftF2Frame *f)
{
	if (f->off != NULL)
		pfree(f->off);
	if (f->bytes != NULL)
		pfree(f->bytes);
	if (f->f8 != NULL)
		pfree(f->f8);
	f->off = NULL;
	f->bytes = NULL;
	f->f8 = NULL;
	f->valid = false;
}

/* A reader that copied a frame walks its rows: the entry goes when the reader leaves the frame, so that a statement that walks a table does not fill the cache with frames read once */
static void
frame_leave(SiftF2Frame *f)
{
	FEntry	   *e = f->valid && fcache != NULL ? hash_search(fcache, &f->key, HASH_FIND, NULL) : NULL;

	if (e != NULL)
		fdrop_entry(e);
	frame_drop(f);
}

void
sift_f2_gcache_frame_free(SiftF2Frame *f)
{
	frame_leave(f);
	pfree(f);
}

/* The reader's copy becomes the frame of the entry: the frame it held goes first, so that the copy takes its memory */
static void
frame_copy(SiftF2Frame *f, const FEntry *e)
{
	frame_drop(f);
	if (e->f8 != NULL)
		f->f8 = memcpy(MemoryContextAlloc(f->cx, SIFT_FRAME_ROWS * sizeof(double)), e->f8, SIFT_FRAME_ROWS * sizeof(double));
	else
	{
		f->off = memcpy(MemoryContextAlloc(f->cx, (e->nstr + 1) * sizeof(uint32)), e->off, (e->nstr + 1) * sizeof(uint32));
		f->bytes = memcpy(MemoryContextAlloc(f->cx, Max(e->off[e->nstr], 1)), e->bytes_buf, e->off[e->nstr]);
	}
	f->key = e->key;
	f->valid = true;
}

/*
 * Where the cell is read from: the entry of the cache for the first row of a frame, the reader's copy for the rows of the frame that follow (copied at the second, so that a reader of
 * one row, a slot of an update or a delete, copies nothing)
 */
static bool
frame_of(Relation rel, const SiftF2GranuleBuf *gb, int phys, SiftCellKind kind, uint16 row, SiftF2Frame *keep, uint16 *within, const uint32 **off, const char **bytes,
		 const double **f8)
{
	FKey		key;
	const FEntry *e;

	if (!frame_key(rel, gb, phys, row, &key, within))
		return false;
	if (keep != NULL && keep->seen && memcmp(&keep->key, &key, sizeof(key)) == 0)
	{
		if (!keep->valid)
			frame_copy(keep, frame_get(rel, gb, kind, &key));
		*off = keep->off;
		*bytes = keep->bytes;
		*f8 = keep->f8;
		return true;
	}
	if (keep != NULL)
	{
		frame_leave(keep);
		keep->key = key;
		keep->seen = true;
	}
	e = frame_get(rel, gb, kind, &key);
	*off = e->off;
	*bytes = e->bytes_buf;
	*f8 = e->f8;
	return true;
}

bool
sift_f2_gcache_cell_str(Relation rel, const SiftF2GranuleBuf *gb, int phys, uint16 row, SiftF2Frame *keep, SiftStrCell *cell)
{
	uint16		within;
	const uint32 *off;
	const char *bytes;
	const double *f8;

	if (!frame_of(rel, gb, phys, SIFT_CELL_STR, row, keep, &within, &off, &bytes, &f8))
		return false;
	*cell = (SiftStrCell) {.p = bytes + off[within],.len = off[within + 1] - off[within]};
	return true;
}

bool
sift_f2_gcache_cell_f8(Relation rel, const SiftF2GranuleBuf *gb, int phys, uint16 row, SiftF2Frame *keep, double *value)
{
	uint16		within;
	const uint32 *off;
	const char *bytes;
	const double *f8;

	if (!frame_of(rel, gb, phys, SIFT_CELL_F8, row, keep, &within, &off, &bytes, &f8))
		return false;
	*value = f8[within];
	return true;
}

typedef struct BKey
{
	RelFileLocator locator;
	uint64		part_gen;
	BlockNumber header_blk;
	uint32		blk;
} BKey;

typedef struct BEntry
{
	BKey		key;
	uint32		relhash;
	uint64		tick;
	SiftRowPackBlk *block;
	dlist_node	lru;
} BEntry;

static HTAB *bcache = NULL;
static MemoryContext bcache_cx = NULL;
static SiftRowPackBlk *bunkept = NULL;
static MemoryContext bunkept_cx = NULL;
static MemoryContextCallback bunkept_cb;
static SiftPinLru bcache_lru;

static void
bdrop_entry(BEntry *e)
{
	BKey		key = e->key;

	dlist_delete(&e->lru);
	sift_cache_free(e->block);
	hash_search(bcache, &key, HASH_REMOVE, NULL);
}

static BEntry *
bvictim(void)
{
	return sift_lru_first(&bcache_lru, BEntry, lru);
}

static uint64
bcache_oldest(void *ctx pg_attribute_unused())
{
	BEntry	   *e = bvictim();

	return e != NULL ? e->tick : UINT64_MAX;
}

static bool
bcache_evict_one(void *ctx pg_attribute_unused())
{
	BEntry	   *e = bvictim();

	if (e == NULL)
		return false;
	bdrop_entry(e);
	return true;
}

static void
bunkept_gone(void *arg pg_attribute_unused())
{
	bunkept = NULL;
	bunkept_cx = NULL;
}

static void
drop_unkept(void)
{
	SiftRowPackBlk *old = bunkept;

	bunkept = NULL;
	if (bunkept_cx != NULL)
	{
		MemoryContext cx = bunkept_cx;

		bunkept_cx = NULL;
		MemoryContextDelete(cx);
	}
	else if (old != NULL)
		sift_cache_free(old);
}

static void
bcache_evict_all(void *ctx pg_attribute_unused())
{
	while (bcache_evict_one(NULL))
		;
	drop_unkept();
}

static void
bcache_invalidate(uint32 hashvalue)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &bcache_lru.eligible)
	{
		BEntry	   *e = dlist_container(BEntry, lru, it.cur);

		if (sift_f2_inval_hits(e->relhash, hashvalue))
			bdrop_entry(e);
	}
}

static void
invalidate_all(uint32 hashvalue)
{
	gcache_invalidate(hashvalue);
	fcache_invalidate(hashvalue);
	bcache_invalidate(hashvalue);
}

static const SiftCacheKind bcache_kind = {"table_f2_row_pack_cache", bcache_oldest, bcache_evict_one, bcache_evict_all};

static void
bcache_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(BKey),.entrysize = sizeof(BEntry)};

	bcache_cx = sift_cache_create_context("sift cache f2 table row pack blocks");
	ctl.hcxt = bcache_cx;
	bcache = hash_create("sift cache f2 table row pack blocks", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	sift_cache_register(&bcache_kind);
	register_invalidator();
}

static SiftRowPackBlk *
read_block_in(MemoryContext cx, Relation rel, SiftF2PartPin *pin, uint32 blk)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftRowPackBlk *b = sift_row_pack_read_block(rel, pin->part, blk);

	MemoryContextSwitchTo(old);
	return b;
}

/* The block kept for nobody: the cache keeps none (sift.backend_cache_kb 0, or the part is not in the cache), so the block is the next call's to replace */
static const SiftRowPackBlk *
block_unkept(Relation rel, SiftF2PartPin *pin, uint32 blk)
{
	drop_unkept();
	bunkept_cx = AllocSetContextCreate(TopTransactionContext, "sift f2 unkept block", ALLOCSET_SMALL_SIZES);
	bunkept_cb = (MemoryContextCallback) {bunkept_gone, NULL, NULL};
	MemoryContextRegisterResetCallback(bunkept_cx, &bunkept_cb);
	bunkept = read_block_in(bunkept_cx, rel, pin, blk);
	return bunkept;
}

const SiftRowPackBlk *
sift_f2_gcache_row_pack_block(Relation rel, SiftF2PartPin *pin, uint32 blk)
{
	BKey		key;
	BEntry	   *e;
	SiftRowPackBlk *b;

	if (sift_cache_limit_bytes() == 0 || pin->uncached)
		return block_unkept(rel, pin, blk);
	if (bcache == NULL)
		bcache_init();
	memset(&key, 0, sizeof(key));
	key.locator = rel->rd_locator;
	key.part_gen = pin->part_gen;
	key.header_blk = pin->desc.header_blk;
	key.blk = blk;
	e = hash_search(bcache, &key, HASH_FIND, NULL);
	if (e != NULL)
	{
		e->tick = sift_cache_tick();
		sift_lru_move(&bcache_lru, &e->lru, false);
		return e->block;
	}
	b = read_block_in(bcache_cx, rel, pin, blk);
	e = hash_search(bcache, &key, HASH_ENTER, NULL);
	e->block = b;
	e->relhash = sift_f2_rel_hash(rel);
	e->tick = sift_cache_tick();
	sift_lru_add(&bcache_lru, &e->lru, false);
	if (!sift_cache_commit())
	{
		bdrop_entry(e);
		return block_unkept(rel, pin, blk);
	}
	return b;
}

void
sift_f2_gcache_forget(const RelFileLocator *locator)
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &gcache_lru)
	{
		GEntry	   *e = dlist_container(GEntry, lru, it.cur);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			drop_entry(e);
	}
	dlist_foreach_modify(it, &fcache_lru.eligible)
	{
		FEntry	   *e = dlist_container(FEntry, lru, it.cur);

		if (RelFileLocatorEquals(e->key.granule.locator, *locator))
			fdrop_entry(e);
	}
	dlist_foreach_modify(it, &bcache_lru.eligible)
	{
		BEntry	   *e = dlist_container(BEntry, lru, it.cur);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			bdrop_entry(e);
	}
}

bool
sift_f2_locate_cached_read(Relation rel, SiftF2Store *store, uint64 tid, SiftF2Loc *loc)
{
	return sift_f2_locate_checked(rel, store, tid, NULL, NULL, loc, NULL);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_locate_ref);
Datum
sift_test_f2_locate_ref(PG_FUNCTION_ARGS)
{
	Relation	rel = table_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	ItemPointer tid = (ItemPointer) PG_GETARG_POINTER(1);
	SiftF2Loc	loc;
	bool		found;

	sift_tbl_require(rel);
	found = sift_f2_locate_published(rel, sift_f2_store_open(rel), sift_tbl_tid_pack(tid), &loc);

	if (found)
		sift_f2_gbuf_unref(loc.gb);
	table_close(rel, AccessShareLock);
	PG_RETURN_BOOL(found);
}

PG_FUNCTION_INFO_V1(sift_test_f2_wait_meta_cleanup);
Datum
sift_test_f2_wait_meta_cleanup(PG_FUNCTION_ARGS)
{
	Relation	rel = table_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	Buffer		buf;

	sift_tbl_require(rel);
	buf = sift_blk_pin(rel, SIFT_METAPAGE_BLKNO);
	LockBufferForCleanup(buf);
	UnlockReleaseBuffer(buf);
	table_close(rel, AccessShareLock);
	PG_RETURN_BOOL(true);
}

PG_FUNCTION_INFO_V1(sift_test_f2_gcache_refs);
Datum
sift_test_f2_gcache_refs(PG_FUNCTION_ARGS)
{
	dlist_iter	it;
	int64		refs = 0;

	dlist_foreach(it, &gcache_lru)
		refs += dlist_container(GEntry, lru, it.cur)->gb->refcnt - 1;
	PG_RETURN_INT64(refs);
}
#endif
