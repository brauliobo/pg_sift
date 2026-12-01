#include "postgres.h"

#include "test/common/check.h"

int work_mem = 4096;

Size
add_size(Size a, Size b)
{
	Size		n;

	SIFT_CHECK(!__builtin_add_overflow(a, b, &n));
	return n;
}

Size
mul_size(Size a, Size b)
{
	Size		n;

	SIFT_CHECK(!__builtin_mul_overflow(a, b, &n));
	return n;
}
