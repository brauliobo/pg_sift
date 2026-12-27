#include "postgres.h"

#include <math.h>

#include "common/hashfn.h"
#include "col/codec/codec.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"
extern void kt_cpu_init(void);

enum { ROWS = 2000 };
static const char all[] = "for+delta+rle+dict+alp+scale";

typedef enum Shape
{
	CONSTANT, RAMP, NARROW, RUNS, LOWCARD, OUTLIERS, EXTREMES, SECONDS, DECIMALS, MIXED, SHAPES
} Shape;

static void
fill(Shape shape, int64 *keys)
{
	for (int i = 1; i <= ROWS; i++)
	{
		int64		key = 0;
		double		value = (i * 7919 % 100000) / 100.0;

		switch (shape)
		{
			case CONSTANT:
				key = 42;
				break;
			case RAMP:
				key = 1000 + i * 3;
				break;
			case NARROW:
				key = i * 7919 % 1000;
				break;
			case RUNS:
				key = i / 100 * 1000003 + INT64CONST(5000000000);
				break;
			case LOWCARD:
				key = i * 7919 % 5 * INT64CONST(1000000007);
				break;
			case OUTLIERS:
				key = i % 400 == 0 ? i * INT64CONST(4611686018427) : i % 100;
				break;
			case EXTREMES:
				key = i % 3 == 0 ? INT64_MIN : i % 3 == 1 ? INT64_MAX : 0;
				break;
			case SECONDS:
				key = INT64CONST(1700000000000000) + (i * 7919 % 86400) * INT64CONST(1000000);
				break;
			case DECIMALS:
				key = sift_col_f8_key(value);
				break;
			case MIXED:
				key = sift_col_f8_key(i % 50 == 0 ? NAN : i % 51 == 0 ? -INFINITY : value);
				break;
			case SHAPES: abort();
		}
		keys[i - 1] = key;
	}
}

static void
encode(StringInfo out, SiftCcKind kind, const int64 *keys, uint32 n, const uint64 *nulls, const char *spec)
{
	SiftCcPolicy policy;

	SIFT_CHECK(sift_cc_policy_for_column(spec, "value_num", &policy) == NULL);
	sift_cc_encode(out, kind, keys, n, nulls, &policy, NULL);
}

static SiftCc *
open_chunk(StringInfo out)
{
	return sift_cc_open(CurrentMemoryContext, (const uint8 *) out->data, out->len, true);
}

static void
check_decode(SiftCc *cc, const int64 *keys, uint32 n)
{
	int64		decoded[ROWS + SIFT_COL_PAD / sizeof(int64)];

	SIFT_CHECK(sift_cc_nrows(cc) == n);
	sift_cc_decode(cc, decoded);
	SIFT_CHECK(memcmp(decoded, keys, n * sizeof(*keys)) == 0);
}

static void
check_filter(SiftCc *cc, const int64 *keys, uint32 n, int64 lo, int64 hi)
{
	uint64		bits[SIFT_COL_NWORDS(ROWS)] = {0};
	uint64		want_sum = 0, want_count = 0;
	int64		sum;

	sift_cc_filter(cc, lo, hi, bits);
	for (uint32 i = 0; i < n; i++)
	{
		bool		match = keys[i] >= lo && keys[i] <= hi;

		SIFT_CHECK(((bits[i / 64] >> (i % 64)) & 1) == match);
		want_count += match;
		if (match)
			want_sum += (uint64) keys[i];
	}
	SIFT_CHECK(sift_cc_sum(cc, bits, &sum) == want_count);
	SIFT_CHECK((uint64) sum == want_sum);
}

