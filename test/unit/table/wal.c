/*
 * test/unit/table/wal.c - the logical decoding of the changes of a sift_table (table/wal.c) reads no byte past its record: a record cut short of its header, or whose row lengths name more bytes
 * than it holds (a sum that wraps 32 bits included), is described as invalid and refused as corrupted by the decoder, before the reorder buffer is touched; under ASan none reads past the record.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "table/wal.c"

typedef struct Rec
{
	DecodedXLogRecord dec;
	XLogReaderState state;
	XLogRecordBuffer buf;
} Rec;

/* A record of the len first bytes of a change naming rows of newlen and oldlen bytes, in an exact-size heap copy, so that a read past it is a sanitizer finding */
static void
rec_make(Rec *r, uint32 len, uint32 newlen, uint32 oldlen)
{
	SiftTblChange hdr = {.newlen = newlen,.oldlen = oldlen};
	char	   *data = malloc(Max(len, 1));

	memset(data, 0, Max(len, 1));
	memcpy(data, &hdr, Min(len, sizeof(hdr)));
	memset(r, 0, sizeof(*r));
	r->dec.main_data = data;
	r->dec.main_data_len = len;
	r->dec.header.xl_info = XLOG_SIFT_TBL_INSERT;
	r->state.record = &r->dec;
	r->buf.record = &r->state;
}

static void
decode(void *arg)
{
	tbl_decode(NULL, arg);
}

static void
expect_refused(const char *what, uint32 len, uint32 newlen, uint32 oldlen)
{
	Rec			r;
	StringInfoData s;

	rec_make(&r, len, newlen, oldlen);
	initStringInfo(&s);
	tbl_desc(&s, &r.state);
	SIFT_CHECKF(strncmp(s.data, "invalid", 7) == 0, "%s: described as %s", what, s.data);
	SIFT_CHECKF(!pgshim_try(decode, &r.buf) && pgshim_sqlstate == ERRCODE_DATA_CORRUPTED, "%s: not refused as corrupted: %s", what, pgshim_errmsg);
	free(r.dec.main_data);
	pgshim_reset();
}

int
main(void)
{
	Rec			r;
	StringInfoData s;

	rec_make(&r, sizeof(SiftTblChange) + 12, 8, 4);
	initStringInfo(&s);
	tbl_desc(&s, &r.state);
	SIFT_CHECKF(strstr(s.data, "new 8 old 4 bytes") != NULL, "a whole change is described as %s", s.data);
	SIFT_CHECK(change_of(&r.state) != NULL);
	free(r.dec.main_data);
	pgshim_reset();
	expect_refused("empty", 0, 0, 0);
	expect_refused("cut in its header", sizeof(SiftTblChange) - 1, 0, 0);
	expect_refused("a new row past the record", sizeof(SiftTblChange) + 4, 8, 0);
	expect_refused("an old row past the record", sizeof(SiftTblChange) + 8, 8, 1);
	expect_refused("lengths that wrap", sizeof(SiftTblChange) + 8, 8, PG_UINT32_MAX - 3);
	return sift_check_summary();
}
