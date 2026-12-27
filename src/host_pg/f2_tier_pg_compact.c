/*
 * host_pg/f2_tier_pg_compact.c - Thin SIFT_HOST_TRY-guarded PG/libcurl leaf
 * primitives, SQL/worker trampolines, and globals for Format 2 Tier, Curl,
 * Compact, and Vacuum.
 */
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
#include "agg/stats.h"
#include "col/f2/compact/adopt.h"
#include "col/f2/drop/parts.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/tail_int.h"
#include "col/f2/test_int.h"
#include "col/f2/tier/cache_int.h"
#include "col/f2/tier/curlabi.h"
#include "col/f2/tier/host.h"
#include "col/f2/vacuum/vm.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/crash_point.h"
#include "core/dispatch.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/test.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/owner_sql.h"
#include "core/parbuild.h"
#include "core/shm/dsmreg.h"
#include "core/sql/sql.h"
#include "core/steps.h"
#include "host_pg/ffi_pg.h"
#include "table/f2/tbl.h"
#include "col/f2/vacuum/tail.h"
#define SIFT_MAINT_COMMIT_TRANCHE "sift_f2_maint_commit"

int sift_dead_rewrite_pct = 10;
const SiftCompactFold *sift_compact_fold = NULL;
extern LWLock *sift_maint_par_commit_lock_ptr;
static uint32 policies_hash;
static char *sift_tier_cache_dir = NULL;
#ifdef SIFT_TESTING
extern int sift_test_compact_parallel_workers;
int sift_test_compact_delete = 0;
bool sift_test_compact_delete_xid = false;
int sift_test_compact_parallel_workers = 0;
uint64 sift_vm_page_reads;
extern void sift_compact_test_delete_first(Relation rel, uint64 pid, const uint8 *klo, const SiftPartDesc *d, const SiftPartSpec *sp, int n, TransactionId xmax);
extern int64 sift_rs_tier_test_evict_cache(Oid relid);
extern int64 sift_rs_tier_test_batch(Oid relid, bool shared);
extern int32 sift_rs_tier_test_point_pages(Oid relid, uint64 part_gen);
extern char *sift_rs_tier_test_ref_info(Oid relid, uint64 part_gen);
extern char *sift_rs_tier_test_plan_ranges(const int64 *offs, const int64 *lens, int n);
extern void sift_rs_test_transform_log_stats(Oid relid, bool reset, char *out_buf, size_t cap);
extern int sift_rs_test_f2_policy(Relation rel, Oid relid, int kind, bool rescan);
extern void sift_rs_test_f2_claim_route(Relation rel, Oid db, Oid relid, int kind, uint64 part_id, const uint8 *key_lo, int64 *out3);
extern const char *sift_rs_test_f2_compact_step(Relation rel, Oid db, Oid relid, uint64 part_id, int tier);
extern const char *sift_rs_test_f2_maint_enqueue_part(Relation rel, Oid db, Oid relid, int kind, uint64 part_id, const uint8 *key_lo, int tier);
#endif
extern const char *sift_rs_tier_validate_cache_dir_raw(const char *dir, const char *data_dir);
extern uint64 sift_rs_tier_policies_oldest_cb(void *ctx);
extern bool sift_rs_tier_policies_evict_one_cb(void *ctx);
extern void sift_rs_tier_policies_evict_all_cb(void *ctx);
extern void sift_rs_tier_policies_inval_cb(uint32 hv);
extern bool sift_rs_tier_sql_set_policy(Oid relid, const char *uri, const Interval *ma, const char *ep);
extern bool sift_rs_tier_sql_clear_policy(Oid relid);
extern bool sift_rs_tier_sql_set_ttl(Oid relid, const char *col, bool clear, const Interval *ret);
extern void sift_rs_tier_sql_status(ReturnSetInfo *rsi);
extern void sift_compact_par_run_shares(Relation rel, void *sh, void *slots);
extern void sift_maint_par_worker_run(Relation heap, Relation idx, void *queue, void *window);
extern void sift_rs_drop_parts_before(Oid relid, int64 cutoff, const char *col, SiftDropResult *out);

typedef struct SiftTierPgOp
{
	Relation rel;
	SiftF2Store *store;
	const SiftPartitionEntry *e;
	const SiftPartDesc *d;
	const SiftPart *part;
	void *p0, *p1, *p2, *p3;
	const char *s0, *s1;
	uint64 u0, u1, u2;
	int64 i0, i1;
	int n0, n1, n2;
	bool b0, b1, b2;
} SiftTierPgOp;
struct SiftCurl
{
	void *pad0[7];
	CURLcode (*easy_setopt) (CURL *, int, ...);
	void *pad1;
	CURLcode (*easy_getinfo) (CURL *, int, ...);
};
typedef struct SpiReadBox
{
	MemoryContext cx;
	void *out;
	int n;
	bool found;
} SpiReadBox;
typedef struct CurlGrowArg
{
	char **slot;
	uint64 cap;
} CurlGrowArg;
typedef struct MaintQueue
{
	SiftParCommon common;
	pg_atomic_uint32 next;
	int slice_kb, commit_tranche;
	LWLock commit_lock;
} MaintQueue;

extern SiftStatus sift_f2c_call_try(void (*fn) (void *), void *arg, SiftErrBuf *err);
extern uint64 sift_f2_pg_next_full_xid(void);
extern void sift_f2st_phase_visit(int w);
extern void sift_compact_phase_visit(int v);
extern uint64 sift_r3_tier_single_put_max(void);
extern SiftStatus sift_tier_pg_op_try(int op, SiftTierPgOp *a, SiftErrBuf *err);
extern void sift_tier_pg_info(int op, SiftTierPgOp *a);
extern void *sift_curl_c_guarded(void (*fn) (void *), void *arg);
extern void *sift_curl_c_grow_buf(char **slot, uint64 cap);
extern int sift_curl_c_setopt(SiftCurl *c, void *easy, int kind, int opt, int64 ival, const void *pval);
extern int sift_curl_c_ctl(int op, void *p);
PGDLLEXPORT void sift_compact_par_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_maint_partition_worker(dsm_segment *seg, shm_toc *toc);

SiftStatus sift_f2c_call_try(void (*fn) (void *), void *arg, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		fn(arg);
	}
	SIFT_HOST_CATCH();
	return st;
}
uint64 sift_f2_pg_next_full_xid(void)
{
	return U64FromFullTransactionId(ReadNextFullTransactionId());
}

