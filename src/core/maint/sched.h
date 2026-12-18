/*
 * core/maint/sched.h - SiftMaintShmem: the one queue of the background maintenance of sift, and the activation of the workers that drain it.
 *
 * 65536 slots of 128 B in shared memory, one lock held for a few hundred ns, tiers P0..P3 that are the tiers of maint_pacer.h. A request is
 * keyed by (database, relation, kind), plus the partition for slab flushes, delete folds and compactions: a second request of the same key is coalesced into the first (the higher priority wins), and one that
 * arrives while a worker has the key in flight sets a rerun flag, so no key is ever worked on by two processes and no trigger is lost.
 *
 *   score   P0 10000..29999 (the mark of a quarantine 20000+)   P1 1000..9999   P2 200..999   P3 50..199
 *   aging   a waiting P1..P3 request gains SIFT_MAINT_AGE_STEP points for every SIFT_MAINT_AGE_QUANTUM_US, to at most 9999: it ends up ahead
 *           of every younger P1 request and never ahead of a P0 one. Every SIFT_MAINT_FAIR_EVERY-th claim takes the oldest aged request of
 *           any tier, so even a steady stream of P0 requests cannot hold a request back for ever. The launcher does the same across
 *           databases: every SIFT_MAINT_FAIR_EVERY-th worker it reserves goes to the database of the oldest request that waited
 *           SIFT_MAINT_STARVED_NAPS naps without a worker, so a busy database cannot hold the worker slots of the others back for ever.
 *   claims  a claim records the pid of its owner. The reaper gives back the claim of a pid that is gone, and the slot of a worker that
 *           never started (its lease ran out) or is gone, so a worker that dies leaves nothing behind.
 *   hosts   the clock, the liveness of a pid, the start of a worker and the pacer go through SiftMaintHost: the server maps it to latches,
 *           BackendPidGetProc, RegisterDynamicBackgroundWorker and maint_pacer.c; the standalone test maps it to a fake clock and threads.
 *
 * Without shared_preload_libraries = 'pg_sift' the table is made in the dynamic shared memory registry by the first backend that asks and
 * the backend that enqueues starts the worker itself; with it, one launcher sleeps on its latch and starts them. Where the table cannot be
 * had (the registry is full) or no worker slot is free, nothing fails: a request is refused with a result, a queued one waits in the table
 * for sift.maintain() or the next worker, and the pacer is told that a tier found no free worker.
 */
#ifndef SIFT_MAINT_SCHED_H
#define SIFT_MAINT_SCHED_H

#include "postgres.h"

#include "datatype/timestamp.h"
#include "core/maint/refresh.h"
#include "core/range.h"
#include "core/ring.h"
#include "port/atomics.h"

#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/shm/port.h"

#ifdef SIFT_SHM_STANDALONE
typedef enum SiftPacerTier
{
	SIFT_TIER_P0,
	SIFT_TIER_P1,
	SIFT_TIER_P2,
	SIFT_TIER_P3,
	SIFT_TIERS
} SiftPacerTier;
#else
#include "core/maint/pacer.h"
#endif

#define SIFT_MAINT_SLOTS			65536
#define SIFT_MAINT_COALESCE_OCCUPANCY ((SIFT_MAINT_SLOTS * 3) / 4)
#define SIFT_MAINT_HEAT				1024
#define SIFT_MAINT_COALESCED_SHARDS	8
#define SIFT_MAINT_MAX_WORKERS		256
#define SIFT_MAINT_AGE_QUANTUM_US	(60 * USECS_PER_SEC)
#define SIFT_MAINT_AGE_STEP			1000
#define SIFT_MAINT_AGED_MAX			9999
#define SIFT_MAINT_FAIR_EVERY		16
#define SIFT_MAINT_LEASE_US			(30 * USECS_PER_SEC)
#define SIFT_MAINT_BUSY_US			(500 * 1000)
#define SIFT_MAINT_BACKOFF_MAX_MS	3600000
#define SIFT_MAINT_L0_BACKOFF_MAX_MS 30000
#define SIFT_MAINT_L0_WATCHDOG_HITS	16
#define SIFT_MAINT_IDLE_NAPS		2
#define SIFT_MAINT_DEFER_US			(5 * USECS_PER_SEC)
#define SIFT_MAINT_DEFER_STARVE_US	(300 * USECS_PER_SEC)
#define SIFT_MAINT_TIER_DEFAULT		(-1)
#define SIFT_MAINT_HASH_SIZE		(2 * SIFT_MAINT_SLOTS)
#define SIFT_MAINT_FREE_WORDS		(SIFT_MAINT_SLOTS / 64)
#define SIFT_MAINT_DBSTATE			1024
#define SIFT_MAINT_CONNECT_BACKOFF_US	(2 * USECS_PER_SEC)
#define SIFT_MAINT_CONNECT_BACKOFF_MAX_US	(60 * USECS_PER_SEC)
#define SIFT_MAINT_YIELD_CHECK_US	(100 * 1000)
#define SIFT_MAINT_STARVED_NAPS		2
#define SIFT_MAINT_REFUSED			64
#define SIFT_MAINT_REL_BUCKETS		16384
#define SIFT_MAINT_DB_DIR_CAP		2048
#define SIFT_MAINT_DB_DIR_HASH		(2 * SIFT_MAINT_DB_DIR_CAP)
#define SIFT_MAINT_DB_DIR_WORDS		(SIFT_MAINT_DB_DIR_CAP / 64)
#define SIFT_MAINT_DBSTATE_HASH		(2 * SIFT_MAINT_DBSTATE)
#define SIFT_MAINT_REL_HOLDS		64
#define SIFT_MAINT_TAIL_CURSORS		64
#define SIFT_MAINT_DERIVED_INCR_BYTES	(4 * 1024 * 1024)
#define SIFT_MAINT_DERIVED_WRR_WEIGHT	3
#define SIFT_MAINT_COMPACT_L2_REL_CAP	8
#define SIFT_MAINT_NO_POS			UINT16_MAX
#define SIFT_HEAP_IN_DELAY			0x02
#define SIFT_HEAP_COLD				0x04

typedef enum SiftMaintKind
{
	SIFT_MK_QUARANTINE_MARK,
	SIFT_MK_SLAB_FLUSH,
	SIFT_MK_PEND_DEL_FOLD,
	SIFT_MK_COMPACT_PART,
	SIFT_MK_SCOPE_REFRESH,
	SIFT_MK_BM25_MERGE,
	SIFT_MK_SPLIT_PART,
	SIFT_MK_MERGE_PART,
	SIFT_MK_TAIL_SHRINK,
	SIFT_MK_TRACK_SEAL,
	SIFT_MK_DERIVED_REFRESH,
	SIFT_MK_COMPACT_L2,
	SIFT_MK_TRACK_PROBE,
	SIFT_MK_L0_SETTLE,
	SIFT_MK_N,
	SIFT_MK_BUILD = SIFT_MK_N
} SiftMaintKind;

