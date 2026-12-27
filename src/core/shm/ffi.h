#ifndef SIFT_CORE_SHM_FFI_H
#define SIFT_CORE_SHM_FFI_H

#include "postgres.h"
#include "storage/dsm.h"
#include "storage/lwlock.h"
#include "core/compat.h"
#include "access/xlog.h"
#include "miscadmin.h"
#include "utils/dsa.h"
#include "utils/memutils.h"
#include "core/shm/budget.h"
#include "port/atomics.h"
#include "storage/block.h"
#include "storage/relfilelocator.h"
#include "core/host.h"

typedef void (*SiftDsmInit) (SIFT_DSM_INIT_ARGS);

/* A named LWLock tranche allocated once per postmaster in shared memory and registered in this backend */
extern int	sift_tranche_shared(const char *name);

/*
 * The table, or NULL where it cannot be had: the directory is full, it is not the directory of this library, or the system has no memory for the segment of the table or of the
 * directory (no room in /dev/shm, no more segments; sift_dsm_why says which). Never an error for a shortage, wherever it is called (a parallel worker, a background worker and a statement that writes cannot start the
 * subtransaction of sift_dsm_attach): the caller goes without the table and decides what that costs
 */
extern void *sift_dsm_try(const char *name, Size size, SiftDsmInit init);
/* Retain an idle table with its build. A DSA control exposes the pinned handle in its first aligned word. */
extern void *sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area);
/* Why the last sift_dsm_try of this backend gave NULL */
extern const char *sift_dsm_why(void);
/* The table as sift_dsm_try gives it, an ERROR where that gives NULL: for sift_dsm_attach, which catches it, and the tests */
extern void *sift_dsm_join(const char *name, Size size, SiftDsmInit init);
/* A table of this library that exists, mapped in this backend; NULL where there is none: nothing is made. *size: what the directory records (may be NULL) */
extern void *sift_dsm_find(const char *name, Size *size);
#define SIFT_DSM_CODE_ID_BYTES 16
extern const char *sift_dsm_code_id(void);
/* The identity of the code of this library (scripts/build/code-id.sh), whatever a test sets for its tables */
extern const char *sift_library_build(void);
/* Entry i of the tables of this library, for sift.shared_memory(): false past the last, an empty name where the entry is free or another library's */
#define SIFT_DSM_NAME_LEN	40
/*
 * Whether the postmaster has not been told yet why this table is not shared (or has been told another reason): the caller logs it then. The record is a table of the directory
 * (col/shmstatus.c) that sift.shared_memory() reads; where even that cannot be made, every backend says it.
 */
extern bool sift_shm_first(const char *name, const char *reason);

/* NULL (and *failed set, so that the backend does not try again) where the table could not be had; `what` names what is not shared, `guc` the setting that turns it off (NULL: none) */
extern void *sift_dsm_attach(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail);

#ifdef SIFT_TESTING
/* sift.test_dsm_fail: parts of table names whose segment cannot be made, as when /dev/shm is full ("bgworker:" before a part: for background workers only) */
extern PGDLLIMPORT char *sift_test_dsm_fail;
/* The identity of the library that asks for a table, as a test sets it (sift._test_dsm_layout): a library of another layout */
extern char sift_dsm_test_build[SIFT_DSM_CODE_ID_BYTES];
/* Entry i of the directory of the tables (sift._test_dsm_entries): false past the last; a free entry has the handle DSM_HANDLE_INVALID */
extern uint32 sift_dsm_test_magic(uint32 magic);
extern void sift_dsm_test_leak_user(void);
extern void sift_dsm_test_register(const char *name, Size size, SiftDsmInit init);
extern bool sift_dsm_entry(int i, bool others_only, const char **name, const char **build, uint64 *size, dsm_handle *handle, uint32 *users);

#define SIFT_DSM_DEFERRED_MAX	8
typedef struct SiftDsmDeferred
{
	char		name[48];
	int64		n;
} SiftDsmDeferred;
extern SiftDsmDeferred sift_dsm_deferred[SIFT_DSM_DEFERRED_MAX];
#endif

typedef struct SiftShmDsa
{
	/* The first aligned word of a warm DSM control lets the registry unpin its DSA across builds. */
	dsa_handle	handle;
	LWLock		lock;
	bool		pinned;
	uint32		users;
} SiftShmDsa;

