/*
 * test/unit/col/f2/preagg/wire_compat.c - PAG2 wire compatibility between legacy v2..v4
 * (88 B SiftPreaggCubeDescV2 + 48 B SiftPreaggGroupHdrV2) and widened v5..v7
 * (152 B SiftPreaggCubeDesc + 144 B SiftPreaggGroupHdr).
 */
#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/check_aux.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2.h"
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
	const bool	with_sketch = (version == SIFT_PREAGG_V2_SKETCH_VERSION);
	const bool	with_packed = (version == SIFT_PREAGG_V2_PACKED_VERSION);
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
			/* Packed I64_DELTA distinct list with 70 ascending values (> SIFT_PAG_DIST_LIST_MAX) */
			SiftPreaggDistinct d = {.packed = true};

			for (int64 v = 1000; v < 1070; v++)
				sift_preagg_distinct_add(&d, v, NULL, 1);
			dref[c] = sift_preagg_distinct_write(&dist, &d, NULL);
			SIFT_CHECK((dref[c].mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_I64_DELTA);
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
	const bool	with_sketch = (version == SIFT_PREAGG_V2_SKETCH_VERSION);
	const bool	with_packed = (version == SIFT_PREAGG_V2_PACKED_VERSION);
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

	/* Unsupported versions 1 and 8 must be rejected */
	((SiftPreaggSecHdr *) sec)->version = 1;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));
	((SiftPreaggSecHdr *) sec)->version = 8;
	SIFT_CHECK(sift_aux_check(&aux, SEC_PREAGG, sec, slen) != NULL);
	SIFT_CHECK(!pgshim_try(open_it, &oa));

	pfree(sec);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	pgshim_keep();
	strlcpy(fake_class.relname.data, "wire_compat_idx", NAMEDATALEN);
	test_legacy_version(SIFT_PREAGG_V2_VERSION);
	test_legacy_version(SIFT_PREAGG_V2_SKETCH_VERSION);
	test_legacy_version(SIFT_PREAGG_V2_PACKED_VERSION);
	test_negative_guards();
	printf("preagg wire_compat: wire 2/3/4 legacy decode, check_aux, join upgrade to wire 5/6/7, negative guards\n");
	return sift_check_summary();
}
