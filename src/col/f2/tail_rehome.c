/*
 * col/f2/tail_rehome.c - rehoming metadata slab headers and pages from the
 * end of the file into lower slabs.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "commands/vacuum.h"
#include "executor/instrument.h"
#include "storage/lmgr.h"

#include "core/shm/dsmreg.h"
#include "core/derived.h"
#include "col/f2/compact/compact.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/f2.h"
#include "core/f2/manifest/owners.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_int.h"
#include "col/f2/part/format.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/tempfile.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/progress.h"
#include "core/restrict.h"
#include "core/wal_conflict.h"
#include "core/worker.h"

/* A slab goes back to the file when no page of it is in use, so a holder with a page in the slabs that end the file holds the end of the file, whatever block of them its page is */

/* The parts whose header or extent list lies in the slabs that end the file are given new ones, which the commit puts in the lowest free pages of the slabs; the pages it replaced are reclaimed at once, so that the next commit finds them free */
static void
rehome_headers(Relation rel, const Tail *t)
{
	MemoryContext move = sift_mem_allocset_create(CurrentMemoryContext, "sift tail header move");
	MemoryContext old = MemoryContextSwitchTo(move);

	for (int i = 0; i < t->n; i++)
	{
		if (t->part[i].meta_hi == t->high_water &&
			sift_f2_tail_move_pieces(rel, t->span[i].kind, &t->item[i], &t->part[i], HEADER_ONLY, NULL) == PIECES_MOVED)
			(void) sift_fsm_reclaim_exclusive(rel, true);
		sift_tail_sample(t);
		MemoryContextReset(move);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(move);
}

#define SIFT_TAIL_RELOC_MIN_PCT		5
#define SIFT_TAIL_RELOC_MIN_BLOCKS	((uint64) 256 * 1024 * 1024 / BLCKSZ)

uint64
sift_f2_reclaimable_blocks(Relation rel, const SiftColMetaPageData *meta, BlockNumber top)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	BlockNumber hw = Min(meta->high_water, nblocks);
	SiftFsmStats fs = sift_fsm_stats_fast(rel);
	uint64		reusable = sift_fsm_reusable_blocks(rel),
				reclaimable = reusable + fs.quarantine_blocks + fs.struct_pending_blocks +
					(nblocks > meta->high_water ? nblocks - meta->high_water : 0);
	uint32		used;

	if (top != InvalidBlockNumber && hw > top &&
		reusable >= sift_fsm_meta_short_below(rel, top, true) &&
		hw - top > (used = sift_fsm_meta_used_from(rel, top)))
		reclaimable += Min((uint64) (hw - top - used), fs.meta_free);
	return reclaimable;
}

static bool
reclaimable_significant(Relation rel, const SiftColMetaPageData *meta, BlockNumber top)
{
	uint64		reclaimable = sift_f2_reclaimable_blocks(rel, meta, top);

	return reclaimable > 0 && meta->high_water > 0 &&
		(reclaimable >= SIFT_TAIL_RELOC_MIN_BLOCKS || reclaimable * 100 >= (uint64) meta->high_water * SIFT_TAIL_RELOC_MIN_PCT);
}

bool
sift_f2_tail_rehome_settled(Relation rel)
{
	SiftColMetaPageData meta;
	BlockNumber top;

	if (sift_rehome_stats.reason == NULL || strcmp(sift_rehome_stats.reason, "complete") != 0)
		return false;
	meta = sift_col_meta_read(rel);
	top = sift_fsm_slab_rehome_start(rel, meta.high_water);
	return top == InvalidBlockNumber || !reclaimable_significant(rel, &meta, top);
}

SiftRehomeStats sift_rehome_stats;

typedef struct Rehome
{
	RelFileLocator locator;
	BlockNumber hw, top, cut;
	uint64		version;
	TailResume resume;
	uint64		owner_cursor;
	bool		owners;
	bool		finish;
	bool		deferred;
} Rehome;