static void
check_shapes(void)
{
	static const struct
	{
		int tag, bytes, plain;
	} expected[] = {
		{ 1, 48, 48 },		{ 4, 64, 4048 },   { 2, 2608, 4048 },  { 5, 112, 8048 },   { 9, 840, 8048 },
		{ 6, 2608, 16048 }, { 6, 616, 16048 }, { 9, 4424, 16048 }, { 7, 4432, 16048 }, { 7, 5216, 16048 },
	};
	static const char *const policies[] = {
		"auto", "none", "lz4", "lz4:9", "zstd", "zstd:19", "for", "delta", "rle", "dict", "alp", "for+lz4",
		"rle+dict", "dict+zstd", "scale", "scale+rle+dict+zstd", "for+delta+rle+dict+alp+zstd:3",
		"lz4; value_num=none", "none; value_txt=zstd; value_num=rle+dict", "for+delta+rle+dict+alp", all,
	};
	static const int64 limits[][2] = {
		{INT64_MIN, INT64_MAX}, {5, 4}, {0, 0}, {42, 42}, {100, 500}, {-1, 1}, {1500, 4500},
		{INT64CONST(5000000000), INT64CONST(5000300000)}, {0, 2000000000}, {INT64_MAX, INT64_MAX}, {INT64_MIN, INT64_MIN},
	};

	for (Shape shape = 0; shape < SHAPES; shape++)
	{
		SiftCcKind	kind = shape >= DECIMALS ? SIFT_CC_F8 : SIFT_CC_INT;
		int64		keys[ROWS + SIFT_COL_PAD / sizeof(int64)] = {0};

		fill(shape, keys);
		for (size_t p = 0; p < lengthof(policies); p++)
		{
			StringInfoData out;
			SiftCc	   *cc;
			const char *spec = policies[p];

			initStringInfo(&out);
			encode(&out, kind, keys, ROWS, NULL, spec);
			cc = open_chunk(&out);
			check_decode(cc, keys, ROWS);
			if (spec == all)
				SIFT_CHECK(sift_cc_tag(cc) == expected[shape].tag && out.len == expected[shape].bytes);
			if (strcmp(spec, "none") == 0)
				SIFT_CHECK(sift_cc_tag(cc) == (shape == CONSTANT ? 1 : 3) && out.len == expected[shape].plain);
			if (strcmp(spec, "for") == 0 && (shape == NARROW || shape == RAMP))
				SIFT_CHECK(sift_cc_tag(cc) == 2 && out.len == (shape == NARROW ? 2608 : 3376));
			if (strcmp(spec, "auto") == 0 || strcmp(spec, "for+delta+rle+dict+alp") == 0)
				for (uint32 r = 0; r < ROWS; r += 37)
					SIFT_CHECK(sift_cc_get(cc, r) == keys[r]);
			if (strcmp(spec, "auto") == 0 || strcmp(spec, "none") == 0 || strcmp(spec, "zstd") == 0 ||
				strcmp(spec, "rle+dict") == 0 || strcmp(spec, "for") == 0)
				for (size_t r = 0; r < lengthof(limits); r++)
					check_filter(cc, keys, ROWS, limits[r][0], limits[r][1]);
			if (shape == MIXED && strcmp(spec, "alp") == 0)
			{
				double		decoded[ROWS + SIFT_COL_PAD / sizeof(double)];

				sift_cc_decode_f8(cc, decoded);
				for (int r = 0; r < ROWS; r++)
				{
					double		want = sift_col_f8_from_key(keys[r]);

					SIFT_CHECK(decoded[r] == want || (isnan(decoded[r]) && isnan(want)));
				}
			}
			sift_cc_close(cc);
			pfree(out.data);
		}
	}
}

static void
check_small(void)
{
	static const struct {
		int64 keys[7], want[7];
		uint64 nulls;
		uint32 n;
		const char *policy;
	} cases[] = {
		{{0, 0, 7, 8, 0, 9, 0}, {7, 7, 7, 8, 8, 9, 9}, 0x53, 7, "auto"},
		{{0},                  {0},                   3,    2, "auto"},
		{{0, 5, 0, 9},         {5, 5, 5, 9},          5,    4, "auto"},
		{{0},                  {0},                   0,    0, "auto"},
		{{-5},                 {-5},                  0,    1, "auto"},
		{{1, 2},               {1, 2},                0,    2, "rle"},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		StringInfoData out;
		SiftCc	   *cc;

		initStringInfo(&out);
		encode(&out, SIFT_CC_INT, cases[i].keys, cases[i].n, &cases[i].nulls, cases[i].policy);
		cc = open_chunk(&out);
		check_decode(cc, cases[i].want, cases[i].n);
		if (i == 2)
			SIFT_CHECK(sift_cc_kind(cc) == SIFT_CC_INT && sift_cc_min(cc) == 5 && sift_cc_max(cc) == 9 &&
					   sift_cc_tag(cc) == 3 && out.len == 56);
		sift_cc_close(cc);
		pfree(out.data);
	}
}

