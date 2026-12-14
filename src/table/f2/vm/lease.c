/*
 * table/f2/vm/lease.c - the vblocks a backend may still put rows in (table/f2/vm/vm.h): the first vblock it reserved or reused in the transaction, published in the registry of shared memory
 * (core/shm/manifest.h) where VACUUM reads the floor below which a vblock is closed. A backend keeps one lease for each table it inserts into until it exits, but only a transaction that is
 * running holds one: at its end (commit, abort, prepare) the leases of the backend are idle, and a backend that finds the registry full, or VACUUM of the table, takes an idle lease away. A lease whose run
 * the backend can no longer fill (the run is used up, or the store that held it left the cache) is given back instead. The backend
 * that inserts again wakes its lease with its first row (sift_tbl_vm_lease_wake) and, where the lease was taken, drops the run it covered: the table takes a new run at its next row (no lock of the table is taken
 * for it, the pool of its addresses is in the memory of this backend). Where the registry has no slot even then, the backend gives back its least recently used lease, and where it has none to give back, or the registry
 * cannot be had, the insert goes on without a lease for the rest of the transaction: VACUUM sets no bit without a registry, and none of the tables of its bucket while a backend fills a run that has no slot (the registry counts them).
 * The leases are found by their file; a change of a relation (RELOID) marks its leases, and the next lease taken looks whether their files are gone. DISCARD ALL gives back the leases no transaction uses.
 */
#include "postgres.h"

#include <math.h>

#include "access/htup_details.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_class.h"
#include "storage/ipc.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/f2/meta.h"
#include "col/f2/store/store.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/dispatch.h"
#include "core/f2/vm_xlog.h"
#include "core/shm/budget.h"
#include "core/shm/manifest.h"
#include "table/f2/tbl.h"
#include "table/f2/vm/vm.h"

bool
sift_tbl_vm_active(Relation rel)
{
	return sift_vm_rmgr_active() && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP && !RecoveryInProgress();
}

static bool
lease_trackable(Relation rel)
{
	return rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP && !RecoveryInProgress();
}

typedef struct VmLease
{
	RelFileLocator locator;		/* the key */
	Oid			relid;
	uint32		relhash;		/* the RELOID hash value of relid */
	int			slot;			/* -1: the registry had none to give */
	uint64		seq;			/* the claim of the slot the lease holds */
	bool		idle;			/* the transaction that used it has ended (the slot may be taken away) */
	bool		counted;		/* the registry counts this run of vblocks as one with no slot */
	bool		stale;			/* in `stale`: its relation changed since, its file may be gone */
	uint64		lo;
	dlist_node	queue;
	dlist_node	lru;			/* in `lru`, the least recently used first */
	dlist_node	active;			/* in `active` while it is not idle */
	dlist_node	stale_node;
} VmLease;

static MemoryContext leases_cx;
static HTAB *leases;
static SiftPinLru eviction;
static dlist_head lru = DLIST_STATIC_INIT(lru);
static dlist_head active = DLIST_STATIC_INIT(active);
static dlist_head stale = DLIST_STATIC_INIT(stale);
static uint64 xact_epoch = 1;
static uint64 woken_epoch;
static RelFileLocator woken;

int			sift_tbl_vm_idle_leases;

static int
nleases(void)
{
	return leases == NULL ? 0 : (int) hash_get_num_entries(leases);
}

static VmLease *
lease_find(const RelFileLocator *locator)
{
	return leases == NULL ? NULL : hash_search(leases, locator, HASH_FIND, NULL);
}

static void
lease_set_start(VmLease *l, uint64 lo)
{
	l->lo = lo;
	if (l->slot >= 0)
		sift_shm_tid_lease_set(l->slot, lo);
}

static void
lease_set_idle(VmLease *l, bool idle)
{
	if (l->idle == idle)
		return;
	l->idle = idle;
	sift_lru_move(&eviction, &l->queue, !idle);
	sift_tbl_vm_idle_leases += idle ? 1 : -1;
	if (idle)
		dlist_delete(&l->active);
	else
		dlist_push_tail(&active, &l->active);
}

