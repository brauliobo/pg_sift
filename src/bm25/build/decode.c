#include "bm25/build/decode.h"

typedef struct ToastDecoder
{
	SiftToastRead read;
	void *input;
	SiftToastWrite write;
	void *output;
	uint8 *history;
	uint8 *chunk;
	int mask;
	int off;
	int len;
} ToastDecoder;

static void
advance(ToastDecoder *d, int n)
{
	d->off += n;
	if (d->off % BLCKSZ == 0 || d->off == d->len)
		d->write(d->output, d->chunk, d->off % BLCKSZ ? d->off % BLCKSZ : BLCKSZ);
}

static bool
literals(ToastDecoder *d, int count)
{
	if (count > d->len - d->off)
		return false;
	while (count > 0)
	{
		int n = Min(count, BLCKSZ - d->off % BLCKSZ);
		uint8 *dst = d->chunk + d->off % BLCKSZ;

		if (!d->read(d->input, dst, n))
			return false;
		for (int i = 0; i < n; i++)
			d->history[(d->off + i) & d->mask] = dst[i];
		advance(d, n);
		count -= n;
	}
	return true;
}

static bool
matches(ToastDecoder *d, int distance, int count)
{
	if (distance <= 0 || distance > Min(d->off, d->mask) || count > d->len - d->off)
		return false;
	while (count > 0)
	{
		int n = Min(count, BLCKSZ - d->off % BLCKSZ);

		for (int i = 0; i < n; i++)
		{
			int pos = d->off + i;
			uint8 c = d->history[(pos - distance) & d->mask];

			d->history[pos & d->mask] = c;
			d->chunk[pos % BLCKSZ] = c;
		}
		advance(d, n);
		count -= n;
	}
	return true;
}

static bool
decode_pglz(ToastDecoder *d)
{
	while (d->off < d->len)
	{
		uint8 control;

		if (!d->read(d->input, &control, 1))
			return false;
		for (int bit = 0; bit < 8 && d->off < d->len; bit++, control >>= 1)
		{
			uint8 tag[2], extra;
			int count;

			if (!(control & 1))
			{
				if (!literals(d, 1))
					return false;
				continue;
			}
			if (!d->read(d->input, tag, sizeof(tag)))
				return false;
			count = (tag[0] & 15) + 3;
			if (count == 18)
			{
				if (!d->read(d->input, &extra, 1))
					return false;
				count += extra;
			}
			if (!matches(d, ((tag[0] & 0xf0) << 4) | tag[1], count))
				return false;
		}
	}
	return true;
}

static int
lz4_count(ToastDecoder *d, int count)
{
	uint8 extra = 255;

	do
	{
		if (!d->read(d->input, &extra, 1) || count > d->len - d->off - extra)
			return -1;
		count += extra;
	} while (extra == 255);
	return count;
}

static bool
decode_lz4(ToastDecoder *d)
{
	bool matched = false;

	for (;;)
	{
		uint8 token, offset[2];
		int count;

		if (!d->read(d->input, &token, 1))
			return false;
		count = token >> 4;
		if (count == 15)
			count = lz4_count(d, count);
		if (count < 0 || !literals(d, count))
			return false;
		if (d->off == d->len)
			return !matched || count >= 5;
		if (!d->read(d->input, offset, sizeof(offset)))
			return false;
		count = (token & 15) + 4;
		if (count == 19)
			count = lz4_count(d, count);
		if (count < 0 || !matches(d, offset[0] | (offset[1] << 8), count))
			return false;
		matched = true;
	}
}

bool
sift_toast_decode(ToastCompressionId codec, int len, uint8 *history, uint8 *chunk,
				  SiftToastRead read, void *input, SiftToastWrite write, void *output)
{
	ToastDecoder d = {
		.read = read, .input = input, .write = write, .output = output,
		.history = history, .chunk = chunk, .len = len,
		.mask = codec == TOAST_PGLZ_COMPRESSION_ID ? 4095 : 65535,
	};
	uint8 extra;

	return (codec == TOAST_PGLZ_COMPRESSION_ID ? decode_pglz(&d) : decode_lz4(&d)) && !read(input, &extra, 1);
}
