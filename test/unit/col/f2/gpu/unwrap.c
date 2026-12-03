/*
 * test/unit/col/f2/gpu/unwrap.c - a blob the device is sent (col/f2/gpu/unwrap.c) is read within its bytes: a blob shorter than its head, a node shorter than its head, a wrapper whose length
 * is out of range, nodes nested deeper than the codec writes, a head of ALP or SCALE cut short inside a zstd wrapper and children of more rows than a chunk holds are refused
 * before anything is read past them or allocated for them (exact-size copies, under ASan); a byte node that does not hold its rows leaves nothing allocated. The length of
 * a blob in its chunk (col/f2/gpu/chunk.c) does not wrap past the end of the chunk.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/gpu/unwrap.c"
#include "col/f2/gpu/chunk.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

_Thread_local SiftScope *sift_scope;

bool
sift_colz_available(int alg)
{
	return true;
}

/* the wrapper of the tests holds the node as it is */
bool
sift_colz_decompress(int alg, const void *src, Size clen, void *dst, Size rawlen)
{
	memcpy(dst, src, Min(clen, rawlen));
	return clen == rawlen;
}

/* the blob of bytes: its head, a root node of root bytes, the tail; rows in the head */
static uint8 *
blob(uint32 rows, const uint8 *root, uint32 len, uint32 *blen)
{
	uint8	   *b;

	*blen = BLOB_HEAD + len + BLOB_TAIL;
	b = calloc(1, *blen);
	memcpy(b + 4, &rows, sizeof(rows));
	memcpy(b + BLOB_HEAD, root, len);
	return b;
}

static const char *
unwrap(uint32 rows, const uint8 *root, uint32 len)
{
	uint32		blen;
	uint8	   *b = blob(rows, root, len, &blen);
	uint8	   *exact = malloc(blen);
	StringInfoData out;
	const char *why = NULL;

	memcpy(exact, b, blen);
	initStringInfo(&out);
	if (sift_gpu_blob_unwrap(exact, blen, &out, &why))
		why = NULL;
	else
		SIFT_CHECK(why != NULL);
	pfree(out.data);
	free(exact);
	free(b);
	return why;
}

static void
test_short_blob(void)
{
	uint8	   *b = malloc(8);
	StringInfoData out;
	const char *why = NULL;

	memset(b, 0, 8);
	initStringInfo(&out);
	SIFT_CHECK(!sift_gpu_blob_unwrap(b, 8, &out, &why) && why != NULL);
	free(b);
}

static void
test_wrapper_length_out_of_range(void)
{
	uint8		node[32] = {SIFT_CCN_WRAP, SIFT_CC_ALG_ZSTD};
	uint32		rawlen = UINT32_MAX - 7,
				clen = 8;

	memcpy(node + 4, &rawlen, 4);
	memcpy(node + 8, &clen, 4);
	SIFT_CHECK(unwrap(100, node, sizeof(node)) != NULL);
}

static void
test_too_many_rows(void)
{
	uint8		node[16] = {SIFT_CCN_CONST};

	SIFT_CHECK(unwrap(SIFT_CC_MAXROWS + 1, node, sizeof(node)) != NULL);
	SIFT_CHECK(unwrap(100, node, sizeof(node)) == NULL);
}

/* SCALE nodes, each the only child of the one above: the codec nests SIFT_CC_MAXDEPTH at most */
static const char *
scales(int depth)
{
	uint32		len = 24 * depth + 16;
	uint8	   *nodes = calloc(1, len);
	const char *why;

	for (int d = 0; d < depth; d++)
	{
		uint32		child = len - 24 * (d + 1);

		nodes[24 * d] = SIFT_CCN_SCALE;
		memcpy(nodes + 24 * d + 4, &child, 4);
	}
	nodes[24 * depth] = SIFT_CCN_CONST;
	why = unwrap(100, nodes, len);
	free(nodes);
	return why;
}

static void
test_nested_too_deep(void)
{
	SIFT_CHECK(scales(SIFT_CC_MAXDEPTH) == NULL);
	SIFT_CHECK(scales(SIFT_CC_MAXDEPTH + 1) != NULL);
	SIFT_CHECK(scales(10000) != NULL);
}

