#include "postgres.h"

#include "utils/hsearch.h"

#include "col/f2/scope/int.h"
#include "core/cachebudget.h"

typedef struct GoneCache
{
	RelFileLocator locator;
	uint64		version;
	uint64		gen;
	SnapshotData snap;
	int			ord;
	int			leaf;
	uint32		path_meas;
	SiftScopeNeedMask need;
	uint64		used;
	MemoryContext cx;
	HTAB	   *cubes;
} GoneCache;

typedef struct GoneKey
{
	int64		key;
	int64		lo;
	int64		hi;
	bool		all;
} GoneKey;

typedef struct GoneEntry
{
	GoneKey		k;
	SiftScopeCubeAcc *cube;
} GoneEntry;

static GoneCache gone_cache[4];

static void
gone_cache_drop(GoneCache *c)
{
	if (c->cx != NULL)
		sift_cache_delete_context(c->cx);
	*c = (GoneCache) {0};
}

static GoneCache *
gone_cache_oldest_slot(bool vacant)
{
	GoneCache  *oldest = NULL;

	for (int i = 0; i < lengthof(gone_cache); i++)
	{
		GoneCache  *c = &gone_cache[i];

		if (c->used == 0)
		{
			if (vacant)
				return c;
		}
		else if (oldest == NULL || c->used < oldest->used)
			oldest = c;
	}
	return oldest;
}

static uint64
gone_cache_oldest(void)
{
	const GoneCache *c = gone_cache_oldest_slot(false);

	return c != NULL ? c->used : UINT64_MAX;
}

static bool
gone_cache_evict(void)
{
	GoneCache  *c = gone_cache_oldest_slot(false);

	if (c == NULL)
		return false;
	gone_cache_drop(c);
	return true;
}

static void
gone_cache_clear(void)
{
	for (int i = 0; i < lengthof(gone_cache); i++)
		gone_cache_drop(&gone_cache[i]);
}

static bool
same_xids(const TransactionId *a, const TransactionId *b, uint32 n)
{
	return n == 0 || memcmp(a, b, n * sizeof(TransactionId)) == 0;
}

static bool
same_visibility(const SnapshotData *a, Snapshot b)
{
	return a->xmin == b->xmin && a->xmax == b->xmax && a->xcnt == b->xcnt && a->suboverflowed == b->suboverflowed &&
		same_xids(a->xip, b->xip, b->xcnt) && (a->suboverflowed || (a->subxcnt == b->subxcnt && same_xids(a->subxip, b->subxip, b->subxcnt)));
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
	if (c->used == 0 || !RelFileLocatorEquals(c->locator, p->rel->rd_locator) ||
		c->version != p->mr.version || c->gen != p->pair_gen ||
		c->ord != p->sc->ord || c->leaf != p->excl_leaf || c->path_meas != p->path_meas)
		return false;
	if (exact_need ? !need_equal(c->need, p->need) : !need_covers(c->need, p->need))
		return false;
	return same_visibility(&c->snap, p->snap);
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
			return c;
		}
	}
	return NULL;
}

void
sift_f2s_gone_cache_put(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, const SiftScopeCubeAcc *cube)
{
	static const SiftCacheKind kind = {"scope_exclusions", gone_cache_oldest, gone_cache_evict, gone_cache_clear};
	static bool registered;
	GoneCache  *c;
	GoneEntry  *e;
	GoneKey		gk = gone_key(key, span);
	MemoryContext cx,
				old;
	SiftScopeCubeAcc *copy = NULL;

	if (!registered)
	{
		sift_cache_register(&kind);
		registered = true;
	}
	if (!sift_cache_room(cube != NULL ? sift_scube_bytes(cube) : sizeof(GoneEntry)))
		return;
	c = gone_cache_find_put(p);
	if (c == NULL)
	{
		HASHCTL		ctl;
		Snapshot	snap = p->snap;
		const Size	topbytes = snap->xcnt * sizeof(TransactionId);
		const Size	subbytes = snap->suboverflowed ? 0 : snap->subxcnt * sizeof(TransactionId);
		SnapshotData saved = {.xmin = snap->xmin,.xmax = snap->xmax,.xcnt = snap->xcnt,.subxcnt = snap->subxcnt,.suboverflowed = snap->suboverflowed};

		c = gone_cache_oldest_slot(true);
		gone_cache_drop(c);
		cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope exclusions");
		saved.xip = topbytes > 0 ? memcpy(MemoryContextAlloc(cx, topbytes), snap->xip, topbytes) : NULL;
		saved.subxip = subbytes > 0 ? memcpy(MemoryContextAlloc(cx, subbytes), snap->subxip, subbytes) : NULL;
		ctl = (HASHCTL) {.keysize = sizeof(GoneKey),.entrysize = sizeof(GoneEntry),.hcxt = cx};
		*c = (GoneCache) {.locator = p->rel->rd_locator,.version = p->mr.version,.gen = p->pair_gen,.snap = saved,
			.ord = p->sc->ord,.leaf = p->excl_leaf,.path_meas = p->path_meas,.need = p->need,.cx = cx,
			.cubes = hash_create("sift scope exclusions", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT)};
		c->used = sift_cache_tick();
		sift_cache_adopt(cx);
	}
	if (cube != NULL)
	{
		cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope cube");
		old = MemoryContextSwitchTo(cx);
		copy = palloc(sizeof(*copy));
		sift_scube_copy(copy, cube);
		MemoryContextSwitchTo(old);
	}
	e = hash_search(c->cubes, &gk, HASH_ENTER, NULL);
	e->cube = copy;
	if (copy != NULL)
		MemoryContextSetParent(cx, c->cx);
	c->used = sift_cache_tick();
	if (!sift_cache_commit())
		gone_cache_drop(c);
}

bool
sift_f2s_gone_cache_has(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span)
{
	const GoneKey gk = gone_key(key, span);
	const GoneEntry *e = NULL;
	GoneCache  *c = gone_cache_find_entry(p, &gk, &e);

	if (c == NULL)
		return false;
	c->used = sift_cache_tick();
	return true;
}

bool
sift_f2s_gone_cache_get(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, SiftScopeCubeAcc *out, SiftScopeGone *result)
{
	const GoneKey gk = gone_key(key, span);
	const GoneEntry *e = NULL;
	GoneCache  *c = gone_cache_find_entry(p, &gk, &e);

	if (c == NULL)
		return false;
	c->used = sift_cache_tick();
	*result = e->cube != NULL ? SIFT_GONE_ROWS : SIFT_GONE_NONE;
	if (e->cube != NULL)
		sift_scube_copy(out, e->cube);
	return true;
}
