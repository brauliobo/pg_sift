/*
 * col/f2/l0/hot/flush.c - the flush of a hot directory (col/f2/l0/hot/int.h).
 */
#include "col/f2/l0/hot/int.h"

typedef struct DirFlushStamp
{
	uint64		lsn;
	uint64		used;
	uint64		rows;
	uint64		dels;
	uint64		pages;
} DirFlushStamp;

typedef struct HotFlush
{
	Relation	rel;
	uint64		part_id;
	const uint8 *key_lo;
	SiftPartDesc part;
	bool		has_part;
	volatile bool seal_committed;
	volatile bool committed;
	BlockNumber seal_dir;
	uint32		key_sig;
	SiftL0Flush *shards;
	uint64		epoch;
	uint64		started;
	DirFlushStamp stamp;
} HotFlush;

static void
add_flush_stamp(void *ctx, BlockNumber blk, const char *pg)
{
	DirFlushStamp *st = ctx;
	const PageHeaderData *ph = (const PageHeaderData *) pg;
	uint16		type = SiftPageGetOpaque((Page) pg)->type;

	st->lsn += PageGetLSN((Page) pg);
	st->used += ph->pd_lower;
	st->pages++;
	if (type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg))
		st->rows += SIFT_L0_SL(pg)->page_rows;
	else if (type == SIFT_PT_PEND_DEL)
		st->dels += SIFT_L0_PD(pg)->nrecs;
}

static DirFlushStamp
dir_flush_stamp(Relation rel, uint64 part_id, BlockNumber anchor)
{
	DirFlushStamp st = {0};

	sift_l0_dir_pages(rel, part_id, anchor, add_flush_stamp, &st);
	return st;
}

static void
flush_anchor(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	HotFlush   *hf = ctx;
	SiftPartitionEntry cur;
	SiftPartTailView tv;

	SIFT_F2_GATE(SIFT_F2_GATE_HOT_SEAL);
	hf->seal_dir = anchor;
	if (sift_manifest_find_entry(hf->rel, hf->part_id, hf->key_lo, &cur))
	{
		sift_part_tail_read(hf->rel, &cur, &tv);
		hot_commit_anchor(hf->rel, &cur, &tv, hf->key_lo, anchor, totals, NULL, &hf->seal_committed);
	}
	else
		sift_manifest_commit(hf->rel, &(SiftManifestEdit) {.part_id = hf->part_id,.key_lo = hf->key_lo,.set_l0_slab = true,.new_l0_slab_blk = anchor,
			.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,.committed = &hf->seal_committed});
}

static void
flush_publish(void *ctx, BlockNumber anchor, SiftL0Totals totals)
{
	HotFlush   *hf = ctx;

	sift_manifest_commit(hf->rel, &(SiftManifestEdit) {.part_id = hf->part_id,.key_lo = hf->key_lo,.set_l0_slab = true,
		.new_l0_slab_blk = anchor,.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,.add_parts = &hf->part,.nadd = hf->has_part,.key_sig = hf->key_sig,.committed = &hf->committed});
}

