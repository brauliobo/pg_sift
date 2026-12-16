/*
 * core/cachebudget.c - the budget the per-backend caches share (core/cachebudget.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "access/xact.h"
#include "lib/ilist.h"
#include "miscadmin.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/host.h"
#include "core/cacheindex.h"
#include "core/memtrack.h"
#include "core/shm/budget.h"

#define CACHE_BLOCK_MAX				(64 * 1024)
#define CACHE_TRIM_BYTES			((Size) 256 * 1024)
#define CACHE_IDLE_TRIM_FREE_BYTES	((Size) 2 * 1024 * 1024)
#define CACHE_MAX_CONTAINERS		(SIFT_CACHE_MAX_KINDS + 16)
#define CACHE_UNSEEN_SYNC_COMMITS	256

/* Default 32 MB per-backend cache cap on demand (costs nothing while idle). */
int			sift_backend_cache_kb = 32 * 1024;

#ifdef SIFT_TESTING
bool		sift_cache_stress;
#endif

static MemoryContext cache_root,
			retired_root,
			track_cx,
			deleting_cx,
			charged;
static CacheContainer containers[CACHE_MAX_CONTAINERS];
static dlist_head active_entries = DLIST_STATIC_INIT(active_entries);
static TrackedEntry *pending_entry_resets;
static bool has_pending_resets,
			evicting,
			backend_cache_explicit;
static const SiftCacheKind *kinds[SIFT_CACHE_MAX_KINDS];
static int	nkinds;
static uint64 evictions[SIFT_CACHE_MAX_KINDS];
static uint64 clock_now,
			xact_floor;
static Size reclaimed,
			tracked_bytes,
			total_bytes,
			unseen_room;
static uint32 unseen_commits;
static Size track_header;
static MemoryContextCallback charged_cb;

static void resolve_pending_resets_slow(void);
static void entry_reset_cb(void *arg);
static void container_reset_cb(void *arg);
static bool in_budget(MemoryContext cx);

#define RESOLVE_RESETS() do { if (unlikely(has_pending_resets)) resolve_pending_resets_slow(); } while (0)

static Size
extra_bytes(void)
{
	return container_bytes + index_bytes + (charged ? MemoryContextMemAllocated(charged, true) : 0) +
		(track_cx ? track_header + MemoryContextMemAllocated(track_cx, false) : 0);
}

static void *
tracking_slot(bool entry, Size shrink_to)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, tracking_slot_visits, count));
	Size		size = MAXALIGN(Max(sizeof(CacheContainer), sizeof(TrackedEntry)));

	if (shrink_to == 0 && track_cx == NULL)
	{
		MemoryContextCounters stats = {0};

		track_cx = SlabContextCreate(TopMemoryContext, "SiftCacheBudgetTrack", 2048, size);
		MemoryContextMemConsumed(track_cx, &stats);
		track_header = stats.totalspace - MemoryContextMemAllocated(track_cx, false);
	}
	if (shrink_to > 0 || (entry && ntracked == nbuckets))
	{
		Size		count = shrink_to > 0 ? shrink_to : Max(64, nbuckets * 2);
		TrackedEntry **next = MemoryContextAllocZero(TopMemoryContext, count * sizeof(*next));

		for (Size i = 0; i < nbuckets; i++)
			while (buckets[i] != NULL)
			{
				TrackedEntry *te = buckets[i];

#ifdef SIFT_CACHE_PROBE
				SIFT_CACHE_PROBE(tracking_probes);
#endif
				buckets[i] = te->next_hash;
				link_entry(te, next, count);
			}
		if (buckets)
			pfree(buckets);
		buckets = next;
		nbuckets = count;
		index_bytes = GetMemoryChunkSpace(buckets);
	}
	return shrink_to > 0 ? NULL : MemoryContextAllocZero(track_cx, size);
}

static bool
is_under_deleting(MemoryContext cx)
{
	for (MemoryContext p = deleting_cx != NULL ? cx : NULL; p != NULL; p = p->parent)
		if (p == deleting_cx)
			return true;
	return false;
}

static void
apply_delta(Size before, Size after)
{
	if (after >= before)
	{
		Size		gain = after - before;

		tracked_bytes += gain;
		unseen_room = unseen_room > gain ? unseen_room - gain : 0;
	}
	else
		tracked_bytes = tracked_bytes > (before - after) ? tracked_bytes - (before - after) : 0;
}

