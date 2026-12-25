/*
 * core/sift_rs_ffi.h - version-invariant C <-> Rust FFI contract.
 *
 * Included by PostgreSQL (src/host_pg/), SQLite (sqlite/host/), MariaDB
 * (mariadb/host/), and C strangler-fig callers. Contains NO host headers.
 * Mirrors rust/crates/sift-abi/src/lib.rs byte-for-byte.
 */
#ifndef SIFT_RS_FFI_H
#define SIFT_RS_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define SIFT_RS_ABI_VERSION		1U
#define SIFT_RS_BLCKSZ			8192U
#define SIFT_RS_ERR_MSG_CAP		512U
#define SIFT_RS_ERR_DETAIL_CAP	512U
#define SIFT_RS_ERR_HINT_CAP	256U

/* -------------------------------------------------------------------------
 * 1. Opaque Host Handles (never dereferenced in Rust)
 * ------------------------------------------------------------------------- */
typedef struct HostRel HostRel;
typedef struct HostMemCtx HostMemCtx;
typedef struct HostMemTracker HostMemTracker;
typedef struct HostXlog HostXlog;
typedef struct HostBufFile HostBufFile;
typedef struct HostSnap HostSnap;
typedef struct HostReadStream HostReadStream;
typedef struct HostRegex HostRegex;

/*
 * HostBuf: value-type buffer token.
 *   PG:    id = (uint64_t)(int64_t)Buffer (1-based), page = BufferGetPage(buf)
 *   Embed: id = (uint64_t)(uintptr_t)Buffer,         page = (uint8_t *)buf
 * Invalid buffer has page == NULL (and id == 0).
 */
typedef struct HostBuf
{
	uint64_t	id;
	uint8_t    *page;			/* BLCKSZ (8192) bytes while pinned; NULL when invalid */
	uint32_t	blkno;			/* physical BlockNumber */
	uint8_t		lock_mode;		/* 0=none, 1=SHARE, 2=EXCLUSIVE */
	uint8_t		flags;			/* bit 0: dirty/registered in xlog */
	uint16_t	_pad;
} HostBuf;

#define SIFT_BUF_LOCK_NONE		0U
#define SIFT_BUF_LOCK_SHARE		1U
#define SIFT_BUF_LOCK_EXCLUSIVE	2U

/* -------------------------------------------------------------------------
 * 2. Error & Status Contract (maps 1:1 to PostgreSQL SQLSTATE + damage.h)
 * ------------------------------------------------------------------------- */
typedef enum SiftStatus
{
	SIFT_STATUS_OK = 0,
	SIFT_STATUS_ERR_CORRUPT_INDEX = 1,
	SIFT_STATUS_ERR_CORRUPT_DATA = 2,
	SIFT_STATUS_ERR_CORRUPT_OTHER_DATA = 3,
	SIFT_STATUS_ERR_CORRUPT_OTHER_INDEX = 4,
	SIFT_STATUS_ERR_LIMIT = 5,
	SIFT_STATUS_ERR_UNSUPPORTED = 6,
	SIFT_STATUS_ERR_PREREQ = 7,
	SIFT_STATUS_ERR_INVALID_PARAM = 8,
	SIFT_STATUS_ERR_RANGE = 9,
	SIFT_STATUS_ERR_SYNTAX = 10,
	SIFT_STATUS_ERR_REGEX = 11,
	SIFT_STATUS_ERR_ENCODING = 12,
	SIFT_STATUS_ERR_SERIALIZATION = 13,
	SIFT_STATUS_ERR_OOM = 14,
	SIFT_STATUS_ERR_CANCELED = 15,
	SIFT_STATUS_ERR_ARENA_FULL = 16,
	SIFT_STATUS_ERR_SERIAL_FALLBACK = 17,
	SIFT_STATUS_ERR_WORK_MEM = 18,
	SIFT_STATUS_ERR_HOST_PROPAGATE = 19,
	SIFT_STATUS_ERR_INVARIANT = 20,
	SIFT_STATUS_ERR_PANIC = 21,
} SiftStatus;

