/*
 * table/f2/col_delta/io.h - the column delta chains a modify reads without keeping them whole (f2_col_delta_foreign.c)
 */
#ifndef SIFT_TBL_F2_COL_DELTA_IO_H
#define SIFT_TBL_F2_COL_DELTA_IO_H

#include "table/f2/col_delta/col_delta.h"

/* The writers of the records of the row (sift_col_delta_writers_add): the log of the chain of the partition of the entry follows it from one statement to the next */
/* The logs of the chains of the file go: a file truncated in place begins its chains again at the same blocks and generations */
extern void sift_col_delta_foreign_forget(const RelFileLocator *loc);
extern SiftColDeltaWriters sift_col_delta_foreign_writers(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *anchor, const SiftColDeltaTarget *t, const SiftColDeltaOps *ops, uint64 appends);

extern bool sift_col_delta_read_captured_chain(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
												 uint64 snap_manifest_ver, const SiftColDeltaPrune *prune, SiftColDeltaChain *chain);

extern SiftColDeltaPartMap *sift_col_delta_load_map_pruned(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
														const SiftColDeltaPrune *prune, uint32 ngranules, SiftTblVis *vis, uint64 manifest_ver, bool *settled);

#endif