static void
check_odd_widths(void)
{
	static const int widths[] = {20, 36, 44, 52};
	static const int lengths[] = {1, 2, 3, 7, 8, 9, 10, 15, 16, 17, 100, 1000};

	for (size_t w = 0; w < lengthof(widths); w++)
	{
		int			bits = widths[w], plain = 0;

		for (size_t j = 0; j < lengthof(lengths); j++)
		{
			int			n = lengths[j];
			int64		keys[1000 + SIFT_COL_PAD / sizeof(int64)] = {0};
			StringInfoData out;
			SiftCc	   *cc;

			for (int i = 0; i < n; i++)
				keys[i] = (int64) (hash_bytes_uint32_extended((i + 1) * 1000 + bits + n, 3) &
								  ((UINT64CONST(1) << bits) - 1)) - (INT64CONST(1) << (bits - 1));
			initStringInfo(&out);
			encode(&out, SIFT_CC_INT, keys, n, NULL, all);
			cc = open_chunk(&out);
			plain += sift_cc_tag(cc) == 3;
			check_decode(cc, keys, n);
			check_filter(cc, keys, n, -(INT64CONST(1) << (bits - 3)), INT64CONST(1) << (bits - 2));
			sift_cc_close(cc);
			pfree(out.data);
		}
		SIFT_CHECK(plain == 10);
	}
}

static void
check_policy(void)
{
	static const struct
	{
		const char *text, *error;
	} invalid[] = {
		{ "gzip",
		  "unknown compression: expected auto, none, lz4[:N], zstd[:N] or for, delta, rle, dict, alp joined by '+'" },
		{ "zstd:23", "zstd level must be a number between 1 and 22" },
		{ "lz4:0", "lz4 level must be a number between 1 and 12" },
		{ "lz4+zstd", "more than one general-purpose algorithm" },
		{ "none+for", "none cannot be combined with other compression settings" },
		{ "auto; auto", "more than one default compression" },
	};
	const int64 keys[] = {1, 2};
	StringInfoData a, b;
	SiftCcPolicy pol;

	for (size_t i = 0; i < lengthof(invalid); i++)
	{
		const char *err = sift_cc_policy_for_column(invalid[i].text, "value_num", &pol);

		SIFT_CHECK(err && strcmp(err, invalid[i].error) == 0);
	}
	/* an entry names its column as a list of names does: in double quotes as written ("" a quote) */
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"Mixed Case\"=none", "Mixed Case", &pol) == NULL && pol.mode == SIFT_CCM_NONE);
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"a\"\"b\" = lz4", "a\"b", &pol) == NULL && pol.alg == SIFT_CC_ALG_LZ4);
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"Mixed Case\"=none", "mixed case", &pol) == NULL && pol.mode == SIFT_CCM_AUTO);
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"a\"=none", "\"a\"", &pol) == NULL && pol.mode == SIFT_CCM_AUTO);
	SIFT_CHECK(sift_cc_policy_validate_list("auto; \"Mixed Case\"=zstd:3") == NULL);
	/* a ';' or a '=' inside the quotes of a name is the name's */
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"a;b\"=none; c=lz4", "a;b", &pol) == NULL && pol.mode == SIFT_CCM_NONE);
	SIFT_CHECK(sift_cc_policy_for_column("auto; \"a;b\"=none; c=lz4", "c", &pol) == NULL && pol.alg == SIFT_CC_ALG_LZ4);
	SIFT_CHECK(sift_cc_policy_for_column("\"a=b\" = zstd:3;none", "a=b", &pol) == NULL && pol.alg == SIFT_CC_ALG_ZSTD && pol.level == 3);
	SIFT_CHECK(sift_cc_policy_for_column("\"a=b\" = zstd:3;none", "a", &pol) == NULL && pol.mode == SIFT_CCM_NONE);
	SIFT_CHECK(sift_cc_policy_for_column("\"x\"\";=\"=lz4;;", "x\";=", &pol) == NULL && pol.alg == SIFT_CC_ALG_LZ4);
	SIFT_CHECK(sift_cc_policy_validate_list("\"a;b\"=none; \"c=d\"=zstd:3;") == NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("\"a;b=gzip\"=none") == NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("\"a;b\"=gzip") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("id:zstd") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("lz4; zstd") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("=none") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list(" = none") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("\"\"=none") != NULL);
	SIFT_CHECK(sift_cc_policy_validate_list("lz4; =none") != NULL);
	initStringInfo(&a);
	initStringInfo(&b);
	encode(&a, SIFT_CC_INT, keys, lengthof(keys), NULL, "");
	encode(&b, SIFT_CC_INT, keys, lengthof(keys), NULL, "auto");
	SIFT_CHECK(a.len == b.len && memcmp(a.data, b.data, a.len) == 0);
}

