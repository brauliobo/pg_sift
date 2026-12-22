/*
 * col/f2/col_delta/remap_cache.h - backend-wide bounded cache of per-partition column delta TID remap maps (col/f2/col_delta/remap_cache.c).
 */
#ifndef SIFT_COL_F2_COL_DELTA_REMAP_CACHE_H
#define SIFT_COL_F2_COL_DELTA_REMAP_CACHE_H

#include "col/f2/col_delta/idx.h"
#include "core/f2/manifest/manifest.h"

extern SiftCdRemapMap *sift_cdi_remap_load_ops(Relation rel, const SiftPartitionEntry *entry,
											   const SiftPartTailView *tv, uint64 snap_manifest_ver,
											   const SiftColDeltaOps *ops);

/* Looks up tid in the partition's cached column delta remap map (building and caching it on miss). */
extern SiftCdRemap sift_cdi_remap_lookup(Relation rel, const SiftPartitionEntry *entry, uint64 ver,
										 uint64 tid, SiftPartTailView *tail_out, bool *rebuilt);

/* Answers whether (part_gen, granule_id, row) still holds raw_tid, reusing or populating the backend remap cache for flat chains. */
extern bool sift_cdi_remap_is_current(Relation rel, const SiftPartitionEntry *entry,
									  uint64 part_gen, uint32 granule_id, uint16 row,
									  uint64 raw_tid, SiftPartTailView *tail_out, bool *rebuilt);

/* Drops cached remap entries that include records written by the current transaction (subxact abort). */
extern void sift_cdi_remap_drop_own(void);

#endif							/* SIFT_COL_F2_COL_DELTA_REMAP_CACHE_H */
