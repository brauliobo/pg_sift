#include "postgres.h"
#include "core/test_phase.h"
#include "core/visibility/visibility.h"

#ifdef SIFT_TESTING
void
sift_test_phase_wait(int phase)
{
	if (sift_test_phase_gate > 0)
		sift_test_hold(sift_test_phase_gate + phase);
}

void
sift_test_phase_wait_id(int phase)
{
	switch (phase)
	{
#define SIFT_WAIT_CASE(name, id) case name: sift_test_phase_wait(name); break;
		SIFT_PHASES(SIFT_WAIT_CASE)
#undef SIFT_WAIT_CASE
		default:
			SIFT_INVARIANT(false, "unknown test phase %d", phase);
	}
}
#endif
