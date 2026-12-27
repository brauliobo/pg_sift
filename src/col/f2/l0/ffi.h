#ifndef SIFT_COL_F2_L0_FFI_H
#define SIFT_COL_F2_L0_FFI_H

#include "core/host.h"
#include "utils/snapshot.h"
#include "col/f2/del/pend.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/xlog.h"
#include "access/xact.h"
#include "nodes/bitmapset.h"
#include "access/transam.h"
#include "storage/itemptr.h"
#include "utils/rel.h"
#include "core/spool.h"
#include "core/pg.h"
#include "core/shm/combiner.h"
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

/* The rows of the chain at head, from the headers of its pages: one page read for each page of the chain, no batch decoded */
extern uint64 sift_l0_slab_rows(Relation rel, uint64 part_id, BlockNumber head);

/* The stamp of the chain at head: one page header read for each page, no batch decoded */
extern SiftChainStamp sift_l0_slab_stamp(Relation rel, uint64 part_id, BlockNumber head);

/* Reads the rows of the chain at head into rb (its kinds are those of the columns): a chain of batches as they are, a chain of heap references as the rows of the tuples snap sees; returns true when the chain holds heap references; the pages of the chain are returned when asked */
extern bool sift_l0_slab_read(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, BlockNumber **pages, int *npages);
extern bool sift_l0_slab_read_cols(Relation rel, uint64 part_id, BlockNumber head, SiftRowBuf *rb, const SiftPartSpec *spec, Snapshot snap, const bool *want_cols);

/* Sorts the slab of the partition into an L0 part and commits it, the chain released; false when the partition has no slab (or, for _at, when its anchor is no longer expect_head) */
extern bool sift_l0_slab_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec);

typedef struct SiftStagePart
{
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint8		key_hi[SIFT_BOUND_BYTES];
	SiftRowBuf *rb;
	uint64		mem_seen;		/* what of rb->mem_bytes the stage has counted */
	uint32		rows_seen;		/* and of rb->n */
	uint64		tid_min;		/* the least and the greatest address added since the buffer was made (not narrowed when a row goes) */
	uint64		tid_max;
	Bitmapset  *dropped;		/* the rows that went from a buffer that keeps its order (elements), still in rb until the next read of the buffer as a whole */
	uint32		ndropped;
	bool		sub_disordered;
	SiftL0Bounds l0_bounds;
} SiftStagePart;

/* The address of a staged row to the buffer and the place of the row in it (open addressing; part_idx tells an empty slot and a gone one) */
typedef struct SiftStageTidSlot
{
	uint64		tid;
	uint32		part_idx;
	uint32		row_idx;
} SiftStageTidSlot;

/* A row of the index the transaction deleted: the key its entry was made with (it routes the delete to its partition), its address and the delete's own transaction and command */
typedef struct SiftStageDel
{
	uint8		key[SIFT_BOUND_BYTES];
	uint64		tid;
	uint64		succ_tid;		/* is_update: the address of the version that replaced the row */
	TransactionId xmax;
	CommandId	cmax;
	SubTransactionId subxid;
	bool		written;
	bool		is_update;
} SiftStageDel;

/* What the stage tells the host of its relation: rows are written (a read of the relation, the end of the transaction), a subtransaction ends, the stage goes. rel is NULL but for the writes. */
typedef enum SiftStageEvent
{
	SIFT_STAGE_PRESSURE,
	SIFT_STAGE_FLUSH,
	SIFT_STAGE_FLUSH_AT_END,	/* the transaction is about to commit or prepare */
	SIFT_STAGE_SUB_ABORT,
	SIFT_STAGE_SUB_COMMIT,
	SIFT_STAGE_FREE
} SiftStageEvent;

/* Who stages a row or a delete: the (sub)transaction that made it, its command, and the subtransaction whose rollback takes it back */
typedef struct SiftStageBy
{
	TransactionId xid;
	CommandId	cid;
	SubTransactionId sub;
	bool		provisional;
	bool		unchanged;
	const SiftL0Bounds *row_bounds;
} SiftStageBy;

/* The current subtransaction stages it under xid (FrozenTransactionId: a frozen row) and the command */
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

/* A new gen for a spec just built: sift_stage_get takes a stage of the same gen as made for it without comparing the specs */
extern void sift_part_spec_stamp(SiftPartSpec *spec);
/* The stage of the relation in this transaction (made when there is none); the spec is copied */
extern SiftTxnStage *sift_stage_get(Relation rel, const SiftPartSpec *spec);

/*
 * Stages the delete of a row of the index (track_changes): held in memory until the transaction is about to commit, when the deletes are written for the partitions after the rows
 * (col/delete.h) under the (sub)transaction and the command that deleted (by): a delete the transaction rolls back, or one of an aborted subtransaction, was never written. A transaction that stages more than
 * half of work_mem of them writes them as it goes, each under the xid of the (sub)transaction that deleted: the rows of a statement are not held in memory.
 */
extern void sift_stage_delete(SiftTxnStage *st, const uint8 *key, uint64 tid, SiftStageBy by);

extern uint64 *sift_stage_dead(Relation rel, Snapshot snap, int *n);

/* Writes everything the transaction staged for the relation; the rows staged afterwards start a new stage */
extern void sift_stage_flush(Relation rel);
#ifdef SIFT_TESTING
extern uint64 sift_stage_flushes;
extern uint64 sift_stage_sub_scans;		/* the stages whose rows and deletes the end of a subtransaction read */
#endif

/* A number that changes when a stage is made or goes: what keeps a pointer to a stage knows it is still the one of the transaction */
extern uint64 sift_stage_epoch(void);

/* The rows staged and not yet written for the relation */
extern uint64 sift_stage_rows(Relation rel);

/* Rows or deletes of the relation are staged: a read that finds none has nothing to flush */
extern bool sift_stage_has_pending(Relation rel);

/* The address is that of the root of the HOT chain the executor handed to aminsert: every version of the chain has the same indexed values */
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

extern void sift_cdi_restore_updates(Relation index, SiftTxnStage *st);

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

/* Under the stripe lock: places items[0..n) (one shard of one partition) and sets items[i]->h.hdr.result to SIFT_L0_GC_*; one WAL record per page set */
typedef void (*SiftL0GcApplyFn) (void *ctx, SiftL0GcSlot *const *items, uint32 n);

extern void sift_l0_gc_init(SiftL0GroupCommit *gc);

#endif	/* SIFT_COL_F2_L0_FFI_H */
