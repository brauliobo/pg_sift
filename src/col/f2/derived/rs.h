/*
 * col/f2/derived/rs.h - the sift-f2-derived entry points behind the derived index glue.
 */
#ifndef SIFT_F2_DERIVED_RS_H
#define SIFT_F2_DERIVED_RS_H

#include "col/f2/derived/dirty_plan.h"
#include "col/f2/drop/parts.h"
#include "table/f2/vm/vm.h"

typedef struct SiftDerivedDirtyLayout
{
	uint64		records_off;
	uint64		ranges_off;
	uint64		priors_off;
	uint64		bytes;
} SiftDerivedDirtyLayout;

typedef struct SiftDerivedBuildShape
{
	int			nworkers;
	int			nranges;
	uint32		record_cap;
	bool		batched;
} SiftDerivedBuildShape;

typedef struct SiftDerivedRefreshScan
{
	uint64		cap;
	uint64		admitted_bytes;
	uint64		last_dirty_gen;
	int			par_min;
	int			ndirty_parts;
	int			total_dirty;
	bool		preagg;
	bool		by_granule;
	bool		part_preagg;
	bool		granule_links;
	bool		deferred_before;
	bool		deferred_after;
	bool		deferred_target;
	bool		has_patched;
} SiftDerivedRefreshScan;

typedef enum SiftDerivedScanAction
{
	SIFT_DSCAN_KEEP = 0,
	SIFT_DSCAN_SPLIT_DIRTY,
	SIFT_DSCAN_SPLIT_ADD,
	SIFT_DSCAN_WHOLE,
	SIFT_DSCAN_ABORT
} SiftDerivedScanAction;

typedef struct SiftDerivedDirty
{
	int64		dirty_parts;
	int64		dirty_granules;
	int64		dirty_rows;
	int64		est_rewrite_bytes;
	uint64		version_lag;
	bool		exact;
	bool		dirty_known;
	bool		base_behind;
	bool		col_delta_present;
	bool		resume_pending;
	bool		lookup_dirty;
	bool		lookup_unknown;
	bool		metadata_only_handoff;
	bool		full_rebuild;
	bool		pairs_dirty;
	bool		pairs_lock_busy;
	uint32		lookup_kinds;
	int64		lookup_dirty_parts;
	int64		lookup_dirty_granules;
} SiftDerivedDirty;

extern void sift_derived_dirty_add_part(SiftDerivedDirty *dirty, const SiftPartDesc *part);
extern bool sift_derived_dirty_quiet(const SiftDerivedDirty *dirty);
extern bool sift_derived_within_diag_budget(uint64 links, uint32 base_partitions, uint64 base_rows, uint64 granule_rows, int epoch_pages);
extern bool sift_derived_cached_diag_applies(bool ready, const SiftDerivedDirty *dirty, uint64 synced, uint64 base_version);
extern bool sift_derived_plan_is_incremental(const SiftDerivedPartPlan *parts, int n, uint64 dirty_parts);
extern bool sift_derived_lag_asks_refresh(const SiftDerivedDirty *dirty, bool scope);
extern bool sift_derived_lag_asks_pairs(const SiftDerivedDirty *dirty, bool scope, bool needs_refresh);
extern bool sift_derived_lag_text(const SiftDerivedDirty *dirty, bool scope, bool needs_refresh, bool pairs_changed,
								  const char *lookup_label, char *out, size_t cap);
extern const char *sift_derived_maint_due(uint8 state, bool lagging, bool scope, uint64 reusable_blocks, int64 high_water,
										  int64 rel_blocks, int64 tail_blocks, const SiftDerivedDirty *dirty);
extern const char *sift_derived_state_label(uint8 state, uint32 failures, bool busy);
extern uint64 sift_derived_slack_bytes(const SiftDerivedRecord *records, int n);
extern int	sift_derived_payload_reps(const SiftDerivedRecord *records, int n, bool routes, int *out);

typedef struct SiftDerivedDemand
{
	uint32		base;
	int			changes;
	uint64		dirty;
	bool		journal;
} SiftDerivedDemand;

