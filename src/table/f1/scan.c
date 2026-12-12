/*
 * table/f1/scan.c - sequential, TID range, parallel, bitmap and index scans of a sift_table, TID fetches, ANALYZE sampling
 * and CREATE INDEX (docs/COL-TAM.md section 4). Every row returned goes through sift_tbl_visible.
 *
 * A scan reads, in order, the write buffers (a page copy at a time, rows in slot order) and the column groups (a unit of the
 * engine at a time, table/f1/gscan/gscan.c). It works on a private copy of the directory taken at begin, protected by its registered
 * snapshot (P4 of core/f1/store/store.h). scan_next_version is the one iterator over the stored row versions; what to do with a version
 * (visibility, index build verdict) is the caller's.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/tableam.h"
#include "access/xact.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/am.h"
#include "core/dispatch.h"
#include "core/errctx.h"
#include "table/f1/table.h"
#include "table/f1/scan_int.h"

/*
 * The leader's image of the scan, built when the executor asks for its size and handed to the shared memory it allocates by that size:
 * the directory has the size it has, and what is shared is what the size was taken from. Images are taken in the order the scans are
 * initialized; a transaction or subtransaction that ends drops those not yet taken.
 */
typedef struct ParImage
{
	Oid			relid;
	Size		len;
	SiftTblParallel *par;
} ParImage;

static List *par_images;
static bool par_hooked;

static void
par_xact_end(XactEvent event, void *arg)
{
	par_images = NIL;
}

static void
par_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg)
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		par_images = NIL;
}

static SiftTblSeg *
segment_map(SiftTblSeg *map, const SiftTblScanSeg *seg)
{
	if (map->gen != seg->gen)
	{
		map->gen = seg->gen;
		map->hdr = seg->hdr;
		map->vbase = seg->vbase;
		map->vcap = seg->vcap;
		map->npages = 0;
	}
	return map;
}

static uint32
snapshot_segments(Relation rel, const SiftTblRel *st, SiftTblScanSeg *segs, SiftTblSeg *map)
{
	uint32		pages = 0;

	/* Leave the first page table ready for a forward scan. */
	sift_phase_visit(sift_resource_id(table_segment_scan, snapshot_segments_visits, count));
	for (int i = st->nwbuf - 1; i >= 0; i--)
	{
		const SiftTblSeg *w = &st->wbuf[i];

		segs[i] = (SiftTblScanSeg) {.gen = w->gen,.hdr = w->hdr,.vbase = w->vbase,.vcap = w->vcap};
		sift_tbl_seg_load(rel, segment_map(map, &segs[i]));
		segs[i].npages = map->npages;
		pages += map->npages;
	}
	return pages;
}

static ParImage *
par_image_build(Relation rel)
{
	SiftTblRel *st = sift_tbl_rel(rel);
	ParImage   *im;
	MemoryContext old;
	Size		dir_len;
	SiftTblScanSeg *seg;
	SiftTblSeg	map = {0};

	sift_phase_visit(sift_resource_id(table_segment_scan, par_image_build_visits, count));
	sift_tbl_refresh(rel, st);
	sift_xact_touch();
	if (!par_hooked)
	{
		sift_xact_callback(par_xact_end, NULL);
		sift_subxact_callback(par_subxact_end, NULL);
		par_hooked = true;
	}
	old = MemoryContextSwitchTo(TopTransactionContext);
	dir_len = sift_dir_bytes(st->dir);
	im = palloc0(sizeof(ParImage));
	im->relid = RelationGetRelid(rel);
	im->len = SIFT_TBL_PAR_SEGS_AT(dir_len) + st->nwbuf * sizeof(SiftTblScanSeg);
	im->par = palloc0(im->len);
	MemoryContextSwitchTo(old);
	im->par->nsegs = st->nwbuf;
	im->par->dir_len = dir_len;
	memcpy(im->par->data, st->dir, dir_len);
	seg = (SiftTblScanSeg *) ((char *) im->par + SIFT_TBL_PAR_SEGS_AT(dir_len));
	im->par->nwbuf = snapshot_segments(rel, st, seg, &map);
	im->par->nunits = im->par->nwbuf + SIFT_TBL_NEXT_VBLOCK(&st->dir->meta) / SIFT_SB_PAGES + 1;
	return im;
}

Size
sift_tbl_parallelscan_estimate(Relation rel)
{
	ParImage   *im = par_image_build(rel);
	MemoryContext old = MemoryContextSwitchTo(TopTransactionContext);

	par_images = lappend(par_images, im);
	MemoryContextSwitchTo(old);
	return im->len;
}

