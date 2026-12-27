#ifndef SIFT_CORE_F2_FFI_H
#define SIFT_CORE_F2_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "core/format_ux.h"
#include "core/host.h"
#include "core/f2/meta.h"
#include "core/f2/manifest/manifest.h"
#include "col/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/test_phase.h"
#include "core/extent.h"
#include "core/page.h"
#include "utils/rel.h"
#include "core/xlog.h"
#include "core/visibility/visibility.h"
#include "core/scan_types.h"
#include "postgres.h"
#include "access/visibilitymapdefs.h"
#include "storage/buf.h"
#include "storage/bufpage.h"
#include "storage/relfilelocator.h"
#include "utils/relcache.h"
#include "access/genam.h"
#include "utils/timestamp.h"
#include "col/granule/granule.h"
#include "core/ffi.h"

/* The chunks of the granules read, by the way they are coded */
typedef struct SiftF2Codecs
{
	uint64_t	constant;
	uint64_t	delta;
	uint64_t	packed;
	uint64_t	inlined;
	uint64_t	coded;
} SiftF2Codecs;

/* What an index holds: its parts and granules, and the codecs of a sample of its granules */
typedef struct SiftF2Census
{
	uint64_t	parts;
	uint64_t	granules;
	SiftF2Codecs codecs;
} SiftF2Census;

/* What the build chose by itself */
typedef struct SiftF2Choices
{
	bool		key_order;
	bool		paths;
	bool		scope;
} SiftF2Choices;

/*
 * row_bits: ceil(nrows / 64) words, bits past nrows zero. dense_bits: one more word than the valid rows need (it is read a word past its end); valid_bits: ceil(nrows / 64) words, of which the
 * bits past nrows are ignored. PDEP on a CPU where it is fast (core/cpu.h SIFT_CPU_BMI2_FAST), else a loop that takes a word of valid rows whole and a sparser one by bit.
 */
extern void sift_bits_scatter_valid(uint64 *row_bits, const uint64 *dense_bits, const uint64 *valid_bits, uint32 nrows);

typedef struct SiftWalk
{
	Relation	rel;
	const char *what;			/* the chain, for the report: "the L0 slab chain", ... */
	uint64		steps;
	uint64		bound;
} SiftWalk;

/* Builds the page p of n into img; pages are built from the last to the first, so page p may name blks[p + 1] */
typedef void (*SiftPagesFill) (char *img, int p, const BlockNumber *blks, int n, void *arg);

/* Writes the n pages on blks[], each built by fill as one full image */
extern void sift_f2_pages_write(Relation rel, const BlockNumber *blks, int n, SiftPagesFill fill, void *arg);

/* One block for a new page */
typedef BlockNumber (*SiftBlkAlloc) (Relation rel, void *arg);

/* Builds into img the page of the entries [from, from + cnt) of a chain, whose next page is at next (InvalidBlockNumber for the last) */
typedef void (*SiftChainFill) (char *img, int from, int cnt, BlockNumber next, void *arg);

/* Handles one validated page of a chain and returns its next block (InvalidBlockNumber at the end) */
typedef BlockNumber (*SiftChainPageFn) (Relation rel, BlockNumber blk, Page page, void *arg);

typedef struct SiftChainReadSpec
{
	const char *what;
	SiftPageType type;
	uint32		magic;			/* expected uint32 at SiftPageGetData(page), or 0 */
	uint64		gen;
	uint32		part_id;
	int		   *pages;			/* incremented once per read page if non-NULL */
	SiftChainPageFn on_page;
	void	   *arg;
} SiftChainReadSpec;

typedef struct SiftF2Counts
{
	int64		parts;
	int64		slabs;
	int			partitions;
} SiftF2Counts;

typedef bool (*SiftF2PartitionFn) (Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *parts, int nparts, void *arg);

extern bool sift_f2_maintenance_busy(Relation rel);
extern bool sift_f2_l0_backlog_due(Relation rel);
extern bool sift_f2_quarantine_info(Relation index, int *sqlerrcode, char *reason, Size reason_len);

typedef enum SiftF2BlockKind
{
	SIFT_BLK_META,
	SIFT_BLK_DIR,
	SIFT_BLK_LIST,
	SIFT_BLK_PART_TAIL,
	SIFT_BLK_PART,
	SIFT_BLK_PACKED,
	SIFT_BLK_DV,
	SIFT_BLK_SLAB,
	SIFT_BLK_PEND,
	SIFT_BLK_DELTA,
	SIFT_BLK_SCOPE_DIR,
	SIFT_BLK_SCOPE,
	SIFT_BLK_PROJ_DIR,
	SIFT_BLK_PROJ,
	SIFT_BLK_JRNL,
	SIFT_BLK_WIDE,
	SIFT_BLK_TIER,
	SIFT_BLK_FSM_LIST,
	SIFT_BLK_SLAB_FREE,
	SIFT_BLK_FREE,
	SIFT_BLK_POOL,
	SIFT_BLK_STRUCT_PENDING,
	SIFT_NBLK_KINDS
} SiftF2BlockKind;

