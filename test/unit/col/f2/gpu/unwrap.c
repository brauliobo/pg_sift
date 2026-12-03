/*
 * test/unit/col/f2/gpu/unwrap.c - a blob the device is sent (col/f2/gpu/unwrap.c) is read within its bytes: a blob shorter than its head, a node shorter than its head, a wrapper whose length
 * is out of range and nodes nested deeper than the codec writes are refused before anything is read past them or allocated for them (exact-size copies, under ASan).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/gpu/unwrap.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

bool
sift_colz_available(int alg)
{
	return true;
}

bool
sift_colz_decompress(int alg, const void *src, Size clen, void *dst, Size rawlen)
{
	abort();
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

int
main(void)
{
	test_short_blob();
	test_wrapper_length_out_of_range();
	test_too_many_rows();
	test_nested_too_deep();
	test_node_shorter_than_its_head();
	return sift_check_summary();
}