Size
sift_tbl_parallelscan_initialize(Relation rel, ParallelTableScanDesc pscan)
{
	SiftTblParallel *par = (SiftTblParallel *) pscan;
	Size		len = 0;

	sift_phase_visit(sift_resource_id(table_segment_scan, tbl_parallelscan_initialize_visits, count));
	foreach_ptr(ParImage, im, par_images)
		if (im->relid == RelationGetRelid(rel))
		{
			len = im->len;
			memcpy(par, im->par, len);
			par_images = foreach_delete_current(par_images, im);
			pfree(im->par);
			pfree(im);
			break;
		}
	SIFT_INVARIANT(len > 0, "sift_table: a parallel scan is initialized without the image its size was taken from");
	sift_set_phs_rel(pscan, rel);
	par->base.phs_syncscan = false;
	par->base.phs_snapshot_any = false;
	par->base.phs_snapshot_off = 0;
	pg_atomic_init_u64(&par->next, 0);
	SIFT_COL_OPEN_GATE();
	return len;
}

void
sift_tbl_parallelscan_reinitialize(Relation rel, ParallelTableScanDesc pscan)
{
	pg_atomic_write_u64(&((SiftTblParallel *) pscan)->next, 0);
}

/* Back to the position before the first row */
static void
scan_rewind(SiftTblScan *s)
{
	s->cursor.index = 0;
	s->cursor.first = 0;
	s->dpos = 0;
	s->nrows = s->ri = 0;
	s->cur = NULL;
	s->in_groups = s->groups_done = false;
	s->fresh = true;
}

static void
scan_open_state(Relation rel, SiftTblScan *s)
{
	SiftTblRel *st = s->st;

	sift_phase_visit(sift_resource_id(table_segment_scan, scan_open_state_visits, count));
	sift_tbl_refresh(rel, st);
	if (s->par)
	{
		s->dir = sift_tbl_par_dir(s->par);
		sift_tomb_sync_at(rel, &st->tomb, s->dir);
		s->seg = sift_tbl_par_seg(s->par);
		s->nseg = s->par->nsegs;
		s->ndpages = s->par->nwbuf;
	}
	else
	{
		SiftTblScanSeg *seg = palloc_array(SiftTblScanSeg, st->nwbuf);

		sift_tomb_sync(rel, &st->tomb);
		s->dir = sift_dir_copy(st->dir);
		s->ndpages = snapshot_segments(rel, st, seg, &s->map);
		s->seg = seg;
		s->nseg = st->nwbuf;
	}
	s->cursor = (SiftTblCursor) {0};
	scan_rewind(s);
}

/* Frees what the state of scan_open_state holds */
static void
scan_close_state(SiftTblScan *s)
{
	elog(DEBUG1, "sift_table buffer walk pages=" UINT64_FORMAT " comparisons=" UINT64_FORMAT " transitions=" UINT64_FORMAT
		 " reversals=" UINT64_FORMAT " map=%zu", s->cursor.requests, s->cursor.comparisons, s->cursor.transitions,
		 s->cursor.reversals, sizeof(s->map) + s->nseg * sizeof(*s->seg));
	if (!s->par)
	{
		pfree((SiftTblScanSeg *) s->seg);
		pfree((SiftDirSnapshot *) s->dir);
	}
	if (s->g)
		sift_tbl_gscan_end(s->g);
	s->seg = NULL;
	s->g = NULL;
	s->nlrows = s->lri = s->nltids = s->lti = 0;
	s->lsb = PG_UINT32_MAX;
}

TableScanDesc
sift_tbl_scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan,
					uint32 flags)
{
	SiftTblScan *s = palloc0(sizeof(SiftTblScan));

	s->base.rs_rd = rel;
	s->ops = &sift_tbl_f1_ops;
	s->desc = RelationGetDescr(rel);
	s->base.rs_snapshot = snapshot;
	s->base.rs_nkeys = nkeys;
	s->base.rs_key = key;
	s->base.rs_flags = flags;
	s->base.rs_parallel = pscan;
	s->par = (SiftTblParallel *) pscan;
	/* an ANALYZE scan has no snapshot: it judges rows with SnapshotSelf */
	if (snapshot)
	{
		if (IsMVCCSnapshot(snapshot))
		{
			s->base.rs_snapshot = RegisterSnapshot(snapshot);
			s->snap_registered = true;
		}
		PredicateLockRelation(rel, snapshot);
	}
	s->st = sift_tbl_rel(rel);
	pgstat_count_heap_scan(rel);
	sift_tbl_auto_defrag_tick(rel, s->st);
	s->sample_blk = InvalidBlockNumber;
	s->copy = palloc(BLCKSZ);
	s->rowcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_table scan row", ALLOCSET_DEFAULT_SIZES);
	scan_open_state(rel, s);
	sift_tbl_scan_note(rel, s->st);
	return &s->base;
}