extern bool sift_derived_demand_open(void);
extern void sift_derived_demand_reset(void);
extern bool sift_derived_demand_note(uint32 base, int change, uint32 sub, uint64 rows, bool journal);
extern void sift_derived_demand_end_sub(bool abort, uint32 sub, uint32 parent);
extern bool sift_derived_demand_next(uint32 after, SiftDerivedDemand *out);
extern int	sift_derived_deps_get(uint32 base, uint64 generation, Oid *out);
extern void sift_derived_deps_put(uint32 base, uint64 generation, const Oid *oids, int n);
extern bool sift_derived_plan_base_get(uint32 index, uint32 heap, uint64 inval, uint32 cid, Oid *base);
extern void sift_derived_plan_base_put(uint32 index, uint32 heap, uint64 inval, uint32 cid, uint32 base);
extern int	sift_derived_order_prefix(int nkey, const int16 *indkey, const int16 *indoption, const uint8 *sort_flags,
									  const uint16 *key_cols, const int16 *leaf);

typedef struct SiftDerivedRun
{
	bool		more;
	bool		remaining_after;
	bool		did_work;
} SiftDerivedRun;

extern int	sift_derived_refresh_trigger(int current, uint16 rebuild_reasons);
extern int	sift_derived_parallel_admission(const SiftDerivedSourcePart *parts, int n, bool full, uint64 cap, int workers);
extern void sift_derived_run_carried(SiftDerivedRun *run, uint8 disp, bool outside_window);
extern void sift_derived_run_resume(const SiftDerivedRun *run, bool budget_deferred, uint64 last_planned_gen, uint64 target_gen,
									const SiftDerivedResumeCursor *cursor, const SiftDerivedResumeCursor *next,
									uint64 candidate_granules, uint64 granules_read, SiftDerivedLedger *ledger);
extern bool sift_derived_range_has_dirty(const uint64 *bits, uint32 start, uint32 span);
extern bool sift_derived_epochs_checkable(const SiftDerivedLedger *ledger, uint32 links);
extern bool sift_derived_epochs_at(const SiftDerivedLedger *ledger, uint64 manifest_version);
extern bool sift_derived_can_skip_unchanged(const SiftDerivedLedger *ledger);
extern bool sift_derived_defers_to_backpressure(const SiftDerivedLedger *ledger);
extern bool sift_derived_watermark_stale(const SiftDerivedLedger *previous, const SiftDerivedLedger *fresh);
extern bool sift_derived_schedule_due(bool populate, bool current, bool creating, uint8 link_mode, const SiftDerivedLedger *previous);
extern int	sift_derived_needs_by_state(uint8 state, bool async_build, bool async_mode, bool check_mode);
extern bool sift_derived_publish_needed(const SiftDerivedLedger *next, const SiftDerivedLedger *previous, bool records_same,
										bool cert_changed, bool full_rebuild);
extern bool sift_derived_reclaim_owed(const SiftDerivedPreReclaim *pre, bool changed, bool preagg);
extern uint64 sift_derived_reclaim_floor(const SiftDerivedPreReclaim *pre, bool changed, uint64 pass_floor);

extern void sift_derived_source_extent(const SiftDerivedRecord *records, int n, int from, uint64 src_gen, uint32 *granules,
									   uint64 *rows);
extern bool sift_derived_granules_agree(uint32 base, uint32 packed, uint64 gen, const SiftDerivedLedger *ledger);
extern bool sift_derived_totals_agree(const SiftDerivedLedger *ledger, uint64 meta_rows, uint64 meta_bytes, bool scope_base_rows);
extern int	sift_drop_unique_granules(uint32 *granules, int n);
extern void sift_drop_flag_parts(const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, bool expired, SiftPartDesc *out);
extern uint64 sift_drop_newest_xid(const SiftPartDesc *parts, int np, const uint64 *gens, int ngens);
extern int	sift_drop_vm_ranges(const SiftPartDesc *parts, int np, const uint64 *gens, int ngens, SiftVmClearRange *out);
extern void sift_drop_add_tally(SiftDropResult *total, const SiftDropResult *part);
extern const char *sift_derived_refresh_label(int refresh);
extern SiftColValue sift_derived_cell_value(const SiftCell *cell, int kind);

