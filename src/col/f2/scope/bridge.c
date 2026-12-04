/*
 * col/f2/scope/bridge.c - shared-memory compaction bridge so live scope queries never
 * hit scope_abandon() between a compaction manifest commit and sift_f2_scope_refresh().
 */
#include "postgres.h"

#include "miscadmin.h"
#include "storage/condition_variable.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "col/dsmreg.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/bridge.h"
#include "core/horizon.h"

#define SIFT_BRIDGE_NAME		"sift_scope_bridge_1"
#define SIFT_BRIDGE_SLOTS		32
#define SIFT_BRIDGE_WAIT_ITERS	50
#define SIFT_BRIDGE_WAIT_MS		10

typedef struct BridgeEntry
{
	bool		in_use;
	bool		ready;
	bool		unsafe;
	int			owner_pid;
	ProcNumber	owner_procno;
	RelFileLocator locator;
	uint64		part_id;
	uint64		sum_old_ndead;
	uint64		old_dv_sig;
	uint32		nold;
	uint32		nnew;
	SiftPartDesc old_parts[SIFT_BRIDGE_MAX_OLD];
	uint64		new_gens[SIFT_BRIDGE_MAX_NEW];
	uint64		new_dv_sigs[SIFT_BRIDGE_MAX_NEW];
} BridgeEntry;

typedef struct BridgeShm
{
	int			tranche;
	LWLock		lock;
	ConditionVariable cv;
	BridgeEntry entries[SIFT_BRIDGE_SLOTS];
} BridgeShm;

static BridgeShm *bridge_shm = NULL;
static BridgeShm bridge_local;
static bool bridge_local_init = false;

static void
bridge_init(SIFT_DSM_INIT_ARGS)
{
	BridgeShm  *s = ptr;

	memset(s, 0, sizeof(*s));
	s->tranche = sift_tranche_new("sift_scope_bridge");
	LWLockInitialize(&s->lock, s->tranche);
	ConditionVariableInit(&s->cv);
}

static BridgeShm *
bridge_get(void)
{
	if (bridge_shm != NULL)
		return bridge_shm;
	bridge_shm = sift_dsm_try(SIFT_BRIDGE_NAME, sizeof(BridgeShm), bridge_init);
	if (bridge_shm != NULL)
	{
		sift_tranche_register(bridge_shm->tranche, "sift_scope_bridge");
		return bridge_shm;
	}
	if (!bridge_local_init)
	{
		memset(&bridge_local, 0, sizeof(bridge_local));
		bridge_local_init = true;
	}
	return &bridge_local;
}

static inline bool
bridge_shared(const BridgeShm *s)
{
	return s != &bridge_local;
}

/* Whether the backend that made the entry is alive: its PGPROC still carries its pid, read without ProcArrayLock, which no holder of the bridge lock waits for */
static bool
owner_alive(const BridgeEntry *e)
{
	return e->owner_pid == MyProcPid || GetPGProcByNumber(e->owner_procno)->pid == e->owner_pid;
}

static void
bridge_reap_dead(BridgeShm *s)
{
	for (int i = 0; i < SIFT_BRIDGE_SLOTS; i++)
	{
		BridgeEntry *e = &s->entries[i];

		if (e->in_use && !owner_alive(e))
			e->in_use = false;
	}
}

int
sift_f2s_bridge_begin(Relation rel, uint64 part_id, const SiftPartDesc *old_parts, int nold)
{
	BridgeShm  *s;
	int			slot = -1;
	uint64		sum_ndead = 0,
				old_dv_sig = 0;

	if (nold <= 0 || nold > SIFT_BRIDGE_MAX_OLD)
		return -1;
	for (int i = 0; i < nold; i++)
	{
		sum_ndead += old_parts[i].ndead;
		old_dv_sig ^= sift_compact_part_dv_sig(&old_parts[i],
											   old_parts[i].dv_blk != InvalidBlockNumber ? sift_dv_stream_len(rel, old_parts[i].dv_blk) : 0);
	}
	s = bridge_get();
	if (bridge_shared(s))
		LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	bridge_reap_dead(s);
	for (int i = 0; i < SIFT_BRIDGE_SLOTS; i++)
	{
		if (!s->entries[i].in_use)
		{
			BridgeEntry *e = &s->entries[i];

			e->in_use = true;
			e->ready = false;
			e->unsafe = false;
			e->owner_pid = MyProcPid;
			e->owner_procno = MyProcNumber;
			e->locator = rel->rd_locator;
			e->part_id = part_id;
			e->sum_old_ndead = sum_ndead;
			e->old_dv_sig = old_dv_sig;
			e->nold = (uint32) nold;
			e->nnew = 0;
			memcpy(e->old_parts, old_parts, (Size) nold * sizeof(SiftPartDesc));
			slot = i;
			break;
		}
	}
	if (bridge_shared(s))
		LWLockRelease(&s->lock);
	return slot;
}

void
sift_f2s_bridge_finish(int slot, Relation rel, uint64 part_id, const uint8 *key_lo,
					   const SiftCompactResult *res, const SiftPartDesc *before_parts, int nbefore)
{
	BridgeShm  *s;
	bool		ok;
	uint32		nnew = 0;

	(void) rel;
	(void) part_id;
	(void) key_lo;
	(void) before_parts;
	(void) nbefore;
	if (slot < 0 || slot >= SIFT_BRIDGE_SLOTS)
		return;
	ok = res != NULL && res->has_locked_sig && !res->in_dv_changed &&
		res->nparts_out >= 0 && res->nparts_out <= SIFT_BRIDGE_MAX_NEW;
	if (ok)
		nnew = (uint32) res->nparts_out;

	s = bridge_get();
	if (bridge_shared(s))
		LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	{
		BridgeEntry *e = &s->entries[slot];

		if (e->in_use && e->owner_pid == MyProcPid)
		{
			if (!ok || res->locked_in_dv_sig != e->old_dv_sig || res->dead_dropped > e->sum_old_ndead)
				e->unsafe = true;
			e->nnew = nnew;
			if (nnew > 0)
			{
				memcpy(e->new_gens, res->out_gens, nnew * sizeof(uint64));
				memcpy(e->new_dv_sigs, res->out_dv_sigs, nnew * sizeof(uint64));
			}
			e->ready = true;
		}
	}
	if (bridge_shared(s))
	{
		LWLockRelease(&s->lock);
		ConditionVariableBroadcast(&s->cv);
	}
}

