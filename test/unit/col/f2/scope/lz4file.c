/*
 * test/unit/col/f2/scope/lz4file.c - the reader of a block-compressed scope temp file (col/f2/scope/lz4file.c) reads back what the writer wrote, and
 * a block directory whose offsets span more than the block they name (a damaged file of a parallel build) is an error naming the block, before
 * the reader allocates or reads that span. A footer whose directory does not end the file (a block count or an offset past it) is an error before the
 * reader allocates the directory, and so is one whose raw length the blocks of the directory do not hold.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/scope/lz4file.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define RAW_LEN		(3 * SIFT_SCOPE_SPILL_BLK + 100)
#define DIR_ERR		"lz4file: a directory of"
#define RAW_ERR		"lz4file: raw bytes"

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
	return !ok && strstr(pgshim_errmsg, "scope summary: block 1 spans") != NULL;
}

static BufFile *open_file;
static uint64 open_len;

static void
open_only(void *arg)
{
	sift_lz4r_open(&reader, open_file, open_len);
}

/* Opens the file with its footer changed by edit: true when the open ended in the error that starts with what */
static bool
open_with_footer(BufFile *f, uint64 disk_len, void (*edit) (SiftLz4Footer *), const char *what)
{
	SiftLz4Footer ft;
	SiftLz4Footer bad;
	bool		ok;

	sift_f2_scope_file_seek(f, disk_len - sizeof(ft));
	BufFileReadExact(f, &ft, sizeof(ft));
	bad = ft;
	edit(&bad);
	sift_f2_scope_file_seek(f, disk_len - sizeof(ft));
	BufFileWrite(f, &bad, sizeof(bad));
	open_file = f;
	open_len = disk_len;
	ok = pgshim_try(open_only, NULL);
	sift_f2_scope_file_seek(f, disk_len - sizeof(ft));
	BufFileWrite(f, &ft, sizeof(ft));
	return !ok && strstr(pgshim_errmsg, what) != NULL;
}

static void
huge_nblks(SiftLz4Footer *ft)
{
	ft->nblks = UINT32_MAX;
}

static void
more_nblks(SiftLz4Footer *ft)
{
	ft->nblks++;
}

static void
dir_past_end(SiftLz4Footer *ft)
{
	ft->dir_off = UINT64_MAX - 7;
}

static void
raw_past_blocks(SiftLz4Footer *ft)
{
	ft->raw_len += SIFT_SCOPE_SPILL_BLK;
}

static void
raw_short_of_blocks(SiftLz4Footer *ft)
{
	ft->raw_len = (uint64) (ft->nblks - 1) * SIFT_SCOPE_SPILL_BLK;
}

int
main(void)
{
	BufFile    *f = BufFileCreateTemp(false);
	SiftLz4Writer w;
	uint64		disk_len;

	for (int i = 0; i < RAW_LEN; i++)
		raw[i] = (char) (i % 61);
	sift_lz4w_init(&w, f, CurrentMemoryContext);
	sift_lz4w_write(&w, raw, RAW_LEN);
	disk_len = sift_lz4w_finish(&w);
	sift_lz4r_open(&reader, f, disk_len);
	SIFT_CHECKF(reader.nblks == 4 && reader.blk_lz4[1], "the writer packed %u blocks", reader.nblks);
	SIFT_CHECKF(pgshim_try(read_all, NULL) && memcmp(raw, got, RAW_LEN) == 0, "the reader reads back what the writer wrote");
	sift_lz4r_close(&reader);
	SIFT_CHECKF(read_with_span(f, disk_len, (uint64) 1 << 30), "a block spanning 1 GiB is an error naming the block");
	SIFT_CHECKF(read_with_span(f, disk_len, SIFT_SCOPE_SPILL_BLK), "a compressed block as long as its raw bytes is an error naming the block");
	SIFT_CHECKF(open_with_footer(f, disk_len, huge_nblks, DIR_ERR), "a footer of 2^32 - 1 blocks is an error before the directory is allocated");
	SIFT_CHECKF(open_with_footer(f, disk_len, more_nblks, DIR_ERR), "a footer of one block more than the directory holds is an error");
	SIFT_CHECKF(open_with_footer(f, disk_len, dir_past_end, DIR_ERR), "a directory offset past the end of the file is an error");
	SIFT_CHECKF(open_with_footer(f, disk_len, raw_past_blocks, RAW_ERR), "raw bytes past the blocks of the directory are an error, not a read past it");
	SIFT_CHECKF(open_with_footer(f, disk_len, raw_short_of_blocks, RAW_ERR), "raw bytes that leave the last block empty are an error");
	sift_lz4r_open(&reader, f, disk_len);
	SIFT_CHECKF(pgshim_try(read_all, NULL) && memcmp(raw, got, RAW_LEN) == 0, "the file reads back once its footer is restored");
	sift_lz4r_close(&reader);
	BufFileClose(f);
	return sift_check_summary();
}