static void
release_container_slot(CacheContainer *c)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, release_container_slot_visits, count));
	container_remove(c);
	if (c->cx)
		c->detached = true;
	else
		free_container(c);
}

static Size
resync_entry(TrackedEntry *te)
{
	Size		cur = MemoryContextMemAllocated(te->cx, true);
	Size		gained = cur > te->accounted ? cur - te->accounted : 0;

	apply_delta(te->accounted, cur);
	te->accounted = cur;
	return gained;
}

static void
detach_tracked_entry(TrackedEntry *te)
{
	if (te->detached)
		return;
	if (te->owner != NULL && te->owner->cx != NULL && te->owner->last_head == te->cx)
		te->owner->last_head = (te->cx->parent == te->owner->cx) ? te->cx->nextchild : NULL;
	tracked_bytes = tracked_bytes > te->accounted ? tracked_bytes - te->accounted : 0;
	dlist_delete(&te->active_node);
	te->owner = NULL;
	te->accounted = 0;
	te->detached = true;
}

static void
entry_reset_cb(void *arg)
{
	TrackedEntry *te = arg;
	MemoryContext cx = te->cx;

	if (te->detached)
	{
		release_tracking_entry(te);
		return;
	}
	if (te->owner != NULL && te->owner->cx != NULL && te->owner->last_head == cx)
		te->owner->last_head = (cx->parent == te->owner->cx) ? cx->nextchild : NULL;
	tracked_bytes = tracked_bytes > te->accounted ? tracked_bytes - te->accounted : 0;
	total_bytes = tracked_bytes + extra_bytes();
	dlist_delete(&te->active_node);
	te->accounted = 0;
	if (is_under_deleting(cx))
		release_tracking_entry(te);
	else
	{
		te->reset_parent = te->owner->cx;
		te->owner = NULL;
		te->next_pending = pending_entry_resets;
		pending_entry_resets = te;
		has_pending_resets = true;
	}
}

static void
container_reset_cb(void *arg)
{
	CacheContainer *c = arg;
	MemoryContext cx = c->cx;

	if (c->detached)
	{
		free_container(c);
		return;
	}
	tracked_bytes = tracked_bytes > c->last_self ? tracked_bytes - c->last_self : 0;
	total_bytes = tracked_bytes + extra_bytes();
	if (cx != cache_root && containers[0].cx != NULL && containers[0].last_head == cx)
		containers[0].last_head = (cx->parent == containers[0].cx) ? cx->nextchild : NULL;
	if (is_under_deleting(cx))
	{
		if (cx == cache_root)
			cache_root = NULL;
		c->cx = NULL;
		release_container_slot(c);
		return;
	}
	c->reset_cx = cx;
	c->parent_cx = cx->parent;
	c->cx = c->last_head = NULL;
	c->last_self = 0;
	c->pending_reset = has_pending_resets = true;
}

static void
mark_children(MemoryContext parent)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, mark_children_visits, count));
	for (MemoryContext ch = parent->firstchild; ch; ch = ch->nextchild)
	{
		CacheContainer *c = container_lookup(ch);
		TrackedEntry *te = find_any_tracked_entry(ch);

#ifdef SIFT_CACHE_PROBE
		SIFT_CACHE_PROBE(reset_probes);
#endif
		if (c && c->parent_cx == parent)
			c->present = true;
		if (te && te->reset_parent == parent)
			te->present = true;
	}
}

static void
resolve_container_reset(CacheContainer *c)
{
	CacheContainer *parent = container_lookup(c->parent_cx);

	if (parent && parent->pending_reset)
		resolve_container_reset(parent);
	if (parent && parent->cx && !parent->scan_children)
	{
		mark_children(parent->cx);
		parent->scan_children = true;
	}
	c->pending_reset = false;
	if (!c->present)
		return;
	c->present = false;
	c->cx = c->reset_cx;
	c->reset_cx = c->parent_cx = NULL;
	c->last_self = MemoryContextMemAllocated(c->cx, false);
	MemoryContextRegisterResetCallback(c->cx, &c->cb);
	tracked_bytes += c->last_self;
}

