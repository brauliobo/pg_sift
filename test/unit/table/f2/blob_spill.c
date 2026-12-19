/*
 * test/unit/table/f2/blob_spill.c - the references of wide values (table/f2/blob.c, sift_tbl_blob_spill_rows) live as long as the row buffer they are put in: a bulk flush spills them in a
 * scratch context that goes before the rows of a moved partition are routed again (col/f2/l0/stage_flush.c), and the routed rows read every reference after that.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgtry.h"
#include "core/f2/bulk_io.c"

ErrorContextCallback *error_context_stack;
sigjmp_buf *PG_exception_stack;
volatile uint32 InterruptHoldoffCount;

/* The scratch context of the flush: what is allocated in it is freed with it, as MemoryContextDelete does */
static MemoryContext scratch = (MemoryContext) 0x5c;
static void *in_scratch[64];
static int	nscratch;

static void *
alloc_in(MemoryContext cx, Size n)
{
	void	   *p = MemoryContextAllocZero(cx, n);

	if (cx == scratch)
		in_scratch[nscratch++] = p;
	return p;
}

#define palloc0(n) alloc_in(CurrentMemoryContext, (n))
#define MemoryContextAllocZero(cx, n) alloc_in((cx), (n))

#include "table/f2/blob.c"

#undef palloc0
#undef MemoryContextAllocZero

bool
sift_maint_step_active(void)
{
	return false;
}

int
sift_mem_maint_kb(void)
{
	return 65536;
}

uint64
sift_manifest_new_gen(Relation rel, uint32 n)
{
	return 1000;
}

bool
sift_colz_available(int alg)
{
	return false;
}

uint32
sift_crc32c(const void *data, Size len)
{
	return (uint32) len;
}

static bool fail_log;
static bool locked[3];
static int releases;
static int logged;

BlockNumber
RelationGetNumberOfBlocksInFork(Relation rel, ForkNumber fork)
{
	return lengthof(locked);
}

int
sift_fsm_alloc_stream(Relation rel, uint64 nblocks, SiftExtent *out, int max)
{
	*out = (SiftExtent) {1, nblocks};
	return 1;
}

SiftBulkRun *
sift_bulk_run_begin(Relation rel, const SiftExtent *ext, int next)
{
	return NULL;
}

Buffer
sift_blk_new(Relation rel, BlockNumber blk)
{
	SIFT_CHECK(blk < lengthof(locked) && !locked[blk]);
	locked[blk] = true;
	if (RelationUsesLocalBuffers(rel))
		return -(Buffer) blk;
	HOLD_INTERRUPTS();
	return (Buffer) blk;
}

void
UnlockReleaseBuffer(Buffer buf)
{
	int			blk = abs(buf);

	SIFT_CHECK(locked[blk]);
	locked[blk] = false;
	if (!BufferIsLocal(buf))
	{
		SIFT_CHECK(InterruptHoldoffCount > 0);
		RESUME_INTERRUPTS();
	}
}

void
sift_log_pages(Relation rel, Buffer *bufs, Page *pages, int n)
{
	if (fail_log)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("test write failed")));
	logged += n;
}

void
sift_maint_written(uint64 bytes)
{
}

void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
}

void
sift_fsm_release_quiet(Relation rel, const SiftExtent *ext, int next, FullTransactionId xid)
{
	SIFT_CHECK(!locked[1] && !locked[2] && InterruptHoldoffCount == 2);
	releases++;
}

static void
spill_pages(void *arg)
{
	static const char value[SIFT_PAGE_PAYLOAD + 1];
	uint32		len = sizeof(value);
	uint32	   *lens[] = {&len};
	SiftRowBuf	rb = {.cx = CurrentMemoryContext,.xplen = lens};
	WideValue	v = {.stored = value,.stored_len = sizeof(value)};

	write_values(arg, &rb, &v, 1, 2);
	pfree(v.ref);
}

static void
test_write_error(char persistence)
{
	FormData_pg_class cls = {.relpersistence = persistence};
	RelationData rel = {.rd_rel = &cls};

	pgshim_error_hook = pgtry_throw;
	fail_log = true;
	releases = logged = 0;
	InterruptHoldoffCount = 1;
	SIFT_CHECK(!pgshim_try(spill_pages, &rel));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_DISK_FULL && InterruptHoldoffCount == 1 && releases == 1 && logged == 0);
	pgshim_reset();

	fail_log = false;
	SIFT_CHECK(pgshim_try(spill_pages, &rel));
	SIFT_CHECK(!locked[1] && !locked[2] && InterruptHoldoffCount == 1 && logged == 2);
	InterruptHoldoffCount = 0;
	pgshim_error_hook = NULL;
}