typedef enum SiftMaintPhase
{
	SIFT_PHASE_QUEUED,
	SIFT_PHASE_SCAN,
	SIFT_PHASE_WRITE,
	SIFT_PHASE_RELOCATE,
	SIFT_PHASE_TRUNCATE,
	SIFT_PHASE_WAITING_PACE,
	SIFT_PHASE_LOOKUP,
	SIFT_PHASE_PREAGG,
	SIFT_PHASE_MERGE_NEIGHBOURS,
	SIFT_PHASE_PROJ_REFRESH,
	SIFT_PHASE_PACK_TAILS,
	SIFT_PHASE_SCOPE_REFRESH,
	SIFT_PHASE_TRACK_SEAL,
	SIFT_PHASE_PLAN,
	SIFT_PHASE_FINISH,
	SIFT_PHASE_PUBLISH
} SiftMaintPhase;

typedef enum SiftMaintState
{
	SIFT_SLOT_FREE,
	SIFT_SLOT_QUEUED,
	SIFT_SLOT_CLAIMED
} SiftMaintState;

typedef enum SiftMaintEnq
{
	SIFT_ENQ_QUEUED,
	SIFT_ENQ_COALESCED,
	SIFT_ENQ_UPGRADED,			/* coalesced into a queued request whose tier it raised */
	SIFT_ENQ_EVICTED,
	SIFT_ENQ_FULL,
	SIFT_ENQ_UNAVAILABLE
} SiftMaintEnq;

typedef enum SiftMaintStep
{
	SIFT_MSTEP_DONE,
	SIFT_MSTEP_MORE,
	SIFT_MSTEP_BUSY,
	SIFT_MSTEP_DEFERRED,
	SIFT_MSTEP_FAILED,
	SIFT_MSTEP_GONE
} SiftMaintStep;

/* Why a request waits: the last step of its slot found the lock busy, yielded to the statements, met an unsettled deletion, failed, its database refused the workers or the index is out of service */
typedef enum SiftMaintSkip
{
	SIFT_SKIP_NONE,
	SIFT_SKIP_LOCK_BUSY,
	SIFT_SKIP_PACER_OLTP,
	SIFT_SKIP_UNSETTLED_DV,
	SIFT_SKIP_ERROR,
	SIFT_SKIP_DB_CONNECT_BACKOFF,
	SIFT_SKIP_QUARANTINED,
	SIFT_SKIP_PREPARED_XACT,
	SIFT_SKIP_STANDBY_STREAM,
	SIFT_SKIP_STANDBY_LAG,
	SIFT_SKIP_STORAGE_BACKPRESSURE,
	SIFT_SKIP_INSUFFICIENT_RELOC_SPACE,
	SIFT_SKIP_SNAPSHOT_HELD,
	SIFT_SKIP_DEP_QUARANTINED,
	SIFT_SKIP_UNSUPPORTED_CAP,
	SIFT_SKIP_CAP_REACHED,
	SIFT_SKIP_PAUSED,
	SIFT_SKIP_BUDGET_EXHAUSTED,
	SIFT_SKIP_ALREADY_CLEAN,
	SIFT_SKIP_N
} SiftMaintSkip;

static inline bool
sift_maint_skip_is_transient(SiftMaintSkip why)
{
	return why == SIFT_SKIP_LOCK_BUSY || why == SIFT_SKIP_PACER_OLTP ||
		why == SIFT_SKIP_UNSETTLED_DV || why == SIFT_SKIP_PREPARED_XACT ||
		why == SIFT_SKIP_STANDBY_STREAM || why == SIFT_SKIP_STANDBY_LAG ||
		why == SIFT_SKIP_STORAGE_BACKPRESSURE ||
		why == SIFT_SKIP_INSUFFICIENT_RELOC_SPACE ||
		why == SIFT_SKIP_SNAPSHOT_HELD || why == SIFT_SKIP_DEP_QUARANTINED ||
		why == SIFT_SKIP_UNSUPPORTED_CAP || why == SIFT_SKIP_CAP_REACHED ||
		why == SIFT_SKIP_PAUSED || why == SIFT_SKIP_BUDGET_EXHAUSTED;
}

typedef enum SiftMaintMode
{
	SIFT_MAINT_MODE_OFF,
	SIFT_MAINT_MODE_LOCAL,
	SIFT_MAINT_MODE_DYNAMIC,
	SIFT_MAINT_MODE_LAUNCHER
} SiftMaintMode;

/* Why a worker left before it connected to its database */
typedef enum SiftMaintUnconnected
{
	SIFT_UNCONNECTED_TERMINATED,	/* SIGTERM: says nothing of the database */
	SIFT_UNCONNECTED_FAILED,
	SIFT_UNCONNECTED_DB_GONE		/* the database is gone: dropped, or left invalid by a drop that failed */
} SiftMaintUnconnected;

typedef enum SiftMaintKick
{
	SIFT_KICK_NONE,
	SIFT_KICK_WOKE,
	SIFT_KICK_SPAWNED,
	SIFT_KICK_NOSLOT,
	SIFT_KICK_DEFERRED
} SiftMaintKick;

extern int sift_max_derived_workers;

typedef union SiftMaintPartKey
{
	SiftRefreshPolicy refresh;
	uint8		lo[SIFT_BOUND_BYTES];
} SiftMaintPartKey;

typedef struct SiftMaintReq
{
	Oid			db;
	Oid			rel;
	SiftMaintKind kind;
	int			tier;			/* SIFT_MAINT_TIER_DEFAULT: the tier of the kind */
	uint32		urgency;		/* points above the floor of the tier, the heat of the relation scales them in P1 */
	uint64		part_id;		/* 0: the whole relation */
	bool		wake_backoff;	/* watchdog: clear active backoff on a queued L0 drain slot and wake now */
	TimestampTz not_before;		/* 0: immediate/debounced; >0: earliest time to run */
	TransactionId prepared_xid;
	uint64		horizon;		/* optional visibility horizon (0: unknown), checked against a slot that waits on one */
	SiftMaintPartKey part_key;
} SiftMaintReq;

typedef struct SiftMaintCursor
{
	uint8		key_lo[SIFT_BOUND_BYTES];
	SiftMaintStep retry;
	bool		active;
	bool		rewind;
	uint8		compact;
	uint64		compact_part;
} SiftMaintCursor;

/* Where the relocation of the tail of a relation resumes (col/f2/tail.c): the key of its next window, and the cycle of windows it is in */
typedef struct SiftTailCursor
{
	uint8		key[SIFT_BOUND_BYTES];
	BlockNumber cycle_hw;		/* the high-water mark when the cycle began */
	uint16		stalls;			/* the cycles in a row that left the high-water mark where it was */
	bool		progress;		/* a window of the cycle moved something */
} SiftTailCursor;