static void
resolve_pending_resets_slow(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, resolve_pending_resets_slow_visits, count));
	TrackedEntry *list;

	has_pending_resets = false;
	if (containers[0].pending_reset)
		mark_children(TopMemoryContext);
	for (CacheContainer *c = all_containers; c; c = c->next)
		if (c->pending_reset)
			resolve_container_reset(c);
	for (TrackedEntry *te = pending_entry_resets; te; te = te->next_pending)
	{
		CacheContainer *c = find_container_raw(te->reset_parent);

		if (c && !c->scan_children)
		{
			mark_children(c->cx);
			c->scan_children = true;
		}
	}
	for (CacheContainer *c = all_containers, *next; c; c = next)
	{
		next = c->next;
		c->scan_children = false;
		if (!c->cx)
		{
			if (c->reset_cx == cache_root)
				cache_root = NULL;
			release_container_slot(c);
		}
	}
	for (list = pending_entry_resets, pending_entry_resets = NULL; list != NULL;)
	{
		TrackedEntry *te = list;

		list = te->next_pending;
		te->next_pending = NULL;
		if (te->present)
		{
			te->present = false;
			te->owner = find_container_raw(te->reset_parent);
			te->reset_parent = NULL;
			te->cb = (MemoryContextCallback) {entry_reset_cb, te, NULL};
			te->accounted = MemoryContextMemAllocated(te->cx, true);
			MemoryContextRegisterResetCallback(te->cx, &te->cb);
			tracked_bytes += te->accounted;
			dlist_push_head(&active_entries, &te->active_node);
		}
		else
			release_tracking_entry(te);
	}
	total_bytes = tracked_bytes + extra_bytes();
}

static CacheContainer *
register_container(MemoryContext cx)
{
	sift_phase_visit(sift_resource_id(core_cache_snapshot, register_container_visits, count));
	CacheContainer *slot = NULL;
	Size		self;

	RESOLVE_RESETS();
	if ((slot = find_container_raw(cx)) != NULL)
		return slot;
	container_reserve(TopMemoryContext, 0);
	self = MemoryContextMemAllocated(cx, false);
	for (int i = 0; i < CACHE_MAX_CONTAINERS && slot == NULL; i++)
		if (containers[i].cx == NULL && !containers[i].pending_reset)
			slot = &containers[i];
	if (slot == NULL)
	{
		slot = tracking_slot(false, 0);
		slot->is_overflow = true;
	}
	slot->cx = cx;
	slot->last_self = self;
	slot->last_head = cx->firstchild;
	slot->cb = (MemoryContextCallback) {container_reset_cb, slot, NULL};
	container_link(slot);
	container_count++;
	slot->prev = &all_containers;
	if (all_containers)
		all_containers->prev = &slot->next;
	slot->next = all_containers;
	all_containers = slot;
	MemoryContextRegisterResetCallback(cx, &slot->cb);
	tracked_bytes += self;
	return slot;
}

static Size
track_entry(MemoryContext cx, CacheContainer *owner)
{
	TrackedEntry *te;
	Size		sz;

	if (find_container_raw(cx) != NULL)
		return 0;
	if ((te = find_any_tracked_entry(cx)) != NULL)
	{
		if (!te->detached)
			return 0;
		te->detached = false;
	}
	else
	{
		te = reserved_entry ? reserved_entry : tracking_slot(true, 0);
		reserved_entry = NULL;
		te->cx = cx;
		link_entry(te, buckets, nbuckets);
		ntracked++;
		te->cb = (MemoryContextCallback) {entry_reset_cb, te, NULL};
		MemoryContextRegisterResetCallback(cx, &te->cb);
	}
	sz = MemoryContextMemAllocated(cx, true);
	te->owner = owner;
	te->accounted = sz;
	tracked_bytes += sz;
	unseen_commits = 0;
	unseen_room = unseen_room > sz ? unseen_room - sz : 0;
	dlist_push_head(&active_entries, &te->active_node);
	return sz;
}

