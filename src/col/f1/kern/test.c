#include "postgres.h"

#ifdef SIFT_TESTING

#include "fmgr.h"
#include "utils/builtins.h"

#include "core/cpu.h"

PG_FUNCTION_INFO_V1(sift_test_simd_detected);

/* The best level the CPU supports, whatever sift.simd says: the tests state their expectation of a level against it, not against an architecture */
Datum
sift_test_simd_detected(PG_FUNCTION_ARGS)
{
	PG_RETURN_TEXT_P(cstring_to_text(sift_simd_level_name(sift_cpu.detected)));
}

#endif							/* SIFT_TESTING */
