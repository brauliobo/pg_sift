/*
 * col/codec/decoders.c - col/fsst.c and col/compress.c on bytes that came from disk: a string coded to its last byte is decoded without reading the byte after it, a symbol table
 * padded to 8 bytes that does not fit what is left is no table, and sizes that do not fit the int of liblz4 are refused instead of cut to 32 bits.
 */
#include "postgres.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/fsst.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

static void
identity_table(SiftFsst *t)
{
	memset(t, 0, sizeof(*t));
	t->nsym = SIFT_FSST_MAX_SYMBOLS;
	for (uint32 c = 0; c < SIFT_FSST_MAX_SYMBOLS; c++)
	{
		t->len[c] = 1;
		t->sym[c][0] = (uint8) c;
	}
	t->len[SIFT_FSST_ESCAPE] = 1;
}

static void
test_decode_stops_at_the_last_code(void)
{
	SiftFsst   *t = malloc(sizeof(*t));
	uint8	   *in = malloc(1);
	uint8	   *out = malloc(8 + SIFT_FSST_SLACK);

	identity_table(t);
	in[0] = 'x';
	SIFT_CHECK(sift_fsst_decode(t, in, 1, out) == 1 && out[0] == 'x');
	free(in);
	free(out);
	free(t);
}

static void
test_decode_escape_without_its_byte_is_refused(void)
{
	SiftFsst   *t = malloc(sizeof(*t));
	uint8	   *in = malloc(1);
	uint8	   *out = malloc(8 + SIFT_FSST_SLACK);

	identity_table(t);
	in[0] = SIFT_FSST_ESCAPE;
	SIFT_CHECK(sift_fsst_decode(t, in, 1, out) == UINT32_MAX);
	free(in);
	free(out);
	free(t);
}

static void
test_table_padding_must_fit(void)
{
	static const uint8 blob[13] = {4, 0, 0, 0, 2, 1, 1, 1, 'a', 'b', 'c', 'd', 'e'};
	SiftFsst   *t = malloc(sizeof(*t));
	uint8	   *p = malloc(sizeof(blob));

	memcpy(p, blob, sizeof(blob));
	SIFT_CHECK(sift_fsst_read_table(t, p, sizeof(blob)) == 0);
	free(p);
	free(t);
}

static void
test_table_padding_that_fits_is_the_size(void)
{
	static const uint8 blob[16] = {4, 0, 0, 0, 2, 1, 1, 1, 'a', 'b', 'c', 'd', 'e'};
	SiftFsst   *t = malloc(sizeof(*t));
	uint8	   *p = malloc(sizeof(blob));

	memcpy(p, blob, sizeof(blob));
	SIFT_CHECK(sift_fsst_read_table(t, p, sizeof(blob)) == 16);
	free(p);
	free(t);
}

static void
test_lz4_sizes_beyond_int_are_refused(void)
{
	const Size	huge = ((Size) 1 << 32) + 16;
	uint8		src[64] = {0},
				dst[256];

	SIFT_CHECK(sift_colz_bound(SIFT_CC_ALG_LZ4, huge) == 0);
	SIFT_CHECK(sift_colz_compress(SIFT_CC_ALG_LZ4, 0, src, huge, dst, sizeof(dst)) == 0);
	SIFT_CHECK(sift_colz_compress(SIFT_CC_ALG_LZ4, 0, src, sizeof(src), dst, huge) > 0);
	SIFT_CHECK(!sift_colz_decompress(SIFT_CC_ALG_LZ4, src, huge, dst, sizeof(dst)));
	SIFT_CHECK(!sift_colz_decompress(SIFT_CC_ALG_LZ4, src, sizeof(src), dst, huge));
}

static void
test_zstd_large_high_level_density_and_cctx_bound(void)
{
	const Size	raw_len = 256u * 1024u;
	Size		cap,
				clen3,
				clen19;
	uint8	   *raw,
			   *comp,
			   *out;
	uint64		st = UINT64_C(0x9e3779b97f4a7c15);

	if (!sift_colz_available(SIFT_CC_ALG_ZSTD))
		return;
	cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, raw_len);
	raw = malloc(raw_len);
	comp = malloc(cap);
	out = malloc(raw_len);
	SIFT_CHECK(raw != NULL && comp != NULL && out != NULL);
	/* Build a 256 KiB structured payload with competing short/long matches like an opt-stream block. */
	for (Size i = 0; i < raw_len; i += 16)
	{
		const Size	rec = i / 16;

		for (Size j = 0; j < 16; j++)
		{
			if (j < 4)
				raw[i + j] = (uint8) ((rec * 7 + j * 3) & 0x1f);
			else if (j < 12)
				raw[i + j] = (uint8) (((rec / 13) * 11 + j * 5 + (rec & 7)) & 0x3f);
			else
			{
				st ^= st >> 12;
				st ^= st << 25;
				st ^= st >> 27;
				raw[i + j] = (uint8) (((st * UINT64_C(0x2545f4914f6cdd1d)) >> 56) & 0x0f);
			}
		}
	}
	sift_colz_cctx_release();
	clen3 = sift_colz_compress(SIFT_CC_ALG_ZSTD, 3, raw, raw_len, comp, cap);
	SIFT_CHECK(clen3 > 0 && clen3 < raw_len);
	SIFT_CHECK(sift_colz_decompress(SIFT_CC_ALG_ZSTD, comp, clen3, out, raw_len));
	SIFT_CHECK(memcmp(raw, out, raw_len) == 0);

	sift_colz_cctx_release();
	clen19 = sift_colz_compress(SIFT_CC_ALG_ZSTD, 19, raw, raw_len, comp, cap);
	SIFT_CHECK(clen19 > 0 && clen19 < clen3);
	SIFT_CHECK(clen19 * 100 <= clen3 * 95);
	SIFT_CHECK(sift_colz_cctx_bytes() > 0 && sift_colz_cctx_bytes() <= (Size) (1800u * 1024u));
	SIFT_CHECK(sift_colz_decompress(SIFT_CC_ALG_ZSTD, comp, clen19, out, raw_len));
	SIFT_CHECK(memcmp(raw, out, raw_len) == 0);
	sift_colz_cctx_release();
	free(raw);
	free(comp);
	free(out);
}

int
main(void)
{
	test_decode_stops_at_the_last_code();
	test_decode_escape_without_its_byte_is_refused();
	test_table_padding_must_fit();
	test_table_padding_that_fits_is_the_size();
	test_lz4_sizes_beyond_int_are_refused();
	test_zstd_large_high_level_density_and_cctx_bound();
	fprintf(stderr, "test_decoders: ok\n");
	return 0;
}
