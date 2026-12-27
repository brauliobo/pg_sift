#ifndef SIFT_COL_F2_TIER_FFI_H
#define SIFT_COL_F2_TIER_FFI_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "access/tableam.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/cube/int.h"
#include "col/f2/part/ffi.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "common/hashfn.h"
#include "core/store/ops.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "col/hll.h"
#include "col/ffi.h"
#define SLOT_BATCH_MAX_GRANS 64
#define SLOT_BATCH_MAX_BYTES (128U << 10)
typedef struct SiftF2ScopeCfg
{
	int			ord;
	RelFileLocator summary;
	Relation	owner;
	const SiftScopeSpec *spec;
	struct SiftF2Mem *mem;		/* the codes of a text, varchar or uuid member, NULL for an integer member */
	int			member_leaf;
	int			time_leaf;
	int64		time_unit;
	int			topk;
	List	   *dims;
	List	   *measure_options;
	const SiftPreaggDecl *buckets;
	List	   *predicate;
	bool		explicit_dims;
	bool		explicit_measures;
	bool		explicit_rings;
	bool		store_l0;
	SiftScopeShape shape;
	int			nrings;			/* the rings of the summary: 0 without a time leaf, 1 the time leaf, up to SIFT_SCOPE_TOPK_RINGS_CAP with the order leaves below */
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			meas_leaf[SIFT_SCOPE_MEAS_CAP];
	SiftMeasMask path_meas;
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeListMeasures *list_meas;
	SiftMeasMask list_slot_mask;
	int			dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	int			dim_leaf[SIFT_SCOPE_DIMS_CAP];
	SiftScopeDimDesc dim_desc[SIFT_SCOPE_DIMS_CAP];
	bool		report_progress;
	const struct SiftF2ScopeRun *run;	/* how an index build runs the build of the summary (NULL: alone, as a refresh does) */
} SiftF2ScopeCfg;
typedef struct SiftF2ScopeRun SiftF2ScopeRun;
typedef struct SiftF2ScopeSlot SiftF2ScopeSlot;
typedef struct SiftGenMap
{
	uint64	   *gen;
	uint32	   *val;
	uint32		mask;
} SiftGenMap;
typedef enum SiftF2sView
{
	SIFT_F2S_VIEW_NEW = 0,
	SIFT_F2S_VIEW_OLD,
	SIFT_F2S_VIEW_TAKEN
} SiftF2sView;
typedef struct SiftF2sViewArg
{
	struct SiftF2ScopeParts *p;
	SiftF2sView view;
} SiftF2sViewArg;
typedef struct SiftF2ScopeExcl
{
	int			slot;			/* -1: none */
	uint32		g;
	bool		for_summary;
	SiftF2sView view;
	uint32		n;
	uint16	   *rows;
} SiftF2ScopeExcl;
#define SIFT_F2S_EXCL_SLOTS 16
typedef struct SiftF2ScopeSpanMask
{
	SiftScopeSpan span;
	SiftScopeReadMask mask;		/* want NULL: not read */
} SiftF2ScopeSpanMask;
typedef struct SiftF2ScopeParts
{
	struct SiftScopePredicate *predicate;
	Relation	rel;
	SiftF2Store *store;
	const SiftF2ScopeCfg *sc;
	SiftF2ScopeSlot	   *s;
	int			n;
	int			nadd;			/* the parts the summary does not name, after the n it does (f2_scope_over.c) */
	int			cap;
	bool		any_dirty;
	bool		bridged;
	uint32		bridge_rows;
	MemoryContext gcx;
	MemoryContext xcx;
	MemoryContext scx;		/* the strides of the granule asked for last: the caller reads them while it decodes the rows of others, which reset gcx */
	MemoryContext dcx;		/* the dead rows of the granules asked for, kept for the keys that follow */
	SiftScopeRows **dead_rows;
	MemoryContext dcx2;		/* the member and time of the granule the stride scans decoded last: the strides of a granule are scanned one after the other */
	SiftScopeRows dec_rows;
	int			dec_slot;
	uint32		dec_g;
	SiftGenMap	gen_map;		/* part_gen -> slot of the first gen_map_n slots */
	int			gen_map_n;
	Snapshot	snap;
	Relation	heap;
	SiftKeyMap *km;				/* the map of the codes of the scope key the statement reads by, NULL for an integer key */
	SiftScopePairMap *pm;
	SiftScopePairMap *pm_object;
	const int64 *pair_unknown;
	uint32		npair_unknown;
	const int64 *pair_changed;
	uint32		npair_changed;
	const SiftScopeMeta *meta;		/* the summary of a live read: its stamps say which pairs the object was built from */
	const struct SiftScopeAbsorbed *absorbed;	/* the deleted rows the summary read or written leaves out, NULL: none */
	const struct SiftScopeAbsorbed *absorbed_old;	/* a refresh: those the summary it replaces leaves out */
	SiftF2sView view;
	SiftF2sViewArg views[SIFT_F2S_VIEW_TAKEN + 1];	/* the source args sift_f2s_view_source hands out */
	const struct SiftScopeDimPlan *dim_plan;	/* build-time canonical dictionary for SIFT_SDIM_DICT / ARR_FLAGS */
	const int64 *fkeys;			/* the keys the read asks for (ascending, distinct; none: every key): a row of the overlay whose member owns none of them is not kept, unless the rows are kept for other statements */
	uint32		nfkeys;
	const int64 *changed;		/* the members whose pairs changed since the summary for the keys of the read, ascending (the edits pm holds) */
	uint32		nchanged;
	SiftScopeDirty *key_edits;
	uint32		nkey_edits;
	uint64		membership_epoch;
	uint64		pair_gen;		/* the generation of the object whose pairs are the current ones: the map is the backend's (f2_scope_pairs.c); 0: read it from the pair relation */
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	bool		cube_live;
	MemoryContext last_cx;
	uint32		last_gidx;
	bool		has_last_gidx;
	SiftF2sView last_view;
	SiftScopeRows last_rows;
	MemoryContext mem_cx;
	uint32		mem_gidx;
	bool		has_mem_gidx;
	uint32		mem_n;
	const int64 *mem_vals;
	const uint8 *mem_nulls;
	MemoryContext batch_cx;
	int			batch_slot;
	uint32		batch_g0;
	uint32		batch_g1;
	char	   *batch_headers;
	struct SiftMemTracker *batch_mem;
	const SiftScopeBuild *build;
	bool		meta_dual_excl;
	bool		meta_excl_covered;
	bool		need_summary_excl;
	SiftMeasMask path_meas;
	SiftMeasMask map_meas;
	struct MapDispatch *map_strings;
	struct SiftF2ScopeSiblingPreagg *sibling_preagg;
	SiftMeasMask list_meas;
	bool		need_complete_maps;
	SiftScopeNeedMask need;
	SiftScopeSpan added_span;
	SiftF2ScopeSpanMask keys_mask[2];	/* the read masks of the keys and the changed members, by span (sift_f2s_keys_mask) */
	uint32		keys_mask_next;
	int			excl_leaf;		/* a query for the rows whose leaf is NULL: the leaf whose non-NULL rows leave the cubes; -1 for none */
	SiftF2ScopeExcl xcache[SIFT_F2S_EXCL_SLOTS];
	uint16	   *xscratch;		/* the dead and the non-NULL rows of a granule while the rows that leave are made: 3 * SIFT_GRANULE_ROWS */
	SiftXidCache xc;
	struct SiftF2ScopeRowSet *added;	/* the rows of the parts and slabs the summary does not hold, as the snapshot sees them (f2_scope_over.c) */
	struct SiftF2ScopeRowSet *gone;		/* the rows of the parts it holds that the snapshot does not see, read when the first key asks for them */
	MemoryContext gone_cx;				/* holds gone: a wider span reads it again */
	SiftScopeSpan gone_span;			/* the span the next read of gone is for */
	SiftScopeSpan gone_loaded;			/* the span gone was read for, once gone_read */
	bool		gone_many;				/* they are more than a read is worth */
	MemoryContext cd_cx;
	SiftF2ScopeSlot *cd_slot;
	struct SiftColDeltaPartMap *cd;
	bool		live_overlay;
	bool		skipped_missing;
	bool	   *read_slab;
	bool		has_replacements;
	bool	   *patched_leaves;
	struct SiftScopeAbsorbed *moved;	/* the rows whose column deltas a refresh counts anew: the taken view reads them too */
	const SiftPartTailView *tails;
	SiftManifestRead mr;				/* the partitions the slots belong to, as the statement read them */
	SiftGenMap	part_id_map;			/* part_id + 1 -> index in mr.entries / tails */
	const SiftPendDelIndex **px_part;	/* the pending deletes of each partition of mr that the snapshot sees, built when first asked for (sift_f2s_slot_px) */
	bool	   *px_built;
	bool		gone_read;
	bool		live_sig_ready;
	uint64		live_dv_sig;
	bool		live_all_settled;
	FullTransactionId live_settled_after;
	bool		lazy_v3;
	const SiftScopeMeta *lazy_old;
	bool	   *lazy_loaded;
	int		   *slot_order;
	uint64		lazy_extra_rows;
} SiftF2ScopeParts;
typedef struct SiftF2CachedSlabRef SiftF2CachedSlabRef;
struct SiftF2ScopeRowSet
{
	uint32		n;
	uint32		cap;
	int64	   *member;
	int64	   *time;
	uint8	   *time_null;
	bool		want_rings;
	int64	   *ring[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint8	   *ring_null[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	uint64	   *tid;
	int64	   *dim[SIFT_SCOPE_DIMS_CAP];
	int64	   *meas[SIFT_SCOPE_MEAS_CAP];
	uint8	   *meas_null[SIFT_SCOPE_MEAS_CAP];
	SiftScopeRows rows;
	uint32		nruns;
	uint32	   *run_first;		/* the rows are ordered by member: run j is rows run_first[j] .. run_first[j + 1] - 1, those of one member */
	uint32		nkeys;			/* the keys of the pairs of the object that the runs hold, ascending (key_val), each with the runs of the members that hold it: key_run[key_off[k] .. key_off[k + 1] - 1] */
	int64	   *key_val;
	uint32	   *key_off;
	uint32	   *key_run;
	SiftScopeShape shape;		/* the rows are kept for other statements: nothing here points into the one that read them */
	const SiftF2ScopeCfg *sc;
	SiftScopeNeedMask need;
	uint32	   *src;			/* where the cells of the row are: SIFT_F2S_SRC_PART | slot, SIFT_F2S_SRC_CACHED_SLAB | cslab idx, else index in bufs */
	uint32	   *g;
	uint32	   *row;
	struct SiftRowBuf **bufs;	/* the slabs the rows were read from, kept for the cells of the rows (the context of the rows) */
	uint32		nbufs;
	SiftF2CachedSlabRef *cslabs;
	uint32		ncslabs;
	int			cur_slot;		/* while the rows of a granule are added: its slot and its index in the part */
	uint32		cur_g;
	SiftF2ScopeParts *only_keys;	/* a statement's own rows: only those whose member owns one of the keys it asks for (p->fkeys) are kept */
};
static inline bool
sift_f2s_is_table(const SiftF2Store *store)
{
	return store->host->host_kind == SIFT_F2_HOST_TABLE;
}
#define sift_scope_validate_dims ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[186])
#define sift_scope_validate_measures ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[187])
#define sift_scope_validate_ring_cols ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[188])
extern bool sift_f2s_cfg_options(Relation base, const SiftF2Store *store, int ord, const SiftScopeOptions *options, SiftF2ScopeCfg *cfg, bool missing_ok);
extern void sift_f2s_storage_cfg(const SiftScopeStorage *storage, const SiftF2Store *store, int ord, SiftF2ScopeCfg *cfg);
extern Bitmapset *sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
#define sift_f2s_int_type ((bool (*)(Oid type)) sift_vtbl_f2_scope_host_pg[50])
struct SiftColDeltaGranMap;
enum { SIFT_F2S_NEED_MEMBER = 1, SIFT_F2S_NEED_TIME = 2, SIFT_F2S_NEED_DIMS = 4, SIFT_F2S_NEED_MEAS = 8, SIFT_F2S_NEED_ALL = 15 };
extern uint32 *sift_f2s_key_runs(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 key, uint32 *n);
extern Snapshot sift_f2s_fresh_snapshot(void);
extern SiftScopeReadiness sift_f2s_readiness(Relation rel, Snapshot snap);
extern SiftScopeReadiness sift_f2s_derived_readiness(Relation base, Relation summary, Snapshot snap);
extern SiftScopeReadiness sift_f2_track_readiness(Relation index, Relation heap, Snapshot snap);
typedef struct SiftF2sSink
{
	SiftScopeShape shape;
	const double (*bin_cut)[2];
	SiftScopeCubeAcc *one;
	SiftScopeCubeAcc **day;
	int32		d_lo;
	uint32		nd;
} SiftF2sSink;
extern void sift_f2s_rowset_member_sink(const struct SiftF2ScopeRowSet *a, int64 member, SiftScopeSpan span, SiftF2sSink *k);
extern uint64 sift_f2s_overlay_rows(uint64 object_rows);
typedef struct SiftScopeMultiKeyList
{
	int64	   *keys;
	uint32	   *offs;
	uint32	   *cnts;
	uint32		nmulti;
	uint32		nkeys;
	uint32		cap_keys;
} SiftScopeMultiKeyList;
typedef struct SiftScopePck2Cursor
{
	const SiftScopeSection *s;
	SiftPairCkptV2Hdr h;
	bool		valid;
	uint64		bidx;
	SiftPairBlockV2 blk;
	bool		has_next_first;
	int64		next_first;
	const char *raw;
	char	   *owned;
	const char *cur_p;
	const char *cur_end;
	bool		cur_bad;
	uint16		mem_idx;
	int64		cur_mem;
	uint64		cur_nd;
	bool		peek_valid;
	bool		have_last;
	int64		last_mem;
	const char *last_val_p;
	uint64		last_nd;
	bool		have_prev_query;
	int64		prev_query_mem;
} SiftScopePck2Cursor;
extern bool sift_f2s_list_value_leaf(const SiftF2Store *store, int leaf);
extern bool sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
struct SiftScopeCursor;
struct SiftBuildSharedCodecs;
typedef struct MapDispatch
{
	SiftMeasMask bucket[2 * SIFT_SCOPE_MEAS_CAP];
} MapDispatch;
typedef struct SiftMapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} SiftMapProjection;
struct SiftPreaggPart;
typedef struct SiftScopeDimPlan SiftScopeDimPlan;
struct FileSet;
struct SiftScopeCursor;
struct SiftBuildSharedCodecs;
#define sift_f2s_dims_of ((void (*)(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta)) sift_vtbl_f2_scope_host_pg[48])
static inline void
sift_scope_spill_init_blk(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name, uint32 blk, uint32 nslots)
{
	*s = (SiftScopeSpill) {.file = file, .mcxt = mcxt, .name = name, .blk = blk, .nslots = Min(nslots, SIFT_SCOPE_SPILL_SLOTS)};
}
static inline void
sift_scope_spill_position(SiftScopeSpill *s, BufFile *file, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);
	if (BufFileSeekBlock(file, blk) != 0 || (rem != 0 && BufFileSeek(file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in %s file: %m", s->name)));
}
static inline uint64
spill_file_offset(const SiftScopeSpill *s, uint64 off)
{
	return off - Min(off, s->prefix_cap);
}
static inline void
sift_scope_spill_seek(SiftScopeSpill *s, uint64 off)
{
	sift_scope_spill_position(s, s->file, spill_file_offset(s, off));
}
static inline void
sift_scope_spill_index(SiftScopeSpill *s, uint32 bytes, uint8 lz4)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_index_visits, count));
	const uint32 n = s->nblks;
	const uint64 end = s->disk_len + bytes;
	if (n == UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("%s has too many blocks", s->name),
							errhint("Use fewer scope keys or partitions per summary build.")));
	if (n < SIFT_SCOPE_SPILL_PAGE)
	{
		s->blk_off[n + 1] = end;
		s->blk_lz4[n] = lz4;
		s->count++;
	}
	else
	{
		if (n == SIFT_SCOPE_SPILL_PAGE)
		{
			s->offsets = BufFileCreateTemp(false);
			s->flags = BufFileCreateTemp(false);
			BufFileWrite(s->offsets, s->blk_off, sizeof(s->blk_off));
			BufFileWrite(s->flags, s->blk_lz4, sizeof(s->blk_lz4));
		}
		if (s->dir_seek)
		{
			sift_scope_spill_position(s, s->offsets, sizeof(uint64) * ((uint64) n + 1));
			sift_scope_spill_position(s, s->flags, n);
			s->dir_seek = false;
		}
		BufFileWrite(s->offsets, &end, sizeof(end));
		BufFileWrite(s->flags, &lz4, 1);
	}
	s->disk_len = end;
	s->nblks++;
}
static inline uint32
sift_scope_spill_window(SiftScopeSpill *s, uint32 blk)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_window_visits, count));
	if (blk - s->first >= s->count)
	{
		const uint32 first = blk - blk % SIFT_SCOPE_SPILL_PAGE;
		const uint32 count = Min(SIFT_SCOPE_SPILL_PAGE, s->nblks - first);
		const uint32 keep = s->count && first == s->first + s->count;
		const bool local = s->offsets != NULL;
		const uint64 base = local ? 0 : s->disk_len;
		const uint64 flags = local ? 0 : base + ((uint64) s->nblks + 1) * sizeof(uint64);
		BufFile    *off_file = local ? s->offsets : s->file;
		BufFile    *flag_file = local ? s->flags : s->file;
		if (keep)
			s->blk_off[0] = s->blk_off[s->count];
		sift_scope_spill_position(s, off_file, base + (uint64) (first + keep) * sizeof(uint64));
		BufFileReadExact(off_file, s->blk_off + keep, (count + 1 - keep) * sizeof(uint64));
		sift_scope_spill_position(s, flag_file, flags + first);
		BufFileReadExact(flag_file, s->blk_lz4, count);
		s->dir_seek = local;
		s->first = first;
		s->count = count;
		s->refills++;
	}
	return blk - s->first;
}
static inline void
spill_write(SiftScopeSpill *s, const char *src, uint32 bytes)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_write_visits, count));
	if (s->need_seek)
	{
		sift_scope_spill_seek(s, s->disk_len);
		s->need_seek = false;
	}
	if (s->owns_prefix && s->disk_len + bytes > s->prefix_cap)
	{
		BufFileWrite(s->file, s->prefix, s->disk_len);
		pfree(s->prefix);
		s->prefix = NULL;
		s->prefix_cap = 0;
		s->owns_prefix = false;
	}
	if (s->disk_len < s->prefix_cap)
	{
		const uint32 take = Min(bytes, s->prefix_cap - s->disk_len);
		memcpy(s->prefix + s->disk_len, src, take);
		src += take;
		bytes -= take;
	}
	if (bytes != 0)
		BufFileWrite(s->file, src, bytes);
}
static inline int
sift_scope_spill_codec(void)
{
	return sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
}
static inline void
sift_scope_spill_flush(SiftScopeSpill *s)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_flush_visits, count));
	MemoryContext old;
	char	   *packed = NULL;
	const char *src = s->wbuf;
	uint32		bytes = s->wlen;
	bool		lz4 = false;
	const int	codec = sift_scope_spill_codec();
	if (bytes == 0)
		return;
	old = MemoryContextSwitchTo(s->mcxt);
	if (sift_colz_available(codec))
	{
		const Size cap = sift_colz_bound(codec, s->wlen);
		packed = palloc(cap);
		const int	level = codec != SIFT_CC_ALG_ZSTD ? 1 : (s->wlen <= BLCKSZ ? 1 : 9);
		const Size	clen = sift_colz_compress(codec, level, src, s->wlen, packed, cap);
		if (clen > 0 && clen < bytes)
		{
			src = packed;
			bytes = (uint32) clen;
			lz4 = true;
		}
	}
	spill_write(s, src, bytes);
	if (packed != NULL)
		pfree(packed);
	sift_scope_spill_index(s, bytes, lz4);
	s->wlen = 0;
	MemoryContextSwitchTo(old);
}
static inline void
sift_scope_spill_append(SiftScopeSpill *s, const char *src, uint64 len)
{
	if (s->wbuf == NULL)
		s->wbuf = MemoryContextAlloc(s->mcxt, s->blk);
	s->raw_len += len;
	while (len > 0)
	{
		uint32 take = (uint32) Min((uint64) (s->blk - s->wlen), len);
		memcpy(s->wbuf + s->wlen, src, take);
		s->wlen += take;
		src += take;
		len -= take;
		if (s->wlen == s->blk)
		{
			sift_scope_spill_flush(s);
			CHECK_FOR_INTERRUPTS();
		}
	}
}
static inline void
spill_read_encoded(SiftScopeSpill *s, uint64 off, char *dst, Size len)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, spill_read_encoded_visits, count));
	if (off < s->prefix_cap)
	{
		const Size take = Min(len, s->prefix_cap - off);
		memcpy(dst, s->prefix + off, take);
		dst += take;
		len -= take;
	}
	if (len != 0)
		BufFileReadExact(s->file, dst, len);
}
static inline uint32
spill_encoded_size(SiftScopeSpill *s, uint32 i, uint32 blk, uint32 raw)
{
	const uint64 span = s->blk_off[i + 1] - s->blk_off[i];
	const bool lz4 = s->blk_lz4[i] != 0;
	if (lz4 ? span == 0 || span >= raw : span != raw)
		SIFT_DAMAGE_OTHER_DATA(errmsg("%s: block %u spans %llu bytes for %u", s->name, blk, (unsigned long long) span, raw),
						errhint("Retry the scope build and check temporary storage."));
	return (uint32) span;
}
static inline void
sift_scope_spill_read_block(SiftScopeSpill *s, uint32 blk, uint32 raw, char *dst, char **compressed, Size *capacity)
{
	const uint32 i = sift_scope_spill_window(s, blk);
	const uint32 span = spill_encoded_size(s, i, blk, raw);
	sift_phase_visit(sift_resource_id(scope_spill_encode, scope_spill_read_block_visits, count));
	if (s->blk_lz4[i])
	{
		if (span > *capacity)
		{
			*compressed = *compressed == NULL ? palloc((Size) span) : repalloc(*compressed, (Size) span);
			*capacity = (Size) span;
		}
		spill_read_encoded(s, s->blk_off[i], *compressed, (Size) span);
		SIFT_INVARIANT(sift_colz_decompress(sift_scope_spill_codec(), *compressed, (Size) span, dst, raw),
					   "%s: damaged compressed spill block", s->name);
	}
	else
		spill_read_encoded(s, s->blk_off[i], dst, raw);
}
static inline const char *
sift_scope_spill_fetch(SiftScopeSpill *s, uint32 blk, uint32 raw)
{
	uint32 victim = 0;
	uint32 nslots = Min(s->nblks, s->nslots);
	char *compressed = NULL;
	Size capacity = 0;
	for (uint32 i = 0; i < nslots; i++)
	{
		if (s->rlru[i] != 0 && s->rblk[i] == blk)
		{
			s->rlru[i] = ++s->lru_clock;
			return s->rbuf[i];
		}
		if (s->rlru[i] == 0 || (s->rlru[victim] != 0 && s->rlru[i] < s->rlru[victim]))
			victim = i;
	}
	if (s->rbuf[victim] == NULL)
		s->rbuf[victim] = MemoryContextAlloc(s->mcxt, s->blk);
	const uint32 i = sift_scope_spill_window(s, blk);
	sift_scope_spill_seek(s, s->blk_off[i]);
	s->need_seek = true;
	sift_scope_spill_read_block(s, blk, raw, s->rbuf[victim], &compressed, &capacity);
	if (compressed != NULL)
		pfree(compressed);
	s->rblk[victim] = blk;
	s->rlru[victim] = ++s->lru_clock;
	s->blks_decompressed++;
	s->bytes_decompressed += raw;
	return s->rbuf[victim];
}
static inline void
sift_scope_spill_read(SiftScopeSpill *s, uint64 off, uint64 len, char *dst)
{
	while (len > 0)
	{
		uint32 blk = (uint32) (off / s->blk);
		uint32 boff = (uint32) (off % s->blk);
		uint32 raw = (uint32) Min((uint64) s->blk, s->raw_len - (uint64) blk * s->blk);
		uint32 take = (uint32) Min((uint64) (raw - boff), len);
		const char *block = blk == s->nblks ? s->wbuf : sift_scope_spill_fetch(s, blk, raw);
		memcpy(dst, block + boff, take);
		off += take;
		dst += take;
		len -= take;
	}
}
static inline void
sift_scope_spill_seal(SiftScopeSpill *s)
{
	sift_scope_spill_flush(s);
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	s->wbuf = NULL;
}
static inline void
sift_scope_spill_free(SiftScopeSpill *s)
{
	if (s->wbuf != NULL)
		pfree(s->wbuf);
	if (s->owns_prefix)
		pfree(s->prefix);
	sift_buffile_close(&s->offsets);
	sift_buffile_close(&s->flags);
	for (uint32 i = 0; i < SIFT_SCOPE_SPILL_SLOTS; i++)
		if (s->rbuf[i] != NULL)
			pfree(s->rbuf[i]);
	*s = (SiftScopeSpill) {0};
}
#include "core/host.h"
#include "core/f2/meta.h"
#include "core/f2/meta.h"
#include <errno.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
typedef enum SiftTierStatus
{
	SIFT_TIER_OK = 0,
	SIFT_TIER_E_ARG,			/* a name, size or option the call does not accept */
	SIFT_TIER_E_URI,			/* a location this build cannot use */
	SIFT_TIER_E_NO_CURL,		/* s3:// or r2:// without libcurl.so.4 on the host */
	SIFT_TIER_E_NO_CRED,		/* s3:// or r2:// without credentials in the environment */
	SIFT_TIER_E_IO,				/* the store failed (local I/O error, HTTP status, transfer) */
	SIFT_TIER_E_NOT_FOUND,
	SIFT_TIER_E_CORRUPT,		/* the object or a cached range does not hold what its checksum says */
	SIFT_TIER_E_MISMATCH,		/* the object is not the one the directory names */
	SIFT_TIER_E_TOO_LARGE
} SiftTierStatus;
typedef struct SiftTierErr
{
	SiftTierStatus code;
	char		msg[224];
} SiftTierErr;
#define SIFT_SHA256_LEN		32
#define SIFT_TIER_SINGLE_PUT_MAX	(UINT64CONST(5) << 30)
typedef struct SiftRemotePartHeader
{
	uint32		magic;
	uint16		version;
	uint16		hdr_size;		/* sizeof(SiftRemotePartHeader) */
	uint32		flags;			/* 0 */
	uint32		header_len;
	uint64		part_gen;
	uint32		part_id;
	uint32		nranges;
	uint64		stream_len;
	uint64		footer_off;		/* where the range table starts */
	uint64		total_len;
	uint32		image_crc32c;
	uint32		hdr_crc32c;		/* of this header with the field zero */
} SiftRemotePartHeader;
StaticAssertDecl(sizeof(SiftRemotePartHeader) == 64, "SiftRemotePartHeader must be 64 bytes");
typedef struct SiftRemoteRange
{
	uint32		col;
	uint32		granule;
	uint64		off;
	uint32		len;
	uint32		crc32c;
} SiftRemoteRange;
StaticAssertDecl(sizeof(SiftRemoteRange) == 24, "SiftRemoteRange must be 24 bytes");
typedef struct SiftRemoteIdxEntry
{
	uint64		first_off;		/* stream offset of first range in child subtree */
	uint64		last_end;		/* stream end offset of last range in child subtree */
	uint64		blk_off;		/* object byte offset of child index block */
	uint32		blk_len;		/* byte length of child index block */
	uint32		blk_crc32c;		/* CRC32C of child index block */
} SiftRemoteIdxEntry;
StaticAssertDecl(sizeof(SiftRemoteIdxEntry) == 32, "SiftRemoteIdxEntry must be 32 bytes");
typedef struct SiftTierSrc
{
	uint64		len;
	void		(*read) (void *arg, uint64 off, uint64 n, void *dst);
	void	   *arg;
} SiftTierSrc;
#define sift_tier_ref_key ((int (*)(char *out, size_t cap, uint64 scope_id, const SiftTierPartRef *ref)) sift_vtbl_f2_storage_host[13])
#define SIFT_TIER_ETAG_LEN		64
typedef struct SiftTierObjInfo
{
	uint64		len;
	char		etag[SIFT_TIER_ETAG_LEN];
} SiftTierObjInfo;
typedef struct SiftTierBackend SiftTierBackend;
#define SIFT_TIER_FETCH_BATCH 8
typedef struct SiftTierRangeGet
{
	const char *key;
	uint64		off;
	uint64		len;
	void	   *dst;
} SiftTierRangeGet;
typedef struct SiftTierAsyncReq SiftTierAsyncReq;
typedef struct SiftTierAsyncDone
{
	void	   *ud;
	SiftTierStatus status;
	SiftTierErr err;
} SiftTierAsyncDone;
typedef struct SiftTierListing
{
	void	   *cursor;
	int			n;
	char		keys[128][160];
} SiftTierListing;
typedef struct SiftTierBackendOps
{
	SiftTierStatus (*put) (SiftTierBackend *be, const char *key, const SiftTierSrc *src, const char *sha256_hex, SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*head) (SiftTierBackend *be, const char *key, SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*get) (SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err);
	SiftTierStatus (*del) (SiftTierBackend *be, const char *key, SiftTierErr *err);
	SiftTierStatus (*list) (SiftTierBackend *be, const char *prefix, SiftTierListing *page, SiftTierErr *err);
	void		(*close) (SiftTierBackend *be);
	SiftTierStatus (*multipart) (SiftTierBackend *be, const char *key, const SiftTierSrc *src,
								 uint32 *crc, uint8 sha[SIFT_SHA256_LEN], SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*get_batch) (SiftTierBackend *be, const SiftTierRangeGet *gets, int n, SiftTierErr *err);
	SiftTierStatus (*async_submit) (SiftTierBackend *be, void *owner, const SiftTierRangeGet *get, void *ud, SiftTierAsyncReq **out, SiftTierErr *err);
	SiftTierStatus (*async_step) (SiftTierBackend *be, void *owner, int wait_ms, int *inflight, SiftTierErr *err);
	bool		(*async_pop) (SiftTierBackend *be, void *owner, SiftTierAsyncDone *done);
	void		(*async_cancel) (SiftTierBackend *be, SiftTierAsyncReq *req);
} SiftTierBackendOps;
struct SiftTierBackend
{
	const SiftTierBackendOps *ops;
	bool		is_local;		/* a directory of this host: an upload is read back whole to verify it, where a remote store checks the digest of the PUT itself */
};
typedef struct SiftTierCache SiftTierCache;
typedef struct SiftTierCacheStats
{
	uint64		hits;			/* chunks served from the directory */
	uint64		misses;			/* chunks fetched */
	uint64		fetches;		/* range requests the misses made (adjacent misses share one) */
	uint64		fetched_bytes;
	uint64		evictions;
	uint64		resident_bytes;
	uint64		resident_chunks;
	uint64		coalesced_batches;	/* async batched range GETs dispatched */
	uint64		shared_hits;	/* hits resolved directly from DSM shared FileCache index */
} SiftTierCacheStats;
typedef struct SiftTierReadReq
{
	uint64		off;
	uint64		len;
	void	   *dst;
} SiftTierReadReq;
#define sift_tier_cache_open_ext ((SiftTierCache *(*)(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, bool persistent, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[391])
#define sift_tier_cache_close ((void (*)(SiftTierCache *c)) sift_vtbl_f2_storage_host_pg[390])
#define sift_tier_cache_stats ((const SiftTierCacheStats *(*)(const SiftTierCache *c)) sift_vtbl_f2_storage_host_pg[395])
#define sift_tier_cache_prime ((SiftTierStatus (*)(SiftTierCache *c, SiftTierBackend *be, const char *const *keys, const SiftTierPartRef *refs, int n, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[392])
typedef struct SiftTierReadStage SiftTierReadStage;
#define sift_tier_cache_read_staged ((SiftTierStatus (*)(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, uint64 off, uint64 len, void *dst, SiftTierReadStage *stage, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[394])
#define sift_tier_cache_read_batch_staged ((SiftTierStatus (*)(SiftTierCache *c, SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, const SiftTierReadReq *reqs, int nreqs, SiftTierReadStage *stage, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[393])
#define sift_tier_check_object ((SiftTierStatus (*)(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[396])
typedef struct SiftTierVia
{
	SiftTierBackend *be;
	SiftTierCache *cache;
} SiftTierVia;
typedef struct SiftTierIdxLeafCache
{
	uint64		blk_off;
	uint32		nranges;
	SiftRemoteRange *ranges;
	uint64		used;
} SiftTierIdxLeafCache;
typedef struct SiftTierPrefetch SiftTierPrefetch;
typedef struct SiftTierRemote
{
	char		key[160];
	SiftTierPartRef ref;
	SiftRemotePartHeader hdr;
	uint8	   *image;
	SiftRemoteRange *ranges;		/* v1 or v2 inline (index_levels == 0) */
	uint64	   *verified_gen;		/* cache generation bound to each range when verified (0 = unverified) */
	uint16		index_levels;		/* v2: 0 = inline ranges, 1..3 = hierarchical index */
	uint32		root_nentries;
	SiftRemoteIdxEntry *root_entries;
	SiftTierIdxLeafCache leaf_cache[4];
	uint64		leaf_clock;
	SiftTierPrefetch *pf;			/* active scan's async prefetch pipeline, or NULL */
} SiftTierRemote;
#define sift_tier_remote_open ((SiftTierStatus (*)(const SiftTierVia *via, const char *key, const SiftTierPartRef *ref, SiftTierRemote **out, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[412])
#define sift_tier_remote_read ((SiftTierStatus (*)(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[413])
struct SiftByteRange;
#define sift_tier_remote_read_ranges ((SiftTierStatus (*)(const SiftTierVia *via, SiftTierRemote *r, const struct SiftByteRange *reqs, int nreqs, char *dst, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[414])
typedef struct SiftCurl SiftCurl;
typedef struct SiftCurlReq
{
	const char *method;			/* GET, PUT, HEAD or DELETE */
	const char *url;
	const char *const *headers;	/* "Name: value" */
	int			nheaders;
	const SiftTierSrc *upload;	/* the body of a PUT */
	bool		cleanup;		/* sent while an error unwinds: one short attempt that a pending interrupt does not stop */
	char	   *dst;			/* the body of a response goes here, at most dst_cap bytes of it ... */
	uint64		dst_cap;
	char	  **grow;			/* ... or into a palloc'd NUL ended string that grows (a listing) */
	uint64		grow_len;
	long		status;
	uint64		received;
	uint64		content_length;	/* UINT64_MAX when the response has none */
	bool		has_content_range;
	bool		bad_content_range;
	uint64		cr_start;
	uint64		cr_end;
	uint64		cr_total;		/* UINT64_MAX when '*' */
	char		etag[SIFT_TIER_ETAG_LEN];
} SiftCurlReq;
#define sift_curl_perform ((SiftTierStatus (*)(SiftCurl *c, SiftCurlReq *r, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[45])
typedef struct SiftTierRawRange SiftTierRawRange;
#define sift_tier_pf_open ((SiftTierPrefetch *(*)(const SiftTierVia *via, SiftTierRemote *r)) sift_vtbl_f2_storage_host_pg[405])
extern void sift_tier_pf_close(SiftTierPrefetch *pf);
extern void sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw);
extern void sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off);
struct SiftF2PartPin;
typedef struct SiftTierPolicy
{
	uint32		policy_id;
	char	   *uri;
	char	   *endpoint;		/* NULL: none */
	int64		move_after_us;
	uint32		cache_mb;
	uint64		scope_id;		/* the namespace of the objects of the relation: r<scope_id>/ */
	Oid			db_oid;			/* the database the objects belong to: a copy of it (CREATE DATABASE ... TEMPLATE) reads them and never writes or deletes one */
} SiftTierPolicy;
typedef struct SiftTtlPolicy
{
	char	   *col;
	int64		retention_us;
} SiftTtlPolicy;
#define sift_tier_policy_by_id ((void (*)(Relation rel, uint32 policy_id, SiftTierPolicy *out)) sift_vtbl_f2_storage_host_pg[406])
typedef struct SiftTierPolicyRow
{
	Oid			relid;
	char	   *uri;
	uint64		scope_id;
} SiftTierPolicyRow;
extern void sift_tier_define_gucs(void);
#define sift_tier_backend ((SiftTierBackend *(*)(const SiftTierPolicy *p)) sift_vtbl_f2_storage_host_pg[388])
#define sift_tier_cache ((SiftTierCache *(*)(const SiftTierPolicy *p)) sift_vtbl_f2_storage_host_pg[389])
#define sift_tier_raise ((void (*)(SiftTierStatus st, const SiftTierErr *err, const char *what)) sift_vtbl_f2_storage_host_pg[408])
extern void sift_tier_host_prime(Relation rel, const SiftPartDesc *const *parts, int n);
extern SiftTierPrefetch *sift_tier_host_pf_open(Relation rel, SiftTierRemote *remote);
#define sift_tier_refs ((const SiftTierPartRef *(*)(Relation rel, int *n)) sift_vtbl_f2_storage_host_pg[410])
#define sift_tier_ref_find ((bool (*)(Relation rel, uint64 part_gen, SiftTierPartRef *out)) sift_vtbl_f2_storage_host_pg[409])
#define sift_tier_refs_forget ((void (*)(const RelFileLocator *locator)) sift_vtbl_f2_storage_host_pg[411])
#define sift_tier_cutoff ((int64 (*)(const SiftF2Store *store, int slot, TimestampTz now, int64 span_us)) sift_vtbl_f2_storage_host_pg[398])
extern void sift_tier_check_remote(Relation rel);
#ifndef CURLINC_CURL_H
typedef void CURL;
typedef int CURLcode;
typedef int64 curl_off_t;
struct curl_slist;
#endif
#define SC_OK						0
#ifndef SIFT_S49_STANDALONE
#endif
typedef struct TierCacheCleanup
{
	MemoryContextCallback cb;
	SiftTierCache *cache;
} TierCacheCleanup;
struct SiftTierCache
{
	MemoryContext cx;
	TierCacheCleanup *cleanup;
	void	   *engine;
	char		dir[480];
	uint64		dir_hash;
	uint64		budget;
	uint32		chunk_bytes;
	uint32		nvme_active_seg;
	uint32		nvme_next_seg;
	bool		use_shm;
	bool		persistent;
	uint8		pad[2];
	SiftTierCacheStats st;
};
extern void sift_tier_phase_visit(int which);
#define sift_tier_quota_recalibrate ((void (*)(const SiftTierCache *c, uint64 bytes)) sift_vtbl_f2_storage_host_pg[407])
#endif /* SIFT_COL_F2_TIER_FFI_H */
