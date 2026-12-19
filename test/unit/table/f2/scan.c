/*
 * test/unit/table/f2/scan.c - Bounded scan windows, granule coverage and captured column deltas (table/f2/scan.c). A page of a bitmap or a sample scan
 * holds every version the snapshot sees at its virtual block, more than the offsets of a block where versions of a row overlap, and ignores the offsets of a bitmap that no
 * block holds (0 and past SIFT_TBL_ROWS_PER_VBLOCK).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "core/limits.h"
#include "test/common/bench.h"

#include "table/f2/scan.c"
#include "table/f2/scan_parallel.c"
#include "table/f2/page.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
MemoryContext TopTransactionContext = (MemoryContext) 1;
int			ParallelWorkerNumber = -1;

static SiftPlanSnapshot *fake_view;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

bool
sift_tbl_f2_prune_part(const SiftTblF2Prune *prune, bool has_col_delta, const SiftPartDesc *desc)
{
	return false;
}

int
sift_tbl_f2_prune_spans(const SiftTblF2Prune *prune, Relation rel, SiftF2Store *store, const SiftPartitionEntry *entry, bool has_col_delta, const SiftPartDesc *desc, SiftF2Spans *spans)
{
	uint32		ngran = (uint32) ((desc->nrows + SIFT_GRANULE_ROWS - 1) / SIFT_GRANULE_ROWS);

	spans->items = spans->local;
	spans->items[0][0] = 0;
	spans->items[0][1] = ngran;
	return 1;
}

/* the granule the page visit finds: its rows at offsets 1..PAGE_OFFS of virtual block PAGE_VBLOCK, each PAGE_VERSIONS times */
#define PAGE_VBLOCK		7
#define PAGE_OFFS		SIFT_TBL_ROWS_PER_VBLOCK
#define PAGE_VERSIONS	2
static uint64 page_tids[PAGE_OFFS * PAGE_VERSIONS];
static SiftF2GranuleBuf page_gb = {.nrows = PAGE_OFFS * PAGE_VERSIONS};
static int	page_held;

void
sift_tbl_f2_predicate_point(Relation rel, uint64 tid, Snapshot snap)
{
}

SiftPendDelIndex *
sift_tbl_f2_pending_index_head(Relation rel, uint64 part_id, BlockNumber pd_head, Snapshot snap)
{
	return NULL;
}

void
sift_pdel_idx_free(SiftPendDelIndex *px)
{
}

const SiftPlanSnapshot *
sift_col_delta_scan_set_view(SiftColDeltaScan *ds, const SiftPlanSnapshot *view)
{
	return view;
}

const SiftColDeltaGranMap *
sift_col_delta_scan_map(SiftColDeltaScan *ds, const SiftPartitionEntry *entry, const SiftF2GranuleBuf *gb)
{
	return NULL;
}

SiftColDeltaPartMap *
sift_col_delta_scan_part_map(const SiftColDeltaScan *ds)
{
	return NULL;
}

bool
sift_tbl_f2_vis_row(SiftTblVis *v, SiftF2GranuleBuf *gb, uint16 row, const SiftPendDelIndex *pdel)
{
	return true;
}

bool
sift_tbl_f2_vis_scan_dirty_row(SiftTblVis *v, SiftF2Store **store, SiftF2GranuleBuf *gb, uint16 row,
							   const SiftPartitionEntry *entry, uint64 manifest_ver, SiftF2Loc *relocated, bool *use_relocated)
{
	*use_relocated = false;
	return true;
}

const uint64 *
sift_f2_gbuf_tids(SiftF2GranuleBuf *gb)
{
	return page_tids;
}

