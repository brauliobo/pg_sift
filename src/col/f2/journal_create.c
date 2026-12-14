#include "core/host.h"

#include "col/f2/journal.h"
#include "col/f2/meta.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/release_guard.h"
#include "core/shm/dsmreg.h"

static void
init_page(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	sift_f2_journal_init_page(img, arg, p == 0);
}

static void
sift_f2_journal_set_anchor(SiftXlog *x, Relation index, BlockNumber blk, bool v2, volatile bool *published)
{
	Page		p0;
	SiftColMetaPageData *m;

	*x = sift_xlog_start(index);
	p0 = sift_xlog_register(x, sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE), 0);
	m = SIFT_COL_META(p0);
	m->jrnl_blk = blk;
	if (v2)
	{
		if (m->common.format_minor < SIFT_F2_FMT_2_3)
			m->common.format_minor = SIFT_F2_FMT_2_3;
		m->common.compat_flags |= SIFT_F23_LOOKUP_JOURNAL_V2;
	}
	sift_meta_seal(p0, m->common.struct_size);
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strcmp(sift_test_dsm_fail, "journal_make") == 0)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: journal anchor was not published (journal_make)")));	/* check-errors: allow */
#endif
	sift_xlog_finish(x);
	*published = true;
	sift_xlog_release(x);
}

void
sift_f2_journal_create(Relation index, SiftKeyJrnlHeader *h)
{
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	SiftXlog *x = palloc0(sizeof(*x));
	uint32		holdoff = InterruptHoldoffCount;
	volatile bool published = false;

	sift_uncommitted_guard_init(guard, index);
	PG_TRY();
	{
		BlockNumber pages[1 + SIFT_KJ_SLOTS];
		for (int i = 0; i < lengthof(pages); i++)
			pages[i] = sift_uncommitted_guard_alloc_meta(guard, index);
		memcpy(h->slot_blk, pages + 1, sizeof(h->slot_blk));
		sift_f2_pages_write(index, pages, lengthof(pages), init_page, h);
		sift_f2_journal_set_anchor(x, index, pages[0], h->version == SIFT_KJ_VERSION_V2, &published);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		sift_uncommitted_guard_rethrow(guard, published);
	}
	PG_END_TRY();
	sift_uncommitted_guard_disarm(guard);
	pfree(x);
	pfree(guard);
}
