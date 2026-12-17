/*
 * test/unit/col/f2/preagg/wire_compat.c - PAG2 wire compatibility between legacy v2..v4
 * (88 B SiftPreaggCubeDescV2 + 48 B SiftPreaggGroupHdrV2) and widened v5..v7
 * (152 B SiftPreaggCubeDesc + 144 B SiftPreaggGroupHdr).
 */
#include "postgres.h"

#include "port/pg_crc32c.h"
#include "utils/rel.h"

#include "col/f2/check_aux.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/hll.h"
#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static FormData_pg_class fake_class;
static RelationData fake_rel = {.rd_rel = &fake_class};
static const uint8 *active_sec;
static uint64 active_len;

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}

const char *
sift_index_ident(Relation index)
{
	return "wire_compat_idx";
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	static SiftSecDirEntry entry;

	if (tag != SEC_PREAGG)
		return NULL;
	entry = (SiftSecDirEntry) {.tag = SEC_PREAGG,.len = active_len};
	return &entry;
}

uint64
sift_part_section_length(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	return active_len;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	char	   *copy = palloc(active_len);

	memcpy(copy, active_sec, active_len);
	*len = active_len;
	return copy;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 uint64 off, uint64 len, void *dst)
{
	SIFT_CHECK(off <= active_len && len <= active_len - off);
	memcpy(dst, active_sec + off, len);
}

static SiftPart
make_part(uint32 ngranules, uint16 ncols)
{
	SiftPart	p = {0};

	p.hdr.part_gen = 42;
	p.hdr.ngranules = ngranules;
	p.hdr.ncols = ncols;
	return p;
}

static SiftAuxPart
make_aux_part(uint32 ngranules, uint16 ncols)
{
	return (SiftAuxPart) {.ngranules = ngranules,.ncols = ncols};
}

typedef struct OpenArgs
{
	SiftPart   *part;
	SiftPreaggPart *out;
} OpenArgs;

static void
open_it(void *arg)
{
	OpenArgs   *a = arg;

	a->out = sift_preagg_part_open(&fake_rel, a->part);
}

/* Build a genuine legacy v2, v3 (sketch), or v4 (packed distinct) PAG2 section */
static uint8 *
build_legacy_section(uint16 version, uint64 *out_len)
{
	const bool	with_sketch = (version == SIFT_PREAGG_V2_SKETCH_VERSION || version == SIFT_PREAGG_SKETCH_VERSION);
	const bool	with_packed = (version == SIFT_PREAGG_V2_PACKED_VERSION || version == SIFT_PREAGG_PACKED_VERSION);
	const uint32 ng = 2;
	const uint32 pf[3] = {0, 2, 3};
	SiftPreaggSecHdr hdr = {
		.magic = SIFT_PREAGG_MAGIC,
		.version = version,
		.ncubes = 1,
		.ngranules = ng,
		.flags = SIFT_PAG_HAS_MULTIKEY | SIFT_PAG_HAS_DISTINCT | (with_packed ? SIFT_PAG_HAS_PACKED_DIST : 0),
		.cubes_off = sizeof(SiftPreaggSecHdr),
	};
	SiftPreaggCubeDescV2 cd2 = {
		.ndims = 2,
		.nmeasures = 1,
		.ndistinct = 1,
		.flags = SIFT_PCUBE_NULL_GROUPS,
		.dim_leaf = {0, 1},
		.dim_kind = {SIFT_PDIM_INT64, SIFT_PDIM_INT64},
		.meas_kind = {SIFT_PMEAS_INT64},
		.meas_leaf = {2},
		.dist_leaf = {3},
		.max_groups_per_gran = 64,
		.nsketches = with_sketch ? 1 : 0,
	};
	SiftPreaggSketchSpec sk_spec = {.leaf = 3,.kind = SIFT_PSK_HLL64,.k = 0};
	SiftPartBuf dist = {0};
	SiftPartBuf out = {0};
	SiftPreaggDistRef dref[3] = {{0}};
	SiftPreaggSketchRef sref[3] = {{0}};
	uint64		at;
	const uint32 wcell = (uint32) (sizeof(SiftPreaggGroupHdrV2) + sizeof(SiftPreaggMeasure) +
								   (with_sketch ? sizeof(SiftPreaggSketchRef) : 0) +
								   sizeof(SiftPreaggDistRef));

	/* Build distinct blobs (and sketch blob for v3) */
	for (int c = 0; c < 3; c++)
	{
		if (with_sketch)
		{
			SiftHll		hll;
			StringInfoData sbuf;

			initStringInfo(&sbuf);
			sift_hll_init(&hll, CurrentMemoryContext);
			sift_hll_add(&hll, sift_hll_hash_i64(100 + c));
			sift_hll_add(&hll, sift_hll_hash_i64(200 + c));
			SIFT_CHECK(sift_hll_encode(&hll, &sbuf));
			sref[c] = (SiftPreaggSketchRef) {.off = (uint32) dist.len,.len = (uint32) sbuf.len};
			sift_part_buf_append(&dist, sbuf.data, (uint64) sbuf.len);
			pfree(sbuf.data);
		}
		if (with_packed && c == 0)
		{
			/* Legacy v4 packed SIFT_PDIST_I64_DELTA distinct list with 70 ascending values */
			const uint16 n70 = 70;
			const int64 first = 1000;
			uint8		mult[(70 + 3) / 4] = {0};
			const uint32 start = (uint32) dist.len;

			sift_part_buf_append(&dist, &n70, sizeof(n70));
			sift_part_buf_append(&dist, &first, sizeof(first));
			for (uint16 i = 1; i < n70; i++)
			{
				uint8		one = 1;

				sift_part_buf_append(&dist, &one, 1);
			}
			for (uint16 i = 0; i < n70; i++)
				mult[i >> 2] |= (uint8) (1u << ((i & 3) * 2));
			sift_part_buf_append(&dist, mult, sizeof(mult));
			dref[c] = (SiftPreaggDistRef) {
				.off = start,
				.len = (uint16) (dist.len - start),
				.mode = SIFT_PDIST_I64_DELTA,
				.count = 0,
			};
		}
		else
		{
			/* Small I64_LIST: 2 ascending values + 1 byte 2-bit multiplicities */
			int64		vals[2] = {10 + c * 10, 20 + c * 10};
			uint8		mult = (1u << 0) | (2u << 2);

			dref[c] = (SiftPreaggDistRef) {
				.off = (uint32) dist.len,
				.len = (uint16) (sizeof(vals) + 1),
				.mode = SIFT_PDIST_I64_LIST,
				.count = 2,
			};
			sift_part_buf_append(&dist, vals, sizeof(vals));
			sift_part_buf_append(&dist, &mult, 1);
		}
	}

	at = sizeof(hdr) + sizeof(cd2);
	cd2.gran_dir_off = (uint32) at;
	at += MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
	if (with_sketch)
		at += sizeof(sk_spec);
	cd2.cells_off = at;
	at += (uint64) pf[ng] * wcell;
	hdr.dist_off = dist.len > 0 ? at : 0;

	sift_part_buf_reserve(&out, at + dist.len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, &cd2, sizeof(cd2));
	sift_part_buf_append(&out, pf, sizeof(pf));
	sift_part_buf_pad8(&out);
	if (with_sketch)
		sift_part_buf_append(&out, &sk_spec, sizeof(sk_spec));
	for (int c = 0; c < 3; c++)
	{
		SiftPreaggGroupHdrV2 gh2 = {
			.row_count = (uint64) (c + 1) * 5,
			.dim_null_mask = (c == 1) ? 0x02 : 0x00,
			.keys = {c + 1, (c == 1) ? 0 : (c + 1) * 100, 0, 0},
		};
		SiftPreaggMeasure pm = {
			.count_nonnull = (uint64) (c + 1) * 5,
			.u.i = {.sum_lo = (c + 1) * 500,.min_i = 10,.max_i = 90 + c},
		};

		sift_part_buf_append(&out, &gh2, sizeof(gh2));
		sift_part_buf_append(&out, &pm, sizeof(pm));
		if (with_sketch)
			sift_part_buf_append(&out, &sref[c], sizeof(sref[c]));
		sift_part_buf_append(&out, &dref[c], sizeof(dref[c]));
	}
	sift_part_buf_append(&out, dist.data, dist.len);
	sift_part_buf_free(&dist);
	*out_len = out.len;
	return (uint8 *) out.data;
}