/*
 * Caller-allocated fixed-size error buffer (lives on stack of the C entrypoint).
 * All strings are NUL-terminated UTF-8. Zero heap allocation on error path.
 */
typedef struct SiftErrBuf
{
	uint32_t	status;
	uint32_t	arg0;
	uint32_t	arg1;
	uint32_t	msg_len;
	uint32_t	detail_len;
	uint32_t	hint_len;
	char		msg[SIFT_RS_ERR_MSG_CAP];
	char		detail[SIFT_RS_ERR_DETAIL_CAP];
	char		hint[SIFT_RS_ERR_HINT_CAP];
} SiftErrBuf;

/* -------------------------------------------------------------------------
 * 3. CPU Capabilities Snapshot (matches core/cpu.h)
 * ------------------------------------------------------------------------- */
typedef struct SiftRsCpu
{
	uint32_t	flags;
	uint32_t	detected;
	uint32_t	active;
} SiftRsCpu;

/* -------------------------------------------------------------------------
 * 4. Batched Block Read Request (matches core/f2/io_stream.h SiftBlockReq)
 * ------------------------------------------------------------------------- */
typedef struct SiftHostBlockRead
{
	uint32_t	blkno;
	uint8_t		lock_mode;
	uint8_t		_pad[3];
} SiftHostBlockRead;

typedef struct SiftHostSliceCopy
{
	uint32_t	blkno;
	uint16_t	page_off;
	uint16_t	len;
	uint32_t	dst_off;
	uint32_t	_pad;
} SiftHostSliceCopy;

/* -------------------------------------------------------------------------
 * 5. Rust-to-C Host Callbacks (implemented by PG, SQLite, MariaDB hosts)
 *
 * CRITICAL CONTRACT:
 *   NONE of these functions may ever longjmp/siglongjmp across the caller!
 *   Every fallible host operation wraps PG/SQLite calls in SIFT_HOST_TRY
 *   and returns a SiftStatus (writing details into *err when non-NULL).
 * ------------------------------------------------------------------------- */

/* Interrupts */
bool		sift_host_interrupt_pending(void);
SiftStatus	sift_host_check_interrupts(SiftErrBuf *err);

/* Memory allocation & budget accounting */
void	   *sift_host_alloc(HostMemCtx *cx, HostMemTracker *tracker,
							size_t bytes, size_t align, bool zero, SiftErrBuf *err);
void	   *sift_host_realloc(void *ptr, HostMemTracker *tracker,
							  size_t new_bytes, SiftErrBuf *err);
void		sift_host_free(void *ptr);
uint8_t		sift_host_mem_pressure(HostMemTracker *tracker, bool exact);
size_t		sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops);
void		sift_host_mem_note_rust_delta(int64_t delta_bytes);
void		sift_host_pin_heap(void);

/* Page / Buffer I/O */
SiftStatus	sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode,
							   HostBuf *out, SiftErrBuf *err);
SiftStatus	sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
									 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err);
void		sift_host_buf_release(HostBuf *buf);
void		sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs);
SiftStatus	sift_host_buf_read_slices(HostRel *rel, const SiftHostSliceCopy *copies,
									  uint32_t ncopies, uint8_t *dst_base, size_t dst_cap,
									  uint8_t expect_type, uint64_t expect_gen,
									  uint32_t expect_part_id, uint8_t io_mode, SiftErrBuf *err);
SiftStatus	sift_host_page_check(HostRel *rel, const HostBuf *buf,
								 uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err);

/* Generic XLog */
SiftStatus	sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err);
SiftStatus	sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
									uint8_t **page_out, SiftErrBuf *err);
SiftStatus	sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err);
void		sift_host_xlog_abort(HostXlog *xlog);

/* Temporary Spill Files (BufFile) */
SiftStatus	sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err);
SiftStatus	sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err);
SiftStatus	sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err);
SiftStatus	sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence,
								   SiftErrBuf *err);
