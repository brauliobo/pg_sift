/*
 * bm25/build/test.c - the test hooks of a bm25 build, compiled only with SIFT_TESTING: the peak memory of a build (sift.test_build_peak), the cancelled merge and the phase gates.
 */
#include "bm25/build/int.h"
#include "core/memtrack.h"

#ifdef SIFT_TESTING

int			sift_test_build_peak = 0;
int			sift_test_page_text = 0;
int			sift_test_fail_merge = 0;
int			sift_test_fail_who = 0;
int			sift_test_phase_gate = 0;

/* The most memory (kB) the build allocated, sampled where a build is at its largest */
static MemoryContext mem_root;
static SiftMemTracker *mem_tracker;
static MemoryContextCallback mem_root_cb;
static SiftBuildShared *mem_shared;
static int	mem_slot;
static int	test_merges;		/* merges so far of the build of this process */

void
mem_track(SiftBuildShared *shared, int slot)
{
	mem_shared = shared;
	mem_slot = slot;
}

/* A later index build in this backend must not sample the previous build's DSM. */
void
mem_clear(void)
{
	mem_root = NULL;
	mem_tracker = NULL;
	mem_shared = NULL;
	mem_slot = -1;
}

void
mem_sample(void)
{
	Size		local = mem_root ? MemoryContextMemAllocated(mem_root, true) : 0;
	int			kb = 0;

	if (mem_tracker)
		sift_memtrack_note(mem_tracker, local);
	if (mem_shared == NULL)
	{
		sift_test_build_peak = Max(sift_test_build_peak, (int) Min((local + 1023) / 1024, INT_MAX));
		return;
	}
	Size	   *parts = (Size *) ((char *) mem_shared + mem_shared->part_live_offset);
	SiftSpoolArena *arena = sift_build_spool_arena(mem_shared);

	SpinLockAcquire(&mem_shared->mutex);
	mem_shared->parts_live -= parts[mem_slot];
	parts[mem_slot] = local;
	mem_shared->parts_live += local;
	local = mem_shared->parts_live + sift_spool_arena_used(arena) + mem_shared->spool_offset
		+ sift_spool_arena_size(0) + (mem_shared->nparticipants - 1) * (sizeof(SiftBuildPart) + RANGE_QUEUE_BYTES);
	kb = (int) Min((local + 1023) / 1024, INT_MAX);
	mem_shared->peak_kb = Max(mem_shared->peak_kb, kb);
	kb = mem_shared->peak_kb;
	SpinLockRelease(&mem_shared->mutex);
	sift_test_build_peak = Max(sift_test_build_peak, kb);
}

/* The sift_test_fail_merge'th merge of the build participants selected by sift_test_fail_who is cancelled after a few terms */
static void
test_merge_term(uint32 nterms, uint64 df)
{
	if (df >= 64)
		mem_sample();
	if (nterms != 3 || sift_test_fail_merge == 0 || !sift_test_merge_participant())
		return;
	if (++test_merges == sift_test_fail_merge)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to sift.test_fail_merge")));
}

static void
mem_root_gone(void *arg)
{
	if (mem_root == arg)
	{
		mem_root = NULL;
		mem_tracker = NULL;
		sift_test_merge_term = NULL;
	}
}

void
mem_watch(MemoryContext cxt)
{
	mem_root = cxt;
	mem_tracker = NULL;
	test_merges = 0;
	sift_test_merge_term = test_merge_term;
	mem_root_cb.func = mem_root_gone;
	mem_root_cb.arg = cxt;
	MemoryContextRegisterResetCallback(cxt, &mem_root_cb);
}

void
mem_watch_tracker(SiftMemTracker *tracker)
{
	mem_watch(tracker->root_cx);
	mem_tracker = tracker;
}

/* With sift_test_phase_gate set, entering a phase of the build waits for the advisory lock gate + phase (held by the test) */
void
sift_test_phase_wait(int phase)
{
	if (sift_test_phase_gate > 0)
		sift_test_hold(sift_test_phase_gate + phase);
}

#endif
