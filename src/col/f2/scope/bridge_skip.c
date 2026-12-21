#include "postgres.h"

#include "access/xact.h"
#include "utils/memutils.h"

#include "col/f2/scope/bridge.h"
#include "core/dispatch.h"
#include "core/horizon.h"

typedef struct BridgeU64Hash
{
	uint64	   *keys;
	uint32		mask;
	uint32		count;
} BridgeU64Hash;

typedef struct BridgeSkipSet
{
	const void *owner;
	bool		pinned;
	SubTransactionId pin_subxid;
	LockRelId	pin_lock_rel;
	BridgeU64Hash repl_set;
	BridgeU64Hash unnamed_set;
	SiftBridgeUnnamed *unnamed;
	uint32		nunnamed;
	uint32		unnamed_cap;
	MemoryContextCallback cb;
	struct BridgeSkipSet *next;
} BridgeSkipSet;

static BridgeSkipSet *skip_head = NULL;
static bool skip_callbacks_registered;

static void
skip_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (!sift_xact_is_end(event))
		return;
	for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
		it->pinned = false;
}

static void
skip_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
	{
		for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
			if (it->pinned && it->pin_subxid == mySubid)
				it->pinned = false;
	}
	else if (event == SUBXACT_EVENT_COMMIT_SUB)
	{
		for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
			if (it->pinned && it->pin_subxid == mySubid)
				it->pin_subxid = parentSubid;
	}
}

static void
skip_unlink(void *arg)
{
	BridgeSkipSet *target = arg;
	BridgeSkipSet **pp = &skip_head;

	if (target->pinned)
	{
		target->pinned = false;
		sift_horizon_vacuum_read_end_lockrel(target->pin_lock_rel);
	}
	while (*pp != NULL)
	{
		if (*pp == target)
		{
			*pp = target->next;
			return;
		}
		pp = &(*pp)->next;
	}
}

static BridgeSkipSet *
skip_set_get(const void *owner, MemoryContext cx)
{
	BridgeSkipSet *set;

	for (set = skip_head; set != NULL; set = set->next)
		if (set->owner == owner)
			return set;
	set = MemoryContextAllocZero(cx, sizeof(*set));
	set->owner = owner;
	set->cb.func = skip_unlink;
	set->cb.arg = set;
	MemoryContextRegisterResetCallback(cx, &set->cb);
	set->next = skip_head;
	skip_head = set;
	return set;
}

void
sift_f2s_bridge_pin(const void *owner, MemoryContext cx, Relation rel)
{
	BridgeSkipSet *set = skip_set_get(owner, cx);

	if (set->pinned)
		return;
	sift_xact_touch();
	if (!skip_callbacks_registered)
	{
		sift_xact_callback(skip_xact_cb, NULL);
		sift_subxact_callback(skip_subxact_cb, NULL);
		skip_callbacks_registered = true;
	}
	sift_horizon_vacuum_read_pin(rel);
	set->pin_lock_rel = rel->rd_lockInfo.lockRelId;
	set->pin_subxid = GetCurrentSubTransactionId();
	set->pinned = true;
}

void
sift_f2s_bridge_unpin(const void *owner)
{
	for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
		if (it->owner == owner)
		{
			if (it->pinned)
			{
				it->pinned = false;
				sift_horizon_vacuum_read_end_lockrel(it->pin_lock_rel);
			}
			return;
		}
}

static void *
bridge_grow_buf(void *ptr, uint32 *cap, uint32 min_cap, size_t elem_size, MemoryContext cx)
{
	*cap = Max(*cap * 2, min_cap);
	return ptr == NULL
		? MemoryContextAlloc(cx, (Size) *cap * elem_size)
		: repalloc(ptr, (Size) *cap * elem_size);
}

static inline uint32
bridge_hash_slot(uint64 key, uint32 mask)
{
	return (uint32) ((key * UINT64_C(0x9E3779B97F4A7C15)) >> 32) & mask;
}

