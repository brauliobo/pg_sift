/*
 * test/unit/table/f2/mvcc_any.c - what a snapshot that takes any row (CLUSTER, VACUUM FULL, CREATE INDEX) and a dirty one see of a sift_table (table/f2/mvcc.c): the rows and column deltas
 * of committed writers ask the transaction log alone, never the process array (every TransactionIdIsInProgress takes ProcArrayLock and walks every backend), and the rows of a writer
 * that rolled back are gone while those of one still running are there. Every snapshot that is not MVCC judges a change as heapam does (core/xid_cache.h, R2-B4-10): SnapshotSelf sees the
 * changes of its own transaction, its deletes included, and not the inserts of a writer that runs. SnapshotNonVacuumable never keeps the insert of a writer that crashed (neither
 * committed nor aborted in the log), and a frozen deleter is settled without a question to the log.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "table/f2/mvcc.c"

#define WRITERS 4
#define RUNNING_XID 1100
#define ABORTED_XID 1101
#define OWN_XID 1102
#define CRASHED_XID 1103

static int	in_progress_calls;

bool
TransactionIdIsInProgress(TransactionId xid)
{
	in_progress_calls++;
	return xid == RUNNING_XID || xid == OWN_XID;
}

bool
TransactionIdDidCommit(TransactionId xid)
{
	SIFT_CHECKF(TransactionIdIsNormal(xid), "the log was asked of the special xid %u", xid);
	return xid != RUNNING_XID && xid != ABORTED_XID && xid != OWN_XID && xid != CRASHED_XID;
}

bool
TransactionIdDidAbort(TransactionId xid)
{
	return xid == ABORTED_XID;
}

bool
TransactionIdIsCurrentTransactionId(TransactionId xid)
{
	return xid == OWN_XID;
}

static void
check_snapshot(SnapshotType type, const char *what)
{
	static SiftRowVer vers[SIFT_GRANULE_ROWS];
	SnapshotData snap = {.snapshot_type = type};
	SiftTblVis	v = {.snap = &snap};
	SiftF2GranuleBuf gb = {.nrows = SIFT_GRANULE_ROWS,.vers = vers};
	uint64		sel[SIFT_DV_MASK_WORDS];
	bool		deltas = true;

	for (uint32 r = 0; r < SIFT_GRANULE_ROWS; r++)
		vers[r] = (SiftRowVer) {.xmin = 1000 + r % WRITERS};
	in_progress_calls = 0;
	if (type == SNAPSHOT_ANY)
		SIFT_CHECKF(sift_tbl_f2_vis_granule(&v, &gb, NULL, sel) == SIFT_GRANULE_ROWS, "%s: a row of a committed writer is not seen", what);
	for (uint32 r = 0; r < SIFT_GRANULE_ROWS; r++)
		deltas &= sift_tbl_f2_delta_visible(&v, vers[r].xmin, 0);
	SIFT_CHECKF(deltas, "%s: a column delta of a committed writer is not seen", what);
	SIFT_CHECKF(in_progress_calls == 0, "%s: a granule of %d committed writers asked the process array %d times", what, WRITERS, in_progress_calls);
	SIFT_CHECKF(!sift_tbl_f2_delta_visible(&v, RUNNING_XID, 0) && !sift_tbl_f2_delta_visible(&v, ABORTED_XID, 0), "%s: a column delta of a writer that did not commit is seen", what);
	if (type != SNAPSHOT_ANY)
		return;
	vers[0].xmin = RUNNING_XID;
	vers[1].xmin = ABORTED_XID;
	SIFT_CHECKF(sift_tbl_f2_vis_granule(&v, &gb, NULL, sel) == SIFT_GRANULE_ROWS - 1 && (sel[0] & 3) == 1, "%s: the row of a running writer is gone or the aborted one is there", what);
}

typedef struct SeesCase
{
	SnapshotType type;
	TransactionId xid;
	bool		insert;
	bool		want;
} SeesCase;

/* What each kind of snapshot that is not MVCC sees of an insert or a delete of its own transaction, of a writer that runs, one that committed and one that aborted */
static void
check_nonmvcc_sees(void)
{
	static const SeesCase cases[] = {
		{SNAPSHOT_SELF, OWN_XID, true, true}, {SNAPSHOT_SELF, OWN_XID, false, true},
		{SNAPSHOT_SELF, RUNNING_XID, true, false}, {SNAPSHOT_SELF, RUNNING_XID, false, false},
		{SNAPSHOT_SELF, 1000, true, true}, {SNAPSHOT_SELF, 1000, false, true}, {SNAPSHOT_SELF, ABORTED_XID, true, false},
		{SNAPSHOT_DIRTY, OWN_XID, true, true}, {SNAPSHOT_DIRTY, OWN_XID, false, true},
		{SNAPSHOT_DIRTY, RUNNING_XID, true, true}, {SNAPSHOT_DIRTY, RUNNING_XID, false, false},
		{SNAPSHOT_DIRTY, 1000, false, true}, {SNAPSHOT_DIRTY, ABORTED_XID, true, false},
		{SNAPSHOT_ANY, OWN_XID, true, true}, {SNAPSHOT_ANY, 1000, false, false}, {SNAPSHOT_ANY, ABORTED_XID, true, false},
		{SNAPSHOT_NON_VACUUMABLE, RUNNING_XID, true, true}, {SNAPSHOT_NON_VACUUMABLE, ABORTED_XID, true, false},
		{SNAPSHOT_NON_VACUUMABLE, OWN_XID, true, true}, {SNAPSHOT_NON_VACUUMABLE, 1000, true, true}, {SNAPSHOT_NON_VACUUMABLE, CRASHED_XID, true, false},
		{SNAPSHOT_ANY, CRASHED_XID, true, false}, {SNAPSHOT_SELF, CRASHED_XID, true, false}, {SNAPSHOT_DIRTY, CRASHED_XID, true, false},
		{SNAPSHOT_TOAST, RUNNING_XID, true, true}, {SNAPSHOT_TOAST, RUNNING_XID, false, false}, {SNAPSHOT_TOAST, 1000, false, true},
	};

	for (size_t i = 0; i < lengthof(cases); i++)
	{
		SnapshotData snap = {.snapshot_type = cases[i].type};
		SiftTblVis	v = {.snap = &snap};
		bool		got = sift_xid_snapshot_sees(&snap, cases[i].xid, 0, cases[i].insert);

		SIFT_CHECKF(got == cases[i].want, "snapshot type %d, xid %u, %s: seen %d, want %d", (int) cases[i].type, cases[i].xid, cases[i].insert ? "insert" : "delete", got, cases[i].want);
		SIFT_CHECKF(change_visible(&v, cases[i].xid, 0, cases[i].insert) == got, "snapshot type %d, xid %u: the table and the index judge apart", (int) cases[i].type, cases[i].xid);
	}
}

