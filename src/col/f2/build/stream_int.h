/*
 * col/f2/build/stream_int.h - internal state and helpers shared across
 * stream_write.c, stream_aux.c, and stream_finish.c.
 */
#ifndef SIFT_F2_BUILD_STREAM_INT_H
#define SIFT_F2_BUILD_STREAM_INT_H

#include "col/f2/agg/colstat.h"
#include "col/f2/aux_budget.h"
#include "col/f2/build/stream_write.h"
#include "col/f2/kll/kll.h"
#include "col/f2/marks.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/v2.h"
#include "col/granule/part/range_zone.h"
#include "core/f2/bulk_io.h"
#include "core/f2/bulk_run.h"
#include "core/f2/extent.h"

#define SIFT_GRANULE_BYTES_MAX	((uint64) MaxAllocSize / 4)
#define STREAM_KEEP_BUF_BYTES	(UINT64CONST(8) << 20)
#define STREAM_PHDR(p)			((SiftPartHeaderData *) SiftPageGetData(p))

typedef struct SkipStreamCol
{
	uint16		col;
	uint8		kind;
	bool		is_explicit;
	uint16		param;
	SiftPartBuf data;
	uint32	   *plen;
	uint8	   *flags;
	uint32		gcap;
} SkipStreamCol;

typedef struct PointStreamCol
{
	uint16		col;
	uint8		key_kind;
	bool		dropped;
	uint64	   *hashes;
	uint32	   *refs;
	uint32		n;
	uint32		cap;
} PointStreamCol;

struct SiftPartStreamWriter
{
	SiftF2Build *bs;
	Relation	rel;
	const SiftF2Rel *f;
	uint32		part_id;
	uint64		part_gen;
	uint16		level;
	SiftCompressTier tier;
	Size		budget;
	const SiftBuildSharedCodecs *shared;

	MemoryContext cx;
	MemoryContext granule_cx;
	SiftRowBuf *gbuf;
	uint64		gbuf_str_bytes;
	SiftPartBuf granule_enc;
	SiftPartBuf *chunk_bodies;
	SiftChunkRef *chunk_refs;
	SiftColIn  *gcols;
	SiftPartBuf *dcodes;		/* per column: the shared dictionary codes of the granule's values */
	uint64	  **dict_seen;		/* per shared dictionary column: the codes the part holds, for the NDV of SEC_COL_STATS */
	SiftClusterGate cluster_gate;

	/* Streaming extent writer */
	SiftPartBuf stream_buf;
	bool		streaming_started;
	SiftExtent *extents;
	int			nextents;
	int			ext_cap;
	SiftExtent	cur_ext;
	uint32		cur_ext_blk;
	SiftBulkRun *bulk_run;
	SiftPartBulkWriter fallback_w;
	bool		fallback_open;
	uint64		stream_off;
	uint64		gdata_bytes;
	uint64		gdata_comp_bytes;
	uint64		pages_written;
	uint64		est_pages;
	uint32		extra_part_flags;
	BlockNumber extlist_blk;
	int			extlist_n;
	BlockNumber hdr_blk;

	/* Per-granule metadata */
	uint32		ngranules;
	uint32		gcap;
	uint64		total_rows;
	SiftGranuleDesc *dir;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;		/* SEC_TID_OFFSETS */
	SiftZone   *zones;
	SiftPartBuf range_zones;
	const Oid  *range_types;
	SiftPartBuf tstride;
	uint32	   *tstride_off;
	SiftPartBuf excs;
	SiftPartBuf vers;
	bool		unfrozen;
	FullTransactionId pmin;
	FullTransactionId pmax;
	uint64		tid_min;
	uint64		tid_max;

	/* Preagg, col_stats, key_marks, skip, point_dir, kll */
	bool		want_preagg;
	SiftPreaggBuild *pa;
	uint32		pa_cap;
	SiftColStatsBuilder *col_stats;
	SiftKeySpec km_spec;
	bool		has_km_spec;
	SiftKeyMarksBuilder *km_builder;
	bool		km_broken;
	bool		has_prev_km;
	SiftKeyVal	prev_km[SIFT_KEY_COLS_MAX];
	SiftPartBuf prev_km_buf;

	/* Skip streaming */
	bool		want_skip;
	bool		has_explicit_skip;
	uint64	   *skip_tab;
	uint32	   *skip_tab_gen;
	uint32		skip_gen;
	uint32	   *skip_tri_tab;
	uint32	   *skip_tris;
	SkipStreamCol *skip_streams;
	int			nskip_streams;
	int			skip_cap;
	int		   *skip_sidx;
	uint64		skip_filter_bytes;
	uint64		skip_explicit_bytes;

	/* Point dir streaming */
	bool		want_point;
	bool		point_inited;
	PointStreamCol pt_cols[SIFT_POINT_MAX_COLS];
	int			npt_cols;
	Size		pt_mem_used;
	Size		pt_mem_cap;

	/* KLL */
	SiftF2KllBuild *kll;
	SiftF2KllCols kll_cols;
	bool		has_kll;

	/* Adaptive codec plan per column + _tid at index ncols */
	SiftColCodecPlan *codec_plans;

	/* Key & time bounds */
	uint8		kmin[SIFT_BOUND_BYTES];
	uint8		kmax[SIFT_BOUND_BYTES];
	bool		has_kmin;
	int64		tmin[SIFT_MANIFEST_TIME_COLS];
	int64		tmax[SIFT_MANIFEST_TIME_COLS];
	uint32		time_flags;

	/* Pending deletes routed from stage slices */
	SiftPendDelRec *ended;
	int			nended;
	int			ended_cap;
};

#define SKIP_TAB_N				16384

/* stream_write.c -> stream_finish.c */
extern void sift_stream_flush_granule(SiftPartStreamWriter *w);

/* stream_finish.c */
extern void sift_stream_emit_page(SiftPartStreamWriter *w, const char *payload, uint32 used, bool finishing, uint64 remaining_pages);
extern void sift_stream_write_bytes(SiftPartStreamWriter *w, const void *data, uint64 len, bool finishing, uint64 tail_pages);
extern void sift_stream_pad8(SiftPartStreamWriter *w, bool finishing, uint64 tail_pages);
extern void sift_stream_ensure_gran_arrays(SiftPartStreamWriter *w, uint32 g);

/* stream_aux.c */
extern void sift_stream_zone_of_values(SiftZone *z, const SiftColIn *col, int nv);
extern void sift_stream_put_strides(SiftPartBuf *out, const SiftColIn *time, int cnt);
extern void sift_stream_km_add(SiftPartStreamWriter *w, const SiftColIn *gcols, int cnt);
extern void sift_stream_skip_add(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt);
extern bool sift_stream_skip_finish(SiftPartStreamWriter *w, const SiftAuxBudget *aux, SiftPartBuf *out);
extern void sift_stream_point_add(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt);
extern bool sift_stream_point_finish(SiftPartStreamWriter *w, uint64 part_bytes, StringInfo out);
extern void sift_stream_point_free(SiftPartStreamWriter *w);

#endif							/* SIFT_F2_BUILD_STREAM_INT_H */
