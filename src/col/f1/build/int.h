/*
 * col/f1/build/int.h - what the files of the index build share
 * the statics one file of the build calls from another
 */
#ifndef SIFT_COL_BUILD_DIR_INT_H
#define SIFT_COL_BUILD_DIR_INT_H

#include "port/atomics.h"
#include "storage/condition_variable.h"
#include "storage/s_lock.h"
#include "col/f1/build.h"
#include "col/scope/scope.h"

typedef struct ColSpill ColSpill;
typedef struct ColOpen ColOpen;

/* The key ranges a build cuts its rows into (col/f1/build/ranges.c): range i holds the keys above bound[i - 1] up to bound[i], the last the rest and the NULLs; a single range holds one value of the key */
typedef struct ColRanges
{
	int			n;
	int			leaf;			/* the first leaf of the key */
	const SiftColDef *def;
	int64	   *bound;			/* [n - 1] */
	bool	   *single;			/* [n] */
} ColRanges;

#define SCOPE_ROWS_FACTOR	2		/* the rows a scope family is expected to hold for each row of the table, to fit its segments to the directory (a bound: the average is the keys of a member) */

struct ColBuild
{
	Relation	index;
	SiftColRel *r;
	MemoryContext cxt;
	MemoryContext pagecxt;		/* the rows of the current heap page */
	MemoryContext tmpcxt;		/* one tuple */
	SiftWriteTarget *wt;
	Size		budget;			/* memory a segment's writer may hold */
	Size		run_cap;		/* key_cut: the most the rows of a run may take (run_budget) */
	uint64		share;			/* key_cut: the rows the participant is expected to scan */
	uint64		held_rows;		/* key_cut: the rows in held */
	Size		trimmed;		/* key_cut: the bytes the trims of the batches in held freed */
	SiftColBatch *batch;		/* the rows of the current superblock, flushed at the next one */
	MemoryContext heldcxt;		/* the batches in held */
	List	   *held;			/* an index with the option key_cut: the batches of the superblocks since the last run, written sorted by the key as a segment when they pass the budget, and at the end (col/f1/order/order.c) */
	SiftColSegWriter *w;
	SiftColFill *fill;				/* an index with connections or scopes: the found flags of every segment are filled from the parent tables (col/f1/conn/conn.h), and the stamps of the scopes written (col/scope/scope.h) */
	MemoryContext wcxt;			/* the writer of the current segment: freed with it */
	SiftColRow *rows;			/* the current page, deep copies */
	int			nrows;
	int			maxrows;
	BlockNumber page;
	SiftSegEntry *segs;
	uint8	   *lvl;			/* key_cut: how many times the rows of segs[i] were merged (a run is level 0) */
	uint32		aim;			/* key_cut: the aim of the units of the runs, which the merges of them keep */
	ColOpen    *open;			/* key_cut: the rows go to an open unit for each range (col/f1/build/open.c) */
	ColSpill   *spill;			/* key_cut: the rows go to a file for each range of the key (col/f1/build/spill.c) */
	uint64		spill_run_rows;	/* the rows of a run of the ranges: those the first run held, or what fits the run cap of them */
	uint32		spill_aim;		/* the aim of the units of the runs of the ranges: the first run's, whose batches held a superblock's rows */
	int64	   *ksample;		/* key_cut: the sorted keys of the rows of superblocks spread over the table, taken before the scan (col/f1/build/spill.c) */
	uint32		nksample;
	uint32		unit_base;		/* the unit the next run of the ranges starts at */
	bool		spill_final;	/* the ranges are being read back */
	bool		spill_tried;	/* the first full run decided whether the build goes by ranges */
	Oid			btree;			/* key_cut: the btree the heap is read through, in the order of the key (col/f1/build/btree.c) */
	int			nsegs;
	int			segcap;			/* the entries segs has room for */
	bool		segs_fixed;		/* segs is a participant's array in shared memory: it does not grow */
	int			maxruns;		/* key_cut: the runs the build keeps before it merges some (the merge that ends it opens them all) */
	bool		shared;			/* a participant of a parallel build */
	uint64		total_rows;		/* the heap's estimate of the rows of the index */
	uint64		entries;		/* the rows this build writes: those of the index, or the entries of a scope (from the sample of its keys) */
	BlockNumber heap_pages;		/* the pages of the heap when the build began */
	int			nslots;			/* the participants that share the scan */
	uint64		pages_seen;		/* the heap pages this participant has read rows from */
	double		indexed;
	double		reported;
	/* a scope index (col/f1/build/scope.c): the build of the entities feeds the rows of each batch, replicated by the scope keys of their member, to a build of its own for each scope */
	ColBuild   *scope[SIFT_SCOPE_MAX];
	int			nscope;
	struct SiftScopeFill *sfill;
	uint32	   *srow;			/* the expansion of the batch in hand: the row of the batch and the scope key of each entry */
	int64	   *skey;
	uint32		scap;
	int			scope_leaf;		/* a scope's build: the derived key leaf; -1 for the build of the entities */
	bool		metagen;		/* the generations of the segments are the metapage's, as a key-cut build's, though the units of the entities are not cut by key */
};

