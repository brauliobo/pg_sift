/*
 * test/scaling/cases/cube.c - col/f2/cube/cube.c: a scope cube takes one row per distinct group in ascending key order, the order a part is written in: a binary search
 * and an append per row, O(G log G), and no tail shifted.
 */
#include "postgres.h"

#include <stdlib.h>

#include "op_counters.h"
#include "test/common/cube.h"

static void
run_cube(uint32_t g)
{
	int64	   *key = malloc(sizeof(int64) * g);
	int64	   *val = malloc(sizeof(int64) * g);

	for (uint32_t i = 0; i < g; i++)
	{
		key[i] = i;
		val[i] = 1;
	}
	OP_BEGIN();
	if (!sift_test_cube(g, key, val))
		abort();
	OP_END();
	free(key);
	free(val);
}

const ScalingCase case_cube = {
	.name = "cube", .under_test = "col/f2/cube/cube.c, groups added in key order", .n_small = 256, .factor = 8, .run = run_cube,
	GATES({OP_STEPS, 11.5, NULL}, {OP_CMPS, 11.5, NULL}, {OP_MOVE_BYTES, 9.0, NULL}, {OP_ALLOC_BYTES, 9.0, NULL}),
};
