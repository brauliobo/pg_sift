#ifndef SIFT_F2_H
#define SIFT_F2_H
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_storage_storage_l0_ops[])(void);
extern void (*const sift_vtbl_f2_storage_storage_root_rel[])(void);
typedef struct SiftUncommittedGuard SiftUncommittedGuard;
#include "core/host.h"
#include "utils/snapshot.h"
#include "col/f2/del/pend.h"
#include "col/f2/preagg/v2.h"
#include "core/span.h"
#include "access/xact.h"
#include "nodes/bitmapset.h"
#include "access/transam.h"
#include "storage/itemptr.h"
#include "utils/rel.h"
#include "core/sift.h"
#include "core/pg.h"
#include "storage/block.h"
#include "storage/relfilelocator.h"
#define SIFT_L0_SLAB_ADAPT_MAX_PAGES 4096		/* 32 MB adaptive async headroom */
#define SIFT_L0_SLAB_FLUSH_ROWS	4096
typedef struct SiftL0SlabPageData
{
	uint32		magic;
	uint16		flags;
	uint16		nbatches;		/* inline batches of the page; 0 for a SIFT_L0_SLAB_HEAPREF or SIFT_L0_SLAB_SHARD_DIR page */
	uint32		crc32c;
	union
	{
		BlockNumber next_blk;	/* a forward chain: the newer page */
		BlockNumber prev_blk;	/* SIFT_L0_SLAB_REV: the older page */
	};
	uint16		page_rows;		/* the rows of this page */
	uint16		chain_pages;	/* the pages of the chain at the time the page was written (a reverse chain only) */
	uint32		chain_rows;		/* the rows of the chain at the time the page was written (a reverse chain only) */
	FullTransactionId min_xid;
	FullTransactionId max_xid;
} SiftL0SlabPageData;
StaticAssertDecl(sizeof(SiftL0SlabPageData) == 40, "SiftL0SlabPageData must be 40 bytes");
typedef struct SiftL0BatchHeader
{
	uint16		nrows;
	uint16		flags;
	uint32		bytes;			/* the record, header included, a multiple of 8 */
	uint32		xmin;
	uint32		cmin;
	uint8		key_lo[SIFT_BOUND_BYTES];	/* the least and the greatest key of its rows: a flushed part's range is the union */
	uint8		key_hi[SIFT_BOUND_BYTES];
} SiftL0BatchHeader;
StaticAssertDecl(sizeof(SiftL0BatchHeader) == 96, "SiftL0BatchHeader must be 96 bytes");
#define sift_l0_slab_rows ((uint64 (*)(Relation rel, uint64 part_id, BlockNumber head)) sift_vtbl_f2_storage_host_pg[241])
extern SiftChainStamp sift_l0_slab_stamp(Relation rel, uint64 part_id, BlockNumber head);
#define sift_l0_slab_read ((bool (*)(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages)) sift_vtbl_f2_storage_host_pg[239])
#define sift_l0_slab_read_cols ((bool (*)(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, const bool *want_cols)) sift_vtbl_f2_storage_host_pg[240])
#define sift_l0_slab_flush ((bool (*)(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec)) sift_vtbl_f2_storage_storage_l0_ops[1])
typedef struct SiftStagePart SiftStagePart;
typedef struct SiftStageTidSlot SiftStageTidSlot;
typedef struct SiftStageDel SiftStageDel;
typedef enum SiftStageEvent
{
	SIFT_STAGE_PRESSURE,
	SIFT_STAGE_FLUSH,
	SIFT_STAGE_FLUSH_AT_END,	/* the transaction is about to commit or prepare */
	SIFT_STAGE_SUB_ABORT,
	SIFT_STAGE_SUB_COMMIT,
	SIFT_STAGE_FREE
} SiftStageEvent;
typedef struct SiftStageBy
{
	TransactionId xid;
	CommandId	cid;
	SubTransactionId sub;
	bool		provisional;
	bool		unchanged;
	const SiftL0Bounds *row_bounds;
} SiftStageBy;
static inline SiftStageBy
sift_stage_by(TransactionId xid, CommandId cid)
{
	return (SiftStageBy) {.xid = xid,.cid = cid,.sub = GetCurrentSubTransactionId()};
}
struct SiftTxnStage;
struct SiftCdRemapCache;
typedef void (*SiftStageHostEvent) (Relation rel, struct SiftTxnStage *st, SiftStageEvent ev, SubTransactionId sub, SubTransactionId parent);
typedef bool (*SiftStageHostHolds) (const void *host_stage, uint64 lo, uint64 hi);
typedef enum SiftStageRowSource
{
	SIFT_STAGE_VALUES,
	SIFT_STAGE_HEAP_VALUES,
	SIFT_STAGE_HEAP_REFS
} SiftStageRowSource;
typedef struct SiftTxnStage
{
	MemoryContext cx;			/* what the stage holds, a child of the transaction's context that goes with the stage */
	Oid			relid;
	RelFileLocator locator;
	SiftPartSpec spec;
	SiftManifestRoute routing;
	struct SiftUpdateQueue *updates;
	SiftStagePart *parts;
	int			nparts;
	int			cap_parts;
	uint32	   *part_htab;		/* the part_id of a buffer to its place in parts, plus one (open addressing) */
	uint32		part_htab_mask;
	uint64		mem_bytes;		/* the memory of the row buffers of all parts */
	uint64		total_rows;		/* the rows of all of them (not those dropped) */
	uint32		ndropped;		/* the dropped rows of all of them */
	uint64		tid_min;		/* the least and the greatest address of those rows (UINT64_MAX and 0 when there are none) */
	uint64		tid_max;
	SiftStageTidSlot *tid_htab;	/* every staged row by address, built by the first look for one and kept as rows come and go; not valid after a flush, a rollback to a savepoint or a re-route until built again */
	uint32		tid_htab_mask;
	uint32		tid_htab_used;	/* live and gone slots */
	uint32		tid_htab_live;
	bool		tid_htab_valid;
	SiftStageDel *dels;
	int			ndels;
	int			capdels;
	uint32	   *del_htab;		/* the address of a delete to its place in dels, plus one (open addressing); NULL before the first delete */
	uint32		del_htab_cap;
	bool		dels_disordered;	/* a delete of dels follows one of a later subtransaction (a column delta replayed partition by partition): the end of a subtransaction reads them all */
	struct SiftCdRemapCache *cd_cache;	/* a sift_col index: the address changes of the column delta chain of each partition the transaction updated rows of, kept for its next updates (col/f2/col_delta/srv.c) */
	void	   *host_stage;		/* what the host of the relation stages besides rows and deletes (a table: its column delta records), NULL for none */
	SiftStageHostEvent host_event;	/* the host's answer to the events above, set with host_stage */
	SiftStageHostHolds host_holds_in;	/* whether a record the host staged is for a row of the addresses lo..hi, which a read of them must see written; NULL: any pending record may be */
	uint32		bulk_rows;		/* a bulk insert (sift_stage_set_bulk): the rows at which the buffer of a partition is written; 0: the stage flushes at work_mem */
	uint64		bulk_budget;	/* the bytes the buffers of all partitions may hold */
	uint32		host_pending;	/* the records the host staged that the next read of the relation must see written */
	uint64		host_mem;		/* the bytes the host staged, as it last told them (sift_stage_host_staged) */
	SiftStageRowSource row_source;
	SubTransactionId sub_max;	/* no row or delete of the stage is of a later subtransaction: one that ends after it started changes none of them */
} SiftTxnStage;
extern void sift_part_spec_stamp(SiftPartSpec *spec);
extern SiftTxnStage *sift_stage_get(Relation rel, const SiftPartSpec *spec);
extern void sift_stage_delete(SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by);
extern uint64 *sift_stage_dead(Relation rel, Snapshot snap, int *n);
extern void sift_stage_flush(Relation rel);
#ifdef SIFT_TESTING
extern uint64 sift_stage_flushes;
extern uint64 sift_stage_sub_scans;		/* the stages whose rows and deletes the end of a subtransaction read */
#endif
extern uint64 sift_stage_epoch(void);
extern uint64 sift_stage_rows(Relation rel);
extern bool sift_stage_has_pending(Relation rel);
typedef struct SiftL0HeapRef
{
	ItemPointerData ctid;
	uint16		flags;			/* SIFT_L0_HREF_*, bits 2..15 zero, never changed after the write */
	TransactionId xmin;			/* the inserter: the top transaction at the end of the transaction, the subtransaction when written inside it */
} SiftL0HeapRef;
StaticAssertDecl(sizeof(SiftL0HeapRef) == 12, "SiftL0HeapRef must be 12 bytes");
StaticAssertDecl(offsetof(SiftL0HeapRef, xmin) == 8, "SiftL0HeapRef.xmin is 4-byte aligned");
#define SIFT_L0_HEAPREF_CAP			((SIFT_PAGE_PAYLOAD - sizeof(SiftL0SlabPageData)) / sizeof(SiftL0HeapRef))
#define SIFT_L0_HEAPREF_MAX_PAGES	16		/* 16 pages of 676 rows: soft page cap for batch appends and async flush trigger */
#define SIFT_L0_HEAPREF_HARD_PAGES	64		/* hard back-pressure page ceiling for cold OLTP href chains before inline flush */
#define SIFT_L0_HEAPREF_HARD_ROWS	(8 * SIFT_L0_SLAB_FLUSH_ROWS)	/* 32768 rows: hard back-pressure row ceiling for cold OLTP href chains */
StaticAssertDecl(SIFT_L0_HEAPREF_CAP == 676, "a page holds 676 references");
StaticAssertDecl(SIFT_L0_HEAPREF_CAP * sizeof(SiftL0HeapRef) == SIFT_PAGE_PAYLOAD - sizeof(SiftL0SlabPageData), "no byte is left over");
StaticAssertDecl(SIFT_L0_HEAPREF_MAX_PAGES * SIFT_L0_HEAPREF_CAP >= SIFT_L0_SLAB_FLUSH_ROWS, "the chain holds the rows at which it is flushed");
StaticAssertDecl(SIFT_L0_HEAPREF_HARD_PAGES * SIFT_L0_HEAPREF_CAP >= SIFT_L0_HEAPREF_HARD_ROWS, "the hard page ceiling holds the hard row ceiling");
StaticAssertDecl(SIFT_L0_HEAPREF_HARD_PAGES <= SIFT_L0_SLAB_ADAPT_MAX_PAGES, "the hard page ceiling fits in the chain reader limit");
#define sift_cdi_restore_updates ((void (*)(Relation index, SiftTxnStage *st)) sift_vtbl_f2_storage_host_pg[3])
extern void sift_stage_del_stream(SiftTxnStage *st, Snapshot snap, void (*emit) (void *, uint64 *, int), void *arg);
#define SIFT_L0_GC_SLOTS			SIFT_COMB_MAX_SLOTS
#define SIFT_L0_GC_MAX_BYTES		3584
#define SIFT_L0_GC_MAX_BATCH		16
#define SIFT_L0_GC_MAX_SHARDS		8
#define SIFT_L0_GC_SHARD_MASK		UINT16_C(0x00FF)
typedef SiftPendDelRec SiftL0GcDel;
typedef struct SiftL0GcSlotHdr
{
	SiftCombHdr hdr;
	uint32		slab_bytes;		/* the pre-encoded batch record at payload[0] */
	uint16		ndels;			/* SiftL0GcDel[] at payload[slab_bytes], 0..SIFT_L0_GC_MAX_DELS */
	uint16		shard_id;
	RelFileLocator locator;
	uint64		part_id;
	BlockNumber expect_slab_blk;	/* the anchor (directory or single slab) the writer routed to */
	BlockNumber expect_pd_blk;
} SiftL0GcSlotHdr;
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0GcSlot
{
	SiftL0GcSlotHdr h;
	char		pad_hdr[PG_CACHE_LINE_SIZE - sizeof(SiftL0GcSlotHdr)];
	uint8		payload[4096 - PG_CACHE_LINE_SIZE];
} SiftL0GcSlot;
StaticAssertDecl(sizeof(SiftL0GcSlotHdr) <= PG_CACHE_LINE_SIZE, "SiftL0GcSlot header must fit one cache line");
StaticAssertDecl(sizeof(SiftL0GcSlot) == 4096, "SiftL0GcSlot must be exactly 4 KB");
StaticAssertDecl(offsetof(SiftL0GcSlot, payload) == PG_CACHE_LINE_SIZE, "the payload starts on the second cache line");
StaticAssertDecl(SIFT_L0_GC_MAX_BYTES + 0 <= 4096 - PG_CACHE_LINE_SIZE, "a request must fit the payload");
StaticAssertDecl(SIFT_L0_GC_MAX_BATCH <= SIFT_COMB_BATCH_MAX, "a batch cannot exceed the pool");
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0GroupCommit
{
	SiftCombPool pool;
	SiftL0GcSlot slots[SIFT_L0_GC_SLOTS];
} SiftL0GroupCommit;
StaticAssertDecl(sizeof(SiftPartStripe) == PG_CACHE_LINE_SIZE, "SiftPartStripe must occupy exactly one 128 B cache line");
StaticAssertDecl(sizeof(SiftL0GroupCommit) == sizeof(SiftCombPool) + SIFT_L0_GC_SLOTS * 4096, "SiftL0GroupCommit is the lines of the pool and 1 MB of slots");
typedef void (*SiftL0GcApplyFn) (void *ctx, SiftL0GcSlot *const *items, uint32 n);
#define sift_l0_gc_init ((void (*)(SiftL0GroupCommit *gc)) sift_vtbl_f2_storage_host_pg[237])
#include "col/granule/granule.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/runtime.h"
#define SIFT_DV_ARRAY_MAX		512
#define SIFT_DV_FLAG_DELTA_TAIL	(UINT16_C(1) << 3)	/* the vector has chunks past its base: h->pad is the length of the base (col/f2/del/delvec_delta.h) */
typedef struct SiftDvHeaderData
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		crc32c;			/* over the stream from byte 12 */
	uint32		ngranules;
	uint64		part_gen;
	uint64		dv_gen;
	FullTransactionId xid_min;
	FullTransactionId xid_max;
	uint64		ndead_total;
	uint32		ndirty_granules;
	uint32		stream_len;		/* the bytes of the whole vector */
	uint32		nextents;		/* 1: the vector is one extent */
	uint32		pad;
} SiftDvHeaderData;
StaticAssertDecl(sizeof(SiftDvHeaderData) == 72, "SiftDvHeaderData must be 72 bytes");
typedef struct SiftDvCoverage
{
	uint32		nwords;
	uint32		bitmap_crc;
	uint32		entries_off;
	uint32		coverage_flags;
} SiftDvCoverage;
StaticAssertDecl(sizeof(SiftDvCoverage) == 16, "SiftDvCoverage must be 16 bytes");
typedef struct SiftDvGranuleEntry
{
	uint32		granule_id;
	uint16		kind;
	uint16		ndead;
	uint32		payload_off;
	uint32		xmax_off;		/* the (xmax, cmax) of each dead row in row order (of the granule once with SIFT_DVG_SINGLE_XMAX), or 0 */
	FullTransactionId xid_max;
} SiftDvGranuleEntry;
StaticAssertDecl(sizeof(SiftDvGranuleEntry) == 24, "SiftDvGranuleEntry must be 24 bytes");
typedef struct SiftDvXmaxEntry
{
	TransactionId xmax;
	CommandId	cmax;
} SiftDvXmaxEntry;
StaticAssertDecl(sizeof(SiftDvXmaxEntry) == 8, "SiftDvXmaxEntry must be 8 bytes");
typedef struct SiftDvGran
{
	uint32		granule_id;
	uint16		granule_rows;
	int			ndead;
	uint16	   *rows;
	SiftDvXmaxEntry *xmax;		/* parallel to rows */
	FullTransactionId xid_max;	/* the greatest deleter it keeps (invalid when it keeps none) */
} SiftDvGran;
typedef struct SiftDv SiftDv;
#define SIFT_DV_MASK_WORDS		(SIFT_GRANULE_ROWS / 64)
#define sift_dv_mask64 ((uint16 (*)(const SiftDvGran *g, Snapshot snap, uint64 *words128)) sift_vtbl_f2_storage_host_pg[56])
extern uint16 sift_dv_visible_rows(const SiftDvGran *g, Snapshot snap, uint16 *out, uint16 max);
#define sift_dv_conflict_out ((void (*)(const SiftDvGran *g, Relation rel, Snapshot snap)) sift_vtbl_f2_storage_host_pg[53])
extern SiftDv *sift_dv_read(Relation rel, const SiftPartDesc *desc, uint32 part_id, const uint16 *granule_rows);
typedef struct SiftDvMask SiftDvMask;
#ifndef SIFT_HREF_STANDALONE
struct SiftPartDesc;
#endif
#ifdef SIFT_TESTING
extern uint64 sift_test_dv_v2_neg_hits;
extern uint64 sift_test_dv_full_loads;
#endif
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_col_del_fold_gate;	/* sift.test_col_del_fold_gate */
#define SIFT_DEL_FOLD_GATE() sift_test_hold(sift_test_col_del_fold_gate)
#else
#define SIFT_DEL_FOLD_GATE() ((void) 0)
#endif
typedef struct SiftDvDeltaChunkHdr
{
	uint16		magic;			/* SIFT_DV_DELTA_MAGIC */
	uint16		granule_id;
	uint16		nmarks;			/* 1..SIFT_DV_DELTA_MAX_MARKS, the row numbers that follow: uint16 row[nmarks], ascending, padded to 4 bytes */
	uint16		chunk_flags;
	TransactionId xmax;			/* the one deleter of every row of the chunk */
	CommandId	cmax;
} SiftDvDeltaChunkHdr;
StaticAssertDecl(sizeof(SiftDvDeltaChunkHdr) == 16, "SiftDvDeltaChunkHdr must be 16 bytes");
typedef struct SiftDvDeltaChunkHdr32
{
	uint16		magic;			/* SIFT_DV_DELTA_MAGIC32 */
	uint16		nmarks;			/* 1..SIFT_DV_DELTA_MAX_MARKS, the row numbers that follow: uint16 row[nmarks], ascending, padded to 4 bytes */
	uint32		granule_id;
	uint16		chunk_flags;
	uint16		pad;
	TransactionId xmax;			/* the one deleter of every row of the chunk */
	CommandId	cmax;
} SiftDvDeltaChunkHdr32;
StaticAssertDecl(sizeof(SiftDvDeltaChunkHdr32) == 20, "SiftDvDeltaChunkHdr32 must be 20 bytes");
typedef struct SiftDvOps
{
	void	   *ctx;
	bool		(*committed) (void *ctx, TransactionId xmax);	/* committed, whatever the snapshot */
	FullTransactionId (*fxid) (void *ctx, TransactionId xmax);	/* the full id of a deleter */
} SiftDvOps;
extern char *sift_dvd_serialize(const SiftDv *dv, const SiftDvOps *ops, uint32 *len);
#define sift_dvd_serialize_packed ((char *(*)(const SiftDv *dv, const SiftGranuleDesc *dir, const SiftDvOps *ops, uint64 *len)) sift_vtbl_f2_storage_host_pg[71])
extern SiftDv *sift_dvd_deserialize_packed(const char *bytes, uint64 len, uint64 nrows, uint32 grow, const SiftGranuleDesc *dir, const SiftDvOps *ops, const char **why);
typedef struct SiftDvBuilder SiftDvBuilder;
#define sift_dvb_new ((SiftDvBuilder *(*)(const SiftDvOps *ops, uint32 ngranules, uint64 part_gen, uint64 dv_gen)) sift_vtbl_f2_storage_host_pg[66])
#define sift_dvb_gran ((void (*)(SiftDvBuilder *b, const SiftDvGran *g)) sift_vtbl_f2_storage_host_pg[65])
#define sift_dvb_finish ((char *(*)(SiftDvBuilder *b, uint32 *len)) sift_vtbl_f2_storage_host_pg[64])
#define sift_dvd_deserialize ((SiftDv *(*)(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why)) sift_vtbl_f2_storage_host_pg[68])
#define sift_dvd_base_crc ((uint32 (*)(const char *bytes, uint32 base_len)) sift_vtbl_f2_storage_host_pg[67])
#ifndef SIFT_HREF_STANDALONE
typedef struct SiftDvHorizon
{
	SiftXidHorizonCache hc;
	SiftDvOps	ops;
} SiftDvHorizon;
extern void sift_dvd_horizon_open(SiftDvHorizon *h);
typedef struct SiftDvAppend SiftDvAppend;
#ifdef SIFT_TESTING
extern uint64 sift_test_dv_appended;
#endif
typedef struct SiftDvStream SiftDvStream;
typedef struct SiftDvQPage
{
	BlockNumber blk;
	const char *bytes;
	uint32		n;
	uint64		gen;
	uint32		part_id;
} SiftDvQPage;
#define sift_dv_write_streams_body ((void (*)(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *g, void (*write_fn) (Relation, const SiftDvQPage *, int))) sift_vtbl_f2_storage_host_pg[63])
extern void sift_dv_write_streams(Relation rel, uint32 part_id, const SiftDvStream *streams, SiftPartDesc **descs, int n, SiftUncommittedGuard *guard);
#define sift_dv_extents ((int (*)(Relation rel, const SiftPartDesc *d, SiftExtent **out)) sift_vtbl_f2_storage_host_pg[55])
extern uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk);
#define sift_dv_stream_untailed ((bool (*)(Relation rel, BlockNumber dv_blk, uint32 *len)) sift_vtbl_f2_storage_host_pg[61])
extern uint64 sift_dv_part_ndead(Relation rel, const SiftPartDesc *d);
extern uint32 sift_dv_refresh_desc(Relation rel, SiftPartDesc *d);
extern uint32 sift_dv_dirty_granules(Relation rel, const SiftPartDesc *d, const uint16 *granule_rows, uint32 ngranules, uint64 *dirty_bits);
#endif							/* !SIFT_HREF_STANDALONE */
#include "col/f2/portable.h"
#include "core/cachebudget.h"
typedef enum SiftEpochKind
{
	SIFT_EPOCH_NONE = 0,
	SIFT_EPOCH_DAY,
	SIFT_EPOCH_WEEK,
	SIFT_EPOCH_MONTH,
	SIFT_EPOCH_QUARTER,
	SIFT_EPOCH_YEAR
} SiftEpochKind;
typedef struct SiftCompactCut
{
	int			slot;
	int64		at;
	bool		tier;
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	int64		time_unit;
} SiftCompactCut;
#define SIFT_COMPACT_HOT_CUT(hot_cut) \
	((SiftCompactCut) {.slot = 0, .at = (hot_cut), .tier = true, .epoch_kind = SIFT_EPOCH_NONE, .epoch_mult = 1, .time_unit = 0})
