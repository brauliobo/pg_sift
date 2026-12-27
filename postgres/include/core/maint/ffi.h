#ifndef SIFT_CORE_MAINT_FFI_H
#define SIFT_CORE_MAINT_FFI_H
extern void (*const sift_vtbl_agg_plan_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_maint[])(void);
#include "postgres.h"
#include "datatype/timestamp.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "port/atomics.h"
#include "core/limits.h"
#include "core/pg.h"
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
#include "core/runtime.h"
#endif
#define SIFT_MAINT_SLOTS			65536
#define SIFT_MAINT_COALESCE_OCCUPANCY ((SIFT_MAINT_SLOTS * 3) / 4)
#define SIFT_MAINT_HEAT				1024
#define SIFT_MAINT_COALESCED_SHARDS	8
#define SIFT_MAINT_MAX_WORKERS		256
#define SIFT_MAINT_AGED_MAX			9999
#define SIFT_MAINT_FAIR_EVERY		16
#define SIFT_MAINT_BUSY_US			(500 * 1000)
#define SIFT_MAINT_L0_WATCHDOG_HITS	16
#define SIFT_MAINT_DEFER_US			(5 * USECS_PER_SEC)
#define SIFT_MAINT_DEFER_STARVE_US	(300 * USECS_PER_SEC)
#define SIFT_MAINT_TIER_DEFAULT		(-1)
#define SIFT_MAINT_HASH_SIZE		(2 * SIFT_MAINT_SLOTS)
#define SIFT_MAINT_FREE_WORDS		(SIFT_MAINT_SLOTS / 64)
#define SIFT_MAINT_DBSTATE			1024
#define SIFT_MAINT_STARVED_NAPS		2
#define SIFT_MAINT_REFUSED			64
#define SIFT_MAINT_REL_BUCKETS		16384
#define SIFT_MAINT_DB_DIR_CAP		2048
#define SIFT_MAINT_DB_DIR_HASH		(2 * SIFT_MAINT_DB_DIR_CAP)
#define SIFT_MAINT_DB_DIR_WORDS		(SIFT_MAINT_DB_DIR_CAP / 64)
#define SIFT_MAINT_DBSTATE_HASH		(2 * SIFT_MAINT_DBSTATE)
#define SIFT_MAINT_REL_HOLDS		64
#define SIFT_MAINT_TAIL_CURSORS		64
#define SIFT_MAINT_CLEAN_SLOTS		256
#define SIFT_MAINT_DERIVED_INCR_BYTES	(4 * 1024 * 1024)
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
	SIFT_SKIP_DEBOUNCE,
	SIFT_SKIP_PEER,
	SIFT_SKIP_N
} SiftMaintSkip;
typedef enum SiftMaintMode
{
	SIFT_MAINT_MODE_OFF,
	SIFT_MAINT_MODE_LOCAL,
	SIFT_MAINT_MODE_DYNAMIC,
	SIFT_MAINT_MODE_LAUNCHER
} SiftMaintMode;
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
typedef struct SiftTailCursor
{
	uint8		key[SIFT_BOUND_BYTES];
	BlockNumber cycle_hw;		/* the high-water mark when the cycle began */
	uint16		stalls;			/* the cycles in a row that left the high-water mark where it was */
	bool		progress;		/* a window of the cycle moved something */
} SiftTailCursor;
typedef struct SiftMaintCleanStamp
{
	Oid			db;
	Oid			spc;
	Oid			relnum;
	BlockNumber high_water;
	uint64		manifest_version;
	uint64		next_gen;
	uint64		scope_dir_gen;
	uint64		tier_dir_gen;
	uint64		reusable_blocks;
	int64		hot_cut;
	uint32		state_flags;
	uint32		npartitions;
	uint32		meta_free;
	bool		has_hot_parts;
} SiftMaintCleanStamp;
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
#define SIFT_MAINT_REAPED			(SIFT_MSTEP_GONE + 1)
#define SIFT_MAINT_OUTCOMES			(SIFT_MAINT_REAPED + 1)
typedef struct SiftMaintTally
{
	uint64		wal_bytes;		/* the WAL its finished steps reported, helpers included */
	uint32		claims;
	uint32		outcome[SIFT_MAINT_OUTCOMES];
	uint32		coalesced;		/* the requests folded into it */
	uint32		reruns;			/* the cycles a request that came during a claim started again */
	uint8		last;			/* the outcome of the last claim that ended, SIFT_MAINT_OUTCOMES: none yet */
} SiftMaintTally;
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
typedef struct SiftMaintTicket
{
	int32		worker;
	uint16		gen;
	uint8		pool;			/* SIFT_MPOOL_FAST or SIFT_MPOOL_HEAVY */
	uint8		session_launched;	/* launched when server async_maintenance was off */
} SiftMaintTicket;
typedef struct SiftMaintDbState
{
	Oid			db;
	uint32		backoff_us;
	TimestampTz until;
	uint32		holds;
	bool		rescan_needed;
	bool		tail_deferred;
} SiftMaintDbState;
typedef struct SiftMaintRelHold
{
	Oid			db;
	Oid			rel;
	int32		pid;
	int32		procno;
	uint32		count;
	uint32		pad;
} SiftMaintRelHold;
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
	uint64		spawned;
	uint64		spawn_failed;
	uint64		lease_lapsed;
} SiftMaintStats;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMaintCoalesced
{
	pg_atomic_uint64 n;
} SiftMaintCoalesced;
#ifdef SIFT_TESTING
#define SIFT_MAINT_TEST_PARTS 16
typedef struct SiftMaintTestWatch
{
	Oid			db;
	Oid			rel;
	SiftMaintKind kind;
	uint64		enqueued;
	uint64		attempts;
	uint32		nparts;
	uint64		part_id[SIFT_MAINT_TEST_PARTS];
	uint64		part_attempts[SIFT_MAINT_TEST_PARTS];
	pg_atomic_uint64 self_wakes;
	pg_atomic_uint64 peer_wakes;
	pg_atomic_uint64 idle_rounds;
} SiftMaintTestWatch;
extern void sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id);
#endif
typedef struct SiftMaintDbDir
{
	Oid			db;
	uint32		count;			/* queued slots for this db */
	uint32		cold_count;		/* queued P2..P3 slots for this db */
	uint32		tier_count[SIFT_TIERS];	/* queued slots for this db by tier */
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
			pg_atomic_uint32 session_gen;	/* bumped by non-global async dispatches so the launcher serves them when server async is off */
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
	SiftStandbyHorizon horizon;		/* the primary's horizon as it was a minute ago: what a maintenance pass strips at (core/maint/maint.h) */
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
	SiftMaintTally tally[SIFT_MAINT_SLOTS];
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
	uint32		nqueued_building_fast;
	bool		rescan_needed;
	bool		tail_deferred;
	SiftMaintDbState dbstate[SIFT_MAINT_DBSTATE];
	uint32		nrefused;		/* the requests of refused[] that wait for a free slot */
	SiftMaintRefused refused[SIFT_MAINT_REFUSED];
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
	SiftMaintCleanStamp clean[SIFT_MAINT_CLEAN_SLOTS];
	SiftRing	clean_next;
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
	SiftMaintHistoryEntry history[SIFT_MAINT_HISTORY_SLOTS];
	uint64		history_seq;
	SiftRing	history_next;
#ifdef SIFT_TESTING
	SiftMaintTestWatch test_watch;
#endif
} SiftMaintShmem;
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
	SiftMaintSkip last_skip;	/* why the last step ended without progress */
	uint32		last_sqlstate;
	SiftMaintSkip blocker;		/* why a queued job is not picked now: the first test of the picker it fails, SIFT_SKIP_NONE when it waits for a worker only */
	TimestampTz blocked_until;	/* when the blocker lifts by itself, 0: when its condition changes */
	TimestampTz first_due;
	SiftMaintTally tally;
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
typedef struct SiftMaintRelState
{
	bool		running;
	TimestampTz next_retry;		/* 0: no request waits */
	SiftMaintSkip last_skip;
	uint32		last_sqlstate;
	char		err_detail[SIFT_MAINT_ERR_DETAIL_LEN];
} SiftMaintRelState;
typedef struct SiftMaintStatus
{
	uint32		workers_active;
	uint32		workers_max;
	uint32		queued[SIFT_TIERS];
	uint32		claimed;
	SiftMaintStats stats;
} SiftMaintStatus;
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
	int			(*other_workers) (void);			/* the workers of the other pool of the server (core/runtime.h): sift.max_maint_workers counts them with these */
} SiftMaintHost;
typedef SiftMaintStep (*SiftMaintStepFn) (const SiftMaintClaim *claim, void *arg);
extern Size sift_maint_shmem_size(void);
extern void sift_maint_shmem_init(SiftMaintShmem *m, int tranche_id, uint32 max_workers, uint32 naptime_ms);
#define sift_maint_set_limits ((void (*)(SiftMaintShmem *m, uint32 max_workers, uint32 naptime_ms)) sift_vtbl_runtime_host_pg[70])
#define sift_maint_kind_of_name ((SiftMaintKind (*)(const char *job)) sift_vtbl_runtime_host_pg[53])
#define sift_maint_aged_score ((uint32 (*)(uint32 score, SiftPacerTier tier, TimestampTz enqueued_at, TimestampTz now)) sift_vtbl_runtime_host_pg[39])
#define sift_maint_enqueue ((SiftMaintEnq (*)(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintReq *req)) sift_vtbl_runtime_host_pg[49])
#define sift_maint_claim ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold, SiftMaintClaim *out)) sift_vtbl_runtime_host_pg[40])
#define sift_maint_complete ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, const SiftMaintClaim *claim, SiftMaintStep result)) sift_vtbl_runtime_host_pg[43])
#define sift_maint_progress ((void (*)(SiftMaintShmem *m, const SiftMaintClaim *claim, SiftMaintPhase phase, uint64 done, uint64 total, uint64 bytes, const SiftMaintLive *live)) sift_vtbl_runtime_host_pg[56])
#define sift_maint_run ((int (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, int max_steps, SiftMaintStepFn step, void *arg, bool *yielded)) sift_vtbl_runtime_host_pg[69])
#define sift_maint_has_work ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, bool allow_cold)) sift_vtbl_runtime_host_pg[50])
#define sift_maint_due_soon ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db)) sift_vtbl_runtime_host_pg[47])
#define sift_maint_rel_has_other ((bool (*)(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind, uint64 skip_part_id)) sift_vtbl_runtime_host_pg[59])
#define sift_maint_reap ((int (*)(SiftMaintShmem *m, const SiftMaintHost *host)) sift_vtbl_runtime_host_pg[57])
#define sift_maint_release_pid ((int (*)(SiftMaintShmem *m, const SiftMaintHost *host, int pid, bool failed)) sift_vtbl_runtime_host_pg[65])
#define sift_maint_effective_max ((int (*)(int configured, int max_worker_processes, int bgworkers_other)) sift_vtbl_runtime_host_pg[48])
#define sift_maint_mode ((SiftMaintMode (*)(bool async_maintenance, bool preloaded, bool table_ok, int worker_limit)) sift_vtbl_runtime_host_pg[54])
#define sift_maint_worker_reserve ((SiftMaintTicket (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, SiftPacerTier tier)) sift_vtbl_runtime_host_pg[76])
#define sift_maint_worker_started ((bool (*)(SiftMaintShmem *m, SiftMaintTicket t, Oid db, int pid, int procno)) sift_vtbl_runtime_host_pg[78])
#define sift_maint_worker_exit ((void (*)(SiftMaintShmem *m, int worker, int pid)) sift_vtbl_runtime_maint[46])
#define sift_maint_worker_has_earlier ((bool (*)(SiftMaintShmem *m, int worker, Oid db)) sift_vtbl_runtime_host_pg[75])
#define sift_maint_worker_retire_throttled ((bool (*)(SiftMaintShmem *m, int worker, int pid)) sift_vtbl_runtime_host_pg[77])
#define sift_maint_worker_handoff ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintTicket *ticket, Oid db, int pid, int procno, bool yielded)) sift_vtbl_runtime_host_pg[74])
#define sift_maint_db_workers ((int (*)(SiftMaintShmem *m, Oid db)) sift_vtbl_runtime_host_pg[45])
#define sift_maint_rel_purge ((void (*)(SiftMaintShmem *m, Oid db, Oid rel)) sift_vtbl_runtime_host_pg[61])
#define sift_maint_request_seq ((uint64 (*)(SiftMaintShmem *m)) sift_vtbl_runtime_host_pg[68])
struct SiftU64Set;
#define sift_maint_rel_purge_vacuum ((void (*)(SiftMaintShmem *m, Oid db, Oid rel, uint64 settled_seq)) sift_vtbl_runtime_host_pg[62])
#define sift_maint_rel_hold ((bool (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel, int procno)) sift_vtbl_runtime_host_pg[60])
#define sift_maint_rel_release ((void (*)(SiftMaintShmem *m, const SiftMaintHost *host, Oid db, Oid rel)) sift_vtbl_runtime_host_pg[63])
extern bool sift_maint_rel_claimed(SiftMaintShmem *m, Oid db, Oid rel);
#define sift_maint_db_mark_rescan ((void (*)(SiftMaintShmem *m, Oid db)) sift_vtbl_runtime_host_pg[44])
#define sift_maint_kick ((SiftMaintKick (*)(SiftMaintShmem *m, const SiftMaintHost *host)) sift_vtbl_runtime_host_pg[51])
#define sift_maint_dispatch ((void (*)(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, Oid skip)) sift_vtbl_runtime_host_pg[46])
#define sift_maint_begin ((void (*)(SiftMaintShmem *m)) sift_vtbl_runtime_maint[40])
#define sift_maint_end ((void (*)(SiftMaintShmem *m)) sift_vtbl_runtime_maint[41])
#define sift_maint_kind_backoff_us ((TimestampTz (*)(const SiftMaintShmem *m, SiftMaintKind kind, uint32 failures)) sift_vtbl_runtime_host_pg[52])
#define sift_maint_request ((SiftMaintEnq (*)(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintMode mode, const SiftMaintReq *req)) sift_vtbl_runtime_host_pg[67])
#define sift_maint_heat_note ((void (*)(SiftMaintShmem *m, Oid rel)) sift_vtbl_runtime_maint[42])
#define sift_maint_snapshot ((int (*)(SiftMaintShmem *m, const SiftMaintHost *host, SiftMaintRow *rows, SiftMaintStatus *status)) sift_vtbl_runtime_host_pg[71])
extern SiftMaintRelState sift_maint_rel_state(SiftMaintShmem *m, Oid db, Oid rel);
extern void sift_maint_clear_job_err(SiftMaintShmem *m, Oid db, Oid rel, SiftMaintKind kind);
#define sift_maint_step_interrupted ((bool (*)(const SiftMaintShmem *m, SiftPacerTier tier, bool progressed, TimestampTz now)) sift_vtbl_runtime_host_pg[73])
#ifndef SIFT_SHM_STANDALONE
#include "storage/lockdefs.h"
#include "utils/relcache.h"
extern const SiftMaintHost sift_maint_server_host;
#define sift_maint_table ((SiftMaintShmem * (*)(void)) sift_vtbl_runtime_maint[30])
#define sift_maint_wake_here ((void (*)(void)) sift_vtbl_runtime_maint[31])
extern SiftMaintEnq sift_maint_enqueue_here(const SiftMaintReq *req);
extern bool sift_maint_rel_vacuum_begin(Oid relid, bool capture_cutoff);
extern void sift_maint_rel_vacuum_end(Oid relid, bool succeeded, bool keep_hold);
extern bool sift_maint_here_available(void);
extern bool sift_maint_workers_disabled(void);
extern bool sift_maint_async_enabled(void);
extern void sift_maint_stage(SiftMaintPhase phase, uint64 done, uint64 total);
#define sift_maint_written ((void (*)(uint64 bytes)) sift_vtbl_runtime_host_pg[79])
#define sift_maint_note_tail_deferred ((void (*)(Oid db)) sift_vtbl_runtime_host_pg[55])
extern void sift_maint_aux_workers(int change);
#define sift_maint_step_begin ((bool (*)(void)) sift_vtbl_runtime_maint[34])
#define sift_maint_step_end ((void (*)(void)) sift_vtbl_runtime_maint[38])
#include "utils/guc.h"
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
#define sift_maint_collect_blockers ((int (*)(Relation rel, Datum *out)) sift_vtbl_runtime_host_pg[42])
#define sift_maint_active_workers ((int (*)(void)) sift_vtbl_runtime_maint[26])
extern PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg);
extern PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg);
#define sift_maint_relation_step ((SiftMaintStep (*)(Relation rel, const SiftMaintClaim *claim)) sift_vtbl_runtime_maint[47])
extern SiftMaintStep sift_maint_storage_step(Relation rel, const SiftMaintClaim *claim);
extern SiftMaintStep sift_col_f1_track_step(Relation index);
extern void sift_maint_storage_failed(Relation rel, const ErrorData *err);
extern void sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err);
extern SiftTailCursor sift_maint_tail_cursor(Oid rel);
extern void sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor);
extern void sift_maint_rescan_db(void);
#define sift_pacer_wal_rate_kbps ((int (*)(void)) sift_vtbl_runtime_maint[25])
struct SiftRssReleaseReport;
#define sift_maint_worker_rss_check ((bool (*)(SiftMaintShmem *m, struct SiftRssReleaseReport *report_out)) sift_vtbl_agg_plan_host_pg[363])
extern bool sift_maint_step_lock_waiter(void);
#define sift_maint_step_spent ((bool (*)(uint64 budget)) sift_vtbl_runtime_maint[39])
extern bool sift_maint_step_active(void);
#define sift_maint_step_bytes ((uint64 (*)(void)) sift_vtbl_runtime_maint[35])
#define sift_maint_step_can_write_est ((bool (*)(uint64 budget, uint64 bytes, bool indivisible)) sift_vtbl_runtime_maint[36])
extern bool sift_maint_step_can_write_since(uint64 budget, uint64 bytes, bool indivisible, uint64 started);
extern void sift_maint_record_build(Oid rel);
#endif
#include "access/genam.h"
#include "utils/snapmgr.h"
#include "access/reloptions.h"
#include "utils/rel.h"
#include "core/cpu.h"
extern uint64 sift_vacuum_rewrite_cap(void);
extern uint64 sift_vacuum_rewrite_budget(bool aggressive);
extern void sift_vacuum_say_deferred(int message_level, uint64 written);
typedef void (*SiftVacuumSpace) (Relation index, const void *arg, int message_level);
extern bool sift_vacuum_owes(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);
extern Snapshot sift_vacuum_maint_snap(bool latest);
extern bool sift_vacuum_defer(IndexVacuumInfo *info, SiftVacuumSpace space, const void *arg);
#define SIFT_MAINT_RELOPTS \
	{"maintenance_enabled", RELOPT_TYPE_BOOL, offsetof(SiftMaintOptions, enabled)}, \
	{"maintenance_cost_delay", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, delay)}, \
	{"maintenance_wal_rate", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, wal_rate)}
