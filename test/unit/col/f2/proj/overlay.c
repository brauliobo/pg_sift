/*
 * test/unit/col/f2/proj/overlay.c - the part a projection stands for under a snapshot (col/f2/proj/overlay.c): a projection part written without the dead rows of its base part
 * (src_ndead > 0) answers only a snapshot for which every deleter of the vector is settled, on a sift_table and on a sift_col alike.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/proj/overlay.c"

static SiftProjHostVis
vis_of(bool heap_host, SiftProjKind kind, bool dv_settled)
{
	SiftProjVisIn in = {.inserts_settled = true,.has_dv = true,.dv_settled = dv_settled,.heap_host = heap_host,.sort_kind = kind == SIFT_PROJ_SORT,.has_envelope = true};

	return sift_proj_vis_class(&in);
}

static SiftProjServe
serve_of(SiftProjKind kind, SiftProjHostVis vis, uint32 src_ndead)
{
	SiftManifestProjRef ref = {.kind = kind,.state = SIFT_PROJ_READY};
	SiftPartDesc base = {.flags = SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED,.dv_blk = 7,.dv_gen = 3,.ndead = src_ndead,.col_delta_blk = InvalidBlockNumber};
	SiftProjLink link = {.src_dv_gen = 3,.src_ndead = src_ndead,.flags = kind == SIFT_PROJ_AGG ? SIFT_PROJLINK_INVERTIBLE : 0};
	SiftProjServeIn in = {.ref = &ref,.base = &base,.link = &link,.vis = vis};

	return (SiftProjServe) sift_proj_serve_part(&in).serve;
}

static void
test_heap_sort_part_reads_the_vector_of_the_snapshot(void)
{
	SIFT_CHECK(vis_of(true, SIFT_PROJ_SORT, true) == SPV_SORT_INS_SETTLED);
	SIFT_CHECK(vis_of(true, SIFT_PROJ_SORT, false) == SPV_LIVE_DV);
	SIFT_CHECK(vis_of(false, SIFT_PROJ_SORT, false) == SPV_LIVE_DV);
	SIFT_CHECK(vis_of(false, SIFT_PROJ_AGG, true) == SPV_SETTLED_DV);
}

static void
test_part_without_dead_rows_answers_only_settled_snapshots(void)
{
	for (int k = 0; k < 2; k++)
	{
		SiftProjKind kind = k == 0 ? SIFT_PROJ_SORT : SIFT_PROJ_AGG;

		SIFT_CHECK(serve_of(kind, SPV_LIVE_DV, 600) == SPS_BASE);
		SIFT_CHECK(serve_of(kind, vis_of(true, kind, false), 600) == SPS_BASE);
		SIFT_CHECK(serve_of(kind, SPV_SETTLED_DV, 600) == SPS_EXACT);
	}
	SIFT_CHECK(serve_of(SIFT_PROJ_SORT, SPV_SORT_INS_SETTLED, 600) != SPS_BASE);
}

int
main(void)
{
	pgshim_reset();
	test_heap_sort_part_reads_the_vector_of_the_snapshot();
	test_part_without_dead_rows_answers_only_settled_snapshots();
	return sift_check_summary();
}