void
sift_tbl_scan_end(TableScanDesc scan)
{
	SiftTblScan *s = (SiftTblScan *) scan;

	sift_end_bitmap_scan(scan);
	if (s->snap_registered)
		UnregisterSnapshot(scan->rs_snapshot);
	if (scan->rs_flags & SO_TEMP_SNAPSHOT)
		UnregisterSnapshot(scan->rs_snapshot);
	scan_close_state(s);
	pfree(s->copy);
	MemoryContextDelete(s->rowcxt);
	pfree(s);
}

void
sift_tbl_scan_rescan(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat, bool allow_sync,
					 bool allow_pagemode)
{
	SiftTblScan *s = (SiftTblScan *) scan;

	sift_end_bitmap_scan(scan);
	scan_close_state(s);
	s->nbrows = s->bri = 0;
	s->sample_blk = InvalidBlockNumber;
	scan_open_state(scan->rs_rd, s);
}

typedef enum ScanUnit
{
	UNIT_NONE,
	UNIT_WBUF_PAGE,			/* a write buffer page copy is in s->copy */
	UNIT_GROUPS					/* s->g reads a range of superblocks of the column groups */
} ScanUnit;

/* Points the group reader at the superblocks [lo, hi) that the TID range (if any) leaves; false when there are none */
static bool
scan_groups(Relation rel, SiftTblScan *s, uint32 lo, uint32 hi)
{
	if (s->range)
	{
		lo = Max(lo, ItemPointerGetBlockNumberNoCheck(&s->mintid) / SIFT_SB_PAGES);
		hi = Min(hi, ItemPointerGetBlockNumberNoCheck(&s->maxtid) / SIFT_SB_PAGES + 1);
	}
	if (lo >= hi)
		return false;
	if (s->g == NULL)
		s->g = scan_gscan(s, s->base.rs_snapshot);
	sift_tbl_gscan_range(s->g, lo, hi);
	s->in_groups = true;
	return true;
}

/* Bitmap and sample scans address the same snapshot by virtual block. */
bool
scan_load_vblock(SiftTblScan *s, BlockNumber vblock, uint64 *gen)
{
	int			lo = 0,
				hi = s->nseg;

	sift_phase_visit(sift_resource_id(table_segment_scan, scan_load_vblock_visits, count));
	while (lo < hi)
	{
		int			mid = (lo + hi) / 2;
		const SiftTblScanSeg *seg = &s->seg[mid];
		bool		held;

		if (vblock < seg->vbase)
			hi = mid;
		else if (vblock >= seg->vbase + seg->vcap)
			lo = mid + 1;
		else
			return sift_tbl_load_vblock_in(s->base.rs_rd, segment_map(&s->map, seg), 1, vblock, s->copy, gen, &held);
	}
	return false;
}

static bool
load_page(SiftTblScan *s, const SiftTblScanSeg *seg, uint32 idx)
{
	Relation	rel = s->base.rs_rd;
	Buffer		buf;
	Page		page;

	if (s->range && (seg->vbase + idx < ItemPointerGetBlockNumberNoCheck(&s->mintid) ||
					 seg->vbase + idx > ItemPointerGetBlockNumberNoCheck(&s->maxtid)))
		return false;
	s->cursor.requests++;
	buf = ReadBuffer(rel, sift_tbl_wbuf_page(rel, segment_map(&s->map, seg), idx));
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, seg->gen);
	page = BufferGetPage(buf);
	if (TBL_PAGE(page)->flags & SIFT_TBL_PAGE_OVFDATA)
	{
		UnlockReleaseBuffer(buf);
		return false;
	}
	memcpy(s->copy, page, BLCKSZ);
	UnlockReleaseBuffer(buf);
	s->cur = seg;
	s->curv = seg->vbase + idx;
	s->nrows = TBL_PAGE(s->copy)->nrows;
	s->ri = 0;
	return true;
}

