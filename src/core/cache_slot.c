/*
 * core/cache_slot.c - pinned and stale entries of the backend caches (core/cache_slot.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"

#include "core/cache_slot.h"
#include "core/cachebudget.h"

#ifdef SIFT_TESTING
uint64		sift_test_victim_visits;
#endif

typedef struct SiftSlotPin
{
	SiftCachePin pin;
	SiftPinCache *cache;
	SiftCacheSlot *slot;
} SiftSlotPin;

static SiftCacheSlot *
sift_pin_cache_at(SiftPinCache *c, int i)
{
	return (SiftCacheSlot *) ((char *) c->slots + (Size) i * c->stride);
}

void
sift_pin_cache_drop(SiftPinCache *c, SiftCacheSlot *s)
{
	if (!s->in_use)
		return;
	if (s->pins > 0)
	{
		s->stale = true;
		return;
	}
	dlist_delete(&s->node);
	if (c->release != NULL)
	{
		c->release(s);
		return;
	}
	if (s->cx != NULL)
		sift_cache_delete_context(s->cx);
	memset(s, 0, c->stride);
}

SiftCacheSlot *
sift_pin_cache_victim(SiftPinCache *c)
{
#ifdef SIFT_TESTING
	sift_test_victim_visits++;
#endif
	return sift_lru_first(&c->lru, SiftCacheSlot, node);
}

uint64
sift_pin_cache_oldest(void *ctx)
{
	const SiftCacheSlot *s = sift_pin_cache_victim(ctx);

	return s != NULL ? s->used : UINT64_MAX;
}

bool
sift_pin_cache_evict_one(void *ctx)
{
	SiftPinCache *c = ctx;
	SiftCacheSlot *s = sift_pin_cache_victim(c);

	if (s != NULL)
		sift_pin_cache_drop(c, s);
	return s != NULL;
}

void
sift_pin_cache_drop_all(void *ctx)
{
	SiftPinCache *c = ctx;

	for (int i = 0; i < c->n; i++)
		sift_pin_cache_drop(c, sift_pin_cache_at(c, i));
}

void
sift_pin_cache_drop_if(SiftPinCache *c, bool (*hit) (const SiftCacheSlot *s, const void *arg), const void *arg)
{
	for (int i = 0; i < c->n; i++)
	{
		SiftCacheSlot *s = sift_pin_cache_at(c, i);

		if (s->in_use && hit(s, arg))
			sift_pin_cache_drop(c, s);
	}
}

Size
sift_pin_cache_bytes(void *ctx)
{
	SiftPinCache *c = ctx;
	Size		bytes = 0;

	for (int i = 0; i < c->n; i++)
		bytes += sift_cache_cx_bytes(sift_pin_cache_at(c, i)->cx);
	return bytes;
}

SiftCacheSlot *
sift_pin_cache_claim(SiftPinCache *c)
{
	SiftCacheSlot *s;

	for (int i = 0; i < c->n; i++)
		if (!(s = sift_pin_cache_at(c, i))->in_use)
			return s;
	if ((s = sift_pin_cache_victim(c)) != NULL)
		sift_pin_cache_drop(c, s);
	return s;
}

SiftCacheSlot *
sift_pin_cache_replace(SiftPinCache *c, bool (*same) (const SiftCacheSlot *s, const void *key), const void *key)
{
	sift_pin_cache_drop_if(c, same, key);
	return sift_pin_cache_claim(c);
}

void
sift_pin_cache_touch(SiftPinCache *c, SiftCacheSlot *s)
{
	s->used = sift_cache_tick();
	sift_lru_move(&c->lru, &s->node, s->pins != 0);
}

void
sift_pin_cache_fill(SiftPinCache *c, SiftCacheSlot *s, MemoryContext cx)
{
	*s = (SiftCacheSlot) {.cx = cx,.used = sift_cache_tick(),.in_use = true};
	sift_lru_add(&c->lru, &s->node, false);
}

static void
release_slot(void *arg)
{
	SiftSlotPin *pin = arg;
	SiftCacheSlot *s = pin->slot;

	SIFT_INVARIANT(s->pins > 0, "sift: a cache entry unpinned more often than pinned");
	if (--s->pins == 0)
	{
		if (s->stale)
			sift_pin_cache_drop(pin->cache, s);
		else
			sift_pin_cache_touch(pin->cache, s);
	}
}

static void
pin_gone(void *arg)
{
	sift_pin_cache_unpin(arg);
}

void
sift_cache_pin_register(SiftCachePin *pin, MemoryContext reader, void (*release) (void *), void *arg)
{
	*pin = (SiftCachePin) {.cb = {.func = pin_gone,.arg = pin},.release = release,.arg = arg};
	MemoryContextRegisterResetCallback(reader, &pin->cb);
}

SiftCachePin *
sift_pin_cache_pin(SiftPinCache *c, SiftCacheSlot *s, MemoryContext reader)
{
	SiftSlotPin *pin = MemoryContextAlloc(reader, sizeof(*pin));

	pin->cache = c;
	pin->slot = s;
	sift_cache_pin_register(&pin->pin, reader, release_slot, pin);
	s->pins++;
	sift_pin_cache_touch(c, s);
	return &pin->pin;
}

void
sift_pin_cache_unpin(SiftCachePin *pin)
{
	void		(*release) (void *) = pin->release;

	if (release != NULL)
	{
		pin->release = NULL;
		release(pin->arg);
	}
}

/* Keys can have several live owners. The newest shadows earlier bindings until its context goes. */
static dlist_head *
bindings(SiftRegistry *reg, void *entry)
{
	return (dlist_head *) ((char *) entry + reg->offset);
}

void
sift_registry_add(SiftRegistry *reg, const void *key, Size keysize, SiftRegistryLink *link, void *value)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, registry_add_visits, count));
	bool		found;
	void	   *entry;
	dlist_head *head;

	if (reg->table == NULL)
	{
		HASHCTL		ctl = {.keysize = keysize,.entrysize = MAXALIGN(keysize) + sizeof(dlist_head),.hcxt = sift_cache_root_context()};

		reg->offset = MAXALIGN(keysize);
		reg->table = hash_create("sift context bindings", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(reg->table, key, HASH_ENTER, &found);
	head = bindings(reg, entry);
	if (!found)
		dlist_init(head);
	link->value = value;
	dlist_push_head(head, &link->node);
}

void *
sift_registry_find(SiftRegistry *reg, const void *key)
{
	void	   *entry = reg->table ? hash_search(reg->table, key, HASH_FIND, NULL) : NULL;

	return entry ? dlist_head_element(SiftRegistryLink, node, bindings(reg, entry))->value : NULL;
}

void
sift_registry_remove(SiftRegistry *reg, const void *key, SiftRegistryLink *link)
{
	bool		last = link->node.next == link->node.prev;

	dlist_delete(&link->node);
	if (last)
	{
		hash_search(reg->table, key, HASH_REMOVE, NULL);
		if (hash_get_num_entries(reg->table) == 0)
		{
			sift_cache_destroy_hash(reg->table);
			reg->table = NULL;
		}
	}
}
