#include "postgres.h"
#include "fast.h"
#include "col/f2/uniq/shm.c"

static void
run_unique_bucket_remove(uint32 n)
{
	UniqShm    *u = aligned_alloc(_Alignof(UniqShm), sizeof(*u));

	u->bucket[0] = n;
	u->stripe[0].free_head = 0;
	for (uint32 i = 0; i < n; i++)
		u->slot[i] = (SiftShmUniqEntry) {.next_slot = i,.prev_slot = i + 1 == n ? 0 : i + 2};
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
	{
		sift_steps[SIFT_STEP_UNIQUE_BUCKET_UNLINK] = 0;
		entry_free(u, i);
		SIFT_ASSERT_STEPS_LE(UNIQUE_BUCKET_UNLINK, 1);
		REQUIRE(sift_steps[SIFT_STEP_UNIQUE_BUCKET_UNLINK] && u->stripe[0].free_head == i + 1);
	}
	OP_END();
	REQUIRE(!u->bucket[0]);
	free(u);
}

FAST_CASE(unique_bucket_remove, "unlink the tail of a collision chain");
