/*
 * test/unit/bm25/post_attach_grouped.c - the header of a GROUPED term blob (bm25/posting/posting.c) is checked against its codec length whether verify runs
 * or not: a codec too short for the table of its groups, and block bounds of the groups that run past the blob, are a corrupt blob, not reads past it.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/posting/posting.c"

#define BLOB_BYTES	256

typedef struct Case
{
	uint32		codec_len;
	uint32		post_len;
	uint32		ng;
	uint8		gsflags;
} Case;

static void
attach(void *arg)
{
	const Case *k = arg;
	uint8	   *blob = palloc0(BLOB_BYTES + SIFT_KERN_PAD);
	SiftTermInfo info = {0};
	SiftGroupScore *gs = (SiftGroupScore *) (blob + ALIGN4(k->codec_len));

	blob[0] = SIFT_GROUPED;
	memcpy(blob + 4, &(uint32) {1}, sizeof(uint32));
	memcpy(blob + 8, &k->ng, sizeof(uint32));
	if (k->post_len > ALIGN4(k->codec_len))
		gs->flags = k->gsflags;
	info.df = 1;
	info.nnib = 1;
	info.codec_len = k->codec_len;
	info.post_len = k->post_len;
	(void) post_attach(&info, CurrentMemoryContext, blob, NULL, false);
}

static void
check_corrupt(const char *what, Case k)
{
	SIFT_CHECKF(!pgshim_try(attach, &k), "%s: the blob was attached", what);
	SIFT_CHECKF(strstr(pgshim_errmsg, "does not match its dictionary entry") != NULL, "%s: %s", what, pgshim_errmsg);
}

int
main(void)
{
	check_corrupt("a codec of 8 bytes", (Case) {8, 64, 0, 0});
	check_corrupt("a codec shorter than its group table", (Case) {SIFT_GROUPED_TABLE_BYTES(0), 128, 4, 0});
	check_corrupt("block bounds past the blob", (Case) {SIFT_GROUPED_TABLE_BYTES(1), ALIGN4(SIFT_GROUPED_TABLE_BYTES(1)) + sizeof(SiftGroupScore) + 4, 1, SIFT_GS_BLKBOUND});
	pgshim_reset();
	return sift_check_summary();
}