static void
test_skip_child_column(void)
{
	MemoryContext buffer = (MemoryContext) 0xb0;
	static const char value[] = "a wide value beside a child column of one element";
	const char *top_pay[200] = {[199] = value};
	uint32		top_plen[200] = {[199] = sizeof(value)};
	uint8	   *top_tag = calloc(200, 1);
	uint8	   *child_tag = calloc(1, 1);	/* ecap=1 while n=200: any row-indexed read is OOB under ASan */
	const char **xpay[3] = {NULL, NULL, top_pay};
	uint32	   *xplen[3] = {NULL, NULL, top_plen};
	uint8	   *tags[3] = {NULL, child_tag, top_tag};
	int16		parent[3] = {-1, 0, -1};
	SiftRowBuf	rb = {.cx = buffer,.ncols = 3,.n = 200,.tag = tags,.xpay = xpay,.xplen = xplen,.parent = parent};
	const SiftTblBlobRef *ref;

	top_tag[199] = SIFT_COLTAG_WIDE_RAW;
	nscratch = 0;
	CurrentMemoryContext = scratch;
	sift_tbl_blob_spill_rows(NULL, &rb);
	for (int i = 0; i < nscratch; i++)
		pfree(in_scratch[i]);
	ref = (const SiftTblBlobRef *) rb.xpay[2][199];
	SIFT_CHECKF(top_tag[199] == SIFT_COLTAG_WIDE_BLOB, "top-level wide value spilled while skipping child column");
	SIFT_CHECKF(ref->magic == SIFT_TBL_BLOB_MAGIC && ref->raw_len == sizeof(value) && memcmp(ref->ext, value, sizeof(value)) == 0,
				"spilled reference matches payload");
	pfree((void *) ref);
	free(top_tag);
	free(child_tag);
}

int
main(void)
{
	MemoryContext buffer = (MemoryContext) 0xb0;
	static const char value[] = "a wide value that its reference holds inline";
	const char *pay[1] = {value};
	uint32		plen[1] = {sizeof(value)};
	uint8		tag[1] = {SIFT_COLTAG_WIDE_RAW};
	const char **xpay[1] = {pay};
	uint32	   *xplen[1] = {plen};
	uint8	   *tags[1] = {tag};
	SiftRowBuf	rb = {.cx = buffer,.ncols = 1,.n = 1,.tag = tags,.xpay = xpay,.xplen = xplen};
	const SiftTblBlobRef *ref;

	CurrentMemoryContext = scratch;
	sift_tbl_blob_spill_rows(NULL, &rb);
	for (int i = 0; i < nscratch; i++)
		pfree(in_scratch[i]);
	ref = (const SiftTblBlobRef *) rb.xpay[0][0];
	SIFT_CHECKF(tag[0] == SIFT_COLTAG_WIDE_BLOB, "the value is a reference");
	SIFT_CHECKF(ref->magic == SIFT_TBL_BLOB_MAGIC && ref->raw_len == sizeof(value) && memcmp(ref->ext, value, sizeof(value)) == 0,
				"the reference outlives the scratch context of the flush");
	SIFT_CHECKF(rb.xplen[0][0] == SIFT_TBL_BLOB_REF_SIZE(0) + sizeof(value), "the length is that of the reference");
	pfree((void *) ref);
	test_skip_child_column();
	test_write_error(RELPERSISTENCE_PERMANENT);
	test_write_error(RELPERSISTENCE_TEMP);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_bulk_run_abort(SiftBulkRun *run) { pgshim_unreached("sift_bulk_run_abort"); }
void sift_bulk_run_end(SiftBulkRun *run) { pgshim_unreached("sift_bulk_run_end"); }
bool sift_bulk_run_fresh(const SiftBulkRun *run, BlockNumber blk) { pgshim_unreached("sift_bulk_run_fresh"); }
Page sift_bulk_run_page(SiftBulkRun *run) { pgshim_unreached("sift_bulk_run_page"); }
void sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page) { pgshim_unreached("sift_bulk_run_write"); }
Buffer sift_extend_zeroed_to(Relation rel, BlockNumber nblocks) { pgshim_unreached("sift_extend_zeroed_to"); }