static Size
sync_child_entry(CacheContainer *c, MemoryContext ch, bool exact_sum)
{
	TrackedEntry *te;

	if (find_container_raw(ch) != NULL)
		return 0;
	if ((te = find_tracked_entry(ch)) != NULL)
	{
		if (te->owner != NULL && te->owner != c && te->owner->last_head == ch)
			te->owner->last_head = NULL;
		te->owner = c;
		return exact_sum ? (te->accounted = MemoryContextMemAllocated(ch, true)) : resync_entry(te);
	}
	return track_entry(ch, c);
}

static Size
cache_sync_container(CacheContainer *c)
{
	Size		self,
				gained = 0;

	if (c->cx == NULL)
		return 0;
	self = MemoryContextMemAllocated(c->cx, false);
	if (self != c->last_self)
	{
		if (self > c->last_self)
			gained += self - c->last_self;
		apply_delta(c->last_self, self);
		c->last_self = self;
	}
	if (c->last_head != NULL && c->last_head->parent != c->cx)
	{
		TrackedEntry *moved = find_tracked_entry(c->last_head);

		if (moved != NULL && !in_budget(moved->cx))
			detach_tracked_entry(moved);
		c->last_head = NULL;
	}
	if (c->cx->firstchild != c->last_head)
	{
		for (MemoryContext ch = c->cx->firstchild; ch != NULL && ch != c->last_head; ch = ch->nextchild)
			gained += sync_child_entry(c, ch, false);
		c->last_head = c->cx->firstchild;
	}
	return gained;
}

static Size
cache_sync_fast(void)
{
	Size		gained = 0;

	RESOLVE_RESETS();
	if (cache_root == NULL)
	{
		total_bytes = extra_bytes();
		return 0;
	}
	for (CacheContainer *c = all_containers; c != NULL; c = c->next)
		if (c->cx != NULL)
			gained += cache_sync_container(c);
	total_bytes = tracked_bytes + extra_bytes();
	return gained;
}

/* Reconciles any in-place growth or raw reparenting of tracked entries (only called on suspected drift). */
static void
cache_reconcile(void)
{
	Size		sum = 0;
	dlist_mutable_iter iter;

	RESOLVE_RESETS();
	if (cache_root == NULL)
	{
		tracked_bytes = unseen_room = unseen_commits = 0;
		total_bytes = extra_bytes();
		return;
	}
	dlist_foreach_modify(iter, &active_entries)
	{
		TrackedEntry *te = dlist_container(TrackedEntry, active_node, iter.cur);

		if (te->cx == NULL || !in_budget(te->cx))
			detach_tracked_entry(te);
	}
	for (CacheContainer *c = all_containers, *next; c != NULL; c = next)
	{
		next = c->next;
		if (c->cx == NULL)
			continue;
		if (c->cx != cache_root && !in_budget(c->cx))
		{
			tracked_bytes = tracked_bytes > c->last_self ? tracked_bytes - c->last_self : 0;
			release_container_slot(c);
			continue;
		}
		c->last_self = MemoryContextMemAllocated(c->cx, false);
		sum += c->last_self;
		for (MemoryContext ch = c->cx->firstchild; ch != NULL; ch = ch->nextchild)
			sum += sync_child_entry(c, ch, true);
		c->last_head = c->cx->firstchild;
	}
	tracked_bytes = sum;
	total_bytes = tracked_bytes + extra_bytes();
	unseen_room = unseen_commits = 0;
}

static Size
effective_limit_bytes(int configured_kb)
{
	int			kb = (!backend_cache_explicit && configured_kb > 0)
		? sift_cache_auto_cap_kb(configured_kb, sift_cache_host_ram_bytes(), MaxConnections) : configured_kb;

	return (Size) kb * 1024;
}

Size sift_cache_limit_bytes(void) { return effective_limit_bytes(sift_backend_cache_kb); }

MemoryContext
sift_cache_root_context(void)
{
	RESOLVE_RESETS();
	if (cache_root == NULL)
	{
		/* MEM[MEM-IDLE-08]: TopMemoryContext SiftBackendCacheContext root (1 KB min; capped by backend_cache_kb) */
		cache_root = AllocSetContextCreate(TopMemoryContext, "SiftBackendCacheContext", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX);
		(void) register_container(cache_root);
	}
	return cache_root;
}

