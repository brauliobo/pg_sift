/*
 * test/unit/col/f2/tid_point_ceilings.c - ceilings of SEC_TID_HASH (v3 32-bit granule_id past 65,536 granules with read compatibility with wire versions 1 and 2) and SEC_POINT (19-bit granule guard at 524,289 granules and 1 GiB StringInfo cap on 16 GiB parts).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/f2/point_dir.h"
#include "col/f2/tid/hash.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static FormData_pg_class rel_form = {.relkind = RELKIND_INDEX};
static RelationData fake_rel = {.rd_rel = &rel_form};

static const char *mock_sec_data;
static uint64 mock_sec_len;
static uint16 mock_sec_tag;
static const uint64 *mock_tids;
static const int *mock_gstart;

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	static SiftSecDirEntry se;

	if (tag != mock_sec_tag)
		return NULL;
	se = (SiftSecDirEntry) {.tag = tag, .len = mock_sec_len};
	return &se;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	SIFT_CHECKF(off + len <= mock_sec_len, "section read OOB: %llu + %llu > %llu",
				(unsigned long long) off, (unsigned long long) len, (unsigned long long) mock_sec_len);
	memcpy(dst, mock_sec_data + off, len);
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	uint16		n = dir[g].nrows;
	uint64	   *out = palloc(Max(n, 1) * sizeof(uint64));

	for (uint16 r = 0; r < n; r++)
		out[r] = mock_tids[mock_gstart[g] + r];
	return out;
}

const char *
sift_index_ident(Relation index)
{
	return "items_idx";
}

void
appendStringInfoSpaces(StringInfo str, int count)
{
	enlargeStringInfo(str, count);
	memset(str->data + str->len, ' ', count);
	str->len += count;
	str->data[str->len] = '\0';
}

static void
probe_match_cb(void *arg, uint32 granule, uint16 row)
{
	uint32	   *got = arg;

	got[0] = granule;
	got[1] = row;
}

static void
run_tid_hash_v3(void *arg)
{
	const int	ng = 70000;
	const int	nrows = ng;
	uint64	   *tids = malloc((size_t) nrows * sizeof(uint64));
	int		   *gstart = malloc((size_t) (ng + 1) * sizeof(int));
	SiftGranuleDesc *dir = malloc((size_t) ng * sizeof(SiftGranuleDesc));
	uint16		sort_cols[1] = {0};
	SiftPartColIdentity col_ids[1] = {{.attnum = 1}};
	SiftRows	rows = {.nrows = nrows, .ncols = 1, .nsort = 1, .sort_cols = sort_cols, .ncol_ids = 1, .col_ids = col_ids, .tid = tids};
	uint64		len = 0;
	char	   *sec;
	const SiftTidHashHdr *hdr;
	SiftPart	part = {.hdr = {.nrows = nrows, .ngranules = ng}};
	uint32		probes[] = {0, 65535, 65536, 69999};

	for (int g = 0; g < ng; g++)
	{
		gstart[g] = g;
		tids[g] = ((uint64) (g + 1) << 16) | (uint64) (1 + (g % 200));
		dir[g] = (SiftGranuleDesc) {.row_base = (uint32) g, .nrows = 1};
	}
	gstart[ng] = nrows;

	mock_sec_tag = SEC_TID_HASH;
	mock_tids = tids;
	mock_gstart = gstart;
	sec = sift_tid_hash_build(&rows, 1, gstart, ng, true, &len);
	SIFT_CHECKF(sec != NULL, "sift_tid_hash_build returned NULL for ng=%d", ng);
	if (sec != NULL)
	{
		hdr = (const SiftTidHashHdr *) sec;
		SIFT_CHECKF(hdr->version == SIFT_TID_HASH_VER_V3, "expected V3 for ng=%d, got %u", ng, hdr->version);
		SIFT_CHECKF((hdr->flags & SIFT_TID_HASH_FLAG_RPACK) != 0, "expected rpack flag");
		mock_sec_data = sec;
		mock_sec_len = len;
		sift_tid_hash_check(&fake_rel, &part, nrows);
		for (int i = 0; i < lengthof(probes); i++)
		{
			uint32		want_g = probes[i];
			SiftTidHashHit *hits = NULL;
			int			nh = sift_tid_hash_find(&fake_rel, &part, nrows, tids[want_g], NULL, &hits);
			bool		found = false;
			SiftTidHashProbe pr = {0};
			uint32		matched[2] = {UINT32_MAX, UINT32_MAX};

			for (int k = 0; k < nh; k++)
				if (hits[k].granule_id == want_g && hits[k].row_idx == want_g)
					found = true;
			SIFT_CHECKF(found, "sift_tid_hash_find missed granule %u", want_g);
			pfree(hits);
			sift_tid_hash_probe(&fake_rel, &part, dir, nrows, tids[want_g], &pr, probe_match_cb, matched);
			SIFT_CHECKF(matched[0] == want_g && matched[1] == 0, "probe granule %u got (%u, %u)", want_g, matched[0], matched[1]);
			if (pr.tids != NULL)
				pfree(pr.tids);
		}
		pfree(sec);
	}

	/* Also verify V2 is still written for ng == 65536 and V1 read compat works */
	{
		const int	ng2 = 65536;
		SiftRows	rows2 = {.nrows = ng2, .ncols = 1, .nsort = 1, .sort_cols = sort_cols, .ncol_ids = 1, .col_ids = col_ids, .tid = tids};
		SiftPart	part2 = {.hdr = {.nrows = ng2, .ngranules = ng2}};

		sec = sift_tid_hash_build(&rows2, 1, gstart, ng2, false, &len);
		SIFT_CHECKF(sec != NULL && ((const SiftTidHashHdr *) sec)->version == SIFT_TID_HASH_VER_V2, "expected V2 for ng=65536");
		mock_sec_data = sec;
		mock_sec_len = len;
		sift_tid_hash_check(&fake_rel, &part2, ng2);
		pfree(sec);
	}
	{
		SiftTidHashHdr h1 = {.magic = SIFT_TID_HASH_MAGIC, .version = 1, .log2_buckets = 1, .nrows = 2};
		uint32		starts[3] = {0, 0, 2};
		uint32		entries[2];
		uint32		b0 = sift_tid_hash_bucket(tids[0], 1),
					b1 = sift_tid_hash_bucket(tids[1], 1);
		char		blob[sizeof(h1) + sizeof(starts) + sizeof(entries)];
		SiftPart	part1 = {.hdr = {.nrows = 2, .ngranules = 2}};
		SiftTidHashHit *hits = NULL;
		int			p = 0;

		if (b0 == 0)
			entries[p++] = (0U << SIFT_TID_HASH_ROW_BITS) | 0;
		if (b1 == 0)
			entries[p++] = (1U << SIFT_TID_HASH_ROW_BITS) | 0;
		starts[1] = (uint32) p;
		if (b0 == 1)
			entries[p++] = (0U << SIFT_TID_HASH_ROW_BITS) | 0;
		if (b1 == 1)
			entries[p++] = (1U << SIFT_TID_HASH_ROW_BITS) | 0;
		memcpy(blob, &h1, sizeof(h1));
		memcpy(blob + sizeof(h1), starts, sizeof(starts));
		memcpy(blob + sizeof(h1) + sizeof(starts), entries, sizeof(entries));
		mock_sec_data = blob;
		mock_sec_len = sizeof(blob);
		sift_tid_hash_check(&fake_rel, &part1, 2);
		SIFT_CHECK(sift_tid_hash_find(&fake_rel, &part1, 2, tids[1], NULL, &hits) >= 1);
		pfree(hits);
	}
	free(dir);
	free(gstart);
	free(tids);
}