static inline const SiftMaintOptions *
sift_maint_options(Relation rel)
{
	static const SiftMaintOptions defaults = {.enabled = true, .delay = -1, .wal_rate = -1};
	return rel->rd_rel->relkind == RELKIND_INDEX && rel->rd_options != NULL ?
		(const SiftMaintOptions *) rel->rd_options : &defaults;
}
extern void sift_maint_register_options(relopt_kind kind);
extern bool sift_maint_worker_options(Relation rel);
extern int sift_maintenance_work_mem;
extern int sift_derived_refresh_delay;
extern int sift_derived_refresh_threshold;
extern double sift_derived_refresh_scale_factor;
typedef struct SiftDirectoryData SiftDirectoryData;
typedef struct SiftExtent SiftExtent;
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftSegEntry SiftSegEntry;
typedef struct SiftWriteTarget SiftWriteTarget;
typedef struct SiftMaintSwitch
{
	int			part_first;		/* the replacements neu[part_first, part_first + part_n) are partitions of the key (sift_dir_part_replace) */
	int			part_n;
	const uint8 (*part_lo)[SIFT_BOUND_BYTES];	/* the lower bound of each of them (NULL: unknown) */
	const uint64 *old;			/* generations replaced */
	int			nold;
	const SiftSegEntry *neu;	/* the replacement or NULL */
	const SiftSegEntry *more;	/* the replacements after neu */
	int			nmore;
	uint32		inserted;		/* the records of the write buffer the switch promotes (sift_col): added to the metapage's count of the rows that came in */
} SiftMaintSwitch;
extern void sift_maint_switch_segments(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg);
typedef struct SiftMaintInputs
{
	uint64	   *gens;
	SiftExtent *release;
	int			nrelease;
	uint64		bytes;
} SiftMaintInputs;
extern SiftMaintInputs sift_maint_inputs(Relation index, const SiftSegEntry *in, int n);
extern void sift_maint_replace(Relation index, SiftWriteTarget *wt, const uint64 *old, int nold, const SiftSegEntry *neu, SiftExtent *release, int nrelease, const char *what, TimestampTz start, int64 docs);
#define sift_maint_replace_partitions ((void (*)(Relation index, const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease, const char *what, TimestampTz start, int64 docs, int part_first, int part_n, const uint8 (*part_lo)[SIFT_BOUND_BYTES])) sift_vtbl_runtime_host_pg[66])
extern BlockNumber sift_maint_space_budget(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);
extern void sift_maint_space_rounds(Relation rel, SiftRelocatePage relocate_page, int elevel, uint64 budget);
#define sift_maint_rescan_database ((void (*)(SiftMaintShmem *m, Oid db)) sift_vtbl_agg_plan_host_pg[362])
extern PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg);
#define SIFT_MAINT_DEFER_DBS_MAX 64
extern void sift_maint_idx_init(SiftMaintShmem *m);
typedef struct SiftExtent SiftExtent;
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftWriteTarget SiftWriteTarget;
#define MERGE_MAX_BYTES		(UINT64CONST(16) << 30)
#ifdef SIFT_TESTING
#define merge_max_bytes()	(sift_test_merge_max_kb > 0 ? (uint64) sift_test_merge_max_kb * 1024 : MERGE_MAX_BYTES)
#else
#define merge_max_bytes()	MERGE_MAX_BYTES
#endif
typedef void (*StepFn) (Relation index, SiftWriteTarget *wt, const void *arg);
extern bool claim(Relation index, uint64 gen, bool wait);
extern void unclaim(Relation index, uint64 gen);
extern SiftStepResult run_step(Relation index, bool propagate, StepFn fn, const void *arg);
#define backoff_ms ((int64 (*)(const SiftMetaPageData *meta)) sift_vtbl_runtime_host_pg[0])
extern int64 sift_maint_kind_backoff_ms(const SiftMetaPageData *meta, bool p0_drain);
extern bool sift_maint_f1_has_sealed(Relation index);
#define in_backoff ((bool (*)(const SiftMetaPageData *meta)) sift_vtbl_runtime_host_pg[1])
#define sift_maint_schedule_f1_retry ((void (*)(Relation index, TimestampTz not_before)) sift_vtbl_runtime_maint[7])
extern int promote_locked(const SiftMaintOps *ops, Relation index, bool seal_active, bool propagate);
extern SiftStepResult promote_next(Relation index, bool propagate, uint64 *busy);
extern int	merge_locked(Relation index, bool force);
extern SiftStepResult merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy);
extern void sift_bm25_report_exhaustion(Relation index);
#endif /* SIFT_CORE_MAINT_FFI_H */
