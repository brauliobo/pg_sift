/* Dirty scan relocation, staged waits and row-version checks on a located candidate. */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

#include "table/f2/mvcc.c"
#include "table/f2/row/state.c"

static uint64 mock_manifest_ver = 1;
static int	bump_in_guard = 0;
static int	bump_in_pin_dv = 0;
static int	guard_depth = 0;
static int	pin_dv_calls = 0;
static int	hold_calls = 0;
static int	unhold_calls = 0;
static int	unref_calls = 0;
static int	locate_calls = 0;
static bool mock_locate_waiting = false;
static uint64 mock_tid = ((uint64) 1 << 16) | 1;
static SiftDvGran mock_dvg;
static SiftDvGran mock_dvg_refreshed;
static bool use_refreshed_dv = false;
static SiftF2Loc mock_loc;

bool
sift_manifest_entry_current(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry pg_attribute_unused(),
							uint64 version, uint64 *ver_out)
{
	if (version != mock_manifest_ver)
		return false;
	if (ver_out != NULL)
		*ver_out = mock_manifest_ver;
	return true;
}

bool
sift_horizon_read_guard(Relation index pg_attribute_unused())
{
	guard_depth++;
	if (bump_in_guard > 0)
	{
		bump_in_guard--;
		mock_manifest_ver++;
	}
	return true;
}

void
sift_horizon_read_unguard(Relation index pg_attribute_unused(), bool guarded)
{
	if (guarded)
		guard_depth--;
}

SiftF2Store *
sift_f2_store_open(Relation rel pg_attribute_unused())
{
	return (SiftF2Store *) 0x1;
}

const uint64 *
sift_f2_gbuf_tids(SiftF2GranuleBuf *gb pg_attribute_unused())
{
	return &mock_tid;
}

SiftF2GranuleBuf *
sift_f2_gbuf_hold(SiftF2GranuleBuf *gb)
{
	hold_calls++;
	return gb;
}

void
sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb pg_attribute_unused())
{
	unhold_calls++;
}

void
sift_f2_gbuf_unref(SiftF2GranuleBuf *gb pg_attribute_unused())
{
	unref_calls++;
}

void
sift_tbl_rowlock_dirty_probe(Relation rel pg_attribute_unused(), uint64 tid pg_attribute_unused(),
							 const SiftPartitionEntry *entry pg_attribute_unused(), Snapshot snap pg_attribute_unused())
{
}

const SiftDvGran *
sift_f2_pin_dv_granule(Relation rel pg_attribute_unused(), SiftF2PartPin *pin, uint32 g pg_attribute_unused())
{
	pin_dv_calls++;
	if (bump_in_pin_dv > 0)
	{
		bump_in_pin_dv--;
		mock_manifest_ver++;
		return NULL;
	}
	if (pin->dv_current)
		return &mock_dvg;
	pin->dv_current = true;
	return use_refreshed_dv ? &mock_dvg_refreshed : &mock_dvg;
}

const SiftDvXmaxEntry *
sift_dv_find(const SiftDvGran *g, uint16 row, bool *dead)
{
	for (int i = 0; i < g->ndead; i++)
		if (g->rows[i] == row)
		{
			*dead = true;
			return &g->xmax[i];
		}
	*dead = false;
	return NULL;
}

void
sift_test_phase_wait(int phase pg_attribute_unused())
{
}

bool
sift_stage_find_delete(Relation rel pg_attribute_unused(), uint64 tid pg_attribute_unused(),
					   TransactionId *xmax pg_attribute_unused(), CommandId *cmax pg_attribute_unused(),
					   bool *has_succ pg_attribute_unused(), uint64 *succ pg_attribute_unused())
{
	return false;
}

const SiftPendDelLog *
sift_pend_del_log(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry pg_attribute_unused(), uint64 captured_version pg_attribute_unused(), uint64 epoch pg_attribute_unused())
{
	return NULL;
}

bool
sift_tbl_f2_wait_staged(Relation rel pg_attribute_unused(), uint64 tid pg_attribute_unused(), Snapshot snapshot pg_attribute_unused())
{
	return mock_locate_waiting;
}