static void
run_point_dir_ceilings(void *arg)
{
	/* 1) ng = 524289 (> 19-bit granule capacity) must be refused, not truncated to granule 0 */
	{
		const int	ng = 524289;
		const int	n = ng;
		int64	   *vals = malloc((size_t) n * sizeof(int64));
		int		   *gstart = malloc((size_t) (ng + 1) * sizeof(int));
		SiftColIn	cols[1] = {{.kind = SIFT_CELL_INT, .i = vals}};
		SiftRows	rows = {.nrows = n, .ncols = 1, .cols = cols};
		StringInfoData out;
		bool		built;

		for (int i = 0; i < n; i++)
		{
			vals[i] = (int64) i * 7919 + 13;
			gstart[i] = i;
		}
		gstart[ng] = n;
		initStringInfo(&out);
		built = sift_point_dir_build(&rows, gstart, ng, (uint64) 16 << 30, &out);
		SIFT_CHECKF(!built, "sift_point_dir_build must refuse ng=%d instead of silently truncating 19-bit granule IDs", ng);
		pfree(out.data);
		free(gstart);
		free(vals);
	}

	/* 2) ng = 524288 (exact 19-bit max) works without truncation */
	{
		const int	ng = 524288;
		const int	n = ng;
		int64	   *vals = malloc((size_t) n * sizeof(int64));
		int		   *gstart = malloc((size_t) (ng + 1) * sizeof(int));
		SiftColIn	cols[1] = {{.kind = SIFT_CELL_INT, .i = vals}};
		SiftRows	rows = {.nrows = n, .ncols = 1, .cols = cols};
		StringInfoData out;
		bool		built;
		const SiftPointHdr *hdr;
		const SiftPointCol *pc;
		const uint32 *start,
				   *ref;
		uint32		b,
					want;
		bool		found = false;

		for (int i = 0; i < n; i++)
		{
			vals[i] = (int64) i * 7919 + 13;
			gstart[i] = i;
		}
		gstart[ng] = n;
		initStringInfo(&out);
		built = sift_point_dir_build(&rows, gstart, ng, (uint64) 16 << 30, &out);
		SIFT_CHECKF(built, "sift_point_dir_build must succeed at ng=524288");
		hdr = (const SiftPointHdr *) out.data;
		pc = (const SiftPointCol *) (out.data + sizeof(*hdr));
		start = (const uint32 *) (out.data + pc->off_buckets);
		ref = (const uint32 *) (out.data + pc->off_entries);
		b = sift_point_bucket(sift_point_hash_i64(vals[ng - 1]), pc->log2_buckets);
		want = ((uint32) (ng - 1) << SIFT_POINT_ROW_BITS) | 0;
		for (uint32 e = start[b]; e < start[b + 1]; e++)
			if (ref[e] == want)
				found = true;
		SIFT_CHECKF(found, "granule %d missing from point directory", ng - 1);
		pfree(out.data);
		free(gstart);
		free(vals);
	}

	/* 3) part_bytes = 16 GiB (25% = 4 GiB) caps spent + cost <= MaxAllocSize - 1024 instead of overflowing StringInfo at 1 GiB */
	{
		const uint64 part16g = UINT64CONST(16) << 30;
		const uint64 one_key = UINT64CONST(600) << 20;

		SIFT_CHECK(sift_point_dir_fits(8, one_key, part16g, 0));
		SIFT_CHECK(!sift_point_dir_fits(8 + one_key, one_key, part16g, 0));
		SIFT_CHECK(!sift_point_dir_fits(8, (uint64) MaxAllocSize, part16g, 0));
	}
}

