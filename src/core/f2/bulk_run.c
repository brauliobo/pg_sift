#include "postgres.h"

#include "miscadmin.h"
#include "core/progress.h"
#include "core/sift.h"
#include "storage/bulk_write.h"

#include "core/shm/dsmreg.h"
#include "core/compat.h"
#include "core/extlock.h"
#include "core/f2/bulk_run.h"
#include "core/f2/fsm/int.h"
#include "core/maint/maint.h"

static Oid	bulk_building_relid = InvalidOid;

Oid
sift_bulk_run_set_building(Oid relid)
{
	Oid			prev = bulk_building_relid;

	bulk_building_relid = relid;
	return prev;
}

bool
sift_bulk_run_file_private(Relation rel)
{
	return sift_maint_file_is_new(rel) || (rel->rd_rel->relkind == RELKIND_INDEX && !sift_index_ready(rel));
}

bool
sift_bulk_run_eligible(Relation rel)
{
	return !RelationUsesLocalBuffers(rel) &&
		(sift_bulk_run_file_private(rel) || (OidIsValid(bulk_building_relid) && RelationGetRelid(rel) == bulk_building_relid));
}

struct SiftBulkRun
{
	BulkWriteState *state;
	SiftExtent *fresh;
	int			nfresh;
	bool		written;
};

static int
extent_start_cmp(const void *a, const void *b)
{
	BlockNumber x = ((const SiftExtent *) a)->start;
	BlockNumber y = ((const SiftExtent *) b)->start;

	return x < y ? -1 : x > y;
}

/*
 * Extend the file over the extents of the run under sift_extension_lock without loading any gap block into shared buffers:
 * gaps before each extent are zero-extended via smgrzeroextend (never marked fresh; their owners write via RBM_ZERO_AND_LOCK),
 * and only the blocks extended for this run's extents are marked fresh for smgr_bulk_write.
 */
static int
extend_run_extents(Relation rel, const SiftExtent *ext, int next, SiftExtent *fresh)
{
	SMgrRelation smgr = RelationGetSmgr(rel);
	SiftExtent *sorted = palloc(next * sizeof(SiftExtent));
	BlockNumber max_end = 0;
	int			nfresh = 0;

	memcpy(sorted, ext, next * sizeof(SiftExtent));
	qsort(sorted, next, sizeof(SiftExtent), extent_start_cmp);
	for (int i = 0; i < next; i++)
	{
		uint64		end64 = (uint64) sorted[i].start + sorted[i].nblocks;

		max_end = Max(max_end, (BlockNumber) Min(end64, (uint64) MaxBlockNumber));
	}
	sift_test_check_disk_full(max_end);

	for (int i = 0; i < next; i++)
	{
		BlockNumber start = sorted[i].start;
		uint64		end64 = (uint64) start + sorted[i].nblocks;
		BlockNumber end = (BlockNumber) end64;

		if (end64 > MaxBlockNumber)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("sift index \"%s\" cannot grow past %u blocks", RelationGetRelationName(rel), MaxBlockNumber),
							errhint("Split the table, or partition it, so that each index is smaller.")));

		for (;;)
		{
			BlockNumber eof = sift_main_nblocks(rel);

			if (eof >= end)
				break;
			PG_TRY();
			{
				sift_extension_lock(rel);
				eof = smgrnblocks(smgr, MAIN_FORKNUM);
				if (eof < start)
				{
					/*
					 * Zero-extend any unextended gap before start via smgrzeroextend without touching shared buffers:
					 * ExtendBufferedRelTo(start, RBM_ZERO_AND_LOCK) would read/cache block start-1 from disk if a
					 * concurrent worker just extended [.., start-1] for smgr_bulk_write, poisoning shared buffers with
					 * an all-zero page. Gap owners will see eof >= their end and write through shared buffers via RBM_ZERO_AND_LOCK.
					 */
					smgrzeroextend(smgr, MAIN_FORKNUM, eof, start - eof, false);
					eof = start;
				}
				if (eof < end)
				{
					smgrzeroextend(smgr, MAIN_FORKNUM, eof, end - eof, false);
					fresh[nfresh++] = (SiftExtent) {eof, end - eof};
				}
			}
			PG_FINALLY();
			{
				sift_extension_release(rel);
			}
			PG_END_TRY();
			break;
		}
	}
	pfree(sorted);
	return nfresh;
}

SiftBulkRun *
sift_bulk_run_start_fresh(Relation rel, const SiftExtent *ext, int next)
{
	SiftBulkRun *run;
	SiftExtent *fresh;

	if (next <= 0 || !sift_bulk_run_eligible(rel))
		return NULL;
	fresh = palloc(next * sizeof(SiftExtent));
	memcpy(fresh, ext, next * sizeof(SiftExtent));
	run = palloc0(sizeof(SiftBulkRun));
	run->fresh = fresh;
	run->nfresh = next;
	run->state = smgr_bulk_start_rel(rel, MAIN_FORKNUM);
	return run;
}