typedef struct SiftMaintTailSlot
{
	Oid			db;
	Oid			rel;
	SiftTailCursor cursor;
} SiftMaintTailSlot;

typedef struct SiftMaintClaim
{
	int			slot;
	uint32		gen;
	Oid			db;
	Oid			rel;
	SiftMaintKind kind;
	SiftPacerTier tier;
	uint64		part_id;
	uint32		score;
	uint32		failures;
	TimestampTz enqueued_at;
	TransactionId prepared_xid;
	SiftMaintCursor cursor;
	SiftMaintPartKey part_key;
	uint64		prior_done;
	uint64		prior_total;
	uint64		prior_bytes_written;
	uint8		quanta;
	TimestampTz first_due;
} SiftMaintClaim;

typedef struct SiftMaintSlot
{
	Oid			db;
	Oid			rel;
	uint8		kind;
	uint8		tier;
	uint8		state;
	uint8		rerun;
	uint32		score;
	uint64		part_id;
	TimestampTz enqueued_at;
	TimestampTz not_before;
	TimestampTz claimed_at;
	int32		pid;
	uint32		gen;
	uint32		failures;
	uint32		crashes;
	uint8		phase;
	uint8		quanta;			/* completed multi-step quanta (derived rebuild classification) */
	uint16		active_pos;
	uint32		last_sqlstate;	/* the SQLSTATE (MAKE_SQLSTATE) of the last step that failed with an ERROR, 0: none */
	uint64		done;
	uint64		total;
	uint64		bytes_written;
	uint32		inherited_failures;
	int32		rel_prev;		/* intrusive (db, rel) hash bucket dlist (-1 = none) */
	int32		rel_next;
	int32		db_prev;		/* intrusive per-db queued dlist (-1 = none) */
	int32		db_next;
	uint16		evict_pos;		/* position in evict_heap while queued */
	uint16		ready_pos;		/* position in ready_max[bucket] or delay_heap */
	uint16		age_pos;		/* position in ready_age[bucket] */
	uint16		db_dir_idx;		/* index in db_dir[] (SIFT_MAINT_NO_POS = none) */
	uint8		heap_flags;		/* SIFT_HEAP_* membership flags */
	uint8		last_skip;		/* SiftMaintSkip: why the last step of the slot did not end well */
	uint8		backoff_hits;	/* coalesced L0 drain requests while backed off */
	bool		backed_off;
} SiftMaintSlot;

/* A request coalesced into a running cycle asks for one more cycle once that one ends */
static inline bool
sift_maint_tail_cycle_more(SiftMaintCursor *cursor)
{
	bool		more = cursor->active || cursor->rewind;

	if (!cursor->active)
		cursor->rewind = false;
	return more;
}

static inline void
sift_maint_cursor_coalesce(const SiftMaintSlot *slot, SiftMaintCursor *cursor)
{
	if (cursor->compact != 0 || (slot->kind == SIFT_MK_TAIL_SHRINK && cursor->active))
		cursor->rewind |= slot->part_id == 0;
	else
		*cursor = (SiftMaintCursor) {0};
}

static inline void
sift_maint_cursor_save(const SiftMaintSlot *slot, SiftMaintCursor *stored, const SiftMaintCursor *cursor)
{
	*stored = *cursor;
	if (slot->rerun)
		sift_maint_cursor_coalesce(slot, stored);
}

StaticAssertDecl(SIFT_MAINT_L0_WATCHDOG_HITS <= UINT8_MAX, "watchdog hits fit in a slot");

typedef struct SiftMaintLive
{
	uint64		wal_bytes;
	uint64		object_bytes;
	uint64		done;
	uint64		total;
	uint64		bytes_written;
	uint8		pool;
	int			aux_workers;
} SiftMaintLive;

#define SIFT_MAINT_RECENT 4096

typedef struct SiftMaintRecent
{
	Oid			db;
	Oid			rel;
	TimestampTz at;
	SiftMaintKind kind;
	SiftMaintSkip skip;
} SiftMaintRecent;

typedef struct SiftMaintWorkerSlot
{
	uint8		state;			/* 0 free, 1 starting (the lease holds the slot), 2 running */
	uint8		pool;			/* SIFT_MPOOL_FAST (0) or SIFT_MPOOL_HEAVY (1), fits in former pad byte */
	uint16		gen;			/* of the last reservation: kept when the slot is freed, the next one takes the one after (a slot stays 24 B) */
	int32		pid;
	int32		procno;
	Oid			db;
	TimestampTz lease_until;
} SiftMaintWorkerSlot;

/* The reservation a worker was started for (its bgw_extra): a slot reaped and reserved again since is another worker's (worker -1: no slot) */
typedef struct SiftMaintTicket
{
	int32		worker;
	uint16		gen;
	uint8		pool;			/* SIFT_MPOOL_FAST or SIFT_MPOOL_HEAVY */
} SiftMaintTicket;

/* A database that gets no new worker while `holds` statements of the server wait for its workers to leave, or until `until`: it refused the connection of the last `failures` (a backoff of 2 s doubling to 60 s) */
typedef struct SiftMaintDbState
{
	Oid			db;
	uint32		backoff_us;
	TimestampTz until;
	uint32		holds;
	bool		rescan_needed;
	bool		tail_deferred;
} SiftMaintDbState;

/* A relation whose background maintenance is paused while a foreground VACUUM compacts and shrinks it; dead pids are reaped by sift_maint_reap */
typedef struct SiftMaintRelHold
{
	Oid			db;
	Oid			rel;
	int32		pid;
	int32		procno;
	uint32		count;
	uint32		pad;
} SiftMaintRelHold;

/* A request the full queue refused: queued again when a slot frees */
typedef struct SiftMaintRefused
{
	Oid			db;
	Oid			rel;
	uint8		kind;
	uint8		tier;
	uint16		pad;
	uint32		score;
	uint64		part_id;
	TimestampTz refused_at;		/* its age once it is queued */
	uint64		req_seq;
	TransactionId prepared_xid;
	SiftMaintPartKey part_key;
} SiftMaintRefused;

typedef struct SiftMaintStats
{
	uint64		enqueued;
	uint64		coalesced;
	uint64		upgraded;
	uint64		evicted;
	uint64		overflowed;
	uint64		claimed;
	uint64		completed;
	uint64		reclaimed;
	uint64		fair_claims;
	uint64		spawned;
	uint64		spawn_failed;
	uint64		lease_lapsed;
} SiftMaintStats;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMaintCoalesced
{
	pg_atomic_uint64 n;
} SiftMaintCoalesced;

