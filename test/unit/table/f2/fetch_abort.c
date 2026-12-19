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

static SubXactCallback saved_subxact_cb;
static void *saved_subxact_arg;

int
sift_xact_callback(XactCallback cb, void *arg)
{
	return 0;
}

void
sift_subxact_callback(SubXactCallback cb, void *arg)
{
	saved_subxact_cb = cb;
	saved_subxact_arg = arg;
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
	/* Subtransaction abort drops tx_fetch and decrements ext_holds before unref */
	{
		SiftF2GranuleBuf dummy_gb = {.ext_holds = 1};

		fail_begin = false;
		f = tx_fetch_for(&a);
		SIFT_CHECK(saved_subxact_cb != NULL && tx_fetch == f);
		f->gb = &dummy_gb;
		f->gb_ext_held = true;
		saved_subxact_cb(SUBXACT_EVENT_COMMIT_SUB, 2, 1, saved_subxact_arg);
		SIFT_CHECKF(tx_fetch == f && dummy_gb.ext_holds == 1 && unrefs == 2,
					"subxact commit must keep tx_fetch and its granule");
		saved_subxact_cb(SUBXACT_EVENT_ABORT_SUB, 2, 1, saved_subxact_arg);
		SIFT_CHECKF(tx_fetch == NULL && dummy_gb.ext_holds == 0 && unrefs == 3,
					"subxact abort must drop ext_holds and unref once: ext=%d unrefs=%d", dummy_gb.ext_holds, unrefs);
	}
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_f2_pin_release(SiftF2PartPin *pin) { pgshim_unreached("sift_f2_pin_release"); }
