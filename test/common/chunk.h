/*
 * chunk.h - a stored chunk of a column unit, for the unit tests and the fuzzer: its bytes, the fields of its head, and the readers of the engine over them (rust/crates/sift-pg-f1/src/core/chunk_test.rs).
 */
#ifndef SIFT_TEST_CHUNK_H
#define SIFT_TEST_CHUNK_H

#include "col/f1/portable.h"

#define CHUNK_NULLS	0x1
#define CHUNK_OVF	0x2

static inline SiftTestBatchColumn
test_batch_column(const SiftColBatch *batch, int leaf)
{
	SiftTestBatchColumn out;

	sift_test_batch_column(batch, 1, leaf, &out, 1);
	return out;
}

typedef struct TestChunk
{
	const uint8 *raw;
	uint32		len;
	const uint32 *codes;		/* of the inline texts, read in their place; NULL: the chunk as stored */
	uint8		enc;
	uint8		bits;
	uint8		flags;
	uint32		n;
	Size		ovf;			/* where a part begins in raw, 0 for one the chunk does not store */
	Size		tags;
	Size		kind[SIFT_COLTAG_MAX + 1];
} TestChunk;

static inline bool
test_chunk_parse(const uint8 *raw, uint32 len, TestChunk *c)
{
	Size		at = 16,
				words;

	if (!sift_test_chunk_valid(raw, len))
		return false;
	*c = (TestChunk) {.raw = raw, .len = len, .enc = raw[0], .bits = raw[1], .flags = raw[2]};
	memcpy(&c->n, raw + 4, sizeof(c->n));
	words = (Size) ((c->n + 63) / 64) * 8;
	if (c->flags & CHUNK_NULLS)
		at += words;
	if (c->flags & CHUNK_OVF)
	{
		c->ovf = at;
		at += words;
	}
	if (c->flags & SIFT_COLC_TAGS)
	{
		uint32		typed = 0;

		for (Size i = 0; i < words; i++)
			typed += __builtin_popcount(raw[c->ovf + i]);
		c->tags = at;
		at += ((typed + 1) / 2 + 7) / 8 * 8;
	}
	if (c->flags & SIFT_COLC_KINDS)
	{
		uint8		kinds = raw[at];

		at += 8;
		for (int tag = 0; tag <= SIFT_COLTAG_MAX; tag++)
			if (kinds & (1 << tag))
			{
				c->kind[tag] = at;
				at += words;
			}
	}
	return true;
}

static inline bool
test_unit_chunk(const SiftCUnitView *v, int col, TestChunk *c)
{
	return sift_test_unit_chunk(v, 1, col) && test_chunk_parse(v->rec + v->chunk_off[col], v->chunk_len[col], c);
}

static inline void
test_chunk_keys(const TestChunk *c, const uint32 *rows, uint32 nrows, int64 *keys)
{
	sift_test_chunk_keys(c->raw, c->len, c->codes, c->codes ? c->n : 0, rows, nrows, keys, rows ? nrows : c->n);
}

static inline void
test_chunk_texts(const TestChunk *c, uint32 **ends, char **bytes)
{
	int64		size = sift_test_chunk_texts(c->raw, c->len, NULL, 0, NULL, 0);

	*ends = palloc((c->n + 1) * sizeof(uint32));
	*bytes = palloc(Max(size, 1));
	sift_test_chunk_texts(c->raw, c->len, *ends, c->n + 1, *bytes, size);
}

static inline void
test_chunk_select(const TestChunk *c, const SiftCTest *test, uint64 *bits)
{
	sift_test_chunk_select(c->raw, c->len, c->codes, c->codes ? c->n : 0, test, 1, bits, SIFT_COL_NWORDS(c->n));
}

#endif							/* SIFT_TEST_CHUNK_H */
