#include "postgres.h"
#include "col/f2/derived/derived.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/progress.h"

uint64
sift_derived_step_cap(uint64 budget, bool building, bool has_build, bool budgeted, bool is_global)
{
	const bool	step_active = sift_maint_step_active();
	uint64		cap;

	if (!budgeted || (!step_active && !building && !is_global))
		return 0;
	cap = building && !has_build ? budget : Min(sift_vacuum_rewrite_cap(), budget);
	if (step_active)
	{
		const uint64 step_budget = sift_f2_step_budget();
		const uint64 spent = sift_maint_step_bytes();

		cap = Min(cap, spent < step_budget ? step_budget - spent : 1);
	}
	return cap;
}

bool
sift_derived_budget_hit(const SiftDerivedBuild *build)
{
	return (build->scan_cap > 0 && build->scan_cap < UINT64_MAX && build->scanned_bytes >= build->scan_cap) ||
		(sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget()));
}

bool
sift_derived_budget_yield(SiftDerivedBuild *build, uint32 next_granule)
{
	if (build->no_yield || !sift_derived_budget_hit(build))
		return false;
	build->yielded = true;
	build->yield_granule = next_granule;
	return true;
}

void sift_derived_progress_rows(SiftDerivedBuild *build, uint64 rows)
{
	if (!build->report_progress || !rows) return;
	build->progress_rows += rows;
	sift_progress_build_rows((uint32) Min(rows, PG_UINT32_MAX));
}

void sift_derived_progress_copied(SiftDerivedBuild *build, uint64 rows)
{
	if (!rows) return;
	build->copied_rows += rows;
	if (build->report_progress) sift_progress_build_reused(rows, 0);
}

void sift_derived_progress_carried(SiftDerivedBuild *build, uint64 rows)
{
	if (!rows) return;
	build->carried_rows += rows;
	if (build->report_progress) sift_progress_build_reused(0, rows);
}
