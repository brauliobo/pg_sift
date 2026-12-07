/*
 * agg/win/x_glue.h - SiftWinx (agg/win/datebin.h) as the executor of the window node of Sift Aggregate (agg/win/window.c) when a function of the window has what the executor of agg/window.h has not: a
 * FILTER (WHERE ..) clause, or a numeric argument (count, sum, avg, min and max over the scaled integers of agg/vec.h, the average exact, with no float8 in it).
 *
 * The window is the one frame SiftWinx has, from the start of the partition to the current row (ROWS, or RANGE with the peers of the row in it), over input in the order of the partition keys and the
 * window order, which the node already gets from the sorted parts. The planner and the executor build the spec with the same function, as for the executor of agg/window.h: sift_agg_winx_spec says
 * whether SiftWinx runs the functions and adds the columns they read to the input. The FILTER clauses are compiled by sift_agg_winx_filters (the planner probes them with no parameters, the
 * executor compiles them with the ones of its execution), and each batch's bitmaps are what sift_agg_vexpr_filter makes of them.
 */
#ifndef SIFT_AGG_WIN_X_GLUE_H
#define SIFT_AGG_WIN_X_GLUE_H

#include "postgres.h"

#include "nodes/pg_list.h"
#include "nodes/params.h"

#include "agg/window.h"
#include "agg/win/datebin.h"
#include "agg/vexpr.h"

typedef struct SiftAggWinx
{
	SiftWinxSpec spec;
	int			arg_slot[SIFT_WINX_MAX_FUNCS];	/* the slot of the input of each function's argument (-1: none) */
	Oid			arg_typid[SIFT_WINX_MAX_FUNCS];
	Oid			res_typid[SIFT_WINX_MAX_FUNCS];
	int			nfilters;
	int			filter_func[SIFT_WINX_MAX_FILTERS];	/* the function whose FILTER each clause is */
} SiftAggWinx;

/* True when any function uses FILTER, variance/stddev, or numeric arithmetic (only when no custom frame or unsupported function prevents SiftWinx). */
extern bool sift_agg_winx_wanted(const List *funcs, bool custom_frame);
/* The spec of SiftWinx for the functions; false when it does not have one of them. range: RANGE, not ROWS */
extern bool sift_agg_winx_spec(const List *funcs, bool range, SiftAggInput *in, SiftAggWinx *out);
/* Whether no result of the functions depends on the order of the rows of a partition: rank, dense_rank and an aggregate over the RANGE frame of its peers */
extern bool sift_agg_winx_order_free(const SiftWinxSpec *s);
/* The programs of the FILTER clauses, out[k] for the k-th clause of the spec; their columns are added to in. false: the machine does not run one */
extern bool sift_agg_winx_filters(MemoryContext cx, const List *funcs, Index rti, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out);
extern Datum sift_agg_winx_datum(const SiftAggWinx *w, int f, const SiftWinxVal *v);

typedef struct SiftAggWinxRun SiftAggWinxRun;

extern SiftAggWinxRun *sift_agg_winx_open(MemoryContext cx, const SiftAggWinx *w, const int *part_slot, const int *ord_slot, SiftAggSource *src, const SiftAggVexpr *filters,
										SiftWinxEmit emit, void *emit_arg);
extern bool sift_agg_winx_step(SiftAggWinxRun *fd, SiftWinStats *stats);
extern void sift_agg_winx_close(SiftAggWinxRun *fd);

#endif							/* SIFT_AGG_WIN_X_GLUE_H */
