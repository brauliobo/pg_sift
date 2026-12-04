#include "postgres.h"

#include "utils/hsearch.h"

#include "col/f2/scope/int.h"
#include "core/cache_slot.h"
#include "core/cachebudget.h"
#include "core/visibility/snapkey.h"

typedef struct GoneCache
{
	SiftCacheSlot slot;
	RelFileLocator locator;
	uint64		version;
	uint64		gen;
	SiftSnapVisKey vis;
	int			ord;
	int			leaf;
	uint32		path_meas;
	SiftScopeNeedMask need;
	HTAB	   *cubes;
} GoneCache;

typedef struct GoneKey
{
	int64		key;
	int64		lo;
	int64		hi;
	bool		all;
	bool		hi_open;
} GoneKey;

typedef struct GoneEntry
{
	GoneKey		k;
	MemoryContext cx;			/* of cube, a child of its cache's; NULL with no cube */
	SiftScopeCubeAcc *cube;
} GoneEntry;

static GoneCache gone_cache[4];
static const SiftPinCache gone_pool = SIFT_PIN_CACHE(gone_cache, NULL);
static SiftCacheCounts gone_counts;

static uint64
gone_cache_oldest(void)
{
	return sift_pin_cache_oldest(&gone_pool);
}

static bool
gone_cache_evict(void)
{
	return sift_pin_cache_evict_one(&gone_pool);
}

static void
gone_cache_clear(void)
{
	sift_pin_cache_drop_all(&gone_pool);
}

static Size
gone_cache_bytes(void)
{
	return sift_pin_cache_bytes(&gone_pool);
}

static GoneKey
gone_key(int64 key, SiftScopeSpan span)
{
	GoneKey		gk;

	memset(&gk, 0, sizeof(gk));
	gk.key = key;
	gk.all = span.all;
	if (!span.all)
	{
		gk.lo = span.lo;
		gk.hi = span.hi;
		gk.hi_open = span.hi_open;
	}
	return gk;
}

static bool
need_covers(SiftScopeNeedMask have, SiftScopeNeedMask want)
{
	return (have.meas_mask & want.meas_mask) == want.meas_mask &&
		(have.dim_mask & want.dim_mask) == want.dim_mask &&
		(have.map_mask & want.map_mask) == want.map_mask;
}

static bool
need_equal(SiftScopeNeedMask a, SiftScopeNeedMask b)
{
	return a.meas_mask == b.meas_mask && a.dim_mask == b.dim_mask && a.map_mask == b.map_mask;
}

static bool
gone_cache_matches(const GoneCache *c, const SiftF2ScopeParts *p, bool exact_need)
{
	if (!sift_cache_slot_live(&c->slot) || !RelFileLocatorEquals(c->locator, p->rel->rd_locator) ||
		c->version != p->mr.version || c->gen != p->pair_gen ||
		c->ord != p->sc->ord || c->leaf != p->excl_leaf || c->path_meas != p->path_meas)
		return false;
	if (exact_need ? !need_equal(c->need, p->need) : !need_covers(c->need, p->need))
		return false;
	return sift_snap_vis_equal(&c->vis, p->snap);
}

static GoneCache *
gone_cache_find_put(const SiftF2ScopeParts *p)
{
	for (int i = 0; i < lengthof(gone_cache); i++)
		if (gone_cache_matches(&gone_cache[i], p, true))
			return &gone_cache[i];
	return NULL;
}

static GoneCache *
gone_cache_find_entry(const SiftF2ScopeParts *p, const GoneKey *gk, const GoneEntry **entry)
{
	for (int i = 0; i < lengthof(gone_cache); i++)
	{
		GoneCache  *c = &gone_cache[i];
		const GoneEntry *e;

		if (!gone_cache_matches(c, p, false))
			continue;
		e = hash_search(c->cubes, gk, HASH_FIND, NULL);
		if (e != NULL)
		{
			*entry = e;
			sift_cache_counted(&gone_counts, true);
			return c;
		}
	}
	sift_cache_counted(&gone_counts, false);
	return NULL;
}