static void
verify_decoded_part(const SiftPreaggPart *pp, uint16 expected_ver, bool with_sketch, bool with_packed)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[0];

	SIFT_CHECK(pp->hdr.version == expected_ver);
	SIFT_CHECK(pp->hdr.ncubes == 1 && pp->hdr.ngranules == 2);
	SIFT_CHECK(cd->ndims == 2 && cd->nmeasures == 1 && cd->ndistinct == 1);
	SIFT_CHECK(cd->nsketches == (with_sketch ? 1 : 0));
	SIFT_CHECK(cd->dim_leaf[0] == 0 && cd->dim_leaf[1] == 1 && cd->meas_leaf[0] == 2 && cd->dist_leaf[0] == 3);

	for (int mode = 0; mode < 2; mode++)
	{
		for (uint32 g = 0; g < 2; g++)
		{
			SiftPreaggGran gran;
			const uint32 expected_ncells = (g == 0) ? 2 : 1;

			if (mode == 0)
				sift_preagg_gran_read(&fake_rel, pp, 0, g, &gran);
			else
				sift_preagg_gran_read_view(&fake_rel, pp, 0, g, &gran);

			SIFT_CHECK(gran.ncells == expected_ncells);
			for (uint32 i = 0; i < gran.ncells; i++)
			{
				const int	c = (g == 0) ? (int) i : 2;
				const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran.cells, i);
				const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, 0);
				const SiftPreaggDistRef *dr = sift_pag_dist(cd, grp, 0);
				uint8	   *dbytes;
				int64		dvals[80];
				uint32		ndv;

				SIFT_CHECK(grp->row_count == (uint64) (c + 1) * 5);
				SIFT_CHECK(grp->dim_null_mask == ((c == 1) ? 0x02u : 0x00u));
				SIFT_CHECK(grp->keys[0] == c + 1);
				SIFT_CHECK(grp->keys[1] == ((c == 1) ? 0 : (c + 1) * 100));
				for (int d = 4; d < SIFT_PREAGG_MAX_DIMS; d++)
					SIFT_CHECK(grp->keys[d] == 0);
				SIFT_CHECK(pm->count_nonnull == (uint64) (c + 1) * 5);
				SIFT_CHECK(pm->u.i.sum_lo == (c + 1) * 500 && pm->u.i.max_i == 90 + c);

				dbytes = sift_preagg_dist_read(&fake_rel, pp, dr);
				ndv = sift_preagg_dist_values(dr, dbytes, dvals, lengthof(dvals));
				if (with_packed && c == 0)
					SIFT_CHECK(ndv == 70 && dvals[0] == 1000 && dvals[69] == 1069);
				else
					SIFT_CHECK(ndv == 2 && dvals[0] == 10 + c * 10 && dvals[1] == 20 + c * 10);
				pfree(dbytes);

				if (with_sketch)
				{
					const SiftPreaggSketchRef *sr = sift_pag_sketch(cd, grp, 0);
					uint8	   *sbytes = sift_preagg_dist_span_read(&fake_rel, pp, sr->off, sr->len);

					SIFT_CHECK(sift_hll_check(sbytes, sr->len));
					pfree(sbytes);
				}
			}
			if (!gran.borrowed)
				pfree(gran.cells);
		}
	}
}

static void
test_legacy_version(uint16 version)
{
	const bool	with_sketch = (version == SIFT_PREAGG_V2_SKETCH_VERSION || version == SIFT_PREAGG_SKETCH_VERSION);
	const bool	with_packed = (version == SIFT_PREAGG_V2_PACKED_VERSION || version == SIFT_PREAGG_PACKED_VERSION);
	uint64		slen = 0;
	uint8	   *sec = build_legacy_section(version, &slen);
	SiftPart	part = make_part(2, 4);
	SiftAuxPart aux = make_aux_part(2, 4);
	const char *err;
	SiftPreaggPart *pp;
	SiftPart   *src[1] = {&part};
	SiftGranuleDesc dir[2] = {{.data_len = 65536}, {.data_len = 65536}};
	uint64		jlen = 0;
	uint8	   *joined;
	const uint16 expected_upgraded = with_packed ? SIFT_PREAGG_PACKED_VERSION :
		(with_sketch ? SIFT_PREAGG_SKETCH_VERSION : SIFT_PREAGG_VERSION);

	/* 1. sift.check (check_aux) accepts legacy v2/v3/v4 cleanly */
	err = sift_aux_check(&aux, SEC_PREAGG, sec, slen);
	SIFT_CHECKF(err == NULL, "check_aux accepts legacy v%u (err=%s)", version, err ? err : "none");

	/* 2. sift_preagg_part_open + gran_read + gran_read_view decode cleanly */
	active_sec = sec;
	active_len = slen;
	pp = sift_preagg_part_open(&fake_rel, &part);
	SIFT_CHECK(pp != NULL);
	verify_decoded_part(pp, version, with_sketch, with_packed);

	/* 3. sift_preagg_v2_join upgrades legacy wire 2/3/4 cleanly to widened wire 5/6/7 */
	joined = sift_preagg_v2_join(&fake_rel, src, 1, dir, NULL, &jlen);
	SIFT_CHECK(joined != NULL && jlen > sizeof(SiftPreaggSecHdr));
	SIFT_CHECK(((const SiftPreaggSecHdr *) joined)->version == expected_upgraded);
	err = sift_aux_check(&aux, SEC_PREAGG, joined, jlen);
	SIFT_CHECKF(err == NULL, "check_aux accepts upgraded v%u (err=%s)", expected_upgraded, err ? err : "none");
	active_sec = joined;
	active_len = jlen;
	pp = sift_preagg_part_open(&fake_rel, &part);
	SIFT_CHECK(pp != NULL);
	verify_decoded_part(pp, expected_upgraded, with_sketch, with_packed);

	pfree(joined);
	pfree(sec);
	pgshim_reset();
}

static void
test_negative_guards(void)
{
	uint64		slen = 0;
	uint8	   *sec = build_legacy_section(SIFT_PREAGG_V2_VERSION, &slen);
	SiftPart	part = make_part(2, 10);
	SiftAuxPart aux = make_aux_part(2, 10);
	OpenArgs	oa = {.part = &part};

	/* Legacy v2 with ndims = 5 (> SIFT_PREAGG_V2_MAX_DIMS) must be rejected */
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->ndims = 5;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	active_sec = sec;
	active_len = slen;
	SIFT_CHECK(!pgshim_try(open_it, &oa));
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->ndims = 2;

	/* Legacy v2 with nsketches = 1 must be rejected */
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->nsketches = 1;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->nsketches = 0;

	/* Unsupported versions 1 and 9 must be rejected */
	((SiftPreaggSecHdr *) sec)->version = 1;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));
	((SiftPreaggSecHdr *) sec)->version = 9;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));
	((SiftPreaggSecHdr *) sec)->version = SIFT_PREAGG_V2_VERSION;

	/* Bogus first gran_dir_off (neither 32 + ncubes*88 nor 32 + ncubes*152) must be rejected */
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->gran_dir_off = 128;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));

	/* Ambiguous/invalid stride on v2..v4 (neither 32+ncubes*88 nor 32+ncubes*152) must be rejected */
	((SiftPreaggSecHdr *) sec)->version = SIFT_PREAGG_V2_VERSION;
	((SiftPreaggCubeDescV2 *) (sec + sizeof(SiftPreaggSecHdr)))->gran_dir_off = sizeof(SiftPreaggSecHdr) + 120;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));

	/* tags.h single wire registry checks */
	SIFT_CHECK(sift_section_allows_no_crc(SEC_GRANULES));
	SIFT_CHECK(!sift_section_allows_no_crc(SEC_SCHEMA));
	SIFT_CHECK(!sift_section_allows_no_crc(SEC_PREAGG));
	SIFT_CHECK(sift_section_allows_compress(SEC_PREAGG));
	SIFT_CHECK(sift_section_allows_compress(SEC_DERIVED_LIST));
	SIFT_CHECK(sift_section_allows_compress(SEC_TRANSFORM_EVENT));
	SIFT_CHECK(sift_section_allows_compress(SEC_TRANSFORM_CORRECTIONS));
	SIFT_CHECK(!sift_section_allows_compress(SEC_ZONES));
	SIFT_CHECK(!sift_section_flags_allowed(SEC_PREAGG, SIFT_SEC_FLAG_NO_CRC));
	SIFT_CHECK(!sift_section_flags_allowed(SEC_PREAGG, (uint16) (1U << 15)));
	SIFT_CHECK(sift_section_flags_allowed(SEC_GRANULES, SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC));

	pfree(sec);
	pgshim_reset();
}