void		sift_host_buffile_close(HostBufFile *f);

/* Hashing & Compression */
uint32_t	sift_host_hash_bytes(const uint8_t *data, size_t len);
uint64_t	sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed);
uint64_t	sift_host_hash_u32_ext(uint32_t k, uint64_t seed);
bool		sift_host_colz_available(uint8_t alg);
size_t		sift_host_colz_bound(uint8_t alg, size_t len);
SiftStatus	sift_host_lz4_compress(const uint8_t *src, size_t src_len,
								   uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus	sift_host_lz4_decompress(const uint8_t *src, size_t src_len,
									 uint8_t *dst, size_t dst_len, SiftErrBuf *err);
SiftStatus	sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level,
									uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus	sift_host_zstd_decompress(const uint8_t *src, size_t src_len,
									  uint8_t *dst, size_t dst_len, SiftErrBuf *err);

/* StringInfo & Limits (safe host wrappers, never longjmp) */
SiftStatus	sift_host_stringinfo_append(void *si, const uint8_t *data, size_t len, SiftErrBuf *err);
void		sift_host_stringinfo_reset(void *si);
int32_t		sift_host_stringinfo_len(const void *si);
int64_t		sift_host_limit_get(const char *name, int64_t def);

/* Diagnostics / Logging (infallible, never raises ERROR) */
void		sift_host_log(uint8_t level, const uint8_t *msg, size_t len);

/* Text search stemmer callback (PG wraps sift_ts_stem in SIFT_HOST_TRY; embedded is no-op) */
SiftStatus	sift_host_ts_stem(void *ts, char *w, int len, int *out_len, SiftErrBuf *err);

/* -------------------------------------------------------------------------
 * 6. C-to-Rust Entrypoints (exported from libsift_rs.a, hidden in .so)
 * ------------------------------------------------------------------------- */
uint32_t	sift_rs_abi_version(void);
SiftStatus	sift_rs_init(const SiftRsCpu *cpu, SiftErrBuf *err);
void		sift_rs_cpu_rebind(const SiftRsCpu *cpu);

/* Phase 0 smoke/selftest entrypoints (compiled only when SIFT_TESTING / testing feature) */
SiftStatus	sift_rs_selftest_roundtrip(uint64_t x, uint64_t *out, SiftErrBuf *err);
SiftStatus	sift_rs_selftest_panic(SiftErrBuf *err);
SiftStatus	sift_rs_selftest_host_err(HostRel *rel, uint32_t bad_blkno, SiftErrBuf *err);
void	   *sift_rs_selftest_handle_new(uint64_t tag, SiftErrBuf *err);
void		sift_rs_selftest_handle_drop(void *ptr);
void		sift_rs_selftest_counts(uint64_t *live_out, uint64_t *dropped_out, uint64_t *unwind_drops_out);

/* -------------------------------------------------------------------------
 * 7. Wave 5C: Vectorized Execution, Costing, Scope & Planner Bridge FFI
 * ------------------------------------------------------------------------- */
typedef struct SiftRsRawKeys SiftRsRawKeys;
typedef struct SiftRsDistinctU64 SiftRsDistinctU64;
typedef struct SiftRsDu64G SiftRsDu64G;
typedef struct SiftRsTieredSet SiftRsTieredSet;
typedef struct SiftRsTournament SiftRsTournament;
typedef struct SiftRsFilterReg SiftRsFilterReg;
typedef struct SiftRsScopeParsed SiftRsScopeParsed;
typedef struct SiftRsQueryIr SiftRsQueryIr;
typedef struct SiftRsStoreCatalog SiftRsStoreCatalog;
typedef struct SiftRsPlanDecision SiftRsPlanDecision;
typedef struct SiftRsCteDriver SiftRsCteDriver;

/* Wide accumulator overflow error helper (zero longjmp through Rust) */
SiftStatus	sift_rs_acc_wide_overflow_err(SiftErrBuf *err);

/* Calendar kernels (zone pieces passed as slices; zero longjmp through Rust) */
int			sift_rs_vcal_date_to_ts(int64_t *d, const int32_t *a, uint16_t n,
									const int64_t *zone_from, const int64_t *zone_off,
									int zone_n, const uint64_t *chk);
int			sift_rs_vcal_date_trunc(int64_t *d, const int64_t *a, uint16_t n, int unit,
									const int64_t *zone_from, const int64_t *zone_off,
									int zone_n, const uint64_t *chk);
void		sift_rs_vcal_extract(void *out, const void *a, bool is_date, uint16_t n,
								 int field, const int64_t *zone_from, const int64_t *zone_off,
								 int zone_n, const uint64_t *chk, uint64_t *special);

/* Raw byte-slice key interner (agg/ht/rawkey.h) */
SiftRsRawKeys *sift_rs_rawkeys_new(void);
void		sift_rs_rawkeys_drop(void *m);
void		sift_rs_rawkeys_presize(SiftRsRawKeys *m, uint32_t n);
SiftStatus	sift_rs_rawkeys_code(SiftRsRawKeys *m, const void *p, uint32_t len,
								 uint32_t **out, SiftErrBuf *err);
uint64_t	sift_rs_rawkeys_bytes(const SiftRsRawKeys *m);
void		sift_rs_rawkeys_reset(SiftRsRawKeys *m);

/* Distinct u64 / grouped / tiered handles (agg/distinct/{u64,tiered}.h) */
SiftRsDistinctU64 *sift_rs_du64_create(uint64_t budget_bytes);
void		sift_rs_du64_drop(void *d);
uint32_t	sift_rs_du64_add(SiftRsDistinctU64 *d, const uint64_t *vals, uint32_t n);
uint64_t	sift_rs_du64_count(const SiftRsDistinctU64 *d);
uint64_t	sift_rs_du64_bytes(const SiftRsDistinctU64 *d);
uint64_t	sift_rs_du64_bytes_after(const SiftRsDistinctU64 *d, uint32_t more);
bool		sift_rs_du64_iter_next(const SiftRsDistinctU64 *d, uint64_t *cursor, uint64_t *val_out);

SiftRsDu64G *sift_rs_du64g_create(uint64_t budget_bytes, uint64_t radix_cap);
void		sift_rs_du64g_drop(void *d);
void		sift_rs_du64g_set_budget(SiftRsDu64G *d, uint64_t budget_bytes);
uint64_t	sift_rs_du64g_bytes(const SiftRsDu64G *d);
bool		sift_rs_du64g_add(SiftRsDu64G *d, uint32_t gid, uint64_t value, void *stats);
SiftStatus	sift_rs_du64g_add_batch(SiftRsDu64G *d, const uint32_t *gids, const uint64_t *vals,
									uint32_t n, void *stats, uint32_t *done_out, SiftErrBuf *err);
SiftStatus	sift_rs_du64g_groups_prepare(SiftRsDu64G *d, uint64_t final_scratch_limit,
										 void *stats, SiftErrBuf *err);
bool		sift_rs_du64g_groups_next(const SiftRsDu64G *d, uint64_t *cursor,
									  uint32_t *gid_out, uint64_t *cnt_out);
SiftStatus	sift_rs_du64g_pairs_prepare(SiftRsDu64G *d, uint64_t final_scratch_limit,
										void *stats, SiftErrBuf *err);
bool		sift_rs_du64g_pairs_next(const SiftRsDu64G *d, uint64_t *cursor,
									 uint32_t *gid_out, uint64_t *val_out);

SiftRsTieredSet *sift_rs_tiered_create(uint64_t budget_bytes);
void		sift_rs_tiered_drop(void *ts);
uint64_t	sift_rs_tiered_bytes(const SiftRsTieredSet *ts);
int32_t		sift_rs_tiered_add_slow(SiftRsTieredSet *ts, SiftRsDu64G *gflat, uint64_t budget,
									void *acc, uint32_t gid, uint64_t val, void *stats);
uint32_t	sift_rs_tiered_drain_collect(SiftRsTieredSet *ts, void *acc,
										 uint64_t *out_buf, uint32_t out_cap);

/* Top-N tournament handle (agg/topn/tourn.h) */
SiftStatus	sift_rs_tourn_create(const void *spec, uint64_t max_bytes,
								 SiftRsTournament **out, SiftErrBuf *err);
void		sift_rs_tourn_drop(void *t);
void	   *sift_rs_tourn_stats(SiftRsTournament *t);
SiftStatus	sift_rs_tourn_page_frontier(SiftRsTournament *t, uint32_t capacity, SiftErrBuf *err);
SiftStatus	sift_rs_tourn_push(SiftRsTournament *t, uint8_t kind, uint32_t part_slot,
							   uint32_t local_g, uint32_t part_idx, const void *k0,
							   const void *k1, uint64_t shared_theta, bool *accepted_out,
							   uint32_t *tokens_out, SiftErrBuf *err);
SiftStatus	sift_rs_tourn_offer(SiftRsTournament *t, const void *row, bool *accepted_out,
								uint64_t *theta_out, bool *win_added_out, SiftErrBuf *err);
bool		sift_rs_tourn_theta(const SiftRsTournament *t, int64_t *key0, bool *null0);
SiftStatus	sift_rs_tourn_merge(SiftRsTournament *dst, const SiftRsTournament *src,
								uint64_t *theta_out, SiftErrBuf *err);
SiftStatus	sift_rs_tourn_rewind(SiftRsTournament *t, uint64_t skip, SiftErrBuf *err);
SiftStatus	sift_rs_tourn_finish(SiftRsTournament *t, SiftErrBuf *err);
SiftStatus	sift_rs_tourn_next(SiftRsTournament *t, void *row, bool *has_row_out, SiftErrBuf *err);
int32_t		sift_rs_tourn_pop_step(SiftRsTournament *t, uint64_t shared_theta,
								   void *tok_out, uint32_t *saved_base_out);
void		sift_rs_tourn_expand_end(SiftRsTournament *t, uint32_t saved_base);
void		sift_rs_tourn_progress(const SiftRsTournament *t, uint32_t *tokens_out,
								   uint32_t *winners_out);

/* Costing, cardinality & range-join FFI (agg/cost/{model,card_est,range_join}.h) */
typedef struct SiftRsPbCostParams
{
	double		seq_page_cost;
	double		random_page_cost;
	double		cpu_tuple_cost;
	double		cpu_index_tuple_cost;
	double		cpu_operator_cost;
	double		parallel_setup_cost;
	double		parallel_tuple_cost;
	double		effective_cache_pages;
	double		shared_buffers_pages;
	uint64_t	work_mem_bytes;
	uint64_t	hash_mem_bytes;
	int32_t		max_parallel_workers;
	uint32_t	granule_rows;
} SiftRsPbCostParams;

typedef struct SiftRsInterval
{
	int64_t		lo;
	int64_t		hi;
} SiftRsInterval;

double		sift_rs_agg_cold_share(double pages, const SiftRsPbCostParams *params);
void		sift_rs_agg_estimate_cost(const void *inputs, const SiftRsPbCostParams *params,
									  double selectivity, bool is_preagg, bool is_streaming,
									  double fixed_cost, int n_workers,
									  double *startup_out, double *total_out);
int			sift_rs_agg_choose_workers(const void *inputs, const SiftRsPbCostParams *params,
									   double selectivity, bool is_preagg, bool is_streaming,
									   double fixed_cost, int max_workers,
									   double *startup_out, double *total_out);
void		sift_rs_card_estimate(const void *s, const void *q, void *out);
void		sift_rs_card_sample_kept(const void *s, const void *q, bool *kept);
uint32_t	sift_rs_range_join_merge_intervals(SiftRsInterval *intervals, uint32_t n);
double		sift_rs_range_join_sample_share(const void *zones, const uint16_t *nrows,
											uint32_t n_sample, const SiftRsInterval *intervals,
											uint32_t n_intervals, double granules);
double		sift_rs_range_join_period_sel(const void *cs, const SiftRsInterval *periods,
										  uint32_t n_periods, double base_sel,
										  bool base_implies_union);

/* Scope option parser & pair utilities (col/scope/{parse,legs}.c) */
typedef struct SiftRsScopeRelView
{
	const char *schema;
	const char *name;
	const char *a;
	const char *b;
	const char *index_name;
} SiftRsScopeRelView;

typedef struct SiftRsScopeSpecView
{
	const char *key_name;
	const char *fk;
	SiftRsScopeRelView rel;
	bool		has_joined;
	SiftRsScopeRelView joined;
	bool		has_via;
	SiftRsScopeRelView via;
	uint32_t	ncols;
	double		max_multiplicity;
	const char *raw_text;
} SiftRsScopeSpecView;

SiftStatus	sift_rs_scope_parse(const char *text, SiftRsScopeParsed **out, SiftErrBuf *err);
void		sift_rs_scope_parsed_drop(void *p);
int			sift_rs_scope_parsed_len(const SiftRsScopeParsed *p);
bool		sift_rs_scope_parsed_get(const SiftRsScopeParsed *p, int idx, SiftRsScopeSpecView *out);
const char *sift_rs_scope_parsed_col(const SiftRsScopeParsed *p, int spec_idx, uint32_t col_idx);

/* FilterReg & refusal labels (agg/plan/shape.c, agg/refuse/emit.c) */
SiftRsFilterReg *sift_rs_freg_create(uint32_t max_filters);
void		sift_rs_freg_drop(void *r);
int			sift_rs_freg_add(SiftRsFilterReg *r, const void *canon, uint32_t len);
int			sift_rs_freg_count(const SiftRsFilterReg *r);
void		sift_rs_freg_truncate(SiftRsFilterReg *r, int n);
const char *sift_rs_refuse_candidate_label(const char *arm);

/* PG-version-independent Planner Bridge (`QueryIr` / `PlanDecision` / `CteTrialDriver`) */
typedef struct SiftRsPbPlannerConfig
{
	bool		enable_agg;
	bool		enable_scope;
	bool		enable_star;
	bool		enable_unnest;
	bool		enable_hybrid;
	bool		enable_fuse;
	bool		enable_cte_rewrite;
	bool		enable_adaptive_keys;
	bool		force_agg;
} SiftRsPbPlannerConfig;

typedef struct SiftRsPlanDiagnostics
{
	uint32_t	card_estimates;
	uint32_t	scope_checks;
	uint32_t	cte_variants_tried;
	uint32_t	paths_emitted;
} SiftRsPlanDiagnostics;

typedef struct SiftRsPlanActionSummary
{
	uint32_t	action_kind;
	uint32_t	sub_kind;
	uint32_t	rel_id;
	uint32_t	index_id;
	int32_t		workers;
	double		startup_cost;
	double		total_cost;
	double		rows;
} SiftRsPlanActionSummary;

typedef struct SiftRsPlanRefusalView
{
	const char *arm;
	const char *slug;
	const char *detail;
	uint32_t	category;
	bool		of_shape;
	double		refused_rows;
	bool		has_costs;
	double		scan_cost;
	double		normal_cost;
} SiftRsPlanRefusalView;

typedef struct SiftRsPbStmtSummary
{
	bool		has_variant;
	uint32_t	variant;
	double		startup_cost;
	double		total_cost;
	bool		has_equiv_plain_cost;
	double		equiv_plain_cost;
	bool		runs_agg_scan;
	bool		has_scope;
	bool		has_parallel_append;
	bool		repeated_lateral_work;
	bool		union_scans_safe;
	bool		full_join_order_needed;
} SiftRsPbStmtSummary;

typedef struct SiftRsPbCteStep
{
	bool		is_done;
	uint32_t	variant;
	double		startup_cost;
	double		total_cost;
	bool		runs_agg_scan;
	uint32_t	variants_evaluated;
	bool		pin_join_origins;
	bool		drop_redundant_lineage_quals;
	bool		scope_only_inline;
	bool		lateral_share;
	bool		union_buckets;
	const char *inline_ctes_csv;
	const char *keep_ctes_csv;
} SiftRsPbCteStep;

SiftRsQueryIr *sift_rs_pb_query_ir_new(uint32_t hook_stage, uint32_t upper_kind,
									uint16_t query_level, uint32_t flags_bits);
void		sift_rs_pb_query_ir_drop(void *ir);
void		sift_rs_query_ir_set_env(SiftRsQueryIr *ir, uint16_t pg_major,
									 const SiftRsPbCostParams *params);
uint32_t	sift_rs_pb_query_ir_add_rel(SiftRsQueryIr *ir, uint32_t rti, uint32_t rte_kind,
									 uint32_t rel_oid, const char *name, double pg_rows,
									 double pg_pages, double allvis_frac, bool is_partitioned,
									 bool has_sift_source, uint32_t sift_index_id, bool is_sift_table);
void		sift_rs_pb_query_ir_add_cte(SiftRsQueryIr *ir, const char *name, bool recursive,
									 uint32_t materialize, uint32_t ref_count,
									 bool is_dimension_like, bool is_scope_pairs,
									 bool has_sift_scan, bool has_raising_expr,
									 bool has_lateral_ref, double est_rows);
void		sift_rs_pb_query_ir_add_existing_path(SiftRsQueryIr *ir, uint32_t pg_node,
											   bool is_sift_path, bool is_ordered,
											   bool is_native_index_lookup, double startup_cost,
											   double total_cost, double rows);

SiftRsStoreCatalog *sift_rs_store_catalog_new(void);
void		sift_rs_store_catalog_drop(void *cat);
uint32_t	sift_rs_store_catalog_add_index(SiftRsStoreCatalog *cat, uint32_t index_oid,
											uint32_t rel_oid, const char *name,
											const char *am_name, bool is_table,
											bool is_partial, bool predicate_implied,
											double live_rows, uint64_t stored_bytes,
											uint64_t total_granules, uint32_t nparts,
											uint32_t nfiles, double allvis_frac);

SiftStatus	sift_rs_pb_plan_query(const SiftRsQueryIr *ir, const SiftRsStoreCatalog *cat,
							   const SiftRsPbPlannerConfig *cfg, SiftRsPlanDecision **out,
							   SiftErrBuf *err);
void		sift_rs_pb_decision_drop(void *d);
uint32_t	sift_rs_decision_action_count(const SiftRsPlanDecision *d);
bool		sift_rs_decision_action_at(const SiftRsPlanDecision *d, uint32_t idx,
									   SiftRsPlanActionSummary *out);
uint32_t	sift_rs_decision_refusal_count(const SiftRsPlanDecision *d);
bool		sift_rs_decision_refusal_at(const SiftRsPlanDecision *d, uint32_t idx,
										SiftRsPlanRefusalView *out);
void		sift_rs_decision_diagnostics(const SiftRsPlanDecision *d, SiftRsPlanDiagnostics *out);

SiftRsCteDriver *sift_rs_pb_cte_driver_new(const SiftRsPbPlannerConfig *cfg);
void		sift_rs_pb_cte_driver_drop(void *drv);
SiftStatus	sift_rs_pb_cte_driver_begin(SiftRsCteDriver *drv, const SiftRsQueryIr *ir,
									 const SiftRsStoreCatalog *cat, SiftRsPbCteStep *step_out,
									 SiftErrBuf *err);
SiftStatus	sift_rs_pb_cte_driver_feed(SiftRsCteDriver *drv, const SiftRsPbStmtSummary *summary,
									SiftRsPbCteStep *step_out, SiftErrBuf *err);

#ifdef __cplusplus
}
#endif
#endif							/* SIFT_RS_FFI_H */
