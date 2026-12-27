#ifndef SIFT_AGG_WIN_FFI_H
#define SIFT_AGG_WIN_FFI_H

#include "postgres.h"
#include "agg/engine.h"
#include "nodes/primnodes.h"
#include "agg/vexpr.h"
#include "agg/window.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

static inline SiftDateBin
sift_agg_datebin(const SiftAggBin *bin)
{
	return (SiftDateBin) {.stride_us = bin->stride_us,.origin = bin->origin,.date_source = bin->date_source,
		.out_date = bin->out_date,.stride_status = bin->status};
}

/* The ERROR (message and SQLSTATE) of timestamp_bin for the status; returns for SDB_OK */
extern void sift_datebin_raise(SiftDateBinStatus s);

typedef struct SiftWinCarry SiftWinCarry;

/* the rows of the batch that pass its mask, under their tags */
extern void sift_win_carry_put(SiftWinCarry *c, const SiftAggBatch *b);

typedef struct SiftWinPsKey
{
	int			slot;			/* the column of the input */
	bool		desc;
	bool		nulls_first;
	Oid			typid;
	Oid			collid;
} SiftWinPsKey;

typedef struct SiftWinPsSpec
{
	int			ncols;
	SiftVecType type[SIFT_AGG_MAX_COLS];
	int16		scale[SIFT_AGG_MAX_COLS];
	Oid			typid[SIFT_AGG_MAX_COLS];
	Oid			collid[SIFT_AGG_MAX_COLS];
	int			n_part;			/* 0: the whole input is one partition */
	int			*part_slot;
	int			n_ord;
	SiftWinPsKey *ord;
	uint64		max_bytes;
	uint64		keep;
} SiftWinPsSpec;

struct SiftAggWinx;

typedef struct SiftAggWindowSpec
{
	Oid			indexoid;
	Index		rti;
	SiftWindowSpec win;
	int			*part_slot;	/* the slots of the input of the keys and of the arguments of the functions (-1: none) */
	int			*ord_slot;
	int			*arg_slot;
	int			*arg2_slot;
	Oid			*arg_typid;
	Oid			*res_typid;
	int16		*arg_scale;
	Oid			*part_collid;
	Oid			*ord_collid;
	struct SiftAggWinx *winx;	/* a function has a FILTER or a numeric argument: SiftWinx runs the window (agg/win/x_glue.h), win has only its keys and the number of functions */
	bool		partsort;		/* the parts are sorted by the PARTITION BY keys only: each partition is sorted by the window order as it is read (agg/win/ffi.h) */
	bool		regroup;		/* with partsort: the parts are not sorted by the keys either: the rows of each partition are put together first (agg/win/par.h) */
	bool		empty;			/* the run condition of this execution lets no row pass */
	SiftWinPsSpec ps;
} SiftAggWindowSpec;

extern PGDLLIMPORT const CustomScanMethods sift_agg_window_plan_methods;

extern void sift_agg_window_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);

/*
 * The spec of the plan's private list (the oid of the source, rti, mode, run condition function, range frame, how the partitions are made, the source is a sift_table, order flags; partition Vars; order Vars; function nodes; run condition bound), its columns added to in; false when the engine
 * does not run it. The planner and the executor make the spec by this one function. params: the values of this execution, NULL when the plan is made (a parameter bound
 * is taken as 1 then).
 */

typedef struct SiftAggWindowRun SiftAggWindowRun;

#endif