/* Build a genuine RC1-RC7 (rc8=false: 88B/48B/u8) or RC8 (rc8=true: 152B/144B/u16) PAG2 v2..v4 fixture */
static uint8 *
build_dual_fixture(bool rc8, uint16 version, int ncubes, bool with_sketch, bool with_packed, bool with_rollup, uint64 *out_len)
{
	const uint32 ng = 2;
	const uint32 pf[3] = {0, 1, 2};
	SiftPreaggSecHdr hdr = {
		.magic = SIFT_PREAGG_MAGIC,
		.version = version,
		.ncubes = (uint16) ncubes,
		.ngranules = ng,
		.flags = SIFT_PAG_HAS_MULTIKEY | SIFT_PAG_HAS_DISTINCT | (with_packed ? SIFT_PAG_HAS_PACKED_DIST : 0),
		.cubes_off = sizeof(SiftPreaggSecHdr),
	};
	SiftPreaggCubeDesc cds[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggCubeDescV2 cd2s[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sk_spec = {.leaf = 17,.kind = SIFT_PSK_HLL64,.k = 0};
	SiftPartBuf dist = {0};
	SiftPartBuf out = {0};
	SiftPreaggDistRef dref[2] = {{0}};
	SiftPreaggSketchRef sref[2] = {{0}};
	uint64		at = sizeof(hdr) + (uint64) ncubes * (rc8 ? sizeof(SiftPreaggCubeDesc) : sizeof(SiftPreaggCubeDescV2));

	memset(cds, 0, sizeof(cds));
	memset(cd2s, 0, sizeof(cd2s));
	for (int c = 0; c < 2; c++)
	{
		if (with_sketch)
		{
			SiftHll		hll;
			StringInfoData sbuf;

			initStringInfo(&sbuf);
			sift_hll_init(&hll, CurrentMemoryContext);
			sift_hll_add(&hll, sift_hll_hash_i64(500 + c));
			sift_hll_add(&hll, sift_hll_hash_i64(600 + c));
			SIFT_CHECK(sift_hll_encode(&hll, &sbuf));
			sref[c] = (SiftPreaggSketchRef) {.off = (uint32) dist.len,.len = (uint32) sbuf.len};
			sift_part_buf_append(&dist, sbuf.data, (uint64) sbuf.len);
			pfree(sbuf.data);
		}
		if (with_packed && c == 0)
		{
			SiftPreaggDistinct d = {.packed = true};

			for (int64 v = 2000; v < 2070; v++)
				sift_preagg_distinct_add(&d, v, NULL, 1);
			dref[c] = sift_preagg_distinct_write(&dist, &d, NULL);
		}
		else
		{
			int64		vals[2] = {100 + c * 10, 105 + c * 10};
			uint8		mult = (1u << 0) | (1u << 2);

			dref[c] = (SiftPreaggDistRef) {.off = (uint32) dist.len,.len = (uint16) (sizeof(vals) + 1),.mode = SIFT_PDIST_I64_LIST,.count = 2};
			sift_part_buf_append(&dist, vals, sizeof(vals));
			sift_part_buf_append(&dist, &mult, 1);
		}
	}
	for (int k = 0; k < ncubes; k++)
	{
		const bool	rollup = with_rollup && k == 0;
		const uint8 ndims = rollup ? 0 : (rc8 && k == ncubes - 1 ? 16 : 2);
		const bool	sk = with_sketch && !rollup && k == ncubes - 1;
		SiftPreaggCubeDesc *cd = &cds[k];

		cd->ndims = ndims;
		cd->nmeasures = 1;
		cd->ndistinct = 1;
		cd->flags = ndims > 0 ? SIFT_PCUBE_NULL_GROUPS : 0;
		for (int d = 0; d < ndims; d++)
		{
			cd->dim_leaf[d] = (uint16) d;
			cd->dim_kind[d] = SIFT_PDIM_INT64;
		}
		cd->meas_leaf[0] = 16;
		cd->meas_kind[0] = SIFT_PMEAS_INT64;
		cd->dist_leaf[0] = 17;
		cd->max_groups_per_gran = 64;
		cd->nsketches = sk ? 1 : 0;
		cd->gran_dir_off = (uint32) at;
		at += MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
		if (sk)
			at += sizeof(sk_spec);
		cd->cells_off = at;
		at += (uint64) pf[ng] * sift_pag_layout_wire_cell_size(cd, rc8 ? SIFT_PAG_WIRE_LEGACY_RC8 : SIFT_PAG_WIRE_LEGACY_V2);
		if (!rc8)
		{
			cd2s[k] = (SiftPreaggCubeDescV2) {
				.ndims = cd->ndims,.nmeasures = cd->nmeasures,.ndistinct = cd->ndistinct,.flags = cd->flags,
				.gran_dir_off = cd->gran_dir_off,.cells_off = cd->cells_off,
				.max_groups_per_gran = cd->max_groups_per_gran,.nsketches = cd->nsketches,
			};
			memcpy(cd2s[k].dim_leaf, cd->dim_leaf, sizeof(cd2s[k].dim_leaf));
			memcpy(cd2s[k].dim_kind, cd->dim_kind, sizeof(cd2s[k].dim_kind));
			memcpy(cd2s[k].meas_kind, cd->meas_kind, sizeof(cd2s[k].meas_kind));
			memcpy(cd2s[k].meas_leaf, cd->meas_leaf, sizeof(cd2s[k].meas_leaf));
			memcpy(cd2s[k].dist_leaf, cd->dist_leaf, sizeof(cd2s[k].dist_leaf));
		}
	}
	hdr.dist_off = dist.len > 0 ? at : 0;
	sift_part_buf_reserve(&out, at + dist.len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	if (rc8)
		sift_part_buf_append(&out, cds, (uint64) ncubes * sizeof(SiftPreaggCubeDesc));
	else
		sift_part_buf_append(&out, cd2s, (uint64) ncubes * sizeof(SiftPreaggCubeDescV2));
	for (int k = 0; k < ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cds[k];

		sift_part_buf_append(&out, pf, sizeof(pf));
		sift_part_buf_pad8(&out);
		if (cd->nsketches > 0)
			sift_part_buf_append(&out, &sk_spec, sizeof(sk_spec));
		for (int c = 0; c < 2; c++)
		{
			SiftPreaggMeasure pm = {.count_nonnull = (uint64) (c + 1) * 7,.u.i = {.sum_lo = (c + 1) * 70,.min_i = 1,.max_i = 20 + c}};

			if (rc8)
			{
				SiftPreaggGroupHdr gh = {.row_count = (uint64) (c + 1) * 7};

				if (cd->ndims == 16)
				{
					gh.dim_null_mask = (uint16) ((1U << 8) | (1U << 15));
					for (int d = 0; d < 16; d++)
						gh.keys[d] = (gh.dim_null_mask & (1U << d)) ? 0 : (int64) (k * 100 + d + c + 1);
				}
				else if (cd->ndims == 2)
				{
					gh.dim_null_mask = (c == 1) ? 0x02U : 0x00U;
					gh.keys[0] = c + 1;
					gh.keys[1] = (c == 1) ? 0 : (c + 1) * 10;
				}
				sift_part_buf_append(&out, &gh, sizeof(gh));
			}
			else
			{
				SiftPreaggGroupHdrV2 gh2 = {.row_count = (uint64) (c + 1) * 7};

				if (cd->ndims == 2)
				{
					gh2.dim_null_mask = (c == 1) ? 0x02U : 0x00U;
					gh2.keys[0] = c + 1;
					gh2.keys[1] = (c == 1) ? 0 : (c + 1) * 10;
				}
				sift_part_buf_append(&out, &gh2, sizeof(gh2));
			}
			sift_part_buf_append(&out, &pm, sizeof(pm));
			if (cd->nsketches > 0)
				sift_part_buf_append(&out, &sref[c], sizeof(sref[c]));
			sift_part_buf_append(&out, &dref[c], sizeof(dref[c]));
		}
	}
	sift_part_buf_append(&out, dist.data, dist.len);
	sift_part_buf_free(&dist);
	*out_len = out.len;
	return (uint8 *) out.data;
}

typedef struct FixtureSpec
{
	const char *name;
	bool		rc8;
	uint16		version;
	int			ncubes;
	bool		with_sketch;
	bool		with_packed;
	bool		with_rollup;
} FixtureSpec;

static const FixtureSpec archived_fixtures[] = {
	{"rc7_v2_1cube.pag2", false, SIFT_PREAGG_V2_VERSION, 1, false, false, false},
	{"rc7_v3_2cubes_sketch.pag2", false, SIFT_PREAGG_V2_SKETCH_VERSION, 2, true, false, true},
	{"rc7_v4_48cubes_packed.pag2", false, SIFT_PREAGG_V2_PACKED_VERSION, 48, false, true, false},
	{"rc8_v2_1cube_16dims.pag2", true, SIFT_PREAGG_V2_VERSION, 1, false, false, false},
	{"rc8_v3_2cubes_sketch_rollup.pag2", true, SIFT_PREAGG_V2_SKETCH_VERSION, 2, true, false, true},
	{"rc8_v4_48cubes_packed.pag2", true, SIFT_PREAGG_V2_PACKED_VERSION, 48, false, true, false},
};

static void
verify_archived_fixture(const FixtureSpec *fs)
{
	char		path[256];
	FILE	   *fp;
	long		fsz;
	uint8	   *sec;
	uint64		slen;
	SiftPart	part = make_part(2, 18);
	SiftAuxPart aux = make_aux_part(2, 18);
	SiftPreaggPart *pp;
	SiftPart   *src[1] = {&part};
	SiftGranuleDesc dir[2] = {{.data_len = 65536}, {.data_len = 65536}};
	uint64		jlen = 0;
	uint8	   *joined;
	const char *err;
	const int	last_cube = fs->ncubes - 1;

	snprintf(path, sizeof(path), "../fixtures/pag2/%s", fs->name);
	fp = fopen(path, "rb");
	SIFT_CHECKF(fp != NULL, "open archived fixture %s", path);
	SIFT_CHECK(fseek(fp, 0, SEEK_END) == 0);
	fsz = ftell(fp);
	SIFT_CHECK(fsz > (long) sizeof(SiftPreaggSecHdr));
	rewind(fp);
	slen = (uint64) fsz;
	sec = palloc(slen);
	SIFT_CHECK(fread(sec, 1, slen, fp) == slen);
	fclose(fp);

	err = sift_aux_check(&aux, SEC_PREAGG, sec, slen);
	SIFT_CHECKF(err == NULL, "check_aux accepts fixture %s (err=%s)", fs->name, err ? err : "none");

	active_sec = sec;
	active_len = slen;
	pp = sift_preagg_part_open(&fake_rel, &part);
	SIFT_CHECK(pp != NULL);
	SIFT_CHECK(pp->wire_layout == (fs->rc8 ? SIFT_PAG_WIRE_LEGACY_RC8 : SIFT_PAG_WIRE_LEGACY_V2));
	SIFT_CHECK(pp->hdr.version == fs->version && pp->hdr.ncubes == fs->ncubes);

	/* Verify last cube (16 dims + null bits 8 & 15 on RC8, sketches/distincts) and rollup cube 0 */
	for (int mode = 0; mode < 2; mode++)
	{
		SiftPreaggGran gran;
		const SiftPreaggCubeDesc *cd = &pp->cube[last_cube];
		const SiftPreaggGroupHdr *grp;

		if (mode == 0)
			sift_preagg_gran_read(&fake_rel, pp, last_cube, 0, &gran);
		else
			sift_preagg_gran_read_view(&fake_rel, pp, last_cube, 0, &gran);
		SIFT_CHECK(gran.ncells == 1);
		grp = sift_pag_group(cd, gran.cells, 0);
		SIFT_CHECK(grp->row_count == 7);
		if (fs->rc8)
		{
			SIFT_CHECK(cd->ndims == 16);
			SIFT_CHECK(grp->dim_null_mask == ((1U << 8) | (1U << 15)));
			SIFT_CHECK(grp->keys[0] == (int64) (last_cube * 100 + 1));
			SIFT_CHECK(grp->keys[8] == 0 && grp->keys[15] == 0);
			SIFT_CHECK(grp->keys[14] == (int64) (last_cube * 100 + 15));
		}
		if (fs->with_sketch)
		{
			const SiftPreaggSketchRef *sr = sift_pag_sketch(cd, grp, 0);
			uint8	   *sbytes = sift_preagg_dist_span_read(&fake_rel, pp, sr->off, sr->len);

			SIFT_CHECK(sift_hll_check(sbytes, sr->len));
			pfree(sbytes);
		}
		if (!gran.borrowed)
			pfree(gran.cells);
	}
	if (fs->with_rollup)
		SIFT_CHECK(pp->cube[0].ndims == 0);

	/* Join upgrades BOTH RC1-RC7 and RC8 fixtures cleanly to v5..v7 */
	joined = sift_preagg_v2_join(&fake_rel, src, 1, dir, NULL, &jlen);
	SIFT_CHECK(joined != NULL && ((const SiftPreaggSecHdr *) joined)->version >= SIFT_PREAGG_VERSION);
	err = sift_aux_check(&aux, SEC_PREAGG, joined, jlen);
	SIFT_CHECKF(err == NULL, "check_aux accepts upgraded fixture %s (err=%s)", fs->name, err ? err : "none");
	active_sec = joined;
	active_len = jlen;
	pp = sift_preagg_part_open(&fake_rel, &part);
	SIFT_CHECK(pp != NULL && pp->wire_layout == SIFT_PAG_WIRE_COMPACT);
	if (fs->rc8)
	{
		SiftPreaggGran gran;
		const SiftPreaggGroupHdr *grp;

		sift_preagg_gran_read(&fake_rel, pp, last_cube, 0, &gran);
		grp = sift_pag_group(&pp->cube[last_cube], gran.cells, 0);
		SIFT_CHECK(grp->dim_null_mask == ((1U << 8) | (1U << 15)));
		pfree(gran.cells);
	}
	pfree(joined);
	pfree(sec);
	pgshim_reset();
}

/* Build a genuine RC8 PAG2 v2..v4 section (152 B SiftPreaggCubeDesc + 144 B SiftPreaggGroupHdr + uint16 nullmask, widened 6 dims / 9 measures) */
static uint8 *
build_rc8_legacy_section(uint16 version, uint64 *out_len)
{
	const bool	with_sketch = (version == SIFT_PREAGG_V2_SKETCH_VERSION || version == SIFT_PREAGG_SKETCH_VERSION);
	const bool	with_packed = (version == SIFT_PREAGG_V2_PACKED_VERSION || version == SIFT_PREAGG_PACKED_VERSION);
	const uint32 ng = 2;
	const uint32 pf[3] = {0, 2, 3};
	SiftPreaggSecHdr hdr = {
		.magic = SIFT_PREAGG_MAGIC,
		.version = version,
		.ncubes = 1,
		.ngranules = ng,
		.flags = SIFT_PAG_HAS_MULTIKEY | SIFT_PAG_HAS_DISTINCT | (with_packed ? SIFT_PAG_HAS_PACKED_DIST : 0),
		.cubes_off = sizeof(SiftPreaggSecHdr),
	};
	SiftPreaggCubeDesc cd = {
		.ndims = 6,
		.nmeasures = 9,
		.ndistinct = 1,
		.flags = SIFT_PCUBE_NULL_GROUPS,
		.max_groups_per_gran = 64,
		.nsketches = with_sketch ? 1 : 0,
	};
	SiftPreaggSketchSpec sk_spec = {.leaf = 15,.kind = SIFT_PSK_HLL64,.k = 0};
	SiftPartBuf dist = {0}, out = {0};
	SiftPreaggDistRef dref[3] = {{0}};
	SiftPreaggSketchRef sref[3] = {{0}};
	const uint32 csize = sift_pag_cell_size(&cd);
	uint64		at;

	for (int d = 0; d < 6; d++)
	{
		cd.dim_leaf[d] = (uint16) d;
		cd.dim_kind[d] = SIFT_PDIM_INT64;
	}
	for (int m = 0; m < 9; m++)
	{
		cd.meas_leaf[m] = (uint16) (6 + m);
		cd.meas_kind[m] = SIFT_PMEAS_INT64;
	}
	cd.dist_leaf[0] = 15;

	for (int c = 0; c < 3; c++)
	{
		if (with_sketch)
		{
			SiftHll		hll;
			StringInfoData sbuf;

			initStringInfo(&sbuf);
			sift_hll_init(&hll, CurrentMemoryContext);
			sift_hll_add(&hll, sift_hll_hash_i64(500 + c));
			SIFT_CHECK(sift_hll_encode(&hll, &sbuf));
			sref[c] = (SiftPreaggSketchRef) {.off = (uint32) dist.len,.len = (uint32) sbuf.len};
			sift_part_buf_append(&dist, sbuf.data, (uint64) sbuf.len);
			pfree(sbuf.data);
		}
		if (with_packed && c == 0)
		{
			const uint16 n70 = 70;
			const int64 first = 2000;
			uint8		mult[(70 + 3) / 4] = {0};
			const uint32 start = (uint32) dist.len;

			sift_part_buf_append(&dist, &n70, sizeof(n70));
			sift_part_buf_append(&dist, &first, sizeof(first));
			for (uint16 i = 1; i < n70; i++)
			{
				uint8		one = 1;

				sift_part_buf_append(&dist, &one, 1);
			}
			for (uint16 i = 0; i < n70; i++)
				mult[i >> 2] |= (uint8) (1u << ((i & 3) * 2));
			sift_part_buf_append(&dist, mult, sizeof(mult));
			dref[c] = (SiftPreaggDistRef) {.off = start,.len = (uint16) (dist.len - start),.mode = SIFT_PDIST_I64_DELTA};
		}
		else
		{
			int64		vals[2] = {100 + c * 10, 200 + c * 10};
			uint8		mult = (1u << 0) | (1u << 2);

			dref[c] = (SiftPreaggDistRef) {.off = (uint32) dist.len,.len = (uint16) (sizeof(vals) + 1),.mode = SIFT_PDIST_I64_LIST,.count = 2};
			sift_part_buf_append(&dist, vals, sizeof(vals));
			sift_part_buf_append(&dist, &mult, 1);
		}
	}

	at = sizeof(hdr) + sizeof(cd);
	cd.gran_dir_off = (uint32) at;
	at += MAXALIGN(((uint64) ng + 1) * sizeof(uint32));
	if (with_sketch)
		at += sizeof(sk_spec);
	cd.cells_off = at;
	at += (uint64) pf[ng] * csize;
	hdr.dist_off = dist.len > 0 ? at : 0;

	sift_part_buf_reserve(&out, at + dist.len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, &cd, sizeof(cd));
	sift_part_buf_append(&out, pf, sizeof(pf));
	sift_part_buf_pad8(&out);
	if (with_sketch)
		sift_part_buf_append(&out, &sk_spec, sizeof(sk_spec));
	for (int c = 0; c < 3; c++)
	{
		SiftPreaggGroupHdr gh = {.row_count = (uint64) (c + 1) * 7,.dim_null_mask = (c == 1) ? 0x0020 : 0x0000};

		for (int d = 0; d < 6; d++)
			gh.keys[d] = (gh.dim_null_mask & (1u << d)) ? 0 : (c + 1) * 10 + d;
		sift_part_buf_append(&out, &gh, sizeof(gh));
		for (int m = 0; m < 9; m++)
		{
			SiftPreaggMeasure pm = {.count_nonnull = gh.row_count,.u.i = {.sum_lo = (int64) gh.row_count * (m + 1),.min_i = m + 1,.max_i = m + 1}};

			sift_part_buf_append(&out, &pm, sizeof(pm));
		}
		if (with_sketch)
			sift_part_buf_append(&out, &sref[c], sizeof(sref[c]));
		sift_part_buf_append(&out, &dref[c], sizeof(dref[c]));
	}
	sift_part_buf_append(&out, dist.data, dist.len);
	sift_part_buf_free(&dist);
	*out_len = out.len;
	return (uint8 *) out.data;
}

static void
test_rc8_legacy_version(uint16 version)
{
	uint64		slen = 0, jlen = 0;
	uint8	   *sec = build_rc8_legacy_section(version, &slen);
	SiftPart	part = make_part(2, 16);
	SiftAuxPart aux = make_aux_part(2, 16);
	SiftPreaggPart *pp;
	SiftPreaggGran g0 = {0}, g1 = {0};
	const SiftPreaggGroupHdr *grp;
	SiftPart   *src[1] = {&part};
	SiftGranuleDesc dir[2] = {{.data_len = 100000}, {.data_len = 100000}};
	uint8	   *joined;
	const uint16 expected_upgraded = (version == SIFT_PREAGG_V2_PACKED_VERSION || version == SIFT_PREAGG_PACKED_VERSION) ? SIFT_PREAGG_PACKED_VERSION :
		((version == SIFT_PREAGG_V2_SKETCH_VERSION || version == SIFT_PREAGG_SKETCH_VERSION) ? SIFT_PREAGG_SKETCH_VERSION : SIFT_PREAGG_VERSION);

	SIFT_CHECK(sift_preagg_wire_layout_buf(sec, slen) == SIFT_PAG_WIRE_LEGACY_RC8);
	SIFT_CHECKF(sift_aux_check(&aux, SEC_PREAGG, sec, slen) == NULL,
				"RC8 legacy v%u failed check_aux: %s", version, sift_aux_check(&aux, SEC_PREAGG, sec, slen));
	active_sec = sec;
	active_len = slen;
	pp = sift_preagg_part_open(&fake_rel, &part);
	SIFT_CHECK(pp != NULL && pp->wire_layout == SIFT_PAG_WIRE_LEGACY_RC8 && pp->cube[0].ndims == 6 && pp->cube[0].nmeasures == 9);
	sift_preagg_gran_read(&fake_rel, pp, 0, 0, &g0);
	sift_preagg_gran_read(&fake_rel, pp, 0, 1, &g1);
	SIFT_CHECK(g0.ncells == 2 && g1.ncells == 1);
	grp = sift_pag_group(&pp->cube[0], g0.cells, 1);
	SIFT_CHECK(grp->row_count == 14 && grp->dim_null_mask == 0x0020 && grp->keys[5] == 0 && grp->keys[4] == 24);
	SIFT_CHECK(sift_pag_measure(&pp->cube[0], grp, 8)->u.i.sum_lo == 14 * 9);

	/* Join upgrades RC8 v2..v4 to compact v5..v7 cleanly */
	joined = sift_preagg_v2_join(&fake_rel, src, 1, dir, NULL, &jlen);
	SIFT_CHECK(joined != NULL && ((const SiftPreaggSecHdr *) joined)->version == expected_upgraded);
	SIFT_CHECK(sift_preagg_wire_layout_buf(joined, jlen) == SIFT_PAG_WIRE_COMPACT);
	SIFT_CHECKF(sift_aux_check(&aux, SEC_PREAGG, joined, jlen) == NULL,
				"upgraded RC8 v%u failed check_aux: %s", version, sift_aux_check(&aux, SEC_PREAGG, joined, jlen));
	pfree(joined);
	pfree(sec);
	pgshim_reset();
}

static void
test_compact_encoding(void)
{
	/* 1. Sentinel + variable-width keys + bins + inline singletons + I64_DELTA_C boundaries (1, 64, 65, 8192) */
	SiftPreaggCubeDesc cd = {
		.ndims = 2,
		.nmeasures = 1,
		.ndistinct = 1,
		.bin_meas = 1,
		.bin_cut = {10.0, 50.0},
		.dim_leaf = {0, 1},
		.dim_kind = {SIFT_PDIM_INT64, SIFT_PDIM_DICT32},
		.meas_leaf = {2},
		.meas_kind = {SIFT_PMEAS_INT64},
		.dist_leaf = {3},
		.max_groups_per_gran = 64,
	};
	const uint32 csize = sift_pag_cell_size(&cd);
	SiftPartBuf raw_cells = {0}, dist = {0}, packed = {0}, unpacked = {0};
	const int	sizes[] = {1, 64, 65, SIFT_PAG_DIST_PACKED_MAX};
	uint32		ncells_out = 0;

	/* Cell 0: sentinel row-count-only group (dim 1 NULL, all measures/bins/distincts empty) */
	{
		char	   *cell = palloc0(csize);
		SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) cell;

		gh->row_count = 42;
		gh->dim_null_mask = 0x02;
		gh->keys[0] = 777;
		sift_part_buf_append(&raw_cells, cell, csize);
		pfree(cell);
	}
	/* Cells 1..4: distinct sets of size 1 (inline), 64, 65, 8192 */
	for (int s = 0; s < (int) lengthof(sizes); s++)
	{
		char	   *cell = palloc0(csize);
		SiftPreaggGroupHdr *gh = (SiftPreaggGroupHdr *) cell;
		SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(&cd, gh, 0);
		SiftPreaggBins *bins = (SiftPreaggBins *) sift_pag_bins(&cd, gh);
		SiftPreaggDistRef *dr = (SiftPreaggDistRef *) sift_pag_bin_dist(&cd, gh, 0, 2);
		SiftPreaggDistinct d = {.packed = true};

		gh->row_count = (uint64) sizes[s];
		gh->keys[0] = -100 * (s + 1);
		gh->keys[1] = (int64) s;
		pm->count_nonnull = (uint64) sizes[s];
		pm->u.i.min_i = 15;
		pm->u.i.max_i = 45;
		pm->u.i.sum_lo = (int64) sizes[s] * 30;
		bins->n[2] = (uint32) sizes[s];
		for (int v = 0; v < sizes[s]; v++)
			sift_preagg_distinct_add(&d, 10000 + v, NULL, (s == 1 && v == 0) ? 2 : 1);
		*dr = sift_preagg_distinct_write(&dist, &d, NULL);
		if (sizes[s] == 1)
			SIFT_CHECK(dr->mode == SIFT_PDIST_INLINE_I64 && dr->len == 0);
		else
			SIFT_CHECK(dr->mode == SIFT_PDIST_I64_DELTA_C && dr->len > 0);
		sift_part_buf_append(&raw_cells, cell, csize);
		pfree(cell);
	}

	sift_preagg_gran_pack(&cd, raw_cells.data, 5, &packed);
	/* Compact wire bytes must be dramatically smaller than 5 * csize (5 * 264 = 1320 B) */
	SIFT_CHECKF(packed.len < raw_cells.len / 5, "compact cells should be <20%% of raw (%llu vs %llu)",
				(unsigned long long) packed.len, (unsigned long long) raw_cells.len);
	SIFT_CHECK(sift_preagg_gran_unpack_into(&cd, packed.data, packed.len, &unpacked, &ncells_out));
	SIFT_CHECK(ncells_out == 5 && unpacked.len == raw_cells.len);
	SIFT_CHECK(memcmp(unpacked.data, raw_cells.data, raw_cells.len) == 0);

	/* Verify every distinct set decodes back with exact cardinality and values */
	for (int s = 0; s < (int) lengthof(sizes); s++)
	{
		const SiftPreaggGroupHdr *gh = sift_pag_group(&cd, unpacked.data, (uint32) (s + 1));
		const SiftPreaggDistRef *dr = sift_pag_bin_dist(&cd, gh, 0, 2);
		int64	   *vals = palloc_array(int64, sizes[s]);
		uint8	   *mult = palloc_array(uint8, sizes[s]);
		const uint8 *bytes = dr->len > 0 ? (const uint8 *) dist.data + dr->off : NULL;
		uint32		n = sift_preagg_distinct_unpack(dr, bytes, vals, mult, (uint32) sizes[s]);

		SIFT_CHECK(n == (uint32) sizes[s]);
		SIFT_CHECK(vals[0] == 10000 && vals[sizes[s] - 1] == 10000 + sizes[s] - 1);
		SIFT_CHECK(mult[0] == ((s == 1) ? 2 : 1));
		pfree(vals);
		pfree(mult);
	}
	sift_part_buf_free(&raw_cells);
	sift_part_buf_free(&dist);
	sift_part_buf_free(&packed);
	sift_part_buf_free(&unpacked);
	pgshim_reset();
}

static uint32
wc_crc32c(const void *data, size_t len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

static void
wc_put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n, bool is_signed)
{
	SiftPartBuf tmp = {0};
	uint8		codec = sift_soa_encode_u64(vals, n, is_signed, false, false, &tmp);

	sift_pag_put_u8(out, codec);
	if (codec != SIFT_SOA_CODEC_OMIT)
	{
		sift_pag_put_varint(out, tmp.len);
		sift_part_buf_append(out, tmp.data, tmp.len);
	}
	sift_part_buf_free(&tmp);
}

/* Build a legacy PAG2 v8 SoA slice with old AoS float MEAS (no FLOAT_SOA) and old row FACT (CODEC_RAW). */
static void
build_legacy_v8_soa_slice(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
						  bool all_singleton, SiftPartBuf *out)
{
	SiftPartBuf rows_b = {0};
	SiftPartBuf dim_b = {0};
	SiftPartBuf meas_b = {0};
	SiftPartBuf bins_b = {0};
	SiftPartBuf fact_b = {0};
	SiftPartBuf blk = {0};
	SiftPartBuf dir = {0};
	uint64	   *rows = palloc_array(uint64, n);
	uint64	   *dims = palloc_array(uint64, n);
	uint64	   *cnts = palloc_array(uint64, n);
	uint64	   *flgs = palloc_array(uint64, n);
	uint8	   *pres = palloc0_array(uint8, n);
	uint8		rows_c,
				dim_c;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
		const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, 0);

		rows[i] = grp->row_count;
		dims[i] = (uint64) grp->keys[0];
		cnts[i] = pm->count_nonnull;
		flgs[i] = pm->flags;
		if (pm->count_nonnull > 0 || (pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN)))
			pres[i] = 1;
	}
	rows_c = sift_soa_encode_u64(rows, n, false, false, false, &rows_b);
	dim_c = sift_soa_encode_u64(dims, n, true, false, false, &dim_b);

	/* Legacy float MEAS stream (no SIFT_SOA_MEAS_FLOAT_SOA) */
	{
		uint64	   *spv = palloc_array(uint64, n);
		bool		any_sp = false;
		uint8		mflags;

		for (uint32 i = 0; i < n; i++)
		{
			spv[i] = sift_pag_measure(cd, sift_pag_group(cd, cells, i), 0)->special;
			if (spv[i] != 0)
				any_sp = true;
		}
		mflags = SIFT_SOA_MEAS_IS_FLOAT | (all_singleton ? SIFT_SOA_MEAS_SINGLETON : 0) |
			(any_sp ? SIFT_SOA_MEAS_HAS_SPECIAL : 0);

		sift_pag_put_u8(&meas_b, mflags);
		wc_put_sub_vec(&meas_b, cnts, n, false);
		wc_put_sub_vec(&meas_b, flgs, n, false);
		if (any_sp)
			wc_put_sub_vec(&meas_b, spv, n, false);
		pfree(spv);
		sift_soa_put_bitmap(pres, n, &meas_b);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, sift_pag_group(cd, cells, i), 0);

			if (!pres[i])
				continue;
			if (all_singleton)
				sift_part_buf_append(&meas_b, &pm->u.f.sum_hi, sizeof(double));
			else
				sift_part_buf_append(&meas_b, &pm->u.f, sizeof(pm->u.f));
		}
	}

	/* Legacy BINS stream */
	if (cd->bin_meas != 0)
	{
		uint8	   *bp = palloc0_array(uint8, n);
		uint32		np = 0;

		for (uint32 i = 0; i < n; i++)
			if (sift_pag_bins_nonzero(sift_pag_bins(cd, sift_pag_group(cd, cells, i))))
			{
				bp[i] = 1;
				np++;
			}
		if (np > 0)
		{
			uint64	   *bv = palloc_array(uint64, np);

			sift_soa_put_bitmap(bp, n, &bins_b);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				for (uint32 i = 0; i < n; i++)
					if (bp[i])
						bv[p++] = sift_pag_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				wc_put_sub_vec(&bins_b, bv, np, false);
			}
			pfree(bv);
		}
		pfree(bp);
	}

	/* Legacy row-oriented FACT stream (SIFT_SOA_CODEC_RAW) */
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		uint8	   *fp = palloc0_array(uint8, n);

		for (uint32 i = 0; i < n; i++)
			fp[i] = 1;
		sift_soa_put_bitmap(fp, n, &fact_b);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			uint32		fmmask = 0;
			uint8		emask = 0;
			uint8		fflags = sift_pag_fact_flags(cd, grp, &fmmask, &emask);

			sift_pag_pack_fact_body(cd, grp, fflags, fmmask, emask, &fact_b);
		}
		pfree(fp);
	}

	/* Assemble 1-block SIFT_SOA_SLICE_BLOCKS */
	{
		uint32		nent = 3u + (bins_b.len > 0 ? 1u : 0u) + (fact_b.len > 0 ? 1u : 0u);
		uint32		crc;

		sift_pag_put_varint(&blk, nent);
		sift_pag_put_u8(&blk, SIFT_SOA_STR_ROWS);
		sift_pag_put_u8(&blk, rows_c);
		sift_pag_put_varint(&blk, rows_b.len);
		crc = wc_crc32c(rows_b.data, rows_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		sift_pag_put_u8(&blk, (uint8) SIFT_SOA_STR_DIM(0));
		sift_pag_put_u8(&blk, dim_c);
		sift_pag_put_varint(&blk, dim_b.len);
		crc = wc_crc32c(dim_b.data, dim_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		sift_pag_put_u8(&blk, (uint8) SIFT_SOA_STR_MEAS(0));
		sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
		sift_pag_put_varint(&blk, meas_b.len);
		crc = wc_crc32c(meas_b.data, meas_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		if (bins_b.len > 0)
		{
			sift_pag_put_u8(&blk, SIFT_SOA_STR_BINS);
			sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
			sift_pag_put_varint(&blk, bins_b.len);
			crc = wc_crc32c(bins_b.data, bins_b.len);
			sift_part_buf_append(&blk, &crc, sizeof(uint32));
		}
		if (fact_b.len > 0)
		{
			sift_pag_put_u8(&blk, SIFT_SOA_STR_FACT);
			sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
			sift_pag_put_varint(&blk, fact_b.len);
			crc = wc_crc32c(fact_b.data, fact_b.len);
			sift_part_buf_append(&blk, &crc, sizeof(uint32));
		}
		sift_part_buf_append(&blk, rows_b.data, rows_b.len);
		sift_part_buf_append(&blk, dim_b.data, dim_b.len);
		sift_part_buf_append(&blk, meas_b.data, meas_b.len);
		if (bins_b.len > 0)
			sift_part_buf_append(&blk, bins_b.data, bins_b.len);
		if (fact_b.len > 0)
			sift_part_buf_append(&blk, fact_b.data, fact_b.len);
	}

	sift_pag_put_varint(&dir, n);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, blk.len);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, sift_zigzag(0));
	sift_pag_put_varint(&dir, n - 1);

	sift_pag_put_u8(out, SIFT_SOA_SLICE_BLOCKS);
	sift_pag_put_varint(out, 1);
	sift_pag_put_varint(out, n);
	sift_pag_put_varint(out, dir.len);
	sift_part_buf_append(out, dir.data, dir.len);
	sift_part_buf_append(out, blk.data, blk.len);

	sift_part_buf_free(&rows_b);
	sift_part_buf_free(&dim_b);
	sift_part_buf_free(&meas_b);
	sift_part_buf_free(&bins_b);
	sift_part_buf_free(&fact_b);
	sift_part_buf_free(&blk);
	sift_part_buf_free(&dir);
	pfree(rows);
	pfree(dims);
	pfree(cnts);
	pfree(flgs);
	pfree(pres);
}

