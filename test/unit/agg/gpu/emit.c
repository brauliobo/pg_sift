/*
 * test/unit/agg/gpu/emit.c - the program of a query as the device runs it (agg/gpu/emit.c): an operation the device has no kernel for (an integer remainder, an IN list, a string
 * operation) is a reason the device cannot run the query, never a read past the table of the operands of its kernels, and so is an IN list larger than the program's pool,
 * whose size does not wrap around 32 bits.
 */
#include "postgres.h"

#include "agg/gpu/emit.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

static const SiftCellKind kinds[] = {SIFT_CELL_INT};

static void
test_ops_without_kernel_refused(void)
{
	const SiftGpuQuery q = {.ncols = 1};
	const Rename m = {0};

	for (int op = VOP_MOD; op <= VOP_STR_MATCH; op++)
	{
		const SiftVecOp o = {.op = (SiftVecOpCode) op,.type = SVEC_I64,.type_to = SVEC_I64};
		SiftGpuEmit b;

		sift_gpu_emit_init(&b);
		emit_op(&b, &q, &o, &m);
		SIFT_CHECKF(b.why != NULL && b.nops == 0, "operation %d: emitted %u operations, reason %s", op, b.nops, b.why ? b.why : "none");
	}
}

static void
test_type_refusal_emits_nothing(void)
{
	const SiftGpuQuery q = {.ncols = 1};
	const Rename m = {0};
	const SiftVecOp o = {.op = VOP_ADD,.type = SVEC_STRVIEW,.type_to = SVEC_I64};
	SiftGpuEmit b;

	sift_gpu_emit_init(&b);
	emit_op(&b, &q, &o, &m);
	SIFT_CHECK(b.why != NULL && b.nops == 0);
}

static void
test_in_list_past_the_pool_refused(void)
{
	const uint32 sizes[] = {0, POOL_WORDS / 2 + 1, 0x80000001U, UINT32_MAX};
	const SiftGpuQuery q = {.ncols = 1,.sch = {.leaf_kinds = kinds}};
	const int64 one = 7;

	for (int i = 0; i < lengthof(sizes); i++)
	{
		const SiftGpuIn in = {.col = 0,.n = sizes[i],.vals = &one};
		SiftGpuEmit b;

		sift_gpu_emit_init(&b);
		emit_in(&b, &q, &in);
		SIFT_CHECKF(b.why != NULL && b.npool == 0, "an IN list of %u values: pool %u, reason %s", sizes[i], b.npool, b.why ? b.why : "none");
		pgshim_reset();
	}
	{
		const SiftGpuIn in = {.col = 0,.n = 1,.vals = &one};
		SiftGpuEmit b;

		sift_gpu_emit_init(&b);
		emit_in(&b, &q, &in);
		SIFT_CHECK(b.why == NULL && b.npool == 2 && b.pool[0] == 7 && b.pool[1] == 0);
		pgshim_reset();
	}
}

int
main(void)
{
	test_ops_without_kernel_refused();
	test_type_refusal_emits_nothing();
	test_in_list_past_the_pool_refused();
	return sift_check_summary();
}