static inline dsa_area *
sift_shm_dsa_attach(SiftShmDsa *shared, int tranche, dsa_area **local, MemoryContext *cx, bool *registered,
				   bool create, bool keep, const char *ctx_name, const char *test_name,
				   pg_on_exit_callback leave, Datum arg)
{
	MemoryContext old = CurrentMemoryContext;
	dsa_area   *volatile a = NULL;
	uint32		holdoff;

	if (*local != NULL || sift_shm_is_exiting())
		return *local;
	LWLockAcquire(&shared->lock, LW_EXCLUSIVE);
	if (!create && shared->handle == DSA_HANDLE_INVALID)
	{
		LWLockRelease(&shared->lock);
		return NULL;
	}
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
#if defined(SIFT_TESTING) && !defined(SIFT_BC_STANDALONE)
		if (test_name != NULL && sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, test_name) != NULL)
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: DSA attach failed (%s)", test_name)));	/* check-errors: allow */
#endif
		/* MEM[MEM-IDLE-13]: backend-local handles for shared DSA caches */
		*cx = sift_shm_create_context(ctx_name);
		MemoryContextSwitchTo(*cx);
		if (shared->handle != DSA_HANDLE_INVALID)
			a = dsa_attach(shared->handle);
		else
		{
			/* MEM[MEM-CORE-10]: DSM-backed areas for shared snapshots, blocks, hashes and leases */
			a = dsa_create(tranche);
			if (keep || RecoveryInProgress())
			{
				dsa_pin(a);
				shared->pinned = true;
			}
			shared->handle = dsa_get_handle(a);
		}
		dsa_pin_mapping(a);
	}
	PG_CATCH();
	{
		ErrorData  *e;
		bool		shortage;

		InterruptHoldoffCount = holdoff;
		LWLockRelease(&shared->lock);
		MemoryContextSwitchTo(old);
		sift_shm_drop_context(cx);
		e = CopyErrorData();
		shortage = ERRCODE_TO_CATEGORY(e->sqlerrcode) == ERRCODE_INSUFFICIENT_RESOURCES;
		FreeErrorData(e);
		if (!shortage)
			PG_RE_THROW();
		FlushErrorState();
		a = NULL;
	}
	PG_END_TRY();
	if (a == NULL)
		return NULL;
	*local = a;
	shared->users++;
	LWLockRelease(&shared->lock);
	MemoryContextSwitchTo(old);
	if (!*registered)
	{
		sift_shm_register_dsa_exit(leave, arg);
		*registered = true;
	}
	return a;
}

#define SIFT_SHM_MANIFEST_SLOTS		8192

/* In-memory snapshot of Block 0 metapage fields returned by sift_f2_manifest_meta(). */
typedef struct SiftShmIndexMeta
{
	RelFileLocator locator;
	uint32		state_flags;
	uint64		manifest_version;
	uint64		scope_dir_gen;
	BlockNumber partdir_root_blk;
	BlockNumber scope_dir_blk;
	uint16		partdir_level;
	uint16		nscopes;
	uint32		npartitions;
	uint64		total_rows;
	uint64		total_dead;
	uint64		total_bytes;
	TransactionId oldest_active_xid;
	uint32		meta_flags;
	uint64		compat_flags;
	uint64		ro_compat_flags;
	uint32		vm_all_visible_vblocks;
	uint32		vm_all_frozen_vblocks;
	uint64		l0_count_plus_one;
	uint64		vm_total_vblocks;
} SiftShmIndexMeta;

/*
 * Virtual blocks a backend may still put rows in (core/f2/ffi.h).
 */
#define SIFT_SHM_TID_LEASES			4096
#define SIFT_SHM_TID_UNLEASED		4096

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmTidLease
{
	pg_atomic_uint32 owner;		/* 0: free; else proc number + 1, or SIFT_TID_LEASE_CLAIMING */
	RelFileLocator locator;
	pg_atomic_uint64 lo;
	pg_atomic_uint64 seq;
} SiftShmTidLease;

StaticAssertDecl(sizeof(SiftShmTidLease) == PG_CACHE_LINE_SIZE, "a vblock lease is a cache line of its own");
StaticAssertDecl(offsetof(SiftShmTidLease, lo) == 16, "lo of a vblock lease sits at byte 16");

/* Invalidation dispatch on DROP / REINDEX / abort / DROP DATABASE / quarantine. */
extern void sift_shm_manifest_invalidate(const RelFileLocator *locator);

#ifdef SIFT_TESTING
/* Post-WAL commit fault-injection hook (sift.test_dsm_fail = 'manifest_drop_snap') for write-path unwind tests. */
extern void sift_shm_manifest_test_postwal_fault(void);
#endif

