#include "postgres.h"

#include "core/ops.h"

const char *
sift_shrink_block_name(SiftShrinkBlock why)
{
	static const char *const names[] = {"none", "standby", "lock", "snapshot"};

	Assert(why < lengthof(names));
	return names[why];
}