#ifdef SIFT_TESTING
typedef struct SiftMaintTestWatch
{
	Oid			db;
	Oid			rel;
	SiftMaintKind kind;
	uint64		enqueued;
	uint64		attempts;
	pg_atomic_uint64 self_wakes;
	pg_atomic_uint64 peer_wakes;
	pg_atomic_uint64 idle_rounds;
} SiftMaintTestWatch;
#endif

typedef struct SiftMaintDbDir
{
	Oid			db;
	uint32		count;			/* queued slots for this db */
	uint32		cold_count;		/* queued P2..P3 slots for this db */
	int32		head;			/* head of intrusive db_prev/db_next dlist (-1 = empty) */
} SiftMaintDbDir;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMaintShmem
{
	union
	{
		struct
		{
			pg_atomic_uint32 incompatible;	/* fixed startup flag at offset zero, also visible to workers of another build */
			SiftShmLock lock;
			pg_atomic_uint32 seq;			/* odd while a writer changes the table: the snapshot retries */
			pg_atomic_uint32 active_workers;
			pg_atomic_uint32 max_workers;	/* sift.max_maint_workers as the host configured it, 0..SIFT_MAINT_MAX_WORKERS */
			pg_atomic_uint32 launcher;		/* procno + 1 of the launcher, 0 when idle */
			uint32		naptime_ms;
			uint32		nqueued;
			uint32		nclaimed;
			uint32		claim_seq;
			uint32		spawn_seq;		/* worker slots the launcher reserved: every SIFT_MAINT_FAIR_EVERY-th goes to the oldest starved request */
			uint32		next_gen;
			uint32		magic;
			uint32		tranche;
			uint64		req_seq;
			pg_atomic_uint32 launcher_async;
		};
		char		pad0[PG_CACHE_LINE_SIZE];
	};
	union
	{
		SiftMaintStats stats;
		char		pad1[PG_CACHE_LINE_SIZE];
	};
	union
	{
		pg_atomic_uint64 fg_write_ops;	/* sampled 1 in 64 by the foreground, a line of its own */
		char		pad2[PG_CACHE_LINE_SIZE];
	};
	union
	{
		pg_atomic_uint64 fg_read_ops;
		char		pad2b[PG_CACHE_LINE_SIZE];
	};
	SiftMaintCoalesced coalesced[SIFT_MAINT_COALESCED_SHARDS];	/* the requests a queued request already covers, counted without the lock */
	SiftMaintWorkerSlot worker[SIFT_MAINT_MAX_WORKERS];
	uint8		pad3[PG_CACHE_LINE_SIZE];
	SiftStandbyHorizon horizon;		/* the primary's horizon as it was a minute ago: what a maintenance pass strips at (core/maint/pace.h) */
	uint8		pad4[3 * PG_CACHE_LINE_SIZE - sizeof(SiftStandbyHorizon)];
	pg_atomic_uint32 heat[SIFT_MAINT_HEAT];	/* reads of a relation, sampled 1 in 128 */
	uint32		khash[SIFT_MAINT_SLOTS];	/* 0 for a free slot: the dedup scan reads 2 kB, not 64 kB */
	SiftMaintSlot slot[SIFT_MAINT_SLOTS];
	uint64		slot_seq[SIFT_MAINT_SLOTS];
	TransactionId prepared_xid[SIFT_MAINT_SLOTS];
	SiftMaintCursor cursor[SIFT_MAINT_SLOTS];
	SiftMaintPartKey part_key[SIFT_MAINT_SLOTS];
	uint64		unsettled_horizon[SIFT_MAINT_SLOTS];
	TimestampTz first_due[SIFT_MAINT_SLOTS];	/* the first request of the cycle of a slot: a continuation keeps it */
	pg_atomic_uint64 bgw_sample_ts_us;	/* when the host last counted the bgworkers that are not ours, 0 until then (the host reads it, a count is good for a second) */
	pg_atomic_uint32 bgw_other_cached;
	uint32		bgw_pad;
	pg_atomic_uint64 heat_decayed_us;	/* when the heat counters last lost half, by the first request that finds a naptime gone (0 until then) */
	pg_atomic_uint64 last_reap_us;
	pg_atomic_uint64 wal_next;
	int32		hash_idx[SIFT_MAINT_HASH_SIZE];	/* open addressing over khash: the slot of a key, -1 where empty */
	uint64		free_bits[SIFT_MAINT_FREE_WORDS];	/* 1 for a free slot */
	uint16		queued[SIFT_MAINT_SLOTS];
	uint16		claimed[SIFT_MAINT_SLOTS];
	SiftMaintLive live[SIFT_MAINT_MAX_WORKERS];
	SiftMaintRecent recent[SIFT_MAINT_RECENT];
	uint32		queued_tier[SIFT_TIERS];
	uint32		npart_queued;
	uint32		derived_incr_streak;	/* consecutive incremental derived claims since last rebuild */
	bool		rescan_needed;
	bool		tail_deferred;
	SiftMaintDbState dbstate[SIFT_MAINT_DBSTATE];
	uint32		nrefused;		/* the requests of refused[] that wait for a free slot */
	SiftMaintRefused refused[SIFT_MAINT_REFUSED];
	/* O(log N) priority/age/delay/eviction heaps and O(1) (db, rel) + per-db indexes */
	uint32		nevict;
	uint32		ndelay;
	uint32		nready_max[2];	/* 0 = hot (P0..P1), 1 = cold (P2..P3) */
	uint32		nready_age[2];
	uint32		db_dir_overflow;
	uint32		dbstate_active;
	uint16		evict_heap[SIFT_MAINT_SLOTS];
	uint16		ready_max[2][SIFT_MAINT_SLOTS];
	uint16		ready_age[2][SIFT_MAINT_SLOTS];
	uint16		delay_heap[SIFT_MAINT_SLOTS];
	int32		rel_head[SIFT_MAINT_REL_BUCKETS];
	SiftMaintDbDir db_dir[SIFT_MAINT_DB_DIR_CAP];
	int16		db_dir_hash[SIFT_MAINT_DB_DIR_HASH];
	uint64		db_dir_free[SIFT_MAINT_DB_DIR_WORDS];
	int16		dbstate_hash[SIFT_MAINT_DBSTATE_HASH];
	SiftMaintTailSlot tail[SIFT_MAINT_TAIL_CURSORS];
	SiftRing	tail_next;		/* the slot of tail[] a relation that finds none full takes */
	SiftMaintRelHold rel_holds[SIFT_MAINT_REL_HOLDS];
	uint32		rel_holds_active;
	uint8		rel_holds_pad[PG_CACHE_LINE_SIZE - sizeof(uint32)];
#define SIFT_MAINT_REL_OBS 512
	struct SiftMaintRelObs
	{
		Oid			db;
		Oid			rel;
		uint64		runs;
		uint64		total_bytes_written;
		uint64		last_bytes_written;
		uint64		total_ms;
		uint64		reused_batches;
		uint64		rebuilt_batches;
		uint64		preagg_scans;
		uint64		delta_rows_overlaid;
		uint64		base_fallbacks;
		uint64		synced_base_ver;
		Oid			synced_index_relnum;
		Oid			synced_base_relnum;
		uint8		last_trigger;
		uint8		pad[31];
	}			rel_obs[SIFT_MAINT_REL_OBS];
	SiftRing	rel_obs_next;
	uint8		rel_obs_pad[PG_CACHE_LINE_SIZE - sizeof(uint32)];
#define SIFT_MAINT_JOB_ERRS 128
#define SIFT_MAINT_ERR_DETAIL_LEN 152
	struct SiftMaintJobErr
	{
		Oid			db;
		Oid			rel;
		uint8		kind;
		uint8		pad[3];
		uint32		sqlstate;
		char		detail[SIFT_MAINT_ERR_DETAIL_LEN];
	}			job_errs[SIFT_MAINT_JOB_ERRS];
	SiftRing	job_errs_next;
	struct SiftMaintRssTelemetry
	{
		pg_atomic_uint64 checks;
		pg_atomic_uint64 trim_count;
		pg_atomic_uint64 released_bytes;
		pg_atomic_uint64 peak_rss_bytes;
		pg_atomic_uint64 last_rss_before;
		pg_atomic_uint64 last_rss_after;
		pg_atomic_uint64 last_budget_bytes;
	}			rss;
#ifdef SIFT_TESTING
	SiftMaintTestWatch test_watch;
#endif
} SiftMaintShmem;