void sift_f2st_phase_visit(int w)
{
#ifdef SIFT_TESTING
	static const int ids[] = {
		sift_resource_id(scope_members_lookup, f2_scope_key_members_visits, count), sift_resource_id(col_stage_delete, pdel_lookup_visits, count), sift_resource_id(col_scan_schedule, store_part_wanted_visits, count), sift_resource_id(col_scan_schedule, f2_store_morsel_stream_visits, count), sift_resource_id(col_tier_read, verify_batch_visits, count), sift_resource_id(col_compact_transform_log, root_pin_cb_visits, count), sift_resource_id(col_compact_transform_log, preagg_index_needs_str_dicts_visits, count), 0, 0, 0, sift_resource_id(core_maint_partition, drain_visits, count), sift_resource_id(core_maint_partition, index_window_visits, count), sift_resource_id(core_maint_partition, compact_foreground_visits, count), sift_resource_id(core_maint_partition, index_vacuum_visits, count),
		0, sift_resource_id(col_tier_cache, cache_publish_visits, count), sift_resource_id(col_tier_cache, recover_directory_visits, count), sift_resource_id(col_tier_read, next_chunk_visits, count), sift_resource_id(col_tier_read, scatter_chunk_visits, count), sift_resource_id(col_tier_read, cache_read_batch_visits, count), sift_resource_id(col_tier_read, remote_read_ranges_visits, count), sift_resource_id(col_tier_sweep, mark_exists_visits, count), sift_resource_id(col_tier_sweep, sweep_store_visits, count), sift_resource_id(core_cache_eviction, opened_for_visits, count),
		sift_resource_id(col_compact_plan, compact_walk_visits, count), sift_resource_id(col_granule_refresh, append_source_visits, count), sift_resource_id(col_preagg_compact_merge, assemble_lineage_visits, count), sift_resource_id(col_compact_transform_log, coalesce_granule_runs_visits, count), sift_resource_id(col_compact_transform_log, finalize_draft_concat_runs_visits, count), sift_resource_id(col_compact_transform_log, finalize_draft_fold_state_visits, count), sift_resource_id(col_compact_transform_log, parse_event_bytes_visits, count), sift_resource_id(col_compact_transform_log, parse_corr_bytes_visits, count), sift_resource_id(col_compact_transform_log, encode_event_bytes_visits, count), sift_resource_id(col_compact_transform_log, write_root_part_merged_visits, count), sift_resource_id(col_compact_transform_log, merge_out_idx_visits, count), sift_resource_id(col_compact_transform_log, copy_legacy_part_refs_visits, count), sift_resource_id(col_compact_transform_log, draft_from_legacy_event_visits, count), sift_resource_id(col_compact_transform_log, copy_ext_if_wanted_visits, count), sift_resource_id(col_compact_transform_log, pin_root_entry_visits, count), sift_resource_id(col_compact_transform_log, append_scope_part_refs_visits, count), sift_resource_id(col_compact_transform_log, expand_one_hop_visits, count), sift_resource_id(col_compact_transform_log, extract_event_fold_state_visits, count), sift_resource_id(col_compact_transform_log, free_resolved_chain_visits, count), sift_resource_id(col_compact_transform_log, init_resolved_from_event_visits, count), sift_resource_id(col_compact_transform_log, pack_resolved_view_visits, count), sift_resource_id(col_preagg_compact_merge, code_map_is_identity_visits, count), sift_resource_id(col_compact_transform_log, find_output_visits, count),
		sift_resource_id(col_compact_transform_log, legacy_lineage_build_hybrid_visits, count), sift_resource_id(col_compact_transform_log, legacy_assemble_lineage_visits, count), sift_resource_id(col_compact_transform_log, legacy_lineage_build_full_visits, count), sift_resource_id(col_granule_refresh, compact_build_visits, count), sift_resource_id(col_granule_refresh, compact_build_hybrid_visits, count), sift_resource_id(col_preagg_compact_merge, lineage_read_visits, count), sift_resource_id(col_preagg_compact_merge, lineage_source_gens_visits, count), sift_resource_id(col_preagg_compact_merge, lineage_dict_map_visits, count), sift_resource_id(col_preagg_compact_merge, code_map_is_identity_visits, count), sift_resource_id(col_preagg_compact_merge, lineage_build_hybrid_visits, count), sift_resource_id(col_preagg_compact_merge, lineage_build_full_visits, count), sift_resource_id(col_compact_transform_log, draft_add_folds_visits, count), sift_resource_id(col_compact_transform_log, draft_capture_generic_visits, count), sift_resource_id(col_compact_transform_log, draft_clone_visits, count), sift_resource_id(col_compact_transform_log, inline_ok_visits, count), sift_resource_id(col_compact_transform_log, collect_inline_inputs_visits, count), sift_resource_id(col_compact_transform_log, find_output_visits, count), sift_resource_id(col_compact_transform_log, prepare_batch_visits, count), sift_resource_id(col_compact_transform_log, part_blocks_visits, count), sift_resource_id(col_compact_transform_log, verify_visits, count), sift_resource_id(col_compact_transform_log, max_seq_at_version_visits, count), sift_resource_id(col_compact_transform_log, prune_visits, count), sift_resource_id(col_compact_transform_log, root_cache_oldest_visits, count), sift_resource_id(col_compact_transform_log, root_cache_evict_one_visits, count), sift_resource_id(col_compact_transform_log, root_cache_bytes_visits, count), sift_resource_id(col_compact_transform_log, ensure_root_cache_visits, count), sift_resource_id(col_compact_transform_log, root_cache_install_visits, count), sift_resource_id(col_preagg_compact_merge, folded_bloom_and_watermark_visits, count),
		sift_resource_id(col_compact_transform_log, batch_push_xform_visits, count), sift_resource_id(col_compact_transform_log, batch_record_xform_visits, count), sift_resource_id(col_compact_publish, stage_outputs_visits, count), sift_resource_id(col_compact_publish, compact_batch_stage_visits, count), sift_resource_id(col_compact_publish, compact_batch_end_visits, count), sift_resource_id(col_derived_lineage, write_side_visits, count), sift_resource_id(col_derived_lineage, write_outputs_visits, count), sift_resource_id(col_compact_publish, compact_online_visits, count), sift_resource_id(col_compact_plan, compact_write_slice_visits, count), sift_resource_id(col_compact_publish, compact_batch_write_visits, count), sift_resource_id(col_compact_plan, share_directories_visits, count), sift_resource_id(col_compact_plan, share_of_visits, count), sift_resource_id(col_compact_plan, run_share_visits, count), sift_resource_id(col_preagg_compact_merge, interleave_side_visits, count), sift_resource_id(col_preagg_compact_merge, rewrites_keep_epochs_visits, count),
		sift_resource_id(table_delta_lookup, point_row_visits, count), sift_resource_id(table_delta_lookup, cdi_point_pred_visits, count), sift_resource_id(col_build_validate, copy_slab_page_visits, count), sift_resource_id(col_build_validate, visit_slab_page_visits, count), sift_resource_id(col_build_validate, build_membership_visits, count),
	};
	if (w >= 0 && w < (int) lengthof(ids) && ids[w] != 0)
		sift_phase_visit(ids[w]);
#else
	(void) w;
#endif
}
__attribute__((weak)) void sift_tier_phase_visit(int w)
{
	if (w >= 0 && w < 10)
		sift_f2st_phase_visit(14 + w);
}
void sift_compact_phase_visit(int v)
{
	if (v >= 0 && v < 23)
		sift_f2st_phase_visit(24 + v);
}

