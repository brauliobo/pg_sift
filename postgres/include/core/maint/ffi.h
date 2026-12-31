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
#define SIFT_MAINT_COALESCED_SHARDS	8
#define SIFT_MAINT_MAX_WORKERS		256
#define SIFT_MAINT_AGED_MAX			9999
#define SIFT_MAINT_FAIR_EVERY		16
#define SIFT_MAINT_BUSY_US			(500 * 1000)
#define SIFT_MAINT_L0_WATCHDOG_HITS	16
#define SIFT_MAINT_DEFER_US			(5 * USECS_PER_SEC)
#define SIFT_MAINT_DEFER_STARVE_US	(300 * USECS_PER_SEC)
#define SIFT_MAINT_TIER_DEFAULT		(-1)
#define SIFT_MAINT_DBSTATE			1024
#define SIFT_MAINT_STARVED_NAPS		2
#define SIFT_MAINT_REFUSED			64
#define SIFT_MAINT_REL_BUCKETS		16384
#define SIFT_MAINT_DB_DIR_CAP		2048
#define SIFT_MAINT_REL_HOLDS		64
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
StaticAssertDecl(SIFT_MAINT_L0_WATCHDOG_HITS <= UINT8_MAX, "watchdog hits fit in a slot");
#define SIFT_MAINT_REAPED			(SIFT_MSTEP_GONE + 1)
#define SIFT_MAINT_RECENT 4096
typedef struct SiftMaintTicket
{
	int32		worker;
	uint16		gen;
	uint8		pool;			/* SIFT_MPOOL_FAST or SIFT_MPOOL_HEAVY */
	uint8		session_launched;	/* launched when server async_maintenance was off */
} SiftMaintTicket;
typedef enum SiftDerivedTrigger
{
	SIFT_DTRIG_NONE = 0,
	SIFT_DTRIG_BASE_DV,
	SIFT_DTRIG_BASE_L0,
	SIFT_DTRIG_LOOKUP_JOURNAL,
	SIFT_DTRIG_SCOPE_PAIRS,
	SIFT_DTRIG_MANUAL
} SiftDerivedTrigger;
#define SIFT_MAINT_ERR_DETAIL_LEN 152
typedef struct SiftMaintRelState
{
	bool		running;
	TimestampTz next_retry;		/* 0: no request waits */
	SiftMaintSkip last_skip;
	uint32		last_sqlstate;
	char		err_detail[SIFT_MAINT_ERR_DETAIL_LEN];
} SiftMaintRelState;
extern bool sift_maint_rel_claimed(Oid rel);
extern SiftMaintRelState sift_maint_rel_state(Oid rel);
extern void sift_maint_clear_job_err(Oid rel, SiftMaintKind kind);
#ifndef SIFT_SHM_STANDALONE
#include "storage/lockdefs.h"
#include "utils/relcache.h"
#define sift_maint_wake_here ((void (*)(void)) sift_vtbl_runtime_maint[30])
extern SiftMaintEnq sift_maint_enqueue_here(const SiftMaintReq *req);
extern bool sift_maint_rel_vacuum_begin(Oid relid, bool capture_cutoff);
extern void sift_maint_rel_vacuum_end(Oid relid, bool succeeded, bool keep_hold);
extern bool sift_maint_here_available(void);
extern bool sift_maint_workers_disabled(void);
extern bool sift_maint_async_enabled(void);
extern void sift_maint_stage(SiftMaintPhase phase, uint64 done, uint64 total);
#define sift_maint_written ((void (*)(uint64 bytes)) sift_vtbl_runtime_host_pg[39])
#define sift_maint_note_tail_deferred ((void (*)(Oid db)) sift_vtbl_runtime_host_pg[36])
extern void sift_maint_aux_workers(int change);
#define sift_maint_step_begin ((bool (*)(void)) sift_vtbl_runtime_maint[33])
#define sift_maint_step_end ((void (*)(void)) sift_vtbl_runtime_maint[37])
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
#define sift_maint_collect_blockers ((int (*)(Relation rel, Datum *out)) sift_vtbl_runtime_host_pg[31])
#define sift_maint_active_workers ((int (*)(void)) sift_vtbl_runtime_maint[26])
extern PGDLLEXPORT void sift_maint_sched_worker_main(Datum main_arg);
extern PGDLLEXPORT void sift_maint_sched_launcher_main(Datum main_arg);
#define sift_maint_relation_step ((SiftMaintStep (*)(Relation rel, const SiftMaintClaim *claim)) sift_vtbl_runtime_maint[41])
extern void sift_maint_step_failed(const SiftMaintClaim *claim, const ErrorData *err);
extern SiftTailCursor sift_maint_tail_cursor(Oid rel);
extern void sift_maint_tail_cursor_set(Oid rel, const SiftTailCursor *cursor);
extern void sift_maint_rescan_db(void);
#define sift_pacer_wal_rate_kbps ((int (*)(void)) sift_vtbl_runtime_maint[25])
struct SiftRssReleaseReport;
extern bool sift_maint_step_lock_waiter(void);
#define sift_maint_step_spent ((bool (*)(uint64 budget)) sift_vtbl_runtime_maint[38])
extern bool sift_maint_step_active(void);
#define sift_maint_step_bytes ((uint64 (*)(void)) sift_vtbl_runtime_maint[34])
#define sift_maint_step_can_write_est ((bool (*)(uint64 budget, uint64 bytes, bool indivisible)) sift_vtbl_runtime_maint[35])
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
#define sift_maint_replace_partitions ((void (*)(Relation index, const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, SiftExtent *release, int nrelease, const char *what, TimestampTz start, int64 docs, int part_first, int part_n, const uint8 (*part_lo)[SIFT_BOUND_BYTES])) sift_vtbl_runtime_host_pg[37])
extern BlockNumber sift_maint_space_budget(Relation rel, int elevel, uint64 budget);
extern void sift_maint_space_rounds(Relation rel, int elevel, uint64 budget);
#define sift_maint_rescan_database ((void (*)(Oid db)) sift_vtbl_runtime_host_pg[32])
extern PGDLLEXPORT void sift_maint_startup_rescan_main(Datum main_arg);
#define SIFT_MAINT_DEFER_DBS_MAX 64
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
