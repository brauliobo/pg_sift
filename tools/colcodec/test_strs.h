/*
 * test_strs.h - the string chunk tests of test.c.
 * Included once, by test.c, where the text stood.
 */
#ifndef SIFT_COLCODEC_TEST_STRS_H
#define SIFT_COLCODEC_TEST_STRS_H

static void
test_strs(SiftRng *r, int scale)
{
	for (int it = 0; it < 40 * scale; it++)
	{
		uint32		n = it % 5 == 0 ? it / 5 : sift_rng_below(r, 3000);
		uint32	   *off = xalloc(4 * (n + 1));
		char	   *bytes = xalloc(n * 40 + 16);
		StringInfoData s;
		SiftCcPolicy pol;
		uint32	   *o2;
		char	   *b2;
		uint8	   *blob;
		uint32		tot = 0;

		sift_cc_policy_parse(policies[it % NPOL], &pol);
		off[0] = 0;
		for (uint32 i = 0; i < n; i++)
		{
			uint32		len = sift_rng_below(r, 4) ? sift_rng_below(r, 12) : sift_rng_below(r, 40);

			for (uint32 j = 0; j < len; j++)
				bytes[tot + j] = "abcdefgh"[sift_rng_below(r, it % 2 ? 3 : 8)];
			off[i + 1] = tot += len;
		}
		initStringInfo(&s);
		sift_cc_encode_strs(&s, off, bytes, n, &pol, NULL);
		blob = xalloc(s.len);
		memcpy(blob, s.data, s.len);
		sift_cc_decode_strs(CurrentMemoryContext, blob, s.len, n, 0, 0, &o2, &b2);
		CHECK(!memcmp(o2, off, 4 * (n + 1)) && !memcmp(b2, bytes, tot), "strs: round trip n=%u policy %s", n, policies[it % NPOL]);
		free(off), free(bytes), free(blob);
	}
}

#endif
