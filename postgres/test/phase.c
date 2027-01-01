#include "postgres.h"
#include "core/span.h"

#ifdef SIFT_TESTING
#ifdef __GLIBC__
#include <malloc.h>
#endif

void
sift_test_phase_wait(int phase)
{
	if (sift_test_phase_gate <= 0)
		return;
#ifdef __GLIBC__
	if (phase == SIFT_F2_GATE_COMPACT_ROWS)
		malloc_trim(0);
#endif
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
