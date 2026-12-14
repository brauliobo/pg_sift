/*
 * col/f2/scope/bridge.c - shared-memory bridge between a compaction manifest commit and publication of a refreshed scope.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/xact.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "storage/condition_variable.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "storage/proc.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/int.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/dispatch.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/u64set.h"

#define SIFT_BRIDGE_NAME		"sift_scope_bridge_6"
#define SIFT_BRIDGE_MAX_EXTENTS	1024
#define SIFT_BRIDGE_STRIPES		8		/* the entries of a relation are in the stripe of its file, with a lock and a condition variable of their own */
#define SIFT_BRIDGE_STRIPE_SLOTS	32
#define SIFT_BRIDGE_STRIPE_BUILDS	8
#define SIFT_BRIDGE_WAIT_ITERS	50
#define SIFT_BRIDGE_WAIT_MS		10

typedef struct BridgeBuild { bool in_use; int owner_pid; ProcNumber owner_procno; RelFileLocator locator; uint64 since_serial; } BridgeBuild;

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
	uint32		nold;
	uint32		nnew;
	uint32		nextents;
	SiftExtent extents[SIFT_BRIDGE_MAX_EXTENTS];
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
	BridgeBuild builds[SIFT_BRIDGE_STRIPE_BUILDS];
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
		LWLockInitialize(&s->stripe[i].lock, s->tranche), ConditionVariableInit(&s->stripe[i].cv);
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
stripe_of(BridgeShm *s, const RelFileLocator *loc) { return &s->stripe[hash_bytes((const unsigned char *) loc, sizeof(*loc)) % SIFT_BRIDGE_STRIPES]; }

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
pid_alive(int pid, ProcNumber procno) { return pid == MyProcPid || (procno != INVALID_PROC_NUMBER && GetPGProcByNumber(procno)->pid == pid); }

static bool
owner_alive(const BridgeEntry *e) { return pid_alive(e->owner_pid, e->owner_procno); }

static void
bridge_reap_dead_builds(BridgeStripe *st)
{
	sift_phase_visit(sift_resource_id(scope_bridge_capture, reap_dead_builds_visits, count));
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_BUILDS; i++)
		if (st->builds[i].in_use && !pid_alive(st->builds[i].owner_pid, st->builds[i].owner_procno))
			st->builds[i].in_use = false;
}

static uint64
bridge_min_build_serial(const BridgeStripe *st, const RelFileLocator *loc)
{
	uint64		min_serial = PG_UINT64_MAX;

	sift_phase_visit(sift_resource_id(scope_bridge_capture, min_build_serial_visits, count));
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_BUILDS; i++)
		if (st->builds[i].in_use && RelFileLocatorEquals(st->builds[i].locator, *loc) &&
			pid_alive(st->builds[i].owner_pid, st->builds[i].owner_procno) && st->builds[i].since_serial < min_serial)
			min_serial = st->builds[i].since_serial;
	return min_serial;
}

static bool
bridge_has_active_build(Relation rel)
{
	BridgeShm  *s = bridge_get(false);
	if (s == NULL)
		return false;
	BridgeStripe *st = stripe_of(s, &rel->rd_locator);
	sift_shm_lock_shared(&st->lock);
	bool active = bridge_min_build_serial(st, &rel->rd_locator) != PG_UINT64_MAX;
	sift_shm_unlock(&st->lock);
	return active;
}

static void
bridge_reap_dead(BridgeStripe *st)
{
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
		if (st->entries[i].in_use && !st->entries[i].ready && !owner_alive(&st->entries[i]))
			st->entries[i].in_use = false;
}