static bool
bridge_hash_has(const BridgeU64Hash *h, uint64 key)
{
	if (h->keys == NULL || key == 0)
		return false;
	for (uint32 at = bridge_hash_slot(key, h->mask); h->keys[at] != 0; at = (at + 1) & h->mask)
	{
#ifdef SIFT_TESTING
		sift_f2s_meta_probe_steps++;
#endif
		if (h->keys[at] == key)
			return true;
	}
#ifdef SIFT_TESTING
	sift_f2s_meta_probe_steps++;
#endif
	return false;
}

static bool
bridge_hash_add(BridgeU64Hash *h, uint64 key, MemoryContext cx)
{
	uint32		at;

	if (key == 0)
		return false;
	if (h->keys == NULL || (h->count + 1) * 2 > h->mask + 1)
	{
		const uint32 old_cap = h->keys == NULL ? 0 : h->mask + 1;
		const uint32 new_cap = old_cap == 0 ? 16 : old_cap * 2;
		uint64	   *old_keys = h->keys;

		h->keys = MemoryContextAllocZero(cx, (Size) new_cap * sizeof(uint64));
		h->mask = new_cap - 1;
		for (uint32 i = 0; i < old_cap; i++)
			if (old_keys[i] != 0)
			{
				uint32		s = bridge_hash_slot(old_keys[i], h->mask);

				while (h->keys[s] != 0)
				{
#ifdef SIFT_TESTING
					sift_f2s_meta_probe_steps++;
#endif
					s = (s + 1) & h->mask;
				}
#ifdef SIFT_TESTING
				sift_f2s_meta_probe_steps++;
#endif
				h->keys[s] = old_keys[i];
			}
		if (old_keys != NULL)
			pfree(old_keys);
	}
	at = bridge_hash_slot(key, h->mask);
#ifdef SIFT_TESTING
	sift_f2s_meta_probe_steps++;
#endif
	while (h->keys[at] != 0)
	{
#ifdef SIFT_TESTING
		sift_f2s_meta_probe_steps++;
#endif
		if (h->keys[at] == key)
			return false;
		at = (at + 1) & h->mask;
	}
	h->keys[at] = key;
	h->count++;
	return true;
}

void
sift_f2s_bridge_mark_replacements(const void *owner, MemoryContext cx, const uint64 *new_gens, uint32 nnew)
{
	BridgeSkipSet *set;

	if (nnew == 0)
		return;
	set = skip_set_get(owner, cx);
	for (uint32 i = 0; i < nnew; i++)
		(void) bridge_hash_add(&set->repl_set, new_gens[i], cx);
}

bool
sift_f2s_bridge_is_replacement(const void *owner, uint64 part_gen)
{
	for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
		if (it->owner == owner)
			return bridge_hash_has(&it->repl_set, part_gen);
	return false;
}

void
sift_f2s_bridge_mark_unnamed(const void *owner, MemoryContext cx, const SiftPartDesc *desc, uint64 part_id, const struct SiftPendDelIndex *dead)
{
	BridgeSkipSet *set = skip_set_get(owner, cx);

	if (!bridge_hash_add(&set->unnamed_set, desc->part_gen, cx))
		return;
	if (set->nunnamed == set->unnamed_cap)
		set->unnamed = bridge_grow_buf(set->unnamed, &set->unnamed_cap, 8, sizeof(SiftBridgeUnnamed), cx);
	set->unnamed[set->nunnamed++] = (SiftBridgeUnnamed) {.desc = *desc,.part_id = part_id,.dead = dead};
}

const SiftBridgeUnnamed *
sift_f2s_bridge_unnamed(const void *owner, uint32 *n)
{
	for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
		if (it->owner == owner)
		{
			*n = it->nunnamed;
			return it->unnamed;
		}
	*n = 0;
	return NULL;
}