static void
test_soa_v8_float_fact_compat(void)
{
	SiftPreaggCubeDesc cd;
	const uint32 n = 128;
	uint32		csize;
	SiftPartBuf raw = {0};
	SiftPartBuf legacy_wire = {0};
	SiftPartBuf new_wire = {0};
	SiftPartBuf decoded = {0};
	uint32		ncells = 0;
	const uint64 h0 = sift_pag_enum_hash("alpha", 5);
	const uint64 h1 = sift_pag_enum_hash("beta", 4);
	const uint64 h2 = sift_pag_enum_hash("gamma", 5);

	memset(&cd, 0, sizeof(cd));
	cd.ndims = 1;
	cd.dim_kind[0] = SIFT_PDIM_INT64;
	cd.nmeasures = 1;
	cd.meas_kind[0] = SIFT_PMEAS_F8;
	cd.bin_meas = 1;
	cd.bin_cut[0] = 6.0;
	cd.bin_cut[1] = 8.0;
	cd.flags = SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN;
	csize = sift_pag_cell_size(&cd);

	/* 1. Populate 128 cells covering singletons, multi-row, +0.0, -0.0, NaN, +/-Inf, non-zero sum_lo, fact==elem & fact!=elem */
	sift_part_buf_reserve(&raw, (uint64) n * csize);
	memset(raw.data, 0, (size_t) n * csize);
	raw.len = (uint64) n * csize;
	for (uint32 i = 0; i < n; i++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (raw.data + (uint64) i * csize);
		SiftPreaggMeasure *em = (SiftPreaggMeasure *) sift_pag_measure(&cd, grp, 0);
		SiftPreaggBins *eb = (SiftPreaggBins *) sift_pag_bins(&cd, grp);
		SiftPreaggMeasure *fm = (SiftPreaggMeasure *) sift_pag_fact_meas(&cd, grp, 0);
		SiftPreaggBins *fb = (SiftPreaggBins *) sift_pag_fact_bins(&cd, grp);
		SiftPreaggElemEnum *ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(&cd, grp);
		uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(&cd, grp);

		grp->keys[0] = (int64) i;
		em->flags = SIFT_PM_IS_FLOAT;
		fm->flags = SIFT_PM_IS_FLOAT;

		if (i == 0)
		{
			/* NULL measure cell */
			grp->row_count = 1;
		}
		else if (i == 1)
		{
			/* -0.0 singleton */
			grp->row_count = 1;
			em->count_nonnull = 1;
			em->flags |= SIFT_PM_HAS_NONNAN | SIFT_PM_SUM_NEG_ZERO;
			em->special = 1;
			em->u.f.sum_hi = -0.0;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = -0.0;
			em->u.f.max_f = -0.0;
		}
		else if (i == 2)
		{
			/* NaN with payload + non-zero sum_lo */
			double		nanv = nan("42");

			grp->row_count = 2;
			em->count_nonnull = 2;
			em->flags |= SIFT_PM_HAS_NAN | SIFT_PM_HAS_NONNAN;
			em->special = 1;
			em->u.f.sum_hi = nanv;
			em->u.f.sum_lo = nanv;
			em->u.f.min_f = 3.0;
			em->u.f.max_f = nanv;
		}
		else if (i == 3)
		{
			/* +Inf / -Inf */
			grp->row_count = 2;
			em->count_nonnull = 2;
			em->flags |= SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN;
			em->special = 2;
			em->u.f.sum_hi = INFINITY;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = -INFINITY;
			em->u.f.max_f = INFINITY;
		}
		else if (i % 16 == 4)
		{
			/* Multi-row with non-zero Kahan sum_lo */
			grp->row_count = 3;
			em->count_nonnull = 3;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = 0.6000000000000001;
			em->u.f.sum_lo = -2.7755575615628914e-17;
			em->u.f.min_f = 0.1;
			em->u.f.max_f = 0.3;
		}
		else if (i % 4 == 0)
		{
			/* Uniform multi-row (min == max, sum_lo == 0) */
			double		v = (double) (5 + (i % 6));

			grp->row_count = 3;
			em->count_nonnull = 3;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = v * 3.0;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = v;
			em->u.f.max_f = v;
		}
		else
		{
			/* Singleton exact integer */
			double		v = (i % 10 == 0) ? 0.0 : (double) (4 + (i % 7));

			grp->row_count = 1;
			em->count_nonnull = 1;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = v;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = v;
			em->u.f.max_f = v;
		}
		eb->n[i % SIFT_PAG_NBINS] = (uint32) grp->row_count;

		/* Mostly fact == elem, with some fact != elem cells */
		if (i % 19 == 5)
		{
			*(uint64 *) sift_pag_fact_count(&cd, grp) = 1;
			fm->count_nonnull = 1;
			fm->flags = SIFT_PM_IS_FLOAT | SIFT_PM_HAS_NONNAN;
			fm->u.f.sum_hi = 6.5;
			fm->u.f.sum_lo = 0.0;
			fm->u.f.min_f = 6.5;
			fm->u.f.max_f = 6.5;
			fb->n[2] = 1;
		}
		else
		{
			*(uint64 *) sift_pag_fact_count(&cd, grp) = grp->row_count;
			*fm = *em;
			*fb = *eb;
		}
		ee->hash[0] = (i % 3 == 0) ? h0 : ((i % 3 == 1) ? h1 : h2);
		ee->cnt[0] = (uint32) grp->row_count;
		nn[0] = (i == 0) ? 0u : ee->cnt[0];
		if (i % 5 == 0)
		{
			ee->hash[1] = h1;
			ee->cnt[1] = 2;
			nn[1] = 2;
		}
	}

	/* 2. Old-layout PAG2 v8 compatibility: decode legacy AoS float MEAS + CODEC_RAW FACT */
	build_legacy_v8_soa_slice(&cd, raw.data, n, false, &legacy_wire);
	SIFT_CHECK(sift_preagg_soa_gran_unpack_into(&cd, legacy_wire.data, legacy_wire.len, &decoded, &ncells));
	SIFT_CHECK(ncells == n);
	SIFT_CHECK(memcmp(decoded.data, raw.data, (size_t) n * csize) == 0);

	/* 3. New columnar PAG2 v8 layout: exact bit-for-bit round-trip */
	sift_preagg_soa_gran_pack(&cd, raw.data, n, &new_wire);
	SIFT_CHECK(new_wire.len < legacy_wire.len / 2u);
	decoded.len = 0;
	ncells = 0;
	SIFT_CHECK(sift_preagg_soa_gran_unpack_into(&cd, new_wire.data, new_wire.len, &decoded, &ncells));
	SIFT_CHECK(ncells == n);
	SIFT_CHECK(memcmp(decoded.data, raw.data, (size_t) n * csize) == 0);

	/* 4. Projected decode requesting ONLY fact (meas_mask=0, need_bins=false) must resolve aliased elem streams */
	{
		SiftPreaggReadSpec spec;
		void	   *proj_cells = NULL;
		uint32		pnc = 0;

		memset(&spec, 0, sizeof(spec));
		spec.dim_mask = 1u;
		spec.need_fact = true;
		SIFT_CHECK(sift_preagg_soa_gran_unpack_projected(&cd, new_wire.data, new_wire.len, &spec,
														 &proj_cells, NULL, &pnc, NULL));
		SIFT_CHECK(pnc == n && proj_cells != NULL);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *exp = sift_pag_group(&cd, raw.data, i);
			const SiftPreaggGroupHdr *got = sift_pag_group(&cd, proj_cells, i);

			SIFT_CHECK(*sift_pag_fact_count(&cd, got) == *sift_pag_fact_count(&cd, exp));
			SIFT_CHECK(memcmp(sift_pag_fact_meas(&cd, got, 0), sift_pag_fact_meas(&cd, exp, 0), sizeof(SiftPreaggMeasure)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_bins(&cd, got), sift_pag_fact_bins(&cd, exp), sizeof(SiftPreaggBins)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum(&cd, got), sift_pag_fact_enum(&cd, exp), sizeof(SiftPreaggElemEnum)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum_nn(&cd, got), sift_pag_fact_enum_nn(&cd, exp), SIFT_PAG_ENUM_SLOTS * sizeof(uint32)) == 0);
		}
		pfree(proj_cells);
	}

	/* 5. Truncated new_wire must fail cleanly without crashing or leaking */
	for (uint64 cut = 1; cut < new_wire.len; cut += Max((uint64) 1, new_wire.len / 23u))
	{
		decoded.len = 0;
		ncells = 0;
		SIFT_CHECK(!sift_preagg_soa_gran_unpack_into(&cd, new_wire.data, cut, &decoded, &ncells));
	}

	sift_part_buf_free(&raw);
	sift_part_buf_free(&legacy_wire);
	sift_part_buf_free(&new_wire);
	sift_part_buf_free(&decoded);
	pgshim_reset();
}