bool
sift_f2_locate_checked(Relation rel, SiftF2Store *store pg_attribute_unused(), uint64 tid, SiftF2RowCheck check, void *arg, SiftF2Loc *loc, uint64 *version)
{
	locate_calls++;
	*loc = (SiftF2Loc) {0};
	if (mock_locate_waiting)
		return false;
	*loc = mock_loc;
	if (version != NULL)
		*version = mock_manifest_ver;
	check(rel, tid, loc, arg);
	return true;
}

bool
sift_f2_locate_checked_packed(Relation rel, SiftF2Store *store, uint64 tid, SiftF2RowCheck check, void *arg,
							  struct SiftF2PackedTry *packed pg_attribute_unused(), SiftF2Loc *loc, uint64 *version)
{
	return sift_f2_locate_checked(rel, store, tid, check, arg, loc, version);
}

bool
TransactionIdIsInProgress(TransactionId xid pg_attribute_unused())
{
	return false;
}

bool
TransactionIdDidCommit(TransactionId xid)
{
	return xid == 500 || xid == 501;
}

bool
TransactionIdDidAbort(TransactionId xid pg_attribute_unused())
{
	return false;
}

bool
TransactionIdIsCurrentTransactionId(TransactionId xid pg_attribute_unused())
{
	return false;
}

static void
reset_state(SiftF2PartPin *pin, SiftF2GranuleBuf *gb)
{
	static uint16 dead_rows[1] = {0};
	static SiftDvXmaxEntry dead_xmax[1] = {{.xmax = 501,.cmax = 0}};

	mock_manifest_ver = 10;
	bump_in_guard = 0;
	bump_in_pin_dv = 0;
	guard_depth = 0;
	pin_dv_calls = 0;
	hold_calls = 0;
	unhold_calls = 0;
	unref_calls = 0;
	locate_calls = 0;
	mock_locate_waiting = false;
	use_refreshed_dv = false;
	mock_dvg = (SiftDvGran) {0};
	mock_dvg_refreshed = (SiftDvGran) {.ndead = 1,.rows = dead_rows,.xmax = dead_xmax};
	*pin = (SiftF2PartPin) {.dv_current = true,.desc = {.dv_blk = 10,.ndead = 1,.flags = 0}};
	*gb = (SiftF2GranuleBuf) {.pin = pin,.nrows = 1,.is_all_frozen = true};
	mock_loc = (SiftF2Loc) {.gb = gb,.row = 0,.entry = {.part_id = 1,.pend_del_blk = InvalidBlockNumber}};
}

static void
call_vis_point_dirty(void *arg)
{
	SiftF2GranuleBuf *gb = arg;
	SnapshotData snap = {.snapshot_type = SNAPSHOT_DIRTY};
	SiftTblVis	vis = {.snap = &snap};

	(void) sift_tbl_f2_vis_point(&vis, gb, 0, &mock_loc.entry);
}