/* A P2 or P3 cycle first asked for SIFT_MAINT_DEFER_STARVE_US ago no longer waits for the pacer, nor do its continuations */
static inline bool
sift_maint_defer_starved(TimestampTz first_due, TimestampTz now)
{
	return now - first_due >= SIFT_MAINT_DEFER_STARVE_US;
}

static inline void
sift_maint_rss_init(SiftMaintShmem *m)
{
	pg_atomic_init_u64(&m->rss.checks, 0);
	pg_atomic_init_u64(&m->rss.trim_count, 0);
	pg_atomic_init_u64(&m->rss.released_bytes, 0);
	pg_atomic_init_u64(&m->rss.peak_rss_bytes, 0);
	pg_atomic_init_u64(&m->rss.last_rss_before, 0);
	pg_atomic_init_u64(&m->rss.last_rss_after, 0);
	pg_atomic_init_u64(&m->rss.last_budget_bytes, 0);
}

typedef struct SiftMaintRow
{
	int32		pid;
	Oid			db;
	Oid			rel;
	uint64		part_id;
	SiftMaintKind kind;
	SiftPacerTier tier;
	uint32		priority;
	SiftMaintPhase phase;
	uint64		done;
	uint64		total;
	uint64		bytes_written;
	SiftMaintLive live;
	TimestampTz started_at;
	TimestampTz not_before;
	bool		queued;
	SiftMaintSkip last_skip;
	uint32		last_sqlstate;
} SiftMaintRow;

typedef enum SiftDerivedTrigger
{
	SIFT_DTRIG_NONE = 0,
	SIFT_DTRIG_BASE_DV,
	SIFT_DTRIG_BASE_L0,
	SIFT_DTRIG_LOOKUP_JOURNAL,
	SIFT_DTRIG_SCOPE_PAIRS,
	SIFT_DTRIG_MANUAL
} SiftDerivedTrigger;

typedef struct SiftMaintRelObs SiftMaintRelObs;

/* What the queue holds of one relation: whether a step of it runs, the earliest retry of a request that waits, and the last reason a step of it did not end well */
typedef struct SiftMaintRelState
{
	bool		running;
	TimestampTz next_retry;		/* 0: no request waits */
	SiftMaintSkip last_skip;
	uint32		last_sqlstate;
	char		err_detail[SIFT_MAINT_ERR_DETAIL_LEN];
} SiftMaintRelState;

/* What sift.maint_pacer() reads: the workers are the queue's, the mode and the delay are the pacer's (the host fills them) */
typedef struct SiftMaintStatus
{
	uint32		workers_active;
	uint32		workers_max;
	uint32		queued[SIFT_TIERS];
	uint32		claimed;
	SiftMaintStats stats;
} SiftMaintStatus;

/* Everything the queue asks of its host; the server's is sift_maint_server_host */
typedef struct SiftMaintHost
{
	TimestampTz (*now) (void);
	int			(*self_pid) (void);
	bool		(*pid_alive) (int pid);
	bool		(*spawn) (Oid db, SiftMaintTicket t);	/* false: the server has no slot */
	void		(*wake) (int procno);
	bool		(*defer_cold) (Oid db);				/* the pacer: P2 and P3 of db wait for a quieter moment */
	void		(*note_starved) (SiftPacerTier tier, Oid db, TimestampTz now);	/* a request of db for a worker of tier found none free */
	void		(*clear_starved) (SiftPacerTier tier, Oid db, TimestampTz now);	/* no queued request of tier remains after a claim */
	bool		(*should_yield) (SiftPacerTier tier, TimestampTz now);	/* the pacer: a higher tier found no worker free, this one leaves after its step */
	void		(*pace) (SiftPacerTier tier);		/* the pacer: the worker sleeps what the load of the clients asks of the tier of the step it ended */
	int			(*bgworkers_in_use) (void);
	int			(*effective_max) (SiftMaintShmem *m);	/* the cap on workers now, asked only when a worker is to be started; NULL: sift.max_maint_workers */
	int			(*other_workers) (void);			/* the workers of the other pool of the server (core/worker.h): sift.max_maint_workers counts them with these */
} SiftMaintHost;

typedef SiftMaintStep (*SiftMaintStepFn) (const SiftMaintClaim *claim, void *arg);

extern Size sift_maint_shmem_size(void);
extern void sift_maint_shmem_init(SiftMaintShmem *m, int tranche_id, uint32 max_workers, uint32 naptime_ms);
extern void sift_maint_set_limits(SiftMaintShmem *m, uint32 max_workers, uint32 naptime_ms);

extern SiftMaintKind sift_maint_kind_of_name(const char *job);
extern const char *sift_maint_job_name(SiftMaintKind kind, SiftPacerTier tier);
extern const char *sift_maint_phase_name(SiftMaintPhase phase);
extern SiftPacerTier sift_maint_kind_tier(SiftMaintKind kind);
extern uint32 sift_maint_kind_urgency(SiftMaintKind kind);
/* A request asked again before it is queued (the same transaction): the wake and the urgency of either, at the higher tier of the two */
extern SiftPacerTier sift_maint_request_tier(const SiftMaintReq *r);
extern uint32 sift_maint_request_score(SiftMaintShmem *m, const SiftMaintReq *r, SiftPacerTier tier);
extern void sift_maint_req_merge(SiftMaintReq *prev, const SiftMaintReq *req);
extern uint32 sift_maint_score(SiftPacerTier tier, uint32 urgency);
extern uint32 sift_maint_aged_score(uint32 score, SiftPacerTier tier, TimestampTz enqueued_at, TimestampTz now);