static const SiftCacheKind policies_kind = {"tier_policies", sift_rs_tier_policies_oldest_cb, sift_rs_tier_policies_evict_one_cb, sift_rs_tier_policies_evict_all_cb};

static void policies_invalidated_cb(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 hv)
{
	if (hv == 0 || hv == policies_hash)
		sift_rs_tier_policies_inval_cb(hv);
}
static bool check_tier_cache_dir(char **newval, void **extra pg_attribute_unused(), GucSource src pg_attribute_unused())
{
	const char *detail = sift_rs_tier_validate_cache_dir_raw(*newval, DataDir);
	if (detail != NULL)
		GUC_check_errdetail("%s", detail);
	return detail == NULL;
}
void sift_tier_define_gucs(void)
{
	DefineCustomStringVariable("sift.tier_cache_dir", "Optional persistent local NVMe cache root outside the data directory for cold-tier segments (empty: ephemeral pgsql_tmp).", NULL, &sift_tier_cache_dir, "", PGC_SIGHUP, 0, check_tier_cache_dir, NULL, NULL);
}
uint64 sift_r3_tier_single_put_max(void)
{
	return (uint64) sift_limit(tier_single_put_max, SIFT_TIER_SINGLE_PUT_MAX);
}
static void owner_execute(const SiftOwnerSql *q)
{
	Oid relid = get_relname_relid("tier_policies", get_namespace_oid("sift", false));
	if (!OidIsValid(relid))
	{
		SIFT_INVARIANT(q->read_only, "sift: a policy write without sift.tier_policies");
		return;
	}
	policies_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(relid));
	sift_owner_sql(relid, q);
	if (!q->read_only)
		sift_f2_rel_invalidate(relid);
}
static char *spi_text(MemoryContext cx, HeapTuple t, int col)
{
	bool isnull;
	Datum d = SPI_getbinval(t, SPI_tuptable->tupdesc, col, &isnull);
	return isnull ? NULL : MemoryContextStrdup(cx, TextDatumGetCString(d));
}
static void spi_read_policy(void *arg)
{
	SpiReadBox *r = arg;
	bool n;
	r->found = SPI_processed == 1;
	if (r->found)
		*(SiftTierPolicy *) r->out = (SiftTierPolicy) {.policy_id = (uint32) DatumGetInt32(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 1, &n)), .uri = spi_text(r->cx, SPI_tuptable->vals[0], 2), .endpoint = spi_text(r->cx, SPI_tuptable->vals[0], 3), .move_after_us = DatumGetInt64(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 4, &n)), .cache_mb = (uint32) DatumGetInt32(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 5, &n)), .scope_id = (uint64) DatumGetInt64(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 6, &n)), .db_oid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 7, &n))};
}
static void spi_read_ttl(void *arg)
{
	SpiReadBox *r = arg;
	bool n;
	r->found = SPI_processed == 1;
	if (r->found)
		*(SiftTtlPolicy *) r->out = (SiftTtlPolicy) {.col = spi_text(r->cx, SPI_tuptable->vals[0], 1), .retention_us = DatumGetInt64(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 2, &n))};
}
static void spi_read_all(void *arg)
{
	SpiReadBox *r = arg;
	/* check-memory: allow bounded by tier policy catalog rows */
	SiftTierPolicyRow *rows = MemoryContextAlloc(r->cx, Max((int) SPI_processed, 1) * sizeof(*rows));
	r->n = (int) SPI_processed;
	for (int i = 0; i < r->n; i++)
	{
		bool n;
		HeapTuple t = SPI_tuptable->vals[i];
		rows[i] = (SiftTierPolicyRow) {.relid = DatumGetObjectId(SPI_getbinval(t, SPI_tuptable->tupdesc, 1, &n)), .uri = spi_text(r->cx, t, 2), .scope_id = (uint64) DatumGetInt64(SPI_getbinval(t, SPI_tuptable->tupdesc, 3, &n))};
	}
	r->out = rows;
}
static void read_local_stream_cb(void *arg, uint64 off, uint64 n, void *dst)
{
	sift_part_read_bytes(((SiftTierPgOp *) arg)->rel, ((SiftTierPgOp *) arg)->part, off, n, dst);
}

