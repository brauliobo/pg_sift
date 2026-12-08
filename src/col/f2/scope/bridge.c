/*
 * col/f2/scope/bridge.c - shared-memory bridge between a compaction manifest commit and publication of a refreshed scope.
 */
#include "postgres.h"

#include "access/xact.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "storage/condition_variable.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/int.h"
#include "core/dispatch.h"
#include "core/horizon.h"
#include "core/memtrack.h"

#define SIFT_BRIDGE_NAME		"sift_scope_bridge_3"
#define SIFT_BRIDGE_STRIPES		8		/* the entries of a relation are in the stripe of its file, with a lock and a condition variable of their own */
#define SIFT_BRIDGE_STRIPE_SLOTS	32
#define SIFT_BRIDGE_SLOTS		(SIFT_BRIDGE_STRIPES * SIFT_BRIDGE_STRIPE_SLOTS)
#define SIFT_BRIDGE_WAIT_ITERS	50
#define SIFT_BRIDGE_WAIT_MS		10

typedef struct BridgeEntry
{
	bool		in_use;
	bool		ready;
	int			owner_pid;
	ProcNumber	owner_procno;
	RelFileLocator locator;
	uint64		serial;
	FullTransactionId fence;
	uint64		part_id;
	uint64		sum_old_ndead;
	uint64		old_dv_sig;
	uint32		nold;
	uint32		nnew;
	SiftPartDesc old_parts[SIFT_BRIDGE_MAX_OLD];
	uint64		new_gens[SIFT_BRIDGE_MAX_NEW];
	uint64		new_dv_sigs[SIFT_BRIDGE_MAX_NEW];
} BridgeEntry;

typedef struct BridgeStripe
{
	LWLock		lock;
	ConditionVariable cv;
	uint64		serial;
	BridgeEntry entries[SIFT_BRIDGE_STRIPE_SLOTS];
} BridgeStripe;

typedef struct BridgeShm
{
	int			tranche;
	BridgeStripe stripe[SIFT_BRIDGE_STRIPES];
} BridgeShm;

static BridgeShm *bridge_shm = NULL;

static void
bridge_init(SIFT_DSM_INIT_ARGS)
{
	BridgeShm  *s = ptr;

	memset(s, 0, sizeof(*s));
	s->tranche = sift_tranche_new("sift_scope_bridge");
	for (int i = 0; i < SIFT_BRIDGE_STRIPES; i++)
	{
		LWLockInitialize(&s->stripe[i].lock, s->tranche);
		ConditionVariableInit(&s->stripe[i].cv);
	}
}

static BridgeShm *
bridge_get(bool create)
{
	if (bridge_shm != NULL)
		return bridge_shm;
	bridge_shm = create ? sift_dsm_try(SIFT_BRIDGE_NAME, sizeof(BridgeShm), bridge_init) : sift_dsm_find(SIFT_BRIDGE_NAME, NULL);
	if (bridge_shm != NULL)
		sift_tranche_register(bridge_shm->tranche, "sift_scope_bridge");
	return bridge_shm;
}

static BridgeStripe *
stripe_of(BridgeShm *s, const RelFileLocator *loc)
{
	return &s->stripe[hash_bytes((const unsigned char *) loc, sizeof(*loc)) % SIFT_BRIDGE_STRIPES];
}

/* The stripe of a slot that sift_f2s_bridge_begin gave, and its entry */
static BridgeStripe *
slot_stripe(BridgeShm *s, int slot, BridgeEntry **e)
{
	BridgeStripe *st = &s->stripe[slot / SIFT_BRIDGE_STRIPE_SLOTS];

	*e = &st->entries[slot % SIFT_BRIDGE_STRIPE_SLOTS];
	return st;
}

/* Whether the backend that made the entry is alive: its PGPROC still carries its pid, read without ProcArrayLock, which no holder of the bridge lock waits for */
static bool
owner_alive(const BridgeEntry *e)
{
	return e->owner_pid == MyProcPid || (e->owner_procno != INVALID_PROC_NUMBER && GetPGProcByNumber(e->owner_procno)->pid == e->owner_pid);
}

static void
bridge_reap_dead(BridgeStripe *st)
{
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
	{
		BridgeEntry *e = &st->entries[i];

		if (e->in_use && !e->ready && !owner_alive(e))
			e->in_use = false;
	}
}

