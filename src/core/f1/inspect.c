#include "postgres.h"

#include "access/genam.h"
#include "access/xlog.h"
#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/timestamp.h"

#include "col/f1/seg/seg.h"
#include "col/f1/wbuf.h"
#include "core/check.h"
#include "core/explain.h"
#include "core/memtrack.h"
#include "core/maint/int.h"
#include "core/ops.h"
#include "core/sql/inspect_ops.h"
#include "core/f1/tomb/tomb.h"
#include "table/f1/table.h"

static bool
table_maintenance_busy(Relation rel)
{
	LOCKTAG		tag;

	SET_LOCKTAG_RELATION(tag, rel->rd_lockInfo.lockRelId.dbId, rel->rd_lockInfo.lockRelId.relId);
	return sift_inspect_lock_busy(&tag, ShareUpdateExclusiveLock);
}

/* sift and sift_col of Format 1: one directory, one free list */
static void
space_directory(const SiftApiRel *r, SiftApiSpace *s)
{
	SiftDirSnapshot *snap = sift_dir_read(r->rel);
	SiftFreeStats fs = sift_store_free_stats(r->rel);
	SiftIndexStats st = {0};

	if (r->am == SIFT_API_BM25)
		sift_bm25_stats_snap(r->rel, snap, &st);
	else
		sift_col_stats(r->rel, &st);
	s->high_water = snap->meta.high_water;
	s->free_blocks = fs.blocks;
	s->reusable_blocks = fs.reusable;
	s->pending_blocks = fs.blocks - fs.reusable;
	s->used_blocks = s->high_water > fs.blocks ? s->high_water - fs.blocks : 0;
	s->free_extents = fs.records;
	s->largest_free_extent = fs.largest;
	s->has_largest = true;
	s->parts = snap->nsegs;
	s->rows = st.rows + st.buffered_rows;
	s->dead_rows = st.dead_rows;
	s->has_buffered = true;
	s->buffered_rows = st.buffered_rows;
	s->has_dir_summary = true;
	s->maint_failures = snap->meta.flags & SIFT_META_FAILURES_MASK;
	s->last_maint_at = snap->meta.maint_ok_at;
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE)
		{
			s->bytes += e->bytes;
			s->l1_parts++;
		}
		else if (e->kind == SIFT_SEG_WBUF_SEALED)
			s->l0_sealed++;
		else if (e->kind == SIFT_SEG_WBUF_OPEN)
			s->l0_open++;
	}
	if (r->am == SIFT_API_COL)
		s->granules = (int64) sift_cseg_dir_units(snap);
	s->last_shrink = snap->meta.last_shrink;
	s->shrink_blocked_by = sift_api_shrink_blocked_by(snap->meta.shrink_blocked);
	sift_dir_free(snap);
	sift_inspect_set_busy(s, sift_maintenance_busy(r->rel));
}

/* a sift_table of Format 1: the segments of columns hold the rows, the free list the blocks nothing holds */
static void
space_table_f1(const SiftApiRel *r, SiftApiSpace *s)
{
	SiftTblRel *st = sift_tbl_rel(r->rel);
	SiftFreeStats fs = {0};
	sift_tbl_refresh_full(r->rel, st);
	if (RelationGetNumberOfBlocks(r->rel) > 0)
		fs = sift_store_free_stats(r->rel);
	s->high_water = st->dir->meta.high_water;
	s->free_blocks = fs.blocks;
	s->reusable_blocks = fs.reusable;
	s->pending_blocks = fs.blocks - fs.reusable;
	s->used_blocks = s->high_water - fs.blocks;
	s->free_extents = fs.records;
	s->parts = st->dir->nsegs;
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		const SiftSegEntry *e = &st->dir->segs[i];
		SiftColSegment *seg;

		if (e->kind != SIFT_SEG_IMMUTABLE)
			continue;
		seg = sift_cseg_open(r->rel, e, CurrentMemoryContext);
		s->rows += e->ndocs;
		s->dead_rows += e->ndocs - sift_cseg_live_rows(seg);
		s->bytes += e->bytes;
		sift_cseg_close(seg);
	}
	s->last_shrink = st->dir->meta.last_shrink;
	s->shrink_blocked_by = sift_api_shrink_blocked_by(st->dir->meta.shrink_blocked);
	s->has_vblocks = true;
	s->vblocks_left = (int64) MaxBlockNumber - (int64) SIFT_TBL_NEXT_VBLOCK(&st->dir->meta);
	sift_inspect_set_busy(s, !RecoveryInProgress() && table_maintenance_busy(r->rel));
}

