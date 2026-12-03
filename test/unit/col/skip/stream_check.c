/*
 * test/unit/col/skip/stream_check.c - ASan/UBSan unit regressions for:
 *   1. sift_stream_skip_finish() when SkipStreamCol.gcap < w->ngranules (stopped streams
 *      after w->gcap grows 64 -> 128 -> 256: INT_BITSET64 -> EXACT_SET -> NULL,
 *      auto BLOOM_SB hitting stream_cap, and text EXACT_SET -> NULL).
 *   2. sift_skip_check() catching every malformed SEC_SKIP_INDEX invariant
 *      (bad flag, nonzero off[0], non-monotonic off, empty PRESENT payload,
 *      non-empty NONE/EMPTY payload, out-of-bounds / uint32-overflow end offset,
 *      header-overlapping meta_off, and multi-chunk > 4096 granules).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "col/f2/build/stream_int.h"
#include "col/skip/skip.h"
#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = 0;
int64_t		sift_limit_eff[SIFT_LIM_COUNT];

void
ProcessInterrupts(void)
{
}

void
appendStringInfoSpaces(StringInfo s, int n)
{
	while (n-- > 0)
		appendStringInfoChar(s, ' ');
}

const char *
sift_index_ident(Relation index)
{
	return "mock_skip_idx";
}

/* Mock in-memory SEC_SKIP_INDEX section for sift_skip_open / sift_skip_check / sift_skip_probe */
typedef struct MockSkipSection
{
	const uint8 *data;
	uint64		len;
	SiftSecDirEntry entry;
} MockSkipSection;

static MockSkipSection mock_sec;
static FormData_pg_class mock_pg_class = {.relname = {"mock_skip_idx"}};
static RelationData mock_rel = {.rd_rel = &mock_pg_class};

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	if (tag == SEC_SKIP_INDEX && mock_sec.data != NULL)
		return &mock_sec.entry;
	return NULL;
}

void
sift_part_read_section_bytes(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	SIFT_CHECKF(off <= mock_sec.len && len <= mock_sec.len - off,
				"mock read out of bounds: off=%llu len=%llu sec_len=%llu",
				(unsigned long long) off, (unsigned long long) len, (unsigned long long) mock_sec.len);
	if (len > 0)
		memcpy(dst, mock_sec.data + off, (size_t) len);
}

static void
bind_mock_section(const void *data, uint64 len)
{
	mock_sec.data = (const uint8 *) data;
	mock_sec.len = len;
	mock_sec.entry = (SiftSecDirEntry) {
		.tag = SEC_SKIP_INDEX,
		.off = 0,
		.len = len
	};
}

typedef struct CheckArg
{
	Relation	rel;
	const SiftPart *part;
} CheckArg;

static void
run_skip_check_cb(void *arg)
{
	CheckArg   *a = (CheckArg *) arg;

	sift_skip_check(a->rel, a->part);
}

static bool
call_skip_check(const SiftPart *part)
{
	CheckArg	arg = {.rel = &mock_rel,.part = part};

	pgshim_sqlstate = 0;
	return pgshim_try(run_skip_check_cb, &arg);
}

static void
expect_corrupt(const SiftPart *part, const char *label)
{
	bool		ok = call_skip_check(part);

	SIFT_CHECKF(!ok && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED,
				"%s: expected ERRCODE_INDEX_CORRUPTED, got ok=%d sqlstate=%d (%s)",
				label, (int) ok, pgshim_sqlstate, pgshim_errmsg);
}

