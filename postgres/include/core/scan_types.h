#ifndef SIFT_CORE_SCAN_TYPES_H
#define SIFT_CORE_SCAN_TYPES_H
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_preagg_derived_maint_api[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_scan[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
#include "postgres.h"
#include "storage/itemptr.h"
#include "core/maint/ffi.h"
#include "datatype/timestamp.h"
#include "core/ffi.h"
#include "access/xact.h"
#include "storage/sinval.h"
#include "utils/inval.h"
#include "core/sift.h"
#include "access/parallel.h"
#include "executor/instrument.h"
#include "nodes/execnodes.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "storage/condition_variable.h"
#include "utils/rel.h"
typedef struct SiftGranuleDict
{
	uint32		n;
	const uint32 *off;			/* n + 1 byte offsets */
	const char *bytes;
	bool		part;			/* the dictionary of the whole part, not of the granule */
	uint64		gcx_gen;		/* the granule of the pull that decoded it (SiftF2Pull.gcx_gen), 0: none: what a consumer keeps of it holds while the generation is the same */
} SiftGranuleDict;
typedef struct SiftF2Bound
{
	bool		active;
	bool		desc;
	bool		nulls_first;
	bool		ties;
	bool		worst_null;
	int64		value;
} SiftF2Bound;
typedef struct SiftParPartHdr
{
	uint32		ngranules;
	uint16		flags;
	uint16		child_idx;
	uint64		est_work;		/* estimated work across ngranules (0 = uniform, 1 per granule) */
} SiftParPartHdr;
StaticAssertDecl(sizeof(SiftParPartHdr) == 16, "the scheduling header is sixteen bytes");
#ifndef SIFT_PAR_CD_VIEW_READ_TYPEDEF
#define SIFT_PAR_CD_VIEW_READ_TYPEDEF
typedef void *(*SiftParCdViewRead) (void *arg, uint32 off, MemoryContext mcxt);
#endif
typedef struct SiftParPlan
{
	void	   *refs;
	Size		ref_bytes;
	uint32		nrefs;
	uint64	   *staged_dead;	/* provider view passed to morsel_begin, including staged deletes */
	uint32		nstaged;
	const void *cdview;			/* optional serialized CDDIR v2 view for streamed parallel plans */
	uint32		cdview_bytes;
} SiftParPlan;
typedef struct SiftUnitZone SiftUnitZone;
typedef enum SiftCellKind
{
	SIFT_CELL_INT = 1,
	SIFT_CELL_STR = 2,
	SIFT_CELL_F8 = 3
} SiftCellKind;
typedef struct ColView
{
	SiftCellKind kind;
	const int64 *i;
	const double *f;
	const char *const *s;
	const uint32 *slen;
	const bool *isnull;
	const uint8 *tag;
	const bool *keyp;			/* of the leaf of a key: the rows that have the key */
	const char *const *xpay;	/* of the leaf of a key of a document: the payload of the exception of each row whose value of a JSON type the leaf cannot hold is not in it (a jsonb datum), NULL: no row has one */
	const uint32 *xplen;
	const uint32 *dcode;		/* a string leaf the sink asked for as codes (sift_f2_scan_set_dict_leaves) and the chunk holds as a dictionary: s and slen are then NULL */
	const SiftGranuleDict *dict;
} ColView;
typedef struct SiftF2KeyRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint8		hi[SIFT_BOUND_BYTES];	/* exclusive */
	bool		has_lo;
	bool		has_hi;
	bool		null_only;
	int64		ilo;
	int64		ihi;
} SiftF2KeyRange;
#define SIFT_F2_MAX_RANGES	16
typedef struct SiftF2KeySet
{
	int			n;
	SiftF2KeyRange range[SIFT_F2_MAX_RANGES];
	union
	{
		const int64 *in_vals;	/* n_in_vals > 0 */
		const SiftF2KeyRange *overflow;	/* n > SIFT_F2_MAX_RANGES */
	};
	uint32		n_in_vals;
	unsigned	flags;
	SiftF2KeyRange hull;			/* of the partitions; unbounded unless every part is in the key (trusted_gen 0) */
	const struct SiftKeyPlan *bound_plan;
	uint8		nbound_keys;
	uint8		bound_flags[SIFT_BOUND_COMPS];
	uint64		trusted_gen;		/* a part of a smaller generation is in another key (col/f2/ffi.h): its bounds, zones and marks are not of this key */
} SiftF2KeySet;
#define SIFT_FUSE_MAX_SPANS	32
typedef struct SiftScanSpan
{
	int64		lo;
	int64		hi;
} SiftScanSpan;
typedef struct SiftScanSpans
{
	int			n;
	SiftScanSpan span[SIFT_FUSE_MAX_SPANS];
} SiftScanSpans;
#define SIFT_SCAN_TIME_COLS 2
typedef struct SiftF2TimeWin
{
	bool		use[SIFT_SCAN_TIME_COLS];
	int64		lo[SIFT_SCAN_TIME_COLS];
	int64		hi[SIFT_SCAN_TIME_COLS];
} SiftF2TimeWin;
static inline uint64
sift_f2_tid(const ItemPointerData *tid)
{
	return ((uint64) ItemPointerGetBlockNumber(tid) << 16) | ItemPointerGetOffsetNumber(tid);
}
static inline void
sift_f2_tid_set(ItemPointer tid, uint64 addr)
{
	ItemPointerSet(tid, (BlockNumber) (addr >> 16), (OffsetNumber) (addr & 0xFFFF));
}
typedef struct SiftScanRowMask
{
	const uint64 *(*rows) (const void *arg, uint64 generation, uint32 granule);
	const void *arg;
} SiftScanRowMask;
struct MaintainResult;
struct SiftCheck;
struct StatusRow;
struct SiftColMetaPageData;
struct SiftPartDesc;
typedef enum SiftBaseChange
{
	SIFT_BASE_L0_ROWS = 1,
	SIFT_BASE_L0_PUBLISHED = 2,
	SIFT_BASE_COMPRESSED = 4,
	SIFT_BASE_REBUILT = 8,
} SiftBaseChange;
typedef void (*SiftDerivedPartFn)(Relation rel, uint64 part_id, const struct SiftPartDesc *part, void *arg);
extern int sift_derived_inspect_parts(Relation index, const struct SiftColMetaPageData *meta, SiftDerivedPartFn visit, void *arg);
extern bool sift_am_oid_is_derived(Oid am);
extern bool sift_derived_predicate_ok(List *predicate, bool require_leakproof);
#define sift_derived_check ((void (*)(struct SiftCheck *ck, Oid indexoid)) sift_vtbl_f2_scope_host_pg[7])
extern Oid sift_derived_base_oid(Relation heap, Oid indexoid);
extern Oid sift_derived_plan_base_oid(Relation heap, Oid indexoid);
extern void sift_derived_status(struct StatusRow *row, Relation heap, Relation base, Relation index);
extern bool sift_maintenance_option(const char *name);
extern void sift_derived_alter_options(Relation heap, Relation index, bool rebind, bool tuning);
extern void sift_derived_set_options(Relation index, const List *cmds);
extern void sift_derived_localize_base(Relation index);
extern void sift_derived_partition_ddl(Node *stmt);
extern void sift_derived_sync_index_partitions(Oid oid);
extern void sift_derived_sync_parent_depend(Relation index);
extern List *sift_derived_drop_bases(Relation heap, List *drop, bool concurrent);
extern void sift_derived_renamed_base(Relation heap, Oid base);
extern bool sift_derived_capture_identity(Relation heap, Relation index, uint32 *base_schema_hash, uint32 *spec_hash);
extern void sift_derived_rekey(Relation heap, Relation index, uint32 old_base_schema_hash, uint32 old_spec_hash);
extern void sift_derived_check_base_alter(Relation heap, Relation base);
extern bool sift_derived_wants_restart(Relation index);
extern void sift_derived_request(Relation index);
extern void sift_derived_request_delayed(Relation index);
extern void sift_derived_request_for_base(Relation base);
extern void sift_derived_request_for_base_part(Relation base, SiftBaseChange change, uint64 dirty);
extern void sift_derived_queue_change(Relation base, SiftBaseChange change, SubTransactionId sub, uint64 rows, bool journal);
#define sift_derived_step ((SiftMaintStep (*)(Oid indexoid)) sift_vtbl_f2_scope_preagg_derived_maint_api[4])
extern void sift_derived_refresh_now(Relation heap, Relation index);
#define sift_derived_reclaim ((SiftMaintStep (*)(Relation index, const SiftMaintClaim *claim)) sift_vtbl_f2_scope_host_pg[18])
extern void sift_derived_maintain(Oid indexoid, struct MaintainResult *res);
#define PROGRESS_PARTICIPANTS 5
#define PROGRESS_CELLS 5
#define PROGRESS_BUFFERS(X) \
	X(shared_blks_hit) X(shared_blks_read) X(shared_blks_dirtied) X(shared_blks_written) \
	X(local_blks_hit) X(local_blks_read) X(local_blks_dirtied) X(local_blks_written) \
	X(temp_blks_read) X(temp_blks_written)
#define PROGRESS_WAL(X) X(wal_records) X(wal_fpi) X(wal_bytes)
typedef enum ProgressIO
{
#define X(name) IO_##name,
	PROGRESS_BUFFERS(X)
	PROGRESS_WAL(X)
#undef X
	IO_REQUESTS,
	IO_PAGES,
	IO_CACHE,
	IO_COUNT
} ProgressIO;
#define SIFT_CATMEMO_SYSCACHES_MAX 4
typedef struct SiftCatMemo
{
	SiftRing	ring;
	uint64		gen;
	int			caches[SIFT_CATMEMO_SYSCACHES_MAX];
	int			ncaches;
	bool		hooked;
	uint64		seen_inval;
	TransactionId seen_xid;
	SubTransactionId seen_sub;
	CommandId	seen_cid;
} SiftCatMemo;
#define SIFT_CATMEMO_SYSCACHES(...) \
	{.caches = {__VA_ARGS__}, .ncaches = lengthof(((int[]) {__VA_ARGS__}))}
static inline void
sift_catmemo_inval(Datum arg, int cacheid pg_attribute_unused(), uint32 hashvalue pg_attribute_unused())
{
	((SiftCatMemo *) DatumGetPointer(arg))->gen++;
}
static inline void
sift_catmemo_count_state(SiftCatMemo *memo)
{
	const TransactionId xid = GetTopTransactionIdIfAny();
	const bool	own = TransactionIdIsValid(xid);
	const SubTransactionId sub = own ? GetCurrentSubTransactionId() : InvalidSubTransactionId;
	const CommandId cid = own ? GetCurrentCommandId(false) : InvalidCommandId;
	if (memo->seen_inval == SharedInvalidMessageCounter && memo->seen_xid == xid && memo->seen_sub == sub && memo->seen_cid == cid)
		return;
	memo->gen++;
	memo->seen_inval = SharedInvalidMessageCounter;
	memo->seen_xid = xid;
	memo->seen_sub = sub;
	memo->seen_cid = cid;
}
static inline uint64
sift_catmemo_gen(SiftCatMemo *memo)
{
	if (!memo->hooked)
	{
		for (int i = 0; i < memo->ncaches; i++)
			sift_syscache_register(memo->caches[i], sift_catmemo_inval, PointerGetDatum(memo));
		memo->hooked = true;
	}
	if (memo->ncaches == 0)
		sift_catmemo_count_state(memo);
	return memo->gen + 1;
}
static inline uint64
sift_catmemo_begin(SiftCatMemo *memo)
{
	if (IsTransactionState())
		AcceptInvalidationMessages();
	return sift_catmemo_gen(memo);
}
static inline bool
sift_catmemo_valid(SiftCatMemo *memo, uint64 gen)
{
	return sift_catmemo_gen(memo) == gen;
}
#define SIFT_CATMEMO_SLOT(memo, n) SIFT_RING_SLOT_NAMED((memo).ring, (n), #memo)
typedef struct SiftParCommon
{
	Oid			heaprelid;		/* InvalidOid: the merge of the segments of the index (bm25/merge/ranges.c), whose workers open no table */
	Oid			indexrelid;		/* InvalidOid: the workers write into the table (the load of a sift_table, table/load/write.c) and open no index */
	bool		isconcurrent;
	LOCKMODE	heaplock;		/* NoLock: derive from isconcurrent; else maintenance-compatible lock mode */
	LOCKMODE	indexlock;		/* NoLock: derive from isconcurrent; else maintenance-compatible lock mode */
	SiftParPace pace;			/* populated in sift_par_launch_workers from leader's pacing context */
} SiftParCommon;
typedef struct SiftParLeader
{
	ParallelContext *pcxt;
	int			aux_workers;
	bool		paced;
	Snapshot	snapshot;
	void	   *shared;			/* shared_size bytes, for the build to initialize before sift_par_launch */
	void	   *parts;			/* parts_size bytes */
	WalUsage   *walusage;
	BufferUsage *bufferusage;
} SiftParLeader;
extern SiftParLeader *sift_par_enter(bool concurrent);
extern bool sift_par_setup(SiftParLeader *ldr, const char *worker, int nworkers, Size shared_size, Size parts_size, Snapshot snapshot);
extern PGDLLIMPORT int sift_test_par_workers;
extern int sift_par_launch_workers(SiftParLeader *ldr);
extern double sift_par_divisor(int nworkers);
#define sift_par_wait ((void (*)(SiftParLeader *ldr)) sift_vtbl_runtime_host_pg[92])
extern void sift_par_end(SiftParLeader *ldr);
typedef struct SiftParWorker
{
	shm_toc    *toc;
	void	   *shared;
	void	   *parts;
	Relation	heap;
	Relation	index;
	IndexInfo  *info;
	Snapshot	snapshot;
	LOCKMODE	heaplock;
	LOCKMODE	indexlock;
	bool		restored;
} SiftParWorker;
extern void sift_par_worker_begin(SiftParWorker *w, shm_toc *toc);
extern void sift_par_worker_end(SiftParWorker *w);
typedef struct SiftParBarrier
{
	Barrier		barrier;
	pg_atomic_uint32 joined;
	pg_atomic_uint32 aborted;
	ConditionVariable joined_cv;
} SiftParBarrier;
typedef struct SiftParMember SiftParMember;
extern bool sift_par_launch(SiftParLeader *ldr, const char *what, Relation index, int nworkers, SiftParMember *phase);
#define sift_par_barrier_init ((void (*)(SiftParBarrier *b)) sift_vtbl_runtime_crt_host[105])
#define sift_par_barrier_join ((void (*)(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt)) sift_vtbl_runtime_crt[38])
#define sift_par_barrier_await ((void (*)(SiftParMember *m, int nparticipants, uint32 wait_event)) sift_vtbl_runtime_host_pg[85])
#define sift_par_barrier_arrive ((bool (*)(SiftParMember *m, uint32 wait_event)) sift_vtbl_runtime_crt_host[104])
#define sift_par_barrier_lead ((void (*)(SiftParMember *m, uint32 wait_event)) sift_vtbl_runtime_host_pg[87])
#define sift_par_barrier_finish ((void (*)(SiftParMember *m)) sift_vtbl_runtime_host_pg[86])
#define sift_par_barrier_leave ((void (*)(SiftParMember *m)) sift_vtbl_runtime_host_pg[88])
#include "utils/snapshot.h"
#include "core/host.h"
#include "storage/spin.h"
#define SIFT_PAR_MAX_THREADS	256	/* the backend's thread and its helpers */
typedef void (*SiftParJobFn) (int worker, void *ctx);
typedef void (*SiftParStopFn) (void *ctx);
extern bool sift_par_pool_usable(void);
extern int	sift_par_pool_threads(void);
extern void sift_par_pool_start(int nthreads, SiftParJobFn fn, SiftParStopFn stop, void *ctx);
extern void sift_par_pool_wait(void);
#define sift_par_pool_drain ((void (*)(void)) sift_vtbl_runtime_host_pg[90])
#define sift_par_pool_busy ((bool (*)(void)) sift_vtbl_runtime_host_pg[89])
#ifdef SIFT_TESTING
#define sift_par_pool_live ((int (*)(void)) sift_vtbl_runtime_host_pg_testing[12])
#endif
typedef struct SiftMorsel
{
	uint32		part;
	uint32		first;			/* the first granule of the run, within the part */
	uint32		n;
	bool		stolen;			/* true when claimed from another participant's lane */
} SiftMorsel;
#define SIFT_MORSEL_LANES		32
typedef struct SiftMorselLane
{
	pg_atomic_uint32 cursor;	/* the next granule of the lane's share of the flat list */
	uint32		end;			/* one past its last */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMorselLane;
typedef struct SiftMorselQueue
{
	uint32		total;
	uint32		n_parts;
	uint32		n_participants;
	uint32		n_lanes;
	pg_atomic_uint32 active_mask;	/* bit l set = lane l may still have granules */
	pg_atomic_uint32 steal_hint;	/* lane index hint for O(1) work stealing */
	SiftMorselLane lanes[SIFT_MORSEL_LANES] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftAtomicBound topn_theta pg_attribute_aligned(2 * PG_CACHE_LINE_SIZE);
	uint32		part_start[FLEXIBLE_ARRAY_MEMBER];	/* n_parts + 1: the flat index of the first granule of each part, then the total */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftMorselQueue;
#define SIFT_PAR_SHM_ALIGN		(2 * PG_CACHE_LINE_SIZE)
StaticAssertDecl(_Alignof(SiftMorselQueue) == SIFT_PAR_SHM_ALIGN, "a queue is placed at the alignment of its type");
StaticAssertDecl(sizeof(SiftMorselLane) == PG_CACHE_LINE_SIZE && offsetof(SiftMorselQueue, lanes) == PG_CACHE_LINE_SIZE,
				 "every lane of the morsel queue is alone on its cache line");
#define sift_morsel_size ((Size (*)(uint32 n_parts)) sift_vtbl_runtime_host_pg[83])
#define sift_morsel_init ((void (*)(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, uint32 n_participants)) sift_vtbl_runtime_host_pg[81])
#define sift_morsel_init_weighted ((void (*)(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, const uint64 *work, uint32 n_participants)) sift_vtbl_runtime_host_pg[82])
#define sift_morsel_claim ((bool (*)(SiftMorselQueue *q, uint32 participant, SiftMorsel *m)) sift_vtbl_core_host[75])
typedef struct SiftParThreadArenas
{
	SiftArena	scratch;		/* one morsel's decode: rewound before each */
	SiftArena	state;			/* what phase 1 leaves for phase 2: the partition streams, the table of a thread, its K best */
	SiftArena	work;			/* phase 2: rewound after each partition */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParThreadArenas;
StaticAssertDecl(sizeof(SiftParThreadArenas) % PG_CACHE_LINE_SIZE == 0, "each thread's arenas own whole cache lines");
typedef struct SiftParArenas
{
	uint32		n;
	SiftParThreadArenas w[SIFT_PAR_MAX_THREADS];
} SiftParArenas;
#define sift_par_arenas_create ((SiftParArenas *(*)(MemoryContext cx, uint32 nthreads, size_t scratch_bytes, size_t state_bytes, size_t work_bytes)) sift_vtbl_runtime_host_pg[84])
typedef struct SiftParRange
{
	uint32		lo;
	uint32		hi;
} SiftParRange;
typedef enum SiftParMode
{
	SIFT_PAR_RANGE = 0,			/* the items [0, items) are split in guided morsels that every thread takes */
	SIFT_PAR_RING = 1			/* the leader makes the items one by one into a ring of ring_slots slots (SiftParOps.feed), every thread takes the ones that are made */
} SiftParMode;
#define SIFT_PAR_RING_MAX		(2 * SIFT_PAR_MAX_THREADS)
typedef struct SiftParCfg
{
	SiftParMode mode;
	uint32		nthreads;		/* 1: every phase runs on the leader, with no wakeup of the pool */
	uint32		items;			/* RANGE: the number of items */
	uint32		ring_slots;		/* RING: the slots, 1 .. SIFT_PAR_RING_MAX (0: twice the threads); item i is in slot i % ring_slots */
} SiftParCfg;
typedef struct SiftParOps
{
	bool		(*feed_slot) (void *ctx, uint32 item);
	void		(*release_slot) (void *ctx, uint32 item);
	bool		(*may_feed) (void *ctx);
	bool		release_emits;
	void		(*fallback_item) (void *ctx, uint32 item);
	bool		(*phase1) (void *ctx, int worker, uint32 lo, uint32 hi, SiftArena *scratch, uint32 *done, SiftErr *err);
	bool		(*prepare) (void *ctx, int worker, SiftErr *err);
	bool		(*seal) (void *ctx, uint32 *nparts, SiftErr *err);
	bool		(*phase2) (void *ctx, int worker, uint32 part, SiftArena *work, SiftErr *err);
	void		(*finish) (void *ctx);
	void		(*overflow_drain) (void *ctx, const SiftParRange *left, uint32 nleft);
} SiftParOps;
#define sift_par_run ((bool (*)(const SiftParCfg *cfg, const SiftParOps *ops, void *ctx, SiftParArenas *arenas, Relation rel)) sift_vtbl_runtime_host_pg[91])
struct SiftPartDesc;
struct SiftStrMemo;
typedef struct SiftPinWin SiftPinWin;
typedef struct SiftPinSlot SiftPinSlot;
typedef bool (*SiftPinPartOk) (void *arg, const struct SiftPartDesc *d);
extern bool sift_pin_win_feed(SiftPinWin *w, uint32 item, uint32 job);
extern void sift_pin_win_release(SiftPinWin *w, uint32 item);
#define sift_pin_win_end ((void (*)(SiftPinWin *w)) sift_vtbl_f2_storage_storage_root_scan[8])
#define sift_pin_slot_filter_a ((bool (*)(const SiftPinSlot *sl, SiftArena *a, SiftErr *err, struct SiftStrMemo *memo, uint64 *active, uint32 *nactive)) sift_vtbl_f2_storage_storage_root_scan[6])
#define SIFT_PAR_BUDGET_MIN_SLICE	((uint64) 64 * 1024)
typedef struct SiftParMemBudget
{
	uint64		total_budget;
	pg_atomic_uint32 active_workers;
	uint32		slots;
	pg_atomic_uint64 reserved_bytes;
	uint64		leader_bytes;
	uint64		slot_bytes;
	uint64		peak_reserved;
	uint32		generation;
	uint32		claimed;
	slock_t		lock;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParMemBudget;
StaticAssertDecl(sizeof(SiftParMemBudget) == PG_CACHE_LINE_SIZE,
				 "SiftParMemBudget occupies exactly one cache line");
static inline bool
sift_par_budget_init(SiftParMemBudget *b, uint64 total_budget, uint64 reserved_bytes)
{
	if (reserved_bytes > total_budget)
		return false;
	memset(b, 0, sizeof(*b));
	b->total_budget = total_budget;
	pg_atomic_init_u32(&b->active_workers, 0);
	pg_atomic_init_u64(&b->reserved_bytes, reserved_bytes);
	b->peak_reserved = reserved_bytes;
	SpinLockInit(&b->lock);
	return true;
}
static inline uint64
sift_par_budget_worker_limit(const SiftParMemBudget *b, uint32 slots, uint64 minimum)
{
	const uint64 reserved = pg_atomic_read_u64((pg_atomic_uint64 *) &b->reserved_bytes);
	const uint64 slice = slots > 0 ? (b->total_budget - reserved) / slots : 0;
	return slice >= minimum ? slice : 0;
}
#include "access/tupdesc.h"
#include "fmgr.h"
#include "storage/lockdefs.h"
#include "utils/timestamp.h"
#include "funcapi.h"
#include "storage/lock.h"
#include "nodes/parsenodes.h"
typedef enum SiftApiAm
{
	SIFT_API_BM25,
	SIFT_API_COL,
	SIFT_API_TABLE,
	SIFT_API_PROJ,
	SIFT_API_PREAGG,
	SIFT_API_SCOPE
} SiftApiAm;
typedef struct SiftApiRel
{
	Relation	rel;
	SiftApiAm	am;
	SiftMetaPeek peek;
	const struct SiftInspectOps *inspect;
} SiftApiRel;
extern SiftApiRel sift_api_open(Oid relid, LOCKMODE lock);
extern void sift_api_close(SiftApiRel *r, LOCKMODE lock);
extern const char *sift_api_am_name(SiftApiAm am);
static inline bool
sift_api_am_is_derived(SiftApiAm am)
{
	return am >= SIFT_API_PROJ && am <= SIFT_API_SCOPE;
}
extern bool sift_api_am_of(Relation rel, SiftApiAm *am);
extern bool sift_api_am_by_oid(Oid amoid, SiftApiAm *am);
extern void sift_api_check_desc(TupleDesc desc, const Oid *types, int nmin, int ncols);
#define sift_api_percent ((Datum (*)(uint64 part, uint64 whole)) sift_vtbl_runtime_host_pg[11])
extern Datum sift_api_ratio(uint64 num, uint64 den);
extern const char *sift_api_shrink_blocked_by(uint16 shrink_blocked);
typedef struct SiftApiSpace SiftApiSpace;
enum PartCol
{
	PC_PART_ID,
	PC_PART_GEN,
	PC_LEVEL,
	PC_KIND,
	PC_ROWS,
	PC_DEAD_ROWS,
	PC_BYTES,
	PC_GRANULES,
	PC_EXTENTS,
	PC_HAS_DV,
	PC_UNFROZEN,
	PC_MIN_XID,
	PC_MAX_XID,
	PC_PREAGG_BYTES,
	PC_NCOLS
};
typedef struct PartRow
{
	ReturnSetInfo *rsi;
	Datum		v[PC_NCOLS];
	bool		nulls[PC_NCOLS];
} PartRow;
static inline void
part_row_begin(PartRow *row, const char *kind)
{
	memset(row->v, 0, sizeof(row->v));
	memset(row->nulls, true, sizeof(row->nulls));
	row->nulls[PC_KIND] = false;
	row->v[PC_KIND] = CStringGetTextDatum(kind);
}
static inline void
part_row_set(PartRow *row, int col, Datum d)
{
	row->v[col] = d;
	row->nulls[col] = false;
}
static inline void
part_row_emit(PartRow *row)
{
	tuplestore_putvalues(row->rsi->setResult, row->rsi->setDesc, row->v, row->nulls);
}
enum StatusCol
{
	ST_RELATION,
	ST_TABLE_NAME,
	ST_AM,
	ST_FORMAT_MAJOR,
	ST_FORMAT_MINOR,
	ST_FORMAT_NOTE,
	ST_STATE,
	ST_QUARANTINED,
	ST_QUARANTINE_REASON,
	ST_LIVE_ROWS,
	ST_DEAD_ROWS,
	ST_DIRTY_ROWS,
	ST_DEAD_PCT,
	ST_SIZE_BYTES,
	ST_HEAP_BYTES,
	ST_B_PER_ROW,
	ST_COMPRESSION_RATIO,
	ST_UTIL_PCT,
	ST_DATA_BYTES,
	ST_META_BYTES,
	ST_SCOPE_BYTES,
	ST_SKIP_BYTES,
	ST_FREE_BYTES,
	ST_REUSABLE_BYTES,
	ST_SLACK_BYTES,
	ST_PARTITIONS,
	ST_L0_SLABS,
	ST_L0_PARTS,
	ST_L1_PARTS,
	ST_L2_PARTS,
	ST_HOT_PARTS,
	ST_COLD_PARTS,
	ST_GRANULES,
	ST_SCOPES,
	ST_VBLOCKS_LEFT,
	ST_MAINT_RUNNING,
	ST_MAINT_DUE,
	ST_MAINT_FAILURES,
	ST_LAST_MAINT_AT,
	ST_LAST_SHRINK_AT,
	ST_SHRINK_BLOCKED_BY,
	ST_SHM_MANIFEST_CACHED,
	ST_SHM_MANIFEST_BYTES,
	ST_SHM_HIT_PCT,
	ST_DIRTY_GRANULES,
	ST_STALE_SCOPES,
	ST_STRUCT_PENDING_BLOCKS,
	ST_NCOLS
};
typedef struct StatusRow
{
	Datum		v[ST_NCOLS];
	bool		nulls[ST_NCOLS];
	const char *derived_lag;
	bool		check_derived_lag;
} StatusRow;
static inline void
put(StatusRow *row, int col, Datum d)
{
	row->v[col] = d;
	row->nulls[col] = false;
}
static inline void
put_i64(StatusRow *row, int col, int64 x)
{
	put(row, col, Int64GetDatum(x));
}
static inline void
put_i32(StatusRow *row, int col, int32 x)
{
	put(row, col, Int32GetDatum(x));
}
static inline void
put_bool(StatusRow *row, int col, bool x)
{
	put(row, col, BoolGetDatum(x));
}
static inline void
put_text(StatusRow *row, int col, const char *s)
{
	put(row, col, CStringGetTextDatum(s));
}
static inline void
put_ts(StatusRow *row, int col, TimestampTz t)
{
	if (t != 0)
		put(row, col, TimestampTzGetDatum(t));
}
static inline void
put_percent(StatusRow *row, int col, int64 part, int64 whole)
{
	if (whole > 0)
		put(row, col, sift_api_percent((uint64) Max(part, 0), (uint64) whole));
}
typedef struct MaintainResult MaintainResult;
typedef struct SiftInspectOps
{
	void		(*space) (const SiftApiRel *r, SiftApiSpace *space);
	void		(*parts) (PartRow *row, Relation rel);
	void		(*status) (StatusRow *row, const SiftApiRel *r, const SiftApiSpace *space);
	void		(*maintain) (const SiftApiRel *r, MaintainResult *result, bool force);
	int64		(*progress_total) (Relation rel, bool promote);
	void		(*quarantine_mark) (Relation rel, bool already_flagged, int sqlerrcode, const char *reason);
	uint32		(*quarantine_flags) (Relation rel);
	bool		maintain_with_promote;
	bool		quarantine_on_write;
	bool		(*long_words) (Relation rel);
	bool		(*l0_backlog_due) (Relation rel);
	const char *format_note[SIFT_API_SCOPE + 1];
} SiftInspectOps;
extern const SiftInspectOps sift_directory_inspect_ops;
extern const SiftInspectOps sift_f1_table_inspect_ops;
extern const SiftInspectOps sift_f2_inspect_ops;
extern bool sift_inspect_lock_busy(const LOCKTAG *tag, LOCKMODE mode);
extern void sift_inspect_maintain_table_acl(Relation rel);
extern const SiftInspectOps *sift_meta_inspect_ops(SiftMetaPeek peek, bool table);
extern const SiftInspectOps *sift_meta_quarantine_ops(SiftMetaPeek peek);
struct SiftAnalyzerConfig;
extern PGDLLEXPORT Datum sift_handler(PG_FUNCTION_ARGS);
extern Datum sift_result_row(FunctionCallInfo fcinfo, Datum *values, bool *nulls);
extern PGDLLEXPORT Datum sift_match(PG_FUNCTION_ARGS);			/* (text, text) bool */
extern PGDLLEXPORT Datum sift_match_idx(PG_FUNCTION_ARGS);		/* (text, text, oid) bool */
extern PGDLLEXPORT Datum sift_match_support(PG_FUNCTION_ARGS);	/* (internal) internal */
extern PGDLLEXPORT Datum sift_matchsel(PG_FUNCTION_ARGS);		/* restrict estimator */
extern PGDLLEXPORT Datum sift_score(PG_FUNCTION_ARGS);			/* (tid) real, scan-projected */
extern PGDLLEXPORT Datum sift_max_score(PG_FUNCTION_ARGS);		/* (tid) real, scan-projected */
extern PGDLLEXPORT Datum sift_highlight(PG_FUNCTION_ARGS);		/* (text, text, text, text, regclass) text */
extern PGDLLEXPORT Datum sift_tokenize(PG_FUNCTION_ARGS);		/* SRF */
extern PGDLLEXPORT Datum sift_parse_query(PG_FUNCTION_ARGS);	/* (text, regclass) text */
extern PGDLLEXPORT Datum sift_field_query(PG_FUNCTION_ARGS);	/* (text, text, regclass) text */
extern PGDLLEXPORT Datum sift_promote(PG_FUNCTION_ARGS);		/* (regclass) int */
extern PGDLLEXPORT Datum sift_merge(PG_FUNCTION_ARGS);			/* (regclass) int */
extern PGDLLEXPORT Datum sift_segments(PG_FUNCTION_ARGS);		/* SRF */
extern PGDLLEXPORT Datum sift_segment_postings(PG_FUNCTION_ARGS);	/* SRF */
extern PGDLLEXPORT Datum sift_verify(PG_FUNCTION_ARGS);			/* (regclass, bool) void */
extern PGDLLEXPORT Datum sift_version(PG_FUNCTION_ARGS);		/* () text */
extern PGDLLEXPORT Datum sift_build_info(PG_FUNCTION_ARGS);	/* () setof (name text, value text) */
extern PGDLLEXPORT Datum sift_index_info(PG_FUNCTION_ARGS);		/* (regclass) record */
extern PGDLLEXPORT Datum sift_index_format(PG_FUNCTION_ARGS);	/* (regclass) record */
extern PGDLLEXPORT Datum sift_worker_state(PG_FUNCTION_ARGS);	/* (regclass) record */
extern Datum sift_worker_state_dir(PG_FUNCTION_ARGS);
extern Datum sift_worker_history_dir(PG_FUNCTION_ARGS);
extern PGDLLEXPORT Datum sift_progress_rows(PG_FUNCTION_ARGS);	/* () setof record: the maintenance jobs that run now (sift.progress) */
extern PGDLLEXPORT Datum sift_quarantine_rows(PG_FUNCTION_ARGS);	/* () setof record: the index files recorded as damaged in this database */
extern PGDLLEXPORT Datum sift_worker_history(PG_FUNCTION_ARGS);	/* (regclass) record: when the last step ended well, its job and time, the failures noted */
extern PGDLLEXPORT Datum sift_json_build_object(PG_FUNCTION_ARGS);	/* (VARIADIC "any") json */
extern void sift_json_build_object_swap(Query *q);	/* the calls of json_build_object in a query tree call sift.json_build_object */
extern PGDLLEXPORT Datum sift_facet_counts(PG_FUNCTION_ARGS);	/* SRF */
#endif /* SIFT_CORE_SCAN_TYPES_H */