/* The columns that every immutable segment of Format 1 has, read from the segment: sift_col index and sift_table alike */
static void
segment_f1(PartRow *row, const SiftSegEntry *e, SiftColSegment *seg)
{
	uint64		dead = e->ndocs - sift_cseg_live_rows(seg);

	part_row_set(row, PC_PART_GEN, Int64GetDatum((int64) e->gen));
	part_row_set(row, PC_LEVEL, Int16GetDatum(1));
	part_row_set(row, PC_ROWS, Int64GetDatum((int64) e->ndocs));
	part_row_set(row, PC_DEAD_ROWS, Int64GetDatum((int64) dead));
	part_row_set(row, PC_BYTES, Int64GetDatum((int64) e->bytes));
	part_row_set(row, PC_GRANULES, Int32GetDatum((int32) seg->nsb));
	part_row_set(row, PC_EXTENTS, Int32GetDatum((int32) seg->hdr->nextents));
	part_row_set(row, PC_HAS_DV, BoolGetDatum(dead > 0));
	part_row_set(row, PC_PREAGG_BYTES, Int64GetDatum((int64) sift_cseg_preagg_bytes(seg)));
}

static void
parts_col_f1(PartRow *row, Relation rel)
{
	SiftDirSnapshot *snap = sift_dir_read(rel);

	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE)
		{
			SiftColSegment *seg = sift_cseg_open(rel, e, CurrentMemoryContext);

			part_row_begin(row, "immutable");
			segment_f1(row, e, seg);
			sift_cseg_close(seg);
		}
		else if (e->kind == SIFT_SEG_TOMB)
		{
			part_row_begin(row, "tombstones");
			part_row_set(row, PC_PART_GEN, Int64GetDatum((int64) e->gen));
			part_row_set(row, PC_ROWS, Int64GetDatum((int64) sift_tomb_entries(rel, snap)));
		}
		else
		{
			uint64		nrows,
						npages;

			sift_cwbuf_summary(rel, e, &nrows, &npages);
			part_row_begin(row, e->kind == SIFT_SEG_WBUF_OPEN ? "buffer" : "sealed buffer");
			part_row_set(row, PC_PART_GEN, Int64GetDatum((int64) e->gen));
			part_row_set(row, PC_LEVEL, Int16GetDatum(0));
			part_row_set(row, PC_ROWS, Int64GetDatum((int64) nrows));
			part_row_set(row, PC_BYTES, Int64GetDatum((int64) npages * BLCKSZ));
		}
		part_row_emit(row);
	}
}

static void
parts_table_f1(PartRow *row, Relation rel)
{
	SiftTblRel *st = sift_tbl_rel(rel);

	sift_tbl_refresh(rel, st);
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		const SiftSegEntry *e = &st->dir->segs[i];

		if (e->kind == SIFT_SEG_IMMUTABLE)
		{
			SiftColSegment *seg = sift_cseg_open(rel, e, CurrentMemoryContext);
			bool		unfrozen = sift_tbl_seg_unfrozen(e);

			part_row_begin(row, "immutable");
			segment_f1(row, e, seg);
			part_row_set(row, PC_UNFROZEN, BoolGetDatum(unfrozen));
			if (unfrozen)
			{
				uint32		lo,
							hi;

				sift_cseg_ver_range(seg, &lo, &hi);
				part_row_set(row, PC_MIN_XID, TransactionIdGetDatum(lo));
				part_row_set(row, PC_MAX_XID, TransactionIdGetDatum(hi));
			}
			sift_cseg_close(seg);
		}
		else
		{
			part_row_begin(row, e->flags & SIFT_TBL_SEG_TOMB ? "tombstones" : e->kind == SIFT_SEG_WBUF_OPEN ? "buffer" : "sealed buffer");
			part_row_set(row, PC_PART_GEN, Int64GetDatum((int64) e->gen));
			if (!(e->flags & SIFT_TBL_SEG_TOMB))
				part_row_set(row, PC_LEVEL, Int16GetDatum(0));
			if (e->flags & SIFT_TBL_SEG_WBUF)
			{
				SiftTblSeg	seg = {.gen = e->gen,.hdr = e->header_blk};

				sift_tbl_seg_load(rel, &seg);
				part_row_set(row, PC_BYTES, Int64GetDatum((int64) seg.npages * BLCKSZ));
			}
		}
		part_row_emit(row);
	}
}

