#ifndef SIFT_COL_SCOPE_KEPT_H
#define SIFT_COL_SCOPE_KEPT_H

#include "col/f2/cube/int.h"

extern uint64 sift_refresh_pool_inline(const SiftScopeBuildSpec *spec);
extern void sift_refresh_kept_init(SiftRefreshJob *job, const SiftScopeBuildSpec *spec);
extern void sift_refresh_kept_spool(SiftRefreshJob *job, SiftKeyPlan *p);
extern void sift_refresh_kept_load(const SiftRefreshJob *job, SiftKeyPlan *p);
extern void sift_plan_free_kept(SiftKeyPlan *p);
extern void sift_refresh_free_plans(SiftRefreshJob *job);
/* build_run.c: the cube, months and days of a key as bytes, and those bytes merged into tables */
extern void sift_key_tables_put(StringInfo out, const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months, const SiftScopeDayTable *days);
extern const char *sift_key_tables_fold(const char *p, const char *end, SiftScopeShape shape, SiftScopeCubeAcc *all,
										SiftScopeMonthTable *months, SiftScopeDayTable *days);

#endif
