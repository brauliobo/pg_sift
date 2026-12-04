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
