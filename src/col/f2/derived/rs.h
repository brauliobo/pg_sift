/*
 * col/f2/derived/rs.h - the sift-f2-derived entry points behind the derived index glue.
 */
#ifndef SIFT_F2_DERIVED_RS_H
#define SIFT_F2_DERIVED_RS_H

#include "col/f2/derived/dirty_plan.h"
#include "col/f2/drop/parts.h"
#include "table/f2/vm/vm.h"

typedef enum SiftDerivedScanAction
{
	SIFT_DSCAN_KEEP = 0,
	SIFT_DSCAN_SPLIT_DIRTY,
	SIFT_DSCAN_SPLIT_ADD,
	SIFT_DSCAN_WHOLE,
	SIFT_DSCAN_ABORT
} SiftDerivedScanAction;

extern SiftColValue sift_derived_cell_value(const SiftCell *cell, int kind);

/* schedule.c, idle_tail.c, refresh.c, check.c */
typedef struct SiftScheduleVisitStateC
{
	uint64		limit;
	uint64		consumed;
	uint64		split;
	uint64		rows;
	uint64		last;
	uint64		visits;
	uint64		total;
	int			nparts;
	bool		unordered;
	bool		dispatch;
	uint8		pad[2];
} SiftScheduleVisitStateC;

typedef struct SiftScheduleRunPlanC
{
	int			workers;
	uint8		derived_state;
	bool		scheduled;
	bool		use_sort;
	uint8		pad;
} SiftScheduleRunPlanC;

typedef struct SiftIdleTailCandC
{
	uint64		part_gen;
	uint32		hi_block;
	bool		is_immovable;
	bool		is_live_part;
	uint8		pad[2];
} SiftIdleTailCandC;

#endif							/* SIFT_F2_DERIVED_RS_H */
