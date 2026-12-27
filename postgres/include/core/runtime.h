#ifndef SIFT_CORE_RUNTIME_H
#define SIFT_CORE_RUNTIME_H
extern void (*const sift_vtbl_core_host[])(void);
extern void (*const sift_vtbl_core_host_pg[])(void);
extern void (*const sift_vtbl_runtime_crt[])(void);
extern void (*const sift_vtbl_runtime_crt_host[])(void);
extern void (*const sift_vtbl_runtime_csys[])(void);
extern void (*const sift_vtbl_runtime_host_pg[])(void);
extern void (*const sift_vtbl_runtime_host_pg_testing[])(void);
extern void (*const sift_vtbl_runtime_maint[])(void);
#include "postgres.h"
#include "utils/backend_status.h"
#include "datatype/timestamp.h"
#include "storage/bufmgr.h"
#include "utils/timestamp.h"
struct SiftWriteTarget;
typedef enum SiftPacerTier
{
	SIFT_TIER_P0,
	SIFT_TIER_P1,
	SIFT_TIER_P2,
	SIFT_TIER_P3,
	SIFT_TIERS
} SiftPacerTier;
typedef enum SiftPacerMode
{
	SIFT_PACE_FULL,
	SIFT_PACE_MODERATE,
	SIFT_PACE_THROTTLED,
	SIFT_PACE_DEFERRED
} SiftPacerMode;
typedef struct SiftPaceLoad
{
	uint32		active_oltp;	/* client backends that run a statement now */
	uint32		cpu_slots;		/* CPU capacity allowing for a maintenance worker: the occupancy for throttling */
	uint64		lat_ewma_us;	/* fast average of the duration of a scan */
	uint64		lat_base_us;	/* slow average */
	uint32		lock_yields;	/* locks a step gave way for since the last look */
} SiftPaceLoad;
typedef struct SiftPaceDecision
{
	SiftPacerMode mode;
	int			share_pm;		/* how far into its regime the load is, 0..1000 */
} SiftPaceDecision;
#define sift_pacer_decide ((SiftPaceDecision (*)(const SiftPaceLoad *load)) sift_vtbl_core_host[76])
#define sift_pacer_delay_ms ((int (*)(const SiftPaceDecision *d, SiftPacerTier tier, int base_delay_ms)) sift_vtbl_core_host[77])
extern uint32 sift_pacer_fg_ops;
static inline bool
sift_pacer_fg_sample_begin(TimestampTz *t0)
{
	if ((++sift_pacer_fg_ops & 15U) != 0)
		return false;
	*t0 = GetCurrentTimestamp();
	return true;
}
extern void sift_pacer_record_foreground(int64 usecs);
extern void sift_pacer_note_rel_write(Oid rel, uint64 bytes);
extern void sift_pacer_note_starved(SiftPacerTier tier, Oid db, TimestampTz now);
extern void sift_pacer_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now);
#define sift_pacer_should_yield ((bool (*)(SiftPacerTier tier, Oid db, TimestampTz now)) sift_vtbl_runtime_maint[23])
extern bool sift_pacer_cold_ready(Oid db, SiftPacerTier tier, Oid rel);
extern void sift_wt_pace_worker(struct SiftWriteTarget *wt);
typedef struct SiftBackendActivity
{
	BackendType type;
	bool running;
	Oid db;
	int pid;
	TimestampTz activity_at;
} SiftBackendActivity;
typedef struct SiftPacerSnapshot
{
	uint32		active_oltp;
	SiftPacerMode mode;
	int			delay_ms;
} SiftPacerSnapshot;
#define sift_pacer_snapshot ((void (*)(SiftPacerSnapshot *out)) sift_vtbl_runtime_maint[24])
extern PGDLLIMPORT BufferAccessStrategy sift_maint_ring;
extern void sift_maint_ring_open(void);
#ifdef SIFT_TESTING
#define sift_pacer_test_state ((void (*)(uint64 *ewma_us, uint64 *base_us)) sift_vtbl_runtime_host_pg_testing[11])
#define sift_pacer_test_note_foreground ((void (*)(int64 usecs)) sift_vtbl_runtime_host_pg_testing[9])
#define sift_pacer_test_reset ((void (*)(void)) sift_vtbl_runtime_host_pg_testing[10])
#endif
#include "core/host.h"
#include "access/transam.h"
#include "access/xact.h"
#include "storage/procarray.h"
#include "utils/snapmgr.h"
#include "utils/rel.h"
#include "utils/relcache.h"
#include "core/sift.h"
#include "postgres.h"
#include "catalog/index.h"
#include "catalog/pg_class.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "core/cachebudget.h"
#include "datatype/timestamp.h"
#include "utils/memutils.h"
#define SIFT_XID_CACHE_SIZE		64
static inline FullTransactionId
sift_xid_fxid_at(FullTransactionId next, TransactionId xid)
{
	TransactionId next_xid = XidFromFullTransactionId(next);
	if (!TransactionIdIsNormal(xid))
		return FullTransactionIdFromEpochAndXid(0, FrozenTransactionId);
	if (TransactionIdPrecedesOrEquals(xid, next_xid))
		return FullTransactionIdFromAllowableAt(next, xid);
	return FullTransactionIdFromEpochAndXid(EpochFromFullTransactionId(next) + (xid < next_xid), xid);
}
typedef enum SiftXidStatus
{
	SIFT_XSTAT_EMPTY = 0,
	SIFT_XSTAT_COMMITTED,			/* committed before the snapshot: its rows are there for it */
	SIFT_XSTAT_NOT_SEEN,			/* running, or committed after the snapshot: its rows are not there for it */
	SIFT_XSTAT_ABORTED,
	SIFT_XSTAT_SELF,				/* the transaction itself or one of its subtransactions: the command decides */
	SIFT_XSTAT_RUNNING
} SiftXidStatus;
static inline SiftXidStatus
sift_xid_mvcc_status(TransactionId xid, Snapshot snap, bool has_own_xid)
{
	if (has_own_xid && TransactionIdIsCurrentTransactionId(xid))
		return SIFT_XSTAT_SELF;
	if (XidInMVCCSnapshot(xid, snap))
		return SIFT_XSTAT_NOT_SEEN;
	return TransactionIdDidCommit(xid) ? SIFT_XSTAT_COMMITTED : SIFT_XSTAT_ABORTED;
}
static inline bool
sift_xid_mvcc_visible(SiftXidStatus status, CommandId cid, Snapshot snap)
{
	return status == SIFT_XSTAT_COMMITTED || (status == SIFT_XSTAT_SELF && cid < snap->curcid);
}
static inline bool
sift_xid_self_visible(TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid) || TransactionIdDidCommit(xid);
}
static inline SiftXidStatus
sift_xid_foreign_status(TransactionId xid)
{
	if (TransactionIdIsInProgress(xid))
		return SIFT_XSTAT_RUNNING;
	return TransactionIdDidCommit(xid) ? SIFT_XSTAT_COMMITTED : SIFT_XSTAT_ABORTED;
}
static inline SiftXidStatus
sift_xid_dirty_status(TransactionId xid)
{
	return TransactionIdIsCurrentTransactionId(xid) ? SIFT_XSTAT_SELF : sift_xid_foreign_status(xid);
}
static inline bool
sift_xid_nonmvcc_sees(Snapshot snap, TransactionId xid, bool insert)
{
	SiftXidStatus status;
	switch (snap->snapshot_type)
	{
		case SNAPSHOT_SELF:
			return sift_xid_self_visible(xid);
		case SNAPSHOT_ANY:
			return insert && (TransactionIdDidCommit(xid) || sift_xid_dirty_status(xid) != SIFT_XSTAT_ABORTED);
		case SNAPSHOT_DIRTY:
			status = sift_xid_dirty_status(xid);
			if (status != SIFT_XSTAT_RUNNING)
				return status != SIFT_XSTAT_ABORTED;
			*(insert ? &snap->xmin : &snap->xmax) = xid;
			return insert;
		case SNAPSHOT_NON_VACUUMABLE:
			if (insert)
				return TransactionIdIsCurrentTransactionId(xid) || TransactionIdIsInProgress(xid) || TransactionIdDidCommit(xid);
			return TransactionIdDidCommit(xid) && sift_vis_removable_xid(snap->vistest, xid);
		default:
			return TransactionIdIsInProgress(xid) ? insert : TransactionIdDidCommit(xid);
	}
}
typedef struct SiftXidSlot
{
	TransactionId xid;			/* InvalidTransactionId: free */
	uint8		status;
} SiftXidSlot;
typedef struct SiftXidCache
{
	Snapshot	snap;
	bool		is_mvcc;
	bool		has_own_xid;	/* the transaction has an xid: only then can an id be its own */
	TransactionId last_xid;		/* the id asked last: a run of rows of one transaction is one comparison */
	uint8		last_status;
	SiftXidSlot slots[SIFT_XID_CACHE_SIZE];
} SiftXidCache;
#define sift_xid_cache_init ((void (*)(SiftXidCache *c, Snapshot snap)) sift_vtbl_runtime_host_pg[124])
extern SiftXidStatus sift_xid_cache_status(SiftXidCache *c, TransactionId xid);
typedef enum SiftHorizonStatus
{
	SIFT_H_EMPTY = 0,
	SIFT_H_COMMITTED_OLD,		/* committed, and before the horizon: no snapshot can tell it from a frozen row */
	SIFT_H_COMMITTED_NEW,		/* committed, not before the horizon */
	SIFT_H_RUNNING,
	SIFT_H_ABORTED
} SiftHorizonStatus;
typedef struct SiftXidHorizonCache
{
	FullTransactionId next;		/* the next transaction id, read once: the epoch of every id asked and the end of what a pass can meet */
	FullTransactionId horizon;
	SiftXidSlot slots[SIFT_XID_CACHE_SIZE];
} SiftXidHorizonCache;
#define sift_xid_horizon_init ((void (*)(SiftXidHorizonCache *c, FullTransactionId horizon)) sift_vtbl_runtime_crt[64])
#define sift_xid_horizon_status ((SiftHorizonStatus (*)(SiftXidHorizonCache *c, TransactionId xid)) sift_vtbl_runtime_host_pg[125])
typedef struct SiftMetaPageData SiftMetaPageData;
typedef struct SiftMetaReads SiftMetaReads;
extern void sift_cwbuf_decoded_note(Relation index, uint64 gen, uint64 rows);
extern uint64 sift_cwbuf_decoded(Relation index, const SiftMetaPageData *meta, uint64 gen);
extern uint64 sift_col_marks_paid(Relation index, const SiftMetaPageData *meta, uint64 loggen);
extern void sift_scans_note(Relation index, const SiftMetaPageData *meta);
extern uint64 sift_scans_paid(Relation index, const SiftMetaPageData *meta);
extern void sift_reads_flush(Relation index, bool (*wbuf_met) (Relation), bool (*marks_met) (Relation), SiftMetaReads *scans);
#ifdef SIFT_TESTING
typedef struct SiftPreaggReadStats
{
	uint64		source_traversals;
	uint64		gran_reads;
	uint64		payload_cache_hits;
	uint64		cell_allocs;
	uint64		cell_borrows;
	uint64		fold_scratch_allocs;
	uint64		whole_part_folds;
	uint64		lookup_qual_parses;
	uint64		lookup_qual_hits;
	uint64		stored_opens;
	uint64		stored_reuses;
	uint64		shared_pass_hits;
	uint64		shared_dim_hits;
	uint64		shared_dist_hits;
	uint64		shared_comp_hits;
	uint64		cell_pass_evals;
	uint64		worker_reduced_cells;
	uint64		worker_reduced_groups;
	uint64		spine_probe_hits;
	uint64		spine_probe_misses;
	uint64		rank_sort_skips;
	uint64		soa_cells_decoded;
	uint64		rollup_priced;
	uint64		rollup_priced_pages;
} SiftPreaggReadStats;
extern SiftPreaggReadStats sift_preagg_read_stats;
#define SIFT_PREAGG_RSTAT(field) (sift_preagg_read_stats.field++)
#else
#define SIFT_PREAGG_RSTAT(field) ((void) 0)
#endif
#ifdef SIFT_TESTING
extern uint64 sift_foreign_probes;
#define SIFT_NOTE_FOREIGN_PROBE() (sift_foreign_probes++)
#else
#define SIFT_NOTE_FOREIGN_PROBE() ((void) 0)
#endif
typedef enum SiftCatalogState
{
	SIFT_CATALOG_UNKNOWN,
	SIFT_CATALOG_ABSENT,
	SIFT_CATALOG_PRESENT
} SiftCatalogState;
extern SiftCatalogState sift_catalog_state;
static inline bool
sift_db_has_extension(void)
{
	if (sift_catalog_state == SIFT_CATALOG_UNKNOWN)
		(void) sift_catalog();
	return sift_catalog_state == SIFT_CATALOG_PRESENT;
}
static inline Oid
sift_relid_relam(Oid relid)
{
	Relation	rel = RelationIdGetRelation(relid);
	Oid			relam;
	if (!RelationIsValid(rel))
		return InvalidOid;
	relam = rel->rd_rel->relam;
	RelationClose(rel);
	return relam;
}
static inline bool
sift_relid_is_sift_table(Oid relid)
{
	const Oid	tbl_am = sift_catalog()->tbl_am;
	return tbl_am != InvalidOid && sift_relid_relam(relid) == tbl_am;
}
static inline void
sift_rel_missing(Oid relid)
{
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_TABLE), errmsg("relation with OID %u does not exist", relid)));
}
static inline Oid
sift_rel_must_exist(Oid relid)
{
	if (!SearchSysCacheExists1(RELOID, ObjectIdGetDatum(relid)))
		sift_rel_missing(relid);
	return relid;
}
static inline void
sift_rel_reject_partitioned(Relation rel)
{
	if (rel->rd_rel->relkind == RELKIND_PARTITIONED_TABLE)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a partitioned table, which holds no parts", RelationGetRelationName(rel)),
						errhint("Run it on the partitions of \"%s\".", RelationGetRelationName(rel))));
}
static inline Relation
sift_relation_get(Oid relid)
{
	Relation	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		sift_rel_missing(relid);
	return rel;
}
static inline char *
sift_func_name(Oid funcid)
{
	char	   *name = get_func_name(funcid);
	if (name == NULL)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("function with OID %u does not exist", funcid)));
	return name;
}
static inline char *
sift_rel_name(Oid relid)
{
	char	   *name = get_rel_name(relid);
	if (name == NULL)
		sift_rel_missing(relid);
	return name;
}
static inline char *
sift_namespace_name(Oid nspid)
{
	char	   *name = get_namespace_name(nspid);
	if (name == NULL)
		ereport(ERROR, (errcode(ERRCODE_UNDEFINED_SCHEMA), errmsg("schema with OID %u does not exist", nspid)));
	return name;
}
#define SIFT_APIPE_MAX_OPS		64
#define SIFT_APIPE_EXPLORE_GRAN	64		/* a conjunct is run first, one at a time */
typedef enum SiftPredStage
{
	SPSTAGE_SKIP_INDEX = 0,		/* the metadata of a granule: it prunes the granule, before any row */
	SPSTAGE_COMPRESSED = 1,		/* a filter on the compressed chunk */
	SPSTAGE_SIP_VEC = 2,		/* the probe of a join filter on a batch */
	SPSTAGE_VEXPR = 3,			/* a compiled expression */
	SPSTAGE_FALLBACK = 4		/* the server's evaluation: a residual, a lookup */
} SiftPredStage;
typedef struct SiftAdaptOp
{
	uint16		op_idx;			/* the caller's index of the conjunct */
	int16		col;			/* the column it reads first, -1 for several */
	SiftPredStage stage;
	uint8		barrier_group;	/* 0 raises no error; the higher groups may, and run after the lower */
	bool		disabled;		/* out of the order until enabled again */
	bool		seen;
	double		ewma_pass;		/* in [0, 1] */
	double		ewma_cpu_ns;	/* for an input row */
	double		ewma_io_bytes;	/* for an input row */
	double		rank;
	uint64		rows_in;
	uint64		rows_out;
	uint64		early_exits;	/* the granules or batches it left with no row */
} SiftAdaptOp;
typedef struct SiftAdaptivePipeline
{
	uint16		n_ops;
	uint16		n_active;		/* the conjuncts in next[] */
	uint16		order[SIFT_APIPE_MAX_OPS];	/* the committed order: every conjunct */
	uint16		next[SIFT_APIPE_MAX_OPS];	/* the order of the next granule: the committed one without the disabled, and the explored one first */
	SiftAdaptOp ops[SIFT_APIPE_MAX_OPS];
	double		gran_survival;	/* the share of the granules opened that kept a row */
	uint32		granules_seen;
	uint32		next_explore_at;
	uint16		explore_cursor;
	uint32		reorders;
	bool		io_cold;		/* the reads miss the cache: a byte is worth more than a nanosecond */
} SiftAdaptivePipeline;
#define sift_apipe_init ((void (*)(SiftAdaptivePipeline * p)) sift_vtbl_core_host_pg[3])
#define sift_apipe_add ((uint16 (*)(SiftAdaptivePipeline * p, uint16 op_idx, int16 col, SiftPredStage stage, uint8 barrier_group)) sift_vtbl_core_host_pg[0])
#define sift_apipe_start ((void (*)(SiftAdaptivePipeline * p)) sift_vtbl_core_host_pg[6])
#define sift_apipe_record ((void (*)(SiftAdaptivePipeline * p, uint16 slot, uint32 rows_in, uint32 rows_out, double cpu_ns, double io_bytes)) sift_vtbl_core_host_pg[5])
#define sift_apipe_granule_done ((void (*)(SiftAdaptivePipeline * p, bool survived)) sift_vtbl_core_host_pg[2])
#define sift_apipe_order ((const uint16 *(*)(const SiftAdaptivePipeline * p, uint16 *n)) sift_vtbl_core_host_pg[4])
#define sift_apipe_dense ((bool (*)(const SiftAdaptivePipeline * p)) sift_vtbl_core_host_pg[1])
typedef struct SiftPinLru
{
	dlist_head	eligible;
	dlist_head	held;
} SiftPinLru;
static inline void
sift_lru_add(SiftPinLru *q, dlist_node *node, bool held)
{
	dlist_push_tail(held ? &q->held : &q->eligible, node);
}
static inline void
sift_lru_move(SiftPinLru *q, dlist_node *node, bool held)
{
	dlist_delete(node);
	sift_lru_add(q, node, held);
}
typedef struct SiftLruHold
{
	SiftPinLru *queue;
	dlist_node	node;
	uint64		tick;
	uint32		refs;
} SiftLruHold;
static inline void
sift_lru_hold(SiftLruHold *h)
{
	if (h->refs++ == 0)
		sift_lru_move(h->queue, &h->node, true);
}
static inline void
sift_lru_release(SiftLruHold *h)
{
	Assert(h->refs > 0);
	if (--h->refs == 0)
	{
		h->tick = sift_cache_tick();
		sift_lru_move(h->queue, &h->node, false);
	}
}
typedef struct SiftCacheLruNode
{
	dlist_node	lru;
	uint64		used;			/* sift_cache_tick() of its last use */
} SiftCacheLruNode;
typedef struct SiftCacheLru
{
	const char *name;			/* the context, "sift cache ..." */
	const char *htab_name;		/* hash table context name; NULL reuses name */
	Size		keysize;
	Size		entrysize;
	Size		node_off;		/* where the SiftCacheLruNode of an entry is */
	void		(*drop) (void *entry);	/* frees what an entry owns; NULL: nothing */
	bool		hold_in_xact;
	const SiftCacheKind *kind;
	MemoryContext cx;
	HTAB	   *htab;
	dlist_head	lru;			/* least recently used first */
} SiftCacheLru;
#define SIFT_CACHE_LRU(cname, key_t, entry_t, cnode, cdrop, ckind) \
	{.name = (cname), .keysize = sizeof(key_t), .entrysize = sizeof(entry_t), \
	 .node_off = offsetof(entry_t, cnode), .drop = (cdrop), .kind = (ckind)}
