#ifndef SIFT_COL_F2_COL_DELTA_IDX_H
#define SIFT_COL_F2_COL_DELTA_IDX_H
#include "postgres.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/store/ops.h"
#include "col/f2/sink/ext.h"
#include "col/f2/vacuum/ffi.h"
#include "col/granule/granule.h"
#include "core/runtime.h"
#include "table/f2/ffi.h"
#ifndef SIFT_S49_STANDALONE
#include "access/htup.h"
#include "catalog/index.h"
#include "executor/executor.h"
#include "col/f2/f2.h"
typedef struct SiftF2DiffEnv
{
	const SiftF2KeyRange *range;
	Relation	heap;
	Relation	index;
	SiftF2Rel  *f;
	bool		direct;			/* the columns of the index are columns of the table: no predicate, no expression */
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	ExprState  *pred;
	MemoryContext cx;			/* the strings of the cells of the result live here */
} SiftF2DiffEnv;
#endif
typedef void (*SiftCdGroupCellFn) (uint16 leaf_idx, SiftCellKind kind, bool is_elem, uint32 elem_idx, uint32 elem_count, const SiftCell *cell, void *ctx);
extern void sift_cdi_walk_group(const SiftColDeltaPatch *p, SiftCdGroupCellFn fn, void *ctx);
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
#ifndef SIFT_S49_STANDALONE
struct F2Scan;
struct SiftColSchema;
typedef struct SiftCdiScan SiftCdiScan;
typedef struct SiftCdiMapSlot
{
	uint64		part_id;
	uint64		part_gen;
	bool		built;			/* map is the overlay of the part (NULL: the snapshot sees no patch of it) */
	SiftColDeltaPartMap *map;
	MemoryContext cx;
} SiftCdiMapSlot;
extern bool sift_cdi_map_patch(const SiftColDeltaPartMap *map, const struct SiftColSchema *schema, uint32 g, ColView *views, uint64 *tids, int n, MemoryContext cx);
extern void sift_cdi_map_remap_tids(const SiftColDeltaPartMap *map, uint32 g, uint64 *tids, int n);
extern const SiftColDeltaGranMap *sift_cdi_map_granule(const SiftColDeltaPartMap *map, uint32 g);
extern bool sift_cdi_stage_update(bool queued, const SiftF2DiffEnv *env, struct SiftTxnStage *st, HeapTuple oldt, HeapTuple newt, uint64 old_tid, bool index_unchanged);
extern void sift_cdi_flush_remapped_delete(Relation index, struct SiftTxnStage *st, uint64 tid);
typedef struct SiftCdiValidation SiftCdiValidation;
extern SiftCdiValidation *sift_cdi_validation_begin(Snapshot snapshot);
extern void sift_cdi_validation_end(SiftCdiValidation *c);
extern bool sift_cdi_validation_holds(Relation index, SiftCdiValidation *c, uint64 tid);
extern void sift_f2_track_note_unchanged(Relation index, ItemPointer new_tid);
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
static inline SiftColDeltaPartMap *
sift_cdi_snapshot_map(SiftDeltaPart part)
{
	SiftDeltaReader reader = {.snapshot = part.xc->snap};
	sift_f2_delta_ops.open(&reader, &part);
	return reader.source;
}
extern SiftCdRemapMap *sift_cdi_remap_load(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 snap_manifest_ver);
#endif
typedef void (*SiftCdLoadLeavesFn)(void *ctx, const int *leaves, int nleaves);
extern void sift_cdi_patch_granule(const SiftColDeltaGranMap *gm, int ncols, const int16 *parent, ColView *views, uint64 *tids, int n, MemoryContext cx,
								   SiftCdLoadLeavesFn load_leaves, void *load_ctx);
extern uint64 *sift_cdi_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g, const SiftColDeltaGranMap *gm);
extern void sift_cdi_remap_tids(const SiftColDeltaGranMap *gm, uint64 *tids, int n);
static inline bool
sift_cdi_gran_remaps(const SiftColDeltaGranMap *gm)
{
	return gm != NULL && (gm->attnum_bloom & sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0;
}
#endif	/* SIFT_COL_F2_COL_DELTA_IDX_H */