typedef void (*SiftF2BlockEmit) (void *ctx, SiftF2BlockKind kind, uint64 gen, BlockNumber start, uint32 nblocks);

#ifdef SIFT_TESTING
#define SIFT_F2_GATE(phase)		sift_test_phase_wait(phase)
#else
#define SIFT_F2_GATE(phase)		((void) 0)
#endif

typedef struct SiftExtentListPageData
{
	uint32		magic;
	uint16		nentries;
	uint16		flags;
	uint32		crc32c;
	BlockNumber next_blk;
	uint64		part_gen;
	SiftExtent	ext[FLEXIBLE_ARRAY_MEMBER];
} SiftExtentListPageData;

StaticAssertDecl(offsetof(SiftExtentListPageData, ext) == 24, "SiftExtentListPageData header is 24 bytes");

/* Writes the n >= 1 extents to a chain of pages taken from the metadata slabs; the first block of it */
struct SiftUncommittedGuard;

/* Reads the n extents of the chain at head (ERROR when the chain holds another number); the blocks of its pages are appended to pages when it is not NULL */
extern SiftExtent *sift_extlist_read(Relation rel, BlockNumber head, uint64 part_gen, uint32 part_id, int n, BlockNumber **pages, int *npages);

/*
 * A run of fresh pages written with smgr_bulk_write (WAL-logged and checksummed by it): the pages past the end of the file are queued in bulk memory and written without a lock, every
 * page of them built, summed and copied before it is queued, never under one. The extension lock is held for the one extension of the file to the end of the extents of the run
 * (sift_bulk_run_begin), which the blocks of no other writer of the file are in: the blocks of the run are in the file, zeroed, when the first page is queued. A block that is already in the
 * file may be cached in shared buffers and is never written this way (sift_bulk_run_fresh says which). The pages reach the file ahead of the flush of their WAL, which only a file that no recovery
 * or standby can have yet allows (the file this transaction made: CREATE INDEX, REINDEX), or a file no backend reads or writes but its build and that a crash leaves invalid (the index
 * of CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY not yet ready, sift_index_ready): any other relation, and one with local buffers (a temporary one), has no run,
 * sift_bulk_run_begin gives NULL and its pages go through the buffers and generic WAL.
 */
typedef struct SiftBulkRun SiftBulkRun;

extern Oid	sift_bulk_run_set_building(Oid relid);
extern bool sift_bulk_run_file_private(Relation rel);
extern bool sift_bulk_run_eligible(Relation rel);
extern SiftBulkRun *sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next);
extern SiftBulkRun *sift_bulk_run_start_fresh(Relation rel, const SiftExtent *ext, int next);
extern bool sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk);

/* A zeroed page to build, for sift_bulk_run_write */
extern Page sift_bulk_run_page(SiftBulkRun *run);

/* Queues the page as block blk */
extern void sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page);
extern void sift_bulk_run_end(SiftBulkRun *run);

/* The run of a write that failed: the pages already written reach the checkpointer's fsync like those of a run that ended, the rest of the pages queued in bulk memory goes the same way */
extern void sift_bulk_run_abort(SiftBulkRun *run);

#define SIFT_BULK_PAGES		XLR_MAX_BLOCK_ID

typedef struct SiftPartBulkWriter
{
	Relation	rel;
	int			n, limit;
	Buffer		buf[SIFT_BULK_PAGES];
	PGIOAlignedBlock *page;
} SiftPartBulkWriter;

/* Makes sure the file holds every block of the extents (one extension for the run that is past its end) */
extern void sift_bulk_extend(Relation rel, const SiftExtent *ext, int next);

extern void sift_bulk_begin(SiftPartBulkWriter *w, Relation rel);

/* The working copy of block blk to build as a full image; the batch is logged when it reaches the writer's page limit */
extern Page sift_bulk_page(SiftPartBulkWriter *w, BlockNumber blk);

/* Logs what the batch holds */
extern void sift_bulk_end(SiftPartBulkWriter *w);

/* Restores the pre-write interrupt holdoff and releases buffered pages without logging in PG_CATCH. */
extern void sift_bulk_abort(SiftPartBulkWriter *w, uint32 holdoff);