SiftF2GranuleBuf *
sift_f2_gbuf_ref(SiftF2GranuleBuf *gb)
{
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_hold(SiftF2GranuleBuf *gb)
{
	page_held++;
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_hold_ref(SiftF2GranuleBuf *gb)
{
	return sift_f2_gbuf_hold(sift_f2_gbuf_ref(gb));
}

void
sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb)
{
	page_held--;
}

SiftF2TidScan *
sift_f2_tid_scan_open(Relation rel, SiftF2Store *store, MemoryContext cx)
{
	return NULL;
}

const SiftPlanSnapshot *
sift_f2_tid_scan_view(const SiftF2TidScan *scan)
{
	return fake_view;
}

void
sift_f2_tid_scan_visit(const SiftF2TidScan *scan, uint64 tid_lo, uint64 tid_hi, SiftF2GranuleLoader load, SiftF2GranuleVisit cb, void *arg)
{
	SiftPartitionEntry entry = {.part_id = 1};

	SiftPartTailView tail = {.pd_head = InvalidBlockNumber};

	(void) cb(&page_gb, &entry, &tail, arg);
}

/* Every version of every offset, in order of offset; then the offsets of a bitmap, those out of a block left out */
static void
check_page_versions(void)
{
	SiftTblF2Scan s = {0};
	SiftTblF2Page pg = {.vis = &s.vis,.owner = CurrentMemoryContext,.cx = AllocSetContextCreate(CurrentMemoryContext, "page", ALLOCSET_SMALL_SIZES)};
	static const OffsetNumber offs[] = {0, 1, 5, PAGE_OFFS, PAGE_OFFS + 1, PG_UINT16_MAX};
	OffsetNumber prev = 0;

	s.page = &pg;
	for (int v = 0; v < PAGE_VERSIONS; v++)
		for (int o = 1; o <= PAGE_OFFS; o++)
			page_tids[v * PAGE_OFFS + o - 1] = ((uint64) PAGE_VBLOCK << 16) | (uint64) o;
	page_load(&pg, PAGE_VBLOCK, NULL, -1);
	SIFT_CHECKF(pg.n == PAGE_OFFS * PAGE_VERSIONS, "a page of %d versions holds %u", PAGE_OFFS * PAGE_VERSIONS, pg.n);
	SIFT_CHECKF(page_held == (int) pg.n, "%d granule references held for %u rows", page_held, pg.n);
	for (uint32 i = 0; i < pg.n; i++)
	{
		SIFT_CHECKF(pg.rows[i].off >= prev && pg.rows[i].off >= 1 && pg.rows[i].off <= PAGE_OFFS, "row %u at offset %u after %u", i, pg.rows[i].off, prev);
		prev = pg.rows[i].off;
	}
	SIFT_CHECK(sift_tbl_f2_scan_page_max_off(&s.base) == PAGE_OFFS);
	page_load(&pg, PAGE_VBLOCK, offs, lengthof(offs));
	SIFT_CHECKF(pg.n == 3 * PAGE_VERSIONS, "the 3 offsets of a block of the bitmap read %u rows", pg.n);
	SIFT_CHECK(!sift_tbl_f2_scan_page_seek(&s.base, 2) && sift_tbl_f2_scan_page_seek(&s.base, 5) && pg.rows[pg.pos].off == 5);
	page_clear(&pg);
	SIFT_CHECKF(page_held == 0, "%d granule references left after the page went", page_held);
}

int
main(void)
{
	enum { NPARTS = 20, GRANULES_PER_PART = 125000 };
	UnitCursor cursor = {0};
	ScanWindow window = {0};
	SiftTblF2Scan scan = {.cx = CurrentMemoryContext};
	SiftPlanSnapshot view = {0};
	SiftPartitionEntry part_entry = {.part_id = 1,.flags = SIFT_PARTENTRY_HAS_COL_DELTA};
	SiftColDeltaDirEntry cd_entries[5] = {{.blkno = 42}};
	SiftPartTailView tail = {.has_col_delta = true,.cd_entries = cd_entries,.ncd_entries = lengthof(cd_entries)};
	SiftPartDesc *descs;
	SiftPlanPartList partlist = {0};
	Size bytes = offsetof(SiftTblF2Parallel, frozen) + sizeof(ScanPartRef) * NPARTS + sizeof(cd_entries);
	uint64 total = 0;
	SiftTblF2Parallel *par;

	sift_limit_eff[SIFT_LIM_f2_granule_rows] = SIFT_GRANULE_ROWS;
	SIFT_CHECKF(sizeof(ScanUnit) <= 32, "sizeof(ScanUnit) is %zu, expected <= 32", sizeof(ScanUnit));

	descs = palloc0(sizeof(SiftPartDesc) * NPARTS);
	for (int i = 0; i < NPARTS; i++)
	{
		descs[i].part_gen = (uint64) (i + 1);
		descs[i].nrows = (uint64) GRANULES_PER_PART * SIFT_GRANULE_ROWS;
	}
	partlist.parts = descs;
	partlist.nparts = NPARTS;
	view.npartitions = 1;
	view.partitions = &part_entry;
	view.partlists = &partlist;
	view.tails = &tail;
	fake_view = &view;

	SIFT_CHECK(sizeof(SiftTblF2Parallel) <= 256 * 1024);
	SIFT_CHECK(sizeof(UnitCursor) + sizeof(ScanWindow) + 2 * BLCKSZ <= 64 * 1024);
	par = palloc0(bytes);
	sift_scan_freeze_parts(par, &view, bytes);
	cd_entries[0].blkno = 43;
	SIFT_CHECK(par->nfrozen == NPARTS);
	SIFT_CHECK(par->frozen[0].tail.ncd_entries == lengthof(cd_entries));
	SIFT_CHECK(par->frozen[NPARTS - 1].cd_off == par->frozen[0].cd_off);
	SIFT_CHECK(((SiftColDeltaDirEntry *) ((char *) par + par->frozen[0].cd_off))[0].blkno == 42);
	scan.par = par;
	scan.root = par->root;
	while (list_units(&scan, &cursor, &window, total))
	{
		SIFT_CHECK(window.nparts <= 16 && window.n <= 32);
		for (int i = 0; i < window.n; i++)
		{
			ScanUnit *unit = &window.units[i];
			ScanPartRef *part = &window.parts[unit->part_idx];

			SIFT_CHECK(part->desc.part_gen == total / GRANULES_PER_PART + 1);
			SIFT_CHECK(unit->first == total % GRANULES_PER_PART && unit->n > 0);
			SIFT_CHECK(window.prefix[i] == total);
			total += unit->n;
			SIFT_CHECK(window.prefix[i + 1] == total);
		}
	}
	SIFT_CHECK(total == (uint64) NPARTS * GRANULES_PER_PART);
	pfree(par);
	pfree(descs);
	check_page_versions();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
bool sift_f2_slab_desc_read(Relation rel, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber l0_head, SiftPartDesc *d, MemoryContext mcxt) { pgshim_unreached("sift_f2_slab_desc_read"); }
Page sift_mf_read_dir(Relation rel, BlockNumber blk, uint16 level, int *pages) { pgshim_unreached("sift_mf_read_dir"); }
void sift_part_tail_read_captured(Relation rel, const struct SiftPartitionEntry *entry, uint64 version, SiftPartTailView *out) { pgshim_unreached("sift_part_tail_read_captured"); }
void sift_source_begin(SiftSourceCursor *cursor, const SiftPartitionEntry *entry) { pgshim_unreached("sift_source_begin"); }
bool sift_source_next(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *cursor, SiftSourcePage *page) { pgshim_unreached("sift_source_next"); }
bool sift_tbl_f2_prune_slab(const SiftTblF2Prune *p, const SiftPartTailView *tv) { pgshim_unreached("sift_tbl_f2_prune_slab"); }
void sift_test_phase_wait(int phase) { pgshim_unreached("sift_test_phase_wait"); }
SiftF2GranuleBuf * sift_f2_gcache_get(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 g) { pgshim_unreached("sift_f2_gcache_get"); }