/* The segments and buffers of a Format 1 relation: what its directory lists */
static void
fill_f1(StatusRow *row, const SiftApiRel *r, const SiftApiSpace *sp)
{
	bool		table = r->am == SIFT_API_TABLE;
	int32		open = 0,
				sealed = 0,
				immutable = 0;
	int64		size = sp->relation_blocks * BLCKSZ;
	int64		free_bytes = sp->free_blocks * BLCKSZ;
	uint32		failures = 0;
	int64		granules = 0;
	TimestampTz last_maint_at = 0;

	if (!table && sp->has_dir_summary)
	{
		open = sp->l0_open;
		sealed = sp->l0_sealed;
		immutable = sp->l1_parts;
		granules = sp->granules;
		failures = sp->maint_failures;
		last_maint_at = sp->last_maint_at;
	}
	else
	{
		SiftDirSnapshot *dir = table ? sift_tbl_rel(r->rel)->dir : sift_dir_read(r->rel);

		failures = table ? 0 : dir->meta.flags & SIFT_META_FAILURES_MASK;
		last_maint_at = table ? 0 : dir->meta.maint_ok_at;
		for (int i = 0; i < dir->nsegs; i++)
		{
			const SiftSegEntry *e = &dir->segs[i];

			if (table && (e->flags & SIFT_TBL_SEG_TOMB))
				continue;
			immutable += e->kind == SIFT_SEG_IMMUTABLE;
			sealed += e->kind == SIFT_SEG_WBUF_SEALED;
			open += e->kind == SIFT_SEG_WBUF_OPEN;
		}
		if (r->am == SIFT_API_COL)
			granules = (int64) sift_cseg_dir_units(dir);
		if (!table)
			sift_dir_free(dir);
	}
	put_i64(row, ST_DATA_BYTES, sp->bytes);
	put_i64(row, ST_META_BYTES, Max(0, size - sp->bytes - free_bytes));
	put_percent(row, ST_UTIL_PCT, size - free_bytes, size);
	put_i32(row, ST_L0_SLABS, open);
	put_i32(row, ST_L0_PARTS, sealed);
	put_i32(row, ST_L1_PARTS, immutable);
	if (r->am == SIFT_API_COL)
		put_i64(row, ST_GRANULES, granules);
	if (sealed > 0)
		put_text(row, ST_MAINT_DUE, "slab_flush");
	put_i32(row, ST_MAINT_FAILURES, (int32) failures);
	if (!table)
		put_ts(row, ST_LAST_MAINT_AT, last_maint_at);
}

/* sift and sift_col of Format 1: seal and promote the buffers, merge what the policy picks, cut the free end of the file */
static void
maintain_directory(const SiftApiRel *r, MaintainResult *res, bool force)
{
	const SiftMaintOps *ops = sift_mops_of(r->rel);
	Relation	index = sift_mops_open_maintain(ops, RelationGetRelid(r->rel));
	SiftIndexStats before = {0},
				after = {0};
	uint64		busy_gen = 0;
	TimestampTz start = GetCurrentTimestamp();
	SiftJob		job = SIFT_JOB_PROMOTE;

	res->blocks_before = RelationGetNumberOfBlocks(index);
	if (!sift_maint_lock(index, false))
		res->busy = true;
	else
	{
		if (r->am == SIFT_API_BM25)
			sift_bm25_stats(index, &before);
		else
			sift_col_stats(index, &before);
		if (ops->rewrite_due != NULL && ops->rewrite_due(index) != NULL)
		{
			int			rewritten;

			sift_maint_unlock(index);
			rewritten = sift_mops_rewrite_ex(ops, index, &res->promoted);
			res->merged = Max(0, rewritten);
			job = SIFT_JOB_REWRITE;
		}
		else
		{
			res->promoted = promote_locked(ops, index, true, true);
			while (ops->merge_next(index, false, SIFT_GOAL_BACKGROUND, true, &busy_gen) == SIFT_STEP_DONE)
			{
				res->merged++;
				CHECK_FOR_INTERRUPTS();
			}
			sift_maint_unlock(index);
			if (res->merged > 0)
				job = SIFT_JOB_MERGE;
		}
		sift_maint_lock(index, true);
		sift_mops_reclaim_space(ops, index, DEBUG1);
		sift_maint_unlock(index);
		if (r->am == SIFT_API_BM25)
			sift_bm25_stats(index, &after);
		else
			sift_col_stats(index, &after);
		res->dead_rows = Max(0, before.dead_rows - after.dead_rows);
		sift_worker_ok(index, job, start);
	}
	res->blocks_after = RelationGetNumberOfBlocks(index);
	index_close(index, RowExclusiveLock);
}

