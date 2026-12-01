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
	SiftScopeSpan span;
	uint32		path_meas;
	uint64		used;
	MemoryContext cx;
	HTAB	   *cubes;
} GoneCache;

typedef struct GoneEntry
{
	int64		key;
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

static GoneCache *
gone_cache_find(const SiftF2ScopeParts *p)
{
	for (int i = 0; i < lengthof(gone_cache); i++)
	{
		GoneCache  *c = &gone_cache[i];

		if (c->used != 0 && RelFileLocatorEquals(c->locator, p->rel->rd_locator) && c->version == p->mr.version && c->gen == p->pair_gen &&
			c->ord == p->sc->ord && c->leaf == p->excl_leaf && c->path_meas == p->path_meas && c->span.all == p->gone_span.all &&
			(c->span.all || (c->span.lo == p->gone_span.lo && c->span.hi == p->gone_span.hi)) && same_visibility(&c->snap, p->snap))
			return c;
	}
	return NULL;
}

void
sift_f2s_gone_cache_put(const SiftF2ScopeParts *p, int64 key, const SiftScopeCubeAcc *cube)
{
	static const SiftCacheKind kind = {"scope_exclusions", gone_cache_oldest, gone_cache_evict, gone_cache_clear};
	static bool registered;
	GoneCache  *c;
	GoneEntry  *e;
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
	c = gone_cache_find(p);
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
		ctl = (HASHCTL) {.keysize = sizeof(int64),.entrysize = sizeof(GoneEntry),.hcxt = cx};
		*c = (GoneCache) {.locator = p->rel->rd_locator,.version = p->mr.version,.gen = p->pair_gen,.snap = saved,
			.ord = p->sc->ord,.leaf = p->excl_leaf,.span = p->gone_span,.path_meas = p->path_meas,.cx = cx,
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
	e = hash_search(c->cubes, &key, HASH_ENTER, NULL);
	e->cube = copy;
	if (copy != NULL)
		MemoryContextSetParent(cx, c->cx);
	c->used = sift_cache_tick();
	if (!sift_cache_commit())
		gone_cache_drop(c);
}

bool
sift_f2s_gone_cache_get(const SiftF2ScopeParts *p, int64 key, SiftScopeCubeAcc *out, SiftScopeGone *result)
{
	GoneCache  *c = gone_cache_find(p);
	const GoneEntry *e = c != NULL ? hash_search(c->cubes, &key, HASH_FIND, NULL) : NULL;

	if (e == NULL)
		return false;
	c->used = sift_cache_tick();
	*result = e->cube != NULL ? SIFT_GONE_ROWS : SIFT_GONE_NONE;
	if (e->cube != NULL)
		sift_scube_copy(out, e->cube);
	return true;
}
