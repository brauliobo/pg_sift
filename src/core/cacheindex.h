/* The tracking slot stays at a stable address while its reset callback is registered. */
#ifndef SIFT_CACHEINDEX_H
#define SIFT_CACHEINDEX_H

#include "lib/ilist.h"
#include "port/pg_bitutils.h"
#include "core/steps.h"
#include "core/bounds.h"
#include "utils/memutils.h"
#include "core/hash.h"

typedef struct CacheContainer
{
	MemoryContext cx,
				reset_cx,
				parent_cx,
				last_head;
	Size		last_self;
	MemoryContextCallback cb;
	bool		pending_reset,
				is_overflow;
	bool		detached, scan_children, present;
	struct CacheContainer *next, **prev, *next_hash, **prev_hash;
} CacheContainer;

typedef struct TrackedEntry
{
	MemoryContextCallback cb;
	MemoryContext cx;
	CacheContainer *owner;
	Size		accounted;
	bool		detached, present;
	MemoryContext reset_parent;
	dlist_node	active_node;
	struct TrackedEntry *next_pending, *next_hash, **prev_hash;
} TrackedEntry;

static TrackedEntry *reserved_entry, **buckets;
static Size nbuckets, ntracked, index_bytes;

static inline Size
entry_bucket(MemoryContext cx, Size count)
{
	return sift_fmix64((uintptr_t) cx) & (count - 1);
}

static inline void
link_entry(TrackedEntry *te, TrackedEntry **table, Size count)
{
	TrackedEntry **head = &table[entry_bucket(te->cx, count)];

	te->prev_hash = head;
	te->next_hash = *head;
	if (*head)
		(*head)->prev_hash = &te->next_hash;
	*head = te;
}

static void
release_tracking_entry(TrackedEntry *te)
{
	*te->prev_hash = te->next_hash;
	if (te->next_hash)
		te->next_hash->prev_hash = te->prev_hash;
	pfree(te);
	if (--ntracked == 0 && !reserved_entry)
	{
		pfree(buckets);
		buckets = NULL;
		nbuckets = index_bytes = 0;
	}
}

static CacheContainer *all_containers, **container_buckets;
static Size container_count, container_capacity, container_bytes;

static CacheContainer *
container_lookup(MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, container_lookup_visits, count));
	if (!container_buckets || !cx)
		return NULL;
	for (CacheContainer *c = container_buckets[entry_bucket(cx, container_capacity)]; c; c = c->next_hash)
		if (c->cx == cx || c->reset_cx == cx)
			return c;
	return NULL;
}

static inline CacheContainer *
find_container_raw(MemoryContext cx)
{
	CacheContainer *c = container_lookup(cx);

	return c && c->cx ? c : NULL;
}

static void
container_link(CacheContainer *c)
{
	CacheContainer **head = &container_buckets[entry_bucket(c->cx, container_capacity)];

	c->prev_hash = head;
	c->next_hash = *head;
	if (*head)
		(*head)->prev_hash = &c->next_hash;
	*head = c;
}

static void
container_reserve(MemoryContext parent, Size target)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, container_reserve_visits, count));
	if (target == 0 && container_count != container_capacity)
		return;
	{
		Size		n = target > 0 ? target : Max(64, container_capacity * 2);
		CacheContainer **table = MemoryContextAllocZero(parent, n * sizeof(*table));

		if (container_buckets)
			pfree(container_buckets);
		container_buckets = table;
		container_capacity = n;
		container_bytes = GetMemoryChunkSpace(table);
		for (CacheContainer *c = all_containers; c; c = c->next)
			container_link(c);
	}
}

static Size
compact_tracking_tables(MemoryContext parent, MemoryContext *track_cx_p, Size *track_header_p)
{
	Size		shrink_entries = 0;

	if (reserved_entry != NULL)
	{
		pfree(reserved_entry);
		reserved_entry = NULL;
	}
	if (buckets != NULL)
	{
		if (ntracked == 0)
		{
			pfree(buckets);
			buckets = NULL;
			nbuckets = index_bytes = 0;
		}
		else if (nbuckets > 64 && ntracked <= nbuckets / 4)
			shrink_entries = pg_nextpower2_size_t(Max((Size) 64, ntracked * 2));
	}
	if (container_buckets != NULL && container_capacity > 64 && container_count <= container_capacity / 4)
		container_reserve(parent, pg_nextpower2_size_t(Max((Size) 64, container_count * 2)));
	if (*track_cx_p != NULL && MemoryContextIsEmpty(*track_cx_p))
	{
		MemoryContextDelete(*track_cx_p);
		*track_cx_p = NULL;
		*track_header_p = 0;
	}
	return shrink_entries;
}

static void
container_remove(CacheContainer *c)
{
	*c->prev = c->next;
	if (c->next)
		c->next->prev = c->prev;
	*c->prev_hash = c->next_hash;
	if (c->next_hash)
		c->next_hash->prev_hash = c->prev_hash;
	if (--container_count == 0)
	{
		pfree(container_buckets);
		container_buckets = NULL;
		container_capacity = container_bytes = 0;
	}
}

static TrackedEntry *
find_any_tracked_entry(MemoryContext cx)
{
	SIFT_STEP(TRACKED_CONTEXT_LOOKUP);
	sift_phase_visit(sift_resource_id(core_cache_eviction, find_any_tracked_entry_visits, count));
	if (!buckets)
		return NULL;
	for (TrackedEntry *te = buckets[entry_bucket(cx, nbuckets)]; te; te = te->next_hash)
	{
#ifdef SIFT_CACHE_PROBE
		SIFT_CACHE_PROBE(tracking_probes);
#endif
		if (te->cx == cx)
			return te;
	}
	return NULL;
}

static inline TrackedEntry *
find_tracked_entry(MemoryContext cx)
{
	TrackedEntry *te = find_any_tracked_entry(cx);

	return (te != NULL && !te->detached) ? te : NULL;
}

static void
free_container(CacheContainer *c)
{
	if (c->is_overflow)
		pfree(c);
	else
		*c = (CacheContainer) {0};
}

#endif