static bool
bridge_input_extents(Relation rel, uint64 part_id, const char *inputs, Size stride, int ndesc, SiftExtVec *ext)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift bridge input extents");
	bool		ok = true;

	for (int i = 0; i < ndesc && ok; i++)
	{
		const SiftPartDesc *desc = (const SiftPartDesc *) (inputs + i * stride);
		int			n = 0;
		MemoryContext old = MemoryContextSwitchTo(cx);
		SiftExtent *dvext;
		int			ndv = sift_dv_extents(rel, desc, &dvext);
		SiftExtent *blocks = NULL;

		if (!(desc->ext_flags & SIFT_PART_EXT_REMOTE))
		{
			const SiftPart *part = sift_part_open_desc(rel, desc, (uint32) part_id);

			if (!part->is_packed)
				blocks = sift_part_blocks(part, &n);
		}
		MemoryContextSwitchTo(old);
		ok = ext->n + n + ndv + 1 <= SIFT_BRIDGE_MAX_EXTENTS;
		if (ok)
		{
			for (int j = 0; j < n; j++)
				sift_ext_vec_add(ext, &blocks[j]);
			if (desc->flags & SIFT_PART_FLAG_PACKED_SLOT)
				sift_ext_vec_add(ext, &(SiftExtent) {desc->header_blk, 1});
			for (int j = 0; j < ndv; j++)
				sift_ext_vec_add(ext, &dvext[j]);
		}
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	return ok;
}

static uint64
part_dv_sig(const SiftPartDesc *d, uint32 stream_len)
{
	uint64		h = d->part_gen ^ UINT64CONST(0x9e3779b97f4a7c15);

	h ^= ((uint64) d->dv_blk << 32) | stream_len;
	h *= UINT64CONST(0xbf58476d1ce4e5b9);
	h ^= d->dv_gen ^ (d->ndead * UINT64CONST(0x94d049bb133111eb));
	return h ^ (h >> 31);
}

int
sift_f2s_bridge_begin(Relation rel, uint64 part_id, const char *inputs, Size stride, int nold,
					   const SiftPartDesc *outputs, int nnew)
{
	BridgeShm  *s;
	BridgeStripe *st;
	int			slot = -1;
	uint64		new_sigs[SIFT_BRIDGE_MAX_NEW];
	FullTransactionId fence = GetTopFullTransactionIdIfAny();
	SiftExtVec ext = {0};

	sift_phase_visit(sift_resource_id(scope_bridge_capture, bridge_begin_visits, count));
	if (nold <= 0 || nold > SIFT_BRIDGE_MAX_OLD || nnew > SIFT_BRIDGE_MAX_NEW)
		return -1;
	s = bridge_get(true);
	if (s == NULL)
		return -1;
	if (!bridge_input_extents(rel, part_id, inputs, stride, nold, &ext))
	{
		if (ext.ext != NULL)
			pfree(ext.ext);
		return -1;
	}
	for (int i = 0; i < nnew; i++)
		new_sigs[i] = part_dv_sig(&outputs[i],
											  outputs[i].dv_blk != InvalidBlockNumber ? sift_dv_stream_len(rel, outputs[i].dv_blk) : 0);
	if (!FullTransactionIdIsValid(fence))
		fence = ReadNextFullTransactionId();
	st = stripe_of(s, &rel->rd_locator);
	sift_shm_lock(&st->lock);
	bridge_reap_dead(st);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
		if (!st->entries[i].in_use)
		{
			slot = i;
			break;
		}
	if (slot >= 0)
	{
		BridgeEntry *e = &st->entries[slot];

		e->in_use = true; e->ready = false; e->serial = ++st->serial; e->fence = fence;
		e->owner_pid = MyProcPid; e->owner_procno = MyProcNumber; e->locator = rel->rd_locator;
		e->part_id = part_id; e->nold = (uint32) nold; e->nnew = (uint32) nnew; e->nextents = ext.n;
		if (ext.n > 0)
			memcpy(e->extents, ext.ext, ext.n * sizeof(SiftExtent));
		for (int j = 0; j < nold; j++)
			memcpy(&e->old_parts[j], inputs + j * stride, sizeof(SiftPartDesc));
		for (int j = 0; j < nnew; j++)
			e->new_gens[j] = outputs[j].part_gen, e->new_dv_sigs[j] = new_sigs[j];
		slot += (int) (st - s->stripe) * SIFT_BRIDGE_STRIPE_SLOTS;
	}
	sift_shm_unlock(&st->lock);
	if (ext.ext != NULL)
		pfree(ext.ext);
	return slot;
}