/* MEM[MEM-CORE-12]: cachebudget child ctx factory (1 KB init / 256 KB max; small sizes) */
MemoryContext sift_cache_create_context_in(MemoryContext parent, const char *name) { return AllocSetContextCreateInternal(parent, name, ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, CACHE_BLOCK_MAX); }
#ifndef SIFT_TEST_CHECK_H
MemoryContext sift_shm_create_context(const char *name) { return AllocSetContextCreateInternal(TopMemoryContext, name, ALLOCSET_SMALL_SIZES); }
#endif

MemoryContext
sift_cache_create_context(const char *name)
{
	MemoryContext root = sift_cache_root_context(),
				cx;

	if (containers[0].cx == root && root->firstchild != containers[0].last_head)
		(void) cache_sync_container(&containers[0]);
	cx = sift_cache_create_context_in(root, name);
	if (register_container(cx) != NULL && containers[0].cx == root && root->firstchild == cx)
		containers[0].last_head = cx;
	return cx;
}

static bool
in_budget(MemoryContext cx)
{
	for (; cx != NULL; cx = cx->parent)
		if (cx == cache_root || cx == charged)
			return true;
	return false;
}

static TrackedEntry *
ancestor_tracked_entry(MemoryContext cx)
{
	for (MemoryContext p = cx; p != NULL && p != cache_root; p = p->parent)
	{
		TrackedEntry *te = find_tracked_entry(p);

		if (te != NULL)
			return te;
	}
	return NULL;
}

void
sift_cache_adopt_in(MemoryContext cx, MemoryContext parent)
{
	CacheContainer *self_c,
			   *new_owner;
	TrackedEntry *self_te,
			   *old_ate,
			   *new_ate;

	RESOLVE_RESETS();
	parent = parent != NULL ? parent : sift_cache_root_context();
	self_c = find_container_raw(cx);
	self_te = self_c == NULL ? find_tracked_entry(cx) : NULL;
	old_ate = (self_c == NULL && self_te == NULL && cx->parent != NULL) ? ancestor_tracked_entry(cx->parent) : NULL;
	new_owner = find_container_raw(parent);
	new_ate = new_owner == NULL ? ancestor_tracked_entry(parent) : NULL;
	if (new_owner != NULL && new_owner->cx->firstchild != new_owner->last_head)
		(void) cache_sync_container(new_owner);
	if (self_te != NULL && self_te->owner != NULL && self_te->owner->cx != NULL && self_te->owner->last_head == cx)
		self_te->owner->last_head = cx->nextchild;
	else if (self_c != NULL && containers[0].cx != NULL && containers[0].last_head == cx)
		containers[0].last_head = cx->nextchild;
	if (self_c == NULL && self_te == NULL && new_owner != NULL && !reserved_entry)	/* the entry that tracks cx is allocated before cx moves: past the move nothing fails */
		reserved_entry = tracking_slot(true, 0);
	MemoryContextSetParent(cx, parent);
	if (self_c != NULL && !in_budget(parent))
	{
		dlist_mutable_iter iter;

		dlist_foreach_modify(iter, &active_entries)
		{
			TrackedEntry *te = dlist_container(TrackedEntry, active_node, iter.cur);

			if (te->owner == self_c)
				detach_tracked_entry(te);
		}
		tracked_bytes = tracked_bytes > self_c->last_self ? tracked_bytes - self_c->last_self : 0;
		release_container_slot(self_c);
	}
	else if (self_c != NULL)
	{
		if (new_owner != NULL && new_owner->cx->firstchild == cx)
			new_owner->last_head = cx;
	}
	else if (new_owner != NULL)
	{
		if (old_ate != NULL)
			(void) resync_entry(old_ate);
		if (self_te != NULL)
		{
			self_te->owner = new_owner;
			(void) resync_entry(self_te);
		}
		else
			(void) track_entry(cx, new_owner);
		if (new_owner->cx->firstchild == cx)
			new_owner->last_head = cx;
	}
	else
	{
		if (old_ate != NULL)
			(void) resync_entry(old_ate);
		if (self_te != NULL)
			detach_tracked_entry(self_te);
		if (new_ate != NULL)
			(void) resync_entry(new_ate);
	}
	total_bytes = tracked_bytes + extra_bytes();
}

void sift_cache_adopt(MemoryContext cx) { sift_cache_adopt_in(cx, sift_cache_root_context()); }