#define SIFT_EPOCH_NULL		PG_INT64_MIN
#define SIFT_EPOCH_NEG_INF	(PG_INT64_MIN + 1)
#define SIFT_EPOCH_POS_INF	PG_INT64_MAX
#define sift_epoch_parse ((const char *(*)(const char *spec, SiftEpochKind *kind, uint32 *mult)) sift_vtbl_f2_storage_host_pg[94])
extern int64 sift_epoch_of(const SiftCompactCut *cut, int64 val);
extern int64 sift_epoch_of_row(const SiftCompactCut *cut, const SiftPartSpec *spec, const SiftRowBuf *rb, int r);
struct SiftZone;
#define sift_epoch_of_granule ((int64 (*)(const SiftCompactCut *cut, const struct SiftZone *z, uint16 nrows, bool *ok)) sift_vtbl_f2_storage_host_pg[92])
#define sift_epoch_of_part ((bool (*)(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold, int64 *epoch_out)) sift_vtbl_f2_storage_host_pg[93])
#define sift_epoch_part_aged ((bool (*)(const SiftPartDesc *p, const SiftCompactCut *cut, bool bounds_hold)) sift_vtbl_f2_storage_host_pg[95])
#define sift_epoch_bounds_hold ((bool (*)(const SiftCompactCut *cut, uint16 dirty_time)) sift_vtbl_f2_storage_host_pg[91])
extern uint32 sift_epoch_part_flag(const SiftCompactCut *cut, int64 epoch_id);
typedef struct SiftEpochSink SiftEpochSink;
typedef SiftRowBuf *(*SiftEpochNewRbFn)(void *ctx, const SiftPartSpec *spec);
#define sift_epoch_sink_init ((void (*)(SiftEpochSink *es, MemoryContext cx, uint64 slack)) sift_vtbl_f2_storage_host_pg[96])
#define sift_epoch_split_rb ((bool (*)(const SiftCompactCut *cut, const SiftPartSpec *spec, SiftRowBuf *src, SiftEpochSink *es, SiftEpochNewRbFn new_rb, void *rb_ctx, int64 *single_ep)) sift_vtbl_f2_storage_host_pg[97])
typedef struct SiftHybEpochInfo SiftHybEpochInfo;
typedef struct SiftHybEpochs
{
	SiftHybEpochInfo *items;
	int			nbuckets;
	int			cap;
	int		   *ht;
	int			ht_cap;
} SiftHybEpochs;
#define sift_hyb_epochs_init ((void (*)(SiftHybEpochs *he)) sift_vtbl_f2_storage_host_pg[235])
#define sift_hyb_epochs_find ((int (*)(const SiftHybEpochs *he, int64 epoch_id)) sift_vtbl_f2_storage_host_pg[234])
#define sift_hyb_epochs_ensure ((int (*)(SiftHybEpochs *he, int64 epoch_id)) sift_vtbl_f2_storage_host_pg[233])
extern PGDLLIMPORT int sift_dead_rewrite_pct;
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_compact_delete;
#endif
#define SIFT_COMPACT_FANOUT			4
#define SIFT_COMPACT_STRAY_BYTES	(SIFT_COMPACT_FLOOR_BYTES / 16)
#define SIFT_HYBRID_PART_MAX_BYTES		(UINT64_C(512) << 20)
#define SIFT_COMPACT_L0_FANOUT		6
#define SIFT_COMPACT_L0_MAX			(4 * SIFT_COMPACT_L0_FANOUT)
#define SIFT_COMPACT_L1_MAX			3
typedef enum SiftCompactFailReason
{
	SIFT_COMPACT_FAIL_NONE = 0,
	SIFT_COMPACT_FAIL_LOCK_BUSY,
	SIFT_COMPACT_FAIL_UNSETTLED_DV
} SiftCompactFailReason;
typedef struct SiftCompactResult
{
	uint64		new_gen;		/* 0: no row was left, no part written */
	uint64		rows_in;
	uint64		rows_out;
	uint64		dead_dropped;
	uint64		aborted_dropped;
	uint64		frozen;
	FullTransactionId stripped;	/* the greatest transaction whose commit the compaction made invisible to the snapshots that precede it (a row frozen, a delete made plain): invalid when none */
	uint64		granules_copied;	/* the granules of the new part that are those of the parts it replaces, byte for byte */
	uint64		granules_written;	/* the granules of the new part */
	uint64		bytes_out;
	uint64		writer_bytes;	/* what the writer of a joined part held at most: the metadata of its sections and one granule, whatever the size of the part */
	uint64		dict_cols_remapped;	/* the string columns written as the codes of the input dictionaries sent into their merge, no string read */
	uint64		dict_codes_remapped;	/* the values of those columns */
	int			nparts_in;
	int			nparts_out;
	bool		promoted;
	SiftCompactFailReason fail_reason;
} SiftCompactResult;
extern PGDLLIMPORT bool sift_compact_dict_remap;
struct SiftExtVec;
typedef struct SiftCompactGroup
{
	uint64	   *gens;
	uint64		output_bytes;
	int			n;
	bool		join;
	bool		drain_l1;
	bool		keep_level;
} SiftCompactGroup;
extern uint64 *sift_compact_candidates(const SiftPartDesc *parts, int nparts, int *n);
#define sift_compact_plan ((SiftCompactGroup *(*)(const SiftPartDesc *parts, int nparts, uint64 budget, int64 hot_cut, int *ngroups)) sift_vtbl_f2_storage_host_pg[42])
#define sift_compact_plan_cut ((SiftCompactGroup *(*)(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, int *ngroups)) sift_vtbl_f2_storage_host_pg[43])
typedef enum SiftCompactMode
{
	SIFT_COMPACT_FOREGROUND,
	SIFT_COMPACT_AUTOVACUUM,
	SIFT_COMPACT_LIGHT,
	SIFT_COMPACT_BACKGROUND
} SiftCompactMode;
typedef struct SiftCompactRanges SiftCompactRanges;
typedef struct SiftCompactPolicy
{
	int			l0_threshold;
	double		dead_scale;
} SiftCompactPolicy;
typedef struct SiftCompactChain
{
	SiftCompactPolicy policy;
	const uint64 *fold_gens;
	int			nfold;
	uint16		dirty_time;
	bool		l0_crowded;		/* this partition was selected to relieve relation-wide level-0 pressure */
	bool		defer_l2_tiered;
	bool		rewrite_dead;
	bool		keep_dead;		/* keep dead/aborted rows without physical excision (bgworker on indexed sift_table) */
	SiftCompactMode mode;
	SiftCompactRanges *ranges;
	Relation	rel;
	uint64		part_id;
} SiftCompactChain;
extern SiftCompactGroup *sift_compact_plan_chained_cut(const SiftPartDesc *parts, int nparts, uint64 budget, const SiftCompactCut *cut, const SiftCompactChain *chain, int *ngroups);
#define sift_compact_plan_rewrites_cut ((SiftCompactGroup *(*)(const SiftPartDesc *parts, int nparts, const SiftPartDesc *before, int nbefore, uint64 budget, const SiftCompactCut *cut, int *ngroups)) sift_vtbl_f2_storage_host_pg[44])
struct SiftGranuleColDigest;
typedef struct SiftCompactFold
{
	void	   *(*open) (Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const uint64 *gens, int ngens, FullTransactionId horizon);
	const bool *(*folded_leaves) (void *fold);
	uint64		(*folded_watermark) (void *fold);
	uint64		(*folded_part_digest) (void *fold, uint64 part_gen);
	bool		(*folded_granule_state) (void *fold, uint64 part_gen, uint32 granule_id,
										 uint64 *delta_cut, uint64 *hash_lo, uint64 *hash_hi,
										 struct SiftGranuleColDigest **cols_out, uint32 *ncols_out);
	bool		(*folds_part) (void *fold, uint64 part_gen);
	bool		(*folds_granule) (void *fold, uint64 part_gen, uint32 granule_id);
	void		(*apply) (void *fold, uint64 part_gen, uint32 granule_id, uint32 row0, SiftRowBuf *rows, SiftExtent **release, int *nrelease);
	void		(*row_tids) (void *fold, uint64 part_gen, uint32 granule_id, uint64 *tids, uint32 n);
	void		(*prepare) (void *fold, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *out, int nout);
	bool		(*commit) (void *fold, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, const SiftPartDesc *out, int nout, SiftManifestEdit *edit,
						   SiftExtent **release, int *nrelease, FullTransactionId *stripped);
	void		(*finish) (void *fold, bool published, uint32 holdoff);
} SiftCompactFold;
extern PGDLLIMPORT const SiftCompactFold *sift_compact_fold;
typedef enum SiftCompactAction
{
	SIFT_COMPACT_TRY_JOIN,
	SIFT_COMPACT_JOIN_ONLY,
	SIFT_COMPACT_PURGE_DEAD
} SiftCompactAction;
#define sift_partition_compact_opts ((bool (*)(Relation rel, uint64 part_id, const uint8 *key_lo, const uint64 *gens, int ngens, const SiftPartSpec *spec, SiftCompactCut cut, FullTransactionId horizon, SiftCompactAction action, bool keep_level, bool keep_dead, bool scoped, SiftCompactResult *res)) sift_vtbl_f2_storage_host_pg[272])
#define sift_compact_pack_tails ((int (*)(Relation rel)) sift_vtbl_f2_storage_host_pg[40])
#ifdef SIFT_TESTING
extern void sift_compact_note(const SiftCompactResult *res, bool join_only, bool done);
extern void sift_compact_note_pack(int parts, int pages);
#define SIFT_COMPACT_NOTE(res, join_only, done)	sift_compact_note(res, join_only, done)
#define SIFT_COMPACT_NOTE_PACK(parts, n)	sift_compact_note_pack(parts, n)
#else
#define SIFT_COMPACT_NOTE(res, join_only, done)	((void) 0)
#define SIFT_COMPACT_NOTE_PACK(parts, n)	((void) 0)
#endif
#ifdef SIFT_TESTING
extern int sift_test_compact_parallel_workers;
#endif
#define SIFT_COMPACT_ADOPT_MAX	(INT_MAX / 2)
#ifdef SIFT_TESTING
extern bool sift_test_compact_delete_xid;
#define sift_compact_test_delete_aborted ((void (*)(Relation rel, uint64 part_id, const uint8 *key_lo, uint64 gen, const SiftPartSpec *spec, int n)) sift_vtbl_f2_storage_host_pg_testing[5])
#endif
typedef struct SiftCompactLineageHdr
{
	uint32		magic;
	uint16		version;
	uint16		reserved;
	uint32		flags;
	uint32		nsources;
	uint32		ngranules;
	uint32		ndicts;
	uint32		ncodes;
	uint32		pad;
	uint64		folded_att_bloom;
	uint64		folded_delta_gen;
	uint64		out_nrows;
} SiftCompactLineageHdr;
StaticAssertDecl(sizeof(SiftCompactLineageHdr) == 56, "SiftCompactLineageHdr must be 56 bytes");
typedef struct SiftCompactLineageSrc
{
	uint64		src_gen;
	uint64		dv_gen;
	uint64		live_rows;
	uint32		ndead;
	uint32		ngranules;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageSrc;
StaticAssertDecl(sizeof(SiftCompactLineageSrc) == 40, "SiftCompactLineageSrc must be 40 bytes");
typedef struct SiftCompactLineageGran
{
	uint32		src_idx;
	uint32		src_granule;
	uint32		flags;
	uint32		reserved;
} SiftCompactLineageGran;
StaticAssertDecl(sizeof(SiftCompactLineageGran) == 16, "SiftCompactLineageGran must be 16 bytes");
typedef struct SiftCompactLineageDict
{
	uint16		src_idx;
	uint16		leaf;
	uint32		ncodes;
	uint32		off;
	uint32		flags;
} SiftCompactLineageDict;
StaticAssertDecl(sizeof(SiftCompactLineageDict) == 16, "SiftCompactLineageDict must be 16 bytes");
struct SiftGranuleStateSec;
struct SiftDerivedLedger;
struct SiftU64Set;
#include "access/amapi.h"
#include "access/genam.h"
#include "access/relscan.h"
#include "commands/trigger.h"
#include "datatype/timestamp.h"
#include "nodes/tidbitmap.h"
#include "col/ffi.h"
#include "col/pg.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "col/col.h"
struct SiftColRel;
#define SIFT_F2_KLL_MAX_COLS	SIFT_KLL_COLUMNS_PER_PART
typedef struct SiftF2KllCols
{
	int			n;
	uint16		col[SIFT_F2_KLL_MAX_COLS];	/* the leaf, ascending */
	uint16		k[SIFT_F2_KLL_MAX_COLS];
	Oid			typid[SIFT_F2_KLL_MAX_COLS];
} SiftF2KllCols;
typedef struct SiftF2KllBuild SiftF2KllBuild;
extern void sift_f2_kll_validate(const char *value);
extern void sift_f2_kll_columns(Relation index, const struct SiftColRel *r, const char *sketches, SiftF2KllCols *out);
extern SiftF2KllBuild *sift_f2_kll_begin(MemoryContext cxt, const SiftF2KllCols *cols, uint64 part_gen);
extern void sift_f2_kll_add_col(SiftF2KllBuild *b, int slot, const SiftColIn *c, uint32 nrows);
extern void sift_f2_kll_add_section(SiftF2KllBuild *b, SiftSecInput *secs, int *nsec);
StaticAssertDecl(SIFT_SCAN_TIME_COLS == SIFT_MANIFEST_TIME_COLS, "scan windows cover every manifest time column");
typedef struct SiftF2Rel
{
	int			ncols;
	SiftCellKind *kinds;
	uint8	   *hints;
	uint8	   *scales;
	uint16		key_cols[SIFT_KEY_ORDER_MAX];	/* the leaves of key_order, in order; none: the index is unkeyed and its rows are in the order of their TIDs */
	int			nkey;
	int16	   *parent;			/* per leaf the leaf of the lengths of the array it is an element of, -1: a leaf of the rows */
	bool	   *key_leaf;		/* per leaf: the leaf of a top-level key of a jsonb document (its chunks keep on which rows jsonb_exists(document, key) holds) */
	const char **key;			/* of such a leaf the key, not terminated (a pointer into the path of its definition), and its length */
	uint16	   *key_len;
	int16	   *key_attno;		/* and the attribute of the index it is a key of */
	bool		has_keys;
	bool		has_groups;
	int64		time_unit[SIFT_MANIFEST_TIME_COLS];	/* microseconds in one step of the time column: 1 for a timestamp, a day for a date; 0: no such time column */
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	SiftF2KllCols *kll;			/* the columns of the kll groups of the sketches option, as leaves */
	SiftPartSpec spec;			/* spec.time_cols names the time columns */
} SiftF2Rel;
#define sift_f2_rel ((SiftF2Rel * (*)(Relation index)) sift_vtbl_f2_storage_storage_root_rel[20])
extern SiftPartSpec sift_part_spec_clone_options(const SiftPartSpec *src, MemoryContext cx);
extern const char *sift_f2_scope_key_order(Relation index, const SiftColRel *r);
#define sift_f2_key_leaf ((int (*)(const SiftF2Rel *f, int attno, const char *key, int len)) sift_vtbl_f2_storage_storage_root_rel[17])
extern bool sift_f2_def_top_key(const SiftColDef *d, const char **key, int *len);
extern bool sift_f2_holds_rows(Relation rel);
extern SiftCell sift_f2_value_cell(SiftCellKind kind, const SiftColValue *v);
extern void sift_f2_overflow_large_groups(const SiftColSchema *schema, int ncols, SiftCell *cells);
extern void sift_f2_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull, SiftCell *cells, SiftCell **elem, uint8 *key);
extern void sift_f2_write_row(Relation index, SiftF2Rel *f, MemoryContext rowcxt, const ItemPointerData *tid, const Datum *values, const bool *isnull, SiftCell *cells, SiftCell **elem, uint8 *key);
extern void sift_f2_key_of(const SiftColRel *r, const SiftF2Rel *f, SiftCell *cells, const ItemPointerData *tid, const Datum *values, const bool *isnull, uint8 *key);
extern void sift_f2_track_install(Relation heap, Relation index, bool concurrent);
extern bool sift_f2_track_swap_witness(Relation heap, Relation index, uint32 witness[2]);
extern void sift_f2_track_seal(Relation heap, Relation index);
extern void sift_f2_track_state(Relation index, bool *triggers, bool *heard);
extern bool sift_f2_deletes_heard(Relation index, Relation heap, Snapshot snap);
#define sift_f2_deletes_heard_ver ((bool (*)(Relation index, Relation heap, Snapshot snap, uint64 *manifest_ver, bool *have_ver)) sift_vtbl_f2_storage_host_pg[109])
typedef enum ZoneVerdict
{
	Z_MAYBE,					/* the zone does not decide */
	Z_NONE,						/* no row of the granule passes the predicate */
	Z_ALL						/* every row of the granule passes it: it is not tested */
} ZoneVerdict;
struct SiftPredSet;
#define sift_f2_zone_verdict ((ZoneVerdict (*)(const SiftColDef *d, const SiftColPred *p, const SiftZone *z, uint32 nrows, bool exceptions, struct SiftPredSet *ps)) sift_vtbl_f2_storage_host_pg[191])
#ifdef SIFT_TESTING
typedef struct SiftF2ScanStats
{
	int64		exact;
	int64		recheck;
	int64		zone_skipped;
	int64		read;
	int64		sparse;
	int64		parts_read;				/* the parts whose header a scan opened */
	int64		parts_time_skipped;		/* the parts, and */
	int64		partitions_time_skipped;	/* the partitions (their whole part lists), the bounds of their time columns ruled out */
	int64		skip_probed;			/* the predicates of a granule the skipping indexes were asked about, and */
	int64		skip_pruned;			/* the granules they ruled out */
	int64		part_pruned;			/* the parts the dictionary of a leaf rules out whole */
	int64		compressed;				/* the predicates of a granule that ran on a chunk as it is stored */
	int64		late_skipped;			/* the granules the chunks left no row of before the _tid and the other columns were read */
	int64		prefetched;				/* the pages a scan asked of the storage ahead of reading the granules that lie on them */
	int64		strides_pruned;
} SiftF2ScanStats;
extern SiftF2ScanStats sift_f2_scan_stats;
#endif
extern SiftF2KeyRange sift_f2_scan_lead_range(Relation index, const ScanKeyData *keys, int nkeys);
extern void sift_f2_key_set_union(const SiftF2Rel *f, const SiftScanSpans *ranges, SiftF2KeySet *keys, MemoryContext cx);
extern bool sift_f2_key_set(Relation rel, const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2KeySet *ks);
extern bool sift_f2_time_window_leaf(int col, const SiftColPred *preds, int npreds, bool *use, int64 *lo, int64 *hi);
extern bool sift_f2_time_window(const SiftF2Rel *f, const SiftColPred *preds, int npreds, SiftF2TimeWin *w);
extern bool sift_f2_entry_meets_time(const SiftPartitionEntry *e, const SiftF2TimeWin *w);
extern bool sift_f2_part_meets_time(const SiftPartDesc *d, const SiftF2TimeWin *w);
extern bool sift_f2_l0_bounds_wanted(const SiftPartTailView *tv, const SiftF2KeySet *keys, const SiftF2TimeWin *win, uint32 key_sig);
#define sift_f2_hot_cut ((int64 (*)(const SiftF2Rel *f)) sift_vtbl_f2_storage_host_pg[120])
#define sift_f2_rel_cut ((SiftCompactCut (*)(const SiftF2Rel *f)) sift_vtbl_f2_storage_host_pg[153])
struct SiftF2Store;
#define sift_f2_tail_relocate ((void (*)(Relation rel, const struct SiftF2Store *store, FullTransactionId horizon, int64 hot_cut)) sift_vtbl_f2_storage_host_pg[180])
extern void sift_tail_write_preferred(Relation rel, const SiftExtent *ext, int n, void (*write_fn)(void *arg), void *arg);
struct SiftKeyPlan;
extern bool sift_f2_part_overlaps(const SiftPartDesc *d, const SiftF2KeySet *ks);
typedef struct SiftF2Spans
{
	uint32		(*items)[2];
	uint32		local[SIFT_F2_MAX_RANGES][2];
} SiftF2Spans;
static inline void
sift_f2_spans_release(SiftF2Spans *spans)
{
	if (spans->items != NULL && spans->items != spans->local)
		pfree(spans->items);
	spans->items = spans->local;
}
extern int	sift_f2_granule_spans(Relation rel, const SiftPart *part, const SiftF2Rel *f, const SiftF2KeySet *ks, const struct SiftKeyPlan *plan, SiftF2Spans *out, MemoryContext cx);
struct SiftPendDelIndex;
extern struct SiftPendDelIndex *sift_f2_staged_index(const uint64 *staged, int nstaged);
extern struct SiftPendDelIndex *sift_f2_pending_index_head(Relation index, uint64 part_id, BlockNumber pd_head, Snapshot snap, const struct SiftPendDelIndex *staged_px);
extern Datum sift_f2_col_clustering(PG_FUNCTION_ARGS);
#define sift_f2_check_relation ((void (*)(struct SiftCheck *ck, Relation rel)) sift_vtbl_f2_storage_host_pg[104])
extern void sift_f2_check_heap(Relation index);
#define sift_f2_check_keys ((char * (*)(Relation index)) sift_vtbl_f2_storage_host_pg[103])
#define sift_f2_check_blocks ((void (*)(Relation rel)) sift_vtbl_f2_storage_host_pg[101])
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_check_owner_walks;
extern PGDLLIMPORT int sift_test_check_base_walks;
extern PGDLLIMPORT int sift_test_check_base_dirs;
extern PGDLLIMPORT int sift_test_check_index_passes;
extern PGDLLIMPORT int sift_test_check_heap_passes;
extern PGDLLIMPORT int sift_test_check_rechecks;
#endif
extern void sift_f2_stage_row(Relation index, const Datum *values, const bool *isnull, ItemPointer heap_tid, SiftStageBy by);
extern void sift_f2_href_row_bounds(Relation index, const Datum *values, const bool *isnull, const uint8 *key, SiftL0Bounds *row_b);
extern void sift_f2_href_tuple_bounds(Relation index, Relation heap, HeapTuple tup, const uint8 *key, SiftL0Bounds *row_b);
#include "core/f2/ffi.h"
#endif /* SIFT_F2_H */
