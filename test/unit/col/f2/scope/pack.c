#define SIFT_TESTING 1

#include "col/f2/scope/pack.c"
#include "test/common/check.h"

int
main(void)
{
	SIFT_CHECK(check_legacy_pack());
	return 0;
}
