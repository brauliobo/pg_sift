#include "bm25/ffi.h"

#include "common/pg_lzcompress.h"
#include <lz4.h>

typedef struct Source
{
	const uint8 *data;
	int len;
	int off;
	int slice;
	int crossings;
} Source;

typedef struct DecodeResult
{
	const uint8 *expected;
	int off;
	int len;
} DecodeResult;

static bool
read_slice(void *arg, uint8 *dst, int len)
{
	Source *src = arg;

	if (len > src->len - src->off)
		return false;
	while (len)
	{
		int n = Min(len, src->slice - src->off % src->slice);

		memcpy(dst, src->data + src->off, n);
		src->off += n;
		dst += n;
		len -= n;
		src->crossings += len > 0;
	}
	return true;
}

static void
write_chunk(void *arg, const uint8 *data, int len)
{
	DecodeResult *out = arg;

	if (len != Min(BLCKSZ, out->len - out->off) || memcmp(data, out->expected + out->off, len))
		abort();
	out->off += len;
}

static bool
decode(ToastCompressionId codec, const uint8 *raw, int len, Source *in, bool complete)
{
	uint8 history[65536], chunk[BLCKSZ];
	DecodeResult out = {.expected = raw, .len = len};
	bool ok = sift_toast_decode(codec, len, history, chunk, read_slice, in, write_chunk, &out);

	return ok == complete && (!ok || out.off == len);
}

static void
check_codec(ToastCompressionId codec, const uint8 *raw, int len, uint8 *packed)
{
	int n = codec == TOAST_PGLZ_COMPRESSION_ID ?
		pglz_compress((const char *) raw, len, (char *) packed, PGLZ_strategy_always) :
		LZ4_compress_default((const char *) raw, (char *) packed, len, LZ4_compressBound(len));
	int sizes[] = {1, 7, BLCKSZ - 1, BLCKSZ, BLCKSZ + 1};
	int crossings = 0;

	if (n <= 2 * BLCKSZ || n >= len)
		abort();
	for (int i = 0; i < lengthof(sizes); i++)
	{
		Source in = {.data = packed, .len = n, .slice = sizes[i]};

		if (!decode(codec, raw, len, &in, true))
			abort();
		crossings += in.crossings;
	}
	if (!crossings)
		abort();
	int truncated[] = {0, 1, BLCKSZ - 1, BLCKSZ, n / 2, n - 1};

	for (int i = 0; i < lengthof(truncated); i++)
	{
		Source in = {.data = packed, .len = truncated[i], .slice = BLCKSZ};

		if (!decode(codec, raw, len, &in, false))
			abort();
	}
	packed[n] = 0;
	Source trailing = {.data = packed, .len = n + 1, .slice = BLCKSZ};
	uint8 bad_pglz[] = {1, 0, 0};
	uint8 bad_lz4[] = {0x10, raw[0], 0, 0};
	Source corrupt = codec == TOAST_PGLZ_COMPRESSION_ID ?
		(Source) {.data = bad_pglz, .len = sizeof(bad_pglz), .slice = 1} :
		(Source) {.data = bad_lz4, .len = sizeof(bad_lz4), .slice = 1};

	if (!decode(codec, raw, len, &trailing, false) || !decode(codec, raw, len, &corrupt, false))
		abort();
}

int
main(void)
{
	int len = BLCKSZ * 35 + 37;
	uint8 *raw = malloc(len);
	uint8 *packed = malloc(Max(PGLZ_MAX_OUTPUT(len), LZ4_compressBound(len)) + 1);
	uint32 state = 0x47a20db1;

	for (int i = 0; i < len; i++)
	{
		state ^= state << 13;
		state ^= state >> 17;
		state ^= state << 5;
		raw[i] = i < 6 * BLCKSZ ? state : raw[(i % 1000) < 400 ? i - 512 : i - 5 * BLCKSZ];
	}
	check_codec(TOAST_PGLZ_COMPRESSION_ID, raw, len, packed);
	check_codec(TOAST_LZ4_COMPRESSION_ID, raw, len, packed);
	uint8 bad_tail[] = {0x10, 'a', 1, 0, 0};
	Source tail = {.data = bad_tail, .len = sizeof(bad_tail), .slice = 2};

	if (!decode(TOAST_LZ4_COMPRESSION_ID, (const uint8 *) "aaaaa", 5, &tail, false))
		abort();
	free(raw);
	free(packed);
	puts("PGLZ and LZ4 valid slices, truncated input, invalid matches and trailing bytes");
	return 0;
}