typedef struct SiftVisF2Guard
{
	Relation	index;
	uint64		scan_ver;		/* the version of the manifest the parts were read from (or one before it) */
	uint64		checked_ver;	/* the last version the part was found current in: scan_ver when the part is begun */
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint64		part_gen;
	uint64		dv_gen;
	BlockNumber dv_blk;
	uint32		dv_len;			/* the bytes of a vector that takes delta tails and had none when the part was begun: a delta changes them and not the manifest */
	bool		moved;			/* the part is no longer current (or a delta tail it had may be newer than the vector the scan read): the map is not trusted for the rest of it */
	bool		remapped;		/* a column delta moved rows of the part off its range of addresses (sift_vis_f2_desc): the map of that range says nothing of them */
} SiftVisF2Guard;

/* The scan reads the parts of the manifest of version manifest_ver (what it read the manifest at, before it read any part) */
extern void sift_vis_f2_begin(SiftVisF2Guard *g, Relation index, uint64 manifest_ver);

/* The version of the manifest now (from shared memory, Block 0 when the registry does not hold the index): what a scan that reads the manifest later is begun with */
extern uint64 sift_vis_f2_manifest_now(Relation index);

/*
 * The part of partition e that the next granules are of (as the manifest listed it). A vector with a delta tail is not trusted: the tail does not change the manifest, and the scan may have
 * read the vector before it; a vector without one is trusted while its length stays.
 */
extern void sift_vis_f2_part(SiftVisF2Guard *g, const SiftPartitionEntry *e, const SiftPartDesc *d);

/* The same with the descriptor alone (an aggregate, a sketch): its partition is found by the part's least key; the slab of a partition (NULL) is never trusted */
extern void sift_vis_f2_desc(SiftVisF2Guard *g, const SiftPartDesc *d);

/* Called after the map was read: the part is still in the manifest with the deletion vector the scan read, so a page the map has all-visible holds no row the index lost since */
extern bool sift_vis_f2_current(SiftVisF2Guard *g);

typedef struct SiftParPartRef
{
	SiftParPartHdr hdr;
	SiftPartDesc desc;
	uint64		part_id;
	uint64		manifest_gen;	/* where the chain's anchor is read: the partition's list (core/f2/manifest/manifest.h) */
	uint64		manifest_ver;	/* the version of the manifest the leader read the parts at: a participant's visibility fence starts from it */
	SiftColDeltaAnchor col_delta;	/* hydrated column delta anchor (or anchor_none) */
	BlockNumber l0_slab_blk;
	BlockNumber pend_del_blk;
	uint32		g_base;			/* the first granule of the unit, in its part */
	uint32		entry_flags;	/* SIFT_PARTENTRY_* of its partition: a participant reads the column delta chain the partition has, as the serial scan does */
	BlockNumber manifest_blk;
	BlockNumber l0_head;		/* L0 unit anchor (a slab or one shard) */
	BlockNumber pd_head;		/* hydrated pending-delete head (legacy == pend_del_blk; tail-backed == tv.pd_head) */
	uint8		key_lo[SIFT_BOUND_BYTES];
	uint32		cd_view_off;	/* byte offset of the captured column delta directory in the table's parallel view, zero when absent */
} SiftParPartRef;

StaticAssertDecl(offsetof(SiftParPartRef, hdr) == 0, "the scheduler reads the header at the start of a ref");
StaticAssertDecl(sizeof(SiftParPartRef) == 456, "a scan unit fits within eight cache lines");

static inline void
sift_par_part_ref_set_entry(SiftParPartRef *ref, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 manifest_ver)
{
	ref->part_id = e->part_id;
	memcpy(ref->key_lo, e->key_lo, SIFT_BOUND_BYTES);
	ref->l0_slab_blk = e->l0_slab_blk;
	ref->pend_del_blk = e->pend_del_blk;
	ref->entry_flags = tv != NULL
		? ((e->flags & ~SIFT_PARTENTRY_HAS_COL_DELTA) | (tv->has_col_delta ? SIFT_PARTENTRY_HAS_COL_DELTA : 0))
		: e->flags;
	ref->manifest_gen = e->manifest_gen;
	ref->manifest_ver = manifest_ver;
	ref->manifest_blk = e->manifest_blk;
	ref->l0_head = tv != NULL ? tv->l0_head : e->l0_slab_blk;
	ref->pd_head = tv != NULL ? tv->pd_head : e->pend_del_blk;
	ref->col_delta = tv != NULL ? tv->col_delta : sift_col_delta_anchor_none();
}

