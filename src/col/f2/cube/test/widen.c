/*
 * col/f2/cube/test/widen.c - the check of sift._test_scope_summary (col/f2/cube/test/core.c) for cubes of a summary whose map measures grew:
 * a cube written before a measure was added reads it as all NULL and merges with the cubes written after it.
 */
/* check-memory: allow-allocs the arrays follow the rows of a synthetic table of a few thousand rows that a test builds */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/cube/int.h"
#include "col/f2/cube/test/world.h"

extern void scope_check_widen(TCheck *t, SiftScopeShape shape, const SiftScopeCubeAcc *a, const SiftScopeRows *r1, uint32 n1, const SiftScopeRows *r2, uint32 n2, int round);

/* A cube written before a measure was added gains it all NULL, and merges with the cubes written after in either order */
void
scope_check_widen(TCheck *t, SiftScopeShape shape, const SiftScopeCubeAcc *a, const SiftScopeRows *r1, uint32 n1, const SiftScopeRows *r2, uint32 n2, int round)
{
	SiftScopeShape wide = shape;
	SiftScopeRows w1 = *r1, w2 = *r2;
	SiftScopeCubeAcc wa, wb, want, got;
	uint8	   *none = palloc(Max(n1, 1));

	wide.nmeas = shape.nmeas + 1;
	sift_mm_set(&wide.float_meas, shape.nmeas);
	memset(none, 1, Max(n1, 1));
	w1.meas[shape.nmeas] = w1.meas[1];
	w1.meas_null[shape.nmeas] = none;
	w2.meas[shape.nmeas] = w2.meas[1];
	sift_scube_init(&wa, wide);
	sift_scube_init(&wb, wide);
	sift_scube_init(&want, wide);
	sift_scube_add_rows(&wa, &w1, NULL, n1, NULL, NULL);
	sift_scube_add_rows(&wb, &w2, NULL, n2, NULL, NULL);
	sift_scube_add_rows(&want, &w1, NULL, n1, NULL, NULL);
	sift_scube_add_rows(&want, &w2, NULL, n2, NULL, NULL);
	sift_scube_copy(&got, a);
	sift_scube_widen(&got, &wide);
	TCHK(t, sift_scube_equal(&got, &wa), "round %d: a widened cube is not the cube of its rows with the new measure NULL", round);
	sift_scube_free(&got);
	sift_scube_copy(&got, a);
	sift_scube_merge(&got, &wb, NULL);
	TCHK(t, sift_scube_equal(&got, &want), "round %d: merge(narrow, wide) is not the cube of both", round);
	sift_scube_free(&got);
	sift_scube_copy(&got, &wb);
	sift_scube_merge(&got, a, NULL);
	TCHK(t, sift_scube_equal(&got, &want), "round %d: merge(wide, narrow) is not the cube of both", round);
	sift_scube_free(&got);
	sift_scube_free(&wa);
	sift_scube_free(&wb);
	sift_scube_free(&want);
	pfree(none);
}

#endif