#define SIFT_LEASE_SLOTS			4096
#define SIFT_LEASE_PAGES			32

typedef enum SiftLeaseKind
{
	SIFT_LEASE_GEN,
	SIFT_LEASE_VBLOCK
} SiftLeaseKind;

/* Reserves `want` numbers in the owner (Block 0, logged) and returns the first; *got of them (at most want) are reserved, and an ERROR where there are none */
typedef uint64 (*SiftLeaseGrow) (void *arg, uint64 want, uint64 *got);

/*
 * A run of numbers of the kind for the relation file: the first of them. It holds n, or fewer (*got, at least min) when the chunk has no more and the next one is not worth waiting for; what is
 * left of a chunk that holds less than min is given up. grow reserves a chunk in the owner when the slot has none that holds min, or where there is no slot.
 */
extern uint64 sift_lease_take(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 min, SiftLeaseGrow grow, void *arg, uint64 *got);
/* n numbers of the kind from the chunk the slot of the file holds, all of them or none (false): the owner is never asked for a chunk */
extern bool sift_lease_take_try(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 *first);

/* n pages of the pool of the file, all of them or none (false): one compare-and-swap, no lock */
extern bool sift_lease_page_take(const RelFileLocator *loc, BlockNumber *blks, int n);

/* Where a writer locks Block 0 exclusively (counted by the testing library: sift._test_lease_block0_x) */
typedef enum SiftBlock0Site
{
	SIFT_B0_COUNTER,
	SIFT_B0_FSM,
	SIFT_B0_VBLOCK,
	SIFT_B0_PUBLISH,
	SIFT_B0_SITES
} SiftBlock0Site;

#ifdef SIFT_TESTING
extern uint64 sift_lease_block0_x_locks[SIFT_B0_SITES];
#define SIFT_NOTE_BLOCK0_X(site)	(sift_lease_block0_x_locks[site]++)
#else
#define SIFT_NOTE_BLOCK0_X(site)	((void) 0)
#endif

#define TABLE_LINE	pg_attribute_aligned(PG_CACHE_LINE_SIZE)

typedef struct TABLE_LINE SiftVmChanges
{
	pg_atomic_uint64 n;
} SiftVmChanges;

typedef struct Table
{
	SiftVmChanges vm_changes[SIFT_SHM_MANIFEST_SLOTS];
	pg_atomic_uint32 unleased[SIFT_SHM_TID_UNLEASED];
	SiftShmTidLease lease[SIFT_SHM_TID_LEASES];
} Table;

extern Table *sift_shm_registry(void);

typedef struct SiftStructEpochStats
{
	uint64 samples;
	uint64 checked;
	uint64 conflicts;
	uint64 reader_blocked;
	uint64 replay_blocked;
	uint64 meta_locks;
	uint64 registrations;
	uint64 overflows;
} SiftStructEpochStats;

extern SiftStructEpochStats sift_struct_epoch_stats;
extern bool sift_struct_epoch_enter(Relation rel);
extern bool sift_struct_epoch_hold(Relation rel, MemoryContext owner);
extern void sift_struct_epoch_leave(Relation rel);
extern uint64 sift_struct_epoch_floor(Relation rel);

#define SIFT_DHASH_SHARDS			64U

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftShmDHashShard
{
	LWLock		lock;
	dsa_pointer buckets_dp;		/* dsa_pointer[nbuckets] in DSA */
	uint32		nbuckets;
	uint32		entries;
} SiftShmDHashShard;

typedef struct SiftShmDHashCtrl
{
	int			tranche;
	uint32		key_size;
	uint32		val_size;
	SiftShmDsa	dsa pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftShmDHashShard shard[SIFT_DHASH_SHARDS];
} SiftShmDHashCtrl;

typedef struct SiftShmDHashLocal
{
	SiftShmDHashCtrl *ctrl;
	dsa_area   *area;
	MemoryContext area_cx;
	bool		exit_registered;
} SiftShmDHashLocal;

/* Initialize embedded control table inside a DSM init callback */
extern void sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size);

/* Attach (or lazily create) the DSA backing area for this backend */
extern bool sift_shm_dhash_attach(SiftShmDHashLocal *loc, SiftShmDHashCtrl *ctrl, bool create, const char *ctx_name);

#ifndef SIFT_S49_STANDALONE
#endif