static inline SiftPartitionEntry
sift_par_part_entry(const SiftParPartRef *ref)
{
	SiftPartitionEntry e = {
		.part_id = ref->part_id,
		.l0_slab_blk = ref->l0_slab_blk,
		.pend_del_blk = ref->pend_del_blk,
		.flags = ref->entry_flags,
		.manifest_gen = ref->manifest_gen,
		.manifest_blk = ref->manifest_blk,
	};

	memcpy(e.key_lo, ref->key_lo, SIFT_BOUND_BYTES);
	return e;
}

static inline SiftPartTailView
sift_par_part_tail_view(const SiftParPartRef *ref)
{
	return (SiftPartTailView) {
		.tail_blk = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 ? ref->pend_del_blk : InvalidBlockNumber,
		.l0_head = ref->l0_head,
		.pd_head = ref->pd_head,
		.col_delta = ref->col_delta,
		.tail_backed = (ref->entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0,
		.has_col_delta = (ref->entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0,
	};
}

#define SIFT_RMGR_ID				142
#define SIFT_RMGR_NAME				"pg_sift_table_vm"
#define SIFT_XLOG_VM_SET			0x10	/* bits set on one page of the map, with the horizon the standby must not hold a snapshot below */
#define SIFT_XLOG_CD_APPEND			0x30	/* records of column deltas appended in place to the newest page of a chain (table/f2/col_delta/ffi.h) */
#define SIFT_XLOG_CD_APPEND_ONE		0x40
#define SIFT_XLOG_L0_APPEND			0x50	/* logical L0 micro-slab batch append / new slab page (col/f2/l0/xlog.c) */
#define SIFT_XLOG_PD_APPEND			0x60	/* logical pending-delete append / new pend_del page (col/f2/del/pend_xlog.c) */

#define SIFT_XLOG_STRUCT_REUSE		0x80
#define SIFT_XLOG_CDDIR_APPEND		0xA0	/* in-place append to active SIFT_PT_COL_DELTA_DIR + PartTail anchor (table/f2/col_delta/ffi.h) */

typedef struct SiftXlVmSet
{
	RelFileLocator locator;
	BlockNumber vm_blkno;			/* the page of the map fork */
	TransactionId snapshotConflictHorizon;	/* the newest transaction the bits hide from no snapshot; invalid: none to wait for */
	uint16		nwords;				/* the 64-bit words of the page that change */
	uint8		flags;				/* VISIBILITYMAP_ALL_VISIBLE, with VISIBILITYMAP_ALL_FROZEN where a bit of that kind is set */
	uint8		pad;
	/* then uint16 word_idx[nwords], then uint64 bit_or[nwords]: the bytes of a word in the order of the bytes of the page */
} SiftXlVmSet;

StaticAssertDecl(sizeof(SiftXlVmSet) == 24, "SiftXlVmSet must be 24 bytes");
StaticAssertDecl(offsetof(SiftXlVmSet, vm_blkno) == 12, "SiftXlVmSet.vm_blkno at offset 12");
StaticAssertDecl(offsetof(SiftXlVmSet, snapshotConflictHorizon) == 16, "the horizon of SiftXlVmSet sits at byte 16");
StaticAssertDecl(offsetof(SiftXlVmSet, nwords) == 20, "SiftXlVmSet.nwords at offset 20");
StaticAssertDecl(offsetof(SiftXlVmSet, flags) == 22, "SiftXlVmSet.flags at offset 22");

typedef struct SiftXlVmClear
{
	RelFileLocator locator;
	BlockNumber vblock;				/* the virtual block whose bits are cleared */
	uint8		flags;				/* VISIBILITYMAP_VALID_BITS */
	uint8		pad[3];
} SiftXlVmClear;

StaticAssertDecl(sizeof(SiftXlVmClear) == 20, "SiftXlVmClear must be 20 bytes");
StaticAssertDecl(offsetof(SiftXlVmClear, vblock) == 12, "SiftXlVmClear.vblock at offset 12");
StaticAssertDecl(offsetof(SiftXlVmClear, flags) == 16, "SiftXlVmClear.flags at offset 16");

/* From _PG_init: registers the resource manager where the library is preloaded */
extern void sift_vm_xlog_init(void);

/* Whether the server logs the map: it was preloaded, so the records can be replayed here and on a standby that preloads too */
extern bool sift_vm_rmgr_active(void);

/* ORs the words into the exclusively locked page of the map, logs them with the horizon (permanent relations) and unlocks; false where nothing changed (the buffer is unlocked all the same) */
extern bool sift_vm_apply_set(Relation rel, Buffer vmbuf, uint8 flags, TransactionId horizon, const uint16 *word_idx, const uint64 *bit_or, int nwords);

/* Clears the bits of the vblock in the page of the map, logging it (permanent relations) before the caller logs the change they stood for; false where no bit was set */
extern bool sift_vm_apply_clear(Relation rel, Buffer vmbuf, BlockNumber vblock);
extern void sift_vm_apply_clear_words(Relation rel, Buffer vmbuf, const uint64 *words);

struct XLogReaderState;
extern void sift_l0_xlog_redo(struct XLogReaderState *r);
extern void sift_l0_xlog_desc(StringInfo buf, struct XLogReaderState *r);
extern void sift_pd_xlog_redo(struct XLogReaderState *r);
extern void sift_pd_xlog_desc(StringInfo buf, struct XLogReaderState *r);
extern void sift_fsm_struct_reuse_redo(struct XLogReaderState *r);
extern void sift_cddir_xlog_append_redo(struct XLogReaderState *r);
extern void sift_cddir_xlog_append_desc(StringInfo buf, struct XLogReaderState *r);

#ifdef SIFT_TESTING
#include "access/xlogreader.h"

/* Redo of a record, whether or not the library is preloaded */
extern void sift_vm_redo_test(XLogReaderState *r);
#endif

#define SIFT_F2_PHASE_SCAN		11	/* scanning table */
#define SIFT_F2_PHASE_TRACK		14	/* installing change tracking */

/* The counters of the rows are written when a granule of them has been read */

/* The name of a subphase for ambuildphasename (NULL for none) */
extern char *sift_f2_ambuildphasename(int64 phase);

/* What the options say the build chooses from the data; read before the build writes the choices down */
extern SiftF2Choices sift_f2_choices(Relation index);

/* The leader enters a subphase (a parallel worker has no progress of its own) */
extern void sift_f2_progress_phase(int phase);

/* The tuples the heap is expected to have, from the statistics of the table */
extern void sift_f2_progress_heap(Relation heap);

extern void sift_f2_progress_parts(Relation index, uint64 rows, int parts);

#ifdef SIFT_TESTING
extern void sift_f2_build_add_derived_temp(uint64 bytes);
#endif

/* The rows a participant has read, counted for the whole build whoever the participant is */
typedef struct SiftF2RowTicker
{
	uint32		pending;
} SiftF2RowTicker;

extern void sift_f2_progress_rows_flush(SiftF2RowTicker *t);

static inline void
sift_f2_progress_row(SiftF2RowTicker *t)
{
	if (++t->pending >= Min(sift_f2_granule_rows(), SIFT_PROGRESS_UNITS))
		sift_f2_progress_rows_flush(t);
}

/* The scopes of the index are built: the subphase, the number of them, and all of them done (a scope is not counted when it is done: they are built together) */
extern void sift_f2_progress_scopes(Relation heap, Relation index);
extern void sift_f2_progress_scopes_done(Relation heap, Relation index);

/* The line after the build: rows are those the index holds; start the time the build began at */
extern void sift_f2_say_build(Relation heap, Relation index, TimestampTz start, uint64 rows, SiftF2Choices choices);

typedef struct SiftF2Trace
{
	Relation	index;
	TimestampTz start;
	uint64		pages_before;
	SiftF2Census before;
	bool		began;
	bool		census;
} SiftF2Trace;

/* A job that reports in sift.progress (SIFT_JOB_NONE: none), and the file as it is when census is asked for (what the line after it compares with) */
extern void sift_f2_trace_begin(SiftF2Trace *t, Relation index, SiftJob job, bool census);
extern void sift_f2_trace_phase(const SiftF2Trace *t, const char *phase);
extern void sift_f2_trace_step(int64 done, uint64 bytes);
extern void sift_f2_trace_end(SiftF2Trace *t);

/* The NOTICE line of a maintenance that took long enough to be noticed */
extern void sift_f2_say_maintain(const SiftF2Trace *t);

extern void sift_f2_vacuum_progress_total(Relation rel);

/* The INFO line of a VACUUM (VERBOSE) of a table; the facts are taken as the VACUUM begins and ends */
typedef struct SiftF2TableTrace
{
	TimestampTz start;
	uint64		parts_before;
	uint64		bytes_before;
} SiftF2TableTrace;

extern void sift_f2_table_trace_begin(SiftF2TableTrace *t, Relation rel);
extern void sift_f2_say_table_vacuum(const SiftF2TableTrace *t, Relation rel, int elevel, uint64 removed, uint32 batches, double live, double dead);

#endif	/* SIFT_CORE_F2_FFI_H */
