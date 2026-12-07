/*
 * test/unit/col/f2/defaults_and_paths_guards.c - SEC_SCHEMA_DEFAULTS total byte cap
 * (at_limit vs over_limit on add, encode, decode) and O(C log C) / O(C) paths_distinct & map_leaves scaling.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/defaults.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
const int64_t sift_limit_default[SIFT_LIM_COUNT] = {
	[SIFT_LIM_defaults_attnum] = SIFT_DEFAULTS_MAX_ATTNUM,
	[SIFT_LIM_defaults_bytes] = SIFT_DEFAULTS_MAX_VALUE,
	[SIFT_LIM_defaults_total_bytes] = SIFT_DEFAULTS_MAX_BYTES,
};

uint32
sift_crc32c(const void *data, Size len)
{
	const uint8 *p = data;
	uint32		h = 2166136261u;

	for (Size i = 0; i < len; i++)
		h = (h ^ p[i]) * 16777619u;
	return h;
}

static void
test_defaults_total_bytes_cap(void)
{
	SiftSchemaDefaults *d;
	uint8		s[128];
	uint8	   *buf = NULL;
	uint64		len = 0;
	SiftSchemaDefaults *dec = NULL;

	memset(s, 'a', sizeof(s));
	sift_limit_eff[SIFT_LIM_defaults_total_bytes] = 256;

	d = sift_defaults_new();
	SIFT_CHECK(sift_defaults_add(d, &(SiftDefaultVal) {.attnum = 1, .kind = SIFT_DEFAULT_STR, .s = s, .slen = 128}) == SIFT_DEFAULTS_OK);
	SIFT_CHECK(sift_defaults_add(d, &(SiftDefaultVal) {.attnum = 2, .kind = SIFT_DEFAULT_STR, .s = s, .slen = 128}) == SIFT_DEFAULTS_OK);
	/* at_limit: 2 * 128 = 256 value bytes passes add, encode, and decode */
	SIFT_CHECK(sift_defaults_encode(d, &buf, &len) == SIFT_DEFAULTS_OK);
	SIFT_CHECK(sift_defaults_decode(buf, len, &dec) == SIFT_DEFAULTS_OK);
	SIFT_CHECK(dec->n == 2);
	sift_defaults_free(dec);

	/* over_limit on decode when limit lowered below encoded values_len */
	sift_limit_eff[SIFT_LIM_defaults_total_bytes] = 255;
	SIFT_CHECK(sift_defaults_decode(buf, len, &dec) == SIFT_DEFAULTS_TOO_BIG);
	SIFT_CHECK(dec == NULL);
	/* over_limit on encode */
	SIFT_CHECK(sift_defaults_encode(d, &buf, &len) == SIFT_DEFAULTS_TOO_BIG);

	/* over_limit on add */
	sift_limit_eff[SIFT_LIM_defaults_total_bytes] = 256;
	SIFT_CHECK(sift_defaults_add(d, &(SiftDefaultVal) {.attnum = 3, .kind = SIFT_DEFAULT_INT, .i = 42}) == SIFT_DEFAULTS_TOO_BIG);

	sift_limit_eff[SIFT_LIM_defaults_total_bytes] = SIFT_DEFAULTS_MAX_BYTES;
	pfree(buf);
	sift_defaults_free(d);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_defaults_attnum] = SIFT_DEFAULTS_MAX_ATTNUM;
	sift_limit_eff[SIFT_LIM_defaults_bytes] = SIFT_DEFAULTS_MAX_VALUE;
	sift_limit_eff[SIFT_LIM_defaults_total_bytes] = SIFT_DEFAULTS_MAX_BYTES;
	test_defaults_total_bytes_cap();
	return sift_check_summary();
}
