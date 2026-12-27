#include "postgres.h"
#include "col/f1/test/damage.h"

#ifdef SIFT_TESTING
void
sift_test_flip_segment(void *arg)
{
	FlipCtx *ctx = arg;
	SiftColSegment *seg;

	sift_test_seg_flip_at = ctx->at;
	sift_test_seg_flip_mask = ctx->mask;
	seg = sift_cseg_open(ctx->index, ctx->entry, ctx->cx);
	if (ctx->super_only)
		sift_cseg_verify_super(seg);
	else
		sift_cseg_verify(seg);
	sift_test_seg_flip_at = UINT64_MAX;
	sift_cseg_close(seg);
}
#endif
