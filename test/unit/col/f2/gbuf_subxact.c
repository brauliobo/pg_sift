/*
 * test/unit/col/f2/gbuf_subxact.c - SubXactCallback cleanup for TopTransactionContext-owned
 * granule buffers and uncached part pins (col/f2/gbuf/pin.c).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "access/xact.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

static SubTransactionId cur_subid = 1;
static SubXactCallback saved_subxact_cb;
static void *saved_subxact_arg;
static XactCallback saved_xact_cb;
static void *saved_xact_arg;
static int	live_cxs;

static MemoryContext
mock_cx_new(void)
{
	live_cxs++;
	return (MemoryContext) calloc(1, 64);
}

static void
mock_delete_cx(MemoryContext cx)
{
	if (cx != NULL)
	{
		free(cx);
		live_cxs--;
	}
}

#define sift_cache_delete_context(cx) mock_delete_cx(cx)

#include "col/f2/gbuf/pin.c"

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return cur_subid;
}

int
sift_xact_callback(XactCallback cb, void *arg)
{
	saved_xact_cb = cb;
	saved_xact_arg = arg;
	return 0;
}

void
sift_subxact_callback(SubXactCallback cb, void *arg)
{
	saved_subxact_cb = cb;
	saved_subxact_arg = arg;
}

void
sift_mem_release_os(Size freed)
{
	(void) freed;
}

Size
sift_f2_gbuf_bytes(const SiftF2GranuleBuf *gb)
{
	(void) gb;
	return 4096;
}

void
sift_f2_gbuf_unref(SiftF2GranuleBuf *gb)
{
	if (--gb->refcnt == 0)
	{
		sift_f2_gbuf_untrack_xact(gb);
		sift_cache_delete_context(gb->cx);
	}
}

void
sift_f2_pin_release(SiftF2PartPin *pin)
{
	if (--pin->refcnt == 0)
	{
		sift_f2_pin_untrack_xact(pin);
		sift_cache_delete_context(pin->cx);
	}
}

static void
test_subxact_abort_and_commit(void)
{
	SiftF2GranuleBuf gb_outer = {.cx = mock_cx_new(), .refcnt = 1};
	SiftF2GranuleBuf gb_inner = {.cx = mock_cx_new(), .refcnt = 1};
	SiftF2PartPin pin_outer = {.cx = mock_cx_new(), .refcnt = 1, .uncached = true};
	SiftF2PartPin pin_inner = {.cx = mock_cx_new(), .refcnt = 1, .uncached = true};

	cur_subid = 1;
	sift_f2_gbuf_track_xact(&gb_outer);
	sift_f2_pin_track_xact(&pin_outer);
	SIFT_CHECK(saved_subxact_cb != NULL && live_cxs == 4);

	/* Inner savepoint (subid 2) allocates gb_inner and pin_inner */
	cur_subid = 2;
	sift_f2_gbuf_track_xact(&gb_inner);
	sift_f2_pin_track_xact(&pin_inner);

	/* ROLLBACK TO SAVEPOINT: frees subid >= 2, keeps outer subid 1 */
	saved_subxact_cb(SUBXACT_EVENT_ABORT_SUB, 2, 1, saved_subxact_arg);
	SIFT_CHECKF(live_cxs == 2, "expected 2 live contexts after subxact abort, got %d", live_cxs);
	SIFT_CHECK(gb_outer.on_xact_list && pin_outer.on_xact_list);

	/* New savepoint (subid 3) releases/commits into parent (subid 1): nothing freed */
	cur_subid = 3;
	gb_inner = (SiftF2GranuleBuf) {.cx = mock_cx_new(), .refcnt = 1};
	pin_inner = (SiftF2PartPin) {.cx = mock_cx_new(), .refcnt = 1, .uncached = true};
	sift_f2_gbuf_track_xact(&gb_inner);
	sift_f2_pin_track_xact(&pin_inner);
	saved_subxact_cb(SUBXACT_EVENT_COMMIT_SUB, 3, 1, saved_subxact_arg);
	SIFT_CHECKF(live_cxs == 4 && gb_inner.subid == 1 && pin_inner.subid == 1,
				"commit must promote subid to parent without freeing (live=%d)", live_cxs);

	/* Aborting parent subxact 1 cleans up both promoted and outer entries */
	saved_subxact_cb(SUBXACT_EVENT_ABORT_SUB, 1, 0, saved_subxact_arg);
	SIFT_CHECKF(live_cxs == 0, "expected 0 live contexts after outer abort, got %d", live_cxs);

	/* Explicit unref/release and xact end clean up safely without double free */
	cur_subid = 1;
	gb_outer = (SiftF2GranuleBuf) {.cx = mock_cx_new(), .refcnt = 1};
	sift_f2_gbuf_track_xact(&gb_outer);
	sift_f2_gbuf_unref(&gb_outer);
	SIFT_CHECK(live_cxs == 0);
	gb_outer = (SiftF2GranuleBuf) {.cx = mock_cx_new(), .refcnt = 1};
	sift_f2_gbuf_track_xact(&gb_outer);
	saved_xact_cb(XACT_EVENT_ABORT, saved_xact_arg);
	SIFT_CHECK(!gb_outer.on_xact_list);
	mock_delete_cx(gb_outer.cx);
	SIFT_CHECK(live_cxs == 0);

	/* Externally held gb survives gbuf_subxact_end and is freed cleanly when external holder drops it */
	cur_subid = 2;
	gb_inner = (SiftF2GranuleBuf) {.cx = mock_cx_new(), .refcnt = 1, .ext_holds = 1};
	sift_f2_gbuf_track_xact(&gb_inner);
	saved_subxact_cb(SUBXACT_EVENT_ABORT_SUB, 2, 1, saved_subxact_arg);
	SIFT_CHECKF(live_cxs == 1 && gb_inner.on_xact_list, "ext_holds must prevent premature free in gbuf_subxact_end");
	gb_inner.ext_holds--;
	sift_f2_gbuf_unref(&gb_inner);
	SIFT_CHECKF(live_cxs == 0, "expected 0 live contexts after external holder unref, got %d", live_cxs);
}

int
main(void)
{
	test_subxact_abort_and_commit();
	return sift_check_summary();
}
