/*
 * col/granule/part/write_stream.c - streaming batch writer for a single format major 2 part.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/stringinfo.h"
#include "utils/memutils.h"

#include "col/fsst.h"
#include "col/granule/part/write_stream.h"
#include "col/granule/part/vers_codec.h"
#include "col/granule/int.h"
#include "col/granule/part/range_zone.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/kll/kll.h"
#include "col/f2/marks.h"
#include "col/f2/point_dir.h"
#include "col/f2/tid/hash.h"
#include "col/f2/uniq/bloom.h"
#include "col/f2/stats.h"
#include "col/skip/skip.h"
#include "core/limits.h"
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
#include "col/f2/meta.h"
#include "core/maint/sched.h"
#endif
#include "core/memtrack.h"
#include "table/f2/row/pack.h"

static bool
indexed_table(Relation rel, const SiftRows *rows)
{
	return rows->ncol_ids > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex;
}

static bool
source_granules_match(const SiftRows *rows, const int *start, int ng)
{
	sift_phase_visit(sift_resource_id(col_derived_lineage, source_granules_match_visits, count));
	int			g = 0;

	if (!rows->source_order)
		return false;
	for (int i = 0; i < rows->nsource_gens; i++)
	{
		const SiftGranuleSource *source = &rows->sources[i];

		for (uint32 j = 0; j < source->count; j++, g++)
			if (g >= ng || start[g + 1] - start[g] != source->rows[j])
				return false;
	}
	return g == ng;
}

static void
stream_grow(SiftPartRowsWriter *w, int need)
{
	int			ncap;

	if (need <= w->gcap)
		return;
	ncap = w->gcap == 0 ? 16 : w->gcap;
	while (ncap < need)
		ncap *= 2;
	sift_part_buf_reserve(&w->dir_buf, (uint64) ncap * sizeof(SiftGranuleDesc));
	sift_part_buf_reserve(&w->tix_buf, (uint64) ncap * sizeof(SiftTidIndexEntry));
	sift_part_buf_reserve(&w->tid_end_buf, (uint64) ncap * sizeof(uint32));
	sift_part_buf_reserve(&w->tstride_off_buf, ((uint64) ncap + 1) * sizeof(uint32));
	if (w->nc > 0)
		sift_part_buf_reserve(&w->zones_rm_buf, (uint64) ncap * w->nc * sizeof(SiftZone));
	w->dir = (SiftGranuleDesc *) w->dir_buf.data;
	w->tix = (SiftTidIndexEntry *) w->tix_buf.data;
	w->tid_end = (uint32 *) w->tid_end_buf.data;
	w->tstride_off = (uint32 *) w->tstride_off_buf.data;
	w->zones_rm = (SiftZone *) w->zones_rm_buf.data;
	memset(w->tix + w->gcap, 0, (Size) (ncap - w->gcap) * sizeof(SiftTidIndexEntry));
	if (w->nc > 0)
		memset(w->zones_rm + (Size) w->gcap * w->nc, 0, (Size) (ncap - w->gcap) * w->nc * sizeof(SiftZone));
	w->gcap = ncap;
}

static void
stream_init(SiftPartRowsWriter *w, const SiftRows *rows)
{
	MemoryContext old = MemoryContextSwitchTo(w->cx);

	w->nc = rows->ncols;
	w->col_tmpl = palloc0_array(SiftColIn, Max(w->nc, 1));
	for (int c = 0; c < w->nc; c++)
	{
		w->col_tmpl[c].kind = rows->cols[c].kind;
		w->col_tmpl[c].hint = rows->cols[c].hint;
		w->col_tmpl[c].key_leaf = rows->cols[c].key_leaf;
		w->col_tmpl[c].scale = rows->cols[c].scale;
		w->col_tmpl[c].group1 = rows->cols[c].group1;
		w->col_tmpl[c].astext = rows->cols[c].astext;
	}
	w->nsort = rows->nsort;
	for (int i = 0; i < rows->nsort; i++)
	{
		w->sort_cols[i] = rows->sort_cols[i];
		w->sort_flags[i] = rows->sort_flags[i];
	}
	memcpy(w->time_cols, rows->time_cols, sizeof(w->time_cols));
	w->time_col = rows->time_col;
	w->part_flags = rows->part_flags;
	w->bulk_tail = rows->bulk_tail;
	w->compress_alg = rows->compress_alg;
	if (rows->admission != NULL)
	{
		w->admission = *rows->admission;
		w->has_admission = true;
	}
	w->range_types = sift_range_zone_types(w->rel, rows);
	memset(w->kmin, 0xFF, sizeof(w->kmin));
	memset(w->kmax, 0, sizeof(w->kmax));
	w->sum = (SiftGranuleSummaryState) {
		.pmin = InvalidFullTransactionId,
		.pmax = InvalidFullTransactionId,
		.range_zones = &w->range_zones,
		.tstride = &w->tstride,
		.excs = &w->excs,
		.vers = &w->vers,
	};
	w->sum.col_stats = sift_col_stats_begin((uint16) w->nc);
	w->marks = sift_f2_key_marks_begin(rows->cols, w->sort_cols, w->sort_flags, w->nsort);
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
	if (w->marks != NULL && w->rel != NULL && w->single_memory == NULL && sift_meta_resolve_minor(w->rel) >= SIFT_F2_FMT_2_4)
		sift_f2_key_marks_enable_subgran(w->marks, (uint16) w->time_cols[0]);
	if (w->single_rows != NULL && w->rel != NULL && w->single_memory == NULL && sift_meta_resolve_minor(w->rel) >= SIFT_F2_FMT_2_4 && rows->nrows >= 64)
		w->sum.mstats = sift_mstats_begin((uint16) w->nc);
	if (w->rel != NULL && w->single_memory == NULL && sift_meta_resolve_minor(w->rel) >= SIFT_F2_FMT_2_4 && w->time_cols[0] > 0)
	{
		const int	tcol = w->time_cols[0] - 1;
		bool		is_usec = false;

		if (w->rel->rd_rel->relkind == RELKIND_INDEX)
			is_usec = sift_f2_rel(w->rel)->time_unit[0] == 1;
		else
			is_usec = sift_f2_store_open(w->rel)->schema->cols[tcol].type != SIFT_COLT_DATE;
		w->daymask = sift_daymask_begin((uint16) tcol, is_usec);
	}
	if (w->rel == NULL || sift_part_write_version(w->rel, 0) >= SIFT_PARTHDR_VERSION_2_3)
#endif
		w->sum.agg_totals = sift_part_agg_totals_begin(w->nc, rows->cols, 0);
	w->inited = true;
	MemoryContextSwitchTo(old);
}

SiftPartRowsWriter *
sift_part_rows_writer_open(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftCompressTier tier)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift part stream write");
	SiftPartRowsWriter *w = MemoryContextAllocZero(cx, sizeof(*w));

	w->rel = rel;
	w->part_id = part_id;
	w->part_gen = part_gen;
	w->level = level;
	w->tier = tier;
	w->cx = cx;
	w->granule_cx = sift_mem_allocset_create(cx, "sift part stream granule encode");
	return w;
}

void
sift_part_rows_writer_append(SiftPartRowsWriter *w, const SiftRows *rows)
{
	MemoryContext old;
	SiftColIn  *gcols;
	int			n = rows->nrows;

	if (n < 1)
		return;
	if (!w->inited)
		stream_init(w, rows);
	old = MemoryContextSwitchTo(w->cx);
	gcols = palloc_array(SiftColIn, Max(w->nc, 1));
	for (int from = 0; from < n;)
	{
		int			cnt = sift_rows_granule_len(rows, from);
		int			g = w->ng;
		SiftGranuleIn gi = {
			.nrows = cnt,
			.ncols = w->nc,
			.tid = rows->tid + from,
			.cols = gcols,
			.row_base = w->nrows,
			.compress_alg = w->compress_alg,
			.tier = w->tier,
			.dicts = (const SiftDictEnc *const *) w->dicts,
			.part_fsst = w->codecs != NULL ? (const SiftFsst *const *) w->codecs->fsst : NULL,
			.part_cdict = w->codecs != NULL ? w->codecs->cdict : NULL,
			.framed = rows->ncol_ids > 0 && SIFT_TIER_IS_COLD(w->tier),
			.framed_large = rows->ncol_ids == 0 && SIFT_TIER_IS_COLD(w->tier) &&
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
				w->rel != NULL && w->single_memory == NULL && sift_meta_resolve_minor(w->rel) >= SIFT_F2_FMT_2_4 && cnt >= SIFT_FRAME_ROWS * 2,
#else
				false,
#endif
		};
		uint64		gran_len;
		MemoryContext gold;

		CHECK_FOR_INTERRUPTS();
		stream_grow(w, g + 1);
		for (int c = 0; c < w->nc; c++)
		{
			SiftColIn	col = rows->cols[c];

			if (col.dcode == NULL && col.pdict == NULL && w->dicts != NULL && w->dicts[c] != NULL && w->dicts[c]->row_codes != NULL)
				col.dcode = w->dicts[c]->row_codes;
			gcols[c] = sift_colin_slice(&col, col.group1 > 0 ? (int) rows->cols[col.group1 - 1].eoff[from] : from);
			gcols[c].promo = w->promos != NULL && w->promos[c].kind != SIFT_PROMO_NONE ? &w->promos[c] : NULL;
		}
		sift_granule_xid_bounds(rows->xmin + from, cnt, &gi);
		gold = MemoryContextSwitchTo(w->granule_cx);
		sift_part_buf_reset(&w->granule);
		w->dir[g] = sift_granule_encode_buf(&w->granule, &gi);
		MemoryContextSwitchTo(gold);
		gran_len = w->granule.len;
		w->dir[g].data_off = w->gdata.len;
		sift_part_buf_append(&w->gdata, w->granule.data, gran_len);
		if (w->pa != NULL)
		{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
			sift_maint_stage(SIFT_PHASE_PREAGG, g, w->ng);
#endif
			w->dir[g].flags |= SIFT_GDESC_HAS_PREAGG |
				(sift_preagg_v2_add_granule(w->pa, g, gcols, cnt, (const SiftDictEnc *const *) w->dicts, gran_len) ? 0 : SIFT_GDESC_PREAGG_SKIP);
		}
		MemoryContextReset(w->granule_cx);
		w->granule = (SiftPartBuf) {0};
		if (w->dl != NULL)
		{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
			sift_maint_stage(SIFT_PHASE_LOOKUP, g, w->ng);
#endif
			sift_derived_list_add(w->dl, g, gcols, cnt, (const SiftDictEnc *const *) w->dicts, gran_len, NULL);
		}
		sift_f2_key_marks_add_granule(w->marks, gcols, cnt);
		if (w->daymask != NULL)
			sift_daymask_add_granule(w->daymask, &gcols[w->time_cols[0] - 1], cnt);
		sift_granule_summarize((uint32) g, cnt, w->nc, &gi, gcols, w->gdata.data + w->dir[g].data_off,
							   &w->dir[g], &w->tix[g], &w->tid_end[g],
							   w->zones_rm + (Size) g * w->nc, 1,
							   w->range_types, w->time_col, &w->tstride_off[g],
							   rows->xmin + from, rows->cmin + from,
							   (const SiftDictEnc *const *) w->dicts, &w->sum);
		w->ng++;
		w->nrows += cnt;
		from += cnt;
	}
	if (rows->keys == NULL)
	{
		memcpy(w->kmin, rows->key_lo, SIFT_BOUND_BYTES);
		memcpy(w->kmax, rows->key_hi, SIFT_BOUND_BYTES);
	}
	else
	{
		for (int r = 0; r < n; r++)
		{
			if (memcmp(rows->keys[r], w->kmin, SIFT_BOUND_BYTES) < 0)
				memcpy(w->kmin, rows->keys[r], SIFT_BOUND_BYTES);
			if (memcmp(rows->keys[r], w->kmax, SIFT_BOUND_BYTES) > 0)
				memcpy(w->kmax, rows->keys[r], SIFT_BOUND_BYTES);
		}
	}
	pfree(gcols);
	MemoryContextSwitchTo(old);
}

SiftPartDesc
sift_part_rows_writer_finish(SiftPartRowsWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->cx);
	const SiftRows *rows = w->single_rows;
	SiftPart  **memory = w->single_memory;
	StringInfoData schema;
	SiftZone   *zones;
	SiftSecInput secs[27];
	int			nsec = 0;
	SiftPartIn	in = {0};
	SiftPartDesc d;
	int64		tmin[SIFT_MANIFEST_TIME_COLS] = {0};
	int64		tmax[SIFT_MANIFEST_TIME_COLS] = {0};
	SiftAuxBudget aux;
	void	   *marks = NULL;
	void	   *statsec;
	char	   *tidhash = NULL;
	uint64		tidhash_len = 0;
	uint64		marks_len = 0;
	uint64		stats_len = 0;
	bool		stats_in;
	bool		has_tid_hash = false;
	bool		has_row_pack = false;
	SiftPartBuf skipsec = {0};
	StringInfoData pointsec;
	StringInfoData rpacksec;

	if (!w->inited || w->nrows < 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift: a part holds at least one row")));

	zones = MemoryContextAllocExtended(w->cx, sift_part_zones_bytes(w->nc, (uint32) w->ng), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	for (int g = 0; g < w->ng; g++)
		for (int c = 0; c < w->nc; c++)
			zones[(Size) c * w->ng + g] = w->zones_rm[(Size) g * w->nc + c];

	initStringInfo(&schema);
	sift_part_encode_schema(&schema, w->nc, rows != NULL ? rows->cols : w->col_tmpl, NULL,
							w->sort_cols, w->sort_flags, w->nsort,
							w->promos, w->npromo,
							rows != NULL ? rows->col_ids : NULL,
							rows != NULL ? rows->ncol_ids : 0,
							rows != NULL && rows->defaults_len > 0,
							rows != NULL ? rows->defaults_stamp : 0);
	sift_part_add_section(secs, &nsec, SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, schema.data, schema.len, false);
	if (rows != NULL && rows->defaults_len > 0)
		sift_part_add_section(secs, &nsec, SEC_SCHEMA_DEFAULTS, 0, rows->defaults, rows->defaults_len, false);
	sift_part_add_section(secs, &nsec, SEC_GRANULE_DIR, SIFT_SEC_FLAG_REQUIRED, w->dir, (uint64) w->ng * sizeof(SiftGranuleDesc), false);
	sift_part_add_section(secs, &nsec, SEC_GRANULES, SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC, w->gdata.data, w->gdata.len, false);
	if (w->dictsec.len > 0)
		sift_part_add_section(secs, &nsec, SEC_DICTS, SIFT_SEC_FLAG_REQUIRED, w->dictsec.data, w->dictsec.len, false);
	if (w->vers.len > 0)
	{
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
		const bool	allow_compact = w->rel != NULL ? sift_meta_resolve_minor(w->rel) >= SIFT_F2_FMT_2_4 : sift_format_version >= SIFT_F2_FMT_2_4;

		sift_vers_v2_maybe_compact(allow_compact, &w->vers, &in.fmt21_flags);
#endif
		sift_part_add_section(secs, &nsec, SEC_VERS, SIFT_SEC_FLAG_REQUIRED, w->vers.data, w->vers.len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_TID_INDEX, 0, w->tix, (uint64) w->ng * sizeof(SiftTidIndexEntry), false);
	sift_part_add_section(secs, &nsec, SEC_TID_OFFSETS, 0, w->tid_end, (uint64) w->ng * sizeof(uint32), false);
	if (rows != NULL && rows->nsource_gens > 0)
	{
		const int	nsources = rows->nsource_gens;
		uint64	   *gens = palloc_array(uint64, nsources);
		uint16		tag = source_granules_match(rows, w->gstart, w->ng) ? SEC_GRANULE_SOURCE_GENS : SEC_COMPACT_SOURCE_GENS;

		for (int i = 0; i < nsources; i++)
			gens[i] = rows->sources[i].gen;
		sift_part_add_section(secs, &nsec, tag, 0, gens, (uint64) nsources * sizeof(*gens), false);
	}
	if (rows != NULL && rows->compact_lineage != NULL && rows->compact_lineage_len > 0)
		sift_part_add_section(secs, &nsec, SEC_COMPACT_LINEAGE, 0, rows->compact_lineage, rows->compact_lineage_len, false);
	if (rows != NULL && rows->transform_event != NULL && rows->transform_event_len > 0)
		sift_part_add_section(secs, &nsec, SEC_TRANSFORM_EVENT, 0, rows->transform_event, rows->transform_event_len, false);
	if (rows != NULL && rows->granule_state != NULL && rows->granule_state_len > 0)
		sift_part_add_section(secs, &nsec, SEC_GRANULE_STATE, 0, rows->granule_state, rows->granule_state_len, false);
	if (w->pa != NULL)
	{
		uint64		pa_len;
		void	   *pa_sec = sift_preagg_v2_finish(w->pa, &pa_len);

		sift_part_add_section(secs, &nsec, SEC_PREAGG, 0, pa_sec, pa_len, false);
	}
	if (w->dl != NULL)
	{
		uint64		len;
		void	   *sec = sift_derived_list_finish(w->dl, w->ng, NULL, &len);

		if (sec)
			sift_part_add_section(secs, &nsec, SEC_DERIVED_LIST, 0, sec, len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_ZONES, 0, zones, (uint64) w->nc * w->ng * sizeof(SiftZone), false);
	if (w->sum.agg_totals != NULL)
	{
		uint64		aggtot_len = 0;
		void	   *aggtot = sift_part_agg_totals_finish(w->sum.agg_totals, (uint32) w->ng, &aggtot_len);

		if (aggtot != NULL)
			sift_part_add_section(secs, &nsec, SEC_AGG_TOTALS, 0, aggtot, aggtot_len, false);
	}
	if (w->range_zones.len > 0)
		sift_part_add_section(secs, &nsec, SEC_RANGE_ZONES, 0, w->range_zones.data, w->range_zones.len, false);
	if (w->time_col > 0)
		sift_part_add_tstride_section(secs, &nsec, (uint32) w->ng, w->tstride_off, &w->tstride);
	if (w->excs.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VARIANT_EXC, 0, w->excs.data, w->excs.len, false);

	sift_aux_begin(&aux, w->gdata.len + w->dictsec.len,
				   rows != NULL ? sift_part_compressible_bytes(rows, w->gdata.len + w->dictsec.len) : w->gdata.len,
				   sift_part_inline_sec_bytes(secs, nsec),
				   (uint32) w->nrows, (uint32) w->ng, (uint32) w->level);
	sift_f2_key_marks_cap_subgran(w->marks, w->sum.comp_bytes / 10);
	marks = sift_f2_key_marks_finish(w->marks, w->ng, &marks_len);
	w->marks = NULL;
	if (marks != NULL && !sift_aux_marks(&aux, sift_key_marks_aux_bytes(marks, marks_len)))
		marks = NULL;
	statsec = sift_f2_col_stats_finish(w->sum.col_stats, w->nc, (SiftDictEnc *const *) w->dicts, w->ng, &stats_len);
	stats_in = sift_aux_col_stats(&aux, stats_len);
	if (rows != NULL)
	{
		bool		explicit_skip = false;

		for (int c = 0; rows->skip_decl != NULL && c < w->nc; c++)
			explicit_skip |= rows->skip_decl[c] != 0;
		if ((SIFT_TIER_IS_COLD(w->tier) || (w->level > 0 && explicit_skip)) &&
			sift_skip_build(rows, w->gstart, w->ng, (const SiftDictEnc *const *) w->dicts, w->promos, &aux, &skipsec))
		{
			(void) sift_aux_charge(&aux, skipsec.len);
			sift_part_add_section(secs, &nsec, SEC_SKIP_INDEX, 0, skipsec.data, skipsec.len, false);
		}
		initStringInfo(&pointsec);
		if (w->level > 0 && sift_point_dir_build(rows, w->gstart, w->ng, w->gdata.len, &pointsec))
			sift_part_add_section(secs, &nsec, SEC_POINT, 0, pointsec.data, pointsec.len, false);
		initStringInfo(&rpacksec);
		has_row_pack = indexed_table(w->rel, rows) && w->level > 0 && rows->nrows >= SIFT_TID_HASH_MIN_ROWS && sift_row_pack_build(rows, w->gdata.len, &rpacksec);
		if (indexed_table(w->rel, rows))
			tidhash = sift_tid_hash_build(rows, w->level, w->gstart, w->ng, has_row_pack, &tidhash_len);
		has_tid_hash = tidhash != NULL;
		has_row_pack = has_row_pack && has_tid_hash;
		if (has_tid_hash)
			sift_part_add_section(secs, &nsec, SEC_TID_HASH, 0, tidhash, tidhash_len, false);
		if (has_row_pack)
			sift_part_add_section(secs, &nsec, SEC_ROW_PACK, 0, rpacksec.data, rpacksec.len, false);
		if (rows->kll != NULL && sift_aux_kll_explicit_k(&aux, UINT16_MAX) > 0)
		{
			SiftF2KllCols kcols = *rows->kll;
			SiftF2KllBuild *kll;
			int			nsec_before = nsec;

			for (int s = 0; s < kcols.n; s++)
				kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(&aux, kcols.k[s]));
			kll = sift_f2_kll_begin(w->cx, &kcols, rows->admission != NULL ? rows->tid[0] : w->part_gen);
			for (int s = 0; s < kcols.n; s++)
				sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
			sift_f2_kll_add_section(kll, secs, &nsec);
			if (nsec > nsec_before)
				(void) sift_aux_charge(&aux, secs[nsec - 1].len);
		}
	}
	if (marks != NULL)
		sift_part_add_section(secs, &nsec, SEC_KEY_MARKS, 0, marks, marks_len, false);
	if (w->daymask != NULL)
	{
		uint64		dm_len = 0;
		void	   *dm_sec = sift_daymask_finish(w->daymask, &dm_len);

		w->daymask = NULL;
		if (dm_sec != NULL && dm_len > 0)
			sift_part_add_section(secs, &nsec, SEC_TIME_DAYMASK, 0, dm_sec, dm_len, false);
	}
	if (stats_in)
		sift_part_add_section(secs, &nsec, SEC_COL_STATS, 0, statsec, stats_len, false);
	if (w->sum.mstats != NULL)
	{
		uint64		mstats_len = 0;
		void	   *mstatsec;

		for (int c = 0; w->dicts != NULL && c < w->nc; c++)
			if (w->dicts[c] != NULL)
				sift_mstats_set_ndv_exact(w->sum.mstats, c, w->dicts[c]->n);
		mstatsec = sift_mstats_finish(w->sum.mstats, (uint32) w->ng, (uint64) w->nrows, &mstats_len);
		w->sum.mstats = NULL;
		if (mstatsec != NULL && mstats_len > 0)
			sift_part_add_section(secs, &nsec, SEC_MERGEABLE_STATS, 0, mstatsec, mstats_len, false);
	}
#if !defined(SIFT_STANDALONE) && !defined(SIFT_S49_STANDALONE)
	if (rows != NULL && memory == NULL)
	{
		SiftUniqFilterBuild *uf = sift_uniq_filter_begin(w->rel, (uint64) w->nrows, w->cx);

		if (uf != NULL)
		{
			uint64		uf_len = 0;
			void	   *uf_sec;

			sift_uniq_filter_add_cols(uf, rows->cols, w->nc, (uint32) w->nrows);
			uf_sec = sift_uniq_filter_finish(uf, &uf_len);
			if (uf_sec != NULL && uf_len > 0)
				sift_part_add_section(secs, &nsec, SEC_UNIQUE_FILTER, 0, uf_sec, uf_len, false);
		}
	}
#endif

	in.part_id = w->part_id;
	in.part_gen = w->part_gen;
	in.level = w->level;
	in.ncols = w->nc;
	in.flags = (w->level == 0 ? SIFT_PART_FLAG_L0_MICRO : 0) |
		(w->sum.unfrozen ? SIFT_PART_FLAG_UNFROZEN : SIFT_PART_FLAG_ALL_VISIBLE) |
		(w->nsort == 0 ? SIFT_PART_FLAG_UNKEYED : 0) |
		w->part_flags |
		sift_part_zones_time_bounds(zones, w->ng, w->ng, 1, w->time_cols, tmin, tmax);
	in.nrows = w->nrows;
	in.ngranules = w->ng;
	in.granule_rows = sift_f2_granule_rows();
	in.min_xid = w->sum.pmin;
	in.max_xid = w->sum.pmax;
	in.sections = secs;
	in.nsections = nsec;
	in.inline_extent_cap = -1;
	in.bulk_tail = w->bulk_tail;
	in.admission = w->has_admission ? &w->admission : NULL;
	if (memory != NULL)
	{
		MemoryContextSwitchTo(old);
		*memory = sift_part_in_memory(w->rel, &in, &d);
		MemoryContextSwitchTo(w->cx);
	}
	else
		d = sift_part_write(w->rel, &in);
	d.ext_flags = (marks != NULL ? SIFT_PART_EXT_KEY_MARKS : 0) |
		(stats_in ? SIFT_PART_EXT_COL_STATS : 0) |
		(has_tid_hash ? SIFT_PART_EXT_TID_HASH : 0) |
		(has_row_pack ? SIFT_PART_EXT_ROW_PACK : 0) |
		(w->pa != NULL ? SIFT_PART_EXT_PREAGG : 0);
	memcpy(d.key_lo, w->kmin, SIFT_BOUND_BYTES);
	memcpy(d.key_hi, w->kmax, SIFT_BOUND_BYTES);
	memcpy(d.time_min, tmin, sizeof(tmin));
	memcpy(d.time_max, tmax, sizeof(tmax));
	for (int c = 0; w->dicts != NULL && c < w->nc; c++)
		if (w->dicts[c] != NULL && w->dicts[c]->row_codes != NULL && (rows == NULL || rows->cols[c].pdict == NULL))
		{
			pfree(w->dicts[c]->row_codes);
			w->dicts[c]->row_codes = NULL;
		}
	if (w->codecs != NULL)
		sift_part_codecs_free(w->codecs);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(w->cx);
	return d;
}

SiftPartDesc
sift_part_rows_writer_close(SiftPartRowsWriter *w)
{
	return sift_part_rows_writer_finish(w);
}
