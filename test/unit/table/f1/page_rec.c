#include "postgres.h"

#include "col/ffi.h"
#include "table/f1/ffi.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

typedef struct RecordCase
{
	uint32		slot;
	uint16		len;
	uint32		row_len;
	bool		found;
	const char *error;
} RecordCase;

static void
check_record(void *arg)
{
	const RecordCase *c = arg;
	PGAlignedBlock block = {0};
	Page		page = block.data;
	PageHeader	header = (PageHeader) page;
	SiftTblPageHdr *ph;

	header->pd_upper = header->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	SiftPageGetOpaque(page)->type = SIFT_PT_WBUFDATA;
	SiftPageGetOpaque(page)->gen = 7;
	ph = TBL_PAGE(page);
	ph->nrows = 1;
	ph->slot[0] = c->slot;
	if (c->slot && c->slot + offsetof(SiftTblRec, inline_len) + sizeof(c->len) <= SIFT_PAGE_PAYLOAD)
	{
		memcpy(SiftPageGetData(page) + c->slot + offsetof(SiftTblRec, inline_len), &c->len, sizeof(c->len));
		memcpy(SiftPageGetData(page) + c->slot + offsetof(SiftTblRec, len), &c->row_len, sizeof(c->row_len));
	}
	SIFT_CHECK((sift_tbl_page_rec(page, 7, 1) != NULL) == c->found);
}

int
main(void)
{
	static const char over[] = "sift_table write buffer page holds a record that reaches past the page";
	static const char misaligned[] = "sift_table write buffer page holds a record at a misaligned offset";
	enum { HEADER_AT_END = SIFT_PAGE_PAYLOAD - sizeof(SiftTblRec) };
	RecordCase cases[] = {
		{64,                  16,    16,    true,  NULL},
		{64,                  16,    17,    false, over},
		{64,                  0,     8192,  false, over},
		{0,                   0,     0,     false, NULL},
		{65532,               0,     0,     false, over},
		{100,                 60000, 60000, false, over},
		{HEADER_AT_END - 100, 100,   100,   true,  NULL},
		{HEADER_AT_END,       0,     0,     true,  NULL},
		{HEADER_AT_END - 96,  100,   100,   false, over},
		{HEADER_AT_END + 4,   0,     0,     false, over},
		{HEADER_AT_END - 99,  100,   100,   false, misaligned},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		SIFT_CHECK(pgshim_try(check_record, &cases[i]) == (cases[i].error == NULL));
		if (cases[i].error)
			SIFT_CHECK(strcmp(pgshim_errmsg, cases[i].error) == 0);
	}
	return 0;
}
