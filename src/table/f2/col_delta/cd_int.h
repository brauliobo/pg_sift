/*
 * table/f2/col_delta/cd_int.h - Internal C declarations for Rust FFI helpers
 * shared across the col_delta PG bridge files.
 */
#ifndef SIFT_TBL_F2_COL_DELTA_INT_H
#define SIFT_TBL_F2_COL_DELTA_INT_H

#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"
#include "table/f2/col_delta/fold_store.h"

typedef struct CPointRecInfo
{
	uint64		part_gen;
	uint32		granule_id;
	uint16		row_ordinal;
	uint16		pad;
	uint64		move_tid;
} CPointRecInfo;

#endif							/* SIFT_TBL_F2_COL_DELTA_INT_H */