void
sift_f2s_bridge_finish(int slot, bool committed)
{
	BridgeEntry *e;
	if (slot < 0)
		return;
	BridgeShm *s = bridge_get(false);
	Assert(s != NULL);
	BridgeStripe *st = slot_stripe(s, slot, &e);
	sift_shm_lock(&st->lock);
	Assert(e->in_use && e->owner_pid == MyProcPid);
	e->ready = e->in_use = committed;
	sift_shm_unlock(&st->lock);
	ConditionVariableBroadcast(&st->cv);
}

bool
sift_f2s_bridge_fence(Relation rel, BlockNumber start, uint32 nblocks, FullTransactionId release)
{
	BridgeShm  *s = bridge_shm;
	const RelFileLocator loc = rel->rd_locator;
	BridgeStripe *st;
	bool		held = false;

	if (s == NULL)
		return false;
	st = stripe_of(s, &loc);
	LWLockAcquire(&st->lock, LW_SHARED);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS && !held; i++)
	{
		const BridgeEntry *e = &st->entries[i];

		if (!e->in_use || !RelFileLocatorEquals(e->locator, loc) || !(e->ready || owner_alive(e)) ||
			FullTransactionIdPrecedes(release, e->fence))
			continue;
		for (uint32 j = 0; j < e->nextents && !held; j++)
		{
			const SiftExtent *ext = &e->extents[j];

			held = start < (uint64) ext->start + ext->nblocks && ext->start < (uint64) start + nblocks;
		}
	}
	LWLockRelease(&st->lock);
	return held;
}

void
sift_f2s_bridge_attach(void) { (void) bridge_get(false); }

typedef struct BridgeInputs
{
	uint64		serial;
	uint32		n;
	uint64		gens[SIFT_BRIDGE_MAX_OLD];
	uint32		nnew;
	uint64		new_gens[SIFT_BRIDGE_MAX_NEW];
	bool		named;
} BridgeInputs;

static List *
scope_dependents(Relation rel)
{
	const Oid	base = RelationGetRelid(rel);
	const Oid	am = sift_catalog()->scope_am;
	Relation	heap = rel;
	List	   *oids;
	List	   *scopes = NIL;

	if (rel->rd_index != NULL)
		heap = table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock);
	oids = RelationGetIndexList(heap);

	foreach_oid(oid, oids)
		if (sift_relid_relam(oid) == am && sift_derived_base_oid(heap, oid) == base)
			scopes = lappend_oid(scopes, oid);
	list_free(oids);
	if (heap != rel)
		table_close(heap, AccessShareLock);
	return scopes;
}

bool
sift_f2s_bridge_needed(Relation rel)
{
	List	   *scopes;
	bool		needed;

	if (sift_f2_scoped(rel) || bridge_has_active_build(rel))
		return true;
	scopes = scope_dependents(rel);
	needed = scopes != NIL;
	list_free(scopes);
	return needed;
}

static void
mark_summary(const SiftScopeMeta *summary, BridgeInputs *inputs)
{
	MemoryContext old = MemoryContextSwitchTo(summary->owner);
	SiftGenMap	gens;

	sift_f2s_meta_map(summary, &gens);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
		for (uint32 j = 0, at; j < inputs[i].n && !inputs[i].named; j++)
			inputs[i].named = sift_f2s_gen_map_find(&gens, inputs[i].gens[j], &at);
	MemoryContextSwitchTo(old);
}

static void
mark_derived(Relation base, Oid oid, BridgeInputs *inputs)
{
	Relation	index = try_index_open(oid, AccessShareLock);

	if (index == NULL)
		return;
	sift_horizon_vacuum_read_begin(index);
	PG_TRY();
	{
		SiftScopeStorage storage = {.base = base,.summaries = index};
		SiftScopeMeta summary;

		if (sift_index_ready(index) && sift_scope_storage_open(&storage, 0, &summary, SIFT_SMETA_OPEN_LAZY_TOPK))
		{
			mark_summary(&summary, inputs);
			sift_scope_meta_close(&summary);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(index);
		index_close(index, AccessShareLock);
	}
	PG_END_TRY();
}

static void
mark_named(Relation rel, BridgeInputs *inputs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);

	for (int i = 0; i < n; i++)
	{
		SiftScopeMeta summary;

		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE))
			continue;
		sift_f2_scope_open_ref(rel, &refs[i], &summary, SIFT_SMETA_OPEN_LAZY_TOPK);
		mark_summary(&summary, inputs);
		sift_scope_meta_close(&summary);
	}
	foreach_oid(oid, scope_dependents(rel))
		mark_derived(rel, oid, inputs);
}

