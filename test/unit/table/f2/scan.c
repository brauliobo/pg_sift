/*
 * test/unit/table/f2/scan.c - ScanUnit size, deduplicated part descriptors, and dynamic parallel unit granularity (table/f2/scan.c).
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
sift_tbl_f2_prune_part(const SiftTblF2Prune *prune, const SiftPartitionEntry *entry, const SiftPartDesc *desc)
{
	return false;
}

int
sift_tbl_f2_prune_spans(const SiftTblF2Prune *prune, Relation rel, SiftF2Store *store, const SiftPartitionEntry *entry, const SiftPartDesc *desc, SiftF2Spans *spans)
{
	uint32		ngran = (uint32) ((desc->nrows + SIFT_GRANULE_ROWS - 1) / SIFT_GRANULE_ROWS);

	spans->items = spans->local;
	spans->items[0][0] = 0;
	spans->items[0][1] = ngran;
	return 1;
}

void
sift_xact_callback(XactCallback cb, void *arg)
{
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

int
main(void)
{
	enum { NPARTS = 20, GRANULES_PER_PART = 125000 };
	RelationData rel = {.rd_id = 12345};
	SiftPlanSnapshot view = {0};
	SiftPartitionEntry part_entry = {.part_id = 1};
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
	fake_view = &view;

	est = sift_tbl_f2_parallelscan_estimate(&rel);
	SIFT_CHECKF(est <= 4 * 1024 * 1024, "parallel DSM estimate %zu exceeds 4 MiB bound for %d granules", est, NPARTS * GRANULES_PER_PART);
	pscan = palloc0(est);
	len = sift_tbl_f2_parallelscan_initialize(&rel, pscan);
	SIFT_CHECKF(len <= est, "initialize len %zu exceeds estimate %zu", len, est);
	par = (SiftTblF2Parallel *) pscan;
	SIFT_CHECKF(last_morsel_parts == par->nunits, "morsel queue parts match nunits");
	SIFT_CHECKF(last_morsel_total == (uint64) NPARTS * GRANULES_PER_PART, "total granules preserved (%llu)", (unsigned long long) last_morsel_total);
	pfree(pscan);
	pfree(descs);
	return sift_check_summary();
}