void
sift_f2s_bridge_abort(int slot)
{
	BridgeShm  *s;

	if (slot < 0 || slot >= SIFT_BRIDGE_SLOTS)
		return;
	s = bridge_get();
	if (bridge_shared(s))
		LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	if (s->entries[slot].in_use && s->entries[slot].owner_pid == MyProcPid)
		s->entries[slot].in_use = false;
	if (bridge_shared(s))
	{
		LWLockRelease(&s->lock);
		ConditionVariableBroadcast(&s->cv);
	}
}

void
sift_f2s_bridge_clear_rel(Relation rel)
{
	BridgeShm  *s = bridge_get();
	const RelFileLocator loc = rel->rd_locator;

	if (bridge_shared(s))
		LWLockAcquire(&s->lock, LW_EXCLUSIVE);
	for (int i = 0; i < SIFT_BRIDGE_SLOTS; i++)
	{
		BridgeEntry *e = &s->entries[i];

		if (e->in_use && e->owner_pid == MyProcPid && RelFileLocatorEquals(e->locator, loc))
			e->in_use = false;
	}
	if (bridge_shared(s))
	{
		LWLockRelease(&s->lock);
		ConditionVariableBroadcast(&s->cv);
	}
}

bool
sift_f2s_bridge_lookup(Relation rel, uint64 old_gen, SiftPartDesc *out_desc,
					   uint64 *out_part_id, SiftPartDesc *out_old_parts, uint32 *out_nold,
					   uint64 *out_new_gens, uint64 *out_new_dv_sigs, uint32 *out_nnew)
{
	BridgeShm  *s = bridge_get();
	const RelFileLocator loc = rel->rd_locator;
	const bool	shared = bridge_shared(s);

	if (shared)
		ConditionVariablePrepareToSleep(&s->cv);
	for (int iter = 0; iter < SIFT_BRIDGE_WAIT_ITERS; iter++)
	{
		bool		pending = false;
		bool		found = false;

		if (shared)
			LWLockAcquire(&s->lock, LW_SHARED);
		for (int i = 0; i < SIFT_BRIDGE_SLOTS && !found; i++)
		{
			const BridgeEntry *e = &s->entries[i];

			if (!e->in_use || !RelFileLocatorEquals(e->locator, loc))
				continue;
			for (uint32 j = 0; j < e->nold; j++)
			{
				if (e->old_parts[j].part_gen != old_gen)
					continue;
				if (!owner_alive(e))
					break;
				if (!e->ready)
				{
					pending = true;
					break;
				}
				if (!e->unsafe)
				{
					*out_desc = e->old_parts[j];
					*out_part_id = e->part_id;
					*out_nold = e->nold;
					memcpy(out_old_parts, e->old_parts, e->nold * sizeof(SiftPartDesc));
					*out_nnew = e->nnew;
					if (e->nnew > 0)
					{
						memcpy(out_new_gens, e->new_gens, e->nnew * sizeof(uint64));
						memcpy(out_new_dv_sigs, e->new_dv_sigs, e->nnew * sizeof(uint64));
					}
					found = true;
				}
				break;
			}
		}
		if (shared)
			LWLockRelease(&s->lock);
		if (found)
		{
			if (shared)
				ConditionVariableCancelSleep();
			return true;
		}
		if (!pending || !shared)
		{
			if (shared)
				ConditionVariableCancelSleep();
			return false;
		}
		ConditionVariableTimedSleep(&s->cv, SIFT_BRIDGE_WAIT_MS, PG_WAIT_EXTENSION);
	}
	if (shared)
		ConditionVariableCancelSleep();
	return false;
}

/* ---- Per-query backend-local skip set for replacement part_gens and bridged unnamed inputs ---- */

typedef struct BridgeSkipSet
{
	const void *owner;
	bool		pinned;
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
	sift_horizon_vacuum_read_begin(rel);
	set->pin_lock_rel = rel->rd_lockInfo.lockRelId;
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
		{
			set->cap = Max(set->cap * 2, 16);
			set->gens = set->gens == NULL
				? MemoryContextAlloc(cx, set->cap * sizeof(uint64))
				: repalloc(set->gens, set->cap * sizeof(uint64));
		}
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
sift_f2s_bridge_mark_unnamed(const void *owner, MemoryContext cx, const SiftPartDesc *desc, uint64 part_id)
{
	BridgeSkipSet *set = skip_set_get(owner, cx);

	for (uint32 j = 0; j < set->nunnamed; j++)
		if (set->unnamed[j].desc.part_gen == desc->part_gen)
			return;
	if (set->nunnamed == set->unnamed_cap)
	{
		set->unnamed_cap = Max(set->unnamed_cap * 2, 8);
		set->unnamed = set->unnamed == NULL
			? MemoryContextAlloc(cx, set->unnamed_cap * sizeof(SiftBridgeUnnamed))
			: repalloc(set->unnamed, set->unnamed_cap * sizeof(SiftBridgeUnnamed));
	}
	set->unnamed[set->nunnamed++] = (SiftBridgeUnnamed) {.desc = *desc,.part_id = part_id};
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
