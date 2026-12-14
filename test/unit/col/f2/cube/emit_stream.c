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
	MemoryContext old = CurrentMemoryContext;
	SiftEmitStream *st = emit_stream_alloc_init(old, old, false, 1, true, true, false, false, SIFT_EMIT_STREAM_POOL_CAP);

	MemoryContextSwitchTo(old);
	check_limits(st, SIFT_EMIT_STREAM_POOL_CAP, "begin");
	sift_emit_stream_raise_pools(st, (UINT64CONST(64) << 30) / SIFT_EMIT_STREAM_NPOOLS);
	check_limits(st, cap, "64 GiB budget");
	sift_emit_stream_raise_pools(st, UINT64_MAX);
	check_limits(st, cap, "unbounded budget");
	sift_emit_stream_raise_pools(st, SIFT_EMIT_STREAM_POOL_CAP);
	check_limits(st, cap, "smaller raise");
	stream_close(st, sift_scpool_close);
}

static void
test_share_room_bounded(void)
{
	const uint64 room = 256U * 1024U;
	MemoryContext old = CurrentMemoryContext;
	SiftEmitStream *st = emit_stream_alloc_init(old, old, false, 1, true, true, false, false, 16U * 1024U);
	char		chunk[16384];

	MemoryContextSwitchTo(old);
	memset(chunk, 'x', sizeof(chunk));
	sift_emit_stream_share_room(st, room);
	for (int i = 0; i < 40; i++)
	{
		sift_scpool_append(&st->l2_pool, chunk, sizeof(chunk));
		if ((i & 3) == 0)
			sift_scpool_append(&st->day_pool, chunk, sizeof(chunk) / 2);
		stream_share_room(st);
		SIFT_CHECKF(sift_emit_stream_mem_used(st) <= room + (16U * 1024U),
					"shared room overshot at step %d: used=%llu room=%llu",
					i, (unsigned long long) sift_emit_stream_mem_used(st), (unsigned long long) room);
	}
	SIFT_CHECKF(st->l2_pool.spill.file != NULL, "l2_pool spilled instead of growing past shared room");
	SIFT_CHECKF(st->mm_pool.spill.file == NULL, "mm_pool stayed inline");
	/* Tightening room to zero clamps unspilled pools to their already-allocated buffer */
	sift_emit_stream_share_room(st, 0);
	SIFT_CHECKF(st->mm_pool.limit < (uint64) st->mm_pool.bytes.maxlen,
				"zero shared room did not clamp mm_pool limit (%llu >= %d)",
				(unsigned long long) st->mm_pool.limit, st->mm_pool.bytes.maxlen);
	/* UINT64_MAX room must not overflow limit computation */
	sift_emit_stream_share_room(st, UINT64_MAX);
	SIFT_CHECKF(st->mm_pool.limit == (uint64) (MaxAllocSize / 2) - 1,
				"unbounded share room limit %llu, want %llu",
				(unsigned long long) st->mm_pool.limit, (unsigned long long) ((uint64) (MaxAllocSize / 2) - 1));
	stream_close(st, sift_scpool_close);
	SIFT_CHECKF(pgshim_buffile_live() == 0, "leaked BufFiles: %zu", pgshim_buffile_live());
}

int
main(void)
{
	test_raise_is_capped();
	test_share_room_bounded();
	return sift_check_summary();
}