/* A request. m == NULL (the registry had no table): SIFT_ENQ_UNAVAILABLE, nothing else happens */
extern SiftMaintEnq sift_maint_enqueue(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintReq *req);
/* The best runnable request of db (InvalidOid: any), as a claim of the caller; false when there is none. allow_cold: P2 and P3 may start */
extern bool sift_maint_claim(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold, SiftMaintClaim *out);
extern bool sift_maint_complete(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim, SiftMaintStep result);
extern void sift_maint_progress(SiftMaintShmem *m, const SiftMaintClaim *claim, SiftMaintPhase phase, uint64 done, uint64 total, uint64 bytes, const SiftMaintLive *live);
extern SiftMaintRecent *sift_maint_recent(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind);
extern TimestampTz sift_maint_debounce(SiftMaintShmem *m, const SiftMaintSlot *s, TimestampTz now);
/* Claim, run and complete until there is no runnable request, max_steps steps ran or the pacer asks the worker to leave (*yielded): the loop of a worker and of sift.maintain() */
extern int	sift_maint_run(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, int max_steps, SiftMaintStepFn step, void *arg, bool *yielded);
extern bool sift_maint_has_work(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold);
extern bool sift_maint_due_soon(SiftMaintShmem *m, const SiftMaintHost *host, Oid db);
extern bool sift_maint_has_due_p0(const SiftMaintShmem *m, Oid db, TimestampTz now);
/* True when (db, rel) has another queued or claimed compaction/slab-flush request (for a different part when skip_part_id != 0) */
extern bool sift_maint_rel_has_other(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind, uint64 skip_part_id);

/* The claims of a pid that is gone, the workers that never started or died; returns the claims given back. A table with no request and no worker is left alone */
extern int	sift_maint_reap(SiftMaintShmem *m, const SiftMaintHost *host);
extern void sift_maint_reap_due(SiftMaintShmem *m, const SiftMaintHost *host, TimestampTz now);
/* Nothing is queued or claimed and no worker is there or starting: the launcher has nothing to look at until a request wakes it */
extern bool sift_maint_idle(SiftMaintShmem *m);
/* The claims of a pid that exits: requeued, as a failed step when failed (it backs off), as one that never ran when not */
extern int	sift_maint_release_pid(SiftMaintShmem *m, const SiftMaintHost *host, int pid, bool failed);

/* The workers of sift that run at once: sift.max_maint_workers, never more than half of max_worker_processes (at least one), so that parallel queries and autovacuum keep their slots */
static inline int
sift_maint_workers_cap(int configured, int max_worker_processes)
{
	return Min(Min(configured, (int) sift_limit(maint_workers, SIFT_MAINT_MAX_WORKERS)), Max(1, max_worker_processes / 2));
}

/* The cap on workers of sift: Min(sift_maint_workers_cap, max_worker_processes less the reserve and the bgworkers that are not ours); the reserve is left to parallel queries */
extern int	sift_maint_effective_max(int configured, int max_worker_processes, int bgworkers_other);
extern SiftMaintMode sift_maint_mode(bool async_maintenance, bool preloaded, bool table_ok, int worker_limit);
extern int	sift_maint_other_bgworkers(void);
extern SiftMaintTicket sift_maint_worker_reserve(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftPacerTier tier);
extern bool sift_maint_worker_starts_blocked(SiftMaintShmem *m);
/* False when the slot was given up (its lease lapsed) and reserved again since: the worker must exit; a slot no one took again runs the worker for db */
extern bool sift_maint_worker_started(SiftMaintShmem *m, SiftMaintTicket t, Oid db, int pid, int procno);
extern void sift_maint_worker_exit(SiftMaintShmem *m, int worker, int pid);
extern bool sift_maint_worker_retire_excess(SiftMaintShmem *m, int worker, int pid);
extern bool sift_maint_worker_has_earlier(SiftMaintShmem *m, int worker, Oid db);
extern bool sift_maint_worker_retire_throttled(SiftMaintShmem *m, int worker, int pid);
extern bool sift_maint_worker_handoff(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket *ticket, Oid db, int pid, int procno, bool yielded);
/*
 * A worker that left before connecting returns its slot and kicks the queue. A gone database loses its requests. Other connection failures delay retries for the database.
 */
extern void sift_maint_worker_unconnected(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket t, Oid db, SiftMaintUnconnected why);
/* The state of a database for the launcher (core/maint/db.c): the lock of the table is not held by the caller, except for sift_maint_db_held and sift_maint_db_state_blocks */
extern bool sift_maint_db_state_blocks(const SiftMaintDbState *e, TimestampTz now);
extern bool sift_maint_db_held(const SiftMaintShmem *m, Oid db, TimestampTz now);
extern void sift_maint_db_connect_failed(SiftMaintShmem *m, TimestampTz now, Oid db);
extern void sift_maint_db_connected(SiftMaintShmem *m, Oid db);
/* Keeps new workers from db until each hold is let go (false: every entry of the table is held, the hold is not taken); a statement that drops or copies the database holds it while its workers leave */
extern bool sift_maint_db_hold(SiftMaintShmem *m, Oid db);
extern void sift_maint_db_release(SiftMaintShmem *m, Oid db);
extern int	sift_maint_db_workers(SiftMaintShmem *m, Oid db);
/* The workers of db, under the lock of the table */
extern int	sift_maint_db_worker_count(const SiftMaintShmem *m, Oid db);
/* The requests of db that are still queued are dropped: the database is gone */
extern void sift_maint_db_purge(SiftMaintShmem *m, Oid db);
/* A completed VACUUM covers requests queued when its sweep began. */
extern void sift_maint_rel_purge(SiftMaintShmem *m, Oid db, Oid rel);
extern uint64 sift_maint_request_seq(SiftMaintShmem *m);
struct SiftU64Set;
extern void sift_maint_part_purge_vacuum(SiftMaintShmem *m, Oid db, Oid rel, const struct SiftU64Set *parts, uint64 settled_seq);
extern void sift_maint_rel_purge_vacuum(SiftMaintShmem *m, Oid db, Oid rel, uint64 settled_seq);
/* Pauses background claims for (db, rel) while a foreground VACUUM runs; procno is woken when an active claim completes */
extern bool sift_maint_rel_hold(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel, int procno);
extern void sift_maint_rel_release(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel);
extern bool sift_maint_rel_held(const SiftMaintShmem *m, Oid db, Oid rel);
extern bool sift_maint_rel_held_locked(SiftMaintShmem *m, Oid db, Oid rel);
extern bool sift_maint_rel_claimed(SiftMaintShmem *m, Oid db, Oid rel);
extern int	sift_maint_rel_hold_wakes(const SiftMaintShmem *m, Oid db, Oid rel, int *procnos);
extern void sift_maint_db_mark_rescan(SiftMaintShmem *m, Oid db);
extern void sift_maint_db_clear_rescan(SiftMaintShmem *m, Oid db);
extern bool sift_maint_take_rescan(SiftMaintShmem *m, Oid db);
extern bool sift_maint_db_mark_tail_deferred(SiftMaintShmem *m, Oid db);
extern void sift_maint_db_promote_tail_deferred(SiftMaintShmem *m);
extern Oid	sift_maint_db_rescan_next(const SiftMaintShmem *m, TimestampTz now, Oid skip);
extern SiftMaintKick sift_maint_kick(SiftMaintShmem *m, const SiftMaintHost *host);
extern void sift_maint_dispatch(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, Oid skip);
/* The kick of a worker of skip that was terminated (pg_terminate_backend, a drain): the slot it freed goes to another database, and the requests of skip wait for their next kick */
extern SiftMaintKick sift_maint_kick_but(SiftMaintShmem *m, const SiftMaintHost *host, Oid skip);

