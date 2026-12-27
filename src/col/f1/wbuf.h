/*
 * col/f1/wbuf.h - L3 of the column engine: the write buffers of a column index. The lane structure, locking,
 * sealing and WAL of bm25/wbuf.c, with row records instead of term records. Page types SIFT_PT_WBUFHEADER / SIFT_PT_WBUFDATA, the
 * SiftWbufHeaderData / SiftLaneData of core/page.h; the data page header and the record are private to col/f1/wbuf/wbuf.c.
 */
#ifndef SIFT_COL_WBUF_H
#define SIFT_COL_WBUF_H

#include "core/host.h"

#include "col/f1/enc/enc.h"
#include "col/f1/xstamp.h"
#include "core/reads.h"
#include "core/f1/store/store.h"

/* Per-relation state the caller keeps (the relcache entry's rd_amcache holds it for the AM): the active segment and lane tails last seen */
typedef struct SiftCWbufHint
{
	uint64		gen;			/* 0: unknown */
	BlockNumber hdr;
	BlockNumber tail[SIFT_LANES];
	uint64		ovf_gen;		/* the write buffer whose overflow leaves ovf_known describes */
	uint32		ovf_known;
	uint32		jnull_known;	/* the same for the leaves with a JSON null */
	uint64		ref_gen;		/* the write buffer whose directory entry is marked as one that holds references (SIFT_COL_FORMAT_REFBUF) */
	uint16		format;			/* the format of the buffer gen: the head of its pages (SIFT_COL_FORMAT_WBUFKEY) */
} SiftCWbufHint;

/*
 * The keys a read asks of the write buffers: only the rows whose key lies in [lo, hi] (every one of them satisfies the conjunction of predicates the scan was begun with). The key is the leaf
 * sift_cwbuf_key_leaf names: the first of the key_cut of the index when it is a scalar integer leaf, which the pages of a buffer of format SIFT_COL_FORMAT_WBUFKEY hold the range of.
 */
typedef struct SiftCWbufKeys
{
	int			leaf;
	int64		lo;
	int64		hi;
} SiftCWbufKeys;

#ifdef SIFT_TESTING
/* a test that runs the buffers on an index of another access method (col/f1/wbuf_test.c) names the leaf the pages hold the range of: -1 none, -2 the index's own */
extern int sift_test_wbuf_key_leaf;
#endif

/*
 * Appends the row to the open write buffer (creating it when none; lane MyProcNumber % SIFT_LANES, other lanes when the tail is
 * busy), one generic WAL record per page touched. Returns true when the segment reached write_buffer_limit pages (the caller asks maintenance to
 * seal: sift_col_maint_after_seal). schema_hash is checked against meta->analyzer_hash when the hint is refreshed (REINDEX needed error).
 * A row whose record exceeds a page is split in pieces (SIFT_COLR_CONT). xmin: the transaction that inserted the heap tuple of the row, kept in the record
 * (InvalidTransactionId: none, as for the rows of an index without track_changes and of a speculative insertion).
 */
extern bool sift_cwbuf_append(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref);

/*
 * ref (sift.col_wbuf_ref, needs an xmin): the record keeps the xmin alone, 16 bytes with its head, and the reader fetches the values from the heap tuple at the TID
 * (col/f1/wbuf/ref.c: a tuple that is gone or is another one's is skipped). The heap is durable by its own WAL, which precedes the record of the index.
 */
extern PGDLLIMPORT bool sift_col_wbuf_ref;

/* sift.col_wbuf_key_range: the write buffers opened from now on have the range of the keys in the head of their pages (SIFT_COL_FORMAT_WBUFKEY) */
extern PGDLLIMPORT bool sift_col_wbuf_key_range;

/*
 * A row of a transaction that already wrote one is buffered in the backend (false: the index has no slot, append it) and reaches the lane with
 * the rest of its run, as one WAL record a page: sift_cwbuf_flush writes the rows of the index (true: one crossed write_buffer_limit, as for
 * append), sift_cwbuf_pending names the index that has the file of a slot that holds some (a swap of files moves rows to the other index), sift_cwbuf_discard drops those of an index (all when InvalidOid): the transaction
 * aborted, or the index was rebuilt from the heap that holds them. Every reader of this file flushes first.
 */
