/*
 * col/f2/col_delta/idx.h - the column delta chain (SIFT_PT_COL_DELTA, table/f2/col_delta/col_delta.h) of a sift_col index: an UPDATE that does not change what the index holds
 * of a row, or changes a few leaves of it, appends a record that names the row by its place in its part (part, granule, row) and holds its new heap address (SIFT_CD_ATT_TID_REMAP, a
 * column of its own: attribute 0) and the new cells of the leaves that changed (attribute = leaf + 1), instead of ending the row's entry and writing a new one. A UNIQUE index rejects
 * column deltas when any key leaf changes (so the new key is checked as a new entry), while admitting TID-only and INCLUDE-only updates.
 *
 * This file holds what needs no server: the records a trigger writes, the map of the address changes a snapshot sees (what a vacuum and a delete find a row by), the patch of the views and
 * the addresses of a granule a scan decoded, and the exceptions a patched leaf is given so that no zone, dictionary or chunk filter of the part decides for it. f2_col_delta_srv.c holds the
 * server side: the chain read for a partition, the hooks of the scan, the locate, the stage of the transaction.
 *
 * What a row has at a snapshot is the part's value patched by the records the snapshot sees (the newest of each column wins): before the record commits the row has its old address and
 * values, after it the new ones, and a rolled back writer leaves nothing. A vacuum offers the callback the newest committed address of a row, never the one it had, so that the heap
 * reclaims the old tuple and the row stays; a delete finds a row by its newest address, and an address a row has left is no row of the index however it is reused by the heap.
 */
#ifndef SIFT_COL_F2_COL_DELTA_IDX_H
#define SIFT_COL_F2_COL_DELTA_IDX_H

#include "postgres.h"
#include "core/store/delta.h"

#include "col/f2/col_delta/diff.h"
#include "col/f2/sink/sink.h"
#include "col/f2/vacuum/vm.h"
#include "col/granule/granule.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"

/* ---- the records ---- */

/* Decode one cell from a whole-leaf replacement payload; returns false on truncated/corrupt input. */
typedef void (*SiftCdGroupCellFn) (uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *ctx);

extern void sift_cdi_walk_group(const SiftColDeltaPatch *p, SiftCdGroupCellFn fn, void *ctx);

/* ---- the address changes of a chain ---- */

typedef struct SiftCdRemap
{
	uint64		part_gen;
	uint32		granule_id;
	uint16		row;
	uint64		new_tid;
	uint32		seq;			/* the place of the change in the chain: of two rows that were given one address by the heap in turn, the greater has it now */
} SiftCdRemap;

/* What the address changes of a part, or of a granule of it, say of the heap blocks of the new addresses: their range and the bloom of their blocks (sift_tid_block_bit) */
typedef struct SiftCdSummary
{
	uint64		part_gen;
	uint32		granule_id;		/* the summary of a part: 0 */
	BlockNumber blk_min;
	BlockNumber blk_max;
	uint64		blk_bloom;
	int			first;			/* the entries of slot it sums: [first, first + n) */
	int			n;
} SiftCdSummary;

/*
 * The newest address change of each row the writers the ops accept made, found by the row or by the address it has now: by search of the arrays, and by a hash of each when there are more
 * than SIFT_CD_REMAP_HASH_MIN of them. parts and grans sum the changes of each part and of each granule (the same order as slot).
 */
typedef struct SiftCdRemapMap
{
	int			n;
	SiftCdRemap *slot;			/* ascending by (part_gen, granule, row) */
	SiftCdRemap *by_new;		/* ascending by (new_tid, seq) */
	uint32	   *slot_ht;		/* the place in slot of the change of a row, plus one; NULL for few changes */
	uint32	   *new_ht;			/* the place in by_new of the change that made an address, plus one */
	uint32		ht_mask;
	int			nparts;
	SiftCdSummary *parts;
	int			ngrans;
	SiftCdSummary *grans;
} SiftCdRemapMap;

#define SIFT_CD_REMAP_HASH_MIN	16

/* NULL when the chain has none; ops->visible says which writers count (a vacuum and a delete: the committed ones and the transaction itself) */
extern SiftCdRemapMap *sift_cd_remap_build(const SiftColDeltaChain *chain, const SiftColDeltaOps *ops);

/* The live published row of an index that still holds tid (skipping rows whose address already moved in a column delta chain) */
struct SiftF2Loc;
struct SiftF2Store;

#ifndef SIFT_S49_STANDALONE
struct F2Scan;
struct SiftColSchema;
typedef struct SiftCdiScan SiftCdiScan;

/* The overlay of one part a reader keeps, built in cx: a scan keeps one, and each cursor of an ordered scan one of its own, so that a merge of parts builds the overlay of each part once */
typedef struct SiftCdiMapSlot
{
	uint64		part_id;
	uint64		part_gen;
	bool		built;			/* map is the overlay of the part (NULL: the snapshot sees no patch of it) */
	SiftColDeltaPartMap *map;
	MemoryContext cx;
} SiftCdiMapSlot;

/*
 * The exceptions of the part (exc, *nexc of them) as the scan of the snapshot must read them: with an exception for every granule whose leaf a predicate reads and a patch of the chain changes.
 * Called for each part a scan reads, before its predicates are judged on its zones, dictionaries and chunks.
 */