static bool
rehome_begin(Relation rel, Rehome *h, const SiftColMetaPageData *meta)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, rehome_begin_visits, count));
	SiftRehomeStats *s = &sift_rehome_stats;
	uint32		shortage;

	h->top = sift_fsm_slab_rehome_start(rel, meta->high_water);
	if (h->top == InvalidBlockNumber)
		return false;
	h->hw = meta->high_water;
	h->locator = rel->rd_locator;
	h->cut = sift_fsm_rehome_cut(rel, h->top, h->hw);
	shortage = sift_fsm_meta_short_below(rel, h->cut, true);
	if (!shortage && !sift_fsm_meta_used_from(rel, h->cut))
		return false;
	while (!sift_fsm_slab_room_below(rel, h->cut))
	{
		uint32		left = sift_fsm_meta_short_below(rel, h->cut, true);

		if (left >= shortage)
		{
			s->reason = "room";
			return false;
		}
		shortage = left;
	}
	if (!s->windows)
	{
		s->before = h->hw;
		s->cut = h->cut;
		s->used = sift_fsm_meta_used_from(rel, h->cut);
		s->reusable = sift_fsm_reusable_blocks(rel);
	}
	return true;
}

static bool
rehome_window(Relation rel, Rehome *h)
{
	SiftRehomeStats *s = &sift_rehome_stats;
	TailResume *r = &h->resume;
	SiftColMetaPageData meta;
	Tail		t;
	uint64		holders = 0;

	if (sift_maint_standby_blocks_tail() || sift_horizon_vacuum_reading(rel))
	{
		s->reason = "reader";
		h->deferred = h->hw != 0;
		return false;
	}
	sift_fsm_meta_pool_drain(rel);
	(void) sift_fsm_reclaim_exclusive(rel, true);
	meta = sift_col_meta_read(rel);
	if (!h->hw)
	{
		if (!rehome_begin(rel, h, &meta))
			return false;
	}
	else if (!RelFileLocatorEquals(rel->rd_locator, h->locator) || meta.high_water != h->hw ||
			 meta.manifest_version != h->version || !sift_fsm_rehome_ready(rel, h->top, h->cut))
	{
		s->changes++;
		h->deferred = true;
		s->reason = "changed";
		return false;
	}
	sift_fsm_meta_move_set(rel);
	if (h->finish)
	{
		if (sift_fsm_meta_used_from(rel, h->cut))
			s->moved += sift_fsm_rehome_lists(rel, h->cut);
		sift_fsm_meta_move_set(NULL);
		if (sift_fsm_meta_used_from(rel, h->cut))
		{
			s->reason = "pinned";
			return false;
		}
		(void) sift_fsm_tail_shrink(rel, false);
		(void) sift_fsm_tail_shrink(rel, false);
		s->after = sift_col_meta_read(rel).high_water;
		s->reason = "complete";
		return false;
	}
	if (h->owners)
	{
		int			moved;

		h->finish = sift_manifest_rehome_owners(rel, h->cut, &h->owner_cursor, &moved);
		s->moved += moved;
		if (moved)
			(void) sift_fsm_reclaim_exclusive(rel, true);
	}
	else
	{
		t = sift_tail_collect(rel, &meta, h->cut, r->key, r);
		s->key_advances += t.nlists - (r->offset != 0 && t.nlists > 0);
		s->offset_advances += r->offset != 0;
		if (r->checkpoint.part_id)
		{
			h->version = meta.manifest_version;
			return true;
		}
		if (r->incomplete)
		{
			h->deferred = true;
			s->reason = "list";
			return false;
		}
		uint32		before = sift_fsm_meta_used_from(rel, h->cut);
		uint32		after;

		holders = t.n;
		if (!sift_tail_rehome_manifest(rel, h->cut, &t))
		{
			h->deferred = true;
			s->reason = "changed";
			s->changes++;
			return false;
		}
		rehome_headers(rel, &t);
		sift_compact_rehome_packed(rel, h->cut, &t);
		after = sift_fsm_meta_used_from(rel, h->cut);
		if (after < before)
			s->moved += before - after;
		h->owners = r->directory_done && r->scope == meta.nscopes;
	}
	h->version = sift_col_meta_read(rel).manifest_version;
	s->holders += holders;
	s->peak_holders = Max(s->peak_holders, holders);
	s->windows++;
	s->advances += !h->finish;
	return true;
}

