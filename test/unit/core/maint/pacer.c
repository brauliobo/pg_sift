#include "postgres.h"

#include "core/maint/pacer.h"
#include "test/common/check.h"

int
main(void)
{
	static const struct {
		SiftPaceLoad load;
		int base_delay;
		SiftPacerMode mode;
		int share;
		int delays[SIFT_TIERS];
	} cases[] = {
		{{0, 8, 1000, 1000, 0}, 0, SIFT_PACE_FULL, 0, {0, 0, 0, 0}},
		{{1, 8, 1000, 1000, 0}, 5, SIFT_PACE_FULL, 0, {0, 5, 5, 5}},
		{{1, 4, 1000, 1000, 0}, 0, SIFT_PACE_FULL, 0, {0, 0, 0, 0}},
		{{2, 8, 1000, 1000, 0}, 0, SIFT_PACE_MODERATE, 0, {0, 2, 10, 10}},
		{{4, 8, 1000, 1000, 0}, 0, SIFT_PACE_MODERATE, 500, {0, 8, 20, 20}},
		{{0, 8, 2000, 1000, 0}, 0, SIFT_PACE_MODERATE, 500, {0, 8, 20, 20}},
		{{0, 8, 2400, 100, 0}, 0, SIFT_PACE_MODERATE, 900, {0, 13, 28, 28}},
		{{6, 8, 1000, 1000, 0}, 0, SIFT_PACE_THROTTLED, 0, {0, 20, -1, -1}},
		{{8, 8, 1000, 1000, 0}, 0, SIFT_PACE_THROTTLED, 333, {0, 29, -1, -1}},
		{{16, 8, 1000, 1000, 0}, 0, SIFT_PACE_THROTTLED, 1000, {2, 50, -1, -1}},
		{{0, 8, 3000, 1000, 0}, 0, SIFT_PACE_THROTTLED, 200, {0, 26, -1, -1}},
		{{0, 8, 1000, 1000, 1}, 0, SIFT_PACE_THROTTLED, 0, {0, 20, -1, -1}},
		{{0, 8, 1000, 1000, 0}, 100, SIFT_PACE_FULL, 0, {0, 100, 100, 100}},
		{{4, 8, 1000, 1000, 0}, 100, SIFT_PACE_MODERATE, 500, {0, 100, 100, 100}},
		{{2, 1, 1000, 1000, 0}, 0, SIFT_PACE_THROTTLED, 333, {0, 29, -1, -1}},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		SiftPaceDecision d = sift_pacer_decide(&cases[i].load);

		SIFT_CHECK(d.mode == cases[i].mode && d.share_pm == cases[i].share);
		for (int t = SIFT_TIER_P0; t < SIFT_TIERS; t++)
			SIFT_CHECK(sift_pacer_delay_ms(&d, t, cases[i].base_delay) == cases[i].delays[t]);
	}
	return 0;
}
