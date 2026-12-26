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

extern void sift_opt_writers_emit_v2(SiftOptWriters *w, SiftScopeWrite *out,
									 SiftScopeSecEntry *dir, uint32 *nsec);
extern bool sift_opt_dir_read_footer(const SiftScopeSection *opt_dir, uint32 expect_magic,
									 SiftScopeOptStreamFooter *ft);

extern bool sift_opt_stream_verify_v2(const SiftScopeSection *pay_sec, const SiftScopeSection *opt_dir,
									  uint32 expect_magic);
extern bool sift_opt_stream_verify_ranges(const SiftScopeSection *dir_sec, const SiftScopeOptStreamFooter *ft,
										  uint64 pay_end, uint64 *off_out);

#define SIFT_EXT_TOP2_MIN_ROWS	128U
#define SIFT_EXT_TOP2_KEY_ROWS	4096U

#endif							/* SIFT_COL_CUBE_OPT_STREAM_H */
