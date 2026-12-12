/*
 * table/f2/par_test.c - sift._test_tbl_par_scan(rel, step): one step of the set-up of a parallel scan of a sift_table, as the executor takes it (table/f2/scan.c): 'estimate' takes the
 * units of the scan and returns the bytes they need, 'initialize' puts the units of the last estimate into a scan descriptor of that size and returns its units.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relscan.h"
#include "access/table.h"
#include "access/tableam.h"
#include "fmgr.h"
#include "utils/builtins.h"

#include "core/catname.h"
#include "table/f2/scan_int.h"
#include "core/compat.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "col/f2/store/scan.h"
#include "col/f2/plan_stream.h"
#include "col/f2/del/pend.h"
#include "col/f2/l0/stage.h"

PG_FUNCTION_INFO_V1(sift_test_tbl_scan_work);

Datum
sift_test_tbl_scan_work(PG_FUNCTION_ARGS)
{
	const SiftScanWork *w = &sift_last_scan_work;

	PG_RETURN_TEXT_P(cstring_to_text(psprintf("windows=" UINT64_FORMAT " refs=%u units=%u claims=" UINT64_FORMAT " reads=" UINT64_FORMAT
											  " skipped=" UINT64_FORMAT " rewinds=" UINT64_FORMAT " rescans=" UINT64_FORMAT,
											  w->windows, w->parts, w->units, w->claims, w->reads, w->skipped, w->rewinds, w->rescans)));
}

static Size last_plan_peak;

PG_FUNCTION_INFO_V1(sift_test_plan_pages);

typedef struct PlanProbe
{
	Relation rel;
	IndexScanDesc index;
	SiftStoreScan *table;
	uint64 last;
	uint64 rows;
	uint32 refs, granules, staged;
} PlanProbe;

static bool
staged_dead(void *arg, uint64 id)
{
	PlanProbe *p = arg;
	TransactionId xmax;
	CommandId cmax;
	bool update;
	uint64 succ;

	return sift_stage_find_delete(p->rel, id, &xmax, &cmax, &update, &succ);
}

static void
count_batch(void *arg, const SiftF2Batch *batch)
{
	PlanProbe *p = arg;

	for (int r = 0; r < batch->n; r++)
		if (batch->live == NULL || (batch->live[r / 64] >> (r % 64)) & 1)
			p->rows++;
}

static void
probe_plan_page(void *arg, const SiftParPlan *page)
{
	PlanProbe *p = arg;

	if (page->ref_bytes != sizeof(SiftParPartRef))
		elog(ERROR, "unexpected scan reference size");
	for (uint32 i = 0; i < page->nstaged; i++)
	{
		uint64 id = page->staged_dead[i];

		if (p->refs || id <= p->last || !staged_dead(p, id))
			elog(ERROR, "invalid order or visibility of staged deletes");
		p->last = id;
		p->staged++;
	}
	for (uint32 i = 0; i < page->nrefs; i++)
	{
		const SiftParPartRef *ref = (const SiftParPartRef *) page->refs + i;

		p->refs++;
		p->granules += ref->hdr.ngranules;
		if (p->index)
			sift_f2_scan_morsel(p->index, ref, 0, ref->hdr.ngranules);
		else
			sift_f2_store_scan_morsel(p->table, ref, 0, ref->hdr.ngranules, count_batch, p);
	}
}

Datum
sift_test_plan_pages(PG_FUNCTION_ARGS)
{
	Oid oid = sift_rel_must_exist(PG_GETARG_OID(0));
	Size bytes = PG_GETARG_INT32(1);
	Snapshot snap = GetActiveSnapshot();
	PlanProbe probe = {0};
	int leaf = 0;

	if (get_rel_relkind(oid) == RELKIND_INDEX)
	{
		Relation index = index_open(oid, AccessShareLock);
		Relation heap = table_open(index->rd_index->indrelid, AccessShareLock);
		IndexScanDesc scan = sift_index_beginscan(heap, index, snap, 0);

		probe.rel = index;
		probe.index = sift_index_beginscan(heap, index, snap, 0);
		index_rescan(scan, NULL, 0, NULL, 0);
		index_rescan(probe.index, NULL, 0, NULL, 0);
		sift_f2_scan_morsel_begin(probe.index, count_batch, &probe, &leaf, 1, sift_pdel_lookup(staged_dead, &probe));
		last_plan_peak = sift_f2_par_plan_stream(scan, bytes, probe_plan_page, &probe);
		index_endscan(probe.index);
		index_endscan(scan);
		table_close(heap, AccessShareLock);
		index_close(index, AccessShareLock);
	}
	else
	{
		Relation rel = table_open(oid, AccessShareLock);
		SiftStoreScanOpts opts = {.rel = rel,.store = sift_f2_store_open(rel),.snap = snap,.leaves = &leaf,.nleaves = 1};
		SiftStoreScan *scan = sift_f2_store_scan_open(&opts);

		probe.rel = rel;
		probe.table = sift_f2_store_scan_open(&opts);
		sift_f2_store_morsel_stream(probe.table, staged_dead, &probe);
		last_plan_peak = sift_f2_store_par_stream(scan, bytes, probe_plan_page, &probe);
		sift_f2_store_scan_close(probe.table);
		sift_f2_store_scan_close(scan);
		table_close(rel, AccessShareLock);
	}
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%u refs %u granules %u staged " UINT64_FORMAT " rows", probe.refs, probe.granules, probe.staged, probe.rows)));
}

PG_FUNCTION_INFO_V1(sift_test_tbl_par_scan);

Datum
sift_test_tbl_par_scan(PG_FUNCTION_ARGS)
{
	Relation	rel = table_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	char	   *step = text_to_cstring(PG_GETARG_TEXT_PP(1));
	static Size bytes;
	int64		out;

	if (strcmp(step, "estimate") == 0)
		out = (int64) (bytes = rel->rd_tableam->parallelscan_estimate(rel));
	else if (strcmp(step, "directory_pages") == 0)
		out = sift_last_scan_work.directory_pages;
	else if (strcmp(step, "source_pages") == 0)
		out = sift_last_scan_work.source_pages;
	else if (strcmp(step, "peak") == 0)
		out = sift_last_scan_work.peak;
	else if (strcmp(step, "plan_window") == 0)
		out = sift_f2_plan_window();
	else if (strcmp(step, "plan_peak") == 0)
		out = last_plan_peak;
	else if (strcmp(step, "initialize") == 0)
	{
		ParallelTableScanDesc pscan = palloc0(bytes);

		out = (int64) rel->rd_tableam->parallelscan_initialize(rel, pscan);
		pfree(pscan);
	}
	else
		elog(ERROR, "sift._test_tbl_par_scan: unknown step \"%s\"", step);
	table_close(rel, AccessShareLock);
	PG_RETURN_INT64(out);
}

#endif
