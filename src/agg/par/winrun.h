/*
 * agg/par/winrun.h - the window node of Sift Aggregate (agg/win/window.h) on the compute threads of the backend (core/par/pool.h), for the windows that sort their partitions (the parts are sorted by the
 * PARTITION BY keys only, or by none: agg/win/partsort.h, agg/win/par.h).
 *
 * The leader reads a work_mem-bounded wave of whole partitions, which the threads sort and evaluate. Each pull returns the next result in order.
 * An oversized partition ends the wave. The leader returns earlier results before reading the rest of the partition, then streams it through a
 * spill sort and the serial window engine (par/winspill.h).
 *
 * What the threads do not run stays with the serial node, which gives the same rows: a function or a column type of agg/window.c that par/winpart.h has not (numeric and text columns, a top-K of each partition), the windows that need no sort (the parts are in the order of the window), and a backend that has no threads.
 */
#ifndef SIFT_AGG_PAR_WINRUN_H
#define SIFT_AGG_PAR_WINRUN_H

#include "agg/win/window.h"
#include "agg/win/carry.h"

/* The row of a result: its tag and the value of each function (NULL where the bit f of res_nulls is set) */
typedef void (*SiftAggParWinEmit) (void *arg, uint64 tag, const SiftWinVal *res, uint16 res_nulls);

/* Whether the threads run the window of spec over the input in (before sift_agg_window_partsort changes the slots of the keys) */
extern bool sift_agg_par_win_wanted(const SiftAggWindowSpec *spec, const SiftAggInput *in);

typedef struct SiftAggParWinRun SiftAggParWinRun;

extern SiftAggParWinRun *sift_agg_par_win_open(MemoryContext cx, const SiftAggWindowSpec *spec, const SiftAggInput *in, SiftAggSource *src, SiftWinCarry *carry,
											 SiftAggParWinEmit emit, void *emit_arg);
extern bool sift_agg_par_win_step(SiftAggParWinRun *w);
extern const SiftWinStats *sift_agg_par_win_stats(const SiftAggParWinRun *w);
extern int sift_agg_par_win_threads(const SiftAggParWinRun *w);
extern void sift_agg_par_win_close(SiftAggParWinRun *w);

#endif							/* SIFT_AGG_PAR_WINRUN_H */
