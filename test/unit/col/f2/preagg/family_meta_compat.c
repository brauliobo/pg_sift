/*
 * test/unit/col/f2/preagg/family_meta_compat.c - Backward-compatible decoding of
 * SEC_PREAGG_FAMILY_META (v1 56 B and v2 72 B cube entries) and Block-0
 * SiftPreaggCostSynopsis (v1 40 B, v2 48 B / 64 B, and v3 64 B cube entries).
 */
#include "postgres.h"

#include "col/f2/preagg/storage.h"
#include "col/f2/preagg/ffi.h"
#include "core/page.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static inline double
sift_preagg_cube_meta_row_elems(const SiftPreaggCubeMeta *cm)
{
	return (cm != NULL && cm->elem_count > 0 && cm->member_row_count > 0)
		? (double) cm->elem_count / (double) cm->member_row_count
		: 0.0;
}


#define SYNOPSIS_CRC_FROM offsetof(SiftPreaggCostSynopsisHdr, derived_link_gen)

static SiftColMetaPageData
make_meta(void)
{
	SiftColMetaPageData meta = {0};

	meta.common.compat_flags = SIFT_F24_PLANNER_COST_SYNOPSIS;
	meta.derived_link_gen = 77;
	meta.derived_link_blk = 12;
	meta.nderived_links = 19;
	return meta;
}

static SiftPreaggCubeMeta
make_cube_meta(uint8 idx, uint64 cells, uint64 bytes, uint64 elems, uint64 mrows)
{
	return (SiftPreaggCubeMeta) {
		.cube_idx = idx,
		.ndims = (uint8) (idx + 1),
		.nmeasures = 2,
		.ndistinct = 1,
		.nsketches = 0,
		.cube_flags = SIFT_PCUBE_ELEMENTS,
		.cal_transforms = SIFT_CFAM_CAL_MONTH,
		.dict_domains = SIFT_CFAM_DICT_OWN,
		.ncond_streams = 1,
		.state_caps = SIFT_CFAM_CAP_ROW_COUNT | SIFT_CFAM_CAP_ELEMENTS,
		.dims_hash = UINT64_C(0x123456789ABCDEF0) + idx,
		.predicate_hash = UINT64_C(0x55AA),
		.cell_count = cells,
		.stream_bytes = bytes,
		.block_count = (uint32) ((bytes + BLCKSZ - 1) / BLCKSZ),
		.avg_cells_per_gran = (uint32) (cells / 4),
		.elem_count = elems,
		.member_row_count = mrows
	};
}

static SiftPreaggCostSynopsisCube
make_syn_cube(uint64 cbytes, uint64 ccells, uint64 fm_cells, uint64 fm_bytes,
			  uint32 soa_blocks, uint32 lead_keys, uint64 elems, uint64 mrows)
{
	return (SiftPreaggCostSynopsisCube) {
		.cube_bytes = cbytes,
		.cube_cells = ccells,
		.fm_cell_count = fm_cells,
		.fm_stream_bytes = fm_bytes,
		.fm_block_count = (uint32) ((fm_bytes + BLCKSZ - 1) / BLCKSZ),
		.fm_ndims = 2,
		.fm_nmeasures = 3,
		.fm_ncond_streams = 1,
		.soa_blocks = soa_blocks,
		.lead_keys = lead_keys,
		.fm_elem_count = elems,
		.fm_member_row_count = mrows
	};
}