void
sift_cache_retire_context(MemoryContext cx)
{
	if (cx == NULL)
		return;
	if (retired_root == NULL)
		retired_root = AllocSetContextCreate(TopMemoryContext, "SiftCacheRetiredContext", ALLOCSET_SMALL_SIZES);
	sift_cache_adopt_in(cx, retired_root);
}

void
sift_cache_resync_context(MemoryContext cx)
{
	CacheContainer *c;
	TrackedEntry *te;

	if (cx == NULL)
		return;
	RESOLVE_RESETS();
	if ((c = find_container_raw(cx)) != NULL)
		(void) cache_sync_container(c);
	else if ((te = ancestor_tracked_entry(cx)) != NULL)
	{
		if (!in_budget(te->cx))
			detach_tracked_entry(te);
		else
			(void) resync_entry(te);
	}
	else
		return;
	total_bytes = tracked_bytes + extra_bytes();
}

static void uncharge(void *arg) { charged = NULL; total_bytes = tracked_bytes + extra_bytes(); }

void
sift_cache_charge(MemoryContext cx)
{
	SIFT_INVARIANT(charged == NULL, "sift: a second context charged to the cache budget");
	charged = cx;
	charged_cb.func = uncharge;
	MemoryContextRegisterResetCallback(cx, &charged_cb);
}

Size sift_cache_total_bytes(void) { (void) cache_sync_fast(); return total_bytes; }
bool sift_cache_budget_explicit(void) { return backend_cache_explicit; }

void
sift_cache_delete_context(MemoryContext cx)
{
	bool		was_evicting = evicting;
	MemoryContext prev_deleting = deleting_cx;
	TrackedEntry *ate = NULL,
			   *te;
	CacheContainer *c,
			   *pc;

	if (cx == NULL)
		return;
	RESOLVE_RESETS();
	c = find_container_raw(cx);
	te = c == NULL ? find_tracked_entry(cx) : NULL;
	if (in_budget(cx) && c == NULL && te == NULL)
		ate = ancestor_tracked_entry(cx->parent);
	if (te != NULL && te->owner != NULL && te->owner->cx != NULL && te->owner->last_head == cx)
		te->owner->last_head = (cx->parent == te->owner->cx) ? cx->nextchild : NULL;
	else if (c != NULL && c->cx != cache_root && (pc = find_container_raw(cx->parent)) != NULL && pc->last_head == cx)
		pc->last_head = cx->nextchild;
	/* Unlink before deleting so nested evictions during reset callbacks never see a dying child or re-track it. */
	if (cx != cache_root && cx->parent != NULL)
		MemoryContextSetParent(cx, NULL);
	evicting = false;
	deleting_cx = cx;
	MemoryContextDelete(cx);
	deleting_cx = prev_deleting;
	evicting = was_evicting;
	if (ate != NULL && !ate->detached && ate->cx != NULL)
		(void) resync_entry(ate);
	total_bytes = tracked_bytes + extra_bytes();
}

void
sift_cache_free(void *ptr)
{
	MemoryContext cx = GetMemoryChunkContext(ptr);
	bool		tracked;

	RESOLVE_RESETS();
	tracked = cx != NULL && in_budget(cx);
	pfree(ptr);
	if (tracked)
		sift_cache_resync_context(cx);
}

void
sift_cache_destroy_hash(HTAB *hash)
{
	MemoryContext cx = GetMemoryChunkContext(hash);
	MemoryContext survivor = cx->parent;
	bool		tracked;

	RESOLVE_RESETS();
	tracked = in_budget(cx);
	hash_destroy(hash);
	if (tracked)
		sift_cache_resync_context(survivor);
}

Size
sift_cache_scan_bytes(void)
{
	Size		cap = Min(sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1), sift_cache_limit_bytes());
	SiftMemAdmitState p = sift_shm_mem_pressure(0);

	return p == SIFT_ADMIT_DENY ? Min(cap, SIFT_MEM_MIN_QUERY_BYTES) :
		p == SIFT_ADMIT_SPILL ? Min(cap, Max(cap / 2, SIFT_MEM_MIN_QUERY_BYTES)) : cap;
}

uint64 sift_cache_tick(void) { sift_xact_touch(); return ++clock_now; }
bool sift_cache_used_in_xact(uint64 tick) { return tick > xact_floor; }

