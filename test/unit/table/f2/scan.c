/*
 * test/unit/table/f2/scan.c - ScanUnit size, deduplicated part descriptors, and dynamic parallel unit granularity (table/f2/scan.c). A page of a bitmap or a sample scan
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
#include "table/f2/page.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
MemoryContext TopTransactionContext = (MemoryContext) 1;
int			ParallelWorkerNumber = -1;

static List *
stub_list_make1(void *p)
{
	List	   *l = palloc0(sizeof(List));

	l->type = T_List;
	l->length = 1;
	l->max_length = 1;
	l->elements = palloc(sizeof(ListCell));
	l->elements[0].ptr_value = p;
	return l;
}

List *
lappend(List *list, void *datum)
{
	if (list == NIL)
		return stub_list_make1(datum);
	list->elements = repalloc(list->elements, sizeof(ListCell) * (list->length + 1));
	list->elements[list->length++].ptr_value = datum;
	return list;
}

List *
list_delete_nth_cell(List *list, int n)
{
	memmove(&list->elements[n], &list->elements[n + 1], sizeof(ListCell) * (list->length - n - 1));
	list->length--;
	return list->length == 0 ? NIL : list;
}

static SiftPlanSnapshot *fake_view;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return CurrentMemoryContext;
}

void
sift_stage_flush_with_deletes(Relation rel)
{
}

SiftF2Store *
sift_f2_store_open(Relation rel)
{
	return NULL;
}

const SiftTblF2Prune *
sift_tbl_f2_prune_take_parallel(Oid relid)
{
	return NULL;
}

const SiftPlanSnapshot *
sift_f2_parallel_view(Relation rel, SiftF2Store *store, MemoryContext mcxt)
{
	return fake_view;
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

int
sift_xact_callback(XactCallback cb, void *arg)
{
	return 0;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return TopSubTransactionId;
}

void
sift_subxact_callback(SubXactCallback cb, void *arg)
{
}

Size
sift_morsel_size(uint32 n_parts)
{
	return sizeof(SiftMorselQueue) + (Size) (n_parts + 1) * sizeof(uint32);
}

static uint32 last_morsel_parts;
static uint64 last_morsel_total;

void
sift_morsel_init(SiftMorselQueue *q, uint32 n_parts, const uint32 *granules, uint32 n_participants)
{
	uint64		total = 0;

	for (uint32 i = 0; i < n_parts; i++)
		total += granules[i];
	last_morsel_parts = n_parts;
	last_morsel_total = total;
	q->total = (uint32) total;
	q->n_parts = n_parts;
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
	RelationData rel = {.rd_id = 12345};
	SiftPlanSnapshot view = {0};
	SiftPartitionEntry part_entry = {.part_id = 1,.flags = SIFT_PARTENTRY_HAS_COL_DELTA};
	SiftColDeltaDirEntry cd_entries[5] = {{.blkno = 42}};
	SiftPartTailView tail = {.has_col_delta = true,.cd_entries = cd_entries,.ncd_entries = lengthof(cd_entries)};
	SiftPartDesc *descs;
	SiftPlanPartList partlist = {0};
	Size		est,
				len;
	ParallelTableScanDesc pscan;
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

	est = sift_tbl_f2_parallelscan_estimate(&rel);
	SIFT_CHECKF(est <= 4 * 1024 * 1024, "parallel DSM estimate %zu exceeds 4 MiB bound for %d granules", est, NPARTS * GRANULES_PER_PART);
	pscan = palloc0(est);
	len = sift_tbl_f2_parallelscan_initialize(&rel, pscan);
	SIFT_CHECKF(len <= est, "initialize len %zu exceeds estimate %zu", len, est);
	par = (SiftTblF2Parallel *) pscan;
	cd_entries[0].blkno = 43;
	SIFT_CHECK(par_parts(par)[0].cd_nentries == lengthof(cd_entries));
	SIFT_CHECK(par_parts(par)[NPARTS - 1].cd_off == par_parts(par)[0].cd_off);
	SIFT_CHECK(((SiftColDeltaDirEntry *) ((char *) par + par_parts(par)[0].cd_off))[0].blkno == 42);
	SIFT_CHECKF(last_morsel_parts == par->nunits, "morsel queue parts match nunits");
	SIFT_CHECKF(last_morsel_total == (uint64) NPARTS * GRANULES_PER_PART, "total granules preserved (%llu)", (unsigned long long) last_morsel_total);
	pfree(pscan);
	pfree(descs);
	check_page_versions();
	return sift_check_summary();
}