extern SiftDerivedDirtyLayout sift_derived_par_dirty_layout(uint32 n, uint32 record_cap, uint32 ndirty, uint32 npriors);
extern bool sift_derived_par_dirty_record_cap(const SiftPreaggDirtyRange *dirty, int ndirty, uint32 *cap);
extern bool sift_derived_par_build_shape(const SiftDerivedSourcePart *parts, int n, int requested, bool preagg, bool granular,
										 bool lookup, bool dict_leaves, SiftDerivedBuildShape *shape);
extern uint64 sift_derived_par_build_bytes(const SiftDerivedBuildShape *shape, uint32 n, uint64 share, uint64 budget,
										   uint64 *range_bytes);
extern int sift_derived_par_scan_part(SiftDerivedRefreshScan *scan, const SiftDerivedPartPlan *pp, uint8 *disp, uint16 *defer_reasons);
extern bool sift_derived_par_splits_ranges(const SiftDerivedRefreshScan *scan, int ndirty, uint64 candidate_granules);
extern bool sift_derived_par_outcome(const SiftDerivedRefreshScan *scan, const SiftDerivedResumeCursor *lineage, bool lineage_left,
									 uint64 target_gen, SiftDerivedResumeCursor *next);
extern bool sift_derived_par_is_prior_payload(uint64 derived_gen, const SiftDerivedRecord *priors, int n);
extern void sift_derived_order_ledger(SiftDerivedLedger *ledger);
extern void sift_derived_progress_decoded(SiftDerivedBuild *build, uint64 rescanned_before, uint64 progress_before);

/* schedule.c, idle_tail.c, refresh.c, check.c */
typedef struct SiftScheduleVisitStateC
{
	uint64		limit;
	uint64		consumed;
	uint64		split;
	uint64		rows;
	uint64		last;
	uint64		visits;
	uint64		total;
	int			nparts;
	bool		unordered;
	bool		dispatch;
	uint8		pad[2];
} SiftScheduleVisitStateC;

typedef struct SiftScheduleRunPlanC
{
	int			workers;
	uint8		derived_state;
	bool		scheduled;
	bool		use_sort;
	uint8		pad;
} SiftScheduleRunPlanC;

typedef struct SiftIdleTailCandC
{
	uint64		part_gen;
	uint32		hi_block;
	bool		is_immovable;
	bool		is_live_part;
	uint8		pad[2];
} SiftIdleTailCandC;

extern int	sift_derived_record_order_cmp(uint64 ak, uint32 gran_a, uint64 bk, uint32 gran_b);
extern bool sift_derived_schedule_skip_level0(uint8 level, uint64 nrows, uint32 flags);
extern uint8 sift_derived_schedule_visit_part(SiftScheduleVisitStateC *st, uint64 part_gen,
											  uint64 nrows, uint64 nbytes, uint32 ngranules,
											  uint32 dv_blk, uint64 *sort_key_out);
extern void sift_derived_schedule_plan_run(int nparts, uint64 split, int planned, bool more,
										   bool locked, bool in_parallel, bool unordered,
										   bool has_whole, SiftScheduleRunPlanC *out);
extern void sift_derived_clamp_telemetry(uint64 candidate_granules, uint64 decoded_granules,
										 uint16 plan_defer, uint16 extra_defer, uint32 *cg_out,
										 uint32 *dg_out, uint16 *defer_out);
extern bool sift_derived_part_touches_tail_rs(uint32 header_blk, uint64 stream_tail_blocks,
											  const uint32 *extlist_pages, int nextlist_pages,
											  uint32 cut);
extern bool sift_derived_tail_cut_precheck(uint64 available, uint32 eff_hw, uint32 nblocks,
										   bool has_top, uint64 min_blocks,
										   uint64 shrink_free_pct, uint64 pieces_pct);
extern uint32 sift_derived_compute_span_cut(uint32 hw, uint64 reusable, uint64 min_blocks,
											uint64 move_blocks);
