/*
 * test/unit/col/f2/scope/lz4file.c - the reader of a block-compressed scope temp file (col/f2/scope/lz4file.c) reads back what the writer wrote, and
 * a block directory whose offsets span more than the block they name (a damaged file of a parallel build) is an error naming the block, before
 * the reader allocates or reads that span.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/scope/lz4file.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define RAW_LEN		(3 * SIFT_LZ4F_BLK + 100)

static char raw[RAW_LEN];
static char got[RAW_LEN];
static SiftLz4Reader reader;

void
sift_f2_scope_file_seek(BufFile *file, uint64 off)
{
	SIFT_CHECK(BufFileSeek(file, 0, (off_t) off, SEEK_SET) == 0);
}

static void
read_all(void *arg)
{
	sift_lz4r_read(&reader, 0, RAW_LEN, got);
}

/* Reads the whole file with the span of block 1 set to span: true when the read ended in the error that names the block */
static bool
read_with_span(BufFile *f, uint64 disk_len, uint64 span)
{
	bool		ok;

	sift_lz4r_open(&reader, f, disk_len);
	if (span > 0)
		reader.blk_off[2] = reader.blk_off[1] + span;
	ok = pgshim_try(read_all, NULL);
	sift_lz4r_close(&reader);
	return !ok && strstr(pgshim_errmsg, "lz4file: block 1 spans") != NULL;
}

int
main(void)
{
	BufFile    *f = BufFileCreateTemp(false);
	SiftLz4Writer w;
	uint64		disk_len;

	for (int i = 0; i < RAW_LEN; i++)
		raw[i] = (char) (i % 61);
	sift_lz4w_init(&w, f);
	sift_lz4w_write(&w, raw, RAW_LEN);
	disk_len = sift_lz4w_finish(&w);
	sift_lz4r_open(&reader, f, disk_len);
	SIFT_CHECKF(reader.nblks == 4 && reader.blk_lz4[1], "the writer packed %u blocks", reader.nblks);
	SIFT_CHECKF(pgshim_try(read_all, NULL) && memcmp(raw, got, RAW_LEN) == 0, "the reader reads back what the writer wrote");
	sift_lz4r_close(&reader);
	SIFT_CHECKF(read_with_span(f, disk_len, (uint64) 1 << 30), "a block spanning 1 GiB is an error naming the block");
	SIFT_CHECKF(read_with_span(f, disk_len, SIFT_LZ4F_BLK), "a compressed block as long as its raw bytes is an error naming the block");
	BufFileClose(f);
	return sift_check_summary();
}
