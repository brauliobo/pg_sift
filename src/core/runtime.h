#ifndef SIFT_CORE_RUNTIME_H
#define SIFT_CORE_RUNTIME_H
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
#include "core/maint/pacer.h"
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
			/* Committed writers need no ProcArrayLock. */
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
extern void sift_xid_cache_init(SiftXidCache *c, Snapshot snap);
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
extern void sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon);
extern SiftHorizonStatus sift_xid_horizon_status(SiftXidHorizonCache *c, TransactionId xid);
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
/*
 * The access method of a relation, InvalidOid for none, from its relcache entry: no lock and no catalog read, and the entry of a relation that the running command made (an index it builds)
 * is there before its catalog row is visible to a syscache.
 */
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
extern void sift_apipe_init(SiftAdaptivePipeline * p);
extern uint16 sift_apipe_add(SiftAdaptivePipeline * p, uint16 op_idx, int16 col, SiftPredStage stage, uint8 barrier_group);
extern void sift_apipe_start(SiftAdaptivePipeline * p);
extern void sift_apipe_record(SiftAdaptivePipeline * p, uint16 slot, uint32 rows_in, uint32 rows_out, double cpu_ns, double io_bytes);
extern void sift_apipe_granule_done(SiftAdaptivePipeline * p, bool survived);
extern const uint16 *sift_apipe_order(const SiftAdaptivePipeline * p, uint16 *n);
extern bool sift_apipe_dense(const SiftAdaptivePipeline * p);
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
/* The same with the table in table_lock and the index in index_lock (a VACUUM's ShareUpdateExclusiveLock on the table, a reader's lock on the index) */
extern Relation sift_try_open_index_under(Oid indexoid, LOCKMODE table_lock, LOCKMODE index_lock);
extern bool sift_maint_register_worker_oid(Oid indexoid, SiftWorkerKind kind, const char *subject);
extern int sift_worker_legacy_active(void);
#ifdef SIFT_TESTING
extern int sift_worker_test_hold(int n);
#endif
extern bool sift_worker_paced(void);
extern void sift_worker_queue_tier(SiftPacerTier tier);
#ifdef SIFT_TESTING
extern void sift_worker_queue_leave(void);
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
		/* check-memory: allow a table of twice the keys one pass holds, which the callers bound (ids of one directory or partition, a share of work_mem) */
		s->key = MemoryContextAllocHuge(s->cxt, (Size) cap * sizeof(uint64));
		/* check-memory: allow bitmask of used slots for the key table above */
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
#endif	/* SIFT_CORE_RUNTIME_H */
