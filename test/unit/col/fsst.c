/*
 * test/unit/col/fsst.c - col/fsst.c codes a string by the greedy longest match: on symbol tables read from disk that overlap (symbols of 1 to 8 bytes over a small alphabet, duplicates,
 * NUL bytes, all 255 of them) sift_fsst_encode and sift_fsst_encode_safe_prefix write the bytes of a reference coder that tries every symbol, and a trained table decodes what it codes.
 */
#include "postgres.h"

#include "col/col.h"
#include "test/common/testrng.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

enum { ROUNDS = 400, STRS = 200, MAXLEN = 40 };

static const uint8 alphabet[] = {'a', 'b', 'c', 0, 0xFF};

static uint8
draw(SiftRng *r)
{
	return alphabet[sift_rng_below(r, sizeof(alphabet))];
}

/* The code of the longest symbol that the n bytes at s start with (the lowest code of the same length), else the escape */
static uint32
ref_longest(const SiftFsst *t, const uint8 *s, uint32 n)
{
	uint32		best = SIFT_FSST_ESCAPE;

	for (uint32 c = 0; c < t->nsym; c++)
		if (t->len[c] <= n && memcmp(t->sym[c], s, t->len[c]) == 0 && (best == SIFT_FSST_ESCAPE || t->len[c] > t->len[best]))
			best = c;
	return best;
}

static uint32
ref_put(const SiftFsst *t, const uint8 *s, uint32 n, uint8 *out, uint32 *o)
{
	uint32		code = ref_longest(t, s, n);

	out[(*o)++] = (uint8) code;
	if (code == SIFT_FSST_ESCAPE)
		out[(*o)++] = s[0];
	return t->len[code];
}

static uint32
ref_encode(const SiftFsst *t, const uint8 *s, uint32 len, uint8 *out)
{
	uint32		o = 0;

	for (uint32 i = 0; i < len;)
		i += ref_put(t, s + i, len - i, out, &o);
	return o;
}

static uint32
ref_maxlen(const SiftFsst *t, uint8 b)
{
	uint32		m = 1;

	for (uint32 c = 0; c < t->nsym; c++)
		if (t->sym[c][0] == b)
			m = Max(m, t->len[c]);
	return m;
}

static uint32
ref_safe_prefix(const SiftFsst *t, const uint8 *s, uint32 plen, uint8 *out, uint32 *raw)
{
	uint32		i = 0,
				o = 0;

	while (i < plen && i + ref_maxlen(t, s[i]) <= plen)
		i += ref_put(t, s + i, plen - i, out, &o);
	*raw = i;
	return o;
}

/* A table of nsym symbols over the alphabet, read back as from disk */
static void
random_table(SiftRng *r, SiftFsst *t, uint32 nsym)
{
	uint8		blob[4 + SIFT_FSST_MAX_SYMBOLS * 9 + 8] = {0};
	uint32		at = 4 + nsym;

	memcpy(blob, &nsym, 4);
	for (uint32 c = 0; c < nsym; c++)
	{
		uint32		l = 1 + sift_rng_below(r, sift_rng_below(r, 2) ? 3 : SIFT_FSST_SYMBOL_BYTES);

		blob[4 + c] = (uint8) l;
		for (uint32 k = 0; k < l; k++)
			blob[at++] = draw(r);
	}
	at = (at + 7) & ~7u;
	SIFT_CHECK(sift_fsst_read_table(t, blob, at) == at);
}

static void
check_string(const SiftFsst *t, const uint8 *s, uint32 len)
{
	uint8		got[2 * MAXLEN + 2],
				want[2 * MAXLEN + 2];
	uint32		graw,
				wraw,
				g,
				w;

	g = sift_fsst_encode(t, (const char *) s, len, got);
	w = ref_encode(t, s, len, want);
	SIFT_CHECKF(g == w && memcmp(got, want, w) == 0, "encode of %u bytes differs from the reference (%u vs %u bytes)", len, g, w);
	g = sift_fsst_encode_safe_prefix(t, (const char *) s, len, got, &graw);
	w = ref_safe_prefix(t, s, len, want, &wraw);
	SIFT_CHECKF(g == w && graw == wraw && memcmp(got, want, w) == 0, "safe prefix of %u bytes differs from the reference (%u/%u vs %u/%u)", len, g, graw, w, wraw);
}

static void
test_encode_matches_the_reference(void)
{
	SiftRng		r;
	SiftFsst   *t = palloc(sizeof(SiftFsst));
	uint8		s[MAXLEN];

	sift_rng_seed(&r, 0xF557);
	for (int round = 0; round < ROUNDS; round++)
	{
		random_table(&r, t, round % 4 == 0 ? SIFT_FSST_MAX_SYMBOLS : sift_rng_below(&r, SIFT_FSST_MAX_SYMBOLS + 1));
		for (int k = 0; k < STRS; k++)
		{
			uint32		len = sift_rng_below(&r, MAXLEN + 1);

			for (uint32 i = 0; i < len; i++)
				s[i] = draw(&r);
			check_string(t, s, len);
		}
	}
	pfree(t);
}

static void
test_trained_table_round_trips(void)
{
	SiftRng		r;
	SiftFsst   *t = palloc(sizeof(SiftFsst));
	const char *p[STRS];
	uint32		len[STRS],
				permille;
	char	   *buf = palloc(STRS * MAXLEN);
	uint8		enc[2 * MAXLEN + 2],
				dec[8 * (2 * MAXLEN + 2) + SIFT_FSST_SLACK];

	sift_rng_seed(&r, 0xF558);
	for (int k = 0; k < STRS; k++)
	{
		len[k] = sift_rng_below(&r, MAXLEN + 1);
		p[k] = buf + k * MAXLEN;
		for (uint32 i = 0; i < len[k]; i++)
			buf[k * MAXLEN + i] = (char) draw(&r);
	}
	sift_fsst_train(t, p, len, STRS, &permille);
	SIFT_CHECKF(t->nsym > 0 && permille < 1000, "the table of %u symbols codes the sample to %u per mille", t->nsym, permille);
	for (int k = 0; k < STRS; k++)
	{
		uint32		l = sift_fsst_encode(t, p[k], len[k], enc);

		check_string(t, (const uint8 *) p[k], len[k]);
		SIFT_CHECKF(sift_fsst_decode(t, enc, l, dec) == len[k] && memcmp(dec, p[k], len[k]) == 0, "string %d does not decode", k);
	}
	pfree(buf);
	pfree(t);
}

static void
test_null_empty_strings(void)
{
	SiftFsst   *t = palloc(sizeof(SiftFsst));
	const char *p[] = {NULL, "a null pointer of no bytes codes to nothing", NULL};
	uint32		len[] = {0, 44, 0},
				permille,
				raw = 1;
	uint8		enc[2];

	sift_fsst_train(t, p, len, lengthof(p), &permille);
	SIFT_CHECK(sift_fsst_encode(t, NULL, 0, enc) == 0);
	SIFT_CHECK(sift_fsst_encode_safe_prefix(t, NULL, 0, enc, &raw) == 0 && raw == 0);
	pfree(t);
}

int
main(void)
{
	test_encode_matches_the_reference();
	test_trained_table_round_trips();
	test_null_empty_strings();
	return sift_check_summary();
}
