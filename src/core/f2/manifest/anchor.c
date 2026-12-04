#include "core/host.h"

#include "core/cache_lru.h"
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
	SiftCacheLruNode node;
	SiftColDeltaAnchor anchor;
} AnchorMemo;

static uint64 anchor_oldest(void);
static const SiftCacheKind anchor_kind = {"manifest_anchor", anchor_oldest, sift_mf_anchor_evict, sift_manifest_anchor_forget};
static SiftCacheLru anchors = SIFT_CACHE_LRU("sift cache manifest anchors", AnchorKey, AnchorMemo, node, NULL, &anchor_kind);

static uint64
anchor_oldest(void)
{
	return sift_cache_lru_oldest(&anchors);
}

bool
sift_mf_anchor_evict(void)
{
	return sift_cache_lru_evict(&anchors);
}

bool
sift_mf_anchor_get(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor *out)
{
	AnchorKey	key = {.part_id = entry->part_id,.gen = entry->manifest_gen,.loc = *loc,.blk = entry->manifest_blk};
	AnchorMemo *m = sift_cache_lru_find(&anchors, &key);

	if (m == NULL)
		return false;
	*out = m->anchor;
	sift_cache_lru_touch(&anchors, m);
	return true;
}

void
sift_mf_anchor_put(const RelFileLocator *loc, const SiftPartitionEntry *entry, SiftColDeltaAnchor a)
{
	AnchorKey	key = {.part_id = entry->part_id,.gen = entry->manifest_gen,.loc = *loc,.blk = entry->manifest_blk};

	if (entry->manifest_gen == 0 || !sift_cache_room(sizeof(AnchorMemo)))
		return;
	((AnchorMemo *) sift_cache_lru_enter(&anchors, &key))->anchor = a;
	if (!sift_cache_commit())
		sift_manifest_anchor_forget();
}