/* a SCALE node whose child has no bytes: the child is not read from what follows its parent */
static void
test_node_shorter_than_its_head(void)
{
	uint8		node[24] = {SIFT_CCN_SCALE};

	SIFT_CHECK(unwrap(100, node, sizeof(node)) != NULL);
}

/* a zstd wrapper of the node of len bytes, which unwraps to it */
static const char *
wrapped(uint32 rows, const uint8 *inner, uint32 len)
{
	uint32		size = 16 + len;
	uint8	   *node = calloc(1, size);
	const char *why;

	node[0] = SIFT_CCN_WRAP;
	node[1] = SIFT_CC_ALG_ZSTD;
	memcpy(node + 4, &len, 4);
	memcpy(node + 8, &len, 4);
	memcpy(node + 16, inner, len);
	why = unwrap(rows, node, size);
	free(node);
	return why;
}

/* an ALP head is 32 bytes and a SCALE one 24: a node of 24 or 16 bytes that a wrapper unwraps to is not copied past its end */
static void
test_short_head_in_wrapper(void)
{
	uint8		alp[24] = {SIFT_CCN_ALP},
				scale[16] = {SIFT_CCN_SCALE};

	SIFT_CHECK(wrapped(100, alp, sizeof(alp)) != NULL);
	SIFT_CHECK(wrapped(100, scale, sizeof(scale)) != NULL);
}

/* a node of two whose head gives one child more rows than a chunk holds, the other a byte plane node: refused before the values of the child are allocated */
static const char *
child_rows(uint8 tag, uint32 rows)
{
	uint32		head = tag == SIFT_CCN_ALP ? 32 : 16,
				child = 16 + 8 * 2;
	uint8		node[32 + 2 * 32] = {tag};

	memcpy(node + 4, &rows, 4);
	memcpy(node + 8, &child, 4);
	memcpy(node + 12, &child, 4);
	for (int c = 0; c < 2; c++)
	{
		node[head + child * c] = SIFT_CCN_BSS;
		node[head + child * c + 1] = 2;
	}
	return unwrap(8, node, head + 2 * child);
}

static void
test_child_rows_capped(void)
{
	const uint8 tags[] = {SIFT_CCN_RLE, SIFT_CCN_DICT, SIFT_CCN_ALP};

	for (int i = 0; i < lengthof(tags); i++)
	{
		SIFT_CHECKF(child_rows(tags[i], SIFT_CC_MAXROWS + 1) != NULL, "node %d gave a child more rows than a chunk holds", tags[i]);
		SIFT_CHECKF(child_rows(tags[i], UINT32_MAX) != NULL, "node %d gave a child UINT32_MAX rows", tags[i]);
		SIFT_CHECKF(child_rows(tags[i], 8) == NULL, "node %d with children of 8 rows was refused", tags[i]);
	}
}

/* a byte plane node of a width it cannot have: the values allocated for it are freed */
static void
test_byte_values_failure_frees(void)
{
	uint8		node[16 + 64] = {SIFT_CCN_BSS, 9};
	size_t		live = pgshim_live_bytes();

	SIFT_CHECK(unwrap(8, node, sizeof(node)) != NULL);
	SIFT_CHECK(pgshim_live_bytes() == live);
}

/* a blob length whose rounding to 8 bytes wraps in 32 bits */
static void
test_chunk_blob_length_wraps(void)
{
	const uint32 lens[] = {UINT32_MAX, UINT32_MAX - 3, UINT32_MAX - 6};

	for (int i = 0; i < lengthof(lens); i++)
	{
		uint8	   *raw = malloc(16);
		SiftVkChunk c = {.bytes = raw,.len = 16};
		const char *why = NULL;

		memset(raw, 0, 16);
		memcpy(raw, &lens[i], 4);
		SIFT_CHECKF(!unwrap_chunk(&c, 0, &why) && why != NULL, "a blob of %u bytes in a chunk of 16 was read", lens[i]);
		free(raw);
	}
}

int
main(void)
{
	test_short_blob();
	test_wrapper_length_out_of_range();
	test_too_many_rows();
	test_nested_too_deep();
	test_node_shorter_than_its_head();
	test_short_head_in_wrapper();
	test_child_rows_capped();
	test_byte_values_failure_frees();
	test_chunk_blob_length_wraps();
	return sift_check_summary();
}
