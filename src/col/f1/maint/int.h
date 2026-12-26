/*
 * col/f1/maint/int.h - what the files of the maintenance share
 * the statics one file of the maintenance calls from another
 */
#ifndef SIFT_COL_MAINT_INT_H
#define SIFT_COL_MAINT_INT_H

#include "col/f1/build.h"
#include "col/f1/conn/conn.h"
#include "col/scope/scope.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/restrict.h"

/*
 * col/f1/maint/maint.c - promotion, merge, VACUUM, the maintenance worker and the SQL functions of sift_col indexes.
 * The lock, the directory switch, the room, back-pressure, VACUUM and SQL control flow and the sweep are those of bm25/maint.c
 * (sift_mops_*); what this file supplies in col_ops is a column segment: how a sealed one is promoted and how segments are merged.
 *
 * Intentional differences from the BM25 maintenance (bm25/maint.c), kept so the behaviour of sift_col stays what it was:
 * - a step holds the maintenance lock exclusively, not in RowExclusiveLock with claims on its segments: one step of the index at a time;
 * - a step is not run in a subtransaction: an ERROR goes on to the caller (a worker records it, sift_maint_worker_failed, for the backoff of the shared
 *   flow and sift.workers; the other callers see it) and there is no segment another step could have claimed (busy stays 0);
 * - the policy has no goals: background, VACUUM and explicit merges pick alike; VACUUM merges until the policy asks for none or the rewrite limit is reached;
 * - the worker runs in one transaction until nothing is left to do; VACUUM merges to a fixed point only up to sift.vacuum_rewrite_limit;
 * - nothing starts a rewrite of the index (maint_rewrite_due, maint_pick_rewrite): sift.col_maintain and the merge after a parallel build are the explicit calls, and REINDEX the user's choice.
 */

#define corrupt SIFT_CORRUPT

/* The memory of the segments a maintenance loop opens one after the other: reset after each is closed, so the loop holds one segment's memory, not the index's */
static inline MemoryContext
maint_segment_cx(void)
{
	return sift_mem_allocset_create(CurrentMemoryContext, "sift_col maintenance segment");
}

/* the memory an open input of a merge holds: its header, unit directory and zones, a block of each dictionary it reads and a stream buffer; the inputs share two fifths of the memory of the merge */
#define MERGE_PER_INPUT_BYTES	((Size) 192 * 1024)
#define MERGE_MAX_FANIN			64

/* The superblocks a segment holds rows of (sift_cseg_sb_spans) */
typedef struct SbSpans
{
	uint32		n;
	const SiftCSbSpan *r;
	bool		by_tid;			/* the units are cut by TID range (sift.col_unit_floor) */
} SbSpans;

/*
 * The immutable segments of a directory, open, and which of them are overlays: those under half of a partition (maint_part_kb), and any that holds a unit
 * of a superblock another holds with more rows per unit (a promotion of rows into the holes of old pages is small in rows but has a unit in each superblock it
 * reaches, and its fixed bytes can make it as large as a partition). Without partitions every segment is an overlay.
 */
typedef struct RewriteView
{
	int			n;
	SiftSegEntry *imm;			/* the arrays hold the n segments */
	SiftColSegment **seg;
	SbSpans    *span;
	bool	   *over;
	bool	   *stale;			/* a segment of a connected or scope index whose found flags or scope entries a rewrite should fill again (sift_conn_stale, sift_scope_stale) */
	bool		conn_stale;					/* ... of them one by its connection: the reason is "stale connection", else "stale scope" */
	bool	   *kover;			/* a partition-sized segment of a key-cut index whose key range overlaps another one's: it is no partition of the key */
	int			nkover;
	int64	   *klo,			/* the range of the cut leaf over the units of each segment of a key-cut index in partitions (klo > khi: no value) */
			   *khi;
	int		   *part;			/* the partition of the directory each segment is in (-1: none: an overlay) */
	int			np;				/* the partitions the directory records, ascending by their lower bound: lo */
	SiftBound  *lo;
} RewriteView;

