#ifndef SIFT_TBL_F2_COL_DELTA_H
#define SIFT_TBL_F2_COL_DELTA_H

#include "core/f2/col_delta/col_delta.h"
#include "core/store/delta.h"

#include "table/f2/tbl.h"

/* The record an UPDATE would make, or why it makes none */
typedef struct SiftColDeltaPlan
{
	SiftColDeltaReason reason;
	SiftColDeltaTarget target;
	uint64		part_id;
	uint64		manifest_gen;
	uint8		key_lo[SIFT_BOUND_BYTES];
	int			nchanged;
	bool		summarizing;	/* a changed attribute is one of a summarising index (BRIN), which takes the new values at the same address (TU_Summarizing) */
	uint8		flags;
	SiftColDeltaCol cols[SIFT_COL_DELTA_MAX_COLS_PER_REC];
} SiftColDeltaPlan;

typedef struct SiftColDeltaChainOut SiftColDeltaChainOut;

/* The parts of the entry that hold a record a compaction at the horizon would fold, added to gens (no duplicate); the new count. VACUUM names them to the compaction */
extern int	sift_col_delta_fold_gens(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, FullTransactionId horizon, bool fold_short, uint64 *gens, int ngens);

/* The ops of a reader that is not a table scan: the visibility of a record is its own to say */
extern void sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid));

/* The overlay of one part of the entry for the snapshot of vis; NULL when the entry has no chain or the snapshot sees no patch of the part */
extern uint64 sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const struct SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);

/*
 * What a scan or a point fetch keeps of the column deltas: the map of the part it reads now, for its snapshot. attach lays the patches of a granule the scan loaded over the cells
 * the granule decodes (a part of a partition without a chain costs one branch, a clean granule one bit test). Everything is allocated in cx, which the scan deletes with itself.
 */
typedef struct SiftColDeltaScan SiftColDeltaScan;
extern const struct SiftPlanSnapshot *sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const struct SiftPlanSnapshot *view);

/*
 * What a cache of the records of a chain remembers of the chain it read: its last page and the prefix of records it saw there. Earlier pages are immutable once linked. read visits that page from the
 * byte it was seen to, and every page after it, oldest first, and says whether the chain is the watch's with pages added; r holds what set needs to make the watch cover the chain, until release.
 */
typedef struct SiftColDeltaHeadSeen
{
	uint64		gen;
	uint32		used;
	uint32		sum;			/* of its records */
	uint16		chain_pages;
	BlockNumber prev_blk;
} SiftColDeltaHeadSeen;

typedef struct SiftColDeltaWatch
{
	BlockNumber manifest_blk;
	uint64		manifest_gen;
	BlockNumber tail_blk;
	BlockNumber delta_head_blkno;
	int			npages;
	BlockNumber blk;
	SiftColDeltaHeadSeen head;
} SiftColDeltaWatch;

typedef struct SiftColDeltaWatchRead
{
	BlockNumber manifest_blk;
	uint64		manifest_gen;
	BlockNumber tail_blk;
	BlockNumber delta_head_blkno;
	char	   *last;			/* the newest page read */
	BlockNumber last_blk;
	uint64		skipped_bloom;	/* the attributes of the pages the prune left out of this read */
} SiftColDeltaWatchRead;

extern SiftColDeltaWriters sift_col_delta_writers_of(Relation rel, const SiftF2Loc *loc, uint64 tid, const SiftColDeltaOps *ops);
/* The writer and the command of the latest patch of the row that its writer did not abort */

typedef struct SiftColDeltaGc
{
	bool		gone;
	uint64		bytes_written;
} SiftColDeltaGc;

extern SiftColDeltaGc sift_col_delta_gc(Relation rel, uint64 part_id, const uint8 *key_lo, FullTransactionId oldest_fx);
extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);

#endif							/* SIFT_TBL_F2_COL_DELTA_H */