/* The snapshot fixes each ordinal range even if the open buffer acquires pages later. */
bool
scan_load_ordinal(SiftTblScan *s, uint32 ordinal)
{
	SiftTblCursor *c = &s->cursor;
	const SiftTblScanSeg *seg;
	uint32		idx;

	sift_phase_visit(sift_resource_id(table_segment_scan, scan_load_ordinal_visits, count));
	c->comparisons += 2;
	while (ordinal < c->first)
	{
		c->first -= s->seg[--c->index].npages;
		c->transitions++;
		c->comparisons++;
	}
	while (ordinal >= c->first + s->seg[c->index].npages)
	{
		c->first += s->seg[c->index++].npages;
		c->transitions++;
		c->comparisons++;
	}
	seg = &s->seg[c->index];
	idx = ordinal - c->first;
	return load_page(s, seg, idx);
}

/* The next unit of work: a write buffer page with rows (into s->copy) or the column groups */
static ScanUnit
scan_next_unit(Relation rel, SiftTblScan *s)
{
	sift_phase_visit(sift_resource_id(table_segment_scan, scan_next_unit_visits, count));
	for (;;)
	{
		uint32		ordinal;

		if (s->par)
		{
			uint64		u = pg_atomic_fetch_add_u64(&s->par->next, 1);

			if (u >= s->par->nunits)
				return UNIT_NONE;
			if (u >= s->par->nwbuf)
			{
				if (scan_groups(rel, s, u - s->par->nwbuf, u - s->par->nwbuf + 1))
					return UNIT_GROUPS;
				continue;
			}
			ordinal = u;
		}
		else
		{
			if (s->dpos >= s->ndpages)
			{
				if (s->groups_done)
					return UNIT_NONE;
				s->groups_done = true;
				return scan_groups(rel, s, 0, PG_UINT32_MAX) ? UNIT_GROUPS : UNIT_NONE;
			}
			ordinal = s->dpos++;
		}
		if (scan_load_ordinal(s, ordinal))
			return UNIT_WBUF_PAGE;
	}
}

/* The write buffer page before the one in the copy, backward; UNIT_NONE before the first */
static ScanUnit
scan_prev_unit(SiftTblScan *s)
{
	while (s->dpos > 1)
		if (scan_load_ordinal(s, --s->dpos - 1))
		{
			s->ri = s->nrows + 1;
			return UNIT_WBUF_PAGE;
		}
	return UNIT_NONE;
}

static bool
scan_in_range(SiftTblScan *s, ItemPointer tid)
{
	return !s->range || (ItemPointerCompare(tid, &s->mintid) >= 0 && ItemPointerCompare(tid, &s->maxtid) <= 0);
}

/* The next row of the column groups in the range of the scan, in the direction of step: false once they have no more */
static bool
groups_step(SiftTblScan *s, SiftTblRowVer *rv, bool (*step) (SiftTblGroupScan *g, SiftTblRowVer *rv))
{
	ItemPointerData tid;

	while (step(s->g, rv))
	{
		sift_key_to_tid(rv->key, &tid);
		if (scan_in_range(s, &tid))
			return true;
	}
	return false;
}

/* The next stored row version, visible or not: a write buffer record or a row of a column group (rv->xmin unset). rv->tuple is not set. */
bool
scan_next_version(Relation rel, SiftTblScan *s, SiftTblRowVer *rv)
{
	for (;;)
	{
		ItemPointerData tid;

		if (s->in_groups)
		{
			if (groups_step(s, rv, sift_tbl_gscan_next))
				return true;
			s->in_groups = false;
		}
		else if (s->ri < s->nrows)
		{
			s->ri++;
			if ((s->rec = sift_tbl_page_rec(s->copy, s->cur->gen, s->ri)) == NULL)
				continue;
			ItemPointerSet(&tid, s->curv, s->ri);
			if (!scan_in_range(s, &tid))
				continue;
			sift_tbl_rowver(rv, &tid, s->rec);
			return true;
		}
		else if (scan_next_unit(rel, s) == UNIT_NONE)
			return false;
	}
}

