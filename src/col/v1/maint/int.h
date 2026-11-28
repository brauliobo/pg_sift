/*
 * col/v1/maint/int.h - what the files of the maintenance share
 * the statics one file of the maintenance calls from another
 */
#ifndef SIFT_COL_MAINT_INT_H
#define SIFT_COL_MAINT_INT_H

#include "col/v1/build.h"
#include "col/v1/conn/conn.h"
#include "col/scope/scope.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/restrict.h"

/*
 * col/v1/maint/maint.c - promotion, merge, VACUUM, the maintenance worker and the SQL functions of sift_col indexes.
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
/* the inputs a merge of nparticipants processes opens at once: more are merged in passes, each pass leaving the segments it wrote in the directory for the next */
extern int maint_merge_fanin(int nparticipants);

extern int maint_part_kb;
extern bool maint_force_bounded;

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
extern uint64 maint_pass_bytes;
/* the bytes of overlapping runs one pass of the rewrite writes: sixteen times maintenance_work_mem, the next pass goes on from the directory this one left */
extern uint64 maint_pass_limit(void);
extern uint64 maint_pass_gen;
extern bool maint_after_build;
extern bool maint_redecided;

extern const SiftMaintOps maint_col_ops;

#define MAINT_MEM_RATIO	2.1	/* the memory a writer holds for each byte of segment, usually: a partition is under half of the memory a writer may hold */
extern void	maint_use_partitions(Relation index, const SiftDirSnapshot *snap);
extern int	maint_part_kb_for(uint64 bytes);

extern void	maint_keep_overlays(SiftDirSnapshot *snap);
extern bool	maint_is_partition(const SiftSegEntry *e);
extern SbSpans	maint_seg_spans(SiftColSegment *seg);
extern bool	maint_share_superblock(const SbSpans *a, const SbSpans *b, int allowed);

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

extern bool	maint_overlay_set(Relation index, RewriteView *v, bool *take, OverlayEv *ev);
/* The big overlays (merge outputs the size of a partition that meet an older segment) that meet at a key: the ones to merge into pieces disjoint in the key; 0 when fewer meet */
extern int	maint_pick_big_overlays(Relation index, const SiftDirSnapshot *snap, SiftSegEntry *sel);
/* A segment is an overlay when it holds under half of the rows of the largest of the index (the size rule of maint_overlay_set): it is written lean, and gets no net sidecar */
#define maint_is_overlay(rows, largest_rows)	((uint64) (rows) * 2 < (uint64) (largest_rows))
/*
 * The overlays of an index whose order arrays are the choice of the build (order_array_columns 'auto: ..'; one that names them keeps them everywhere, a group walk reads every segment's) keep none (they span the rows of the whole index, as the point directories do) while all of them together, with the one in hand, hold at most
 * a tenth of the rows of the index (the arrays of the larger segments cover at least 0.9 of the values, which the order planner asks, agg/order/shape.c) and no more rows than a walk takes
 * from them in memory (SIFT_CGORD_FREE_CAP of the tightest leaf with an array): past it the walk would read the units, 20 to 70 times the instructions. The rows of the overlays
 * of seg[], the segments of skip (those the step replaces) left out; the rule of maint_is_overlay.
 */
extern void maint_set_unordered(SiftCPaggSpec *spec, const SiftColSchema *schema, uint64 overlay_rows, uint64 index_rows);
extern uint64 maint_overlay_rows(const SiftSegEntry *seg, int n, const SiftSegEntry *skip, int nskip);
/* set by a rule that found the overlays due: the rewrite then takes them alone */
extern bool	maint_overlay_asked;


/* col/v1/maint/scope.c: the fill and the scope segments of a promotion or a refill */
struct SiftScopeFill;
extern SiftColFill *maint_scope_fill_begin(Relation index, MemoryContext cx, uint64 rows, struct SiftScopeFill **sf);

/* The rows a ScopeRun takes in one step */
#define SCOPE_RUN_SLICE	1024
typedef struct ScopeRun ScopeRun;
extern ScopeRun *maint_scope_run_begin(Relation index, struct SiftScopeFill *sf, MemoryContext parent);
extern void maint_scope_run_end(ScopeRun *run);
extern void maint_scope_run_batch(ScopeRun *run, const SiftColBatch *b);
extern void maint_scope_run_add(ScopeRun *run, const SiftColBatch *b, uint32 from, uint32 to);
extern void maint_scope_run_sort(ScopeRun *run, const SiftColBatch *b, uint32 from, uint32 to, SiftColSorter **sorter, uint64 *count);
extern int	maint_scope_run_write(ScopeRun *run, SiftWriteTarget *wt, SiftColFill *fill, uint64 index_rows, int format, SiftSegEntry *out);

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

extern bool maint_out_full(SiftColSegWriter *w, Size budget, Size inputs_held, uint64 rows_done, uint64 live_rows, bool open);
extern int maint_merge_parts(uint64 live_bytes, uint64 live_rows, uint64 part_bytes, bool key_cut);
extern int maint_merge_segments(Relation index, const SiftColSchema *schema, const SiftCcPolicy *policy, const SiftCPaggSpec *pagg, const SiftSegEntry *in, int n,
								 int format, SiftColFreezeFn freeze, void *freeze_arg, uint64 part_bytes, int window_parts, const MergeSlice *slice);