extern int maint_merge_workers;
extern bool maint_after_build;

extern const SiftMaintOps maint_col_ops;

#define MAINT_MEM_RATIO	2.1	/* the memory a writer holds for each byte of segment, usually: a partition is under half of the memory a writer may hold */

/* The overlays of a key-cut index in partitions: what a merge of the small ones into one would rewrite and spare the reads (maint_overlay_set) */
typedef struct OverlayEv
{
	int			n;				/* the overlays taken */
	bool		forced;			/* more overlays alive than the reads are to open: taken whatever their sizes */
	uint64		rows;			/* their rows: what the merge rewrites */
	uint64		units;			/* their units: the rows of one is what a read of a key in it scans */
	double		sum;			/* the width of the key ranges of their units, each overlay's added: the units a read of a random key opens in them */
	double		cover;			/* the width of the key ranges of their units in all: the units it would open in the merged one */
} OverlayEv;

/* col/f1/maint/scope.c: the fill and the scope segments of a promotion or a refill */
struct SiftScopeFill;

/* The rows a ScopeRun takes in one step */
#define SCOPE_RUN_SLICE	1024
typedef struct ScopeRun ScopeRun;

/* One slice of the key range of a merge that the participants of a parallel build share: the rows of slice i of nslices go to the segments of out, which are not put in the directory (ndocs 0: none) */
typedef struct MergeSlice
{
	int			i;
	int			nslices;			/* 0: not a slice, the merge of a REINDEX whose partitions go to out */
	SiftSegEntry *out;
	const SiftColWindow *win;	/* the rows are those of the window (i 0, nslices 1): written as the window_parts segments asked for, of the bytes the window holds (0: all that the inputs hold) */
	uint64		bytes;
	int		   *nout;			/* the number of segments written to out (a window: up to window_parts of them) */
	SiftSegEntry **made;		/* the merge of a REINDEX (nslices 0): the segments written, in the memory context of the caller */
	Relation	from;			/* the relation the first nfrom inputs are read from (the index a REINDEX replaces), the others are in the index the merge writes */
	int			nfrom;
	int			nparticipants;		/* the processes that share maintenance_work_mem for the merge (0: one) */
	int			nmax;				/* a slice of a build: the segments out has room for (a writer cut by its memory makes several; 0: one) */
} MergeSlice;

/* col/f1/maint/merge_window.c: the units of the inputs of a merge that are decoded at a time */
typedef struct MergeWindow MergeWindow;

/* The rolling rewrite of a key-cut index in the partitions of its directory (roll.c) */
#define ROLL_PIECES	8

typedef struct RollStep
{
	bool		on;
	bool		first;			/* the first step of the pass */
	SiftColWindow win;
	int			nhigh;			/* the overlay rows above the window are written as nhigh + 1 pieces, each as far as the windows of the partitions of its share go (the last, all the rest) */
	SiftBound	high[ROLL_PIECES];
	uint64		bytes;			/* the live bytes of the segments the step takes that its window holds */
	int			parts;			/* the segments of the size of a partition they make */
	bool	   *bounded;		/* of the segments the step takes: the overlays, whose rows the window cuts */
} RollStep;

extern void	maint_vacuum_log(IndexVacuumInfo *info);

/* col/f1/maint/dvfold.c: the deletion records of the tombstone log (core/f1/tomb/dv.h) in VACUUM, the fold and the steps that replace segments */
typedef struct DvSettle DvSettle;
extern DvSettle *sift_col_dv_settle_begin(Relation index);
/* May the record (its slots, n of them) leave the log: its transaction aborted, its segment is gone, or every row it names is cleared */
extern bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n);
extern uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys);
extern void sift_col_dv_settle_end(DvSettle *st);
/* Is the head of a record of a transaction that committed before every snapshot */
/* Clears the rows of the records that are, and returns how many it cleared; the maintenance lock is held, and a standby has been told of the newest transaction */
extern uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId horizon);
extern void	maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);

#endif