extern bool sift_derived_reclaim_pct_due(uint64 blocks, uint32 nblocks, uint64 min_blocks,
										 uint64 pct);
extern bool sift_derived_plan_idle_tail_cands(const SiftIdleTailCandC *cands, int ncands,
											  uint64 live_part_tail_blocks, uint32 *cut_io,
											  uint32 hw, uint32 min_blocks, int *kept_idx_out,
											  int *nkept_out);
extern bool sift_derived_tail_attempt_budget_ok(uint32 want_meta, uint32 meta_slab, uint32 hw,
												uint32 cut, uint32 min_blocks, uint64 want_data,
												uint64 reusable);
extern uint64 sift_derived_tail_attempt_write_pages(uint64 want_data, int nparts, uint32 dir_meta);
extern uint8 sift_derived_classify_live_tail_page(uint16 ptype, uint64 page_gen,
												  uint64 skip_gen_from, uint32 hw,
												  const uint32 *dir_blocks, int ndir,
												  const uint64 *rec_gens, int nrecs,
												  int *rec_idx_out);
extern bool sift_derived_live_tail_part_owns_hw(uint16 ptype, uint32 hw, bool is_packed,
												bool is_remote, uint32 stream_hi,
												uint32 header_blk, const uint32 *extlist_pages,
												int nextlist_pages);
extern bool sift_derived_precheck_tail_pinned(uint8 derived_state, const uint32 *dir_blocks,
											  int ndir, const uint64 *rec_gens,
											  const uint32 *rec_hdrs, int nrecs, uint32 cut,
											  int *check_idx_out, int *ncheck_out);
extern bool sift_derived_should_run_finish(bool has_finish, bool more, bool building,
										   bool is_global_preagg);
extern bool sift_derived_should_certify_lookup(bool has_lookup_view, bool more,
											   bool prev_certified);
extern bool sift_derived_needs_refresh_step(bool has_output, bool scope_snapshot, bool same_base,
											bool same_mode, bool has_plan, bool has_ops_build,
											bool state_changed, bool synced_changed,
											bool scope_delta_only, bool ops_refresh_needed);
extern bool sift_derived_payload_unchanged(bool changed, uint64 written_bytes,
										   uint64 rebuilt_batches, int prev_n, int next_n,
										   uint64 prev_bytes, uint64 next_bytes);
extern int	sift_derived_effective_trigger(bool step_active, int trigger);
extern void sift_derived_step_post_refresh(bool has_res, bool is_preagg, bool changed,
										   bool payload_unchanged, bool step_done,
										   const SiftDerivedPreReclaim *pre, bool blocks_not_grown,
										   bool *carry_tail_out, bool *check_fresh_out);
extern bool sift_derived_reclaim_retry_unfiltered(bool step_done, uint64 skip,
												  bool quarantined_bloat, bool step_spent,
												  uint32 blocks_after, uint32 blocks_before,
												  bool reclaim_due);
extern bool sift_derived_should_note_ok(bool changed, bool step_busy, bool step_deferred,
										bool step_more, bool spent, uint32 failures_consec);
extern bool sift_derived_is_packed_dv_root(uint64 derived_gen, uint32 granule, uint32 flags);
extern int	sift_derived_packed_dv_src_gens(const SiftDerivedRecord *records, int n,
											uint64 *out_gens);
extern bool sift_derived_dv_base_matches(bool has_rel, uint32 rel_number, uint32 spc_oid,
										 uint32 hdr_rel_number, uint32 hdr_spc_oid);
extern bool sift_derived_missing_base_corrupt(uint64 base_manifest_version, uint64 synced_version);
extern void sift_derived_plan_dv_check_extent(bool batch_dv, bool has_delvec_sec,
											  bool dv_base_matches, uint32 part_ngranules,
											  uint64 part_nrows, uint32 rec_span,
											  uint32 rest_granules, uint64 rest_rows,
											  uint32 full_source_granules, uint32 *ngranules_out,
											  uint64 *nrows_out, uint32 *base_ng_out);

#endif							/* SIFT_F2_DERIVED_RS_H */