/* col/v1/maint/merge_window.c: the units of the inputs of a merge that are decoded at a time */
typedef struct MergeWindow MergeWindow;
extern MergeWindow *maint_window_begin(MemoryContext cx, const SiftColSchema *schema, int inputs, Size budget);
extern SiftColBatch *maint_window_take(MergeWindow *w);
extern void maint_window_add(MergeWindow *w, SiftColBatch *b, uint32 sb);
extern SiftColBatch *maint_window_rows(MergeWindow *w, uint32 sb);
extern void maint_window_written(MergeWindow *w);
extern void maint_window_discard(MergeWindow *w, SiftColBatch *b);
extern Size maint_window_peak(const MergeWindow *w);
extern MemoryContext maint_window_context(const MergeWindow *w);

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

extern uint64 maint_part_count(uint64 live_bytes, uint64 part_bytes, bool key_cut);
/* Picks the next step of the pass into take and rs: false when every partition of the pass is rewritten */
extern bool maint_roll_pick(const RewriteView *v, bool *take, RollStep *rs);
extern void maint_roll_merge(Relation index, const SiftSegEntry *sel, int n, const RollStep *rs);
extern bool maint_scope_merge_step(Relation index, bool force);
extern bool maint_segs_roots(const SiftSegEntry *in, int n);
extern bool maint_scope_refill(Relation index, bool report);
extern bool maint_scope_refill_due(Relation index);
extern bool maint_scope_merge_due(Relation index, bool force);

extern uint32	maint_floor_rows(Relation index);

extern bool	maint_rows_sparse(uint64 rows, uint64 sbs, uint32 unit);

extern bool	maint_unit_floor_applies(uint32 unit, uint64 rows, uint64 sbs);

extern SiftStepResult	maint_promote_next(Relation index, bool propagate, uint64 *busy);

extern uint32	maint_dirty_units(SiftColSegment *seg);

extern void	maint_net_refresh(Relation index);

extern RewriteView *	maint_view_open(Relation index, const SiftDirSnapshot *snap, MemoryContext cx);
extern void	maint_mark_key_overlap(Relation index, RewriteView *v);
extern bool	maint_key_meets(const RewriteView *v, int i);
extern void	maint_seg_key_range(SiftColSegment *seg, int leaf, int64 *lo, int64 *hi);

/* col/v1/maint/merge_pick.c: the segments a merge or a rewrite takes, and the end state of an index */
extern int	maint_pick_merge(Relation index, const SiftDirSnapshot *snap, bool force, SiftSegEntry *sel);
extern int	maint_pick_rewrite(Relation index, const SiftDirSnapshot *snap, SiftSegEntry *sel, bool *cut, bool *paced, RollStep *rs);
extern bool	maint_merge_settled(Relation index, const SiftSegEntry *sel, int n);
extern void	maint_merge_settles(Relation index, const SiftSegEntry *in, int nin, const SiftSegEntry *out, int nout);
extern void	maint_segs_settle(Relation index, const SiftSegEntry *out, int nout);
extern uint64	maint_merge_par_bytes(void);

extern SiftStepResult	maint_merge_next(Relation index, bool force, SiftMergeGoal goal, bool propagate, uint64 *busy);

extern bool	maint_is_col(Relation index);

extern void	maint_bulkdelete_immutable(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);

extern void	maint_vacuum_log(IndexVacuumInfo *info);

/* col/v1/maint/dvfold.c: the deletion records of the tombstone log (core/v1_col/tomb/dv.h) in VACUUM, the fold and the steps that replace segments */
typedef struct DvSettle DvSettle;
extern DvSettle *sift_col_dv_settle_begin(Relation index);
/* May the record (its slots, n of them) leave the log: its transaction aborted, its segment is gone, or every row it names is cleared */
extern bool sift_col_dv_settled(DvSettle *st, const SiftTomb *slots, uint32 n);
extern uint32 sift_col_dv_record_keys(DvSettle *st, const SiftTomb *slots, uint32 n, SiftKey **keys);
extern void sift_col_dv_settle_end(DvSettle *st);
/* Is the head of a record of a transaction that committed before every snapshot */
extern bool sift_col_dv_foldable(const SiftTomb *head, TransactionId horizon);
/* Clears the rows of the records that are, and returns how many it cleared; the maintenance lock is held, and a standby has been told of the newest transaction */
extern uint64 sift_col_dv_fold(Relation index, SiftTombLog *log, TransactionId horizon);
extern void	maint_bulkdelete_tomb(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);
extern void	maint_bulkdelete_wbuf(Relation index, const SiftSegEntry *e, IndexBulkDeleteCallback cb, void *cb_state, IndexBulkDeleteResult *stats);

extern void	maint_reap_overflow(Relation index, Relation heap);
extern void	maint_roots_verify(Relation index, Relation heap);

extern bool	maint_vacuum_truncates(Relation index);



extern const char *	maint_rewrite_due(Relation index);
extern bool	maint_rewrite_all(const char *why);
/* the reasons that only a rewrite of the whole index serves: the status of the index asks for a REINDEX for them */
extern bool	maint_reindex_wanted(const char *why);
/* the backends that read the open write buffer decoded rows that cost more than its promotion (the worker started for it seals and promotes) */
extern bool	maint_wbuf_read_due(Relation index);
extern bool	maint_wbuf_share_due(Relation index);
extern void	maint_buffer_request(Relation index);

#endif