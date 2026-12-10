/*
 * table/f1/ops.c - the Format 1 table of the table access method (table/dispatch.h)
 */
#include "postgres.h"

#include "table/f1/scan_int.h"

const SiftTableFormatOps sift_tbl_f1_ops = {
	.format_major = 1,
	.name = "f1",
	.tam = &sift_tbl_f1_methods,
	.stages_rows = true,
	.option_names = sift_tbl_f1_option_names,
	.option_default = sift_tbl_f1_option_default,
	.filter_page = sift_tbl_filter_page,
	.paths_check = sift_tbl_f1_paths_check,
	.nvblocks = sift_tbl_nvblocks,
	.row_ends = sift_tbl_f1_chain_end,
	.check = sift_tbl_f1_check,
};

StaticAssertDecl(offsetof(SiftTblScan, ops) == offsetof(SiftTblScanHeader, ops), "a scan starts with SiftTblScanHeader");
