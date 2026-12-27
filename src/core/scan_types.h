#ifndef SIFT_CORE_SCAN_TYPES_H
#define SIFT_CORE_SCAN_TYPES_H
#include "postgres.h"
#include "storage/itemptr.h"
#include "core/maint/sched.h"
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
#include "core/maint/maint.h"
typedef enum SiftCellKind
{
	SIFT_CELL_INT = 1,
	SIFT_CELL_STR = 2,
	SIFT_CELL_F8 = 3
} SiftCellKind;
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
typedef void *(*SiftParCdViewRead) (void *arg, uint32 off, MemoryContext mcxt);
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
typedef struct SiftUnitZone
{
	int64		min;
	int64		max;
	uint32		rows;
	uint32		nnull;
	uint32		loose;
	int64		lmin;
	int64		lmax;
	bool		exact;
	bool		vals;
} SiftUnitZone;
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
extern void sift_derived_check(struct SiftCheck *ck, Oid indexoid);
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
extern SiftMaintStep sift_derived_step(Oid indexoid);
extern void sift_derived_refresh_now(Relation heap, Relation index);
extern SiftMaintStep sift_derived_reclaim(Relation index, const SiftMaintClaim *claim);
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
typedef enum ProgressState
{
	PROGRESS_STARTING,
	PROGRESS_RUNNING,
	PROGRESS_WAITING,
	PROGRESS_SPILLING,
	PROGRESS_COMPLETE,
	PROGRESS_FAILED
} ProgressState;
typedef enum ProgressLoss
{
	PROGRESS_OK,
	PROGRESS_SATURATED,
	PROGRESS_UNAVAILABLE,
	PROGRESS_TRUNCATED,
	PROGRESS_OVERFLOW,
	PROGRESS_MISSING,
	PROGRESS_PARTIAL
} ProgressLoss;
typedef struct ProgressSample
{
	int			pid;
	ProgressState state;
	uint64		seq;
	TimestampTz updated;
	uint64		done;
	uint64		bytes;
	uint64		mem_bytes;
	uint64		mem_budget;
	uint64		spills;
	uint64		io[IO_COUNT];
	uint64		value[PROGRESS_CELLS];
	uint64		peak[PROGRESS_CELLS];
	uint64		reserved[PROGRESS_CELLS];
	uint8		measured;
	uint8		grants;
	ProgressLoss loss;
	uint32		wait_event;
} ProgressSample;
typedef struct ProgressRow
{
	SiftProgressHandle handle;
	uint64		parent;
	uint64		seq;
	uint64		phase_seq;
	uint64		pass;
	uint64		prior_bytes;
	Oid			db;
	Oid			role;
	Oid			session;
	Oid			rel;
	Oid			heap;
	Oid			file;
	int			leader;
	int			proc;
	TimestampTz leader_start;
	TimestampTz started;
	int			planned;
	int			launched;
	SiftJob		job;
	SiftPhaseId phase;
	char		label[16];
	char		subphase[20];
	bool		refresh_recorded;
	bool		inputs_recorded;
	bool		step_more;
	SiftBoundValue goal;
	SiftResourceId ids[PROGRESS_CELLS];
	int			ncells;
	SiftBoundValue bounds[PROGRESS_CELLS];
	uint64		prior_temp;
	uint64		prior_spills;
	uint64		copied;
	uint64		carried;
	uint64		inputs_published;
	uint64		inputs_remaining;
	uint32		candidate_granules;
	uint32		decoded_granules;
	uint64		candidate_bytes;
	uint64		decoded_bytes;
	uint64		unique_written_bytes;
	Oid			am;
	uint16		rebuild_reasons;
	uint16		defer_reasons;
	ProgressSample participants[PROGRESS_PARTICIPANTS];
} ProgressRow;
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
extern void sift_par_wait(SiftParLeader *ldr);
extern void sift_par_end(SiftParLeader *ldr);
/* A worker: the shared state and parts of the build, its relations and snapshot, opened and closed as the leader locked them */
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
typedef struct SiftParMember
{
	SiftParBarrier *b;
	ParallelContext *pcxt;		/* the leader's: an abort raises the error of the participant that stopped; NULL in a worker */
	bool		joined;
	struct SiftParMember *next;
} SiftParMember;
extern bool sift_par_launch(SiftParLeader *ldr, const char *what, Relation index, int nworkers, SiftParMember *phase);
extern void sift_par_barrier_init(SiftParBarrier *b);
extern void sift_par_barrier_join(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt);
extern void sift_par_barrier_await(SiftParMember *m, int nparticipants, uint32 wait_event);
extern bool sift_par_barrier_arrive(SiftParMember *m, uint32 wait_event);
extern void sift_par_barrier_lead(SiftParMember *m, uint32 wait_event);
extern void sift_par_barrier_finish(SiftParMember *m);
extern void sift_par_barrier_leave(SiftParMember *m);
#endif	/* SIFT_CORE_SCAN_TYPES_H */