static Size
pack_synopsis(uint8 *buf, const SiftColMetaPageData *meta, uint16 version,
			  const SiftPreaggCostSynopsisCube *cubes, uint16 ncubes, Size cube_size)
{
	SiftPreaggCostSynopsisHdr hdr = {
		.magic = SIFT_PREAGG_SYNOPSIS_MAGIC,
		.version = version,
		.ncubes = ncubes,
		.flags = SIFT_PSYN_HAS_CUBE_STATS | SIFT_PSYN_HAS_FAMILY_META,
		.derived_link_gen = meta->derived_link_gen,
		.derived_link_blk = meta->derived_link_blk,
		.nderived_links = meta->nderived_links,
		.sample_part_bytes = 65536,
		.fm_total_stream_bytes = 262144,
		.fm_grain = (uint8) SIFT_PREAGG_GRANULE,
		.fm_ncond_preds = 1,
		.fm_flags = SIFT_PAG_HAS_MULTIKEY
	};
	const Size	total = sizeof(hdr) + (Size) ncubes * cube_size;

	memcpy(buf, &hdr, sizeof(hdr));
	for (uint16 k = 0; k < ncubes; k++)
		memcpy(buf + sizeof(hdr) + (Size) k * cube_size, &cubes[k], cube_size);
	hdr.crc32c = sift_crc32c((const char *) buf + SYNOPSIS_CRC_FROM, total - SYNOPSIS_CRC_FROM);
	memcpy(buf, &hdr, sizeof(hdr));
	return total;
}

static void
test_family_meta_ver1_ver2(void)
{
	const SiftPreaggCubeMeta src[2] = {
		make_cube_meta(0, 400, 16384, 9000, 1000),
		make_cube_meta(1, 800, 32768, 4500, 1500)
	};
	SiftPreaggFamilyMetaHdr hdr = {
		.magic = SIFT_PAG_FAMILY_META_MAGIC,
		.version = SIFT_PAG_FAMILY_META_VERSION_1,
		.ncubes = 2,
		.grain = (uint8) SIFT_PREAGG_GRANULE,
		.ncond_preds = 1,
		.flags = SIFT_PAG_HAS_MULTIKEY,
		.predicate_hash = UINT64_C(0x55AA),
		.total_stream_bytes = 49152
	};
	uint8		raw_ver1[sizeof(SiftPreaggFamilyMetaHdr) + 2 * SIFT_PAG_CUBE_META_VER1_SIZE];
	uint8		raw_ver2[sizeof(SiftPreaggFamilyMetaHdr) + 2 * sizeof(SiftPreaggCubeMeta)];
	SiftPreaggFamilyMeta out;

	/* version 1 (56 B/cube) decodes cleanly with zeroed elem_count / member_row_count */
	memcpy(raw_ver1, &hdr, sizeof(hdr));
	memcpy(raw_ver1 + sizeof(hdr), &src[0], SIFT_PAG_CUBE_META_VER1_SIZE);
	memcpy(raw_ver1 + sizeof(hdr) + SIFT_PAG_CUBE_META_VER1_SIZE, &src[1], SIFT_PAG_CUBE_META_VER1_SIZE);
	SIFT_CHECK(sift_preagg_family_meta_decode(raw_ver1, sizeof(raw_ver1), &out));
	SIFT_CHECK(out.hdr.version == SIFT_PAG_FAMILY_META_VERSION_1);
	SIFT_CHECK(out.hdr.ncubes == 2);
	SIFT_CHECK(out.cube[0].cell_count == 400 && out.cube[0].stream_bytes == 16384);
	SIFT_CHECK(out.cube[0].elem_count == 0 && out.cube[0].member_row_count == 0);
	SIFT_CHECK(sift_preagg_cube_meta_row_elems(&out.cube[0]) == 0.0);
	SIFT_CHECK(out.cube[1].cube_idx == 1 && out.cube[1].cell_count == 800 && out.cube[1].stream_bytes == 32768);
	SIFT_CHECK(out.cube[1].dims_hash == src[1].dims_hash);
	SIFT_CHECK(out.cube[1].elem_count == 0 && out.cube[1].member_row_count == 0);

	/* Truncated version 1 rejected */
	SIFT_CHECK(!sift_preagg_family_meta_decode(raw_ver1, sizeof(raw_ver1) - 1, &out));

	/* version 2 (72 B/cube) decodes cleanly and preserves elem_count / member_row_count */
	hdr.version = SIFT_PAG_FAMILY_META_VERSION;
	memcpy(raw_ver2, &hdr, sizeof(hdr));
	memcpy(raw_ver2 + sizeof(hdr), src, sizeof(src));
	SIFT_CHECK(sift_preagg_family_meta_decode(raw_ver2, sizeof(raw_ver2), &out));
	SIFT_CHECK(out.hdr.version == SIFT_PAG_FAMILY_META_VERSION);
	SIFT_CHECK(out.cube[0].elem_count == 9000 && out.cube[0].member_row_count == 1000);
	SIFT_CHECK(sift_preagg_cube_meta_row_elems(&out.cube[0]) == 9.0);
	SIFT_CHECK(out.cube[1].elem_count == 4500 && out.cube[1].member_row_count == 1500);
	SIFT_CHECK(sift_preagg_cube_meta_row_elems(&out.cube[1]) == 3.0);

	/* Truncated version 2 (version 1 length with version 2 header) rejected */
	SIFT_CHECK(!sift_preagg_family_meta_decode(raw_ver2, sizeof(raw_ver1), &out));

	/* Unknown version / bad magic / zero cubes rejected */
	hdr.version = 3;
	memcpy(raw_ver2, &hdr, sizeof(hdr));
	SIFT_CHECK(!sift_preagg_family_meta_decode(raw_ver2, sizeof(raw_ver2), &out));
	hdr.version = SIFT_PAG_FAMILY_META_VERSION;
	hdr.magic = 0;
	memcpy(raw_ver2, &hdr, sizeof(hdr));
	SIFT_CHECK(!sift_preagg_family_meta_decode(raw_ver2, sizeof(raw_ver2), &out));
	hdr.magic = SIFT_PAG_FAMILY_META_MAGIC;
	hdr.ncubes = 0;
	memcpy(raw_ver2, &hdr, sizeof(hdr));
	SIFT_CHECK(!sift_preagg_family_meta_decode(raw_ver2, sizeof(raw_ver2), &out));
	SIFT_CHECK(!sift_preagg_family_meta_decode(NULL, sizeof(raw_ver2), &out));
}