static void
test_stream_skip_gcap_oob_and_check(void)
{
	enum
	{
		NGRAN = 140,
		BLOOM_ROWS = SIFT_SKIP_FILTER_MIN_ROWS
	};
	SiftF2Rel	f = {.ncols = 3};
	SiftPartStreamWriter w = {0};
	SiftAuxBudget aux = {
		.cap = (uint64) 64 << 20,
		.rem = (uint64) 64 << 20,
		.d_total = (uint64) 256 << 20,
		.d_comp = (uint64) 256 << 20,
		.nrows = NGRAN * BLOOM_ROWS,
		.ng = NGRAN,
		.level = 2
	};
	SiftPartBuf out = {0};
	int64	   *col0_i = palloc((Size) BLOOM_ROWS * sizeof(int64));
	int64	   *col1_i = palloc((Size) BLOOM_ROWS * sizeof(int64));
	bool	   *all_null = palloc((Size) BLOOM_ROWS);
	bool	   *no_null = palloc0((Size) BLOOM_ROWS);
	const char **col2_s = palloc((Size) BLOOM_ROWS * sizeof(char *));
	uint32	   *col2_l = palloc((Size) BLOOM_ROWS * sizeof(uint32));
	char		svals[8][16];
	SiftPart	part = {0};
	const SiftSkipIndexHeader *h;
	const SiftSkipColDesc *desc;

	memset(all_null, 1, BLOOM_ROWS);
	for (int i = 0; i < 8; i++)
		snprintf(svals[i], sizeof(svals[i]), "tag_%04d", i);
	for (int r = 0; r < BLOOM_ROWS; r++)
	{
		col2_s[r] = svals[r & 7];
		col2_l[r] = (uint32) strlen(col2_s[r]);
	}

	f.spec.nsort = 0;
	w.f = &f;
	w.want_skip = true;
	w.gcap = 64;
	w.skip_tab = palloc0(SKIP_TAB_N * sizeof(uint64));
	w.skip_tab_gen = palloc0(SKIP_TAB_N * sizeof(uint32));
	w.skip_sidx = palloc((Size) f.ncols * (SIFT_SKIP_NKINDS + 1) * sizeof(int));
	memset(w.skip_sidx, 0xFF, (Size) f.ncols * (SIFT_SKIP_NKINDS + 1) * sizeof(int));

	for (uint32 g = 0; g < NGRAN; g++)
	{
		SiftColIn	gcols[3] = {{0}};

		/* Mirror stream_finish.c gcap doubling: 64 -> 128 -> 256 */
		while (g >= w.gcap)
			w.gcap *= 2;

		/* Col 0: INT_BITSET64 in g=0..63, EXACT_SET in g=64..99, all-NULL in g=100..139 */
		if (g < 64)
		{
			for (int r = 0; r < BLOOM_ROWS; r++)
				col0_i[r] = 100 + (r & 15);
			gcols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_AUTO,.i = col0_i,.isnull = no_null};
		}
		else if (g < 100)
		{
			for (int r = 0; r < BLOOM_ROWS; r++)
				col0_i[r] = (int64) (r & 7) * 1000;
			gcols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_AUTO,.i = col0_i,.isnull = no_null};
		}
		else
			gcols[0] = (SiftColIn) {.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_AUTO,.i = col0_i,.isnull = all_null};

		/* Col 1: high-cardinality auto BLOOM_SB that hits stream_cap (65536 B) well before g=64 */
		for (int r = 0; r < BLOOM_ROWS; r++)
			col1_i[r] = (int64) g * 100000 + r;
		gcols[1] = (SiftColIn) {.kind = SIFT_CELL_INT,.hint = SIFT_CHINT_AUTO,.i = col1_i,.isnull = no_null};

		/* Col 2: text EXACT_SET in g=0..30, all-NULL in g=31..139 */
		gcols[2] = (SiftColIn) {
			.kind = SIFT_CELL_STR,
			.hint = SIFT_CHINT_AUTO,
			.s = col2_s,
			.slen = col2_l,
			.isnull = g <= 30 ? no_null : all_null
		};

		sift_stream_skip_add(&w, g, gcols, BLOOM_ROWS);
		w.ngranules = g + 1;
	}

	/* Confirm stopped streams indeed lagged behind w.ngranules before finish */
	SIFT_CHECK(w.nskip_streams == 4);
	for (int i = 0; i < w.nskip_streams; i++)
		SIFT_CHECKF(w.skip_streams[i].gcap < w.ngranules,
					"stream %d (col=%u kind=%u) expected gcap(%u) < ngranules(%u)",
					i, w.skip_streams[i].col, w.skip_streams[i].kind,
					w.skip_streams[i].gcap, w.ngranules);

	/* Must grow stale SkipStreamCol arrays instead of reading past s->gcap (ASan catches OOB) */
	SIFT_CHECK(sift_stream_skip_finish(&w, &aux, &out));
	SIFT_CHECK(out.len >= sizeof(SiftSkipIndexHeader));

	h = (const SiftSkipIndexHeader *) out.data;
	desc = (const SiftSkipColDesc *) (out.data + sizeof(*h));
	SIFT_CHECK(h->magic == SIFT_SKIP_MAGIC && h->version == SIFT_SKIP_VERSION);
	SIFT_CHECK(h->ngranules == NGRAN && h->nentries == 4);

	/* Full sift_skip_check() must pass on the emitted section */
	part.hdr.part_gen = 7;
	part.hdr.ncols = (uint16) f.ncols;
	part.hdr.ngranules = NGRAN;
	bind_mock_section(out.data, out.len);
	SIFT_CHECKF(call_skip_check(&part), "valid streamed SEC_SKIP_INDEX failed sift_skip_check: %s", pgshim_errmsg);

	/* Also verify probing early and late granules on every stream does not raise corruption */
	{
		SiftSkipReader *r = sift_skip_open(&mock_rel, &part);
		SiftColDef	def0 = {.store = SIFT_COLS_INT,.parent = -1};
		SiftColValue v0 = {.v = {.i = 105}};
		SiftColPred p0 = {.col = 0,.op = SIFT_COLOP_EQ,.nvals = 1,.vals = &v0};
		SiftSkipQuery *q0;

		q0 = sift_skip_query(r, &def0, &p0, NULL, NULL);
		SIFT_CHECK(q0 != NULL);
		SIFT_CHECK(sift_skip_probe(&mock_rel, &part, r, q0, 0, true) == SIFT_SKIP_MAY_MATCH);
		SIFT_CHECK(sift_skip_probe(&mock_rel, &part, r, q0, 63, true) == SIFT_SKIP_MAY_MATCH);
		SIFT_CHECK(sift_skip_probe(&mock_rel, &part, r, q0, 64, true) == SIFT_SKIP_PRUNE);
		SIFT_CHECK(sift_skip_probe(&mock_rel, &part, r, q0, 139, true) == SIFT_SKIP_MAY_MATCH);
	}

	/* ---- Negative tests: every corruption mode must fail sift_skip_check() ---- */
	{
		uint8	   *mut = palloc((Size) out.len);
		uint32		meta_off = desc[0].meta_off;
		uint64		flags_off = (uint64) meta_off + ((uint64) NGRAN + 1) * sizeof(uint32);

		/* 1. Invalid flag value */
		memcpy(mut, out.data, (Size) out.len);
		mut[flags_off + 70] = 99;
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "invalid flag value");

		/* 2. Nonzero off[0] */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		bad = 4;

			memcpy(mut + meta_off, &bad, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "nonzero off[0]");

		/* 3. Non-monotonic offsets (off[11] < off[10]) */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		v10,
						bad;

			memcpy(&v10, mut + meta_off + 10 * 4, 4);
			bad = v10 - 4;
			memcpy(mut + meta_off + 11 * 4, &bad, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "non-monotonic offsets");

		/* 4. PRESENT granule with zero-length payload (off[1] == off[0]) */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		v0 = 0;

			mut[flags_off + 0] = SIFT_SKIP_GRAN_PRESENT;
			memcpy(mut + meta_off + 1 * 4, &v0, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "empty PRESENT payload");

		/* 5. NONE granule with non-empty payload (off[71] > off[70]) */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		v70,
						bad;

			memcpy(&v70, mut + meta_off + 70 * 4, 4);
			bad = v70 + 16;
			mut[flags_off + 70] = SIFT_SKIP_GRAN_NONE;
			memcpy(mut + meta_off + 71 * 4, &bad, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "NONE granule with payload bytes");

		/* 6. EMPTY granule with non-empty payload */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		v70,
						bad;

			memcpy(&v70, mut + meta_off + 70 * 4, 4);
			bad = v70 + 16;
			mut[flags_off + 70] = SIFT_SKIP_GRAN_EMPTY;
			memcpy(mut + meta_off + 71 * 4, &bad, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "EMPTY granule with payload bytes");

		/* 7. End offset extends past sec.len */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		past = (uint32) (out.len - desc[0].data_off + 16);

			mut[flags_off + (NGRAN - 1)] = SIFT_SKIP_GRAN_PRESENT;
			memcpy(mut + meta_off + (Size) NGRAN * 4, &past, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "end offset past sec.len");

		/* 8. Overflow-safe end offset (off[ng] = UINT32_MAX) */
		memcpy(mut, out.data, (Size) out.len);
		{
			uint32		huge = UINT32_MAX;

			mut[flags_off + (NGRAN - 1)] = SIFT_SKIP_GRAN_PRESENT;
			memcpy(mut + meta_off + (Size) NGRAN * 4, &huge, 4);
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "uint32-max end offset");

		/* 9. meta_off overlapping header/descriptors */
		memcpy(mut, out.data, (Size) out.len);
		{
			SiftSkipColDesc bad_d = desc[0];

			bad_d.meta_off = 0;
			memcpy(mut + sizeof(*h), &bad_d, sizeof(bad_d));
		}
		bind_mock_section(mut, out.len);
		expect_corrupt(&part, "meta_off overlapping header");

		pfree(mut);
	}

	for (int i = 0; i < w.nskip_streams; i++)
	{
		sift_part_buf_free(&w.skip_streams[i].data);
		pfree(w.skip_streams[i].plen);
		pfree(w.skip_streams[i].flags);
	}
	pfree(w.skip_streams);
	pfree(w.skip_sidx);
	pfree(w.skip_tab);
	pfree(w.skip_tab_gen);
	sift_part_buf_free(&out);
	pfree(col0_i);
	pfree(col1_i);
	pfree(all_null);
	pfree(no_null);
	pfree(col2_s);
	pfree(col2_l);
}

