/*
 * agg/win/datebin_pg.h - what the date_bin kernel and the exact numeric average hand back to PostgreSQL: the error timestamp_bin raises for a status, and the Numeric of an average.
 */
#ifndef SIFT_AGG_WIN_DATEBIN_PG_H
#define SIFT_AGG_WIN_DATEBIN_PG_H

#include "postgres.h"

#include "agg/engine.h"

static inline SiftDateBin
sift_agg_datebin(const SiftAggBin *bin)
{
	return (SiftDateBin) {.stride_us = bin->stride_us,.origin = bin->origin,.date_source = bin->date_source,
		.out_date = bin->out_date,.stride_status = bin->status};
}

/* The ERROR (message and SQLSTATE) of timestamp_bin for the status; returns for SDB_OK */
extern void sift_datebin_raise(SiftDateBinStatus s);

#endif							/* SIFT_AGG_WIN_DATEBIN_PG_H */