static void
test_cost_synopsis_compat(void)
{
	const SiftColMetaPageData meta = make_meta();
	const SiftPreaggCostSynopsisCube src[2] = {
		make_syn_cube(8192, 200, 1200, 24576, 3, 18, 9000, 1000),
		make_syn_cube(16384, 500, 3000, 49152, 7, 42, 4500, 1500)
	};
	uint8		buf[sizeof(SiftPreaggCostSynopsis)];
	SiftPreaggCostSynopsis out;
	SiftPreaggFamilyMeta fm;
	Size		len;

	/* version 1 (40 B/cube): decodes base + fm fields, zeroes soa_blocks/lead_keys/elem density */
	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION_1, src, 2, SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE);
	SIFT_CHECK(sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
	SIFT_CHECK(out.hdr.version == SIFT_PREAGG_SYNOPSIS_VERSION_1 && out.hdr.ncubes == 2);
	SIFT_CHECK(out.cube[0].cube_bytes == 8192 && out.cube[0].fm_cell_count == 1200);
	SIFT_CHECK(out.cube[0].soa_blocks == 0 && out.cube[0].lead_keys == 0);
	SIFT_CHECK(out.cube[0].fm_elem_count == 0 && out.cube[0].fm_member_row_count == 0);
	SIFT_CHECK(out.cube[1].cube_bytes == 16384 && out.cube[1].fm_stream_bytes == 49152);
	SIFT_CHECK(out.cube[1].soa_blocks == 0 && out.cube[1].fm_elem_count == 0);

	/* version 2 legacy pre-f4c2e04f3d (48 B/cube): decodes soa_blocks/lead_keys, zeroes elem density */
	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION_2, src, 2, SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE);
	SIFT_CHECK(sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
	SIFT_CHECK(out.hdr.version == SIFT_PREAGG_SYNOPSIS_VERSION_2 && out.hdr.ncubes == 2);
	SIFT_CHECK(out.cube[0].soa_blocks == 3 && out.cube[0].lead_keys == 18);
	SIFT_CHECK(out.cube[0].fm_elem_count == 0 && out.cube[0].fm_member_row_count == 0);
	SIFT_CHECK(out.cube[1].soa_blocks == 7 && out.cube[1].lead_keys == 42);
	SIFT_CHECK(out.cube[1].fm_elem_count == 0 && out.cube[1].fm_member_row_count == 0);
	sift_preagg_cost_synopsis_to_family_meta(&out, &fm);
	SIFT_CHECK(fm.hdr.ncubes == 2 && fm.cube[0].cell_count == 1200 && fm.cube[0].elem_count == 0);

	/* v2 widened (64 B/cube, written before v3 bump): decodes elem density */
	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION_2, src, 2, sizeof(SiftPreaggCostSynopsisCube));
	SIFT_CHECK(sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
	SIFT_CHECK(out.cube[0].fm_elem_count == 9000 && out.cube[0].fm_member_row_count == 1000);
	SIFT_CHECK(out.cube[1].fm_elem_count == 4500 && out.cube[1].fm_member_row_count == 1500);

	/* v3 current (64 B/cube): decodes all fields and propagates into family meta */
	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION, src, 2, sizeof(SiftPreaggCostSynopsisCube));
	SIFT_CHECK(sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
	SIFT_CHECK(out.hdr.version == SIFT_PREAGG_SYNOPSIS_VERSION);
	SIFT_CHECK(out.cube[0].fm_elem_count == 9000 && out.cube[0].fm_member_row_count == 1000);
	SIFT_CHECK(out.cube[1].fm_elem_count == 4500 && out.cube[1].fm_member_row_count == 1500);
	sift_preagg_cost_synopsis_to_family_meta(&out, &fm);
	SIFT_CHECK(sift_preagg_cube_meta_row_elems(&fm.cube[0]) == 9.0);
	SIFT_CHECK(sift_preagg_cube_meta_row_elems(&fm.cube[1]) == 3.0);

	/* Zero-cube synopsis decodes across v1..v3 */
	for (uint16 v = SIFT_PREAGG_SYNOPSIS_VERSION_1; v <= SIFT_PREAGG_SYNOPSIS_VERSION; v++)
	{
		len = pack_synopsis(buf, &meta, v, src, 0, sizeof(SiftPreaggCostSynopsisCube));
		SIFT_CHECK(sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
		SIFT_CHECK(out.hdr.ncubes == 0);
	}

	/* Negative guards: version 3 with 48 B cubes, CRC mismatch, generation mismatch, unsupported version */
	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION, src, 2, SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE);
	SIFT_CHECK(!sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));

	len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION, src, 2, sizeof(SiftPreaggCostSynopsisCube));
	buf[len - 1] ^= 0xFF;
	SIFT_CHECK(!sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));

	{
		SiftColMetaPageData stale = meta;

		stale.derived_link_gen++;
		len = pack_synopsis(buf, &meta, SIFT_PREAGG_SYNOPSIS_VERSION, src, 2, sizeof(SiftPreaggCostSynopsisCube));
		SIFT_CHECK(!sift_preagg_cost_synopsis_decode(&stale, buf, len, &out));
	}

	len = pack_synopsis(buf, &meta, 4, src, 2, sizeof(SiftPreaggCostSynopsisCube));
	SIFT_CHECK(!sift_preagg_cost_synopsis_decode(&meta, buf, len, &out));
}

int
main(void)
{
	test_family_meta_ver1_ver2();
	test_cost_synopsis_compat();
	return sift_check_summary();
}