int
main(void)
{
	SiftF2PartPin pin;
	SiftF2GranuleBuf gb;
	SiftF2Store *store = NULL;
	SnapshotData snap = {.snapshot_type = SNAPSHOT_DIRTY};
	SiftTblVis	vis = {.snap = &snap};
	SiftF2Loc	loc;
	uint64		ver = 0;
	bool		waiting = false;
	bool		retry = false;
	SiftRowState rs;

	pgshim_error_hook = pgtry_throw;

	reset_state(&pin, &gb);
	bump_in_guard = 1;
	SIFT_CHECK(!sift_tbl_f2_vis_dirty_point(&vis, &gb, 0, &mock_loc.entry, mock_manifest_ver, &retry));
	SIFT_CHECKF(retry && pin_dv_calls == 0 && guard_depth == 0, "guard skew invalidates the scan before reading its deletion vector");

	reset_state(&pin, &gb);
	bump_in_pin_dv = 1;
	use_refreshed_dv = true;
	SIFT_CHECK(!sift_tbl_f2_vis_dirty_point(&vis, &gb, 0, &mock_loc.entry, mock_manifest_ver, &retry));
	SIFT_CHECKF(retry && guard_depth == 0, "skew during a deletion-vector read invalidates the scan");
	SIFT_CHECKF(!sift_tbl_f2_locate_visible(NULL, &store, mock_tid, &vis, true, &loc, &ver, &waiting, NULL),
				"row deleted in the refreshed deletion vector is invisible");
	SIFT_CHECKF(locate_calls == 1 && hold_calls == 0 && unref_calls == 1 && loc.gb == NULL && !waiting,
				"only a visible result transfers a granule hold");

	/* Staged insert waiting returns true with waiting=true */
	reset_state(&pin, &gb);
	mock_locate_waiting = true;
	SIFT_CHECK(sift_tbl_f2_locate_visible(NULL, &store, mock_tid, &vis, true, &loc, &ver, &waiting, NULL));
	SIFT_CHECKF(waiting && loc.gb == NULL && hold_calls == 0, "waiting staged insert returns true with waiting=true");

	/* row_visible path refuses SNAPSHOT_DIRTY */
	reset_state(&pin, &gb);
	SIFT_CHECKF(!pgshim_try(call_vis_point_dirty, &gb), "row_visible invariant rejects SNAPSHOT_DIRTY");
	pgshim_reset();

	reset_state(&pin, &gb);
	use_refreshed_dv = true;
	rs = sift_row_state_read(NULL, mock_tid);
	SIFT_CHECKF(locate_calls == 1 && unref_calls == 1 && rs.found && rs.xmax == 501 && pin.dv_current,
				"the row state reads the refreshed deletion vector and releases the candidate");

	reset_state(&pin, &gb);
	gb.pin = NULL;
	rs = sift_row_state_at(NULL, mock_tid, &mock_loc);
	SIFT_CHECKF(rs.found && rs.xmax == InvalidTransactionId && pin_dv_calls == 0 && guard_depth == 0,
				"a slab row needs no deletion vector");

	/* SNAPSHOT_DIRTY scan delete visibility: vis_deletes preserves snap->xmin/xmax and scan_dirty_row populates them per row */
	{
		static uint16 drows[1] = {0};
		static SiftDvXmaxEntry dxmax[1] = {{.xmax = 501,.cmax = 0}};
		uint64		sel[SIFT_DV_MASK_WORDS] = {1};
		SiftF2Loc	reloc = {0};
		bool		use_reloc = false;

		reset_state(&pin, &gb);
		mock_dvg = (SiftDvGran) {.ndead = 1,.rows = drows,.xmax = dxmax};
		snap = (SnapshotData) {.snapshot_type = SNAPSHOT_DIRTY,.xmin = 123,.xmax = 456};
		vis = (SiftTblVis) {.snap = &snap};
		SIFT_CHECKF(sift_tbl_f2_vis_deletes(&vis, &gb, NULL, sel) == 0 && snap.xmin == 123 && snap.xmax == 456,
					"vis_deletes supports SNAPSHOT_DIRTY and preserves dirty snapshot xids");
		mock_dvg = (SiftDvGran) {0};
		gb.is_all_frozen = false;
		gb.is_single_xact = true;
		gb.single_xmin = 500;
		SIFT_CHECKF(sift_tbl_f2_vis_scan_dirty_row(&vis, &store, &gb, 0, &mock_loc.entry, mock_manifest_ver, &reloc, &use_reloc) &&
					!use_reloc && snap.xmin == InvalidTransactionId && snap.xmax == InvalidTransactionId,
					"vis_scan_dirty_row clears stale dirty snapshot xids and accepts committed row");
		bump_in_pin_dv = 1;
		use_refreshed_dv = true;
		SIFT_CHECKF(!sift_tbl_f2_vis_scan_dirty_row(&vis, &store, &gb, 0, &mock_loc.entry, mock_manifest_ver, &reloc, &use_reloc) &&
					locate_calls == 1,
					"vis_scan_dirty_row retries via locate_visible on manifest skew");
	}

	pgshim_error_hook = NULL;
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
uint16 sift_dv_mask64(const SiftDvGran *g, Snapshot snap, uint64 *words128) { pgshim_unreached("sift_dv_mask64"); }
const SiftTidIndexEntry * sift_f2_pin_tidx(Relation rel, SiftF2PartPin *pin) { pgshim_unreached("sift_f2_pin_tidx"); }
SiftXidStatus sift_xid_cache_status(SiftXidCache *c, TransactionId xid) { pgshim_unreached("sift_xid_cache_status"); }