bool
sift_f2_tail_rehome_run(Relation rel, bool *lock_skipped)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, rehome_run_visits, count));
	SiftRehomeStats *s = &sift_rehome_stats;
	Rehome		h = {0};
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	MemoryContext pass = CurrentMemoryContext;
	MemoryContext window;
	bool		more;
	BufferUsage io = pgBufferUsage;
	uint64		wal = pgWalUsage.wal_bytes;

	if (sift_maint_standby_blocks_tail() || sift_fsm_scanned_here(rel) || sift_horizon_vacuum_reading(rel))
	{
		s->reason = "reader";
		return true;
	}
	BlockNumber top = sift_fsm_slab_rehome_start(rel, meta.high_water);
	if (top == InvalidBlockNumber || !reclaimable_significant(rel, &meta, top))
		return true;
	if (sift_maint_standby_streams())
	{
		BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
		uint64		matured = 0;

		(void) sift_fsm_suffix_blocks(rel, nblocks, &matured);
		if (sift_fsm_reusable_blocks(rel) == 0 && matured == 0 && nblocks <= meta.high_water)
			return true;
	}
	h.resume.budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1), (Size) 2 << 20);
	h.resume.limit = Min(SIFT_TAIL_MOVE_HOLDERS, h.resume.budget / (64 * 1024));
	window = sift_mem_allocset_create(pass, "sift tail rehome window");
	do
	{
		uint64		pages = sift_owner_stats.list_pages;
		uint64		writes = sift_xlog_pages_written;
		uint64		prior = s->holders;
		uint64		owner_writes = sift_owner_stats.writes;
		Size		bytes;
		SiftTailShrinkResult lock;

		CHECK_FOR_INTERRUPTS();
		s->requests++;
		lock = sift_fsm_tail_lock(rel, false);

		if (lock.lock_skipped || lock.standby_skipped)
		{
			if (lock.lock_skipped && sift_worker_paced())
				sift_pacer_note_lock_yield(RelationGetRelid(rel));
			if (lock.lock_skipped && lock_skipped != NULL)
				*lock_skipped = true;
			h.deferred = lock.lock_skipped || h.hw != 0;
			s->reason = lock.standby_skipped ? "reader" : "busy";
			break;
		}
		MemoryContextSwitchTo(window);
		PG_TRY();
		{
			more = rehome_window(rel, &h);
		}
		PG_FINALLY();
		{
			sift_fsm_meta_move_set(NULL);
			UnlockRelation(rel, AccessExclusiveLock);
			MemoryContextSwitchTo(pass);
		}
		PG_END_TRY();
		pages = sift_owner_stats.list_pages - pages;
		bytes = Max(h.resume.peak, MemoryContextMemAllocated(window, false));
		if (sift_owner_stats.writes != owner_writes)
			bytes += sift_owner_stats.peak;
		s->pages += pages;
		s->peak_pages = Max(s->peak_pages, pages);
		s->peak_bytes = Max(s->peak_bytes, bytes);
		s->peak_writes = Max(s->peak_writes, sift_xlog_pages_written - writes);
		MemoryContextReset(window);
		if (more && h.resume.checkpoint.part_id)
		{
			SiftPartitionEntry *e = &h.resume.checkpoint;

			pages = sift_owner_stats.list_pages;
			MemoryContextSwitchTo(window);
			more = sift_tail_relist(rel, e, h.version);
			MemoryContextSwitchTo(pass);
			s->checkpoints++;
			s->checkpoint_pages += sift_owner_stats.list_pages - pages;
			MemoryContextReset(window);
			h.resume.prepared = e->part_id;
			e->part_id = 0;
			h.version++;
			if (!more)
			{
				h.deferred = true;
				s->reason = "changed";
				s->changes++;
			}
			continue;
		}
		sift_maint_stage(SIFT_PHASE_RELOCATE, s->holders, 0);
		sift_progress_step(s->holders - prior, (sift_xlog_pages_written - writes) * BLCKSZ);
		if (more && s->windows == 1)
			SIFT_F2_GATE(SIFT_F2_GATE_REHOME_WINDOW);
		if (more && h.finish)
			SIFT_F2_GATE(SIFT_F2_GATE_REHOME_FINISH);
	} while (more);
	s->hits += pgBufferUsage.shared_blks_hit - io.shared_blks_hit;
	s->reads += pgBufferUsage.shared_blks_read - io.shared_blks_read;
	s->dirtied += pgBufferUsage.shared_blks_dirtied - io.shared_blks_dirtied;
	s->written += pgBufferUsage.shared_blks_written - io.shared_blks_written;
	s->wal += pgWalUsage.wal_bytes - wal;
	s->temp_read += pgBufferUsage.temp_blks_read - io.temp_blks_read;
	s->temp_written += pgBufferUsage.temp_blks_written - io.temp_blks_written;
	return !h.deferred;
}

/* One window of the directory from key, which it advances; whether it moved something */