extern const SiftColPred *sift_cdi_point_pred(Relation rel, const struct F2Scan *s);

/* The patches the snapshot sees of granule g laid over its decoded views and addresses; true when an address changed, so that the granule's range of addresses does not tell it holds no pending delete */
extern bool sift_cdi_map_patch(const SiftColDeltaPartMap *map, const struct SiftColSchema *schema, uint32 g, ColView *views, uint64 *tids, int n, MemoryContext cx);

/* The addresses of granule g as the snapshot sees them, for a decision taken before any column is decoded; whether the chain moved a row of g, so that the range of addresses of g is not the range of its rows */
extern void sift_cdi_map_remap_tids(const SiftColDeltaPartMap *map, uint32 g, uint64 *tids, int n);
extern bool sift_cdi_map_remaps(const SiftColDeltaPartMap *map, uint32 g);
/* The column deltas of granule g of the part map, NULL when none changes a value of it */
extern const SiftColDeltaGranMap *sift_cdi_map_granule(const SiftColDeltaPartMap *map, uint32 g);

/*
 * The update of a row of the index from oldt (at old_tid) to newt as a record of the chain, when the row is in a part, none of its key or partial-index columns changed, its leaves that changed
 * are few and the chain has room: the new version's entry, which aminsert staged, is withdrawn from the stage (it is not written) and the old version's entry stays, at the new address
 * from the record's commit. False when the update takes the way of a tombstone and a new entry.
 */
extern bool sift_cdi_stage_update(bool queued, const SiftF2DiffEnv *env, struct SiftTxnStage *st, HeapTuple oldt, HeapTuple newt, uint64 old_tid, bool index_unchanged);
extern void sift_cdi_flush_remapped_delete(Relation index, struct SiftTxnStage *st, uint64 tid);

/* A concurrent validation's lookups of the addresses the index holds, for the reference snapshot: the moves it sees, kept per partition within work_mem until end */
struct SiftCdRemapCache;
typedef struct SiftCdiValidation SiftCdiValidation;
extern SiftCdiValidation *sift_cdi_validation_begin(Snapshot snapshot);
extern void sift_cdi_validation_end(SiftCdiValidation *c);
extern bool sift_cdi_validation_holds(Relation index, SiftCdiValidation *c, uint64 tid);

/*
 * aminsert is told that an UPDATE that is not HOT changed no column of the index (indexUnchanged): the row trigger of track_changes, which stages the update as a record of the chain, then
 * writes the new address of the row and nothing else, without reading a column of either version. The note is of the new version's address and lasts until its trigger takes it or the transaction ends.
 */
extern void sift_f2_track_note_unchanged(Relation index, ItemPointer new_tid);

/* The overlay of the part of the partition for the snapshot xc stands for, in the current memory context; NULL when the partition has no chain or the snapshot sees no patch of it (f2_col_delta_srv.c) */
typedef struct SiftDeltaPart
{
	Relation	rel;
	const SiftPartitionEntry *entry;
	const SiftPartTailView *tail;
	uint64		version;
	const SiftPart *part;
	SiftXidCache *xc;
	const SiftColDeltaMapObserver *observer;
} SiftDeltaPart;

extern const SiftDeltaOps sift_f2_delta_ops;
extern SiftColDeltaPartMap *sift_cdi_part_map(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 snap_manifest_ver, const SiftPart *part,
											  SiftXidCache *xc, const SiftColDeltaMapObserver *observer);

/* The part context owns the returned map until the scan advances. */
static inline SiftColDeltaPartMap *
sift_cdi_snapshot_map(SiftDeltaPart part)
{
	SiftDeltaReader reader = {.snapshot = part.xc->snap};

	sift_f2_delta_ops.open(&reader, &part);
	return reader.source;
}

/* The address changes of the committed writers and the transaction itself in the partition's chain; NULL when the partition has none (f2_col_delta_srv.c) */
extern SiftCdRemapMap *sift_cdi_remap_load(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver);
#endif

/* ---- what a scan lays over a part ---- */

/*
 * The cells and addresses of the n rows of a granule a scan decoded, patched with what the snapshot sees of the granule: tids[row] is the new address, the decoded leaves (views[leaf].isnull
 * not NULL) the new cells, copied into cx before they are written (the arrays the scan decoded are not changed). ncols: the leaves of the index.
 */
typedef void (*SiftCdLoadLeavesFn)(void *ctx, const int *leaves, int nleaves);
extern void sift_cdi_patch_granule(const SiftColDeltaGranMap *gm, int ncols, const int16 *parent, ColView *views, uint64 *tids, int n, MemoryContext cx,
								   SiftCdLoadLeavesFn load_leaves, void *load_ctx);

/* Only the addresses: tids[row] is the address the chain gave the row (what a TID bridge and a pending delete name it by) */
extern uint64 *sift_cdi_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, const SiftColDeltaGranMap *gm);
extern void sift_cdi_remap_tids(const SiftColDeltaGranMap *gm, uint64 *tids, int n);

/* Whether the chain gave an address to a row of the granule (NULL: no patch of it): the addresses the part holds are not those a pending delete names its rows by */
static inline bool
sift_cdi_gran_remaps(const SiftColDeltaGranMap *gm)
{
	return gm != NULL && (gm->attnum_bloom & sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0;
}

#endif							/* SIFT_COL_F2_COL_DELTA_IDX_H */