typedef struct Blob
{
	const uint8 *data;
	size_t		len;
	bool		verify;
} Blob;

static void
open_damaged(void *arg)
{
	const Blob *b = arg;

	sift_cc_close(sift_cc_open(CurrentMemoryContext, b->data, b->len, b->verify));
}

static void
check_damage(void)
{
	static const struct {
		Shape shape;
		int offset, value, len;
		bool verify, hint;
		const char *error;
	} cases[] = {
		{NARROW, 40, -1,  0,  true,  false, "invalid column chunk: check word mismatch"},
		{NARROW,  1,  9,  0,  true,  true,  "column chunk has format version 9, this build reads 1"},
		{NARROW,  0,  0,  0,  true,  false, "invalid column chunk: bad header or misaligned blob"},
		{NARROW, -1,  0, 16,  true,  false, "invalid column chunk: bad header or misaligned blob"},
		{NARROW, -1,  0, -8,  true,  false, "invalid column chunk: check word mismatch"},
		{NARROW, 24, 99,  0,  false, true,  "column chunk uses encoding 99, which this build does not know"},
		{NARROW, 25, 40,  0,  false, false, "invalid column chunk: bit width out of range"},
		{NARROW, 25,  0,  0,  false, false, "invalid column chunk: bit width out of range"},
		{RUNS,   28,  1,  0,  false, false, "invalid column chunk: delta node with fewer than two values"},
		{NARROW,  2,  7,  0,  false, false, "invalid column chunk: unknown value kind"},
		{NARROW,  4,  0,  0,  false, false, "invalid column chunk: trailing bytes after the root node"},
		{NARROW, 24,  7,  0,  false, false, "invalid column chunk: decimal node in an integer chunk"},
	};
	static const char hint[] = "Install, on every node that reads the index, the pg_sift release that wrote it "
		"(built with lz4 and zstd when a compression algorithm is missing).";

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		int64		keys[ROWS + SIFT_COL_PAD / sizeof(int64)] = {0};
		StringInfoData out;
		int			off = cases[i].offset;

		fill(cases[i].shape, keys);
		initStringInfo(&out);
		encode(&out, SIFT_CC_INT, keys, ROWS, NULL, all);
		if (off >= 0)
			out.data[off] = cases[i].value < 0 ? (uint8) out.data[off] ^ 255 : cases[i].value;
		Blob		b = {(const uint8 *) out.data, cases[i].len > 0 ? cases[i].len : out.len + cases[i].len, cases[i].verify};

		SIFT_CHECK(!pgshim_try(open_damaged, &b));
		SIFT_CHECKF(strcmp(pgshim_errmsg, cases[i].error) == 0, "case %zu: %s", i, pgshim_errmsg);
		SIFT_CHECK(strcmp(pgshim_errhint, cases[i].hint ? hint : "") == 0);
		pfree(out.data);
	}
}