void sift_cache_register(const SiftCacheKind *kind) { SIFT_INVARIANT(nkinds < SIFT_CACHE_MAX_KINDS, "sift: more caches than the %d of core/cachebudget.h", SIFT_CACHE_MAX_KINDS); kinds[nkinds++] = kind; }

const SiftCacheKind *sift_cache_kind_at(int i, uint64 *evicted) { return i >= nkinds ? NULL : (*evicted = evictions[i], kinds[i]); }

Size sift_cache_cx_bytes(MemoryContext cx) { return cx == NULL ? 0 : MemoryContextMemAllocated(cx, true); }

/* The kinds' oldest ticks, read once for a run of evictions: dropping an entry of one kind changes that kind's oldest alone */
typedef struct EvictRun { uint64 oldest[SIFT_CACHE_MAX_KINDS]; } EvictRun;

static void note_reclaimed(Size before, Size after) { Size f = before - Min(before, after); reclaimed += f; sift_mem_note_freed(f); }
static void trim_reclaimed(void) { if (reclaimed >= CACHE_TRIM_BYTES) sift_mem_release_os(reclaimed), reclaimed = 0; }

static bool
evict_oldest(EvictRun *run, uint64 keep_from)
{
	int			victim = -1;
	uint64		best = UINT64_MAX;
	Size		before = total_bytes;

	for (int i = 0; i < nkinds; i++)
		if (run->oldest[i] < best)
			best = run->oldest[i], victim = i;
	if (victim < 0 || best >= keep_from || !kinds[victim]->evict_one(kinds[victim]->ctx))
		return false;
	evictions[victim]++;
	run->oldest[victim] = kinds[victim]->oldest(kinds[victim]->ctx);
	note_reclaimed(before, total_bytes);
	return true;
}

static bool
evict_to(Size limit, uint64 keep_from)
{
	EvictRun	run;
	bool		fits = true;

	for (int i = 0; i < nkinds; i++)
		run.oldest[i] = kinds[i]->oldest(kinds[i]->ctx);
	evicting = true;
	PG_TRY();
	{
#ifdef SIFT_TESTING
		if (sift_cache_stress)
			while (evict_oldest(&run, keep_from))
				;
#endif
		while (fits && total_bytes > limit)
			fits = evict_oldest(&run, keep_from);
	}
	PG_FINALLY();
	{
		evicting = false;
	}
	PG_END_TRY();
	return fits;
}

/* Drops the oldest unpinned entries used before keep_from until need more bytes fit the limit */
static bool
make_room(Size need, uint64 keep_from)
{
	Size		limit = sift_cache_limit_bytes();
	SiftMemAdmitState pressure = sift_shm_mem_pressure(need);
	bool		fits;
	Size		gained = cache_sync_fast();

	if (pressure == SIFT_ADMIT_DENY)
		limit = 0;
	else if (pressure == SIFT_ADMIT_SPILL)
		limit /= 2;
	fits = need <= limit;
	if (need == 0)
		unseen_commits = gained > 0 ? 0 : unseen_commits + 1;
	if ((unseen_room > 0 && fits && total_bytes + unseen_room > limit - need) || unseen_commits >= CACHE_UNSEEN_SYNC_COMMITS)
		cache_reconcile();
#ifdef SIFT_TESTING
	if (sift_cache_stress)
		(void) evict_to(fits ? limit - need : 0, keep_from);
#endif
	if (fits && total_bytes > limit - need)
		fits = evict_to(limit - need, keep_from);
	else if (pressure == SIFT_ADMIT_DENY && total_bytes > 0)
		(void) evict_to(0, keep_from);
	if (!sift_shm_backend_cache_reserve(fits ? total_bytes + need : total_bytes))
	{
		fits = false;
		if (total_bytes > 0)
		{
			(void) evict_to(0, keep_from);
			(void) sift_shm_backend_cache_reserve(total_bytes);
		}
	}
	if (fits && need > 0)
		unseen_room += need;
	trim_reclaimed();
	return fits;
}

bool sift_cache_room(Size need) { return make_room(need, UINT64_MAX); }
bool sift_cache_commit(void) { return make_room(0, clock_now); }

