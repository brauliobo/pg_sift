#ifndef SIFT_TABLE_F2_COL_DELTA_FFI_H
#define SIFT_TABLE_F2_COL_DELTA_FFI_H

#include "postgres.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/store/delta.h"
#include "table/f2/tbl.h"
#include "access/xlogreader.h"
#include "lib/stringinfo.h"
#include "utils/rel.h"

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

extern void sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry);

extern bool sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
												 uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain);

extern SiftColDeltaPartMap *sift_col_delta_load_map_pruned(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
														const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 manifest_ver, bool *settled);

extern void sift_col_delta_append_redo(XLogReaderState *r);
extern void sift_col_delta_append_desc(StringInfo buf, XLogReaderState *r);

#endif
