/* The tracking slot stays at a stable address while its reset callback is registered. */
#ifndef SIFT_CACHEINDEX_H
#define SIFT_CACHEINDEX_H

#include "lib/ilist.h"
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
	struct CacheContainer *next;
} CacheContainer;

typedef struct TrackedEntry
{
	MemoryContextCallback cb;
	MemoryContext cx;
	CacheContainer *owner;
	Size		accounted;
	bool		detached;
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

#endif