static void
lease_drop(VmLease *l)
{
	if (l->slot >= 0)
		sift_shm_tid_lease_release(l->slot, l->seq);
	if (l->counted)
		(void) sift_shm_tid_unleased(&l->locator, -1);
	if (l->idle)
		sift_tbl_vm_idle_leases--;
	else
		dlist_delete(&l->active);
	if (l->stale)
		dlist_delete(&l->stale_node);
	dlist_delete(&l->queue);
	dlist_delete(&l->lru);
	(void) hash_search(leases, &l->locator, HASH_REMOVE, NULL);
}

static void
leases_release_all(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &lru)
		lease_drop(dlist_container(VmLease, lru, it.cur));
}

/* The run of the lease is given up with it: the table takes a new one at its next row */
static void
lease_drop_run(VmLease *l)
{
	SiftF2Store *store = sift_f2_store_cached(l->relid);

	if (store != NULL && RelFileLocatorEquals(store->locator, l->locator))
		sift_tbl_f2_tid_reset(store);
	lease_drop(l);
}

/* Whether the backend may still put a row in the run of the lease: the store that holds the run is in the cache and the run is not used up */
static bool
lease_run_left(const VmLease *l)
{
	SiftF2Store *store = sift_f2_store_cached(l->relid);

	return store != NULL && RelFileLocatorEquals(store->locator, l->locator) &&
		sift_tbl_extra(store)->pool.next_vblock < sift_tbl_extra(store)->pool.end_vblock;
}

/* The end of a transaction: the leases it used are idle, and the runs that have no slot, or that the backend cannot fill any more, are given up */
static void
leases_end_xact(XactEvent event, void *arg pg_attribute_unused())
{
	dlist_mutable_iter it;

	if (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE)
		return;
	xact_epoch++;
	dlist_foreach_modify(it, &active)
	{
		VmLease    *l = dlist_container(VmLease, active, it.cur);

		if (l->slot < 0)
			lease_drop_run(l);
		else if (!lease_run_left(l))
			lease_drop(l);
		else
		{
			sift_shm_tid_lease_idle(l->slot);
			lease_set_idle(l, true);
		}
	}
}

void
sift_tbl_vm_lease_wake(Relation rel, SiftF2Store *store)
{
	VmLease    *l;

	if (woken_epoch == xact_epoch && RelFileLocatorEquals(woken, rel->rd_locator))
		return;
	woken = rel->rd_locator;
	woken_epoch = xact_epoch;
	if ((l = lease_find(&rel->rd_locator)) == NULL || !l->idle)
		return;
	sift_xact_touch();
	lease_set_idle(l, false);
	if (sift_shm_tid_lease_wake(l->slot, l->seq))
	{
		lease_set_start(l, sift_tbl_extra(store)->pool.next_vblock);
		dlist_move_tail(&lru, &l->lru);
	}
	else
	{
		SiftTblTidPool *p = &sift_tbl_extra(store)->pool;

		/* Lease was reclaimed (e.g. by VACUUM for VM/vblock recycling): discard unused run so tid_refill re-leases cleanly. */
		p->next_vblock = p->end_vblock = 0;
		p->next_off = FirstOffsetNumber;
		p->refill_vblocks = 0;
		lease_drop(l);
	}
}

/* A change of a relation marks its leases (no catalog is read in an invalidation): the next lease taken looks whether their files are gone */
static void
leases_invalidate(uint32 hashvalue)
{
	dlist_iter	it;

	dlist_foreach(it, &lru)
	{
		VmLease    *l = dlist_container(VmLease, lru, it.cur);

		if (!l->stale && sift_f2_inval_hits(l->relhash, hashvalue))
		{
			l->stale = true;
			dlist_push_tail(&stale, &l->stale_node);
		}
	}
}

/* A lease whose file is gone (TRUNCATE, a rewrite, DROP) holds its slot for nothing: the marked leases of this backend that name no file are let go when it takes a new one */
static void
leases_prune(void)
{
	while (!dlist_is_empty(&stale))
	{
		VmLease    *l = dlist_container(VmLease, stale_node, dlist_pop_head_node(&stale));
		HeapTuple	tup;
		bool		gone;

		l->stale = false;
		tup = SearchSysCache1(RELOID, ObjectIdGetDatum(l->relid));
		gone = !HeapTupleIsValid(tup);
		if (!gone)
		{
			gone = ((Form_pg_class) GETSTRUCT(tup))->relfilenode != l->locator.relNumber;
			ReleaseSysCache(tup);
		}
		if (gone)
			lease_drop(l);
	}
}

