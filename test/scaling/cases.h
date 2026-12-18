/* test/scaling/cases.h - the cases of runner.c, one source each (cases.mk lists the files and the sources under test). */
#ifndef SIFT_SCALING_CASES_H
#define SIFT_SCALING_CASES_H

#include "op_counters.h"

#define FAST(name) extern const ScalingCase case_##name;
#include "fast.def"
#undef FAST

extern const ScalingCase case_cache_eviction,
			case_card,
			case_cube,
			case_fact_slots,
			case_inset,
			case_months,
			case_pack,
			case_plan,
			case_qset,
			case_lookahead,
			case_regex,
			case_stream,
			case_topn,
			case_planted_quadratic,
			case_planted_stale;

static const ScalingCase *const cases[] = {
#define FAST(name) &case_##name,
#include "fast.def"
#undef FAST
	&case_cache_eviction,
	&case_card,
	&case_cube,
	&case_fact_slots,
	&case_inset,
	&case_months,
	&case_pack,
	&case_plan,
	&case_qset,
	&case_lookahead,
	&case_regex,
	&case_stream,
	&case_topn,
};

#define ncases ((int) (sizeof(cases) / sizeof(cases[0])))

#endif