void
sift_f2s_bridge_prune(Relation rel)
{
	BridgeShm  *s = bridge_get(false);
	const RelFileLocator loc = rel->rd_locator;
	BridgeStripe *st;
	BridgeInputs inputs[SIFT_BRIDGE_STRIPE_SLOTS] = {0};
	uint64		min_build;
	bool		have = false;
	MemoryContext cx;
	MemoryContext old;

	if (s == NULL)
		return;
	st = stripe_of(s, &loc);
	sift_shm_lock_shared(&st->lock);
	min_build = bridge_min_build_serial(st, &loc);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
	{
		const BridgeEntry *e = &st->entries[i];

		if (!e->in_use || !e->ready || !RelFileLocatorEquals(e->locator, loc))
			continue;
		inputs[i].serial = e->serial;
		inputs[i].n = e->nold;
		inputs[i].nnew = e->nnew;
		inputs[i].named = e->serial > min_build;
		memcpy(inputs[i].new_gens, e->new_gens, e->nnew * sizeof(uint64));
		for (uint32 j = 0; j < e->nold; j++)
			inputs[i].gens[j] = e->old_parts[j].part_gen;
		have |= !inputs[i].named;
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
		for (int hop = 1; hop < SIFT_BRIDGE_MAX_HOPS; hop++)
			for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
				for (uint32 j = 0; inputs[i].named && j < inputs[i].nnew; j++)
					for (int k = 0; k < SIFT_BRIDGE_STRIPE_SLOTS; k++)
						for (uint32 o = 0; !inputs[k].named && o < inputs[k].n; o++)
							inputs[k].named = inputs[k].gens[o] == inputs[i].new_gens[j];
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);

	sift_shm_lock(&st->lock);
	bridge_reap_dead_builds(st);
	min_build = bridge_min_build_serial(st, &loc);
	for (int i = 0; i < SIFT_BRIDGE_STRIPE_SLOTS; i++)
		if (inputs[i].n > 0 && !inputs[i].named && inputs[i].serial <= min_build &&
			st->entries[i].serial == inputs[i].serial)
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

typedef struct BridgeCoverage
{
	Relation	rel;
	const SiftGenMap *live;
	const SiftGenMap *named;
	SiftGenMap *covered;
	SiftU64Set walked;
	SiftU64Set replacements;
	SiftU64Set seen_inputs;
	struct
	{
		uint64		gen;
		uint64		rows;
	}		   *input;
	uint32		ninput;
	uint32		cap;
} BridgeCoverage;

static bool
bridge_chain_live(BridgeCoverage *c, uint64 gen, uint32 hop)
{
	SiftPartDesc desc, inputs[SIFT_BRIDGE_MAX_OLD];
	uint64		part_id, outputs[SIFT_BRIDGE_MAX_NEW], sigs[SIFT_BRIDGE_MAX_NEW];
	uint32		at, nold, nnew;

	if (sift_f2s_gen_map_find(c->live, gen, &at))
	{
		sift_f2s_gen_map_put(c->covered, gen, 0);
		return true;
	}
	if (hop == SIFT_BRIDGE_MAX_HOPS ||
		!sift_f2s_bridge_lookup(c->rel, gen, &desc, &part_id, inputs, &nold, outputs, sigs, &nnew))
		return false;
	if (!sift_u64set_add(&c->walked, inputs[0].part_gen))
		return true;
	for (uint32 i = 0; i < nnew; i++)
	{
		sift_u64set_add(&c->replacements, outputs[i]);
		if (!bridge_chain_live(c, outputs[i], hop + 1))
			return false;
	}
	for (uint32 i = 0; i < nold; i++)
	{
		const uint64 input = inputs[i].part_gen;

		if (sift_f2s_gen_map_find(c->named, input, &at) || !sift_u64set_add(&c->seen_inputs, input))
			continue;
		if (c->ninput == c->cap)
		{
			uint32		cap = Max(16U, c->cap * 2);

			c->input = c->input == NULL ? palloc(cap * sizeof(*c->input)) : repalloc(c->input, cap * sizeof(*c->input));
			c->cap = cap;
		}
		c->input[c->ninput].gen = input;
		c->input[c->ninput++].rows = inputs[i].nrows - inputs[i].ndead;
	}
	return true;
}

bool
sift_f2s_bridge_coverage(Relation rel, const uint64 *retired, uint32 nretired, const SiftGenMap *live,
						 const SiftGenMap *named, SiftGenMap *covered, uint64 *unnamed_rows)
{
	BridgeCoverage c = {.rel = rel,.live = live,.named = named,.covered = covered};
	bool		ok = true;

	sift_u64set_init(&c.walked, 0);
	sift_u64set_init(&c.replacements, 0);
	sift_u64set_init(&c.seen_inputs, 0);
	for (uint32 i = 0; i < nretired && ok; i++)
		ok = bridge_chain_live(&c, retired[i], 0);
	for (uint32 i = 0; i < c.ninput; i++)
		if (!sift_u64set_has(&c.replacements, c.input[i].gen))
			*unnamed_rows += c.input[i].rows;
	if (c.input != NULL)
		pfree(c.input);
	sift_u64set_free(&c.seen_inputs);
	sift_u64set_free(&c.replacements);
	sift_u64set_free(&c.walked);
	return ok;
}

bool
sift_f2s_bridge_deletes(Relation rel, Snapshot snap, const SiftPartDesc *desc, uint64 part_id,
					   uint64 expected_sig, SiftBridgeDeletes *dead)
{
	const uint32 slen = desc->dv_blk != InvalidBlockNumber ? sift_dv_stream_len(rel, desc->dv_blk) : 0;
	MemoryContext cx, old;
	SiftPart   *part;
	const SiftGranuleDesc *dir;
	SiftDv	   *dv;
	uint16	   *rows;
	bool		ok = true;

	if (part_dv_sig(desc, slen) == expected_sig || desc->dv_blk == InvalidBlockNumber)
		return true;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift bridge deletes");
	old = MemoryContextSwitchTo(cx);
	part = sift_part_open_desc(rel, desc, (uint32) part_id);
	dir = sift_part_granule_dir(rel, part);
	rows = palloc(Max(part->hdr.ngranules, 1) * sizeof(uint16));
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
		rows[g] = dir[g].nrows;
	dv = sift_dv_read(rel, desc, (uint32) part_id, rows);
	for (int i = 0; i < dv->ndirty && ok; i++)
	{
		const uint32 g = dv->gran[i].granule_id;
		uint16		visible[SIFT_GRANULE_ROWS];
		uint32		n = sift_dv_visible_rows(&dv->gran[i], snap, visible, lengthof(visible));
		uint64	   *tids;

		if (n == 0)
			continue;
		if (n > SIFT_SCOPE_OVERLAY_MAX_ROWS - dead->n)
		{
			ok = false;
			break;
		}
		tids = sift_part_read_tids(rel, part, dir, g);
		if (dead->n + n > dead->cap)
		{
			const uint32 cap = Min(SIFT_SCOPE_OVERLAY_MAX_ROWS, Max(dead->n + n, Max(64U, dead->cap * 2)));

			dead->tids = dead->tids == NULL ? MemoryContextAlloc(old, cap * sizeof(uint64)) :
				repalloc(dead->tids, cap * sizeof(uint64));
			dead->cap = cap;
		}
		for (uint32 j = 0; j < n; j++)
			dead->tids[dead->n++] = tids[visible[j]];
		pfree(tids);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return ok;
}

typedef struct BridgeBuildHold { int slot; bool deferred; SubTransactionId subxid; } BridgeBuildHold;
static BridgeBuildHold build_holds[SIFT_BRIDGE_STRIPES * SIFT_BRIDGE_STRIPE_BUILDS];
static int	nbuild_holds;
static bool build_exit_registered, build_xact_registered;

static void
bridge_build_release_slot(int slot)
{
	if (slot < 0 || bridge_shm == NULL)
		return;
	BridgeStripe *st = &bridge_shm->stripe[slot / SIFT_BRIDGE_STRIPE_BUILDS];
	BridgeBuild *b = &st->builds[slot % SIFT_BRIDGE_STRIPE_BUILDS];
	sift_shm_lock(&st->lock);
	if (b->in_use && b->owner_pid == MyProcPid)
		b->in_use = false;
	sift_shm_unlock(&st->lock);
}

static void
bridge_build_exit_cb(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(scope_bridge_capture, build_exit_cb_visits, count));
	while (nbuild_holds > 0)
		bridge_build_release_slot(build_holds[--nbuild_holds].slot);
}

static void
bridge_build_xact_cb(XactEvent event, void *arg pg_attribute_unused())
{
	if (sift_xact_is_end(event))
		bridge_build_exit_cb(0, 0);
}

static void
bridge_build_subxact_cb(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	sift_phase_visit(sift_resource_id(scope_bridge_capture, build_subxact_cb_visits, count));
	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	for (int i = nbuild_holds - 1; i >= 0; i--)
	{
		if (!build_holds[i].deferred || build_holds[i].subxid != mySubid)
			continue;
		if (event == SUBXACT_EVENT_ABORT_SUB)
			bridge_build_release_slot(build_holds[i].slot), build_holds[i] = build_holds[--nbuild_holds];
		else
			build_holds[i].subxid = parentSubid;
	}
}

int
sift_f2s_bridge_build_begin(Relation rel)
{
	BridgeShm  *s = bridge_get(true);
	const RelFileLocator loc = rel->rd_locator;
	int			slot = -1, free_i = 0;

	sift_phase_visit(sift_resource_id(scope_bridge_capture, build_begin_visits, count));
	if (s == NULL || nbuild_holds >= (int) lengthof(build_holds))
		return -1;
	if (!build_exit_registered)
		before_shmem_exit(bridge_build_exit_cb, 0), build_exit_registered = true;
	BridgeStripe *st = stripe_of(s, &loc);
	sift_shm_lock(&st->lock);
	bridge_reap_dead_builds(st);
	while (free_i < SIFT_BRIDGE_STRIPE_BUILDS && st->builds[free_i].in_use)
		free_i++;
	if (free_i < SIFT_BRIDGE_STRIPE_BUILDS)
	{
		uint64 since = st->serial;
		for (int j = 0; j < SIFT_BRIDGE_STRIPE_SLOTS; j++)
			if (st->entries[j].in_use && !st->entries[j].ready &&
				RelFileLocatorEquals(st->entries[j].locator, loc) && st->entries[j].serial <= since)
				since = st->entries[j].serial - 1;
		st->builds[free_i] = (BridgeBuild) {.in_use = true,.owner_pid = MyProcPid,.owner_procno = MyProcNumber,.locator = loc,.since_serial = since};
		slot = (int) (st - s->stripe) * SIFT_BRIDGE_STRIPE_BUILDS + free_i;
	}
	sift_shm_unlock(&st->lock);
	if (slot >= 0)
		build_holds[nbuild_holds++] = (BridgeBuildHold) {.slot = slot,.deferred = false,.subxid = InvalidSubTransactionId};
	return slot;
}

void
sift_f2s_bridge_build_end(int slot, bool defer_to_xact)
{
	sift_phase_visit(sift_resource_id(scope_bridge_capture, build_end_visits, count));
	if (slot < 0)
		return;
	if (defer_to_xact)
	{
		sift_xact_touch();
		if (!build_xact_registered)
			sift_xact_callback(bridge_build_xact_cb, NULL), sift_subxact_callback(bridge_build_subxact_cb, NULL), build_xact_registered = true;
		for (int i = 0; i < nbuild_holds; i++)
			if (build_holds[i].slot == slot)
			{
				build_holds[i].deferred = true, build_holds[i].subxid = GetCurrentSubTransactionId();
				return;
			}
		return;
	}
	for (int i = nbuild_holds - 1; i >= 0; i--)
		if (build_holds[i].slot == slot)
		{
			build_holds[i] = build_holds[--nbuild_holds];
			break;
		}
	bridge_build_release_slot(slot);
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
sift_f2s_bridge_mark_unnamed(const void *owner, MemoryContext cx, const SiftPartDesc *desc, uint64 part_id, const SiftPendDelIndex *dead)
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
