#include "core/steps.h"

#ifdef SIFT_TESTING
uint64_t	sift_steps[SIFT_STEP_COUNT];
#endif

int
main(int argc, char **argv)
{
	SIFT_LINEAR_WALK(linear, 1);
	SIFT_FIXED_WALK(fixed, 1);
	SIFT_DISJOINT_WALK(disjoint, 2);

	SIFT_WALK_STEP(fixed);
	SIFT_WALK_STEP(linear);
	for (int i = 0; i < 2; i++)
		SIFT_WALK_STEP(disjoint);
	SIFT_STEP(LOCATE_RETRY);
	SIFT_ASSERT_STEPS_LE(LOCATE_RETRY, 1);
	if (argc > 1)
	{
		switch (argv[1][0])
		{
			case 'f':
				SIFT_WALK_STEP(fixed);
				break;
			case 'l':
				SIFT_WALK_STEP(linear);
				break;
			case 'd':
				SIFT_WALK_STEP(disjoint);
				break;
			case 's':
				SIFT_ASSERT_STEPS_LE(LOCATE_RETRY, 0);
				break;
		}
	}
	return 0;
}
