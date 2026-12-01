/*
 * agg/par/sink_limit.c - sift_radix_sink_put near MaxAllocSize (off-by-8..16 boundary at MaxAllocSize - 7).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/par/radix.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static Size	last_sent;

shm_mq_result
shm_mq_send(shm_mq_handle *mqh, Size nbytes, const void *data, bool nowait, bool force_flush)
{
	(void) mqh;
	(void) data;
	(void) nowait;
	(void) force_flush;
	last_sent = nbytes;
	return SHM_MQ_SUCCESS;
}

static void
test_sink_put_near_max_alloc(void)
{
	const uint32 len = (uint32) MaxAllocSize - 7;
	uint8	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, len);
	SiftRadixSink *s = sift_radix_sink_new((shm_mq_handle *) 1, NULL, NULL);

	rec[0] = 0x5A;
	rec[len - 1] = 0xC3;
	last_sent = 0;
	sift_radix_sink_put(s, rec, len);
	SIFT_CHECK(last_sent == (Size) TYPEALIGN(8, (Size) len) + sizeof(uint32) * 2);
	sift_radix_sink_finish(s);
	pfree(rec);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_sink_put_near_max_alloc();
	return sift_check_summary();
}