/* MEM[MEM-IDLE-15]: xact-end eviction for an over-budget cache and idle trim after a measured release */
static void
cache_xact_event(XactEvent event, void *arg)
{
	bool		used;
	Size		limit = sift_cache_limit_bytes();

	if (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE &&
		event != XACT_EVENT_PARALLEL_COMMIT && event != XACT_EVENT_PARALLEL_ABORT)
		return;
	sift_colz_cctx_release();
	used = clock_now != xact_floor;
	xact_floor = clock_now;
	if (used && cache_root != NULL)
	{
		(void) cache_sync_fast();
		if (unseen_room > 0 || unseen_commits > 0)
			cache_reconcile();
		if (total_bytes > limit)
			(void) evict_to(limit, UINT64_MAX);
		if (!sift_shm_backend_cache_reserve(total_bytes) && total_bytes > 0)
		{
			(void) evict_to(0, UINT64_MAX);
			(void) sift_shm_backend_cache_reserve(total_bytes);
		}
	}
	else
		(void) sift_shm_backend_cache_reserve(total_bytes);
	reclaimed = 0;
	if (sift_mem_idle_trim_due())
	{
		sift_colz_thread_fini();
		sift_mem_trim_if_free(CACHE_IDLE_TRIM_FREE_BYTES);
	}
}

static void
evict_all_kinds(void)
{
	Size		before = sift_cache_total_bytes();

	/* Two passes so caches that drop refs to another cache (e.g. granules -> part pins) let the second pass tear down now-empty containers. */
	for (int i = 0; i < nkinds * 2; i++)
		sift_cache_kind_evict_all(kinds[i % nkinds]);
	note_reclaimed(before, sift_cache_total_bytes());
}

static void
cache_reclaim_for_admit(void)
{
	const Size	keep = unseen_room;

	if (cache_root == NULL || evicting)
		return;
	evicting = true;
	PG_TRY();
	{
		evict_all_kinds();
		cache_reconcile();
		unseen_room = keep;
	}
	PG_FINALLY();
	{
		evicting = false;
	}
	PG_END_TRY();
	(void) sift_shm_backend_cache_reserve(total_bytes + unseen_room);
	trim_reclaimed();
}

static void cache_compact_tracking(void) { RESOLVE_RESETS(); Size s = compact_tracking_tables(TopMemoryContext, &track_cx, &track_header); if (s > 0) (void) tracking_slot(false, s); }

void
sift_cache_discard_all(void)
{
	if (cache_root == NULL)
		return (void) sift_shm_backend_cache_reserve(0);
	evict_all_kinds();
	cache_compact_tracking();
	sift_shm_backend_cache_reserve(sift_cache_total_bytes());
	sift_mem_trim_os();
	reclaimed = 0;
}

static bool
backend_cache_check(int *newval, void **extra, GucSource source)
{
	bool	   *is_explicit = guc_malloc(LOG, sizeof(bool));

	if (is_explicit == NULL)
		return false;
	*is_explicit = (source != PGC_S_DEFAULT);
	*extra = is_explicit;
	return true;
}

static void
backend_cache_assign(int newval, void *extra)
{
	backend_cache_explicit = extra != NULL && *(const bool *) extra;
	if (cache_root == NULL)
		return (void) sift_shm_backend_cache_reserve(0);
	if (newval == 0)
		evict_all_kinds(), cache_compact_tracking();
	else
		(void) cache_sync_fast(), (void) evict_to(effective_limit_bytes(newval), UINT64_MAX);
	(void) sift_shm_backend_cache_reserve(sift_cache_total_bytes());
	trim_reclaimed();
}

void
sift_cache_budget_define_gucs(void)
{
	sift_xact_callback(cache_xact_event, NULL);
	sift_shm_register_cache_reclaim(cache_reclaim_for_admit);
	DefineCustomIntVariable("sift.backend_cache_kb",
							"Memory per backend that every cache of the extension keeps together for the next statement (0: no cache is kept).",
							"The least recently used entry that no statement holds is dropped from whichever cache has it when another needs room; an entry that alone is larger than the total is not kept.",
							&sift_backend_cache_kb, 32 * 1024, 0, MAX_KILOBYTES,
							PGC_SUSET, GUC_UNIT_KB, backend_cache_check, backend_cache_assign, NULL);
}
