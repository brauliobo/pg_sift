/*
 * col/f2/cube/opt_stream.h - physically separate optional cube streams for Format 2.3:
 *   - SEC_SCOPE_DSET_STREAMS (0x041E): signed 64-bit DISTINCT sets
 *   - SEC_SCOPE_LAZY_GROUPS  (0x0421): lazy dims & rollups with sparse non-null masks and raw IEEE float extrema
 *
 * Portable (core/host.h only).
 */
#ifndef SIFT_COL_CUBE_OPT_STREAM_H
#define SIFT_COL_CUBE_OPT_STREAM_H

#include "core/host.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

#ifdef SIFT_TESTING
typedef struct SiftScopeOptStreamStats
{
	int64		dset_stream_reads;
	int64		dset_stream_bytes;
	int64		lazy_group_reads;
	int64		lazy_group_bytes;
	int64		dset_packed_bytes;
	int64		lazy_group_packed_bytes;
	int64		fanout_folds;
	int64		membership_spills;
} SiftScopeOptStreamStats;

extern SiftScopeOptStreamStats sift_f2_scope_opt_stats;
#endif

typedef struct SiftOptStreamWriter
{
	uint32		magic;
	uint32		nframes;
	uint32		nrestarts;
	bool		active;
	MemoryContext mcxt;
	uint64		limit;
	SiftScopePoolBudget *budget;
	SiftScopePool payload;
	SiftScopePool restarts;
	SiftScopePool lengths;
	SiftScopeSection base_sec;
	SiftScopeSection base_dir_sec;
	uint32		base_nframes;
	uint32		base_nrestarts;
	uint64		base_pay_len;
	uint64		base_restarts_off;
	uint64		base_lengths_off;
} SiftOptStreamWriter;

typedef struct SiftOptWriters
{
	SiftOptStreamWriter dset;
	SiftOptStreamWriter group;
	const SiftScopeMeta *base_src;
	bool		v2;
} SiftOptWriters;

extern void sift_opt_writers_init(SiftOptWriters *w, MemoryContext mcxt, uint64 limit, SiftScopePoolBudget *budget);
extern void sift_opt_writers_set_budget(SiftOptWriters *w, SiftScopePoolBudget *budget);
extern void sift_opt_writers_seed(SiftOptWriters *w, const SiftScopeMeta *old);
extern void sift_opt_writers_close(SiftOptWriters *w, bool unwind);
extern uint32 sift_opt_stream_append(SiftOptStreamWriter *w, const void *data, uint32 len);
extern void sift_opt_stream_emit(SiftOptStreamWriter *w, SiftScopeWrite *out,
								 SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag);
extern void sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out,
									 SiftScopeSecEntry *dir, uint32 *nsec);
extern bool sift_opt_dir_read_footer(const SiftScopeSection *opt_dir, uint32 expect_magic,
									 SiftScopeOptStreamFooter *ft);

extern bool sift_opt_stream_read_frame(const SiftScopeMeta *m, uint32 expect_magic, uint32 ordinal,
									   bool is_dset, bool count_stats, char **buf_out, uint32 *len_out);
extern bool sift_opt_stream_read_frame_v2(const SiftScopeSection *pay_sec, const SiftScopeSection *opt_dir,
										  uint32 expect_magic, uint32 ordinal, bool is_dset, bool count_stats,
										  char **buf_out, uint32 *len_out);
extern bool sift_opt_stream_verify(const SiftScopeSection *sec, uint32 expect_magic);
extern bool sift_opt_stream_verify_v2(const SiftScopeSection *pay_sec, const SiftScopeSection *opt_dir,
									  uint32 expect_magic);

extern uint8 sift_opt_dset_present_mask(const SiftScopeCubeAcc *a);
extern uint16 sift_opt_group_present_mask(const SiftScopeCubeAcc *a);

extern void sift_opt_put_one_dset(StringInfo out, const SiftScopeCubeAcc *a, uint32 d);
extern bool sift_opt_get_one_dset(WireCur *c, SiftScopeCubeAcc *a, uint32 d, bool signed64);
extern void sift_opt_get_extrema(WireCur *c, int64 *mn, int64 *mx, bool float_bits);
extern SiftScopeDim *sift_opt_get_dim_head(WireCur *c, SiftScopeCubeAcc *a, uint32 i);
extern void sift_opt_get_dim_meas_tail(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m, bool wire_dim_bins, bool float_bits, uint8 ext_mode);

extern void sift_opt_put_dset_frame(StringInfo out, const SiftScopeCubeAcc *a, uint8 present_mask);
extern bool sift_opt_get_dset_frame(const char *p, uint32 len, SiftScopeCubeAcc *a, uint8 expect_mask, uint8 want_mask);

extern void sift_opt_put_dim_sparse(StringInfo out, const SiftScopeCubeAcc *a, uint32 i, uint32 wire_bin_meas, bool float_bits, uint8 ext_mode);
extern void sift_opt_get_dim_sparse(WireCur *c, SiftScopeCubeAcc *a, uint32 i, bool wire_dim_bins, bool float_bits, uint8 ext_mode);

extern void sift_opt_put_group_frame(StringInfo out, const SiftScopeCubeAcc *a, uint16 present_mask, uint32 wire_bin_meas, uint8 ext_mode);
extern bool sift_opt_get_group_frame(const char *p, uint32 len, SiftScopeCubeAcc *a,
									 uint16 expect_mask, uint16 want_mask, bool want_dim_bins, uint8 ext_mode);

#define SIFT_EXT_TOP2_MIN_ROWS	128U
#define SIFT_EXT_TOP2_KEY_ROWS	4096U
static inline uint32
sift_ext_top2_key_min(uint64 row_count)
{
	return row_count >= SIFT_EXT_TOP2_KEY_ROWS ? SIFT_EXT_TOP2_MIN_ROWS : 0U;
}
extern void sift_scube_write_opt(StringInfo out, const SiftScopeCubeAcc *a, SiftOptWriters *opt);
extern void sift_scube_write_ex(StringInfo out, const SiftScopeCubeAcc *a, SiftOptWriters *opt, uint32 top2_min_rows);
extern bool sift_scube_read_ext(const SiftScopeMeta *m, const SiftScopeSection *s, uint64 off, uint32 len,
								SiftScopeNeedMask need, SiftScopeCubeAcc *a);
extern void sift_opt_rebind_cube(StringInfo out, const SiftScopeMeta *src, const SiftScopeSection *sec,
								 uint64 off, uint32 len, SiftOptWriters *dst_opt);
extern uint32 sift_opt_rebind_months(const SiftScopeMeta *src, const SiftScopeSection *sec, uint64 dir_abs, uint32 nmonths,
									 uint64 cbase, uint64 orig_all_abs, uint32 orig_all_len,
									 uint32 new_all_rel, uint32 new_all_len, SiftOptWriters *opt, StringInfo blk);

#endif							/* SIFT_COL_CUBE_OPT_STREAM_H */
