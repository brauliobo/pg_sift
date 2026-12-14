#include "postgres.h"
#include "core/bounds.h"

#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "col/f1/seg/int.h"
#include "col/keystore/int.h"

static HTAB *cache;
static SiftPinLru idle;

static uint64
oldest(void *ctx pg_attribute_unused())
{
	CachedRun  *r = sift_lru_first(&idle, CachedRun, node);

	return r ? r->used : UINT64_MAX;
}

static bool
evict(void *ctx pg_attribute_unused())
{
	CachedRun  *r = sift_lru_first(&idle, CachedRun, node);

	if (!r)
		return false;
	dlist_delete(&r->node);
	sift_cache_delete_context(r->dict->mcxt);
	hash_search(cache, &r->key, HASH_REMOVE, NULL);
	return true;
}

static const SiftCacheKind runs_kind = {"col_keystore_view", oldest, evict, NULL};

static void
unpin(void *arg)
{
	KeyStoreView *v = arg;
	CachedRun  *r = v->pin;

	if (r && --r->pins == 0)
	{
		r->used = sift_cache_tick();
		sift_lru_add(&idle, &r->node, false);
	}
	v->pin = NULL;
}

KeyStoreView *
kview_open(uint64 epoch)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift key view", ALLOCSET_SMALL_SIZES);
	KeyStoreView *v = MemoryContextAllocZero(cx, sizeof(*v));

	v->cx = cx;
	v->epoch = epoch;
	v->cleanup = (MemoryContextCallback) {unpin, v, NULL};
	MemoryContextRegisterResetCallback(v->cx, &v->cleanup);
	return v;
}

void
kview_release(KeyStoreView *v)
{
	sift_cache_delete_context(v->cx);
}

SiftCDict *
kview_get(KeyStoreView *v, RunKey key)
{
	CachedRun  *r;

	if (v->pin && v->pin->key.gen == key.gen)
		return v->pin->dict;
	unpin(v);
	if (v->local)
	{
		if (v->local_gen == key.gen)
			return v->local;
		sift_cache_delete_context(v->local->mcxt);
		v->local = NULL;
	}
	r = cache ? hash_search(cache, &key, HASH_FIND, NULL) : NULL;
	if (!r)
		return NULL;
	if (r->pins++ == 0)
		dlist_delete(&r->node);
	v->pin = r;
	return r->dict;
}

void
kview_put(KeyStoreView *v, RunKey key, SiftCDict *dict, bool admitted)
{
	CachedRun  *r;

	sift_phase_visit(sift_resource_id(col_keystore_lookup, kview_put_visits, count));
	if (admitted)
	{
		if (!cache)
		{
			HASHCTL		ctl = {.keysize = sizeof(key), .entrysize = sizeof(CachedRun), .hcxt = sift_cache_root_context()};

			cache = hash_create("sift key runs", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			sift_cache_register(&runs_kind);
		}
		r = hash_search(cache, &key, HASH_ENTER, NULL);
		*r = (CachedRun) {.key = key, .dict = dict, .pins = 1};
		v->pin = r;
		sift_cache_adopt(dict->mcxt);
		if (sift_cache_commit())
			return;
		v->pin = NULL;
		hash_search(cache, &key, HASH_REMOVE, NULL);
		sift_cache_adopt_in(dict->mcxt, v->cx);
	}
	v->local = dict;
	v->local_gen = key.gen;
}