void sift_tier_pg_info(int op, SiftTierPgOp *a)
{
	if (op == 0)
	{
		a->s0 = sift_tier_cache_dir;
		a->s1 = DataDir;
		a->u0 = (uint64) MyDatabaseId;
		a->i0 = GetCurrentTimestamp();
		a->n0 = sift_format_version;
		a->b0 = superuser();
	}
	else if (op == 1)
	{
		a->u0 = RelationGetRelid(a->rel);
		a->u1 = (uint64) a->rel->rd_locator.relNumber;
		a->u2 = ((uint64) a->rel->rd_locator.spcOid << 32) | (uint64) a->rel->rd_locator.dbOid;
		a->s0 = RelationGetRelationName(a->rel);
		a->b0 = a->rel->rd_rel->relkind == RELKIND_INDEX;
		a->b1 = a->b0 && sift_col_is_index(a->rel);
		a->b2 = sift_tbl_is_table(a->rel);
	}
	else if (op == 2)
		a->s0 = NameStr(TupleDescAttr(RelationGetDescr(a->rel), a->n0 - 1)->attname);
	else if (op == 3)
	{
		a->u0 = (uint64) GetXLogInsertRecPtr();
		a->u1 = (uint64) XLogGetReplicationSlotMinimumLSN();
		a->u2 = (uint64) sift_standby_replay_floor();
		a->i0 = sift_tier_grace_us();
	}
	else if (op == 4)
	{
		if (a->n0 == 0)
			SIFT_CRASH_POINT(f2_ttl_drop_pre_p2);
		else if (a->n0 == 1)
			SIFT_CRASH_POINT(f2_ttl_drop_post_p2);
		else if (a->n0 == 2)
			SIFT_CRASH_POINT(f2_tier_evict_post_p2);
		else if (a->n0 == 3)
			SIFT_CRASH_POINT(f2_tier_upload_post_remote_pre_commit);
		else if (a->n0 == 4)
			SIFT_F2_GATE(SIFT_F2_GATE_TIER);
	}
	else if (op == 5)
	{
		if (a->n0 == 0)
			UnlockRelation(a->rel, AccessExclusiveLock);
		else if (a->n0 == 3)
			sift_f2_maint_lock_release(a->rel);
		else if (a->n0 == 4)
			relation_close(a->rel, a->n1);
	}
	else if (op == 6)
	{
		Oid rid = (Oid) a->u0, tbl = get_rel_relkind(rid) == RELKIND_INDEX ? IndexGetRelation(rid, true) : rid;
		bool miss = false;
		a->b0 = OidIsValid(tbl) && pg_class_aclcheck_ext(tbl, GetUserId(), ACL_SELECT, &miss) == ACLCHECK_OK && !miss;
	}
	else if (op == 7)
	{
		a->i0 = ((const Interval *) a->p0)->time;
		a->n0 = ((const Interval *) a->p0)->day;
		a->n1 = ((const Interval *) a->p0)->month;
	}
	else if (op == 8)
		a->p0 = (void *) read_local_stream_cb;
}

SiftStatus sift_tier_pg_op_try(int op, SiftTierPgOp *a, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (op >= 1 && op <= 3)
		{
			SpiReadBox r = {CurrentMemoryContext, op == 3 ? NULL : a->p0, 0, false};
			Oid atyp = (op == 1 && a->b0) ? INT4OID : OIDOID;
			Datum aval = (op == 1 && a->b0) ? Int32GetDatum((int32) a->u0) : ObjectIdGetDatum(op == 1 ? (Oid) a->u0 : (op == 2 ? RelationGetRelid(a->rel) : InvalidOid));
			SiftOwnerSql q = {
				.sql = op == 3 ? "SELECT relid::oid, uri, scope_id FROM sift.tier_policies ORDER BY policy_id" : op == 2 ? "SELECT col, (extract(epoch FROM retention) * 1000000)::int8 FROM sift.ttl_policies WHERE relid::oid = $1" : a->b0 ? "SELECT policy_id, uri, endpoint, (extract(epoch FROM move_after) * 1000000)::int8, cache_mb, scope_id, db_oid FROM sift.tier_policies WHERE policy_id = $1" : "SELECT policy_id, uri, endpoint, (extract(epoch FROM move_after) * 1000000)::int8, cache_mb, scope_id, db_oid FROM sift.tier_policies WHERE relid::oid = $1",
				.nargs = op == 3 ? 0 : 1, .types = &atyp, .values = &aval, .read_only = true, .limit = op == 3 ? 0 : 1,
				.expect = SPI_OK_SELECT, .rows = op == 3 ? spi_read_all : op == 2 ? spi_read_ttl : spi_read_policy, .out = &r
			};
			owner_execute(&q);
			if (op == 3)
			{
				a->p0 = r.out;
				a->n0 = r.n;
			}
			else
				a->b1 = r.found;
		}
		else if (op == 4)
		{
			Oid types[] = {OIDOID, TEXTOID, INTERVALOID, TEXTOID, INT8OID, OIDOID};
			Datum vals[6] = {ObjectIdGetDatum(RelationGetRelid(a->rel))};
			const char *sql, *nulls = NULL;
			int nargs = 1, expect = SPI_OK_DELETE;
			if (a->n0 == 0 || a->n0 == 3)
			{
				vals[1] = CStringGetTextDatum(a->s0);
				vals[2] = IntervalPGetDatum((Interval *) a->p0);
				vals[3] = a->s1 != NULL ? CStringGetTextDatum(a->s1) : (Datum) 0;
				vals[4] = Int64GetDatum((int64) a->u0);
				vals[5] = ObjectIdGetDatum(MyDatabaseId);
				sql = a->n0 == 0 ? "INSERT INTO sift.tier_policies (relid, uri, move_after, endpoint, scope_id, db_oid) VALUES ($1, $2, $3, $4, $5, $6)" : "INSERT INTO sift.ttl_policies (relid, col, retention) VALUES ($1, $2, $3) ON CONFLICT (relid) DO UPDATE SET col = $2, retention = $3";
				nulls = a->n0 == 0 ? (a->s1 != NULL ? "      " : "   n  ") : NULL;
				nargs = a->n0 == 0 ? 6 : 3;
				expect = SPI_OK_INSERT;
			}
			else if (a->n0 == 1)
			{
				types[1] = INTERVALOID;
				vals[1] = IntervalPGetDatum((Interval *) a->p0);
				sql = "UPDATE sift.tier_policies SET move_after = $2 WHERE relid::oid = $1";
				nargs = 2;
				expect = SPI_OK_UPDATE;
			}
			else
				sql = a->n0 == 2 ? "DELETE FROM sift.tier_policies WHERE relid::oid = $1" : "DELETE FROM sift.ttl_policies WHERE relid::oid = $1";
			owner_execute(&(SiftOwnerSql) {.sql = sql, .nargs = nargs, .types = types, .values = vals, .nulls = nulls, .expect = expect});
		}
		else if (op == 5)
		{
			a->p0 = sift_cache_create_context("sift cache tier policies");
			sift_cache_register(&policies_kind);
			sift_syscache_register(RELOID, policies_invalidated_cb, (Datum) 0);
		}
		else if (op == 7 && MakePGDirectory(a->s0) != 0 && errno != EEXIST)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not create directory \"%s\": %m", a->s0)));
		else if (op == 8)
			ereport(a->n0, (a->n1 != 0 ? errcode(a->n1) : 0, errmsg("%s", a->s0), a->s1 != NULL ? errhint("%s", a->s1) : 0));
		else if (op == 10)
			a->b0 = ConditionalLockRelation(a->rel, AccessExclusiveLock);
		else if (op == 11)
			a->b0 = sift_f2_maint_lock_try(a->rel);
		else if (op == 22)
		{
			if (a->n0 == 0)
			{
				sift_require_writable(a->s0);
				a->rel = sift_open_target((Oid) a->u0, a->n2 != 0 ? (LOCKMODE) a->n2 : ShareUpdateExclusiveLock, (AclMode) a->u1);
				sift_rel_reject_partitioned(a->rel);
			}
			else if (a->n0 == 1)
				a->rel = sift_open_target((Oid) a->u0, AccessShareLock, ACL_SELECT);
			else if (a->n0 == 2)
				a->rel = sift_try_open_listed((Oid) a->u0, AccessShareLock, NULL);
			else if (a->n0 == 3)
			{
				if (a->u0 != 0)
					(void) sift_rel_must_exist((Oid) a->u0);
				PreventInTransactionBlock(true, a->s0 != NULL ? a->s0 : "sift.set_ttl()");
			}
			if ((a->n0 == 0 || a->n0 == 2) && a->rel != NULL && ((a->rel->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(a->rel)) || sift_tbl_is_table(a->rel)))
				a->n1 = sift_meta_resolve_major(a->rel);
		}
		else if (op == 24)
		{
			AttrNumber attno = get_attnum(RelationGetRelid(a->rel), a->s0);
			a->n0 = attno;
			a->b0 = attno != InvalidAttrNumber && TupleDescAttr(RelationGetDescr(a->rel), attno - 1)->attnotnull;
			a->s1 = quote_identifier(a->s0);
		}
		else if (op == 25)
		{
			Buffer buf = sift_col_meta_lock(a->rel, SIFT_BUF_LOCK_EXCLUSIVE);
			SiftXlog x = sift_xlog_start(a->rel);
			Page p0 = sift_xlog_register(&x, buf, 0);
			SiftColMetaPageData *m = SIFT_COL_META(p0);
			m->common.ro_compat_flags = a->b0 ? (m->common.ro_compat_flags | SIFT_ROCOMPAT_TTL) : (m->common.ro_compat_flags & ~SIFT_ROCOMPAT_TTL);
			sift_meta_seal(p0, m->common.struct_size);
			sift_xlog_done(&x);
		}
		else if (op == 27)
		{
			ReturnSetInfo *rsi = (ReturnSetInfo *) a->p0;
			Datum vals[7] = {ObjectIdGetDatum((Oid) a->u0), Int64GetDatum((int64) a->u1), Int64GetDatum((int64) a->u2), CStringGetTextDatum(a->s0), Int64GetDatum(a->i0), TimestampTzGetDatum(a->i1), TimestampTzGetDatum((int64) a->p1)};
			bool nulls[7] = {false, false, false, false, false, false, a->b0};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, vals, nulls);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