int
main(int argc, char **argv)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	pgshim_keep();
	strlcpy(fake_class.relname.data, "wire_compat_idx", NAMEDATALEN);
	if (argc == 3 && strcmp(argv[1], "--gen-fixtures") == 0)
	{
		for (size_t i = 0; i < lengthof(archived_fixtures); i++)
		{
			const FixtureSpec *fs = &archived_fixtures[i];
			uint64		len = 0;
			uint8	   *buf = build_dual_fixture(fs->rc8, fs->version, fs->ncubes, fs->with_sketch, fs->with_packed, fs->with_rollup, &len);
			char		path[256];
			FILE	   *fp;

			snprintf(path, sizeof(path), "%s/%s", argv[2], fs->name);
			fp = fopen(path, "wb");
			SIFT_CHECK(fp != NULL);
			SIFT_CHECK(fwrite(buf, 1, len, fp) == len);
			fclose(fp);
			pfree(buf);
		}
		return 0;
	}
	test_legacy_version(SIFT_PREAGG_V2_VERSION);
	test_legacy_version(SIFT_PREAGG_V2_SKETCH_VERSION);
	test_legacy_version(SIFT_PREAGG_V2_PACKED_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_V2_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_V2_SKETCH_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_V2_PACKED_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_SKETCH_VERSION);
	test_rc8_legacy_version(SIFT_PREAGG_PACKED_VERSION);
	for (size_t i = 0; i < lengthof(archived_fixtures); i++)
		verify_archived_fixture(&archived_fixtures[i]);
	test_negative_guards();
	test_compact_encoding();
	test_soa_v8_float_fact_compat();
	printf("preagg wire_compat: wire 2/3/4 RC1-RC7 & RC8 fixtures, stride discriminator, compact cells, v8 SoA float/fact compat, check_aux, join upgrade to wire 5..7, negative guards\n");
	return sift_check_summary();
}