/*
 * One extent of fresh blocks at the end of the file, zero-extended outside the shared buffers, and the high-water mark moved past it. Block 0 is taken before the extension lock, the
 * order of every writer that extends under it (sift_blk_new). Blocks a failed or crashed extension left between the mark and the end of the file are named by nothing: the orphan
 * sweep is told to free them (they may not be written past the shared buffers as fresh blocks of a run), once neither lock is held. The catalog lookups of the extension lock run
 * before Block 0 (sift_extension_prepare).
 */
static bool
alloc_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out, SiftBulkRun **run_out, bool empty_only)
{
	Buffer volatile buf0 = InvalidBuffer;
	uint32 volatile holdoff = 0;
	BlockNumber volatile eof = 0;
	SiftExtent volatile reused = {0};
	bool volatile note_orphans = false, allocated = false, reused_ok = false;
	SiftXlog   *x;

	if (want_blocks == 0 || RelationUsesLocalBuffers(rel))
	{
		*out = want_blocks > 0 ? sift_fsm_alloc(rel, want_blocks) : (SiftExtent) {0};
		if (run_out != NULL)
			*run_out = NULL;
		return true;
	}
	x = palloc0(sizeof(SiftXlog));
	PG_TRY();
	{
		SMgrRelation smgr = RelationGetSmgr(rel);
		FsmCtx		c;
		BlockNumber hw;

		sift_extension_prepare(rel);
		c = sift_fsm_ctx_open(rel);
		buf0 = c.buf0;
		holdoff = InterruptHoldoffCount;
		if (!empty_only && run_out != NULL && sift_fsm_alloc_reused_locked(&c, want_blocks, (SiftExtent *) &reused))
		{
			reused_ok = true;
			allocated = true;
		}
		else if (!empty_only || sift_fsm_reusable_blocks(rel) == 0)
		{
			sift_extension_lock(rel);
			hw = sift_fsm_high_water(&c);
			eof = sift_extend_zeroed_locked_to(rel, smgrnblocks(smgr, MAIN_FORKNUM), hw);
			sift_fsm_high_water_check(rel, eof, want_blocks);
			sift_test_check_disk_full(eof + want_blocks);
			smgrzeroextend(smgr, MAIN_FORKNUM, eof, want_blocks, false);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "bulk_extent") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the file grew and its high-water mark did not (bulk_extent)")));	/* check-errors: allow */
#endif
			*x = sift_xlog_start(rel);
			sift_fsm_set_high_water(&c, x, eof + want_blocks);
			sift_xlog_finish(x);
			note_orphans = eof > hw;
			allocated = true;
		}
	}
	PG_FINALLY();
	{
		sift_xlog_abort(x);
		sift_extension_release(rel);
		if (buf0 != InvalidBuffer)
		{
			/* errfinish() zeroes InterruptHoldoffCount before PG_FINALLY() runs; restore it so UnlockReleaseBuffer() releases Block 0 cleanly. */
			InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff);
			sift_fsm_ctx_close(&(FsmCtx) {.rel = rel,.buf0 = buf0});
		}
	}
	PG_END_TRY();
	pfree(x);
	if (!allocated)
		return false;
	if (reused_ok)
	{
		*out = reused;
		if (run_out != NULL)
			*run_out = NULL;
		return true;
	}
	if (note_orphans)
		sift_fsm_note_orphans(&rel->rd_locator);
	*out = (SiftExtent) {.start = eof,.nblocks = want_blocks};
	if (run_out != NULL)
		*run_out = sift_bulk_run_eligible(rel) ? sift_bulk_run_start_fresh(rel, out, 1) : NULL;
	return true;
}

void
sift_fsm_alloc_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out, SiftBulkRun **run_out)
{
	(void) alloc_bulk_extent(rel, want_blocks, out, run_out, false);
}

bool
sift_fsm_try_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out)
{
	return alloc_bulk_extent(rel, want_blocks, out, NULL, true);

}

SiftBulkRun *
sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next)
{
	SiftBulkRun *run;
	SiftExtent *fresh;
	int			nfresh;

	if (next <= 0 || !sift_bulk_run_eligible(rel))
		return NULL;
	fresh = palloc(next * sizeof(SiftExtent));
	nfresh = extend_run_extents(rel, ext, next, fresh);
	if (nfresh == 0)
	{
		pfree(fresh);
		return NULL;
	}
	run = palloc0(sizeof(SiftBulkRun));
	run->fresh = fresh;
	run->nfresh = nfresh;
	run->state = smgr_bulk_start_rel(rel, MAIN_FORKNUM);
	return run;
}

bool
sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk)
{
	for (int i = 0; i < run->nfresh; i++)
	{
		BlockNumber lo = run->fresh[i].start;

		if (blk >= lo && blk - lo < run->fresh[i].nblocks)
			return true;
	}
	return false;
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
	sift_progress_build_pages(1);
	run->written = true;
}

void
sift_bulk_run_abort(SiftBulkRun *run)
{
	if (run->written)
	{
		SIFT_PG_TRY_QUIET();
		{
			smgr_bulk_finish(run->state);
		}
		SIFT_PG_CATCH_QUIET();
		{
			FlushErrorState();
		}
		SIFT_PG_END_TRY_QUIET();
	}
	pfree(run->fresh);
	pfree(run);
}

void
sift_bulk_run_end(SiftBulkRun *run)
{
	smgr_bulk_finish(run->state);
	pfree(run->fresh);
	pfree(run);
}