void *sift_curl_c_guarded(void (*fn) (void *), void *arg)
{
	ErrorData *volatile held = NULL;
	SIFT_PG_TRY_QUIET();
	{
		fn(arg);
	}
	SIFT_PG_CATCH_QUIET();
	{
		held = CopyErrorData();
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	return held;
}
static void curl_grow_cb(void *arg)
{
	CurlGrowArg *g = arg;
	*g->slot = *g->slot != NULL ? repalloc(*g->slot, g->cap) : palloc(g->cap);
}
void *sift_curl_c_grow_buf(char **slot, uint64 cap)
{
	CurlGrowArg g = {slot, cap};
	return sift_curl_c_guarded(curl_grow_cb, &g);
}
int sift_curl_c_setopt(SiftCurl *c, void *easy, int kind, int opt, int64 ival, const void *pval)
{
	if (kind == 0)
		return c->easy_setopt((CURL *) easy, opt, (long) ival);
	if (kind == 1)
		return c->easy_setopt((CURL *) easy, opt, pval);
	if (kind == 2)
		return c->easy_setopt((CURL *) easy, opt, (curl_off_t) ival);
	return c->easy_getinfo((CURL *) easy, opt, (long *) pval);
}
int sift_curl_c_ctl(int op, void *p)
{
	if (op == 0)
		return InterruptPending != 0;
	if (op == 1)
		return QueryCancelPending || ProcDiePending;
	if (op == 2 && p != NULL)
		FreeErrorData((ErrorData *) p);
	else if (op == 3)
		sift_error_rethrow((ErrorData *) p);
	return 0;
}


void sift_compact_par_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	sift_par_worker_begin(&w, toc);
	SharedFileSetAttach((SharedFileSet *) ((char *) w.shared + 140), seg);
	sift_compact_par_run_shares(w.index != NULL ? w.index : w.heap, w.shared, w.parts);
	sift_par_worker_end(&w);
}
void sift_maint_partition_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	sift_par_worker_begin(&w, toc);
	sift_tranche_register(((MaintQueue *) w.shared)->commit_tranche, SIFT_MAINT_COMMIT_TRANCHE);
	sift_maint_par_worker_run(w.heap, w.index, w.shared, w.parts);
	sift_par_worker_end(&w);
}