static void
check_delta_wrap(void)
{
	enum { DN = 4096 };
	static const int64 cyc[3] = {INT64CONST(-6148914691236517205), 0, INT64CONST(6148914691236517205)};
	static const int64 q[][2] = {
		{INT64_MIN, INT64_MIN}, {0, 0}, {INT64_MIN, -1}, {1, INT64_MAX},
		{INT64CONST(-6148914691236517205), INT64CONST(-6148914691236517205)},
		{INT64CONST(6148914691236517205), INT64CONST(6148914691236517205)},
		{INT64_MIN, INT64_MAX},
	};
	int64	   *keys = malloc((DN + SIFT_COL_PAD / sizeof(int64)) * sizeof(int64));
	uint64		bits[SIFT_COL_NWORDS(DN)];

	for (int mode = 0; mode < 5; mode++)
	{
		uint32		n = mode == 2 ? 3072 : DN;
		StringInfoData out;
		SiftCc	   *cc;

		for (uint32 i = 0; i < n; i++)
		{
			if (mode == 0)
				keys[i] = (i & 1) ? INT64_MIN : 0;
			else if (mode <= 2)
				keys[i] = cyc[i % 3];
			else if (mode == 3)
				keys[i] = i == 0 ? 0 : (int64) ((uint64) keys[i - 1] + (uint64) INT64_MIN + (i % 2 ? 0 : UINT64CONST(0xFFFFFFFF)));
			else
				keys[i] = i == 0 ? 0 : (int64) ((uint64) keys[i - 1] + (uint64) (INT64_MAX - INT64CONST(0xFFFFFFFF)) + (i % 2 ? 0 : UINT64CONST(0xFFFFFFFF)));
		}
		initStringInfo(&out);
		encode(&out, SIFT_CC_INT, keys, n, NULL, "delta");
		cc = open_chunk(&out);
		SIFT_CHECK(sift_cc_tag(cc) == SIFT_CCN_DELTA);
		for (size_t r = 0; r < lengthof(q); r++)
		{
			memset(bits, 0, sizeof(bits));
			sift_cc_filter(cc, q[r][0], q[r][1], bits);
			for (uint32 i = 0; i < n; i++)
			{
				bool		want = keys[i] >= q[r][0] && keys[i] <= q[r][1];

				SIFT_CHECK(((bits[i / 64] >> (i % 64)) & 1) == want);
			}
		}
		sift_cc_close(cc);
		pfree(out.data);
	}
	free(keys);
}

/* A wrap node whose compressed length is near UINT32_MAX is truncated, not rounded to a length that fits */
static void
check_wrap_len_overflow(void)
{
	static const uint32 lens[] = {UINT32_MAX, UINT32_MAX - 6, UINT32_MAX - 7};

	for (size_t i = 0; i < lengthof(lens); i++)
	{
		int64		keys[ROWS + SIFT_COL_PAD / sizeof(int64)] = {0};
		StringInfoData out;
		Blob		b;

		fill(LOWCARD, keys);
		initStringInfo(&out);
		encode(&out, SIFT_CC_INT, keys, ROWS, NULL, "for+zstd");
		SIFT_CHECK((uint8) out.data[24] == SIFT_CCN_WRAP);
		memcpy(out.data + 32, &lens[i], 4);
		b = (Blob) {(const uint8 *) out.data, out.len, false};
		SIFT_CHECK(!pgshim_try(open_damaged, &b));
		SIFT_CHECKF(strcmp(pgshim_errmsg, "invalid column chunk: node is truncated") == 0, "len %u: %s", lens[i], pgshim_errmsg);
		pfree(out.data);
	}
}

int
main(void)
{
	kt_cpu_init();
	check_shapes();
	check_small();
	check_odd_widths();
	check_policy();
	check_damage();
	check_delta_wrap();
	check_wrap_len_overflow();
	return sift_check_summary();
}
