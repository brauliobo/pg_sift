#ifndef SIFT_TBL_F2_COL_DELTA_H
#define SIFT_TBL_F2_COL_DELTA_H

#include "core/f2/col_delta/col_delta.h"
#include "core/store/delta.h"

extern const SiftDeltaWriterOps sift_delta_writer;
#include "table/f2/tbl.h"

/* ---- the server side (f2_col_delta_io.c) ---- */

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

/* loc: the row as sift_f2_locate_cached found it; old and new: the row now and as the UPDATE leaves it */
extern void sift_col_delta_plan(Relation rel, SiftF2Store *store, const SiftF2Loc *loc, TupleTableSlot *old, TupleTableSlot *new, SiftColDeltaPlan *plan);

/* Encodes the planned record and stages it for the (sub)transaction; the row lock's mark is the caller's. A stage the record would fill is written first, so a fallback never moves the row being updated */
extern void sift_col_delta_stage_plan(Relation rel, const SiftColDeltaPlan *plan, CommandId cid);

/* The stage's host hook (SiftTxnStage.host_event): rolls back, hands over, normalizes and writes the records */
extern void sift_col_delta_stage_event(Relation rel, SiftTxnStage *st, SiftStageEvent ev, SubTransactionId sub, SubTransactionId parent);

/* The generations of the parts, ascending, and the status of a transaction as of the horizon of a pass (ctx: its SiftXidHorizonCache), for the engine's fold and drop */
extern uint64 *sift_col_delta_sorted_gens(const SiftPartDesc *parts, int nparts);
extern SiftHorizonStatus sift_col_delta_horizon_status(void *ctx, TransactionId xid, FullTransactionId *fxid);

typedef struct SiftColDeltaChainOut SiftColDeltaChainOut;
extern void sift_col_delta_chain_out_free(SiftColDeltaChainOut *o);
extern SiftColDeltaChainOut *sift_col_delta_chain_out_begin(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor);
extern void sift_col_delta_chain_out_feed(SiftColDeltaChainOut *o, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next,
										  const SiftColDeltaRemap *remap);

/* The entry of a partition as the manifest has it now */
extern SiftPartitionEntry sift_col_delta_fresh_entry(Relation rel, uint64 part_id, const uint8 *key_lo);

/* The parts of the entry that hold a record a compaction at the horizon would fold, added to gens (no duplicate); the new count. VACUUM names them to the compaction */
extern int	sift_col_delta_fold_gens(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *parts, int nparts, FullTransactionId horizon, bool fold_short, uint64 *gens, int ngens);

/* The pages a batch takes when its records are put on pages of their own */
extern uint32 sift_col_delta_batch_pages(const SiftColDeltaBatch *b);

/* The fold of a partition's records into its compaction (SiftCompactFold, col/f2/compact/compact.h): installed once, when the table access method is loaded */
extern void sift_col_delta_fold_install(void);

/* The attributes no patch may change: the sort key's and those of an attribute with more than one leaf (SiftTblF2Extra.protected_attrs) */
extern Bitmapset *sift_col_delta_protected_attrs(Relation rel, const SiftF2Store *store);

extern void sift_col_delta_ops_init(SiftColDeltaOps *ops, SiftTblVis *vis);

/* The ops of a reader that is not a table scan: the visibility of a record is its own to say */
extern void sift_col_delta_ops_make(SiftColDeltaOps *ops, void *ctx, bool (*visible) (void *ctx, TransactionId xmin, CommandId cid));

/* The chain of the partition entry as the manifest the caller holds names it; false when it has none. snap_manifest_ver: the manifest version of a scan, 0 for none */
extern bool sift_col_delta_load_chain(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftColDeltaChain *chain);
extern const char *sift_col_delta_safe_cddir_entries(Relation rel, uint64 part_id, uint64 snap_manifest_ver, const SiftColDeltaAnchor *anchor,
													  struct SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir);

/* The overlay of one part of the entry for the snapshot of vis; NULL when the entry has no chain or the snapshot sees no patch of the part */
extern uint64 sift_col_delta_part_att_bloom(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftPartDesc *part, SiftTblVis *vis, uint64 manifest_ver, uint64 inputs);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map(Relation rel, const SiftPartitionEntry *entry, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);
extern SiftColDeltaPartMap *sift_col_delta_load_part_map_view(Relation rel, const SiftPartitionEntry *entry, const struct SiftPartTailView *tv, uint64 part_gen, uint32 ngranules, SiftTblVis *vis, uint64 snap_manifest_ver);

/*
 * What a scan or a point fetch keeps of the column deltas: the map of the part it reads now, for its snapshot. attach lays the patches of a granule the scan loaded over the cells
 * the granule decodes (a part of a partition without a chain costs one branch, a clean granule one bit test). Everything is allocated in cx, which the scan deletes with itself.
 */
typedef struct SiftColDeltaScan SiftColDeltaScan;
extern SiftColDeltaScan *sift_col_delta_scan_begin(Relation rel, SiftTblVis *vis, MemoryContext cx, bool point_lookup);
extern const struct SiftPlanSnapshot *sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const struct SiftPlanSnapshot *view);
extern void sift_col_delta_scan_set_tail(SiftColDeltaScan *ds, const SiftPartitionEntry *e, const struct SiftPartTailView *tv, uint64 manifest_ver);
extern void sift_col_delta_scan_reset(SiftColDeltaScan *ds);

