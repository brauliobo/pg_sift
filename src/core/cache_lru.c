/*
 * core/cache_lru.c - a backend cache of entries by key, least recently used first (core/cache_lru.h).
 */
#include "core/host.h"

#include "core/cache_lru.h"

static SiftCacheLruNode *
node_of(const SiftCacheLru *c, void *entry)
{
	return (SiftCacheLruNode *) ((char *) entry + c->node_off);
}

static void *
entry_of(const SiftCacheLru *c, dlist_node *n)
{
	return (char *) n - offsetof(SiftCacheLruNode, lru) - c->node_off;
}

void *
sift_cache_lru_find(SiftCacheLru *c, const void *key)
{
	return c->htab != NULL ? hash_search(c->htab, key, HASH_FIND, NULL) : NULL;
}

void
sift_cache_lru_touch(SiftCacheLru *c, void *entry)
{
	SiftCacheLruNode *n = node_of(c, entry);

	n->used = sift_cache_tick();
	dlist_move_tail(&c->lru, &n->lru);
}

MemoryContext
sift_cache_lru_context(SiftCacheLru *c)
{
	if (c->cx == NULL)
	{
		c->cx = sift_cache_create_context(c->name);
		dlist_init(&c->lru);
		sift_cache_register(c->kind);
	}
	return c->cx;
}

void *
sift_cache_lru_enter(SiftCacheLru *c, const void *key)
{
	void	   *entry;
	bool		found;

	if (c->htab == NULL)
	{
		HASHCTL		ctl = {.keysize = c->keysize,.entrysize = c->entrysize,.hcxt = sift_cache_lru_context(c)};

		c->htab = hash_create(c->htab_name != NULL ? c->htab_name : c->name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(c->htab, key, HASH_ENTER, &found);
	if (found)
	{
		if (c->drop != NULL)
			c->drop(entry);
		dlist_delete(&node_of(c, entry)->lru);
	}
	memset((char *) entry + c->keysize, 0, c->entrysize - c->keysize);
	dlist_push_tail(&c->lru, &node_of(c, entry)->lru);
	node_of(c, entry)->used = sift_cache_tick();
	return entry;
}

void
sift_cache_lru_remove(SiftCacheLru *c, void *entry)
{
	if (c->drop != NULL)
		c->drop(entry);
	dlist_delete(&node_of(c, entry)->lru);
	hash_search(c->htab, entry, HASH_REMOVE, NULL);
	if (dlist_is_empty(&c->lru))
	{
		sift_cache_destroy_hash(c->htab);
		c->htab = NULL;
	}
}

static void *
lru_victim(SiftCacheLru *c)
{
	void	   *entry;

	if (c->htab == NULL || dlist_is_empty(&c->lru))
		return NULL;
	entry = entry_of(c, dlist_head_node(&c->lru));
	return c->hold_in_xact && sift_cache_used_in_xact(node_of(c, entry)->used) ? NULL : entry;
}

uint64
sift_cache_lru_oldest(void *ctx)
{
	void	   *entry = lru_victim(ctx);

	return entry ? node_of(ctx, entry)->used : UINT64_MAX;
}

bool
sift_cache_lru_evict(void *ctx)
{
	void	   *entry = lru_victim(ctx);

	if (entry == NULL)
		return false;
	sift_cache_lru_remove(ctx, entry);
	return true;
}

void
sift_cache_lru_clear(void *ctx)
{
	while (sift_cache_lru_evict(ctx))
		;
}