extern int64 sift_f2c_fanout(void);
int64 sift_f2c_fanout(void) { return sift_limit(compact_fanout, SIFT_COMPACT_FANOUT); }
extern int64 sift_f2c_l0_fanout(void);
int64 sift_f2c_l0_fanout(void) { return sift_limit(compact_l0_fanout, SIFT_COMPACT_L0_FANOUT); }
extern int64 sift_f2c_l0_max(void);
int64 sift_f2c_l0_max(void) { return sift_limit(compact_l0_max, SIFT_COMPACT_L0_MAX); }
extern int64 sift_f2c_l1_max(void);
int64 sift_f2c_l1_max(void) { return sift_limit(compact_l1_max, SIFT_COMPACT_L1_MAX); }
extern uint32 sift_f2c_holdoff_count(void);
uint32 sift_f2c_holdoff_count(void) { return InterruptHoldoffCount; }
extern int sift_r3_temp_file_limit(void);
int sift_r3_temp_file_limit(void) { return temp_file_limit; }
extern int sift_f2c_adopt_limit(void);
int sift_f2c_adopt_limit(void) { return sift_limit(compact_adopt_max, SIFT_COMPACT_ADOPT_MAX); }
extern int64 sift_f2v_now_us(void);
int64 sift_f2v_now_us(void) { return GetCurrentTimestamp(); }
extern int sift_f2v_naptime_ms(void);
int sift_f2v_naptime_ms(void) { return sift_maintenance_naptime; }
extern uint32 sift_f2v_top_xid(void);
uint32 sift_f2v_top_xid(void) { return GetTopTransactionIdIfAny(); }
extern bool sift_f2v_is_autovac(void);
bool sift_f2v_is_autovac(void) { return AmAutoVacuumWorkerProcess(); }
extern bool sift_f2c_err_is_space(void);
bool sift_f2c_err_is_space(void) { return sift_ffi_top != NULL && sift_ffi_top->saved_err != NULL && (sift_ffi_top->saved_err->sqlerrcode == ERRCODE_DISK_FULL || sift_ffi_top->saved_err->sqlerrcode == ERRCODE_OUT_OF_MEMORY); }
extern void sift_f2c_rowbuf_caps(int *rows, uint32 *elems);
void sift_f2c_rowbuf_caps(int *rows, uint32 *elems)
{ *rows = sift_rowbuf_row_cap(); *elems = sift_rowbuf_elem_cap(); }
extern void sift_f2c_interrupts_hold(bool hold);
void sift_f2c_interrupts_hold(bool hold)
{
	if (hold)
		HOLD_INTERRUPTS();
	else
		RESUME_INTERRUPTS();
}
extern void sift_f2c_gate_compact(void);
void sift_f2c_gate_compact(void) { SIFT_F2_GATE(SIFT_F2_GATE_COMPACT); }
extern void sift_f2c_gate_release(void);
void sift_f2c_gate_release(void) { SIFT_TEST_GATE(sift_test_release_gate, 6); }
extern void sift_f2c_gate_rows(void);
void sift_f2c_gate_rows(void) { SIFT_F2_GATE(SIFT_F2_GATE_COMPACT_ROWS); }
extern void sift_f2c_gate_parallel(void);
void sift_f2c_gate_parallel(void) { SIFT_F2_GATE(SIFT_F2_GATE_COMPACT_PAR_SHARE); }
extern void sift_f2c_gate_fold(bool folded);
void sift_f2c_gate_fold(bool folded) { SIFT_CRASH_POINT_IF(folded, f2_col_delta_fold_post_p2); }
extern void sift_f2c_gate_vacuum(void);
void sift_f2c_gate_vacuum(void) { SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_COMPACTED); }
extern List *sift_f2c_bridge_slot_push(List *list, int slot);
List *sift_f2c_bridge_slot_push(List *list, int slot) { return lappend_int(list, slot); }
extern void sift_f2c_bridge_slots_finish(List *list, bool committed);
void sift_f2c_bridge_slots_finish(List *list, bool committed)
{
	SIFT_LINEAR_WALK(walk, list_length(list));
	foreach_int(slot, list)
	{
		SIFT_WALK_STEP(walk);
		sift_f2s_bridge_finish(slot, committed);
	}
}
extern void sift_f2c_compact_note(const SiftCompactResult *res, bool is_join, bool done);
void sift_f2c_compact_note(const SiftCompactResult *res, bool is_join, bool done) { SIFT_COMPACT_NOTE(res, is_join, done); }
extern bool sift_f2c_rel_is_table(Relation rel);
bool sift_f2c_rel_is_table(Relation rel) { return rel->rd_rel->relkind != RELKIND_INDEX; }
extern Oid sift_xform_pg_rel_id(Relation rel);
Oid sift_xform_pg_rel_id(Relation rel) { return RelationGetRelid(rel); }
extern bool sift_f2v_rel_indisvalid(Relation rel);
bool sift_f2v_rel_indisvalid(Relation rel) { return rel->rd_index != NULL && rel->rd_index->indisvalid; }
extern bool sift_f2v_drop_vm_note_eligible(Relation rel);
bool sift_f2v_drop_vm_note_eligible(Relation rel) { return rel->rd_rel->relhasindex && rel->rd_rel->relpersistence != RELPERSISTENCE_TEMP; }
extern bool sift_f2v_keeps_dead(Relation rel);
bool sift_f2v_keeps_dead(Relation rel) { return sift_f2c_rel_is_table(rel) && rel->rd_rel->relhasindex; }
extern int sift_f2v_tail_tier(Relation rel);
int sift_f2v_tail_tier(Relation rel) { return tail_tier(rel); }
extern Size sift_f2c_mem_cx_allocated(MemoryContext cx, bool recurse);
Size sift_f2c_mem_cx_allocated(MemoryContext cx, bool recurse) { return recurse ? MemoryContextMemAllocated(cx, true) : cx->mem_allocated; }
extern Size sift_f2c_mem_budget(const SiftMemTracker *mem);
Size sift_f2c_mem_budget(const SiftMemTracker *mem) { return mem->budget; }
extern void sift_f2v_my_db_rel(Relation rel, Oid *db, Oid *rid);
void sift_f2v_my_db_rel(Relation rel, Oid *db, Oid *rid)
{ *db = MyDatabaseId; *rid = RelationGetRelid(rel); }
extern void sift_f2c_par_env(Relation rel, int *w, int *mm, int *mp, bool *blk, Oid *rid);
void sift_f2c_par_env(Relation rel, int *w, int *mm, int *mp, bool *blk, Oid *rid)
{
	*w = sift_vacuum_parallel_workers;
#ifdef SIFT_TESTING
	*w = Max(*w, sift_test_compact_parallel_workers);
#endif
	*blk = AmAutoVacuumWorkerProcess() || IsInParallelMode() || RelationUsesLocalBuffers(rel);
	*mm = max_parallel_maintenance_workers;
	*mp = max_parallel_workers;
	*rid = RelationGetRelid(rel);
}
extern void sift_f2v_par_env(Relation rel, int *mm, int *mp, bool *blk, bool *is_idx, Oid *rid);
void sift_f2v_par_env(Relation rel, int *mm, int *mp, bool *blk, bool *is_idx, Oid *rid)
{
	*blk = IsInParallelMode() || RelationUsesLocalBuffers(rel);
	*is_idx = rel->rd_index != NULL;
	*mm = max_parallel_maintenance_workers;
	*mp = max_parallel_workers;
	*rid = RelationGetRelid(rel);
}
extern void sift_f2v_sweep_env(Relation rel, bool *pw, bool *ip, bool *lb, int *vw, int *pwk, int *mw);
void sift_f2v_sweep_env(Relation rel, bool *pw, bool *ip, bool *lb, int *vw, int *pwk, int *mw)
{
	*pw = IsParallelWorker();
	*ip = IsInParallelMode();
	*lb = RelationUsesLocalBuffers(rel);
	*vw = sift_vacuum_parallel_workers;
	*pwk = max_parallel_workers;
	*mw = max_parallel_maintenance_workers;
}
extern void sift_f2c_par_fileset_init(SharedFileSet *fs, ParallelContext *pcxt);
void sift_f2c_par_fileset_init(SharedFileSet *fs, ParallelContext *pcxt) { SharedFileSetInit(fs, pcxt->seg); }
extern bool sift_f2c_par_finish_workers(ParallelContext *pcxt, MemoryContext cx);
bool sift_f2c_par_finish_workers(ParallelContext *pcxt, MemoryContext cx)
{
	volatile int i = 0;
	volatile bool space = false;
	while (i < pcxt->nworkers_launched)
	{
		SIFT_PG_TRY_QUIET();
		{
			(void) WaitForBackgroundWorkerShutdown(pcxt->worker[i].bgwhandle);
			i++;
		}
		SIFT_PG_CATCH_QUIET();
		{
			ErrorData *e;
			MemoryContextSwitchTo(cx);
			e = CopyErrorData();
			FlushErrorState();
			space |= e->sqlerrcode == ERRCODE_DISK_FULL || e->sqlerrcode == ERRCODE_OUT_OF_MEMORY;
		}
		SIFT_PG_END_TRY_QUIET();
	}
	return space;
}
extern void sift_f2c_par_write_wide(SharedFileSet *fs, uint32 share, const SiftExtent *ext, int n);
void sift_f2c_par_write_wide(SharedFileSet *fs, uint32 share, const SiftExtent *ext, int n)
{
	char name[MAXPGPATH];
	BufFile *f;
	snprintf(name, MAXPGPATH, "sift_compact_wide.%u", share);
	f = BufFileCreateFileSet(&fs->fs, name);
	BufFileWrite(f, (void *) ext, (Size) n * sizeof(SiftExtent));
	BufFileClose(f);
}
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
extern void sift_f2v_par_queue_init(MaintQueue *q, bool is_index, Oid relid, int slice_kb);
void sift_f2v_par_queue_init(MaintQueue *q, bool is_index, Oid relid, int slice_kb)
{
	static int tranche = 0;
	if (tranche <= 0)
		tranche = sift_tranche_shared(SIFT_MAINT_COMMIT_TRANCHE);
	q->common = is_index ? (SiftParCommon) {.indexrelid = relid} : (SiftParCommon) {.heaprelid = relid};
	q->slice_kb = slice_kb;
	q->commit_tranche = tranche;
	LWLockInitialize(&q->commit_lock, tranche);
	pg_atomic_init_u32(&q->next, 0);
}
extern void sift_f2v_par_drain_begin(Relation rel, LOCKMODE mode, MaintQueue *q, LWLock **prev);
void sift_f2v_par_drain_begin(Relation rel, LOCKMODE mode, MaintQueue *q, LWLock **prev)
{
	LockRelation(rel, mode);
	*prev = sift_maint_par_commit_lock_ptr;
	sift_maint_par_commit_lock_ptr = &q->commit_lock;
}
extern void sift_f2v_par_drain_end(Relation rel, LOCKMODE mode, LWLock *prev);
void sift_f2v_par_drain_end(Relation rel, LOCKMODE mode, LWLock *prev)
{
	sift_maint_par_commit_lock_ptr = prev;
	UnlockRelation(rel, mode);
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
extern void sift_f2v_vm_read_page(Relation heap, BlockNumber blk, uint64 *words);
void sift_f2v_vm_read_page(Relation heap, BlockNumber blk, uint64 *words)
{
	Buffer buf = ReadBufferExtended(heap, VISIBILITYMAP_FORKNUM, blk, RBM_ZERO_ON_ERROR, NULL);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	memset(words, 0, BLCKSZ);
	memcpy(words, PageGetContents(BufferGetPage(buf)), SIFT_VM_MAPSIZE);
	UnlockReleaseBuffer(buf);
#ifdef SIFT_TESTING
	sift_vm_page_reads++;
#endif
#ifdef WORDS_BIGENDIAN
	for (int w = 0; w < (int) (SIFT_VM_MAPSIZE / sizeof(uint64)); w++)
		words[w] = pg_bswap64(words[w]);
#endif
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
	if (!sift_maint_options(r)->enabled) return 0;
	if (r->rd_rel->relpersistence == RELPERSISTENCE_TEMP || RecoveryInProgress() || IsParallelWorker()) return -1;
	if (kind != SIFT_MK_TAIL_SHRINK || (r->rd_rel->relkind == RELKIND_INDEX && sift_am_oid_is_derived(r->rd_rel->relam))) return 1;
	return (sift_col_meta_read(r).common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0;
}
extern int sift_f2v_index_delta_fold(int mode);
int sift_f2v_index_delta_fold(int mode)
{
	int fold = mode != SIFT_COMPACT_FOREGROUND ? 0 : 1;
	if (fold == 1 && ActivePortal != NULL && ActivePortal->commandTag == CMDTAG_VACUUM)
		foreach_node(DefElem, opt, castNode(VacuumStmt, linitial_node(PlannedStmt, ActivePortal->stmts)->utilityStmt)->options)
			if (strcmp(opt->defname, "freeze") == 0 && defGetBoolean(opt))
				fold = 2;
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
#ifdef SIFT_TESTING
extern void sift_f2c_test_delete_aborted_subxact(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec, int n);
void sift_f2c_test_delete_aborted_subxact(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *d, const SiftPartSpec *spec, int n)
{
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner owner = CurrentResourceOwner;
	BeginInternalSubTransaction(NULL);
	sift_compact_test_delete_first(rel, part_id, key_lo, d, spec, n, GetCurrentTransactionId());
	RollbackAndReleaseCurrentSubTransaction();
	MemoryContextSwitchTo(cx);
	CurrentResourceOwner = owner;
}
extern void sift_f2v_wal_usage(uint64 *wal, int64 *fpi);
void sift_f2v_wal_usage(uint64 *wal, int64 *fpi)
{
	*wal = pgWalUsage.wal_bytes;
	*fpi = pgWalUsage.wal_fpi;
}
#endif


PG_FUNCTION_INFO_V1(sift_set_tier_policy);
PG_FUNCTION_INFO_V1(sift_clear_tier_policy);
PG_FUNCTION_INFO_V1(sift_set_ttl);
PG_FUNCTION_INFO_V1(sift_tier_status);
PG_FUNCTION_INFO_V1(sift_drop_parts_before);

static void require_arg(FunctionCallInfo fcinfo, int i, const char *name)
{
	if (PG_ARGISNULL(i))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("%s must not be null", name)));
}
Datum sift_set_tier_policy(PG_FUNCTION_ARGS)
{
	require_arg(fcinfo, 0, "rel");
	require_arg(fcinfo, 1, "uri");
	require_arg(fcinfo, 2, "move_after");
	PG_RETURN_BOOL(sift_rs_tier_sql_set_policy(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), PG_GETARG_INTERVAL_P(2), PG_ARGISNULL(3) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(3))));
}
Datum sift_clear_tier_policy(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(sift_rs_tier_sql_clear_policy(PG_GETARG_OID(0)));
}
Datum sift_set_ttl(PG_FUNCTION_ARGS)
{
	require_arg(fcinfo, 0, "rel");
	require_arg(fcinfo, 1, "col");
	PG_RETURN_BOOL(sift_rs_tier_sql_set_ttl(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), PG_ARGISNULL(2), PG_ARGISNULL(2) ? NULL : PG_GETARG_INTERVAL_P(2)));
}
Datum sift_tier_status(PG_FUNCTION_ARGS)
{
	InitMaterializedSRF(fcinfo, 0);
	sift_rs_tier_sql_status((ReturnSetInfo *) fcinfo->resultinfo);
	return (Datum) 0;
}
Datum sift_drop_parts_before(PG_FUNCTION_ARGS)
{
	SiftDropResult r = {0};
	bool nulls[5] = {false};
	require_arg(fcinfo, 0, "rel");
	require_arg(fcinfo, 1, "cutoff");
	sift_rs_drop_parts_before(PG_GETARG_OID(0), PG_GETARG_TIMESTAMPTZ(1), PG_ARGISNULL(2) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(2)), &r);
	{
		Datum vals[5] = {Int32GetDatum(r.parts_dropped), Int64GetDatum(r.rows_dropped), Int64GetDatum(r.bytes_reclaimed), Int32GetDatum(r.parts_partial), Int32GetDatum(r.parts_unsettled)};
		PG_RETURN_DATUM(sift_result_row(fcinfo, vals, nulls));
	}
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_tier_batch);
PG_FUNCTION_INFO_V1(sift_test_tier_evict_cache);
PG_FUNCTION_INFO_V1(sift_test_tier_point_pages);
PG_FUNCTION_INFO_V1(sift_test_tier_ref_info);
PG_FUNCTION_INFO_V1(sift_test_tier_plan_ranges);
PG_FUNCTION_INFO_V1(sift_test_transform_log_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_policy);
PG_FUNCTION_INFO_V1(sift_test_f2_maint_enqueue_part);
PG_FUNCTION_INFO_V1(sift_test_f2_claim_route);
PG_FUNCTION_INFO_V1(sift_test_f2_partlist_reads);
PG_FUNCTION_INFO_V1(sift_test_f2_compact_step);