/* a sift_table of Format 1: the steps of VACUUM on its segments and its file, without the indexes */
static void
maintain_table_f1(const SiftApiRel *r, MaintainResult *res, bool force)
{
	Oid			relid = RelationGetRelid(r->rel);
	SiftTblMaintain t = {0};

	sift_inspect_maintain_table_acl(r->rel);
	if (ConditionalLockRelationOid(relid, ShareUpdateExclusiveLock))
	{
		sift_tbl_maintain(r->rel, false, true, &t);
		UnlockRelationOid(relid, ShareUpdateExclusiveLock);
	}
	else
		t.busy = true;
	*res = (MaintainResult) {t.busy, t.dead_rows, t.promoted, t.merged, t.blocks_before, t.blocks_after};
}

static void
stamp_flag(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	meta->flags |= SIFT_META_QUARANTINED;
}

static int64
progress_total(Relation index, bool promote)
{
	SiftDirSnapshot *snap = sift_dir_read(index);
	int64		n = 0;
	SiftSegKind kind = promote ? SIFT_SEG_WBUF_SEALED : SIFT_SEG_IMMUTABLE;

	for (int i = 0; i < snap->nsegs; i++)
		n += snap->segs[i].kind == kind;
	sift_dir_free(snap);
	return n;
}

static void
quarantine_mark(Relation rel, bool already_flagged, int sqlerrcode pg_attribute_unused(), const char *reason pg_attribute_unused())
{
	if (!already_flagged)
		sift_dir_update(rel, &(SiftDirChange) {.fn = stamp_flag, .extra = InvalidBuffer});
}

static bool
long_words(Relation rel)
{
	return (sift_dir_read(rel)->meta.flags & SIFT_META_LONG_WORDS) != 0;
}

const SiftInspectOps sift_directory_inspect_ops = {
	.space = space_directory,
	.parts = parts_col_f1,
	.status = fill_f1,
	.maintain = maintain_directory,
	.progress_total = progress_total,
	.quarantine_mark = quarantine_mark,
	.quarantine_flags = sift_store_meta_flags,
	.long_words = long_words,
	.format_note = {
		[SIFT_API_COL] = "Format 1.x (fully supported; optional REINDEX INDEX CONCURRENTLY upgrades to Format 2.0)"
	}
};

const SiftInspectOps sift_f1_table_inspect_ops = {
	.space = space_table_f1,
	.parts = parts_table_f1,
	.status = fill_f1,
	.maintain = maintain_table_f1,
	.progress_total = progress_total,
	.format_note = {
		[SIFT_API_TABLE] = "Format 1.x (fully supported; optional SELECT * FROM sift.upgrade_table(...) upgrades to Format 2.0)"
	}
};

void
sift_f1_verify_run(SiftCheck *ck, Relation index, bool heapallindexed,
				   const SiftF1VerifyOps *ops, void *ctx,
				   SiftDirSnapshot **snap_p, const SiftSegEntry **seg_p,
				   MemoryContext *cxt_out, Snapshot *snap_out, SiftErrCtx *errctx)
{
	MemoryContext old = CurrentMemoryContext;
	Snapshot	snapshot = RegisterSnapshot(GetTransactionSnapshot());
	MemoryContext cxt = sift_mem_allocset_create(old, ops->cxt_name);
	SiftMemTracker mt;
	bool		listed, sound;

	*cxt_out = cxt;
	*snap_out = snapshot;
	MemoryContextSwitchTo(cxt);
	sift_mem_init_sub(&mt, ops->tracker_name, cxt, false, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	sift_errctx_push_diagnostic(errctx, RelationGetRelid(index));
	sound = listed = sift_check_step(ck, SIFT_CHECK_WHOLE, ops->step_store, ctx);
	if (listed && ops->after_store)
		ops->after_store(ctx);
	for (int i = 0; listed && i < (*snap_p)->nsegs; i++)
	{
		*seg_p = &(*snap_p)->segs[i];
		sift_errctx_segment(errctx, (*seg_p)->gen);
		sound &= sift_check_step(ck, (*seg_p)->gen, ops->step_segment, ctx);
		if (ops->seg_test_gate)
			SIFT_TEST_GATE(sift_test_check_gate, ops->seg_test_gate);
		sift_mem_assert_within(&mt);
	}
	sift_errctx_whole(errctx);
	if (sound)
		sound = sift_check_step(ck, SIFT_CHECK_WHOLE, ops->step_totals, ctx);
	if (sound && ops->step_extra)
		sound = ops->step_extra(ck, ctx);
	if (sound && heapallindexed)
		sift_check_step(ck, SIFT_CHECK_WHOLE, ops->step_heap, ctx);
	sift_mem_assert_within(&mt);
	sift_errctx_pop(errctx);
	if (ops->cleanup)
		ops->cleanup(ctx);
	UnregisterSnapshot(snapshot);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cxt);
}
