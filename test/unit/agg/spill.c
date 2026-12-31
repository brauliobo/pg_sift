/*
 * agg/spill.c - sift_spill_get buffer growth past 512 MiB (doubling to 1 GiB) without uint32 overflow or non-huge allocation failure.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/ffi.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

ErrorContextCallback *error_context_stack = NULL;

int
set_errcontext_domain(const char *domain)
{
	(void) domain;
	return 0;
}

int
errcontext_msg(const char *fmt,...)
{
	(void) fmt;
	return 0;
}

static void
test_512mib_doubling(void)
{
	const uint32 half_gib = UINT32_C(1) << 29;
	const uint32 rec_len = half_gib + 1;
	uint32		cap = half_gib;
	uint8	   *src = MemoryContextAllocHuge(CurrentMemoryContext, rec_len);
	uint8	   *buf = MemoryContextAllocHuge(CurrentMemoryContext, cap);
	SiftSpillSet *s = sift_spill_create(CurrentMemoryContext, 16);
	uint64		tag = 0;
	uint32		got_len = 0;

	memset(src, 0xA5, rec_len);
	src[0] = 0x11;
	src[rec_len - 1] = 0x99;

	sift_spill_put(s, 3, UINT64CONST(0x123456789ABCDEF0), src, rec_len);
	sift_spill_rewind(s, 3);
	SIFT_CHECK(sift_spill_get(s, 3, &tag, &buf, &cap, &got_len));
	SIFT_CHECK(tag == UINT64CONST(0x123456789ABCDEF0));
	SIFT_CHECK(got_len == rec_len);
	SIFT_CHECK(cap == UINT32_C(1) << 30);
	SIFT_CHECK(buf[0] == 0x11 && buf[rec_len - 1] == 0x99);
	sift_spill_free(s);
	pfree(buf);
	pfree(src);
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	pgshim_xact_begin();
	test_512mib_doubling();
	pgshim_xact_end();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_agg_rescan_child(PlanState *node, PlanState *child) { pgshim_unreached("sift_agg_rescan_child"); }
void *sift_dsm_try(const char *name, Size size, SiftDsmInit init) { pgshim_unreached("sift_dsm_try"); }
void sift_maint_aux_workers(int change) { pgshim_unreached("sift_maint_aux_workers"); }