Datum sift_test_tier_evict_cache(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(sift_rs_tier_test_evict_cache(PG_GETARG_OID(0)));
}
Datum sift_test_tier_batch(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(sift_rs_tier_test_batch(PG_GETARG_OID(0), PG_GETARG_BOOL(1)));
}
Datum sift_test_tier_point_pages(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(sift_rs_tier_test_point_pages(PG_GETARG_OID(0), (uint64) PG_GETARG_INT64(1)));
}
Datum sift_test_tier_ref_info(PG_FUNCTION_ARGS)
{
	PG_RETURN_TEXT_P(cstring_to_text(sift_rs_tier_test_ref_info(PG_GETARG_OID(0), (uint64) PG_GETARG_INT64(1))));
}
Datum sift_test_f2_partlist_reads(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64((int64) sift_test_manifest_partlist_reads);
}
Datum sift_test_tier_plan_ranges(PG_FUNCTION_ARGS)
{
	Datum *od, *ld;
	int no, nl;
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(0), INT8OID, 8, true, TYPALIGN_DOUBLE, &od, NULL, &no);
	deconstruct_array(PG_GETARG_ARRAYTYPE_P(1), INT8OID, 8, true, TYPALIGN_DOUBLE, &ld, NULL, &nl);
	SIFT_INVARIANT(no == nl, "sift: offs and lens length mismatch");
	PG_RETURN_TEXT_P(cstring_to_text(sift_rs_tier_test_plan_ranges((const int64 *) od, (const int64 *) ld, no)));
}
Datum sift_test_transform_log_stats(PG_FUNCTION_ARGS)
{
	char buf[128];
	sift_rs_test_transform_log_stats(PG_ARGISNULL(0) ? InvalidOid : sift_rel_must_exist(PG_GETARG_OID(0)), !PG_ARGISNULL(1) && PG_GETARG_BOOL(1), buf, sizeof(buf));
	PG_RETURN_TEXT_P(cstring_to_text(buf));
}
Datum sift_test_f2_policy(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, AccessShareLock);
	int n = sift_rs_test_f2_policy(rel, RelationGetRelid(rel), PG_GETARG_INT32(1), PG_GETARG_BOOL(2));
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT32(n);
}
Datum sift_test_f2_maint_enqueue_part(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, AccessShareLock);
	uint8 key_lo[SIFT_BOUND_BYTES];
	f2t_arg_bound(fcinfo, 3, key_lo);
	PG_RETURN_TEXT_P(cstring_to_text(sift_rs_test_f2_maint_enqueue_part(rel, MyDatabaseId, RelationGetRelid(rel), PG_GETARG_INT32(1), (uint64) PG_GETARG_INT64(2), key_lo, PG_GETARG_INT32(4))));
}
Datum sift_test_f2_claim_route(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);
	uint8 key_lo[SIFT_BOUND_BYTES];
	int64 res[3] = {0};
	f2t_arg_bound(fcinfo, 3, key_lo);
	sift_rs_test_f2_claim_route(rel, MyDatabaseId, RelationGetRelid(rel), PG_GETARG_INT32(1), (uint64) PG_GETARG_INT64(2), key_lo, res);
	relation_close(rel, NoLock);
	{
		Datum out[3] = {Int64GetDatum(res[0]), Int64GetDatum(res[1]), Int64GetDatum(res[2])};
		PG_RETURN_ARRAYTYPE_P(construct_array_builtin(out, 3, INT8OID));
	}
}
Datum sift_test_f2_compact_step(PG_FUNCTION_ARGS)
{
	Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
	const char *name = sift_rs_test_f2_compact_step(rel, MyDatabaseId, RelationGetRelid(rel), (uint64) PG_GETARG_INT64(1), PG_GETARG_INT32(2));
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(name));
}
#endif
