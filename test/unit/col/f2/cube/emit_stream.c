/*
 * test/unit/col/f2/cube/emit_stream.c - the section pools of a scope emit stream (col/f2/cube/emit_stream.c) raised by the share of a budget of any size
 * stay under MaxAllocSize / 2, the limit of an inline pool, and a smaller raise never lowers them.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/cube/emit_stream.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

static void
check_limits(SiftEmitStream *st, uint64 want, const char *label)
{
#define CHECK_POOL(p) \
	if (st->has_##p) \
		SIFT_CHECKF(st->p.limit == want, "%s: " #p " limit %llu, want %llu", label, (unsigned long long) st->p.limit, (unsigned long long) want);
	STREAM_POOLS(CHECK_POOL)
#undef CHECK_POOL
}

static void
test_raise_is_capped(void)
{
	const uint64 cap = (uint64) (MaxAllocSize / 2) - 1;
	SiftEmitStream *st = emit_stream_alloc_init(CurrentMemoryContext, CurrentMemoryContext, false, 1, true, true, false, SIFT_EMIT_STREAM_POOL_CAP);

	check_limits(st, SIFT_EMIT_STREAM_POOL_CAP, "begin");
	sift_emit_stream_raise_pools(st, (UINT64CONST(64) << 30) / SIFT_EMIT_STREAM_NPOOLS);
	check_limits(st, cap, "64 GiB budget");
	sift_emit_stream_raise_pools(st, UINT64_MAX);
	check_limits(st, cap, "unbounded budget");
	sift_emit_stream_raise_pools(st, SIFT_EMIT_STREAM_POOL_CAP);
	check_limits(st, cap, "smaller raise");
	stream_close(st, sift_scpool_close);
}

int
main(void)
{
	test_raise_is_capped();
	return sift_check_summary();
}