/* A cache of the exclusions of the scan of p, built whole before it takes a slot; NULL when every slot is pinned */
static GoneCache *
gone_cache_new(const SiftF2ScopeParts *p)
{
	MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope exclusions");
	const Size	xidbytes = sift_snap_vis_bytes(p->snap);
	const SiftSnapVisKey vis = sift_snap_vis_copy(p->snap, xidbytes > 0 ? MemoryContextAlloc(cx, xidbytes) : NULL);
	HASHCTL		ctl = {.keysize = sizeof(GoneKey),.entrysize = sizeof(GoneEntry),.hcxt = cx};
	HTAB	   *cubes = hash_create("sift scope exclusions", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	GoneCache  *c = (GoneCache *) sift_pin_cache_claim(&gone_pool);

	if (c == NULL)
	{
		sift_cache_delete_context(cx);
		return NULL;
	}
	sift_cache_adopt(cx);
	sift_pin_cache_fill(&c->slot, cx);
	c->locator = p->rel->rd_locator;
	c->version = p->mr.version;
	c->gen = p->pair_gen;
	c->vis = vis;
	c->ord = p->sc->ord;
	c->leaf = p->excl_leaf;
	c->path_meas = p->path_meas;
	c->need = p->need;
	c->cubes = cubes;
	return c;
}

void
sift_f2s_gone_cache_put(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, const SiftScopeCubeAcc *cube)
{
	static const SiftCacheKind kind = {"scope_exclusions", gone_cache_oldest, gone_cache_evict, gone_cache_clear, &gone_counts, gone_cache_bytes};
	static bool registered;
	GoneCache  *c;
	GoneEntry  *e;
	GoneKey		gk = gone_key(key, span);
	MemoryContext cx = NULL,
				old;
	SiftScopeCubeAcc *copy = NULL;
	bool		found;

	if (!registered)
	{
		sift_cache_register(&kind);
		registered = true;
	}
	if (!sift_cache_room(cube != NULL ? sift_scube_bytes(cube) : sizeof(GoneEntry)) ||
		((c = gone_cache_find_put(p)) == NULL && (c = gone_cache_new(p)) == NULL))
		return;
	if (cube != NULL)
	{
		cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope cube");
		old = MemoryContextSwitchTo(cx);
		copy = palloc(sizeof(*copy));
		sift_scube_copy(copy, cube);
		MemoryContextSwitchTo(old);
	}
	e = hash_search(c->cubes, &gk, HASH_ENTER, &found);
	if (found && e->cx != NULL)
		sift_cache_delete_context(e->cx);
	e->cx = cx;
	e->cube = copy;
	if (cx != NULL)
		MemoryContextSetParent(cx, c->slot.cx);
	c->slot.used = sift_cache_tick();
	if (!sift_cache_commit())
		sift_pin_cache_drop(&gone_pool, &c->slot);
}

bool
sift_f2s_gone_cache_has(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span)
{
	const GoneKey gk = gone_key(key, span);
	const GoneEntry *e = NULL;
	GoneCache  *c = gone_cache_find_entry(p, &gk, &e);

	if (c == NULL)
		return false;
	c->slot.used = sift_cache_tick();
	return true;
}

bool
sift_f2s_gone_cache_get(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, SiftScopeCubeAcc *out, SiftScopeGone *result)
{
	const GoneKey gk = gone_key(key, span);
	const GoneEntry *e = NULL;
	GoneCache  *c = gone_cache_find_entry(p, &gk, &e);

	SIFT_XS_CACHE(gone, c != NULL);
	if (c == NULL)
		return false;
	c->slot.used = sift_cache_tick();
	*result = e->cube != NULL ? SIFT_GONE_ROWS : SIFT_GONE_NONE;
	if (e->cube != NULL)
		sift_scube_copy(out, e->cube);
	return true;
}