extern void *sift_cache_lru_find(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_touch(SiftCacheLru *c, void *entry);
extern MemoryContext sift_cache_lru_context(SiftCacheLru *c);
extern void *sift_cache_lru_enter(SiftCacheLru *c, const void *key);
extern void sift_cache_lru_remove(SiftCacheLru *c, void *entry);
extern uint64 sift_cache_lru_oldest(void *ctx);
extern bool sift_cache_lru_evict(void *ctx);
extern void sift_cache_lru_clear(void *ctx);
#define SIFT_CACHE_LRU_KIND(kind_name, lru_ptr) {(kind_name), sift_cache_lru_oldest, sift_cache_lru_evict, sift_cache_lru_clear, NULL, NULL, (lru_ptr)}
typedef enum SiftWorkerKind
{
	SIFT_WK_BM25_MAINT,
	SIFT_WK_BM25_READ_PROMOTE,
	SIFT_WK_COL_MAINT,
	SIFT_WK_COL_READ_PROMOTE,
	SIFT_WK_COL_TRACK,
	SIFT_WK_COL_ROLLUP,
	SIFT_WK_COL_ORPHANS,
	SIFT_WK_TBL_MAINT,
	SIFT_WK_TBL_SETTLE,
	SIFT_WK_QUARANTINE,
	SIFT_WK_N
} SiftWorkerKind;
typedef enum SiftJob
{
	SIFT_JOB_NONE,
	SIFT_JOB_PROMOTE,
	SIFT_JOB_MERGE,
	SIFT_JOB_REWRITE,
	SIFT_JOB_VACUUM,
	SIFT_JOB_TRACK,
	SIFT_JOB_ROLLUP,
	SIFT_JOB_ORPHANS,
	SIFT_JOB_TABLE,
	SIFT_JOB_QUARANTINE,
	SIFT_NJOBS
} SiftJob;
extern const char *sift_job_name(int job);
extern char *sift_worker_subject(Relation index);
extern char *sift_worker_subject_db(void);
typedef void (*SiftWorkerMain) (Datum main_arg);
extern PGDLLEXPORT void sift_worker_main(Datum main_arg);
extern bool sift_worker_register(SiftWorkerKind kind, const char *subject, Datum main_arg);
extern Oid	sift_maint_worker_connect(Datum main_arg, ErrorContextCallback *errctx);
extern Relation sift_try_open_index(Oid indexoid, LOCKMODE lock);
extern Relation sift_try_open_index_under(Oid indexoid, LOCKMODE table_lock, LOCKMODE index_lock);
extern bool sift_maint_register_worker_oid(Oid indexoid, SiftWorkerKind kind, const char *subject);
#define sift_worker_legacy_active ((int (*)(void)) sift_vtbl_runtime_crt[59])
#ifdef SIFT_TESTING
#define sift_worker_test_hold ((int (*)(int n)) sift_vtbl_runtime_host_pg_testing[21])
#endif
extern bool sift_worker_paced(void);
#define sift_worker_queue_tier ((void (*)(SiftPacerTier tier)) sift_vtbl_runtime_crt[62])
#ifdef SIFT_TESTING
#define sift_worker_queue_leave ((void (*)(void)) sift_vtbl_runtime_host_pg_testing[20])
#endif
extern bool sift_worker_in_queue(void);
extern void sift_worker_nap(long ms);
extern void sift_worker_ok(Relation index, SiftJob job, TimestampTz start);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_worker_lease_ms;
#endif
#define SIFT_TS_MIN_VALID INT64CONST(-211813488000000000)
#define SIFT_TS_END_VALID INT64CONST(9223371331200000000)
#define SIFT_DATEBIN_MINUTE INT64CONST(60000000)
#define SIFT_DATEBIN_HOUR INT64CONST(3600000000)
#define SIFT_DATEBIN_DAY INT64CONST(86400000000)
#define SIFT_DATEBIN_MONTH (-1)
#define SIFT_DATEBIN_WEEK (-2)
#define SIFT_DATEBIN_QUARTER (-3)
#define SIFT_DATEBIN_YEAR (-4)
static inline int64
sift_pag_floor_div(int64 a, int64 b)
{
	int64		q = a / b;
	return (a % b != 0 && ((a < 0) != (b < 0))) ? q - 1 : q;
}
static inline int32
sift_pag_date_month(int32 day)
{
	int64		z = (int64) day + 10957 + 719468;
	int64		era = sift_pag_floor_div(z, 146097);
	int64		doe = z - era * 146097;
	int64		yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
	int64		doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	int64		mp = (5 * doy + 2) / 153;
	int			m = (int) (mp < 10 ? mp + 3 : mp - 9);
	int64		y = yoe + era * 400 + (m <= 2);
	return (int32) ((y - 2000) * 12 + (m - 1));
}
static inline int32
sift_pag_month_first_day(int32 month_id)
{
	int64		fm = sift_pag_floor_div(month_id, 12);
	int64		y = 2000 + fm;
	int			m = (int) (month_id - fm * 12) + 1;
	int64		era,
				yoe,
				doy,
				doe;
	y -= m <= 2;
	era = sift_pag_floor_div(y, 400);
	yoe = y - era * 400;
	doy = (153 * (m > 2 ? m - 3 : m + 9) + 2) / 5;
	doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
	return (int32) (era * 146097 + doe - 719468 - 10957);
}
static inline bool
sift_ts_finite(int64 t)
{
	return t != INT64_MIN && t != INT64_MAX;
}
#define SIFT_U64SET_STACK	64
#define SIFT_U64SET_MAX_SLOTS	(sizeof(Size) >= 8 ? ((uint64) 1 << 40) : ((uint64) 1 << 26))
#define SIFT_U64SET_MAX_KEYS	(SIFT_U64SET_MAX_SLOTS / 2)
typedef struct SiftU64Set
{
	uint64	   *key;
	uint64	   *used;			/* a bit for each slot: a key may be any value, 0 included */
	uint64		mask;
	uint64		n;
	MemoryContext cxt;
	uint64		stack_key[2 * SIFT_U64SET_STACK];
	uint64		stack_used[2 * SIFT_U64SET_STACK / 64];
} SiftU64Set;
StaticAssertDecl(SIFT_U64SET_MAX_SLOTS <= SIZE_MAX / sizeof(uint64), "a u64set table fits in Size");
static inline uint64
sift_u64set_slot(const SiftU64Set *s, uint64 k)
{
	uint64		h = k * UINT64CONST(0x9E3779B97F4A7C15);
	return (h ^ (h >> 32)) & s->mask;
}
static inline void
sift_u64set_alloc(SiftU64Set *s, uint64 cap)
{
	SIFT_INVARIANT(cap <= SIFT_U64SET_MAX_SLOTS, "sift: a set of ids holds at most " UINT64_FORMAT " keys, which its callers bound", SIFT_U64SET_MAX_KEYS);
	s->mask = cap - 1;
	if (cap == 2 * SIFT_U64SET_STACK)
	{
		s->key = s->stack_key;
		s->used = s->stack_used;
	}
	else
	{
		/* check-memory: allow table of keys bounded by caller */
		s->key = MemoryContextAllocHuge(s->cxt, (Size) cap * sizeof(uint64));
		/* check-memory: allow table of keys bounded by caller */
		s->used = MemoryContextAllocHuge(s->cxt, (Size) (cap / 64) * sizeof(uint64));
	}
	memset(s->used, 0, (Size) (cap / 64) * sizeof(uint64));
}
static inline void
sift_u64set_init(SiftU64Set *s, uint64 n)
{
	uint64		cap = 2 * SIFT_U64SET_STACK;
	while (cap < SIFT_U64SET_MAX_SLOTS && cap / 2 < n)
		cap *= 2;
	s->n = 0;
	s->cxt = CurrentMemoryContext;
	sift_u64set_alloc(s, cap);
}
static inline uint64
sift_u64set_probe(const SiftU64Set *s, uint64 k, bool *found)
{
	uint64		p = sift_u64set_slot(s, k);
	for (; (s->used[p / 64] >> (p % 64)) & 1; p = (p + 1) & s->mask)
		if (s->key[p] == k)
		{
			*found = true;
			return p;
		}
	*found = false;
	return p;
}
static inline void
sift_u64set_put(SiftU64Set *s, uint64 p, uint64 k)
{
	s->used[p / 64] |= UINT64CONST(1) << (p % 64);
	s->key[p] = k;
	s->n++;
}
static inline void
sift_u64set_free(SiftU64Set *s)
{
	if (s->key != s->stack_key)
	{
		pfree(s->key);
		pfree(s->used);
	}
}
static inline void
sift_u64set_grow(SiftU64Set *s)
{
	SiftU64Set	old = *s;
	uint64		cap = s->mask + 1;
	bool		found;
	if (old.key == s->stack_key)
	{
		old.key = old.stack_key;
		old.used = old.stack_used;
	}
	s->n = 0;
	sift_u64set_alloc(s, cap * 2);
	for (uint64 p = 0; p < cap; p++)
		if ((old.used[p / 64] >> (p % 64)) & 1)
			sift_u64set_put(s, sift_u64set_probe(s, old.key[p], &found), old.key[p]);
	sift_u64set_free(&old);
}
static inline bool
sift_u64set_add(SiftU64Set *s, uint64 k)
{
	bool		found;
	uint64		p = sift_u64set_probe(s, k, &found);
	if (found)
		return false;
	if (2 * (s->n + 1) > s->mask + 1)
	{
		sift_u64set_grow(s);
		p = sift_u64set_probe(s, k, &found);
	}
	sift_u64set_put(s, p, k);
	return true;
}
static inline bool
sift_u64set_has(const SiftU64Set *s, uint64 k)
{
	bool		found;
	(void) sift_u64set_probe(s, k, &found);
	return found;
}
#include "postgres.h"
#include "storage/dsm.h"
#include "storage/lwlock.h"
#include "core/compat.h"
#include "access/xlog.h"
#include "miscadmin.h"
#include "utils/dsa.h"
#include "utils/memutils.h"
#include "port/atomics.h"
#include "storage/block.h"
#include "storage/relfilelocator.h"
#include "core/host.h"
typedef void (*SiftDsmInit) (SIFT_DSM_INIT_ARGS);
extern int	sift_tranche_shared(const char *name);
extern void *sift_dsm_try(const char *name, Size size, SiftDsmInit init);
extern void *sift_dsm_try_warm(const char *name, Size size, SiftDsmInit init, bool area);
#define sift_dsm_why ((const char *(*)(void)) sift_vtbl_runtime_host_pg[29])
#define sift_dsm_join ((void * (*)(const char *name, Size size, SiftDsmInit init)) sift_vtbl_runtime_csys[3])
extern void *sift_dsm_find(const char *name, Size *size);
#define SIFT_DSM_CODE_ID_BYTES 16
#define sift_dsm_code_id ((const char *(*)(void)) sift_vtbl_runtime_host_pg[28])
extern const char *sift_library_build(void);
#define SIFT_DSM_NAME_LEN	40
extern bool sift_shm_first(const char *name, const char *reason);
#define sift_dsm_attach ((void * (*)(const char *name, Size size, SiftDsmInit init, bool *failed, const char *what, const char *guc, bool test_fail)) sift_vtbl_runtime_csys[0])
#ifdef SIFT_TESTING
extern PGDLLIMPORT char *sift_test_dsm_fail;
extern char sift_dsm_test_build[SIFT_DSM_CODE_ID_BYTES];
#define sift_dsm_test_magic ((uint32 (*)(uint32 magic)) sift_vtbl_runtime_host_pg_testing[4])
#define sift_dsm_test_leak_user ((void (*)(void)) sift_vtbl_runtime_host_pg_testing[3])
#define sift_dsm_test_register ((void (*)(const char *name, Size size, SiftDsmInit init)) sift_vtbl_runtime_host_pg_testing[5])
#define sift_dsm_entry ((bool (*)(int i, bool others_only, const char **name, const char **build, uint64 *size, dsm_handle *handle, uint32 *users)) sift_vtbl_runtime_csys[1])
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
		*cx = sift_shm_create_context(ctx_name);
		MemoryContextSwitchTo(*cx);
		if (shared->handle != DSA_HANDLE_INVALID)
			a = dsa_attach(shared->handle);
		else
		{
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
#define sift_shm_manifest_invalidate ((void (*)(const RelFileLocator *locator)) sift_vtbl_runtime_host_pg[116])
#ifdef SIFT_TESTING
#define sift_shm_manifest_test_postwal_fault ((void (*)(void)) sift_vtbl_runtime_host_pg_testing[15])
#endif
#define SIFT_LEASE_SLOTS			4096
#define SIFT_LEASE_PAGES			32
typedef enum SiftLeaseKind
{
	SIFT_LEASE_GEN,
	SIFT_LEASE_VBLOCK
} SiftLeaseKind;
typedef uint64 (*SiftLeaseGrow) (void *arg, uint64 want, uint64 *got);
extern uint64 sift_lease_take(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 min, SiftLeaseGrow grow, void *arg, uint64 *got);
extern bool sift_lease_take_try(SiftLeaseKind kind, const RelFileLocator *loc, uint64 n, uint64 *first);
extern bool sift_lease_page_take(const RelFileLocator *loc, BlockNumber *blks, int n);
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
#define sift_shm_registry ((Table * (*)(void)) sift_vtbl_runtime_crt_host[68])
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
#define sift_struct_epoch_enter ((bool (*)(Relation rel)) sift_vtbl_runtime_host_pg[119])
extern bool sift_struct_epoch_hold(Relation rel, MemoryContext owner);
#define sift_struct_epoch_leave ((void (*)(Relation rel)) sift_vtbl_runtime_host_pg[120])
#define sift_struct_epoch_floor ((uint64 (*)(Relation rel)) sift_vtbl_runtime_crt_host[69])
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
extern void sift_shm_dhash_ctrl_init(SiftShmDHashCtrl *ctrl, int tranche, uint32 key_size, uint32 val_size);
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
#endif /* SIFT_CORE_RUNTIME_H */
