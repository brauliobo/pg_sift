#include "core/host.h"

#include "lib/ilist.h"
#include "utils/hsearch.h"

#include "core/cachebudget.h"
#include "core/f2/manifest/int.h"

/* A list page is written once, under a generation no other page has, and replaced by a page of a new one: the anchor of an entry is what the backend read from its page, until the entry changes */
typedef struct AnchorKey
{
	uint64		part_id;
	uint64		gen;
	RelFileLocator loc;
	BlockNumber blk;
} AnchorKey;

typedef struct AnchorMemo
{
	AnchorKey	key;
	dlist_node	lru;
	uint64		tick;
	SiftColDeltaAnchor anchor;
} AnchorMemo;

static HTAB *anchors;
static bool anchor_registered;
static dlist_head anchor_lru = DLIST_STATIC_INIT(anchor_lru);

static uint64
anchor_oldest(void)
{
	return dlist_is_empty(&anchor_lru) ? UINT64_MAX : dlist_head_element(AnchorMemo, lru, &anchor_lru)->tick;
}

bool
sift_mf_anchor_evict(void)
{
	AnchorMemo *m;

	if (dlist_is_empty(&anchor_lru))
		return false;
	m = dlist_head_element(AnchorMemo, lru, &anchor_lru);
	dlist_delete(&m->lru);
	hash_search(anchors, &m->key, HASH_REMOVE, NULL);
	if (dlist_is_empty(&anchor_lru))
	{
		sift_cache_destroy_hash(anchors);
		anchors = NULL;
	}
	return true;
}

static const SiftCacheKind anchor_kind = {"manifest_anchor", anchor_oldest, sift_mf_anchor_evict, sift_manifest_anchor_forget};

static void
anchor_init(void)
{
	HASHCTL		ctl = {.keysize = sizeof(AnchorKey),.entrysize = sizeof(AnchorMemo),.hcxt = sift_cache_root_context()};

	anchors = hash_create("sift manifest anchors", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	if (!anchor_registered)
		sift_cache_register(&anchor_kind);
	anchor_registered = true;
}

bool
sift_mf_anchor_get(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor *out)
{
	AnchorKey	key = {.part_id = entry->part_id,.gen = entry->manifest_gen,.loc = *loc,.blk = entry->manifest_blk};
	AnchorMemo *m = anchors != NULL ? hash_search(anchors, &key, HASH_FIND, NULL) : NULL;

	if (m == NULL)
		return false;
	*out = m->anchor;
	m->tick = sift_cache_tick();
	dlist_move_tail(&anchor_lru, &m->lru);
	return true;
}

void
sift_mf_anchor_put(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor a)
{
	AnchorKey	key = {.part_id = entry->part_id,.gen = entry->manifest_gen,.loc = *loc,.blk = entry->manifest_blk};
	AnchorMemo *m;

	if (entry->manifest_gen == 0 || !sift_cache_room(sizeof(AnchorMemo)))
		return;
	if (anchors == NULL)
		anchor_init();
	m = hash_search(anchors, &key, HASH_ENTER, NULL);
	m->anchor = a;
	m->tick = sift_cache_tick();
	dlist_push_tail(&anchor_lru, &m->lru);
	if (!sift_cache_commit())
		sift_manifest_anchor_forget();
}