int
sift_f2s_bridge_begin(Relation rel, uint64 part_id, const SiftPartDesc *old_parts, int nold)
{
	BridgeShm  *s;
	BridgeStripe *st;
	int			slot = -1;
	uint64		sum_ndead = 0,
				old_dv_sig = 0;
	FullTransactionId fence = GetTopFullTransactionIdIfAny();

	if (nold <= 0 || nold > SIFT_BRIDGE_MAX_OLD)
		return -1;
	for (int i = 0; i < nold; i++)
	{
		sum_ndead += old_parts[i].ndead;
		old_dv_sig ^= sift_compact_part_dv_sig(&old_parts[i],
											   old_parts[i].dv_blk != InvalidBlockNumber ? sift_dv_stream_len(rel, old_parts[i].dv_blk) : 0);
	}
	s = bridge_get(true);
	if (s == NULL)
		return -1;
	if (!FullTransactionIdIsValid(fence))
		fence = ReadNextFullTransactionId();
	st = stripe_of(s, &rel->rd_locator);
	sift_shm_lock(&st->lock);
	bridge_reap_dead(st);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
	{
		if (!st->entries[i].in_use)
		{
			BridgeEntry *e = &st->entries[i];

			e->in_use = true;
			e->ready = false;
			e->serial = ++st->serial;
			e->fence = fence;
			e->owner_pid = MyProcPid;
			e->owner_procno = MyProcNumber;
			e->locator = rel->rd_locator;
			e->part_id = part_id;
			e->sum_old_ndead = sum_ndead;
			e->old_dv_sig = old_dv_sig;
			e->nold = (uint32) nold;
			e->nnew = 0;
			memcpy(e->old_parts, old_parts, (Size) nold * sizeof(SiftPartDesc));
			slot = (int) (st - s->stripe) * SIFT_BRIDGE_STRIPE_SLOTS + i;
			break;
		}
	}
	sift_shm_unlock(&st->lock);
	return slot;
}

void
sift_f2s_bridge_finish(int slot, Relation rel, uint64 part_id, const uint8 *key_lo,
					   const SiftCompactResult *res, const SiftPartDesc *before_parts, int nbefore)
{
	BridgeShm  *s;
	BridgeStripe *st;
	BridgeEntry *e;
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

	s = bridge_get(false);
	Assert(s != NULL);
	st = slot_stripe(s, slot, &e);
	sift_shm_lock(&st->lock);
	if (e->in_use && e->owner_pid == MyProcPid)
	{
		e->in_use = ok && res->locked_in_dv_sig == e->old_dv_sig && res->dead_dropped <= e->sum_old_ndead;
		e->nnew = nnew;
		if (e->in_use && nnew > 0)
		{
			memcpy(e->new_gens, res->out_gens, nnew * sizeof(uint64));
			memcpy(e->new_dv_sigs, res->out_dv_sigs, nnew * sizeof(uint64));
		}
		e->ready = e->in_use;
	}
	sift_shm_unlock(&st->lock);
	ConditionVariableBroadcast(&st->cv);
}

void
sift_f2s_bridge_abort(int slot)
{
	BridgeShm  *s;
	BridgeStripe *st;
	BridgeEntry *e;

	if (slot < 0 || slot >= SIFT_BRIDGE_SLOTS)
		return;
	s = bridge_get(false);
	Assert(s != NULL);
	st = slot_stripe(s, slot, &e);
	sift_shm_lock(&st->lock);
	if (e->in_use && e->owner_pid == MyProcPid)
		e->in_use = false;
	sift_shm_unlock(&st->lock);
	ConditionVariableBroadcast(&st->cv);
}

FullTransactionId
sift_f2s_bridge_fence(Relation rel)
{
	BridgeShm  *s = bridge_get(false);
	const RelFileLocator loc = rel->rd_locator;
	BridgeStripe *st;
	FullTransactionId fence = InvalidFullTransactionId;

	if (s == NULL)
		return fence;
	st = stripe_of(s, &loc);
	sift_shm_lock_shared(&st->lock);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
	{
		const BridgeEntry *e = &st->entries[i];

		if (e->in_use && RelFileLocatorEquals(e->locator, loc) && (e->ready || owner_alive(e)) &&
			(!FullTransactionIdIsValid(fence) || FullTransactionIdPrecedes(e->fence, fence)))
			fence = e->fence;
	}
	sift_shm_unlock(&st->lock);
	return fence;
}