/* What sched.c and sched_reap.c share: the writers' bracket on the table, a claim back in the queue, a worker slot freed, the backoff of a failed step */
extern void sift_maint_begin(SiftMaintShmem *m);
extern void sift_maint_end(SiftMaintShmem *m);
static inline bool
sift_maint_part_parallel(SiftMaintKind kind, uint64 part_id)
{
	return part_id != 0 && (kind == SIFT_MK_SLAB_FLUSH || kind == SIFT_MK_PEND_DEL_FOLD || kind == SIFT_MK_COMPACT_PART ||
						   kind == SIFT_MK_COMPACT_L2 || kind == SIFT_MK_L0_SETTLE);
}

static inline bool
sift_maint_is_l0_drain(SiftMaintKind kind)
{
	return kind == SIFT_MK_SLAB_FLUSH || kind == SIFT_MK_PEND_DEL_FOLD;
}

extern void sift_maint_unclaim(SiftMaintShmem *m, SiftMaintSlot *s);
extern void sift_maint_requeue(SiftMaintShmem *m, SiftMaintSlot *s, TimestampTz not_before);
extern void sift_maint_worker_free(SiftMaintShmem *m, int w);
extern TimestampTz sift_maint_kind_backoff_us(const SiftMaintShmem *m, SiftMaintKind kind, uint32 failures);
/* Enqueue, then start or wake what drains it as the mode says */
extern SiftMaintEnq sift_maint_request(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, const SiftMaintReq *req);

static inline uint32
sift_fmix32(uint32 h)
{
	h ^= h >> 16;
	h *= 0x85ebca6b;
	h ^= h >> 13;
	h *= 0xc2b2ae35;
	h ^= h >> 16;
	return h;
}

extern void sift_maint_heat_note(SiftMaintShmem *m, Oid rel);
extern uint32 sift_maint_heat(SiftMaintShmem *m, Oid rel);
/* The heat of every relation halves for each naptime gone since it last did, by the request that finds it due: nothing wakes to decay it */
extern void sift_maint_heat_decay_due(SiftMaintShmem *m, TimestampTz now);

/* A coherent copy of the table without the lock of the writers (a seqlock, the lock after SIFT_MAINT_SNAP_TRIES misses): the rows sorted by priority, the running ones first */
#define SIFT_MAINT_SNAP_TRIES	8
extern int	sift_maint_snapshot(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintRow *rows, SiftMaintStatus *status);
/* The slots of (db, rel), read under the lock of the queue through its (db, rel) bucket */
extern SiftMaintRelState sift_maint_rel_state(SiftMaintShmem *m, Oid db, Oid rel);
extern const char *sift_maint_skip_name(SiftMaintSkip why);
extern const char *sift_derived_trigger_name(SiftDerivedTrigger trigger);
extern void sift_maint_obs_note_run(SiftMaintShmem *m, Oid db, Oid rel, uint64 bytes_written, uint64 elapsed_ms,
									uint64 reused_batches, uint64 rebuilt_batches, SiftDerivedTrigger trigger);
extern void sift_maint_obs_note_trigger(SiftMaintShmem *m, Oid db, Oid rel, SiftDerivedTrigger trigger);
extern void sift_maint_obs_note_preagg(SiftMaintShmem *m, Oid db, Oid rel, uint64 scans, uint64 delta_rows, uint64 fallbacks);
extern bool sift_maint_obs_read(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintRelObs *out, TimestampTz *next_run_at);
extern void sift_maint_rel_obs_note_run(Oid db, Oid rel, uint64 bytes_written, uint64 elapsed_ms,
										uint64 reused_batches, uint64 rebuilt_batches, SiftDerivedTrigger trigger);
extern void sift_maint_rel_obs_note_trigger(Oid db, Oid rel, SiftDerivedTrigger trigger);
extern void sift_maint_rel_obs_note_preagg(Oid db, Oid rel, uint64 scans, uint64 delta_rows, uint64 fallbacks);
extern void sift_maint_rel_obs_note_synced(Oid db, Oid rel, Oid index_relnum, Oid base_relnum, uint64 synced_ver);
extern uint64 sift_maint_rel_obs_synced_ver(Oid db, Oid rel, Oid index_relnum, Oid base_relnum);
/* The reason (and the SQLSTATE of an ERROR, 0 keeps the one noted) the step of a claim ended as it did; nothing when the claim is no longer the caller's */
extern void sift_maint_note_skip(SiftMaintShmem *m, const SiftMaintClaim *claim, int pid, SiftMaintSkip why, uint32 sqlstate);
extern void sift_maint_note_unsettled(SiftMaintShmem *m, const SiftMaintClaim *claim, int pid, uint64 horizon);
extern void sift_maint_note_job_err(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind, uint32 sqlstate, const char *detail);
extern void sift_maint_clear_job_err(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind);
extern bool sift_maint_higher_priority_waiting(const SiftMaintShmem *m, Oid db, uint32 my_score, TimestampTz now);

#ifndef SIFT_SHM_STANDALONE
#include "storage/lockdefs.h"
#include "utils/relcache.h"

extern const SiftMaintHost sift_maint_server_host;
/*
 * How a step of a worker opens its relation: the table locked first, as a statement does (DROP TABLE locks the table and then its indexes), then the relation itself;
 * NULL when it is gone (the step answers SIFT_MSTEP_GONE). The points sift-maint-f2-before-table-lock and sift-maint-f2-after-table-lock stop a worker here in test/t/maint/lock_order.sh
 */
