/*
 * src/host_pg/col_f1_test_pg.c - Thin PG GUCs, DSM parallel worker test, and F1T_D SQL trampolines
 * for all 139 Format 1 / col SIFT_TESTING functions (logic in r3_col_ffi/test_f1_sql_{a,b}.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/* check-memory: allow-allocs the arrays follow the keys of one call and the pairs of those keys, not the rows of a table */
#include "host_pg/col_f1_rs.h"
#include "storage/proc.h"
#ifdef SIFT_TESTING
#include "col/f1/maint/int.h"
#include "col/f1/pagg.h"
#include "col/f1/test/int.h"
#include "col/f1/wbuf.h"
#include "col/f1/wbuf/int.h"
#include "common/pg_prng.h"
#include "core/f1/store/store.h"
#include "core/maint/maint.h"
#include "utils/ruleutils.h"
#include "access/parallel.h"
#include "agg/engine.h"
#include "col/am/int.h"
#include "col/f1/build.h"
#include "col/f1/colspool.h"
#include "col/f1/conn/conn.h"
#include "col/f2/del/delete.h"
#include "col/f2/derived/derived.h"
#include "col/f2/f2.h"
#include "col/f2/scope/scope.h"
#include "core/f1/lane.h"
#include "core/f2/io_stream.h"
#include "core/f2/meta.h"
#include "core/shm/dsmreg.h"
#include "core/simd_kern.h"
#include "core/store/ops.h"
#include "core/test_guc.h"
#include "port/atomics.h"
#include "storage/shm_toc.h"
#undef SIFT_DV_BITMAP
#include "core/f1/tomb/dv.h"
extern PGDLLIMPORT uint64 sift_cseg_dict_blocks;
uint64 sift_cseg_dict_blocks;
const char *sift_cpg_errdata_msg(const void *edata) { return ((const ErrorData *)edata)->message; }
int64 sift_cpg_shred_kern_run(int which, const uint8 *state, const int64 *val, const uint32 *end, uint32 np, uint32 n, uint32 *counts, uint64 *nulls, uint64 *ovf, uint32 *parent, int64 *mn_i, int64 *mx_i, double *mn_f, double *mx_f) {
	if (which == 0) {
		sift_shred_kern->state_counts(state, n, counts);
		return counts[2];
	}
	if (which == 1) {
		sift_shred_kern->state_bits(state, n, nulls, ovf);
		return nulls[0] & 1;
	}
	if (which == 2)
		return sift_shred_kern->minmax_i64(state, val, n, mn_i, mx_i);
	if (which == 3)
		return sift_shred_kern->minmax_f64(state, (const double *)val, n, mn_f, mx_f);
	sift_colk->expand_parents(end, np, parent);
	return parent[0];
}
static Datum f1t_sql(int32 id, FunctionCallInfo fcinfo) {
	Datum out = 0;
	bool isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_f1_test_sql(id, fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	return out;
}
#define F1T_D(fn, id)                                                                                                                                                                                                                          \
	PG_FUNCTION_INFO_V1(fn);                                                                                                                                                                                                                   \
	Datum fn(PG_FUNCTION_ARGS) { return f1t_sql((id), fcinfo); }

/* Group 0: counters (0..18) */
F1T_D(sift_test_eq_sel_calls, 0)
F1T_D(sift_test_vet_offsets, 1)
F1T_D(sift_test_gorder_decoded, 2)
F1T_D(sift_test_gorder_answered, 3)
F1T_D(sift_test_key_sorts, 4)
F1T_D(sift_test_col_log_hidden, 5)
F1T_D(sift_test_hf_taken, 6)
F1T_D(sift_test_hf_pages_asked, 7)
F1T_D(sift_test_col_segments_opened, 8)
F1T_D(sift_test_col_dead_segments, 9)
F1T_D(sift_test_probe_dead, 10)
F1T_D(sift_test_hf_block_hits, 11)
F1T_D(sift_test_catalog_memos, 12)
F1T_D(sift_test_col_cut_probes, 13)
F1T_D(sift_test_col_cut_sort_rows, 14)
F1T_D(sift_test_col_cut_sort_disk_kb, 15)
F1T_D(sift_test_col_cut_sort_cut, 16)
F1T_D(sift_test_col_fold_counts, 17)
F1T_D(sift_test_col_mem_encodes, 18)

/* Group 1: seg inspect SRFs (20..30) */
F1T_D(sift_test_col_segment_keys, 20)
F1T_D(sift_test_col_cuts, 21)
F1T_D(sift_test_col_mirror, 22)
F1T_D(sift_test_col_dict_tsig, 23)
F1T_D(sift_test_col_dict_count, 24)
F1T_D(sift_test_col_unit_of_block, 25)
F1T_D(sift_test_col_gorder, 26)
F1T_D(sift_test_col_scope_stamps, 27)
F1T_D(sift_test_col_scope_journal_stamps, 28)
F1T_D(sift_test_col_conn_stamps, 29)
F1T_D(sift_test_col_formats, 30)

/* Group 2: damage & section tests (31..39) */
F1T_D(sift_test_col_cube_damage, 31)
F1T_D(sift_test_col_damage, 32)
F1T_D(sift_test_col_set_damage, 33)
F1T_D(sift_test_col_run_damage, 34)
F1T_D(sift_test_col_super_damage, 35)
F1T_D(sift_test_col_run_file_damage, 36)
F1T_D(sift_test_col_set_file_damage, 37)
F1T_D(sift_test_col_ktab_file_damage, 38)
F1T_D(sift_test_col_point_file_damage, 39)

/* Group 3: query / preagg / zone tests (41..50) */
F1T_D(sift_test_col_tids, 41)
F1T_D(sift_test_col_zones, 42)
F1T_D(sift_test_col_types, 43)
F1T_D(sift_test_col_pagg_fold, 44)
F1T_D(sift_test_col_zone_flags, 45)
F1T_D(sift_test_col_read, 46)
F1T_D(sift_test_col_counters, 47)
F1T_D(sift_test_col_pre_stats, 48)
F1T_D(sift_test_leaf_fold, 49)
F1T_D(sift_test_col_pre_folds, 50)

/* Group 4: shred & granule tests (51..59) */
F1T_D(sift_test_dyn_jsonb_roundtrip, 51)
F1T_D(sift_test_shred, 52)
F1T_D(sift_test_shred_count, 53)
F1T_D(sift_test_shred_payloads, 54)
F1T_D(sift_test_shred_recheck, 55)
F1T_D(sift_test_shred_summary, 56)
F1T_D(sift_test_shred_kern_rate, 57)
F1T_D(sift_test_f2_framed_chunks, 58)
F1T_D(sift_test_s55_granule_point, 59)

/* Group 5: store / alloc / cache / part / vis tests (60..79) */
F1T_D(sift_test_store_agg, 60)
F1T_D(sift_test_store_dict, 61)
F1T_D(sift_test_simd_detected, 62)
F1T_D(sift_test_row_key_bytes, 63)
F1T_D(sift_test_option_syntax_bytes, 64)
F1T_D(sift_test_unit_room_failure, 65)
F1T_D(sift_test_col_dict_cache, 66)
F1T_D(sift_test_col_dict_pinned, 67)
F1T_D(sift_test_col_stream_dicts, 68)
F1T_D(sift_test_scope_exact, 69)
F1T_D(sift_test_col_leaf_stats, 70)
F1T_D(sift_test_col_part_bounds, 71)
F1T_D(sift_test_col_part_shift, 72)
F1T_D(sift_test_col_cut_near, 73)
F1T_D(sift_test_col_part_damage, 74)
F1T_D(sift_test_col_adopt, 75)
F1T_D(sift_test_col_cut_sorts_reset, 76)
F1T_D(sift_test_seg_flip, 77)
F1T_D(sift_test_eq_sel, 78)
F1T_D(sift_test_vis_counts, 79)

/* Group 6: scope tests (80..99) */
F1T_D(sift_test_member_hash, 80)
F1T_D(sift_test_scope_expand, 81)
F1T_D(sift_test_col_scope_entries, 82)
F1T_D(sift_test_col_scope_filled, 83)
F1T_D(sift_test_col_scope_floor, 84)
F1T_D(sift_test_col_scope_unfill, 85)
F1T_D(sift_test_in_scope, 86)
F1T_D(sift_test_in_scope_set, 87)
F1T_D(sift_test_scope_legs, 88)
F1T_D(sift_test_scope_preagg_kept, 89)
F1T_D(sift_test_scope_take, 90)
F1T_D(sift_test_scope_price, 91)
F1T_D(sift_test_scope_journal_changes, 92)
F1T_D(sift_test_scope_vouch, 93)
F1T_D(sift_test_scope_stamps, 94)
F1T_D(sift_test_scope_journals_open, 95)
F1T_D(sift_test_scope_refresh, 96)
F1T_D(sift_test_scope_paid, 97)
F1T_D(sift_test_scope_balance, 98)
F1T_D(sift_test_scope_paid_flush, 99)

/* Group 7: tomblog & conn tests (100..119) */
F1T_D(sift_test_col_log_create, 100)
F1T_D(sift_test_col_fold_marks, 101)
F1T_D(sift_test_col_relocate, 102)
F1T_D(sift_test_col_marks_paid, 103)
F1T_D(sift_test_col_fold_due, 104)
F1T_D(sift_test_col_log_append, 105)
F1T_D(sift_test_col_log_entries, 106)
F1T_D(sift_test_col_log_records, 107)
F1T_D(sift_test_col_log_format, 108)
F1T_D(sift_test_col_log_cache, 109)
F1T_D(sift_test_tomb_header, 110)
F1T_D(sift_test_log_chan, 111)
F1T_D(sift_test_xid_state, 112)
F1T_D(sift_test_col_unit_tombs, 113)
F1T_D(sift_test_conn_enable, 114)
F1T_D(sift_test_conn_connect, 115)
F1T_D(sift_test_conn_take, 116)
F1T_D(sift_test_conn_changed, 117)
F1T_D(sift_test_conn_gen, 118)
F1T_D(sift_test_conn_inserted_since, 119)

/* Group 8: wbuf tests (121..140) */
F1T_D(sift_test_col_wbuf_prepare, 121)
F1T_D(sift_test_col_wbuf_append, 122)
F1T_D(sift_test_col_wbuf_torn, 123)
F1T_D(sift_test_col_wbuf_long, 124)
F1T_D(sift_test_col_wbuf_rows, 125)
F1T_D(sift_test_col_wbuf_batches, 126)
F1T_D(sift_test_col_wbuf_keyed, 127)
F1T_D(sift_test_col_wbuf_pages, 128)
F1T_D(sift_test_col_dir_version, 129)
F1T_D(sift_test_col_gkept_stats, 130)
F1T_D(sift_test_col_set_stats, 131)
F1T_D(sift_test_col_gdead_stats, 132)
F1T_D(sift_test_col_wbuf_delete, 133)
F1T_D(sift_test_col_wbuf_seal, 134)
F1T_D(sift_test_col_hold_maint, 135)
F1T_D(sift_test_col_wbuf_segments, 136)
F1T_D(sift_test_col_wbuf_reads, 137)
F1T_D(sift_test_arena_slots, 138)
F1T_D(sift_test_arena_gc, 139)
F1T_D(sift_test_wbuf_format, 140)
PG_FUNCTION_INFO_V1(sift_test_store_par);
PGDLLEXPORT void sift_store_par_test_worker(dsm_segment *seg, shm_toc *toc);
#define KEY_SHARED UINT64CONST(0x5352504152)
#define PAR_KEYS 64
#define PAR_RUN 1
typedef struct ParQuery {
	Oid relid;
	bool is_table;
	int key_att;
	int sum_att;
	int qual_att;
	int64 qual_gt;
} ParQuery;
typedef struct Participant {
	int64 n[PAR_KEYS];
	int64 sum[PAR_KEYS];
	int64 batches;
	int64 runs;
} Participant;
typedef struct Shared {
	ParQuery q;
	pg_atomic_uint32 next_run;
	uint32 ngranules;
	uint32 nstaged;
	int nparticipants;
	Size staged_off;
	Participant part[FLEXIBLE_ARRAY_MEMBER];
} Shared;
static Oid par_att_type(Oid relid, bool is_table, int att) {
	SiftStoreSchema schema;
	sift_store_ops_for_oid(relid, is_table)->schema(relid, is_table, &schema);
	return schema.atts[att - 1].typid;
}
static Datum par_int_datum(Oid t, int64 v) { return t == INT2OID ? Int16GetDatum((int16)v) : t == INT4OID ? Int32GetDatum((int32)v) : Int64GetDatum(v); }
static SiftAggSpec *par_make_spec(const ParQuery *q) {
	SiftAggSpec *spec = palloc0(sizeof(SiftAggSpec));
	spec->relid = q->relid;
	spec->is_table = q->is_table;
	spec->nkeys = 1;
	spec->key = palloc0(sizeof(SiftAggCol));
	spec->key[0] = (SiftAggCol){.attno = q->key_att, .typid = par_att_type(q->relid, q->is_table, q->key_att)};
	spec->naggs = q->sum_att > 0 ? 2 : 1;
	spec->agg = palloc0(spec->naggs * sizeof(SiftAggCall));
	spec->agg[0] = (SiftAggCall){.kind = SAGG_COUNT_STAR, .restype = INT8OID};
	if (q->sum_att > 0)
		spec->agg[1] = (SiftAggCall){.kind = SAGG_SUM, .arg = {.attno = q->sum_att, .typid = par_att_type(q->relid, q->is_table, q->sum_att)}, .restype = INT8OID};
	return spec;
}
static int par_index_keys(const ParQuery *q, ScanKeyData *key) {
	if (q->qual_att == 0)
		return 0;
	ScanKeyInit(key, q->qual_att, BTGreaterStrategyNumber, F_INT8GT, par_int_datum(par_att_type(q->relid, false, q->qual_att), q->qual_gt));
	return 1;
}
static Size par_shared_size(int np, uint32 ns, Size rb) { return add_size(add_size(offsetof(Shared, part), mul_size(np, sizeof(Participant))), add_size(mul_size(ns, sizeof(uint64)), rb)); }
static uint64 *par_staged(Shared *s) { return (uint64 *)((char *)s + s->staged_off); }
static void par_count_rows(void *arg, const SiftBatchSel *bs, SiftVec *const *kv, SiftVec *const *av) {
	Participant *p = arg;
	p->batches++;
	for (int r = 0; r < bs->n_raw; r++) {
		const SiftVec *k = kv[0];
		if (!bs->all_active && !((bs->mask[r >> 6] >> (r & 63)) & 1))
			continue;
		int slot = !k->all_valid && !((k->valid[r >> 6] >> (r & 63)) & 1) ? PAR_KEYS - 1 : (int)((const int64 *)k->data)[r];
		p->n[slot]++;
		if (av[1] != NULL && (av[1]->all_valid || ((av[1]->valid[r >> 6] >> (r & 63)) & 1)))
			p->sum[slot] += ((const int64 *)av[1]->data)[r];
	}
}
static void par_participate(Shared *s, int slot) {
	Participant *p = &s->part[slot];
	const SiftStoreParOps *par = sift_store_ops_for_oid(s->q.relid, false)->par;
	Relation idx = index_open(s->q.relid, AccessShareLock);
	Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
	SiftAggScanStats stats = {0};
	ScanKeyData key;
	int nk = par_index_keys(&s->q, &key);
	SiftAggScan *scan = par->begin(par_make_spec(&s->q), heap, idx, &key, nk, NULL, GetActiveSnapshot(), &stats, NULL, NULL, par_count_rows, p);
	const SiftParPartHdr *ref = (const SiftParPartHdr *)(par_staged(s) + s->nstaged);
	uint32 run;
	par->morsel_begin(scan, par_staged(s), s->nstaged);
	while ((run = pg_atomic_fetch_add_u32(&s->next_run, 1)) * PAR_RUN < s->ngranules) {
		par->morsel(scan, NULL, ref, run * PAR_RUN, Min(PAR_RUN, s->ngranules - run * PAR_RUN));
		p->runs++;
	}
	par->end(scan);
	table_close(heap, AccessShareLock);
	index_close(idx, AccessShareLock);
}
void sift_store_par_test_worker(dsm_segment *seg, shm_toc *toc) { par_participate(shm_toc_lookup(toc, KEY_SHARED, false), ParallelWorkerNumber + 1); }
Datum sift_test_store_par(PG_FUNCTION_ARGS) {
	ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
	ParQuery q = {PG_GETARG_OID(0), false, PG_GETARG_INT32(1), PG_ARGISNULL(2) ? 0 : PG_GETARG_INT32(2), PG_ARGISNULL(3) ? 0 : PG_GETARG_INT32(3), PG_ARGISNULL(4) ? 0 : PG_GETARG_INT64(4)};
	int workers = PG_GETARG_INT32(5);
	const SiftStoreParOps *par = sift_store_ops_for_oid(q.relid, false)->par;
	Relation idx = index_open(q.relid, AccessShareLock);
	Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
	SiftAggScanStats stats = {0};
	ScanKeyData key;
	int nk = par_index_keys(&q, &key);
	SiftAggScan *scan = par->begin(par_make_spec(&q), heap, idx, &key, nk, NULL, GetActiveSnapshot(), &stats, NULL, NULL, NULL, NULL);
	SiftParPlan plan;
	int64 runs = 0, n[PAR_KEYS] = {0}, sum[PAR_KEYS] = {0};
	InitMaterializedSRF(fcinfo, 0);
	par->plan(scan, NULL, &plan);
	Size sz = par_shared_size(workers + 1, plan.nstaged, plan.nrefs > 0 ? plan.ref_bytes : 0);
	EnterParallelMode();
	ParallelContext *pcxt = CreateParallelContext("pg_sift", "sift_store_par_test_worker", workers);
	shm_toc_estimate_chunk(&pcxt->estimator, sz);
	shm_toc_estimate_keys(&pcxt->estimator, 1);
	InitializeParallelDSM(pcxt);
	if (pcxt->seg == NULL)
		elog(ERROR, "no shared memory for the parallel test");
	Shared *s = shm_toc_allocate(pcxt->toc, sz);
	memset(s, 0, sz);
	s->q = q;
	pg_atomic_init_u32(&s->next_run, 0);
	s->ngranules = plan.nrefs > 0 ? ((const SiftParPartHdr *)plan.refs)->ngranules : 0;
	s->nstaged = plan.nstaged;
	s->nparticipants = workers + 1;
	s->staged_off = par_shared_size(workers + 1, 0, 0);
	if (plan.nstaged > 0)
		memcpy(par_staged(s), plan.staged_dead, plan.nstaged * sizeof(uint64));
	if (plan.nrefs > 0)
		memcpy(par_staged(s) + plan.nstaged, plan.refs, plan.ref_bytes);
	shm_toc_insert(pcxt->toc, KEY_SHARED, s);
	LaunchParallelWorkers(pcxt);
	int launched = pcxt->nworkers_launched;
	par_participate(s, 0);
	WaitForParallelWorkersToFinish(pcxt);
	for (int i = 0; i <= workers; i++) {
		runs += s->part[i].runs;
		for (int k = 0; k < PAR_KEYS; k++) {
			n[k] += s->part[i].n[k];
			sum[k] += s->part[i].sum[k];
		}
	}
	for (int k = 0; k < PAR_KEYS; k++) {
		if (n[k] > 0) {
			Datum v[5] = {Int32GetDatum(launched), k == PAR_KEYS - 1 ? (Datum)0 : Int64GetDatum(k), Int64GetDatum(n[k]), Int64GetDatum(sum[k]), Int64GetDatum(runs)};
			bool nl[5] = {false, k == PAR_KEYS - 1, false, q.sum_att == 0, false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
		}
	}
	DestroyParallelContext(pcxt);
	ExitParallelMode();
	par->end(scan);
	table_close(heap, AccessShareLock);
	index_close(idx, AccessShareLock);
	PG_RETURN_NULL();
}
static char *open_stats_unused;
static const char *show_open_stats(void) { return sift_test_col_open_stats; }
static const SiftTestBoolGuc col_bool_gucs[] = {
	{"sift.test_legacy_part_tail", "Testing: new Format 2 relations store tail pointers in the manifest instead of in PartTail pages.", &sift_test_legacy_part_tail},
	{"sift.test_io_read_stream", "Testing: off, the blocks of a part are read one ReadBuffer after another in the order a ReadStream would ask for them (the answers are the same).", &sift_test_io_read_stream, true},
	{"sift.test_col_open_all", "Testing: a scan opens every segment of the index, not only those of the partitions that may hold the keys its conditions confine it to (the answer is the same).", &sift_test_col_open_all},
	{"sift.test_col_merge_panic", "Testing: a column merge (promotion excepted) PANICs after it wrote the new segment, before it replaces the old ones.", &sift_test_col_merge_panic},
	{"sift.test_col_record_partitions", "Testing: a merge of a key-cut index records no partitions in the directory (an index as 5.0 wrote it); sift_col_adopt_partitions records them.", &sift_test_col_record_partitions, true},
	{"sift.test_col_gorder_seek", "Testing: every chunk of an order array is written seekable (a fence key every 32 entries), whatever its bytes.", &sift_test_col_gorder_seek},
	{"sift.test_conn_no_horizon", "Testing: the fill of the found flags of a connected index writes stamps without the insert horizon of the parent, as the segments written before it have.", &sift_test_conn_no_horizon},
	{"sift.test_col_gkept_fail", "Testing: extending the kept order of the write buffer's rows fails after its new arrays are made and before the order takes them.", &sift_test_col_gkept_fail},
	{"sift.test_col_verify_inval", "Testing: the heap check of sift.col_verify invalidates the index's relcache entry (what another session's VACUUM or ANALYZE does) at every tuple.", &sift_test_col_verify_inval},
	{"sift.test_col_rel_inval", "Testing: a sift_col build and the recheck of the rows a leaf cannot store invalidate the index's relcache entry (what a lock taken while they run may do) at every tuple.", &sift_test_col_rel_inval},
	{"sift.test_col_net", "Testing: VACUUM writes the pre-aggregates net of their dead rows for the dirty units of a sift_col index (off: the units are read net of the dead rows by sift.agg_dead_delta).", &sift_test_col_net, true},
	{"sift.test_col_paranoid", "Testing: a column scan checks the rows on all-visible pages against the heap too and logs the ones the snapshot does not see.", &sift_test_col_paranoid},
	{"sift.test_col_point_unpacked", "Testing: the point directories are written as tables of slots (column format minor 33), not as packed tables (minor 35).", &sift_test_col_point_unpacked},
	{"sift.test_col_loose_inputs", "Testing: a merge reads every keyed input as cut another way: its rows are loaded and sorted, or sorted by the sort that spills, and none is a stream.", &sift_test_col_loose_inputs},
	{"sift.test_col_merge_eager", "Testing: a merge of streams reads the first unit of every input before its first row, as before an input waited for the key range of its rows.", &sift_test_col_merge_eager},
	{"sift.test_col_gorder_strings", "Testing: the global order of a text leaf keeps a copy of its strings (as before column format minor 42), not the dictionary codes of them.", &sift_test_col_gorder_strings},
	{"sift.test_col_gorder_unpacked", "Testing: the chunks of a global order code their addresses with 9 bits of offset (as before column format minor 38), not the bits of the largest offset of the chunk.", &sift_test_col_gorder_unpacked},
	{"sift.test_col_gorder_noskip", "Testing: an OFFSET over a global order walks the entries it throws away.", &sift_test_col_gorder_noskip},
	{"sift.test_col_dict_unpacked", "Testing: the order of a dictionary searched in place takes 32 bits a code (as before column format minor 39), not the bits of a code.", &sift_test_col_dict_unpacked},
	{"sift.test_col_point_unrooted", "Testing: the header and records of the point directories precede the tables (as before column format minor 37), not follow them.", &sift_test_col_point_unrooted},
	{"sift.test_col_from_index_off", "Testing: REINDEX reads the heap even when the index they replace could give the rows.", &sift_test_col_from_index_off},
	{"sift.test_col_from_index_forced", "Testing: REINDEX takes the rows from the index it replaces whenever it can, whatever the choice of the build prices.", &sift_test_col_from_index_forced},
	{"sift.test_col_build_peak_log", "Testing: a sift_col build logs its largest memory contexts each time its peak grows by a MB.", &sift_test_col_build_peak_log},
	{"sift.test_col_parallel_always", "Testing: a parallel sift_col build with key_cut launches its workers whatever its merge costs (off: only when the merge is made in slices).", &sift_test_col_parallel_always, true},
	{"sift.test_col_build_runs_overlap", "Testing: a sift_col build with key_cut writes the runs of the table's order, which overlap in the key, to leave a rewrite to do.", &sift_test_col_build_runs_overlap},
	{"sift.test_col_no_present", "Testing: a sift_col build writes no presence leaf for the jsonb documents (the layout of an index made before 4.2).", &sift_test_col_no_present},
	{"sift.test_col_wbuf_ref", "Testing: a row goes to the write buffer as a reference to its heap tuple, not as its values.", &sift_col_wbuf_ref, true},
	{"sift.test_col_wbuf_key_range", "Testing: the pages of the write buffers of an integer key_cut index hold the range of their keys.", &sift_col_wbuf_key_range, true},
	{"sift.test_col_auto_connect", "Testing: CREATE INDEX connects an index to the sift_col indexes its foreign keys reference.", &sift_col_auto_connect, true},
	{"sift.test_derived_change_audit", "Testing: a derived refresh checks again each source it took for unchanged since the last complete refresh, and fails if one changed.", &sift_test_derived_change_audit},
	{"sift.test_scope_no_dsets", "Testing: build scope summaries without SIFT_SMETA_DSETS (legacy summary without distinct sets).", &sift_test_scope_no_dsets},
	{"sift.test_scope_no_checkpoint_diff", "Testing: a scope refresh whose journals cannot name the pair changes does not compare the pair checkpoint of the summary with the live pairs, and rebuilds the summary.",
	 &sift_test_scope_no_checkpoint_diff},
};
int sift_test_col_del_fold_gate = 0;
int sift_test_col_spool_layer = 0;
int sift_test_col_spool_chunk_rows = 0;
int sift_test_col_spool_share_kb = 0;
int sift_test_col_spool_unbounded = 0;
int sift_test_col_spool_used_rows = 0;
int sift_test_col_spool_est_bytes = 0;
int sift_test_col_spool_ranges = 0;
static const SiftTestIntGuc col_int_gucs[] = {
	{"sift.test_col_rollup_panic", "Testing: the rollup refresh worker PANICs after it wrote the new segment, before it replaces the old one (1 = yes). Set it in postgresql.conf: the worker reads no session setting.",
	 &sift_test_col_rollup_panic, 0, 0, 1, 0, NULL, true},
	{"sift.test_col_merge_error", "Testing: a column merge (promotion excepted) fails after it wrote the new segment, before it replaces the old ones: 1 = with an error, 2 = as a worker that the operator shut down.",
	 &sift_test_col_merge_error, 0, 0, 2},
	{"sift.test_col_gorder_rows", "Testing: 1024 writes the global order with the chunks of column format minor 21 (1,024 entries), 0 the current ones (512).", &sift_test_col_gorder_rows, 0, 0, 1024},
	{"sift.test_conn_fill", "Testing: how the fill of the found flags of a connected index knows the keys of the parent: 1 reads the parent, 2 probes its btree, 0 takes the cheaper.", &sift_test_conn_fill, 0, 0, 2},
	{"sift.test_scope_sample_blocks", "Testing: the blocks a table needs for the build of a scope index to estimate the multiplicity of its scopes from a sample first (0 = 2,048).", &sift_test_scope_sample_blocks, 0, 0, 1048576},
	{"sift.test_member_hash_bits", "Testing: the low bits kept of the word the journal of a scope relation records for a text, varchar or uuid member (0 = all 64), to make members collide.", &sift_test_member_hash_bits, 0, 0, 64},
	{"sift.test_col_floor_sbs", "Testing: the superblocks a promotion or merge must reach for sift.col_unit_floor to apply (0 = 16).", &sift_test_col_floor_sbs, 0, 0, 1000},
	{"sift.test_col_refresh_sleep_ms", "Testing: the refresh of a segment (sift.col_refresh, the rollup worker) sleeps this long after the new segment is written and before it replaces the old one (0 = no).",
	 &sift_test_col_refresh_sleep_ms, 0, 0, 60000},
	{"sift.test_col_scan_jitter_us", "Testing: a column scan sleeps up to this many microseconds at the points where VACUUM or DML can interleave (0 = no).", &sift_test_col_jitter_us, 0, 0, 1000000},
	{"sift.test_col_read_fail", "Testing: the read of the values of a Format 1 column leaf this many reads from now fails once it began (0 = none).", &sift_test_col_read_fail},
	{"sift.test_col_open_gate", "Testing: a column scan waits, right after it read the directory, for the advisory lock of this number (0 = no gate).", &sift_test_col_open_gate},
	{"sift.test_col_track_gate", "Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number before it asks for anything of the table (0 = no gate).", &sift_test_col_track_gate},
	{"sift.test_col_track_decided_gate",
	 "Testing: the install of the change-tracking triggers of a log waits for the advisory lock of this number after it decided whether the table may be asked for the stronger lock, and before it acts on that (0 = no gate).",
	 &sift_test_col_track_decided_gate},
	{"sift.test_col_del_fold_gate", "Testing: a locked fold of the pending deletes of a sift_col index waits for the advisory lock of this number after it located their rows, before it decides which deletes found none wait (0 = no gate).",
	 &sift_test_col_del_fold_gate},
	{"sift.test_col_cut_record", "Testing: a segment cut by a key is written without the record of its cut (1: with the flag of the cut, as before SIFT_SEG_CUTREC; 2: without it, as 4.3 and older).", &sift_test_col_cut_record, 0, 0, 2},
	{"sift.test_col_gorder_ends", "Testing: the entries a block of the ends only keeps at each end (0: 4096).", &sift_test_col_gorder_ends, 0, 0, SIFT_CGORD_ENDS},
	{"sift.test_col_gorder_choice", "Testing: the global orders of the build's own choice of leaves keep the ends of the segment (1) or all of it (2), whatever the zones say (0: sift_cgord_pay decides).", &sift_test_col_gorder_choice, 0, 0,
	 2},
	{"sift.test_col_workers", "Testing: parallel workers the last sift_col build of this session launched.", &sift_test_col_workers},
	{"sift.test_col_from_index_mutant", "Testing: a defect in the build from the replaced index (1: the write buffers are left out).", &sift_test_col_from_index_mutant, 0, 0, 1},
	{"sift.test_col_from_index_used", "Testing: 1 when the last sift_col build of this session took its rows from the index it replaces, 0 when it read the heap.", &sift_test_col_from_index_used, 0, 0, 1},
	{"sift.test_col_build_table_buffers", "Testing: the buffers of the table (any fork) the last sift_col build of this session accessed, as the statistics count them, from its start to its end.", &sift_test_col_build_table_buffers},
	{"sift.test_col_build_peak_kb", "Testing: kB of memory the last sift_col build of this session held above what the backend started it with, at its peak.", &sift_test_col_build_peak_kb},
	{"sift.test_col_fail_sb", "Testing: the participant of a sift_col build that takes this superblock (1 = the first) fails (0 = none).", &sift_test_col_fail_sb},
	{"sift.test_col_merge_par_kb", "Testing: kB of segments from which a merge outside a build is made by the workers of the backend.", &sift_test_col_merge_par_kb, 12288, 0},
	{"sift.test_col_merge_workers", "Testing: workers that merge the segments of a parallel sift_col build (-1 = those that built them, 0 = the leader alone).", &sift_test_col_merge_workers, -1, -1},
	{"sift.test_col_merge_slices", "Testing: slices the participants of the last parallel sift_col build merged in (0 = one process merged).", &sift_test_col_merge_slices},
	{"sift.test_col_scope_merges", "Testing: merges of scope segments this session has written.", &sift_test_col_scope_merges},
	{"sift.test_col_scope_merge_limit", "Testing: the merge of scope segments after this many of them (sift.test_col_scope_merges) stops with an error (0 = no limit).", &sift_test_col_scope_merge_limit},
	{"sift.test_col_temp_free_kb", "Testing: kB of disk the temporary files of a sift_col build by key ranges may use, instead of what the temporary tablespaces have free (-1 = the disk).", &sift_test_col_temp_free_kb, -1, -1, INT_MAX,
	 GUC_UNIT_KB},
	{"sift.test_col_gap_blocks", "Testing: blocks a parallel sift_col build reserves in front of its segments for the merge (-1 = by the statistics, 0 = none).", &sift_test_col_gap_blocks, -1, -1},
	{"sift.test_col_segment_kb", "Testing: kB of memory a sift_col build's segment writer holds before the segment is cut (0 = by maintenance_work_mem; a merge honors it too, but the one that ends a parallel build).",
	 &sift_test_col_segment_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_partition_kb", "Testing: kB a partition of the rewrite and the merge of a sift_col index is cut at (0 = by maintenance_work_mem and sift.vacuum_rewrite_limit).", &sift_test_col_partition_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_pass_kb", "Testing: kB of overlapping runs a pass of their rewrite takes (0 = sixteen times maintenance_work_mem).", &sift_test_col_pass_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spill_run_kb", "Testing: kB of memory a run of a sift_col build by key ranges may take (0 = its share of maintenance_work_mem).", &sift_test_col_spill_run_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spill_bytes", "Testing: bytes the temporary files of the last sift_col build by key ranges of this session took.", &sift_test_col_spill_bytes},
	{"sift.test_col_open", "Testing: open units of a sift_col build (-1 none, 0 as the build decides, 1 every range of the key is an open unit whatever room the temporary files have).", &sift_test_col_open, 0, -1, 1},
	{"sift.test_col_open_mutant",
	 "Testing: a defect in the open units of a sift_col build (1 a value joins the unit of another, 2 the rows left when the scan ends are lost, 3 a unit is written twice, 4 the cap of the open units is not looked at).",
	 &sift_test_col_open_mutant, 0, 0, 4},
	{"sift.test_col_open_kb", "Testing: kB the open units of a sift_col build may hold (0 = the memory of the first run).", &sift_test_col_open_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_open_single", "Testing: the most values of the key that have an open unit of their own (-1 = half the ranges).", &sift_test_col_open_single, -1, -1, 1000000},
	{"sift.test_col_spill_rows", "Testing: rows the temporary files of the last sift_col build by key ranges of this session hold.", &sift_test_col_spill_rows},
	{"sift.test_col_spool_layer", "Testing: the layer over the cascade codecs of the chunks of a sift_col build by key ranges (0 = chosen from a sample, 1 cascade alone, 2 lz4, 3 zstd, 4 no compression).", &sift_test_col_spool_layer, 0, 0,
	 4},
	{"sift.test_col_spool_chunk_rows", "Testing: rows of a chunk of the temporary files of a sift_col build by key ranges (0 = from the memory the build gives them).", &sift_test_col_spool_chunk_rows, 0, 0, 1 << 20},
	{"sift.test_col_spool_share_kb", "Testing: kB of memory the chunks of all the key ranges of a sift_col build may hold, instead of the build's budget (0 = the budget).", &sift_test_col_spool_share_kb, 0, 0, INT_MAX, GUC_UNIT_KB},
	{"sift.test_col_spool_unbounded", "Testing: the chunks of a sift_col build by key ranges are as large as they can be and no memory limit writes them (a build that ignores its share).", &sift_test_col_spool_unbounded, 0, 0, 1},
	{"sift.test_col_spool_used_rows", "Testing: rows of a chunk of the last sift_col build by key ranges of this session (0 = its rows went to packed files).", &sift_test_col_spool_used_rows},
	{"sift.test_col_spool_ranges", "Testing: key ranges of the last sift_col build by key ranges of this session (each has a spool of chunks).", &sift_test_col_spool_ranges},
	{"sift.test_col_spool_est_bytes", "Testing: bytes the last sift_col build by key ranges of this session priced its chunks at.", &sift_test_col_spool_est_bytes},
	{"sift.test_col_log_max_read", "Testing: the newest column format whose tombstone log a sift_col index opens (0 = the build's own); a log of a newer format is refused.", &sift_test_col_log_max_read},
	{"sift.test_col_build_runs", "Testing: runs a sift_col build with key_cut keeps before it merges some (0 = the default).", &sift_test_col_build_runs},
	{"sift.test_col_format_minor", "Testing: the column format minor of the segments written (the default is the newest).", &sift_col_format_minor, SIFT_COL_FORMAT_MINOR, SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MINOR},
	{"sift.test_col_unit_rows", "Testing: the rows a key-cut unit aims at (0 = the rows of 256 average heap pages).", &sift_col_unit_rows, 0, 0, 1 << 20},
	{"sift.test_col_unit_floor", "Testing: rows per unit below which a promotion or overlay merge cuts by TID range (0 = a unit per superblock).", &sift_col_unit_floor, 2048, 0, 1 << 20},
	{"sift.test_col_conn_refresh_pct", "Testing: percent of the parent rows whose keys changed from which a connection is stale.", &sift_col_connect_refresh_pct, 10, 0, 100},
	{"sift.test_col_scope_refresh_pct", "Testing: percent of the scope pairs changed from which the scope segments are stale.", &sift_col_scope_refresh_pct, 10, 0, 100},
	{"sift.test_check_owner_walks", "Testing: walks of the blocks of a relation of format major 2 the sift.check calls of this session made (set 0 before).", &sift_test_check_owner_walks},
	{"sift.test_check_base_walks", "Testing: walks of the manifest of a base the sift.check calls of this session made for the deletion vectors of packed pre-aggregates (set 0 before).", &sift_test_check_base_walks},
	{"sift.test_check_base_dirs", "Testing: granule directories of base parts the sift.check calls of this session read for the deletion vectors of packed pre-aggregates (set 0 before).", &sift_test_check_base_dirs},
	{"sift.test_check_index_passes", "Testing: passes over the index the heap checks of sift.check of this session made (set 0 before).", &sift_test_check_index_passes},
	{"sift.test_check_heap_passes", "Testing: passes over the heap the heap checks of sift.check of this session made (set 0 before).", &sift_test_check_heap_passes},
	{"sift.test_check_rechecks", "Testing: heap addresses above the kept set that the heap checks of sift.check of this session found in the index by address (set 0 before).", &sift_test_check_rechecks},
};
static const SiftTestRealGuc col_real_gucs[] = {
	{"sift.test_col_merge_frag", "Testing: units listed per superblock from which a sift_col index is fragmented.", &sift_col_auto_merge_fragmentation, 2.0, 1.0, 1000.0},
	{"sift.test_col_merge_wal_pct", "Testing: percent of max_wal_size one pass of the merge of the overlays may write (0 = no share).", &sift_col_auto_merge_wal_pct, 5.0, 0.0, 100.0},
	{"sift.test_col_merge_buf_pct", "Testing: percent of its rows the write buffer holds above which it is due.", &sift_col_auto_merge_buffer_pct, 1.0, 0.0, 100.0},
};
extern char *sift_test_maint_crash;
static const SiftTestStringGuc col_string_gucs[] = {
	{"sift.test_dsm_fail", "Testing: the shared tables whose name has one of these parts (comma separated; bgworker: before a part: background workers only) cannot be made, as when /dev/shm is full.", &sift_test_dsm_fail, ""},
	{"sift.test_maint_crash", "Testing: index relation name whose background maintenance step calls abort() to simulate a server crash.", &sift_test_maint_crash, ""},
	{"sift.test_col_open_stats", "Testing: what the last sift_col build by open units did.", &open_stats_unused, "", NULL, NULL, show_open_stats},
};
void sift_col_test_gucs(void) {
	sift_col_btree_test_gucs();
	SIFT_TEST_REG_BOOLS(col_bool_gucs);
	SIFT_TEST_REG_INTS(col_int_gucs);
	SIFT_TEST_REG_REALS(col_real_gucs);
	SIFT_TEST_REG_STRINGS(col_string_gucs);
}
extern PGDLLIMPORT uint64 sift_cseg_dict_blocks;
typedef struct ScopeVisCtx {
	SiftVis *vis;
	TupleTableSlot *slot;
} ScopeVisCtx;
static SiftStatus scope_vis_fetch_cb(void *cp, ItemPointerData *tid, bool *ok, SiftErrBuf *eb) {
	ScopeVisCtx *c = cp;
	CF_TRY(eb, *ok = sift_vis_fetch(c->vis, tid, c->slot));
}
static void clear_floor(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) { memset(meta->scope_floor, 0, sizeof(meta->scope_floor)); }
static void set_hash(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg) { meta->analyzer_hash = *(uint32 *)arg; }
SiftStatus sift_cpg_f1t_pred_text_cb(Oid rel, void *pred_p, bool *isnull, Datum *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		List *pred = (List *)pred_p;
		*isnull = pred == NIL;
		*out = *isnull ? (Datum)0 : CStringGetTextDatum(deparse_expression((Node *)make_ands_explicit(pred), deparse_context_for(get_rel_name(rel), rel), false, false));
	);
}
typedef struct InScope {
	Oid index;
	int nkeys;
	int64 *keys;
	TransactionId xmin;
	TransactionId xmax;
	CommandId curcid;
	uint32 n;
	int64 *members;
} InScope;
static Datum in_scope_eval(FunctionCallInfo fcinfo, const int64 *keys, int nkeys) {
	Oid indexoid = sift_rel_must_exist(PG_GETARG_OID(0));
	Snapshot snap = GetActiveSnapshot();
	InScope *st = fcinfo->flinfo->fn_extra;
	if (PG_ARGISNULL(2))
		return BoolGetDatum(false);
	SIFT_ARG_REQUIRED(1, "sift.in_scope", "key_name");
	Oid fkty = get_fn_expr_argtype(fcinfo->flinfo, 2);
	int64 fk = fkty == INT2OID ? PG_GETARG_INT16(2) : fkty == INT4OID ? PG_GETARG_INT32(2) : PG_GETARG_INT64(2);
	if (st == NULL || st->index != indexoid || st->nkeys != nkeys || memcmp(st->keys, keys, nkeys * sizeof(int64)) != 0 || st->xmin != snap->xmin || st->xmax != snap->xmax || st->curcid != snap->curcid) {
		MemoryContext old = MemoryContextSwitchTo(fcinfo->flinfo->fn_mcxt);
		Relation idx = sift_test_open_index_am(indexoid, AccessShareLock, "sift_col");
		Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
		if (st == NULL)
			st = fcinfo->flinfo->fn_extra = palloc0(sizeof(InScope));
		else {
			pfree(st->members);
			pfree(st->keys);
		}
		st->members = sift_scope_members(heap, idx, text_to_cstring(PG_GETARG_TEXT_PP(1)), NULL, snap, keys, nkeys, &st->n);
		st->keys = memcpy(palloc(nkeys * sizeof(int64)), keys, nkeys * sizeof(int64));
		st->nkeys = nkeys;
		st->index = indexoid;
		st->xmin = snap->xmin;
		st->xmax = snap->xmax;
		st->curcid = snap->curcid;
		table_close(heap, NoLock);
		index_close(idx, NoLock);
		MemoryContextSwitchTo(old);
	}
	return BoolGetDatum(sift_rs_test_i64_contains(st->members, st->n, fk));
}
static void put_tomb_entry(ReturnSetInfo *rsi, SiftKey key, TransactionId xid, CommandId cid, int kind, int flags) {
	ItemPointer tid = palloc(sizeof(ItemPointerData));
	sift_key_to_tid(key, tid);
	Datum v[5] = {ItemPointerGetDatum(tid), TransactionIdGetDatum(xid), Int32GetDatum((int32)cid), Int32GetDatum(kind), Int32GetDatum(flags)};
	bool nl[5] = {false};
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
}
static const SiftColSchema *wbuf_test_schema(void) {
	static SiftColSchema *schema = NULL;
	static const struct {
		const char *path;
		int16 parent;
		uint8 kind, store, type;
	} leaves[10] = {
		{"order_id", -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT8}, {"tenant_id", -1, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT4},
		{"status", -1, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT}, {"total", -1, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLT_FLOAT8},
		{"weight", -1, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLT_FLOAT4}, {"items", -1, SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLT_INT4},
		{"items[].category", 5, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT}, {"items[].sku", 5, SIFT_COLK_SCALAR, SIFT_COLS_STR, SIFT_COLT_TEXT},
		{"items[].qty", 5, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT4}, {"items[].price", 5, SIFT_COLK_SCALAR, SIFT_COLS_F8, SIFT_COLT_FLOAT8},
	};
	if (schema == NULL) {
		SiftColDef defs[10] = {0};
		for (int i = 0; i < 10; i++)
			defs[i] = (SiftColDef){i, leaves[i].parent, leaves[i].kind, leaves[i].store, 0, i + 1, leaves[i].type, leaves[i].path};
		schema = sift_cschema_create(TopMemoryContext, defs, 10);
	}
	return schema;
}
static int wt_lock_busy(void *idx_p, SiftCWbufHint *hint, uint64 rnd, int *bufs) {
	Relation idx = idx_p;
	SiftDirSnapshot *snap = sift_dir_read(idx);
	int n = 0;
	for (int i = 0; i < snap->nsegs; i++) {
		SiftWbufHeaderData hdr;
		if (snap->segs[i].kind != SIFT_SEG_WBUF_OPEN)
			continue;
		sift_lane_read_header(idx, &snap->segs[i], &hdr);
		if (hint->gen != snap->segs[i].gen)
			hint->gen = 0;
		for (int l = 0; l < SIFT_LANES; l++)
			hint->tail[l] = hdr.lanes[l].tail;
		for (int k = 0; hint->gen != 0 && k < (int)(rnd % 7); k++)
			bufs[n++] = sift_lane_read_locked(idx, hdr.lanes[((uint32)MyProcNumber + k) % SIFT_LANES].tail, BUFFER_LOCK_EXCLUSIVE);
	}
	sift_dir_free(snap);
	return n;
}
static void wt_unlock_busy(const int *bufs, int n) { for (int k = 0; k < n; k++) UnlockReleaseBuffer(bufs[k]); }
static void wt_fail_grow(int n) { sift_cwbuf_fail_grow = n; }
static BlockNumber *wt_lane_blocks(void *idx, const SiftSegEntry *e, int *nb) { return sift_lane_blocks(idx, e, nb); }
static void wt_page_head(void *idx, BlockNumber blk, uint16 *nrecs, uint16 *flags, int64 *kmin, int64 *kmax) {
	Buffer buf = sift_lane_read_locked(idx, blk, BUFFER_LOCK_SHARE);
	const SiftColPageHead *h = SiftColPageKeys(BufferGetPage(buf));
	*nrecs = h->lane.nrecs;
	*flags = h->lane.flags;
	*kmin = h->kmin;
	*kmax = h->kmax;
	UnlockReleaseBuffer(buf);
}
static int wt_lanes_used(void *idx, const SiftSegEntry *e) {
	SiftWbufHeaderData hdr;
	int used = 0;
	sift_lane_read_header(idx, e, &hdr);
	for (int l = 0; l < SIFT_LANES; l++) {
		bool any = false;
		for (BlockNumber blk = hdr.lanes[l].head; BlockNumberIsValid(blk);) {
			Buffer buf = sift_lane_read_locked(idx, blk, BUFFER_LOCK_SHARE);
			any |= SiftLaneHead(BufferGetPage(buf))->nrecs > 0;
			blk = SiftLaneHead(BufferGetPage(buf))->next;
			UnlockReleaseBuffer(buf);
		}
		used += any;
	}
	return used;
}
static uint64 wt_rand_u64(void) { return pg_prng_uint64(&pg_global_prng_state); }
typedef struct WbufTestCbs {
	int (*lock_busy)(void *, SiftCWbufHint *, uint64, int *);
	void (*unlock_busy)(const int *, int);
	void (*set_fail_grow)(int);
	BlockNumber *(*lane_blocks)(void *, const SiftSegEntry *, int *);
	void (*page_head)(void *, BlockNumber, uint16 *, uint16 *, int64 *, int64 *);
	int (*lanes_used)(void *, const SiftSegEntry *);
	uint64 (*global_rand_u64)(void);
} WbufTestCbs;
static const WbufTestCbs wt_cbs = {wt_lock_busy, wt_unlock_busy, wt_fail_grow, wt_lane_blocks, wt_page_head, wt_lanes_used, wt_rand_u64};
void f1t_wbuf_env_exec(CpgCall *c) {
	c->p[1] = (void *)wbuf_test_schema();
	c->p[2] = (void *)&wt_cbs;
	c->i[0] = sift_cwbuf_key_leaf((Relation)c->p[0]);
}
static void leaf_tomb_ops(FunctionCallInfo fcinfo, int w, CpgCall *c) {
	if (w == 6 || w == 7) {
		ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
		Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
		SiftTombLog *log = sift_col_log(idx);
		InitMaterializedSRF(fcinfo, 0);
		if (log != NULL && w == 6) {
			DvSettle *st = NULL;
			uint32 n = log->nents + log->nrecent;
			SiftTomb *all = palloc(Max(n, 1) * sizeof(SiftTomb));
			if (log->nents > 0)
				memcpy(all, log->ents, log->nents * sizeof(SiftTomb));
			if (log->nrecent > 0)
				memcpy(all + log->nents, log->recent, log->nrecent * sizeof(SiftTomb));
			sift_rs_test_sort_tombs_by_seq(all, n);
			for (uint32 i = 0; i < n; i++) {
				if (all[i].kind == SIFT_TOMB_DVEC) {
					uint32 slots = sift_dv_slots_of(&all[i], n - i);
					SiftKey *keys;
					if (st == NULL)
						st = sift_col_dv_settle_begin(idx);
					uint32 nkeys = sift_col_dv_record_keys(st, &all[i], slots, &keys);
					for (uint32 k = 0; k < nkeys; k++)
						put_tomb_entry(rsi, keys[k], all[i].xid, all[i].cid, SIFT_TOMB_DELETE, 0x8000);
					i += slots - 1;
				} else
					put_tomb_entry(rsi, all[i].key, all[i].xid, all[i].cid, all[i].kind, all[i].flags);
			}
			if (st != NULL)
				sift_col_dv_settle_end(st);
		} else if (log != NULL) {
			SiftDvRec *r = palloc(sizeof(SiftDvRec));
			SiftTombWalk walk;
			SiftTomb buf[SIFT_TOMB_CAP], *e;
			uint32 nslots;
			sift_tomb_walk_begin(&walk, log);
			while ((e = sift_tomb_walk_next_rec(&walk, buf, &nslots)) != NULL) {
				if (nslots == 1)
					continue;
				sift_dv_decode(e, nslots, r);
				Datum v[6] = {TransactionIdGetDatum(r->xid), Int32GetDatum((int32)r->cid), Int64GetDatum((int64)r->gen), Int32GetDatum((int32)r->desc.part), Int32GetDatum((int32)r->desc.count), BoolGetDatum(r->bitmap)};
				bool nl[6] = {false};
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nl);
			}
			sift_tomb_walk_end(&walk);
		}
		index_close(idx, AccessShareLock);
	} else if (w == 10) {
		Relation rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
		const SiftSegEntry *e = sift_tomb_find_seg(sift_dir_read(rel));
		if (e == NULL)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("relation \"%s\" has no tombstone log", RelationGetRelationName(rel)), errhint("Delete a row of a sift_table, or give a column index track_changes.")));
		Buffer buf = ReadBuffer(rel, e->header_blk);
		if (PG_GETARG_BOOL(1)) {
			LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE);
			Page pg = BufferGetPage(buf);
			SiftPageSetUsed(pg, MAXALIGN(sizeof(SiftWbufHeaderData)) + offsetof(SiftTombHdr, chan));
			if (!PG_GETARG_BOOL(2))
				memset(&SIFT_TOMB_HDR(pg)->chan, 0xFF, sizeof(SiftTombChan));
			MarkBufferDirty(buf);
		} else
			LockBuffer(buf, BUFFER_LOCK_SHARE);
		Page pg = BufferGetPage(buf);
		Datum v[2] = {BoolGetDatum(SiftPageGetUsed(pg) >= MAXALIGN(sizeof(SiftWbufHeaderData)) + sizeof(SiftTombHdr)), Int64GetDatum((int64)SIFT_TOMB_HDR(pg)->chan.flags)};
		bool nl[2] = {false};
		UnlockReleaseBuffer(buf);
		relation_close(rel, NoLock);
		c->u[0] = sift_result_row(fcinfo, v, nl);
	} else if (w == 11) {
		Relation idx = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
		SiftTombLog *log;
		if (!sift_col_is_index(idx) || (log = sift_col_log(idx)) == NULL)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("relation \"%s\" is not a column index with a tombstone log", RelationGetRelationName(idx))));
		SiftTombChan ch = log->chan;
		if (!PG_ARGISNULL(1))
			ch.flags = (uint32)PG_GETARG_INT64(1);
		if (!PG_ARGISNULL(2))
			ch.base_xid = PG_GETARG_TRANSACTIONID(2);
		if (!PG_ARGISNULL(3) && PG_GETARG_BOOL(3)) {
			ch.witness[0] ^= 1;
			ch.witness[1] ^= 1;
		}
		if (!PG_ARGISNULL(1) || !PG_ARGISNULL(2) || !PG_ARGISNULL(3))
			sift_tomb_set_chan(idx, log, &ch);
		Datum v[2] = {Int64GetDatum(log->chan.flags), TransactionIdGetDatum(log->chan.base_xid)};
		bool nl[2] = {false};
		relation_close(idx, RowExclusiveLock);
		c->u[0] = sift_result_row(fcinfo, v, nl);
	} else {
		ReturnSetInfo *rsi = (ReturnSetInfo *)fcinfo->resultinfo;
		Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
		Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
		SiftTombLog *log = sift_col_log(idx);
		SiftColSource *src = sift_col_open(heap, idx, GetActiveSnapshot(), CurrentMemoryContext, 0, NULL, NULL);
		SiftColUnit unit;
		InitMaterializedSRF(fcinfo, 0);
		sift_col_begin(src, NULL, 0, 0, PG_UINT32_MAX);
		while (sift_col_next(src, &unit)) {
			SiftColSegment *seg;
			SiftCUnitView v;
			uint32 u, pa = 0, po = 0, tm = 0;
			if (!sift_col_unit_stored(&unit, &seg, &u) || !sift_cseg_unit_view(seg, u, &v))
				continue;
			sift_cunit_keyed_load(&v);
			for (uint32 p = 0; p < v.npages; p++) {
				uint64 lo = (uint64)sift_cunit_page_block(&v, unit.sb, p) << 16, offmask[SIFT_OFFMASK_WORDS] = {0};
				uint32 any = 0, own = 0;
				sift_cunit_page_offmask(&v, p, offmask);
				if (log != NULL) {
					sift_rs_test_page_tombs(log->ents, log->nents, lo, offmask, &any, &own);
					sift_rs_test_page_tombs(log->recent, log->nrecent, lo, offmask, &any, &own);
				}
				pa += any > 0;
				po += own > 0;
				tm += own;
			}
			Datum d[8] = {Int64GetDatum(seg->entry.gen), Int32GetDatum(unit.sb), BoolGetDatum(v.keyed), Int32GetDatum(v.nrows), Int32GetDatum(v.npages), Int32GetDatum(pa), Int32GetDatum(po), Int32GetDatum(tm)};
			bool nl[8] = {false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, d, nl);
		}
		sift_col_close(src);
		table_close(heap, AccessShareLock);
		index_close(idx, AccessShareLock);
	}
}
SiftStatus sift_cpg_f1t_b_leaf(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		FunctionCallInfo fcinfo = c->p[0];
		if (op == 1) {
			Oid typid = get_fn_expr_argtype(fcinfo->flinfo, 0);
			if (!sift_keymap_type(typid))
				ereport(ERROR, (errcode(ERRCODE_DATATYPE_MISMATCH), errmsg("a member is a text, varchar or uuid value")));
			c->u[0] = Int64GetDatum((int64)sift_member_hash(typid, PG_GETARG_DATUM(0)));
		} else if (op == 2) {
			Relation idx = sift_test_open_index_am(PG_GETARG_OID(0), AccessShareLock, "sift_col");
			Relation heap = NULL;
			TupleTableSlot *slot = NULL;
			SiftVis vis;
			ScopeVisCtx vctx = {&vis, NULL};
			SiftColBatch *batch = sift_cbatch_create(CurrentMemoryContext, sift_col_rel(idx)->schema);
			InitMaterializedSRF(fcinfo, 0);
			SiftDirSnapshot *dir = sift_dir_read(idx);
			if (c->b[0]) {
				heap = table_open(idx->rd_index->indrelid, AccessShareLock);
				vctx.slot = slot = table_slot_create(heap, NULL);
				sift_vis_begin(&vis, heap, GetActiveSnapshot(), idx, 0);
			}
			CF_CALL(idx, sift_rs_test_scope_entries(fcinfo->resultinfo, idx, CurrentMemoryContext, dir->segs, dir->nsegs, batch, c->b[0], c->b[0] ? scope_vis_fetch_cb : NULL, &vctx, &_sift_eb));
			if (c->b[0]) {
				ExecDropSingleTupleTableSlot(slot);
				sift_vis_end(&vis);
				table_close(heap, AccessShareLock);
			}
			index_close(idx, AccessShareLock);
		} else if (op == 3) {
			int w = (int)c->i[0];
			if (w == 5) {
				Relation idx = sift_col_open_index(PG_GETARG_OID(0), RowExclusiveLock);
				sift_maint_lock(idx, true);
				sift_dir_update(idx, &(SiftDirChange){.fn = clear_floor, .extra = InvalidBuffer});
				sift_maint_unlock(idx);
				index_close(idx, RowExclusiveLock);
			} else {
				Relation idx = sift_test_open_index_am(PG_GETARG_OID(0), AccessShareLock, "sift_col");
				SiftScopeSpecs *sp = sift_scope_specs(idx);
				SiftDirSnapshot *dir = sift_dir_read(idx);
				if (w == 3) {
					char *name = text_to_cstring(PG_GETARG_TEXT_PP(1));
					bool filled = false;
					for (int i = 0; sp != NULL && i < sp->n; i++) {
						if (strcmp(sp->s[i]->key_name, name) == 0) {
							SiftConnStamp floor[SIFT_SCOPE_JOURNALS];
							sift_scope_floor_get(&dir->meta, i, floor);
							filled = floor[0].lineage != 0;
						}
					}
					c->u[0] = BoolGetDatum(filled);
				} else {
					SiftConnStamp floors[SIFT_SCOPE_MAX][SIFT_SCOPE_JOURNALS];
					int nj[SIFT_SCOPE_MAX], ns = sp != NULL ? sp->n : 0;
					InitMaterializedSRF(fcinfo, 0);
					for (int s = 0; s < ns; s++) {
						sift_scope_floor_get(&dir->meta, s, floors[s]);
						nj[s] = sift_scope_njournals(sp->s[s]);
					}
					CF_CALL(idx, sift_rs_test_scope_floor_emit(fcinfo->resultinfo, ns, nj, &floors[0][0], &_sift_eb));
				}
				index_close(idx, AccessShareLock);
			}
		} else if (op == 4) {
			if (PG_ARGISNULL(0) || PG_ARGISNULL(1) || PG_ARGISNULL(3))
				c->b[0] = true;
			else if (c->i[0] == 6) {
				int64 key = PG_GETARG_INT64(3);
				c->u[0] = in_scope_eval(fcinfo, &key, 1);
			} else {
				Datum *elems;
				bool *nulls;
				int n;
				deconstruct_array(PG_GETARG_ARRAYTYPE_P(3), INT8OID, sizeof(int64), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, &elems, &nulls, &n);
				int64 *keys = palloc(Max(n, 1) * sizeof(int64));
				bool has_null = false;
				for (int i = 0; i < n; i++) {
					if (nulls[i]) {
						has_null = true;
						break;
					}
					keys[i] = DatumGetInt64(elems[i]);
				}
				if (has_null)
					c->b[0] = true;
				else
					c->u[0] = in_scope_eval(fcinfo, keys, n);
			}
		} else if (op == 6)
			c->i[1] = sift_scope_njournals(sift_scope_specs((Relation)c->p[0])->s[(int)c->i[0]]);
		else if (op == 7) {
			Relation idx = sift_test_open_index_am(PG_GETARG_OID(0), AccessShareLock, "sift_col");
			bool failed = false;
			c->i[0] = sift_scope_journals_probe(idx, PG_GETARG_INT32(1), PG_GETARG_INT32(2), &failed);
			c->b[0] = failed;
			index_close(idx, NoLock);
		} else if (op == 8) {
			Relation idx = c->p[1];
			ArrayType *units = PG_GETARG_ARRAYTYPE_P(1);
			int32 *u = (int32 *)ARR_DATA_PTR(units);
			uint64 recut = 0;
			for (int i = 0; i < ArrayGetNItems(ARR_NDIM(units), ARR_DIMS(units)); i++)
				recut |= UINT64CONST(1) << u[i];
			LockPage(idx, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
			c->b[0] = sift_maint_relocate_test(idx, recut);
			UnlockPage(idx, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
		} else if (op == 9)
			leaf_tomb_ops(fcinfo, (int)c->i[0], c);
		else if (op == 10) {
			Relation ch = sift_test_open_col_f1(PG_GETARG_OID(0), AccessShareLock);
			Relation pa = sift_test_open_col_f1(PG_GETARG_OID(1), ShareUpdateExclusiveLock);
			Relation heap = table_open(pa->rd_index->indrelid, ShareLock);
			sift_conn_connect(ch, heap, pa);
			table_close(heap, NoLock);
			index_close(pa, NoLock);
			index_close(ch, NoLock);
		} else if (op == 11) {
			int k = (int)c->i[0];
			if (k == 1 || k == 3) {
				Datum v[4] = {
					Int64GetDatum(k == 1 ? sift_col_gkept_stat[0] : sift_col_gdead_stat[0]),
					Int64GetDatum(k == 1 ? sift_col_gkept_stat[1] : sift_col_gdead_stat[1]),
					Int64GetDatum(k == 1 ? sift_col_gkept_stat[2] : sift_col_gdead_stat[2]),
					Int64GetDatum(k == 1 ? sift_col_gkept_stat[3] : sift_cseg_dict_blocks),
				};
				bool nl[4] = {0};
				c->u[0] = sift_result_row(fcinfo, v, nl);
			} else {
				Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
				LockPage(idx, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
				sift_test_wait(PG_GETARG_INT32(1));
				UnlockPage(idx, SIFT_MAINT_LOCK_BLKNO, ExclusiveLock);
				relation_close(idx, RowExclusiveLock);
			}
		} else if (op == 12) {
			Relation idx = sift_test_open_col_f1(PG_GETARG_OID(0), RowExclusiveLock);
			uint32 hash = wbuf_test_schema()->hash ^ (uint32)PG_GETARG_INT32(1);
			sift_test_wbuf_key_leaf = PG_GETARG_INT32(2);
			sift_dir_update(idx, &(SiftDirChange){.fn = set_hash, .arg = &hash, .extra = InvalidBuffer});
			relation_close(idx, RowExclusiveLock);
			c->u[0] = Int64GetDatum(wbuf_test_schema()->hash);
		} else if (op == 13)
			sift_dir_update((Relation)c->p[0], &(SiftDirChange){.extra = InvalidBuffer});
	);
}
#endif /* SIFT_TESTING */