static void
requeue_draining_flush(Relation rel, uint64 part_id, const uint8 *key_lo, SiftL0ShardShm *shm)
{
	uint32		cur = pg_atomic_read_u32(&shm->flush_wanted);

	while (cur < SIFT_L0_FLUSH_ASYNC && !pg_atomic_compare_exchange_u32(&shm->flush_wanted, &cur, SIFT_L0_FLUSH_ASYNC))
		;
	if (cur == SIFT_L0_FLUSH_QUEUED)
		(void) pg_atomic_compare_exchange_u32(&shm->flush_wanted, &cur, SIFT_L0_FLUSH_ASYNC);
	SIFT_PG_TRY_QUIET();
	{
		sift_l0_slab_request_flush_ex(rel, part_id, key_lo, true);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

/* A directory with no shared entry has no shard writers. */
static bool
flush_whole(HotFlush *hf, const SiftPartSpec *spec, BlockNumber anchor)
{
	SiftHrefIo	h;
	SiftRowBuf * volatile rb = NULL;
	MemoryContext old_cx = CurrentMemoryContext;
	bool		admitted;

	sift_href_io_init(&h, hf->rel, (uint32) hf->part_id);
	PG_TRY();
	{
		/* check-memory: allow bounded to one micro-slab: the rows the directory holds */
		rb = sift_rowbuf_new(spec);
		sift_l0_slab_read(hf->rel, hf->part_id, anchor, rb, spec, NULL, NULL, NULL);
		admitted = sift_l0_slab_write_part(hf->rel, hf->part_id, spec, rb, &hf->part, NULL);
		if (admitted)
		{
			hf->has_part = BlockNumberIsValid(hf->part.header_blk);
			flush_publish(hf, NO_BLOCK, (SiftL0Totals) {0});
			sift_l0_dir_release(&h.io, anchor, true);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (hf->has_part && !hf->committed)
			sift_compact_release_outputs_quiet(hf->rel, hf->part_id, &hf->part, 1);
		if (hf->committed)
			sift_l0_dir_release(&h.io, anchor, true);
		if (rb != NULL)
			sift_rowbuf_free(rb);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&hf->rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_rowbuf_free(rb);
	return admitted;
}

static bool
admit_hot_part(Relation rel, uint64 bytes, void *arg)
{
	HotFlush   *hf = arg;
	SiftL0Flush *f = hf->shards;
	SiftPartitionEntry current;
	const uint64 rotation = f->shm != NULL ? sift_maint_page_write_cost(rel, 24 + 4 * SIFT_L0_SHARD_ABS_MAX) : 0;
	bool		matches;

	sift_part_lock_acquire(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
	sift_manifest_find_key(rel, hf->key_lo, &current);
	matches = current.part_id == hf->part_id && sift_part_l0_head(rel, &current) == f->old_dir;
	if (matches)
	{
		if (f->shm != NULL)
			matches = sift_l0_flush_pause(f, f->old_dir, &hf->epoch);
		else if (hot_table_try() != NULL)
			matches = false;
		else
		{
			DirFlushStamp now = dir_flush_stamp(rel, hf->part_id, f->old_dir);

			matches = memcmp(&now, &hf->stamp, sizeof(now)) == 0;
		}
	}
	if (matches)
	{
		if (sift_maint_step_can_write_since(sift_f2_step_budget(), bytes + rotation, true, hf->started))
		{
			if (f->shm != NULL)
			{
				sift_l0_flush_seal(f, flush_anchor, hf);
				sift_part_lock_release(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
			}
			return true;
		}
		if (f->shm != NULL)
			sift_l0_flush_resume(f, f->old_dir);
	}
	sift_part_lock_release(rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return false;
}

static bool
flush_shared(HotFlush *hf, const SiftPartSpec *spec, SiftL0Table *t, SiftL0ShardShm *shm, BlockNumber anchor, bool budgeted)
{
	SiftHrefIo	h;
	SiftL0Flush *f = palloc(sizeof(*f));
	SiftRowBuf * volatile rb = NULL;
	MemoryContext old_cx = CurrentMemoryContext;
	const SiftPartAdmission admission = {.before_write = admit_hot_part,.arg = hf};
	bool		admitted;

	*f = (SiftL0Flush) {.io = &h.io,.gc = t != NULL ? &t->gc : NULL,.shm = shm,.old_dir = anchor,.active_dir = NO_BLOCK,.replacement = NO_BLOCK};
	hf->shards = f;
	sift_href_io_init(&h, hf->rel, (uint32) hf->part_id);
	PG_TRY();
	{
		f->floor = hot_xid_floor();
		if (shm != NULL)
			hot_shm_load_sync(t, &h.io, shm, hf->rel, hf->part_id, anchor);
		if (budgeted)
		{
			if (shm != NULL)
				hf->epoch = sift_l0_flush_epoch(f);
			else
				hf->stamp = dir_flush_stamp(hf->rel, hf->part_id, anchor);
		}
		else
			sift_l0_flush_seal(f, flush_anchor, hf);
		sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (!budgeted)
			SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH);
		/* check-memory: allow bounded to one micro-slab: the rows of the directory */
		rb = sift_rowbuf_new(spec);
		sift_l0_slab_read(hf->rel, hf->part_id, anchor, rb, spec, NULL, NULL, NULL);
		if (budgeted)
			SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH_PREPARE);
		admitted = sift_l0_slab_write_part(hf->rel, hf->part_id, spec, rb, &hf->part, budgeted ? &admission : NULL);
		if (admitted)
		{
			hf->has_part = BlockNumberIsValid(hf->part.header_blk);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "l0_hot_flush") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the part of a hot flush was written and its publication failed (l0_hot_flush)")));	/* check-errors: allow */
#endif
			if (shm != NULL)
			{
				sift_part_lock_acquire(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
				f->flush_now_pages = sift_maint_here_available() ? SIFT_L0_SLAB_ADAPT_MAX_PAGES : SIFT_L0_SLAB_WATCHDOG_PAGES;
				sift_l0_flush_publish(f, flush_publish, hf);
				sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
				sift_l0_flush_retire(f);
			}
			else
			{
				flush_publish(hf, NO_BLOCK, (SiftL0Totals) {0});
				sift_part_lock_release(hf->rel, hf->part_id, SIFT_PART_CHANGE, ExclusiveLock);
				sift_l0_dir_release(&h.io, anchor, true);
			}
		}
		sift_rowbuf_free(rb);
		rb = NULL;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (hf->has_part && !hf->committed)
			sift_compact_release_outputs_quiet(hf->rel, hf->part_id, &hf->part, 1);
		if (shm != NULL && !hf->committed && (hf->seal_committed || pg_atomic_read_u32(&shm->dir_blk) == NO_BLOCK))
		{
			hot_shm_load_quiet(t, &h.io, shm, hf->rel, hf->part_id, hf->seal_committed ? hf->seal_dir : anchor);
			if (hf->seal_committed)
				requeue_draining_flush(hf->rel, hf->part_id, hf->key_lo, shm);
		}
		if (rb != NULL)
			sift_rowbuf_free(rb);
		if (shm != NULL)
			hot_unhold(shm);
		RESUME_INTERRUPTS();
		sift_fsm_note_orphans(&hf->rel->rd_locator);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (shm != NULL)
		hot_unhold(shm);
	pfree(f);
	return admitted;
}

bool
sift_l0_hot_flush(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartSpec *spec, BlockNumber anchor, const uint64 *started)
{
	SiftL0Table *t;
	SiftL0ShardShm *shm;
	HotFlush hf = {.rel = rel,.part_id = part_id,.key_lo = key_lo,.seal_dir = NO_BLOCK,.key_sig = sift_f2_spec_key_sig(spec),.started = started != NULL ? *started : 0};
	bool		admitted;

	t = hot_table_try();
	shm = t != NULL ? hot_claim_held(t, rel, part_id) : NULL;
	if (shm == NULL && started == NULL)
		admitted = flush_whole(&hf, spec, anchor);
	else if (shm == NULL && t != NULL)
		return false;
	else
		admitted = flush_shared(&hf, spec, t, shm, anchor, started != NULL);
	if (admitted)
	{
		sift_comb_queue_cool(&sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, 0)]);
		if (hf.has_part)
			sift_derived_request_for_base_part(rel, hf.part.level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED, 0);
	}
	return admitted;
}

/* ---- what a directory holds ---- */
