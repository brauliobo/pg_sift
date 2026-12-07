/*
 * test/unit/table/f2/fetch_abort.c - the fetch a transaction keeps for its rows (table/f2/fetch.c, tx_fetch_for): a fetch for another relation that fails to be made leaves no fetch whose
 * context is gone, so that the abort that follows does not read it; a manifest that moved gives the kept fetch up for a new one.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "table/f2/fetch.c"

MemoryContext TopTransactionContext = (MemoryContext) 1;
static bool fail_begin;
static int	unrefs;
static uint64 manifest_version = 1;

uint64
sift_vis_f2_manifest_now(Relation index)
{
	return manifest_version;
}

SiftF2Store *
sift_f2_store_open(Relation rel)
{
	return (SiftF2Store *) rel;
}

SiftColDeltaScan *
sift_col_delta_scan_begin(Relation rel, SiftTblVis *vis, MemoryContext cx, bool point_lookup)
{
	if (fail_begin)
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory")));
	return NULL;
}

void
sift_f2_gbuf_unref(SiftF2GranuleBuf *gb)
{
	unrefs++;
}

void
sift_xact_callback(XactCallback cb, void *arg)
{
}

void
sift_subxact_callback(SubXactCallback cb, void *arg)
{
}

static void
fetch_other(void *arg)
{
	(void) tx_fetch_for((Relation) arg);
}

int
main(void)
{
	struct TupleDescData desc = {.natts = 1};
	RelationData a = {.rd_id = 16384,.rd_att = &desc},
				b = {.rd_id = 16385,.rd_att = &desc};
	SiftTblF2Fetch *f;

	f = tx_fetch_for(&a);
	SIFT_CHECKF(f != NULL && tx_fetch == f, "the transaction keeps a fetch for its relation");
	f->gb = (SiftF2GranuleBuf *) &a;
	SIFT_CHECKF(tx_fetch_for(&a) == f && unrefs == 0, "the same manifest keeps the fetch and its granule");
	manifest_version++;
	f = tx_fetch_for(&a);
	SIFT_CHECKF(tx_fetch == f && tx_manifest_version == manifest_version && f->gb == NULL && unrefs == 1,
				"a moved manifest gives the granule back and makes a new fetch: %d", unrefs);
	f->gb = (SiftF2GranuleBuf *) &a;
	fail_begin = true;
	SIFT_CHECKF(!pgshim_try(fetch_other, &b), "the fetch for another relation fails to be made");
	SIFT_CHECKF(tx_fetch == NULL, "a failed fetch leaves none whose context it deleted");
	fail_begin = false;
	tx_fetch_xact_callback(XACT_EVENT_ABORT, NULL);
	SIFT_CHECKF(unrefs == 2, "the granule of the fetch is given back once: %d", unrefs);
	{
		SiftF2GranuleBuf sb = {.refcnt = 1};

		f = tx_fetch_for(&a);
		f->gb = &sb;
		f->gb_ext_held = true;
		sb.ext_holds = 1;
		tx_fetch_subxact_callback(SUBXACT_EVENT_ABORT_SUB, 2, 1, NULL);
		SIFT_CHECKF(f->gb == NULL && !f->gb_ext_held && sb.ext_holds == 0 && unrefs == 3,
					"subxact abort drops tx_fetch granule and releases ext_holds: ext=%d unrefs=%d", sb.ext_holds, unrefs);
		tx_fetch_xact_callback(XACT_EVENT_ABORT, NULL);
	}
	return sift_check_summary();
}
