/*
 * col/f2/derived/rs.h - the sift-f2-derived entry points behind the derived index glue.
 */
#ifndef SIFT_F2_DERIVED_RS_H
#define SIFT_F2_DERIVED_RS_H

#include "col/f2/derived/dirty_plan.h"
#include "col/f2/drop/parts.h"
#include "table/f2/vm/vm.h"

typedef struct SiftDerivedDirtyLayout
{
	uint64		records_off;
	uint64		ranges_off;
	uint64		priors_off;
	uint64		bytes;
} SiftDerivedDirtyLayout;

typedef struct SiftDerivedBuildShape
{
	int			nworkers;
	int			nranges;
	uint32		record_cap;
	bool		batched;
} SiftDerivedBuildShape;

typedef struct SiftDerivedRefreshScan
{
	uint64		cap;
	uint64		admitted_bytes;
	uint64		last_dirty_gen;
	int			par_min;
	int			ndirty_parts;
	int			total_dirty;
	bool		preagg;
	bool		by_granule;
	bool		part_preagg;
	bool		granule_links;
	bool		deferred_before;
	bool		deferred_after;
	bool		deferred_target;
	bool		has_patched;
} SiftDerivedRefreshScan;

typedef enum SiftDerivedScanAction
{
	SIFT_DSCAN_KEEP = 0,
	SIFT_DSCAN_SPLIT_DIRTY,
	SIFT_DSCAN_SPLIT_ADD,
	SIFT_DSCAN_WHOLE,
	SIFT_DSCAN_ABORT
} SiftDerivedScanAction;

typedef struct SiftDerivedDirty
{
	int64		dirty_parts;
	int64		dirty_granules;
	int64		dirty_rows;
	int64		est_rewrite_bytes;
	uint64		version_lag;
	bool		exact;
	bool		dirty_known;
	bool		base_behind;
	bool		col_delta_present;
	bool		resume_pending;
	bool		lookup_dirty;
	bool		lookup_unknown;
	bool		metadata_only_handoff;
	bool		full_rebuild;
	bool		pairs_dirty;
	bool		pairs_lock_busy;
	uint32		lookup_kinds;
	int64		lookup_dirty_parts;
	int64		lookup_dirty_granules;
} SiftDerivedDirty;

typedef struct SiftDerivedDemand
{
	uint32		base;
	int			changes;
	uint64		dirty;
	bool		journal;
} SiftDerivedDemand;

typedef struct SiftDerivedRun
{
	bool		more;
	bool		remaining_after;
	bool		did_work;
} SiftDerivedRun;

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
