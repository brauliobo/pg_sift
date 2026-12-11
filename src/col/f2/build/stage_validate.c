/* Staged UNIQUE validation over only the key projection. */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/build/int.h"
#include "col/f2/build/stage_int.h"
#include "col/f2/uniq/unique.h"
#include "core/memtrack.h"
#include "core/tempfile.h"

bool
sift_f2_stage_check_unique(SiftF2Stage *st, SiftF2Build *bs, pg_atomic_uint32 *next)
{
	MemoryContext cx;
	MemoryContext old;
	uint32		part = 0;

	if (st->key_spec.ncols == 0)
		return false;
	cx = sift_mem_allocset_create(st->cx, "sift f2 unique validation");
	old = MemoryContextSwitchTo(cx);
#ifdef SIFT_TESTING
	sift_f2_stage_in_validation = true;
#endif
	for (uint32 p; (p = next != NULL ? pg_atomic_fetch_add_u32(next, 1) : part++) < (uint32) st->nparts;)
	{
		SiftF2UniqueOrdered *unique = sift_f2_unique_order_begin(bs->heap, bs->index, bs->f);

		sift_f2_stage_merge_partition(st, bs, (int) p, unique);
		MemoryContextReset(cx);
	}
#ifdef SIFT_TESTING
	sift_f2_stage_in_validation = false;
#endif
	for (int r = 0; r < lengthof(st->reduce.files); r++)
		sift_buffile_close(&st->reduce.files[r]);
	MemoryContextSwitchTo(old);
	sift_mem_delete_release(cx);
	return true;
}
