/*
 * core/cache_slot.c - pinned and stale entries of the backend caches (core/cache_slot.h).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "core/cache_slot.h"
#include "core/cachebudget.h"

typedef struct SiftSlotPin
{
	SiftCachePin pin;
	const SiftPinCache *cache;
	SiftCacheSlot *slot;
} SiftSlotPin;

static SiftCacheSlot *
sift_pin_cache_at(const SiftPinCache *c, int i)
{
	return (SiftCacheSlot *) ((char *) c->slots + (Size) i * c->stride);
}

void
sift_pin_cache_drop(const SiftPinCache *c, SiftCacheSlot *s)
{
	if (!s->in_use)
		return;
	if (s->pins > 0)
	{
		s->stale = true;
		return;
	}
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
sift_pin_cache_victim(const SiftPinCache *c)
{
	SiftCacheSlot *oldest = NULL;

	for (int i = 0; i < c->n; i++)
	{
		SiftCacheSlot *s = sift_pin_cache_at(c, i);

		if (s->in_use && s->pins == 0 && (oldest == NULL || s->used < oldest->used))
			oldest = s;
	}
	return oldest;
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
	const SiftPinCache *c = ctx;
	SiftCacheSlot *s = sift_pin_cache_victim(c);

	if (s != NULL)
		sift_pin_cache_drop(c, s);
	return s != NULL;
}

void
sift_pin_cache_drop_all(void *ctx)
{
	const SiftPinCache *c = ctx;

	for (int i = 0; i < c->n; i++)
		sift_pin_cache_drop(c, sift_pin_cache_at(c, i));
}

void
sift_pin_cache_drop_if(const SiftPinCache *c, bool (*hit) (const SiftCacheSlot *s, const void *arg), const void *arg)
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
	const SiftPinCache *c = ctx;
	Size		bytes = 0;

	for (int i = 0; i < c->n; i++)
		bytes += sift_cache_cx_bytes(sift_pin_cache_at(c, i)->cx);
	return bytes;
}

SiftCacheSlot *
sift_pin_cache_claim(const SiftPinCache *c)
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
sift_pin_cache_replace(const SiftPinCache *c, bool (*same) (const SiftCacheSlot *s, const void *key), const void *key)
{
	sift_pin_cache_drop_if(c, same, key);
	return sift_pin_cache_claim(c);
}

void
sift_pin_cache_fill(SiftCacheSlot *s, MemoryContext cx)
{
	*s = (SiftCacheSlot) {.cx = cx,.used = sift_cache_tick(),.in_use = true};
}

static void
release_slot(void *arg)
{
	SiftSlotPin *pin = arg;
	SiftCacheSlot *s = pin->slot;

	SIFT_INVARIANT(s->pins > 0, "sift: a cache entry unpinned more often than pinned");
	if (--s->pins == 0 && s->stale)
		sift_pin_cache_drop(pin->cache, s);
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
sift_pin_cache_pin(const SiftPinCache *c, SiftCacheSlot *s, MemoryContext reader)
{
	SiftSlotPin *pin = MemoryContextAlloc(reader, sizeof(*pin));

	pin->cache = c;
	pin->slot = s;
	sift_cache_pin_register(&pin->pin, reader, release_slot, pin);
	s->pins++;
	s->used = sift_cache_tick();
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