/* The attributes the scan reads (sift_cd_att_bit of each): the map leaves out the pages that patch none of them, and the row address changes always. Before the first map; none set: every attribute */
extern void sift_col_delta_scan_set_attnums(SiftColDeltaScan *ds, uint64 attnum_bloom);

extern void sift_col_delta_scan_attach(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, SiftF2GranuleBuf *gb);

/* The patches of the granule the scan's snapshot sees, NULL for none: the map of the part is read once for the scan and stays while its granules change; the granule is not touched */
extern const SiftColDeltaGranMap *sift_col_delta_scan_granule(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2PartPin *pin, uint32 granule_id);
extern bool sift_col_delta_scan_point(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2GranuleBuf *gb, uint64 manifest_ver, const SiftColDeltaGranMap **map);
extern const SiftColDeltaGranMap *sift_col_delta_scan_map(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2GranuleBuf *gb);

/* The map the last sift_col_delta_scan_map read from, which owns the granule map it returned: a holder that outlives the next call takes a reference of it */
extern SiftColDeltaPartMap *sift_col_delta_scan_part_map(const SiftColDeltaScan *ds);

/*
 * The map of the whole of part_gen for the snapshot of vis, from the cache of the maps of the parts the backend has read (f2_col_delta_mapcache.c): the one an earlier statement made, with the records
 * the chain gained since over it. False when the cache cannot answer (the chain is short, a writer of a record is not settled for the snapshot, the map does not fit the budget): the caller reads the
 * chain. A part the cache has no map of yet is read and kept, leaving out the pages that patch none of the attributes of attnum_bloom (0: every attribute); a later ask for an attribute those pages
 * patch reads them. The map is a new reference, NULL when no record patches the part.
 */
/* The settled map covers scope and its snapshot-specific tail covers granule. PG_UINT32_MAX means the whole part. */
extern bool sift_col_delta_mapcache_get(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *view_tail, uint64 ver, uint64 part_gen, uint32 ngranules, uint32 granule, uint32 scope,
										SiftTblVis *vis, uint64 attnum_bloom, SiftColDeltaPartMap **map, bool *settled);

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

typedef bool (*SiftColDeltaPageVisit) (void *arg, BlockNumber blk, const char *page, uint32 from_used);

extern void sift_col_delta_watch_reset(SiftColDeltaWatch *w);
extern bool sift_col_delta_watch_matches(const SiftColDeltaWatch *w, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a);
extern bool sift_col_delta_watch_read(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a,
									 const struct SiftColDeltaDirEntry *entries, uint64 manifest_ver, const SiftColDeltaWatch *w, const SiftColDeltaPrune *prune, SiftColDeltaPageVisit visit, void *arg,
									  SiftColDeltaWatchRead *r);
extern bool sift_col_delta_watch_read_safe(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a, const SiftColDeltaWatch *w, const SiftColDeltaPrune *prune, SiftColDeltaPageVisit visit, void *arg,
										   SiftColDeltaWatchRead *r);
extern void sift_col_delta_watch_set(SiftColDeltaWatch *w, const SiftColDeltaAnchor *a, const SiftColDeltaWatchRead *r);
/* ... or cover the first npages of the chain only, the last of them (block blk, head a copy) to byte used of its data */
extern void sift_col_delta_watch_cover(SiftColDeltaWatch *w, const SiftColDeltaWatchRead *r, int npages, BlockNumber blk, const char *head, uint32 used);
extern void sift_col_delta_watch_release(SiftColDeltaWatchRead *r);

/* The writers of the patches of the row, as ops judge them (sift_col_delta_writers_add) */
extern SiftColDeltaWriters sift_col_delta_writers_of(Relation rel, const SiftF2Loc *loc, uint64 tid, const SiftColDeltaOps *ops);
/* The writer and the command of the latest patch of the row that its writer did not abort */

/* A modify of the row: what its latest patch makes of it for the statement cid and the snapshot, and the acknowledgement of EvalPlanQual */
extern SiftColDeltaVerdict sift_col_delta_modify_verdict(Relation rel, const SiftF2Loc *loc, uint64 tid, CommandId cid, Snapshot snap);
extern SiftColDeltaLast sift_col_delta_latest_of(Relation rel, const SiftF2Loc *loc, uint64 tid);

/* VACUUM: the oldest writer of the chain of the entry (invalid with none), the removal of a chain that holds nothing a snapshot could need (a chain that holds some is rewritten onto fewer pages), and the check of the manifest */
extern FullTransactionId sift_col_delta_min_xid(Relation rel, const SiftPartitionEntry *entry);
typedef struct SiftColDeltaGc
{
	bool		gone;
	uint64		bytes_written;
} SiftColDeltaGc;

extern SiftColDeltaGc sift_col_delta_gc(Relation rel, uint64 part_id, const uint8 *key_lo, FullTransactionId oldest_fx);
extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);

#endif							/* SIFT_TBL_F2_COL_DELTA_H */
