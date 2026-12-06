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

#include "core/hash.h"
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

static uint32
test_bloom32(uint64 gen)
{
	return UINT32_C(1) << (sift_fmix64(gen) % 32);
}

static uint32
test_bloom_hi(uint64 gen)
{
	return UINT32_C(1) << (sift_fmix64(gen ^ UINT64CONST(0x9E3779B97F4A7C15)) % SIFT_PROJREF_BLOOM_HI_BITS);
}

static bool
test_ref_bloom_may_match(const SiftManifestProjRef *ref, uint64 gen)
{
	const bool	has_hi = (ref->flags & SIFT_PROJREF_FLAG_BLOOM_HI) != 0;
	const uint32 hi_bloom = ref->flags >> SIFT_PROJREF_BLOOM_HI_SHIFT;

	if (ref->nlinks == 0)
		return false;
	if (ref->base_gen_bloom == 0)
		return true;
	return (ref->base_gen_bloom & test_bloom32(gen)) != 0 &&
		(!has_hi || (hi_bloom & test_bloom_hi(gen)) != 0);
}

/* Format 2.0 128-byte wire compatibility + SIFT_PROJREF_FLAG_BLOOM_HI 60-bit effective bloom guard. */
static void
test_projref_wire_and_bloom_hi(void)
{
	SiftManifestProjRef ref = {.nlinks = 1};
	uint64		src_gen = (UINT64_C(1) << 33) + 17;
	uint64		collider = 0;
	int			false_pos = 0;

	SIFT_CHECK(sizeof(SiftManifestProjRef) == 128);
	ref.base_gen_bloom = test_bloom32(src_gen);
	ref.flags = SIFT_PROJREF_FLAG_BLOOM_HI | (test_bloom_hi(src_gen) << SIFT_PROJREF_BLOOM_HI_SHIFT);

	/* Zero false negatives across >32-bit boundary generations */
	SIFT_CHECK(test_ref_bloom_may_match(&ref, src_gen));

	/* Legacy Format 2.0 ref (no FLAG_BLOOM_HI) stays conservative and backward compatible */
	{
		SiftManifestProjRef legacy = {.nlinks = 1, .base_gen_bloom = test_bloom32(src_gen), .flags = SIFT_PROJREF_FLAG_PARTIAL};

		SIFT_CHECK(test_ref_bloom_may_match(&legacy, src_gen));
	}

	/* Dual-word bloom filters out collisions that share the 32-bit low bit */
	for (uint64 g = 1; g < 10000; g++)
		if (g != src_gen && (test_bloom32(g) & ref.base_gen_bloom) != 0)
		{
			collider = g;
			false_pos += test_ref_bloom_may_match(&ref, g);
		}
	SIFT_CHECKF(collider != 0 && false_pos < 20, "bloom_hi must reject low-32 collisions (false_pos=%d)", false_pos);
}

static void
test_base_unchanged_unsorted_part_gens(void)
{
	static const uint64 gens_small[] = {1, 5, 8, 7, 16};
	SiftPartDesc was_small[5] = {0};
	SiftPartDesc now_small[5] = {0};
	uint32	   *dv_was_small = palloc0(sizeof(uint32) * 5);
	uint32	   *dv_now_small = palloc0(sizeof(uint32) * 5);
	SiftProjBaseSnap was_s,
				now_s;
	SiftPartDesc was_big[24] = {0};
	SiftPartDesc now_big[24] = {0};
	uint32	   *dv_was_big = palloc0(sizeof(uint32) * 24);
	uint32	   *dv_now_big = palloc0(sizeof(uint32) * 24);
	SiftProjBaseSnap was_b,
				now_b;

	for (int i = 0; i < 5; i++)
	{
		was_small[i].part_gen = gens_small[i];
		was_small[i].dv_gen = 100 + i;
		was_small[i].dv_blk = 200 + i;
		dv_was_small[i] = 32 + i;
		now_small[4 - i] = was_small[i];
		dv_now_small[4 - i] = dv_was_small[i];
	}
	sift_proj_base_snap_init_idx(&was_s, was_small, 5, dv_was_small);
	sift_proj_base_snap_init_idx(&now_s, now_small, 5, dv_now_small);
	for (int i = 0; i < 5; i++)
		SIFT_CHECKF(sift_proj_base_unchanged(&was_s, &now_s, gens_small[i]),
					"unsorted small BaseSnap must find part_gen %llu", (unsigned long long) gens_small[i]);
	now_small[0].dv_blk = 999;
	SIFT_CHECK(!sift_proj_base_unchanged(&was_s, &now_s, 16));
	SIFT_CHECK(!sift_proj_base_unchanged(&was_s, &now_s, 999));
	sift_proj_base_snap_free(&was_s);
	sift_proj_base_snap_free(&now_s);

	/* Above SIFT_PART_IDX_MIN_PARTS (16) so SiftPartGenIndex uses hash lookup */
	for (int i = 0; i < 24; i++)
	{
		uint64		g = (uint64) ((i * 7 + 3) % 24) + 1;

		was_big[i].part_gen = g;
		was_big[i].dv_gen = 1000 + g;
		was_big[i].dv_blk = 2000 + (BlockNumber) g;
		dv_was_big[i] = (uint32) (64 + g);
		now_big[23 - i] = was_big[i];
		dv_now_big[23 - i] = dv_was_big[i];
	}
	sift_proj_base_snap_init_idx(&was_b, was_big, 24, dv_was_big);
	sift_proj_base_snap_init_idx(&now_b, now_big, 24, dv_now_big);
	for (int i = 0; i < 24; i++)
		SIFT_CHECKF(sift_proj_base_unchanged(&was_b, &now_b, was_big[i].part_gen),
					"unsorted >16 BaseSnap must find part_gen %llu", (unsigned long long) was_big[i].part_gen);
	dv_now_big[0]++;
	SIFT_CHECK(!sift_proj_base_unchanged(&was_b, &now_b, was_big[23].part_gen));
	sift_proj_base_snap_free(&was_b);
	sift_proj_base_snap_free(&now_b);
}

int
main(void)
{
	pgshim_reset();
	test_heap_sort_part_reads_the_vector_of_the_snapshot();
	test_part_without_dead_rows_answers_only_settled_snapshots();
	test_projref_wire_and_bloom_hi();
	test_base_unchanged_unsorted_part_gens();
	return sift_check_summary();
}