/* A key of the leaf level of a btree, and the entries before it: the boundaries of the ranges of a parallel build */
typedef struct BtBound
{
	Datum		key;
	uint64		before;
} BtBound;

/* The btree a build reads the heap through, what it costs and the keys to split it at (col/f1/build/btree_pick.c) */
/* What a read of the heap costs on its disk, in microseconds (btree_probe.c), and whether it was measured */
typedef struct BtCosts
{
	double		random_us,
				seq_us;
	bool		measured;
} BtCosts;

typedef struct BtPlan
{
	Oid			btree;
	char	   *name;
	BtCosts		cost;
	double		heap_blocks,	/* the blocks of the heap */
				seq_blocks,		/* the blocks it reads in order: the stretches of the heap and the btree's own pages */
				degree,			/* the participants' share of the time of one */
				reads,
				random_reads,
				btree_us,
				spool_us,
				spool_mb,
				break_even_us,	/* the cost of a random read at which both paths take as long */
				room_mb;		/* what the temporary files may take (-1: any size) */
	bool		no_room;		/* the key ranges' files do not fit it: the build would be refused */
	uint64		entries;
	int			nbound;
	BtBound    *bound;
} BtPlan;

/* The rows of the btree to scan: [lo, hi) of the first column, or its NULLs; the units it numbers are unit_base up to unit_limit (0: no limit) */
typedef struct BtRange
{
	bool		has_lo,
				has_hi,
				nulls;
	Datum		lo,
				hi;
	uint32		unit_base,
				unit_limit;
} BtRange;

/* What the walks of the btrees were costed at, once one was walkable: the disk's read costs and the bytes a row takes in the key ranges' files */
typedef struct BtPricing
{
	bool		costed,
				files_priced;
	BtCosts		cost;
	double		row_bytes,
				old_us,			/* in: what the build from the index a REINDEX replaces costs (DBL_MAX: none), and the heap read at its least, whose files are priced only if neither wins */
				heap_floor_us;
} BtPricing;

/*
 * The CPU of a row in each path of a build, in microseconds: the instructions of a row of 13 columns and four path sets (300,000 rows, 3 alternating rounds, perf stat -e
 * instructions:u: 98.9 k, 56.7 k and 27.3 k) over the 11.7 G instructions a second of the lab host (docs/SIZING.md). The heap read with the key ranges' files, the heap read
 * through a btree, the rows of the index a REINDEX replaces merged by key.
 */
#define COLB_HEAP_ROW_US	8.4
#define COLB_BTREE_ROW_US	4.8
#define COLB_OLD_ROW_US		2.3

typedef struct ColOld ColOld;

/* Where the rows of a build come from: the heap (by key ranges when the index is key_cut), the heap in the order of a btree on the key, or the index a REINDEX replaces */
typedef enum ColBuildSource
{
	COLB_HEAP,
	COLB_BTREE,
	COLB_OLD
} ColBuildSource;

/* Shared start gate and tuple counters for parallel F1 col builds (col/f1/build_par.c) */
typedef struct SiftColParGate
{
	pg_atomic_uint32 ready;
	ConditionVariable readycv;
	slock_t		mutex;
	double		reltuples;
	double		indexed;
} SiftColParGate;

#endif