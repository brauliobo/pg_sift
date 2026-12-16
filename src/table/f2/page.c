#include "postgres.h"

#include "col/f2/meta.h"
#include "core/f2/gate.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/gcache.h"
#include "table/f2/scan_int.h"
#include "table/f2/slot.h"

typedef struct SiftTblF2PageRow
{
	OffsetNumber off;
	uint16		row;
	SiftF2GranuleBuf *gb;
	SiftColDeltaPartMap *pm;
	const SiftColDeltaGranMap *gm;
} SiftTblF2PageRow;

/* MEM[MEM-TBL-05]: struct SiftTblF2Page (lazy on bitmap/sample scan, its rows grown in owner + scan and patches contexts) */
struct SiftTblF2Page
{
	uint32		n;
	uint32		pos;
	uint32		cap;
	MemoryContext owner;
	Relation	rel;
	SiftF2Store *store;
	SiftTblVis *vis;
	SiftColDeltaScan *delta;
	SiftF2TidScan *scan;
	MemoryContext rowcx;
	SiftPendDelIndex *pdel;
	uint64		pdel_part;
	MemoryContext cx;			/* holds a reference of each part map the rows of the page read their patches of column deltas from, as the snapshot sees them */
	SiftTblF2Sample *sample;	/* the blocks of TABLESAMPLE, of the view of scan: they go with it */
	SiftTblF2PageRow *rows;		/* the versions the snapshot sees at the block, by offset, in the order met (more than one at an offset where versions of a row overlap) */
};

typedef struct PageLoad
{
	SiftTblF2Page *pg;
	BlockNumber vblock;
	bool		want[SIFT_TBL_ROWS_PER_VBLOCK + 1];
	bool		all;
} PageLoad;

static void
page_clear(SiftTblF2Page *pg)
{
	for (uint32 i = 0; i < pg->n; i++)
		sift_f2_gbuf_unhold(pg->rows[i].gb);
	pg->n = pg->pos = 0;
	MemoryContextReset(pg->cx);
}

