#include "postgres.h"
#include "fast.h"
#include "table/f2/col_delta/scan.c"
#include "table/f2/col_delta/batch_enc.h"

static void
run_delta_scan_reset(uint32 n)
{
	SiftColDeltaScan scan = {0};
	ScanPart   *parts = calloc(n, sizeof(*parts));

	dlist_init(&scan.lru);
	for (uint32 i = 0; i < n; i++)
	{
		parts[i].valid = true;
		dlist_push_tail(&scan.lru, &parts[i].lru);
	}
	OP_BEGIN();
	sift_col_delta_scan_reset(&scan);
	OP_END();
	for (uint32 i = 0; i < n; i++)
		REQUIRE(!parts[i].valid);
	free(parts);
}

static void
run_delta_append(uint32 n)
{
	SiftColDeltaRun run;
	SiftColDeltaCol col = {.attnum = 2,.kind = SIFT_CELL_INT};
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	uint8	   *out = malloc((n + 1) * SIFT_COL_DELTA_RUN_OUT_BYTES);
	uint32		bytes = 0;
	uint32		rows = 0;

	sift_col_delta_run_init(&run);
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
	{
		SiftColDeltaTarget t = {.part_gen = 1,.granule_id = 1,.row_ordinal = i,.tid = i + 1};

		col.cell.i = i;
		REQUIRE(sift_col_delta_encode(rec, sizeof(rec), &t, 4, 0, 0, &col, 1));
		bytes += sift_col_delta_run_feed(&run, rec, out + bytes);
	}
	bytes += sift_col_delta_run_feed(&run, NULL, out + bytes);
	OP_END();
	for (uint32 at = 0; at < bytes; at += ((SiftColDeltaEntryHdr *) (out + at))->rec_bytes)
		rows += sift_col_delta_rec_rows(out + at);
	REQUIRE(rows == n);
	free(out);
}

FAST_CASE(delta_scan_reset, "invalidate retained maps");
FAST_CASE(delta_append, "append and batch one column");
