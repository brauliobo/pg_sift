/*
 * host_pg/f2_pg_prims.c - Canonical thin PostgreSQL leaf primitives shared by
 * Format 2 Rust orchestration modules (storage, compact, vacuum, tier, store,
 * scan, journal, tail, cache, check, root, and SIFT_TESTING SQL harnesses).
 *
 * Strictly thin SIFT_HOST_TRY wrappers around PG/manifest/lock/horizon leaf
 * APIs: zero domain logic, zero orchestration loops, zero state machines.
 */
#include "postgres.h"

#include "commands/vacuum.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/vacuum/run.h"
#include "core/bounds.h"
#include "core/f2/manifest/manifest.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/part_lock.h"
#include "core/u64set.h"
#include "host_pg/ffi_pg.h"

SiftStatus sift_f2_pg_ledger_has_src_try(const SiftDerivedLedger *prev, uint64 src_gen,
										 bool *has_out, SiftErrBuf *err);
SiftStatus sift_f2_pg_u64set_add_try(SiftU64Set *set, uint64 val, SiftErrBuf *err);
SiftStatus sift_f2_pg_xform_read_root_try(Relation rel, SiftTransformRootView *rv_out,
										  bool *ok_out, SiftErrBuf *err);
void sift_f2_pg_xform_root_free(SiftTransformRootView *rv);
void sift_f2_pg_xform_visit(int tag);

SiftStatus sift_f2_pg_mf_read_parts_try(Relation rel, const SiftPartitionEntry *e,
										SiftPartDesc **out, int *np_out, SiftErrBuf *err);
SiftStatus sift_f2_pg_mf_read_range_try(Relation rel, const uint8 *lo, const uint8 *hi,
										SiftManifestRead *out, SiftErrBuf *err);
SiftStatus sift_f2_pg_mf_commit_update_try(Relation rel, uint64 part_id, const uint8 *key_lo,
										   const SiftPartDesc *update, const SiftPartDesc *expect,
										   int nupdate, const SiftExtent *release, int nrelease,
										   SiftErrBuf *err);
SiftStatus sift_f2_pg_horizon_vac_begin_try(Relation rel, SiftErrBuf *err);
SiftStatus sift_f2_pg_vac_delay_point_try(SiftErrBuf *err);
SiftStatus sift_f2_pg_meta_manifest_version_try(Relation rel, uint64 *ver_out, SiftErrBuf *err);
bool sift_f2_pg_maint_step_budget_spent(void);
SiftStatus sift_f2_pg_check_interrupts_try(SiftErrBuf *err);

SiftStatus
sift_f2_pg_mf_read_parts_try(Relation rel, const SiftPartitionEntry *e,
							 SiftPartDesc **out, int *np_out, SiftErrBuf *err)
{
	SiftStatus	st;

	*out = NULL;
	*np_out = 0;
	SIFT_HOST_TRY(err, st)
	{
		*out = sift_manifest_read_parts(rel, e, np_out);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_mf_read_range_try(Relation rel, const uint8 *lo, const uint8 *hi,
							 SiftManifestRead *out, SiftErrBuf *err)
{
	SiftStatus	st;

	memset(out, 0, sizeof(*out));
	SIFT_HOST_TRY(err, st)
	{
		*out = sift_manifest_read_range(rel, lo, hi);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_mf_commit_update_try(Relation rel, uint64 part_id, const uint8 *key_lo,
								const SiftPartDesc *update, const SiftPartDesc *expect,
								int nupdate, const SiftExtent *release, int nrelease,
								SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		SiftManifestEdit ed = {
			.part_id = part_id,
			.key_lo = key_lo,
			.update_parts = update,
			.expect_parts = expect,
			.nupdate = nupdate,
			.release = release,
			.nrelease = nrelease
		};

		sift_manifest_commit(rel, &ed);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_horizon_vac_begin_try(Relation rel, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		sift_horizon_vacuum_read_begin(rel);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_vac_delay_point_try(SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		sift_vacuum_delay_point();
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_meta_manifest_version_try(Relation rel, uint64 *ver_out, SiftErrBuf *err)
{
	SiftStatus	st;

	*ver_out = 0;
	SIFT_HOST_TRY(err, st)
	{
		*ver_out = sift_col_meta_read(rel).manifest_version;
	}
	SIFT_HOST_CATCH();
	return st;
}

bool
sift_f2_pg_maint_step_budget_spent(void)
{
	return sift_maint_step_spent(sift_f2_step_budget());
}

SiftStatus
sift_f2_pg_check_interrupts_try(SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		CHECK_FOR_INTERRUPTS();
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_ledger_has_src_try(const SiftDerivedLedger *prev, uint64 src_gen,
							  bool *has_out, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (prev == NULL || sift_derived_record(prev, src_gen) != NULL)
			*has_out = true;
		else
		{
			int			pos = sift_derived_lower(prev, src_gen);
			SiftDerivedRecord tmp;

			*has_out = sift_derived_next_record(prev, src_gen, &pos, &tmp);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_u64set_add_try(SiftU64Set *set, uint64 val, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		(void) sift_u64set_add(set, val);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_f2_pg_xform_read_root_try(Relation rel, SiftTransformRootView *rv_out,
							   bool *ok_out, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		*ok_out = sift_transform_read_root(rel, rv_out);
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_f2_pg_xform_root_free(SiftTransformRootView *rv)
{
	sift_transform_root_free(rv);
}

void
sift_f2_pg_xform_visit(int tag)
{
#ifdef SIFT_TESTING
	switch (tag)
	{
		case 1:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, resolve_preagg_visits, count));
			break;
		case 2:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, source_gens_visits, count));
			break;
		case 3:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, to_scope_log_visits, count));
			break;
		case 4:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, has_folded_visits, count));
			break;
		default:
			break;
	}
#else
	(void) tag;
#endif
}