static void
test_skip_check_multichunk(void)
{
	enum
	{
		NG = 4200
	};
	SiftSkipIndexHeader h = {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.nentries = 1,.ngranules = NG};
	uint64		meta = MAXALIGN(((uint64) NG + 1) * sizeof(uint32) + NG);
	uint64		meta_off = sizeof(h) + sizeof(SiftSkipColDesc);
	uint64		data_off = meta_off + meta;
	SiftSkipColDesc d = {.col = 0,.kind = SIFT_SKIP_INT_BITSET64,.meta_off = (uint32) meta_off,.data_off = (uint32) data_off};
	uint64		total = data_off + 16;
	uint8	   *buf = palloc0((Size) total);
	uint32	   *offs = (uint32 *) (buf + meta_off);
	uint8	   *flags = buf + meta_off + ((uint64) NG + 1) * sizeof(uint32);
	SiftPart	part = {0};

	memcpy(buf, &h, sizeof(h));
	memcpy(buf + sizeof(h), &d, sizeof(d));
	memset(flags, SIFT_SKIP_GRAN_NONE, NG);
	/* Place a single PRESENT granule past the 4096 chunk boundary at g=4150 */
	flags[4150] = SIFT_SKIP_GRAN_PRESENT;
	for (uint32 g = 4151; g <= NG; g++)
		offs[g] = 16;

	part.hdr.part_gen = 9;
	part.hdr.ncols = 1;
	part.hdr.ngranules = NG;
	bind_mock_section(buf, total);
	SIFT_CHECKF(call_skip_check(&part), "valid multi-chunk SEC_SKIP_INDEX failed: %s", pgshim_errmsg);

	/* Corrupt a flag past the 4096 chunk boundary */
	flags[4151] = 77;
	expect_corrupt(&part, "invalid flag past chunk boundary");

	pfree(buf);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_skip_off_max] = SIFT_SKIP_MAX_OFF;
	test_stream_skip_gcap_oob_and_check();
	test_skip_check_multichunk();
	return sift_check_summary();
}