static uint16
first_row_from(const SiftF2GranuleBuf *gb, uint64 addr)
{
	uint16		lo = 0,
				hi = gb->nrows;

	if (!gb->tids_sorted)
		return 0;
	while (lo < hi)
	{
		uint16		mid = (lo + hi) / 2;

		if (gb->tids[mid] < addr)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static bool
page_cb(SiftF2GranuleBuf *gb, const SiftPartitionEntry *entry, const SiftPartTailView *tail, void *arg)
{
	PageLoad   *pl = arg;
	SiftTblF2Page *pg = pl->pg;
	const uint64 *tids = sift_f2_gbuf_tids(gb);
	const SiftColDeltaGranMap *gm = sift_col_delta_scan_map(pg->delta, entry, gb);
	SiftColDeltaPartMap *pm = sift_col_delta_scan_part_map(pg->delta);

	if (pg->pdel_part != entry->part_id)
	{
		MemoryContext old = MemoryContextSwitchTo(pg->owner);

		sift_pdel_idx_free(pg->pdel);
		pg->pdel = sift_tbl_f2_pending_index_head(pg->rel, entry->part_id, tail->pd_head, pg->vis->snap);
		pg->pdel_part = entry->part_id;
		MemoryContextSwitchTo(old);
	}
	if (gm != NULL)
		sift_col_delta_part_map_hold_in(pg->cx, pm);
	for (uint16 r = first_row_from(gb, (uint64) pl->vblock << 16); r < gb->nrows; r++)
	{
		OffsetNumber off = tids[r] & 0xFFFF;

		if ((tids[r] >> 16) != pl->vblock || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK || (!pl->all && !pl->want[off]))
		{
			if (gb->tids_sorted && (tids[r] >> 16) > pl->vblock)
				break;
			continue;
		}
		if (!sift_tbl_f2_vis_row(pg->vis, gb, r, pg->pdel))
			continue;
		if (pg->n == pg->cap)
		{
			uint32		cap = Max(64, pg->cap * 2);

			/* check-memory: allow the versions the snapshot sees at one virtual block, a few for each of its offsets */
			pg->rows = pg->rows != NULL ? repalloc(pg->rows, cap * sizeof(SiftTblF2PageRow)) : MemoryContextAlloc(pg->owner, cap * sizeof(SiftTblF2PageRow));
			pg->cap = cap;
		}
		pg->rows[pg->n] = (SiftTblF2PageRow) {.off = off,.row = r,.gb = sift_f2_gbuf_hold_ref(gb),.pm = pm,.gm = gm};
		pg->n++;
	}
	return false;
}

static void
page_sort(SiftTblF2Page *pg)
{
	for (uint32 i = 1; i < pg->n; i++)
	{
		SiftTblF2PageRow r = pg->rows[i];
		uint32		j = i;

		for (; j > 0 && pg->rows[j - 1].off > r.off; j--)
			pg->rows[j] = pg->rows[j - 1];
		pg->rows[j] = r;
	}
}

SiftTblF2Page *
sift_tbl_f2_page_open(TableScanDesc scan, SiftF2Store *store, SiftTblVis *vis, SiftColDeltaScan *delta, MemoryContext parent, MemoryContext rowcx)
{
	MemoryContext owner = sift_mem_allocset_create(parent, "sift f2 tid scan");
	SiftTblF2Page *pg = MemoryContextAllocZero(owner, sizeof(*pg));

	pg->owner = owner;
	pg->rel   = scan->rs_rd;
	pg->store = store;
	pg->vis   = vis;
	pg->delta = delta;
	pg->rowcx = rowcx;
	pg->scan  = sift_f2_tid_scan_open(pg->rel, store, owner);
	pg->cx    = AllocSetContextCreate(owner, "sift f2 page patches", ALLOCSET_SMALL_SIZES);
	sift_col_delta_scan_set_view(delta, sift_f2_tid_scan_view(pg->scan));
	SIFT_F2_GATE(SIFT_F2_GATE_BITMAP_VIEW);
	return pg;
}

void
sift_tbl_f2_page_end(SiftTblF2Page *pg)
{
	page_clear(pg);
	MemoryContextDelete(pg->owner);
}

static void
page_load(SiftTblF2Page *pg, BlockNumber vblock, const OffsetNumber *offsets, int noffsets)
{
	PageLoad	pl = {.pg = pg,.vblock = vblock,.all = offsets == NULL};

	page_clear(pg);
	for (int i = 0; i < noffsets; i++)
		if (offsets[i] > 0 && offsets[i] <= SIFT_TBL_ROWS_PER_VBLOCK)
			pl.want[offsets[i]] = true;
	sift_tbl_f2_predicate_point(pg->rel, (uint64) vblock << 16, pg->vis->snap);
	sift_f2_tid_scan_visit(pg->scan, (uint64) vblock << 16, ((uint64) vblock << 16) | 0xFFFF, sift_f2_gcache_get, page_cb, &pl);
	page_sort(pg);
}

static bool
page_emit(SiftTblF2Page *pg, TupleTableSlot *slot)
{
	ExecClearTuple(slot);
	if (pg == NULL || pg->pos >= pg->n)
		return false;
	MemoryContextReset(pg->rowcx);
	sift_f2_slot_store(slot, pg->rel, pg->store, pg->rows[pg->pos].gb, pg->rows[pg->pos].row, pg->rows[pg->pos].pm, pg->rows[pg->pos].gm, pg->rowcx, NULL);
	pg->pos++;
	return true;
}

uint64 sift_tbl_f2_nvblocks(Relation rel) { return sift_col_meta_read(rel).next_vblock; }
BlockNumber sift_tbl_f2_nvblocks_clamped(Relation rel) { return (BlockNumber) Min(sift_tbl_f2_nvblocks(rel), (uint64) MaxBlockNumber); }

const struct SiftPlanSnapshot *
sift_tbl_f2_scan_page_view(TableScanDesc scan, MemoryContext *owner)
{
	SiftTblF2Page *pg = sift_tbl_f2_scan_page(scan, true);

	*owner = pg->owner;
	return sift_f2_tid_scan_view(pg->scan);
}

SiftF2Store *sift_tbl_f2_scan_page_store(TableScanDesc scan) { return sift_tbl_f2_scan_page(scan, true)->store; }

void sift_tbl_f2_scan_page_load(TableScanDesc scan, BlockNumber vblock, const OffsetNumber *offsets, int noffsets) { page_load(sift_tbl_f2_scan_page(scan, true), vblock, offsets, noffsets); }
bool sift_tbl_f2_scan_page_emit(TableScanDesc scan, TupleTableSlot *slot) { return page_emit(sift_tbl_f2_scan_page(scan, false), slot); }

OffsetNumber sift_tbl_f2_scan_page_max_off(TableScanDesc scan)
{
	SiftTblF2Page *pg = sift_tbl_f2_scan_page(scan, true);
	return pg->n > 0 ? pg->rows[pg->n - 1].off : InvalidOffsetNumber;
}

bool sift_tbl_f2_scan_page_seek(TableScanDesc scan, OffsetNumber off)
{
	SiftTblF2Page *pg = sift_tbl_f2_scan_page(scan, true);
	while (pg->pos < pg->n && pg->rows[pg->pos].off < off) pg->pos++;
	return pg->pos < pg->n && pg->rows[pg->pos].off == off;
}

SiftTblF2Sample **sift_tbl_f2_scan_sample_slot(TableScanDesc scan) { return &sift_tbl_f2_scan_page(scan, true)->sample; }
