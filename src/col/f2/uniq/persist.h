/*
 * col/f2/uniq/persist.h - Shared DSM cache of per-part UNIQUE Bloom filters for large (>16,384-row)
 * immutable parts, avoiding repeated part/heap scans across statements and backends.
 */
#ifndef SIFT_COL_F2_UNIQ_PERSIST_H
#define SIFT_COL_F2_UNIQ_PERSIST_H

#include "postgres.h"

#include "storage/block.h"
#include "storage/relfilelocator.h"
#include "utils/memutils.h"

typedef struct SiftUniqPartId
{
	uint64		gen;
	uint64		xmin;
	BlockNumber blk;
} SiftUniqPartId;

extern bool sift_uniq_persist_load(const RelFileLocator *loc, const SiftUniqPartId *id, MemoryContext cx, uint64 **bloom, uint32 *nblocks, uint32 *ntags);
extern void sift_uniq_persist_store(const RelFileLocator *loc, const SiftUniqPartId *id, const uint64 *bloom, uint32 nblocks, uint32 ntags);
#ifdef SIFT_TESTING
extern void sift_uniq_persist_stats(uint64 *stores, uint64 *hits);
#endif

#endif							/* SIFT_COL_F2_UNIQ_PERSIST_H */
