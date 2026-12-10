/*
 * test/unit/table/f2/dirty_skew.c - SNAPSHOT_DIRTY and raw row-version manifest-skew & DV-tail refresh invariants:
 *   1. Neon's hardening window between manifest_now and horizon_read_guard re-checks manifest_now inside PG_TRY before dirty_dead.
 *   2. sift_tbl_f2_locate_visible retries when manifest moves during dirty_dead and refreshes DV tails via sift_dvd_part_takes.
 *   3. row_visible rejects SNAPSHOT_DIRTY so no unguarded dirty path remains.
 *   4. sift_tbl_f2_row_raw_versions (state.c) refreshes DV tails, guards NULL pin (slab rows), and retries on manifest skew.
 */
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

uint64
sift_vis_f2_manifest_now(Relation index pg_attribute_unused())
{
	return mock_manifest_ver;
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
sift_pend_del_log(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry pg_attribute_unused(), uint64 epoch pg_attribute_unused())
{
	return NULL;
}

bool
sift_tbl_f2_locate_or_wait(Relation rel pg_attribute_unused(), SiftF2Store *store pg_attribute_unused(), uint64 tid pg_attribute_unused(),
						   Snapshot snapshot pg_attribute_unused(), SiftF2Loc *loc, bool *waiting)
{
	locate_calls++;
	if (mock_locate_waiting)
	{
		*waiting = true;
		return false;
	}
	*waiting = false;
	*loc = mock_loc;
	return true;
}

bool
sift_f2_locate_cached_read(Relation rel pg_attribute_unused(), SiftF2Store *store pg_attribute_unused(),
						   uint64 tid pg_attribute_unused(), SiftF2Loc *loc)
{
	locate_calls++;
	*loc = mock_loc;
	return true;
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

	/* 1. Neon hardening: manifest skew between initial check and horizon_read_guard aborts before dirty_dead */
	reset_state(&pin, &gb);
	bump_in_guard = 1;
	SIFT_CHECK(sift_tbl_f2_locate_visible(NULL, &store, mock_tid, &vis, false, &loc, &ver, &waiting));
	SIFT_CHECKF(locate_calls == 2 && pin_dv_calls == 1 && guard_depth == 0 && unref_calls == 1 && ver == 11 && !waiting,
				"neon guard recheck retried once before dirty_dead (locate=%d dv=%d unref=%d ver=%llu)",
				locate_calls, pin_dv_calls, unref_calls, (unsigned long long) ver);

	/* 2. Post-guard manifest skew + DV-tail refresh via sift_dvd_part_takes */
	reset_state(&pin, &gb);
	bump_in_pin_dv = 1;
	use_refreshed_dv = true;
	SIFT_CHECKF(!sift_tbl_f2_locate_visible(NULL, &store, mock_tid, &vis, true, &loc, &ver, &waiting),
				"row deleted in refreshed DV tail is invisible after retry");
	SIFT_CHECKF(locate_calls == 2 && hold_calls == 2 && unhold_calls == 2 && loc.gb == NULL && !waiting,
				"skew retry unheld both attempts cleanly (locate=%d hold=%d unhold=%d)", locate_calls, hold_calls, unhold_calls);

	/* 3. Staged insert waiting returns true with waiting=true */
	reset_state(&pin, &gb);
	mock_locate_waiting = true;
	SIFT_CHECK(sift_tbl_f2_locate_visible(NULL, &store, mock_tid, &vis, true, &loc, &ver, &waiting));
	SIFT_CHECKF(waiting && loc.gb == NULL && hold_calls == 0, "waiting staged insert returns true with waiting=true");

	/* 4. Pre-fix row_visible path refuses SNAPSHOT_DIRTY */
	reset_state(&pin, &gb);
	SIFT_CHECKF(!pgshim_try(call_vis_point_dirty, &gb), "row_visible invariant rejects SNAPSHOT_DIRTY");
	pgshim_reset();

	/* 5. sift_tbl_f2_row_raw_versions / sift_row_state_read: DV-tail refresh, NULL pin, and manifest skew retry */
	reset_state(&pin, &gb);
	use_refreshed_dv = true;
	rs = sift_tbl_f2_row_raw_versions(NULL, mock_tid, &mock_loc, mock_manifest_ver, &retry);
	SIFT_CHECKF(!retry && rs.found && rs.xmax == 501 && pin.dv_current,
				"row_raw_versions refreshed DV tail and saw xmax=501 (got %u)", rs.xmax);

	reset_state(&pin, &gb);
	gb.pin = NULL;
	rs = sift_tbl_f2_row_raw_versions(NULL, mock_tid, &mock_loc, mock_manifest_ver, &retry);
	SIFT_CHECKF(!retry && rs.found && rs.xmax == InvalidTransactionId && pin_dv_calls == 0,
				"row_raw_versions handled NULL pin safely");

	reset_state(&pin, &gb);
	bump_in_guard = 1;
	use_refreshed_dv = true;
	rs = sift_row_state_read(NULL, mock_tid);
	SIFT_CHECKF(locate_calls == 2 && unref_calls == 2 && rs.xmax == 501 && guard_depth == 0,
				"sift_row_state_read retried on guard skew and returned xmax=501 (locate=%d xmax=%u)", locate_calls, rs.xmax);

	/* 6. SNAPSHOT_DIRTY scan delete visibility: vis_deletes preserves snap->xmin/xmax and scan_dirty_row populates them per row */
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
