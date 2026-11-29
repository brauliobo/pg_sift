#include "postgres.h"

#include "storage/bulk_write.h"

#include "core/extlock.h"
#include "core/f2/bulk_run.h"
#include "core/maint/maint.h"

struct SiftBulkRun
{
	BulkWriteState *state;
	BlockNumber eof;
	bool		written;
};

/* The file made long enough for the blocks of the extents, the lock held for that alone: the length it had */
static BlockNumber
extend_file_to(Relation rel, BlockNumber nblocks)
{
	SMgrRelation smgr = RelationGetSmgr(rel);
	BlockNumber eof;

	sift_test_check_disk_full(nblocks);
	sift_extension_lock(rel);
	eof = smgrnblocks(smgr, MAIN_FORKNUM);
	if (eof < nblocks)
		smgrzeroextend(smgr, MAIN_FORKNUM, eof, nblocks - eof, false);
	sift_extension_unlock(rel);
	return eof;
}

SiftBulkRun *
sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next)
{
	SiftBulkRun *run;
	BlockNumber end = 0;

	if (RelationUsesLocalBuffers(rel) || !sift_maint_file_is_new(rel))
		return NULL;
	for (int e = 0; e < next; e++)
		end = Max(end, ext[e].start + ext[e].nblocks);
	run = palloc0(sizeof(SiftBulkRun));
	run->eof = extend_file_to(rel, end);
	run->state = smgr_bulk_start_rel(rel, MAIN_FORKNUM);
	return run;
}

bool
sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk)
{
	return blk >= run->eof;
}

Page
sift_bulk_run_page(SiftBulkRun *run)
{
	BulkWriteBuffer buf = smgr_bulk_get_buf(run->state);

	memset(buf, 0, BLCKSZ);
	return (Page) buf;
}

void
sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page)
{
	sift_test_check_disk_full(blk + 1);
	/* STOR[STOR-WAL-01]: smgr_bulk_write page_std=true (omits 3-7 KB empty hole from WAL) */
	smgr_bulk_write(run->state, blk, (BulkWriteBuffer) page, true);
	run->written = true;
}

void
sift_bulk_run_abort(SiftBulkRun *run)
{
	if (run->written)
		smgr_bulk_finish(run->state);
	pfree(run);
}

void
sift_bulk_run_end(SiftBulkRun *run)
{
	smgr_bulk_finish(run->state);
	pfree(run);
}