/* Only idle leases are eligible: an active transaction may still have indexed rows staged in memory. */
static bool
lease_evict_idle(void)
{
	VmLease    *l = sift_lru_first(&eviction, VmLease, queue);

	if (l == NULL)
		return false;
	lease_drop_run(l);
	return true;
}

/* The leases no transaction uses are given back, and with none left so is their memory */
static void
leases_evict_all(void *ctx pg_attribute_unused())
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &lru)
	{
		VmLease    *l = dlist_container(VmLease, lru, it.cur);

		if (l->idle)
			lease_drop_run(l);
	}
	if (leases == NULL || nleases() > 0)
		return;
	sift_cache_delete_context(leases_cx);
	leases_cx = NULL;
	leases = NULL;
}

static uint64
leases_oldest(void *ctx pg_attribute_unused())
{
	return UINT64_MAX;
}

static bool
leases_evict_one(void *ctx pg_attribute_unused())
{
	return false;
}

static const SiftCacheKind leases_kind = {"table_f2_vm_leases", leases_oldest, leases_evict_one, leases_evict_all};

static void
leases_init(void)
{
	static bool registered;
	HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(VmLease)};

	leases_cx = sift_cache_create_context("sift cache vm leases");
	ctl.hcxt = leases_cx;
	leases = hash_create("sift cache vm leases", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	if (registered)
		return;
	sift_shm_register_before_exit(leases_release_all, 0);
	sift_xact_callback(leases_end_xact, NULL);
	sift_f2_invalidator_register(leases_invalidate);
	sift_cache_register(&leases_kind);
	registered = true;
}

static VmLease *
lease_add(Relation rel)
{
	VmLease    *l;

	if (leases == NULL)
		leases_init();
	if (nleases() >= SIFT_SHM_TID_LEASES)
		(void) lease_evict_idle();
	l = hash_search(leases, &rel->rd_locator, HASH_ENTER, NULL);
	*l = (VmLease) {.locator = rel->rd_locator,.relid = RelationGetRelid(rel),.relhash = sift_f2_rel_hash(rel),.slot = -1,.lo = UINT64_MAX};
	dlist_push_tail(&active, &l->active);
	sift_lru_add(&eviction, &l->queue, true);
	dlist_push_tail(&lru, &l->lru);
	return l;
}

void
sift_tbl_vm_lease_open(Relation rel)
{
	VmLease    *l;

	sift_xact_touch();
	if (!lease_trackable(rel) || lease_find(&rel->rd_locator) != NULL)
		return;
	leases_prune();
	l = lease_add(rel);
	l->slot = sift_shm_tid_lease_acquire(&rel->rd_locator, &l->seq);
	if (l->slot < 0)
		l->counted = sift_shm_tid_unleased(&l->locator, 1);
}

void
sift_tbl_vm_lease_set(Relation rel, uint64 lo)
{
	VmLease    *l = lease_find(&rel->rd_locator);

	if (l != NULL && (l->lo == UINT64_MAX || lo < l->lo))
		lease_set_start(l, lo);
}

void
sift_tbl_vm_lease_release(Relation rel)
{
	VmLease    *l = lease_find(&rel->rd_locator);

	if (l != NULL)
		lease_drop(l);
}

void
sift_tbl_vm_fractions(Relation rel, BlockNumber nblocks, BlockNumber *allvisible, BlockNumber *allfrozen, double *allvisfrac)
{
	SiftShmIndexMeta peek;
	SiftColMetaPageData meta;
	double		total,
				visible,
				frozen;

	*allvisible = *allfrozen = 0;
	*allvisfrac = 0.0;
	if (!sift_vm_rmgr_active())
		return;
	meta = sift_col_meta_read(rel);
	peek = sift_col_meta_shm(rel, &meta);
	total = (double) peek.vm_total_vblocks;
	visible = peek.vm_all_visible_vblocks;
	frozen = peek.vm_all_frozen_vblocks;
	if (total <= 0)
		return;
	*allvisfrac = Min(visible / total, 1.0);
	*allvisible = (BlockNumber) rint(nblocks * *allvisfrac);
	*allfrozen = (BlockNumber) rint(nblocks * Min(frozen / total, *allvisfrac));
}
