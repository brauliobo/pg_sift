#include "postgres.h"
#include "executor/instrument.h"
#include "utils/timestamp.h"
#include "core/bounds.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "commands/defrem.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "pgstat.h"
#include "tcop/pquery.h"
#include "agg/ffi.h"
#include "col/f2/compact/compact.h"
#include "col/f2/ffi.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/scope/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/vacuum/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/f2/manifest/ffi.h"
#include "core/maint/maint.h"
#include "core/scan_types.h"
#include "core/shm/ffi.h"
#include "core/sql/inspect_ops.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"
#include "table/ffi.h"

extern bool sift_rs_tier_sql_clear_policy(Oid relid);
extern void sift_rs_tier_sql_status(ReturnSetInfo *rsi);

extern void sift_f2c_par_read_wide(SharedFileSet *fs, uint32 share, uint32 n, SiftExtent *dst);
void sift_f2c_par_read_wide(SharedFileSet *fs, uint32 share, uint32 n, SiftExtent *dst)
{
	char name[MAXPGPATH];
	BufFile *f;
	snprintf(name, MAXPGPATH, "sift_compact_wide.%u", share);
	f = BufFileOpenFileSet(&fs->fs, name, O_RDONLY, false);
	BufFileReadExact(f, dst, (Size) n * sizeof(SiftExtent));
	BufFileClose(f);
}
extern void sift_f2c_par_dsm_fail(const char *tag);
void sift_f2c_par_dsm_fail(const char *tag)
{
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, tag) != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: parallel compaction injected failure (%s)", tag))); /* check-errors: allow */
#endif
}
extern void sift_f2v_par_leader_ptrs(SiftParLeader *ldr, void **sh, void **pt);
void sift_f2v_par_leader_ptrs(SiftParLeader *ldr, void **sh, void **pt)
{
	*sh = ldr->shared;
	*pt = ldr->parts;
}
extern uint64 sift_f2c_derived_part_preagg_off(const SiftDerivedListPart *part);
uint64 sift_f2c_derived_part_preagg_off(const SiftDerivedListPart *part) { return part->hdr.preagg_off; }
extern uint16 sift_f2c_derived_view_nout(const SiftDerivedListBuildView *view);
uint16 sift_f2c_derived_view_nout(const SiftDerivedListBuildView *view) { return view->header.n_out; }
extern void sift_f2c_derived_cubes_fields(const SiftPreaggPart *part, const void **c, const void **sk, int *nc);
void sift_f2c_derived_cubes_fields(const SiftPreaggPart *part, const void **c, const void **sk, int *nc)
{
	*c = part->cube;
	*sk = part->sketches;
	*nc = part->hdr.ncubes;
}
extern void *sift_f2c_hyb_derived_preagg(const SiftDerivedListPart *part);
void *sift_f2c_hyb_derived_preagg(const SiftDerivedListPart *part) { return part->preagg; }
extern void sift_f2c_hyb_copy_preagg_plan(SiftPreaggPlan *pa, const SiftPreaggPart *pp0, const SiftPreaggDecl *decl, int nc, bool extrema);
void sift_f2c_hyb_copy_preagg_plan(SiftPreaggPlan *pa, const SiftPreaggPart *pp0, const SiftPreaggDecl *decl, int nc, bool extrema)
{
	pa->ncubes = pp0->hdr.ncubes;
	pa->ncols = nc;
	pa->extrema_counts = extrema;
	for (int k = 0; k < pp0->hdr.ncubes; k++)
	{
		pa->cube[k] = pp0->cube[k];
		memcpy(pa->sketches[k], pp0->sketches[k], sizeof(pp0->sketches[k]));
		if (sift_preagg_cube_declared(decl, &pp0->cube[k]))
			pa->exempt |= UINT64_C(1) << k;
	}
}
extern Oid sift_f2c_preagg_am(void);
Oid sift_f2c_preagg_am(void) { return sift_catalog()->preagg_am; }
extern Relation sift_f2c_preagg_heap(Relation rel);
Relation sift_f2c_preagg_heap(Relation rel) { return rel->rd_index ? table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock) : rel; }
extern Oid sift_f2c_index_am(Oid oid);
Oid sift_f2c_index_am(Oid oid) { return sift_relid_relam(oid); }
extern bool sift_f2c_needs_dicts(Relation idx);
bool sift_f2c_needs_dicts(Relation idx)
{
	bool needs = false;
	if (idx->rd_options != NULL)
	{
		const SiftPreaggIndexOptions *o = (const SiftPreaggIndexOptions *) idx->rd_options;
		needs = o->measures != 0 || o->sketches != 0 || o->unnest != 0 || o->dims != 0 || o->list_lookup != 0 || o->element_enum != 0;
	}
	for (int i = 0; !needs && i < idx->rd_att->natts; i++)
		if (!TupleDescAttr(idx->rd_att, i)->attbyval || idx->rd_index->indkey.values[i] <= 0)
			needs = true;
	return needs;
}
extern bool sift_f2v_vm_bounds(Relation h, BlockNumber *nb, BlockNumber *nvm);
bool sift_f2v_vm_bounds(Relation h, BlockNumber *nb, BlockNumber *nvm)
{
	if (h->rd_rel->relam != HEAP_TABLE_AM_OID)
	{
		*nb = *nvm = 0;
		return false;
	}
	*nb = RelationGetNumberOfBlocks(h);
	*nvm = smgrexists(RelationGetSmgr(h), VISIBILITYMAP_FORKNUM) ? smgrnblocks(RelationGetSmgr(h), VISIBILITYMAP_FORKNUM) : 0;
	return true;
}
extern void sift_f2v_stat_add(int stat, int64 delta);
void sift_f2v_stat_add(int stat, int64 delta) { sift_stat_add((SiftStat) stat, delta); }
extern void sift_f2v_report_vacuum(Relation rel, uint64 live, uint64 dead);
void sift_f2v_report_vacuum(Relation rel, uint64 live, uint64 dead) { sift_pgstat_report_vacuum(rel, live, dead, GetCurrentTimestamp()); }
extern void sift_f2v_drop_dsm_wide_fail(void);
void sift_f2v_drop_dsm_wide_fail(void)
{
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "wide_extents") != NULL)
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("sift test: the wide values of a part cannot be read (wide_extents)"))); /* check-errors: allow */
#endif
}
extern int sift_f2v_req_check(Relation r, int kind);
int sift_f2v_req_check(Relation r, int kind)
{
	if (!sift_maint_options(r)->enabled)
		return 0;
	if (r->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker())
		return -1;
	if (kind != SIFT_MK_TAIL_SHRINK ||
		(r->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(r->rd_rel->relam)))
		return 1;
	return (sift_col_meta_read(r).common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0;
}
extern int sift_f2v_index_delta_fold(int mode);
int sift_f2v_index_delta_fold(int mode)
{
	int fold = mode != SIFT_COMPACT_FOREGROUND ? 0 : 1;
	if (fold == 1 && ActivePortal != NULL && ActivePortal->commandTag == CMDTAG_VACUUM)
	{
		List *options = castNode(VacuumStmt, linitial_node(PlannedStmt, ActivePortal->stmts)->utilityStmt)->options;
		SIFT_LINEAR_WALK(walk, list_length(options));
		foreach_node(DefElem, opt, options)
		{
			SIFT_WALK_STEP(walk);
			if (strcmp(opt->defname, "freeze") == 0 && defGetBoolean(opt))
				fold = 2;
		}
	}
	return fold;
}
extern void sift_f2v_limits_cd_fold(uint32 *mp, uint64 *fb, uint32 *lm);
void sift_f2v_limits_cd_fold(uint32 *mp, uint64 *fb, uint32 *lm)
{
	*mp = (uint32) sift_limit(col_delta_max_pages, SIFT_COL_DELTA_MAX_PAGES);
	*fb = sift_limit(col_delta_fold_budget, SIFT_COL_DELTA_HIGH_FOLD_BUDGET);
	*lm = (uint32) sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX);
}
extern void sift_f2v_maint_ring_swap(bool open, BufferAccessStrategy *saved);
void sift_f2v_maint_ring_swap(bool open, BufferAccessStrategy *saved)
{
	if (open)
	{
		*saved = sift_maint_ring;
		sift_maint_ring_open();
	}
	else
		sift_maint_ring = (BufferAccessStrategy) (*saved);
}
extern void sift_f2v_policy_index(Relation rel, int *l0, double *sc);
void sift_f2v_policy_index(Relation rel, int *l0, double *sc)
{
	*l0 = sift_col_options(rel)->compact_l0_threshold;
	*sc = sift_col_options(rel)->dead_scale_factor;
}
extern SiftStatus sift_vac_drop_clock_horizon(Relation rel, const SiftF2Store *store, int slot, int64 cutoff, int64 *clock, uint64 *horizon, SiftErrBuf *err);
SiftStatus sift_vac_drop_clock_horizon(Relation rel, const SiftF2Store *store, int slot, int64 cutoff, int64 *clock, uint64 *horizon, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Oid typid = TupleDescAttr(RelationGetDescr(rel), store->leaf_attno[store->spec.time_cols[slot] - 1] - 1)->atttypid;
		*clock = typid == TIMESTAMPTZOID ? cutoff : DatumGetTimestamp(DirectFunctionCall1(timestamptz_timestamp, TimestampTzGetDatum(cutoff)));
		*horizon = U64FromFullTransactionId(FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(rel)));
	}
	SIFT_HOST_CATCH();
	return st;
}
PG_FUNCTION_INFO_V1(sift_clear_tier_policy);
PG_FUNCTION_INFO_V1(sift_tier_status);
Datum sift_clear_tier_policy(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(sift_rs_tier_sql_clear_policy(PG_GETARG_OID(0)));
}
Datum sift_tier_status(PG_FUNCTION_ARGS)
{
	InitMaterializedSRF(fcinfo, 0);
	sift_rs_tier_sql_status((ReturnSetInfo *) fcinfo->resultinfo);
	return (Datum) 0;
}