typedef struct BridgeInputs
{
	uint64		serial;
	uint32		n;
	uint64		gens[SIFT_BRIDGE_MAX_OLD];
	bool		named;
} BridgeInputs;

static void
mark_named(Relation rel, BridgeInputs *inputs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);

	for (int i = 0; i < n; i++)
	{
		SiftScopeMeta summary;
		SiftGenMap	gens;

		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE))
			continue;
		sift_f2_scope_open_ref(rel, &refs[i], &summary, SIFT_SMETA_OPEN_LAZY_TOPK);
		sift_f2s_meta_map(&summary, &gens);
		for (int j = 0; j < SIFT_BRIDGE_STRIPE_SLOTS; j++)
			for (uint32 k = 0, at; k < inputs[j].n && !inputs[j].named; k++)
				inputs[j].named = sift_f2s_gen_map_find(&gens, inputs[j].gens[k], &at);
		sift_scope_meta_close(&summary);
	}
}

void
sift_f2s_bridge_prune(Relation rel)
{
	BridgeShm  *s = bridge_get(false);
	const RelFileLocator loc = rel->rd_locator;
	BridgeStripe *st;
	BridgeInputs inputs[SIFT_BRIDGE_STRIPE_SLOTS] = {0};
	bool		have = false;
	MemoryContext cx;
	MemoryContext old;

	if (s == NULL)
		return;
	st = stripe_of(s, &loc);
	sift_shm_lock_shared(&st->lock);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
	{
		const BridgeEntry *e = &st->entries[i];

		if (!e->in_use || !e->ready || !RelFileLocatorEquals(e->locator, loc))
			continue;
		inputs[i].serial = e->serial;
		inputs[i].n = e->nold;
		for (uint32 j = 0; j < e->nold; j++)
			inputs[i].gens[j] = e->old_parts[j].part_gen;
		have = true;
	}
	sift_shm_unlock(&st->lock);
	if (!have)
		return;

	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope bridge refs");
	old = MemoryContextSwitchTo(cx);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		mark_named(rel, inputs);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);

	sift_shm_lock(&st->lock);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
		if (inputs[i].n > 0 && !inputs[i].named && st->entries[i].serial == inputs[i].serial)
			st->entries[i].in_use = false;
	sift_shm_unlock(&st->lock);
}

bool
sift_f2s_bridge_lookup(Relation rel, uint64 old_gen, SiftPartDesc *out_desc,
					   uint64 *out_part_id, SiftPartDesc *out_old_parts, uint32 *out_nold,
					   uint64 *out_new_gens, uint64 *out_new_dv_sigs, uint32 *out_nnew)
{
	BridgeShm  *s = bridge_get(false);
	const RelFileLocator loc = rel->rd_locator;
	BridgeStripe *st;

	if (s == NULL)
		return false;
	st = stripe_of(s, &loc);
	ConditionVariablePrepareToSleep(&st->cv);
	for (int iter = 0; iter < SIFT_BRIDGE_WAIT_ITERS; iter++)
	{
		bool		pending = false;
		bool		found = false;

		sift_shm_lock_shared(&st->lock);
		for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS && !found; i++)
		{
			const BridgeEntry *e = &st->entries[i];

			if (!e->in_use || !RelFileLocatorEquals(e->locator, loc))
				continue;
			for (uint32 j = 0; j < e->nold; j++)
			{
				if (e->old_parts[j].part_gen != old_gen)
					continue;
				if (!e->ready)
				{
					pending |= owner_alive(e);
					break;
				}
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
				break;
			}
		}
		sift_shm_unlock(&st->lock);
		if (found || !pending)
		{
			ConditionVariableCancelSleep();
			return found;
		}
		ConditionVariableTimedSleep(&st->cv, SIFT_BRIDGE_WAIT_MS, PG_WAIT_EXTENSION);
	}
	ConditionVariableCancelSleep();
	return false;
}

/* ---- Per-query backend-local skip set for replacement part_gens and bridged unnamed inputs ---- */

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
