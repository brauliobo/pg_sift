/*
 * col/f1/build.h - the build of a sift_col index in two files: col/f1/build/build.c turns the rows of heap pages into
 * batches and the batches into segments (a ColBuild is one participant) and runs the serial build; col/f1/build_par.c shares the
 * superblocks of the table between the participants of a parallel build.
 */
#ifndef SIFT_COL_BUILD_H
#define SIFT_COL_BUILD_H

#include "access/genam.h"
#include "datatype/timestamp.h"
#include "nodes/execnodes.h"
#include "port/atomics.h"
#include "storage/s_lock.h"
#include "utils/snapshot.h"

#include "col/f1/am.h"
#include "col/f1/enc/enc.h"
#include "col/f1/seg/seg.h"

#define SIFT_COL_PHASE_SCAN		2
#define SIFT_COL_PHASE_WRITE	3

/* The runs a key_cut build keeps before it merges some: they overlap in the key and the merge that ends the build opens them all, so this bounds its memory, not the directory */
#define SIFT_COL_BUILD_RUNS		121
#define SIFT_BUILD_SOURCE_AUTO	0
#define SIFT_BUILD_SOURCE_HEAP	1
extern PGDLLIMPORT int sift_col_build_source;
extern void sift_col_build_define_gucs(void);
/* The workers a build through a btree may have (the participants take ranges of the key; col/f1/build/btree_par.c) */
#define SIFT_COL_BTREE_WORKERS	15

typedef struct ColBuild ColBuild;

extern Size sift_colb_budget(int nslots);
extern void sift_colb_init_meta(Relation index);

/*
 * A segment is cut when its writer holds more than budget bytes. segs: NULL, the build keeps its segments in an array that grows; else the entries of a participant of a parallel build,
 * segcap of them (sift_colb_segs_bound). shared: a participant of a parallel build, which writes through a SHARED target and takes the generations of its
 * segments from the metapage; the rows and heap blocks it did go to the progress of the leader.
 */
/* What the formula of the design notes looked at in the strings of an index being built, by kind and leaf (past the first SIFT_COL_SCAN_LEAVES none), summed over its participants: [0] the LZ4 chosen, [1] the zstd kept */
#define SIFT_COL_SCAN_LEAVES	64
typedef struct ColScanAcc
{
	slock_t		mutex;
	SiftCcScanSum sum[SIFT_SCAN_KINDS][SIFT_COL_SCAN_LEAVES][2];
} ColScanAcc;

/* The segments the build wrote, in the order of the directory: valid until it is freed */
extern int sift_colb_segs_bound(Relation index, uint32 nsbs);
/*
 * Publishes the segments of a build in the directory, ordered by their first superblock. stamped: the build ran under the lock that holds the writers out
 * (not CONCURRENTLY) of an index with track_changes, so every transaction that inserted a row it read has finished: the segments say that every inserter is before the
 * next xid (SIFT_SEG_XSTAMP). A row the building transaction itself inserted is of an xid below it too, and no snapshot has an xmin above that xid before it commits.
 */
extern void sift_colb_publish(Relation index, SiftSegEntry *segs, int nsegs, bool stamped);

/* The merge of the segments of a parallel build by the participants, each a slice of the key range (col/f1/build_par.c); false: no worker could be launched, the caller merges alone */
extern bool sift_colp_merge(Relation index, const SiftSegEntry *in, int n, int nworkers, int nslices, TimestampTz start, bool partitions);

/* The peak of the memory the build holds is noted where it grows (a batch, a run, a unit); a release library does not look */
#ifdef SIFT_TESTING
extern void sift_colb_peak_note(void);
#else
#define sift_colb_peak_note() ((void) 0)
#endif

#ifdef SIFT_TESTING
/*
 * The superblock (1 = the first) whose participant fails (0 = none); kB the writer of a segment holds before the segment is cut (0 = by maintenance_work_mem)
 */
extern PGDLLIMPORT char sift_test_col_open_stats[256];	/* what the last build by open units did */
extern PGDLLIMPORT int sift_test_col_merge_workers;	/* workers that merge the segments of a parallel build (-1 = those that built them, 0 = the leader alone) */
extern PGDLLIMPORT int sift_test_col_build_source_used;
extern PGDLLIMPORT int sift_test_col_build_spill_said;	/* 1: the NOTICE of the last build's choice said that the segment writer sorts entries on temporary files */
extern PGDLLIMPORT int sift_test_col_choose_mutant;
extern PGDLLIMPORT int sift_test_col_build_btree;	/* the build by a btree on the key (col/f1/build/btree.c): 0 the chooser decides, 1 whenever a btree can, -1 never */
extern PGDLLIMPORT int sift_test_col_btree_entries;	/* entries of the btree the last build read, tuples it found visible and heap blocks it asked for */
extern PGDLLIMPORT int sift_test_col_btree_visible;
extern PGDLLIMPORT int sift_test_col_btree_blocks;
extern PGDLLIMPORT bool sift_test_col_btree_gate_open;	/* a mutant: any btree passes for one that gives the key's order */
extern PGDLLIMPORT int sift_test_col_pick_cache_blocks;	/* heap blocks the cache of the choice holds (-1 = shared_buffers), and what the last choice walked and predicted (col/f1/build/btree_pick.c) */
extern PGDLLIMPORT int sift_test_col_pick_entries;
extern PGDLLIMPORT int sift_test_col_pick_blocks;
extern PGDLLIMPORT int sift_test_col_pick_reads;
extern PGDLLIMPORT int sift_test_col_pick_random;
extern PGDLLIMPORT int sift_test_col_pick_walk_bytes;	/* the bytes the walk of the last choice held: the simulated cache and the keys of the boundaries */
extern PGDLLIMPORT int sift_test_col_pick_spool_bytes;	/* the bytes the last choice estimated the key ranges write */
extern PGDLLIMPORT double sift_test_col_pick_random_us;	/* the costs the choice is made at, in microseconds (-1: measured) */
extern PGDLLIMPORT double sift_test_col_pick_seq_us;
extern void sift_col_btree_test_gucs(void);
#endif

#endif							/* SIFT_COL_BUILD_H */
