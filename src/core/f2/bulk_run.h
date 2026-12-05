#ifndef SIFT_F2_BULK_RUN_H
#define SIFT_F2_BULK_RUN_H

#include "core/extent.h"
#include "core/page.h"
#include "utils/rel.h"

/*
 * A run of fresh pages written with smgr_bulk_write (WAL-logged and checksummed by it): the pages past the end of the file are queued in bulk memory and written without a lock, every
 * page of them built, summed and copied before it is queued, never under one. The extension lock is held for the one extension of the file to the end of the extents of the run
 * (sift_bulk_run_begin), which the blocks of no other writer of the file are in: the blocks of the run are in the file, zeroed, when the first page is queued. A block that is already in the
 * file may be cached in shared buffers and is never written this way (sift_bulk_run_fresh says which). The pages reach the file ahead of the flush of their WAL, which only a file that no recovery
 * or standby can have yet allows (the file this transaction made: CREATE INDEX, REINDEX), or a file no backend reads or writes but its build and that a crash leaves invalid (the index
 * of CREATE INDEX CONCURRENTLY or REINDEX CONCURRENTLY not yet ready, sift_index_ready): any other relation, and one with local buffers (a temporary one), has no run,
 * sift_bulk_run_begin gives NULL and its pages go through the buffers and generic WAL.
 */
typedef struct SiftBulkRun SiftBulkRun;

extern Oid	sift_bulk_run_set_building(Oid relid);
extern bool sift_bulk_run_file_private(Relation rel);
extern bool sift_bulk_run_eligible(Relation rel);
extern SiftBulkRun *sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next);
extern SiftBulkRun *sift_bulk_run_start_fresh(Relation rel, const SiftExtent *ext, int next);
extern bool sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk);

/* A zeroed page to build, for sift_bulk_run_write */
extern Page sift_bulk_run_page(SiftBulkRun *run);

/* Queues the page as block blk */
extern void sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page);
extern void sift_bulk_run_end(SiftBulkRun *run);

/* The run of a write that failed: the pages already written reach the checkpointer's fsync like those of a run that ended, the rest of the pages queued in bulk memory goes the same way */
extern void sift_bulk_run_abort(SiftBulkRun *run);

#endif