extern bool sift_cwbuf_pend(Relation index, SiftCWbufHint *hint, const SiftColSchema *schema, const SiftColRow *row, TransactionId xmin, bool ref, bool *crossed);
extern bool sift_cwbuf_flush(Relation index);
extern bool sift_cwbuf_pending(Oid *index);

/*
 * Provided by the maintenance of the index AM, the counterpart of sift_maint_make_room: waits for the maintenance lock and merges until the
 * directory has room for the active segment; false when it cannot get any. Called without index locks held.
 */
extern bool sift_col_maint_make_room(Relation index);

/* The slots of the write buffer arena (col/f1/wbuf/arena.c): given back when no row finds one; called after a row is written, with no lock held */
extern bool sift_cwbuf_arena_gc_wanted(void);
extern void sift_cwbuf_arena_gc(void);

/* Seals the active segment (only above write_buffer_limit unless force) and opens a fresh one; returns the sealed gen or 0 (sift_wbuf_seal) */
extern uint64 sift_cwbuf_seal(Relation index, bool force);
extern uint64 sift_cwbuf_seal_vacuum(Relation index);
extern uint64 sift_cwbuf_rotate(Relation index);

/* Reader: the records of a write buffer, deleted ones flagged */
typedef struct SiftCWbufReader SiftCWbufReader;

/*
 * The live rows of a sealed write buffer as the batches sift_cwbuf_batches makes, one at a time and in memory of maintenance_work_mem and not of the rows: the records are read and sorted once at the open
 * (stamp: who inserted them, as sift_cwbuf_batches), and next fills b with the rows of the next superblock, false at the end. A repeated address is written once (its first record).
 */
typedef struct SiftCWbufStream SiftCWbufStream;

/*
 * What a scan was given of a kept set: the set (a serial, never reused) and the rows added to it in place since it was made. A cache of the scan that
 * is keyed by it (the order of the buffer's rows, col/f1/scan/gorder.c) holds while both are the same; the rows of a set only grow, and a set that is dropped is
 * replaced by one with another serial
 */
typedef struct SiftCWbufToken
{
	uint64		serial;
	uint32		fills;
} SiftCWbufToken;

#ifdef SIFT_TESTING
typedef struct SiftWbufSetStats
{
	int64		rows,
				allocated,
				consumed,
				recbytes,
				kept,
				batches;
} SiftWbufSetStats;
#endif

/*
 * The switch contract of the deletion records (col/f1/maint/dvfold.c, REPORT "switch contract"). A step that gives a column index a segment generation in place of others (merge, rewrite, promotion,
 * relocation, the split of a partition, the fold of a tail) calls _rekey (or _switching, which is _rekey with no move) after it wrote the new segments and before it publishes the directory, and
 * _switched after the publish: _rekey takes the lock that the writers of records share. Units that the new segments hold as they were (same rows in the same positions) are named in moves, one
 * run of units of a generation to a run of units of another: their records are written again under the new names. Every other record that names a replaced generation is carried to marks, which
 * name rows by heap address. A step that keeps the generation of its segment (shift, shrink, net pre-aggregates) calls neither.
 */
typedef struct SiftDvMove
{
	uint64		gen;			/* the replaced generation */
	uint32		unit;			/* its first unit of the run */
	uint32		nunits;			/* the units of the run (PG_UINT32_MAX: to the last unit of the segment) */
	uint64		gen2;			/* the generation that holds the run */
	uint32		unit2;			/* the unit of gen2 that the first unit of the run is */
} SiftDvMove;

extern void sift_cwbuf_summary(Relation index, const SiftSegEntry *entry, uint64 *nrows, uint64 *npages);

#ifdef SIFT_TESTING
/* Test hook: the append of a row fails after this many page links (once, then 0) so that a torn row is left behind */
extern PGDLLIMPORT int sift_cwbuf_fail_grow;
#endif

#endif							/* SIFT_COL_WBUF_H */