/* Backward from the row last returned: the same versions in the opposite order (the column groups from their last row, then the write buffer pages) */
static bool
scan_prev_version(SiftTblScan *s, SiftTblRowVer *rv)
{
	for (;;)
	{
		ItemPointerData tid;

		if (s->in_groups)
		{
			if (groups_step(s, rv, sift_tbl_gscan_prev))
				return true;
			s->in_groups = s->groups_done = false;
			s->cur = NULL;
			s->ri = 0;
			s->dpos = s->ndpages + 1;
		}
		else if (s->cur != NULL && s->ri > 1)
		{
			s->ri--;
			if ((s->rec = sift_tbl_page_rec(s->copy, s->cur->gen, s->ri)) == NULL)
				continue;
			ItemPointerSet(&tid, s->curv, s->ri);
			if (!scan_in_range(s, &tid))
				continue;
			sift_tbl_rowver(rv, &tid, s->rec);
			return true;
		}
		else if (scan_prev_unit(s) == UNIT_NONE)
			return false;
	}
}

/* A backward scan that has not read yet starts after the last row */
static void
scan_seek_end(Relation rel, SiftTblScan *s)
{
	s->cursor.index = s->nseg;
	s->cursor.first = s->ndpages;
	s->dpos = s->ndpages + 1;
	s->groups_done = true;
	if ((s->in_groups = scan_groups(rel, s, 0, PG_UINT32_MAX)))
		sift_tbl_gscan_seek_end(s->g);
}

/* The row of the version scan_next_version returned last (palloc'd, t_self set) */
static HeapTuple
scan_version_tuple(Relation rel, SiftTblScan *s, SiftTblRowVer *rv)
{
	ItemPointerData tid;

	if (s->in_groups)
		return sift_tbl_gscan_tuple(s->g);
	sift_key_to_tid(rv->key, &tid);
	sift_tbl_rowver_tuple(rel, rv, s->rec, s->cur->gen, &tid);
	return rv->tuple;
}

/* Hands the version scan_next_version returned last to slot: a row of a column group is decoded when the slot is read */
void
scan_store(Relation rel, SiftTblScan *s, SiftTblRowVer *rv, TupleTableSlot *slot)
{
	if (s->in_groups && sift_tbl_slot_is_lazy(slot))
	{
		ItemPointerData tid;
		uint32		pos;
		uint32		token = sift_tbl_gscan_cursor(s->g, &tid, &pos);

		sift_tbl_slot_store_group(slot, rel, &tid, s->g, token, pos);
	}
	else
		sift_tbl_store(slot, scan_version_tuple(rel, s, rv));
}

/* The next visible row into slot in the direction of the scan; false at the end */
static bool
scan_next_slot(Relation rel, SiftTblScan *s, TupleTableSlot *slot, bool forward)
{
	SiftTblRowVer rv;

	while (forward ? scan_next_version(rel, s, &rv) : scan_prev_version(s, &rv))
		if ((s->in_groups && sift_tbl_gscan_plain(s->g)) || sift_tbl_visible(rel, s->st, s->base.rs_snapshot, &rv))
		{
			scan_store(rel, s, &rv, slot);
			return true;
		}
	return false;
}

static bool
next_stored(TableScanDesc scan, SiftTblRowVer *rv)
{
	SiftTblScan *s = (SiftTblScan *) scan;

	if (!scan_next_version(scan->rs_rd, s, rv))
		return false;
	rv->tuple = scan_version_tuple(scan->rs_rd, s, rv);
	return true;
}

bool
sift_tbl_scan_next_stored(TableScanDesc scan, SiftTblRowVer *rv)
{
	SiftErrCtx	ctx;
	bool		found;

	sift_errctx_push(&ctx, RelationGetRelid(scan->rs_rd));
	found = next_stored(scan, rv);
	sift_errctx_pop(&ctx);
	return found;
}

static bool
getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	SiftTblScan *s = (SiftTblScan *) scan;

	bool		forward = ScanDirectionIsForward(direction);

	s->desc = slot->tts_tupleDescriptor;
	if (!s->fresh && s->cursor.forward != forward)
		s->cursor.reversals++;
	s->cursor.forward = forward;
	if (!forward && s->fresh)
		scan_seek_end(scan->rs_rd, s);
	s->fresh = false;
	if (scan_next_slot(scan->rs_rd, s, slot, forward))
		return true;
	ExecClearTuple(slot);
	scan_rewind(s);
	return false;
}

bool
sift_tbl_scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot)
{
	SiftErrCtx	ctx;
	bool		found;

	sift_errctx_push(&ctx, RelationGetRelid(scan->rs_rd));
	found = getnextslot(scan, direction, slot);
	sift_errctx_pop(&ctx);
	return found;
}

void
sift_tbl_scan_set_tidrange(TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid)
{
	SiftTblScan *s = (SiftTblScan *) scan;

	s->range = true;
	s->mintid = *mintid;
	s->maxtid = *maxtid;
}
