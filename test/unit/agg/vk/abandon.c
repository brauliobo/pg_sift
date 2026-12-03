/*
 * test_vk_abandon - a run of the device layer (agg/vk/run.c) that ends with any status but OK, with no device: the chunks a batch still in flight put in the cache were never checked
 * (batch_check), so they leave the cache whatever ended the run, a failure of the other slot as much as a cancel. A later job never reads a chunk that a failed decode left.
 */
#include "postgres.h"

#include "agg/vk/run.c"
#include "test/common/check.h"

enum { NSLAB = 4, NENT = 64 };

static SiftVk *
small_cache(void)
{
	SiftVk	   *vk = calloc(1, sizeof(*vk));

	vk->nslab = NSLAB;
	vk->slab = calloc(NSLAB, sizeof(Slab));
	for (uint32_t i = 0; i < NSLAB; i++)
		vk->slab[i].ent_head = VK_ENT_NONE;
	vk->nent = vk->nent_max = NENT;
	vk->ent = calloc(NENT, sizeof(Ent));
	vk->cur = -1;
	vk->clock = 1;
	return vk;
}

/* slot 1 still holds a batch whose chunks went to the cache; the run ends with st */
static bool
pending_left(SiftVkStatus st, bool cancel)
{
	SiftVk	   *vk = small_cache();
	SiftVkKey	key = {.granule_id = 7};
	SiftVkJob	job = {0};
	SiftVkResult res = {0};
	RunCtx		rc = {.vk = vk,.job = &job,.res = &res};
	uint32_t	woff;
	bool		left;

	SIFT_CHECK(cache_insert(vk, &key, 2, &woff) != NULL);
	vk->slot[1].busy = true;
	vk->slot[1].pend = &key;
	vk->slot[1].npend = 1;
	rc.bt[1].s = &vk->slot[1];
	vk->cancel = cancel;
	(void) run_status(&rc, st);
	left = cache_find(vk, &key) != NULL;
	SIFT_CHECK(vk->slot[1].npend == (left ? 1 : 0));
	free(vk->ent);
	free(vk->slab);
	free(vk);
	return left;
}

int
main(void)
{
	const SiftVkStatus failed[] = {SIFT_VK_FAIL, SIFT_VK_DECODE, SIFT_VK_LOST, SIFT_VK_TIMEOUT, SIFT_VK_OVERFLOW};

	for (int i = 0; i < lengthof(failed); i++)
		SIFT_CHECKF(!pending_left(failed[i], false), "a run that ended with status %d left the chunks of the other slot in the cache", (int) failed[i]);
	SIFT_CHECK(!pending_left(SIFT_VK_FAIL, true));
	SIFT_CHECK(pending_left(SIFT_VK_OK, false));
	return sift_check_summary();
}
