#include "postgres.h"

#include "access/xact.h"
#include "utils/memutils.h"

#include "col/f2/scope/bridge.h"
#include "core/dispatch.h"
#include "core/horizon.h"

typedef struct BridgeSkipSet
{
	const void *owner;
	bool		pinned;
	SubTransactionId pin_subxid;
	LockRelId	pin_lock_rel;
	uint64	   *gens;
	uint32		n;
	uint32		cap;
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

void
sift_f2s_bridge_mark_replacements(const void *owner, MemoryContext cx, const uint64 *new_gens, uint32 nnew)
{
	BridgeSkipSet *set;

	if (nnew == 0)
		return;
	set = skip_set_get(owner, cx);
	for (uint32 i = 0; i < nnew; i++)
	{
		bool		dup = false;

		for (uint32 j = 0; j < set->n; j++)
			if (set->gens[j] == new_gens[i])
			{
				dup = true;
				break;
			}
		if (dup)
			continue;
		if (set->n == set->cap)
			set->gens = bridge_grow_buf(set->gens, &set->cap, 16, sizeof(uint64), cx);
		set->gens[set->n++] = new_gens[i];
	}
}

bool
sift_f2s_bridge_is_replacement(const void *owner, uint64 part_gen)
{
	for (BridgeSkipSet *it = skip_head; it != NULL; it = it->next)
	{
		if (it->owner != owner)
			continue;
		for (uint32 i = 0; i < it->n; i++)
			if (it->gens[i] == part_gen)
				return true;
		return false;
	}
	return false;
}

void
sift_f2s_bridge_mark_unnamed(const void *owner, MemoryContext cx, const SiftPartDesc *desc, uint64 part_id, const struct SiftPendDelIndex *dead)
{
	BridgeSkipSet *set = skip_set_get(owner, cx);

	for (uint32 j = 0; j < set->nunnamed; j++)
		if (set->unnamed[j].desc.part_gen == desc->part_gen)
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