#define SIFT_RETIRED_SLOTS		1024
#define SIFT_RETIRED_SHARDS		16
#define SIFT_RETIRED_PER_SHARD	(SIFT_RETIRED_SLOTS / SIFT_RETIRED_SHARDS)

StaticAssertDecl(SIFT_RETIRED_SLOTS == SIFT_RETIRED_SHARDS * SIFT_RETIRED_PER_SHARD,
				 "retired slots divide evenly into shards");

typedef struct SiftRetiredPool
{
	RelFileLocator locator;
	int			n;				/* -1: empty, 0..SIFT_LEASE_PAGES: live */
	uint32		stamp;
	BlockNumber pages[SIFT_LEASE_PAGES];
} SiftRetiredPool;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRetiredShard
{
	LWLock		lock;
	uint32		seq;
} SiftRetiredShard;

typedef struct SiftRetiredPools
{
	SiftRetiredShard shard[SIFT_RETIRED_SHARDS];
	pg_atomic_uint32 count;
	pg_atomic_uint32 overflow_count;
#ifndef SIFT_S49_STANDALONE
	SiftShmDHashCtrl overflow;
#endif
	SiftRetiredPool slot[SIFT_RETIRED_SLOTS];
} SiftRetiredPools;

#define SIFT_LEASE_CLAIM_SHARDS	64U
#define SIFT_TID_SHARDS			128
#define SIFT_TID_PER_SHARD		(SIFT_SHM_TID_LEASES / SIFT_TID_SHARDS)
#define SIFT_UNLEASED_CAP		1024

StaticAssertDecl(SIFT_SHM_TID_LEASES == SIFT_TID_SHARDS * SIFT_TID_PER_SHARD, "TID leases divide evenly into shards");

typedef struct SiftUnleasedEntry
{
	RelFileLocator locator;
	uint32		count;
} SiftUnleasedEntry;

typedef struct SiftTidLeaseIdx
{
	pg_atomic_uint32 overflow[SIFT_TID_SHARDS];
	pg_atomic_uint32 home_shard[SIFT_SHM_TID_LEASES]; /* 0 = in home shard, else home_shard + 1 */
	LWLock		unleased_lock;
	pg_atomic_uint32 unleased_total;
	pg_atomic_uint32 unleased_overflow;
	uint32		unleased_used;	/* entries in unleased[], at most SIFT_UNLEASED_CAP - 1 so a probe always ends on an empty one */
	SiftUnleasedEntry unleased[SIFT_UNLEASED_CAP];
} SiftTidLeaseIdx;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMetaPagePool
{
	pg_atomic_uint64 word;		/* the claim of the slot (16 bits), the fillings since the slot was claimed, 0 for none and from 1 again after 65535 (16 bits), the pages that are in the pool (32 bits, one for each of page[]) */
	pg_atomic_uint32 filling;	/* the claim of the slot (16 bits) and 1 in the lowest bit while a backend takes pages for the pool, else 0 */
	pg_atomic_uint32 page[SIFT_LEASE_PAGES];
} SiftMetaPagePool;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMetaLeaseSlot
{
	pg_atomic_uint64 seq;		/* even: the slot is of the relation file of locator; odd: it is being claimed */
	RelFileLocator locator;
	uint32		live;
	LWLock		lock;
	pg_atomic_uint64 gen_cur pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 gen_end;
	pg_atomic_uint64 vb_cur pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 vb_end;
	SiftMetaPagePool pool;
	pg_atomic_uint64 tick pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* when the slot last asked Block 0 for a chunk or took a page: the one the claim of a full probe window gives up is the oldest */
} SiftMetaLeaseSlot;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftLeaseClaimShard
{
	LWLock		lock;
} SiftLeaseClaimShard;

typedef struct SiftMetaLeaseTable
{
	int			tranche;
	uint32		nslots;			/* power of two >= SIFT_LEASE_SLOTS */
	LWLock		claim_lock;		/* kept in line 0 for layout compatibility; real claims use claim[] shards */
	SiftMetaLeaseSlot slot[SIFT_LEASE_SLOTS];
	SiftLeaseClaimShard claim[SIFT_LEASE_CLAIM_SHARDS];
	SiftRetiredPools retired;
	SiftTidLeaseIdx tid_idx;
	SiftMetaLeaseSlot extra[FLEXIBLE_ARRAY_MEMBER];
} SiftMetaLeaseTable;

extern void *sift_pg_named_segment(const char *name, Size size, SiftDsmInit init, bool *found);

#endif	/* SIFT_CORE_SHM_FFI_H */
