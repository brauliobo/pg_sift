/*
 * test/unit/col/f2/shard_io.c - an error in the set-up of a flush of a hot directory or of a promotion (col/f2/l0/shard_io.c), the load of the directory or the reservation of its pages,
 * gives back the entry of the hot partition the backend holds and every page it reserved: a backend that held on to them would starve the other partitions of entries, and stop at
 * the ninth one.
 */
#include "postgres.h"

#include "col/f2/l0/shard_io.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

sigjmp_buf *PG_exception_stack;
ErrorContextCallback *error_context_stack;

static int	reserved,
			fail_reserve_at = -1;
static bool fail_load;
static PGAlignedBlock dir_page;
char	   *BufferBlocks = dir_page.data;

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	SIFT_CHECK(blk == 7 && lockmode == BUFFER_LOCK_SHARE);
	return 1;
}

void
UnlockReleaseBuffer(Buffer buf)
{
	SIFT_CHECK(buf == 1);
}

void
pg_re_throw(void)
{
	siglongjmp(*PG_exception_stack, 1);
}

static void
throw_error(void)
{
	pg_re_throw();
}

static const char *
read_dir(void *ctx, BlockNumber blk, SiftPageType type)
{
	SIFT_CHECK(blk == 7 && type == SIFT_PT_L0_SLAB && fail_load);
	throw_error();
	return NULL;
}

void
sift_href_io_init(SiftHrefIo *h, Relation rel, uint32 part_id)
{
	*h = (SiftHrefIo) {.rel = rel,.part_id = part_id,.io = {.read_lock = read_dir}};
}

void
sift_href_io_reserve(SiftHrefIo *h, int n)
{
	while (h->npool < n)
	{
		if (h->npool == fail_reserve_at)
			throw_error();
		h->npool++;
		reserved++;
	}
}

void
sift_href_io_unreserve(SiftHrefIo *h)
{
	reserved -= h->npool;
	h->npool = 0;
}

FullTransactionId
ReadNextFullTransactionId(void)
{
	return FullTransactionIdFromEpochAndXid(0, 1000);
}

TransactionId
GetOldestNonRemovableTransactionId(Relation rel)
{
	return 900;
}

static SiftL0Table t;
static SiftL0ShardShm entry;

/* fn throws; true when the error reached the test */
static bool
fails(void (*fn) (void))
{
	volatile bool failed = false;

	reserved = 0;
	PG_TRY();
	{
		fn();
	}
	PG_CATCH();
	{
		failed = true;
	}
	PG_END_TRY();
	fail_load = false;
	fail_reserve_at = -1;
	return failed;
}

static void
flush(void)
{
	HotFlush	hf = {0};

	pg_atomic_init_u32(&entry.active, 1);
	flush_shared(&hf, NULL, &t, hold(&entry), 7);
}

static void
promote_new(void)
{
	promote(NULL, &entry, 1, NULL, NO_BLOCK, false);
}

static void
test_flush_load_fails(void)
{
	pg_atomic_init_u32(&entry.dir_blk, 3);
	fail_load = true;
	SIFT_CHECK(fails(flush));
	SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0, "a flush whose directory does not load gives its entry back: %d held, %u pins", nheld, pg_atomic_read_u32(&entry.active));
}

static void
test_flush_reserve_fails(void)
{
	pg_atomic_init_u32(&entry.dir_blk, 7);
	fail_reserve_at = 3;
	SIFT_CHECK(fails(flush));
	SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0 && reserved == 0, "a flush that cannot reserve its pages gives them and its entry back: %d held, %d reserved", nheld, reserved);
}

static void
test_promote_reserve_fails(void)
{
	fail_reserve_at = 5;
	SIFT_CHECK(fails(promote_new));
	SIFT_CHECKF(reserved == 0, "a promotion that cannot reserve its pages gives them back: %d reserved", reserved);
}

/* More errors than a backend holds entries: every one is given back, none is held at the ninth */
static void
test_many_errors(void)
{
	pg_atomic_init_u32(&entry.dir_blk, 3);
	for (int i = 0; i <= HELD_MAX; i++)
	{
		fail_load = true;
		SIFT_CHECK(fails(flush));
	}
	SIFT_CHECKF(nheld == 0 && pg_atomic_read_u32(&entry.active) == 0, "no entry stays held: %d", nheld);
}

int
main(void)
{
	pgshim_keep();
	SIFT_L0_SL(dir_page.data)->flags = SIFT_L0_SLAB_SHARD_DIR;
#ifndef __SANITIZE_THREAD__
	/* one thread; ThreadSanitizer does not find the jmp_buf of a PG_TRY that the ERROR goes to */
	test_flush_load_fails();
	test_flush_reserve_fails();
	test_promote_reserve_fails();
	if (sift_check_failures == 0)
		test_many_errors();
#endif
	return sift_check_summary();
}