/* A version 3 bucket of more 12-byte entries than one allocation holds: damage, never a request past MaxAllocSize */
static void
run_tid_hash_v3_bucket_past_alloc(void *arg)
{
	const uint32 n = (uint32) (MaxAllocSize / sizeof(SiftTidHashSlotV3)) + 1;
	SiftTidHashHdr hdr = {.magic = SIFT_TID_HASH_MAGIC,.version = SIFT_TID_HASH_VER_V3,.log2_buckets = 1,.nrows = 2 * n};
	char		blob[sizeof(SiftTidHashHdr) + 3 * sizeof(uint32)];
	const uint32 span[3] = {0, n, 2 * n};
	SiftPart	part = {0};
	SiftTidHashHit *hits = NULL;

	SIFT_CHECK(n * sizeof(SiftTidHashHit) <= MaxAllocSize);
	memcpy(blob, &hdr, sizeof(hdr));
	memcpy(blob + sizeof(hdr), span, sizeof(span));
	mock_sec_tag = SEC_TID_HASH;
	mock_sec_data = blob;
	mock_sec_len = sizeof(blob);
	(void) sift_tid_hash_find(&fake_rel, &part, 2 * n, 1, &hdr, &hits);
}

int
main(void)
{
	SIFT_CHECKF(!pgshim_try(run_tid_hash_v3_bucket_past_alloc, NULL) && strstr(pgshim_errmsg, "bucket past its entries") != NULL,
				"a bucket of more 12-byte entries than an allocation holds is damage: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_tid_hash_v3, NULL), "tid_hash_v3 failed: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_point_dir_ceilings, NULL), "point_dir_ceilings failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