/* The table of this backend: the dynamic shared memory registry makes it for the first one; NULL where the registry has no room */
extern SiftMaintShmem *sift_maint_table(void);
/* sift.async_maintenance, sift.max_maint_workers and sift.maintenance_naptime as the GUC hooks of worker.c give them */
extern void sift_maint_wake_here(void);
extern void sift_maint_wake_quiet(void);
extern SiftMaintEnq sift_maint_enqueue_here(const SiftMaintReq *req);
#ifdef SIFT_TESTING
/* What sift._test_maint_enqueue and its kin return for an outcome */
extern const char *sift_maint_enq_name(SiftMaintEnq res);
#endif
extern bool sift_maint_rel_vacuum_begin(Oid relid, bool capture_cutoff);
extern void sift_maint_rel_vacuum_compacted(Oid relid, const struct SiftU64Set *parts);
extern void sift_maint_rel_vacuum_end(Oid relid, bool succeeded, bool keep_hold);

/* Can this backend submit work to the shared scheduler? */
extern bool sift_maint_here_available(void);
extern const char *sift_maint_blocker_reason(void);
extern bool sift_maint_workers_disabled(void);
extern bool sift_maint_async_enabled(void);
extern void sift_maint_stage(SiftMaintPhase phase, uint64 done, uint64 total);
extern void sift_maint_set_phase(SiftMaintPhase phase);
extern void sift_maint_written(uint64 bytes);
extern void sift_maint_step_note_cut(void);
extern void sift_maint_note_tail_deferred(Oid db);
extern void sift_maint_objects(uint64 bytes);
extern void sift_maint_aux_workers(int change);
extern bool sift_maint_step_begin(void);
extern void sift_maint_step_end(void);
extern void sift_maint_step_watch_rel(Oid relid);
extern bool sift_maint_step_lock_waiter(void);
extern void sift_maint_step_lock_reset(void);
extern bool sift_maint_step_lock_yielded(void);
extern bool sift_maint_step_cap_yield(void);
extern bool sift_maint_step_cap_yielded(void);
/* Did this step take the cold pass of the pacer (or outwait it)? Its cold work then asks no more */
extern bool sift_maint_step_cold_admitted(void);
extern uint32 sift_maint_step_score(void);
extern bool sift_maint_step_spent(uint64 budget);
extern bool sift_maint_step_active(void);
extern uint64 sift_maint_step_bytes(void);
extern bool sift_maint_step_can_write_est(uint64 budget, uint64 bytes, bool indivisible);
/* The indivisible write includes its preparation (such as a slab seal or a generation lease). */
extern bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern bool sift_maint_step_can_reserve_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern uint64 sift_maint_page_write_cost(Relation rel, uint64 pages);
extern void sift_maint_waiting_pace(bool waiting);
extern TimestampTz sift_maint_last_run(Oid rel, SiftMaintKind kind);
extern void sift_maint_record_build(Oid rel);

typedef struct SiftMaintDiag
{
	SiftMaintMode mode;
	int			configured_max;
	int			effective_max;
	int			other_bgworkers;
	int			legacy_workers;
	bool		async_on;
} SiftMaintDiag;

extern SiftMaintDiag sift_maint_diag(void);
extern const char *sift_maint_worker_blocker(const SiftMaintDiag *diag);
extern int	sift_maint_collect_blockers(Relation rel, Datum *out);

/* The workers of the queue that run or are about to (the workers of core/worker.h count them against sift.max_maint_workers too) */
extern int sift_maint_active_workers(void);
extern PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg);
extern PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg);
/* Registers the launcher: _PG_init under shared_preload_libraries only */
extern void sift_maint_launcher_register(void);
extern bool sift_maint_launcher_preloaded(void);
/* The one function that runs a step of a kind inside a transaction of the worker, set by the area that owns the steps */
extern void sift_maint_set_stepper(SiftMaintStepFn step);

/* The assign hooks of sift.async_maintenance, sift.max_maint_workers and sift.maintenance_naptime */
extern void sift_maint_assign_async(bool newval, void *extra);
extern void sift_maint_assign_max_workers(int newval, void *extra);
extern void sift_maint_assign_naptime(int newval, void *extra);

/* The step of every claim the workers of the queue run (core/maint/step.c) */
extern LOCKMODE sift_maint_step_lock(SiftMaintKind kind, uint64 part_id);
extern SiftMaintStep sift_maint_step(const SiftMaintClaim *claim, void *arg);
extern SiftMaintStep sift_maint_relation_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_maint_storage_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_col_f1_track_step(Relation index);
/* The failure of a step of a relation of format major 2, noted on its metapage */
extern void sift_maint_storage_failed(Relation rel, const ErrorData *err);
/* A step that failed: its failure noted on the relation (core/maint/step.c) */
extern void sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err);
extern bool sift_maint_classify_error(const ErrorData *err, SiftMaintSkip *skip_out, SiftMaintStep *step_out);
extern bool sift_maint_handle_step_error(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim,
										 int pid, bool was_stepping, const ErrorData *err);
/* Why the step that runs now ends as it does, when the result alone does not say it (a quarantined index, an unsettled deletion): the worker notes it in the slot of the claim */
extern void sift_maint_skip(SiftMaintSkip why);
/* ... and the slot waits for the horizon to pass horizon (a full transaction id): an equivalent request that has not seen it pass brings nothing new */
extern void sift_maint_skip_until(SiftMaintSkip why, uint64 horizon);
extern void sift_maint_set_cursor(const SiftMaintClaim *claim, const SiftMaintCursor *cursor);
/* The tail cursor of a relation of this database, shared by the backends that step its maintenance; a cursor with no key and no cycle frees the slot */
extern SiftTailCursor sift_maint_tail_cursor(Oid rel);
extern void sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor);
extern void sift_maint_rescan_db(void);
extern pg_atomic_uint64 *sift_pacer_wal_bucket(SiftMaintShmem *m);
extern pg_atomic_uint64 *sift_pacer_rel_wal_bucket(SiftMaintShmem *m, Oid rel);
extern void sift_pacer_get_worker_state(int *delay, int *rate, Oid *bucket_rel, Oid *qrel);
extern void sift_pacer_set_worker_state(int delay, int rate, Oid bucket_rel, Oid qrel);
extern int	sift_pacer_wal_rate_kbps(void);
extern Size sift_maint_worker_budget_bytes(int nparticipants, int noperators);
struct SiftRssReleaseReport;
extern bool sift_maint_worker_rss_check(SiftMaintShmem *m, struct SiftRssReleaseReport *report_out);
#endif

#endif							/* SIFT_MAINT_SCHED_H */