/* A frozen or invalid xid is settled: every insert is there, every delete is done but for SnapshotAny, which takes every row */
static void
check_special_xids(void)
{
	static const SnapshotType types[] = {SNAPSHOT_SELF, SNAPSHOT_DIRTY, SNAPSHOT_ANY, SNAPSHOT_NON_VACUUMABLE, SNAPSHOT_TOAST};
	static const TransactionId xids[] = {InvalidTransactionId, FrozenTransactionId, BootstrapTransactionId};

	for (size_t i = 0; i < lengthof(types); i++)
		for (size_t x = 0; x < lengthof(xids); x++)
		{
			SnapshotData snap = {.snapshot_type = types[i]};
			SiftTblVis	v = {.snap = &snap};

			SIFT_CHECKF(change_visible(&v, xids[x], 0, true), "snapshot type %d: the insert of xid %u is not seen", (int) types[i], xids[x]);
			SIFT_CHECKF(change_visible(&v, xids[x], 0, false) == (types[i] != SNAPSHOT_ANY), "snapshot type %d: the delete of xid %u judged wrong", (int) types[i], xids[x]);
		}
}

int
main(void)
{
	check_nonmvcc_sees();
	check_special_xids();
	check_snapshot(SNAPSHOT_ANY, "any");
	check_snapshot(SNAPSHOT_DIRTY, "dirty");
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
void sift_dv_read_coverage(void) { pgshim_unreached("sift_dv_read_coverage"); }
uint32 sift_dv_stream_len(Relation rel, BlockNumber dv_blk) { pgshim_unreached("sift_dv_stream_len"); }
SiftDv * sift_dvd_deserialize(const char *bytes, uint32 len, uint64 part_gen, uint64 dv_gen, const uint16 *granule_rows, const SiftDvOps *ops, const char **why) { pgshim_unreached("sift_dvd_deserialize"); }
void sift_dvd_horizon_open(SiftDvHorizon *h) { pgshim_unreached("sift_dvd_horizon_open"); }
void sift_granule_tids(const SiftGranuleView *v, uint64 *out) { pgshim_unreached("sift_granule_tids"); }
void sift_index_ident(void) { pgshim_unreached("sift_index_ident"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
void * sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len) { pgshim_unreached("sift_part_read_section"); }
