/*
 * col/f2/agg/col_synopsis.c - Format 2.5 optional Block 0 planner cardinality
 * synopsis for sift_col / sift_table (SIFT_F25_COL_SYNOPSIS, bit 60).
 */
#include "postgres.h"

#include "access/xlog.h"
#include "utils/memutils.h"

#include "col/f2/agg/card_int.h"
#include "col/f2/agg/col_synopsis.h"
#include "col/f2/derived/derived.h"
#include "core/catalog.h"
#include "core/f2/manifest/manifest.h"
#include "core/page_io.h"
#include "core/xlog.h"

#define COL_SYN_CRC_FROM offsetof(SiftColPlanSynopsisHdr, manifest_version)

static inline float4
safe_frac(uint64 num, uint64 den)
{
	if (den == 0)
		return 0.0f;
	return (float4) Min((double) num / (double) den, 1.0);
}

static inline uint64
frac_rows(float4 frac, uint64 total)
{
	if (frac <= 0.0f || total == 0)
		return 0;
	if (frac >= 1.0f)
		return total;
	return Min((uint64) ((double) frac * (double) total + 0.5), total);
}

bool
sift_col_plan_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
							  uint32 schema_hash, uint32 ncols, SiftColPlanSynopsis *out)
{
	SiftColPlanSynopsisHdr hdr;
	Size		expected;
	uint32		crc;
	const char *p;

	memset(out, 0, sizeof(*out));
	if (meta == NULL || (meta->common.compat_flags & SIFT_F25_COL_SYNOPSIS) == 0 ||
		tail == NULL || tail_len < sizeof(hdr))
		return false;
	memcpy(&hdr, tail, sizeof(hdr));
	if (hdr.magic != SIFT_COL_SYNOPSIS_MAGIC ||
		hdr.version != SIFT_COL_SYNOPSIS_VERSION ||
		hdr.ncols == 0 || hdr.ncols > SIFT_COL_SYNOPSIS_MAX_COLS ||
		hdr.njoints > SIFT_CARD_JOINT_MAX ||
		hdr.manifest_version == 0 || hdr.manifest_version > meta->manifest_version ||
		(schema_hash != 0 && hdr.schema_hash != schema_hash) ||
		(ncols != 0 && hdr.ncols != ncols))
		return false;
	expected = sift_col_plan_synopsis_bytes(hdr.ncols, hdr.njoints);
	if (tail_len != expected)
		return false;
	crc = sift_crc32c((const char *) tail + COL_SYN_CRC_FROM, tail_len - COL_SYN_CRC_FROM);
	if (crc != hdr.crc32c)
		return false;
	out->hdr = hdr;
	p = (const char *) tail + sizeof(hdr);
	memcpy(out->cols, p, (Size) hdr.ncols * sizeof(out->cols[0]));
	p += (Size) hdr.ncols * sizeof(out->cols[0]);
	if (hdr.njoints > 0)
		memcpy(out->joints, p, (Size) hdr.njoints * sizeof(out->joints[0]));
	return true;
}

static SiftCardStatsView *
materialize_synopsis_view(Relation rel, const SiftColPlanSynopsis *syn,
						  const SiftPartitionEntry *parts, int npartitions,
						  uint64 live, uint32 ncols, bool timed, bool has_l0,
						  bool is_table, MemoryContext card_cx)
{
	F2CardView *fv;
	SiftCardStatsView *v;
	MemoryContext old;

	old = MemoryContextSwitchTo(card_cx);
	fv = sift_f2_card_view_alloc(ncols, npartitions, 0, card_cx, RelationGetRelid(rel));
	MemoryContextSwitchTo(old);

	v = &fv->view;
	fv->is_table = is_table;
	fv->all_parts = (syn->hdr.flags & SIFT_CSYN_ALL_PARTS) != 0 && !has_l0;
	fv->needs_chosen = false;
	fv->nchosen = 0;
	fv->granules = 0;
	fv->stride = 0;
	fv->live = live;
	fv->represented_rows = live;

	v->total_live_rows = live;
	v->total_granules = syn->hdr.total_granules;
	v->total_bytes = syn->hdr.column_bytes;
	v->ncols = ncols;
	v->nparts = npartitions;
	v->nfiles = syn->hdr.nfiles;
	v->n_sample = 0;
	v->has_l0 = has_l0;

	for (int i = 0; i < npartitions; i++)
	{
		const SiftPartitionEntry *e = &parts[i];
		const bool	ptimed = timed && sift_partentry_bounds_time0(e);

		((SiftCardPartition *) v->parts)[i] = (SiftCardPartition) {
			.rows = e->total_rows > e->total_dead ? e->total_rows - e->total_dead : 0,
			.lo = ptimed ? e->time_min[0] : INT64_MIN,
			.hi = ptimed ? e->time_max[0] : INT64_MAX
		};
	}

	v->n_joints = syn->hdr.njoints;
	if (syn->hdr.njoints > 0)
	{
		memcpy(fv->joints, syn->joints, (Size) syn->hdr.njoints * sizeof(fv->joints[0]));
		v->joints = fv->joints;
	}

	for (uint32 c = 0; c < ncols; c++)
	{
		const SiftColPlanSynopsisCol *sc = &syn->cols[c];
		SiftColCardStats *cs = &((SiftColCardStats *) v->cols)[c];

		cs->col = (uint16) c;
		cs->flags = sc->flags;
		cs->total_rows = live;
		cs->null_rows = frac_rows(sc->null_frac, live);
		cs->key_present_rows = frac_rows(sc->key_present_frac, live);
		cs->unheld_rows = frac_rows(sc->unheld_frac, live);
		cs->ndv_est = (double) sc->ndv_est;
		cs->avg_comp_bytes_row = (double) sc->avg_comp_bytes_row;
		cs->avg_dec_bytes_row = Max(8.0, cs->avg_comp_bytes_row);
		cs->zone_overlap_ratio = (double) sc->zone_overlap_ratio;
		cs->zone_monotonicity = (double) sc->zone_monotonicity;
		cs->min_i64 = sc->min_i64;
		cs->max_i64 = sc->max_i64;
		cs->skip_cover = (double) sc->skip_cover;
		cs->skip_keys = (double) sc->skip_keys;
		cs->mean = (double) sc->mean;
		fv->col_loaded[c] = 1;
	}
	return v;
}

SiftCardStatsView *
sift_col_plan_synopsis_load_meta_view(Relation rel, uint32 schema_hash, uint32 ncols,
									  bool timed, bool is_table, MemoryContext card_cx)
{
	SiftColPlanSynopsis syn;
	char		raw[SIFT_PAGE_PAYLOAD];
	Size		tlen = 0;
	SiftPartitionEntry *ents = NULL;
	int			nents = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail_inline(rel, &ents, &nents, raw, sizeof(raw), &tlen);
	const uint64 live = meta.total_rows > meta.total_dead ? meta.total_rows - meta.total_dead : 0;
	uint32		total_parts = 0;
	bool		has_l0 = false;
	SiftCardStatsView *v = NULL;

	if (live == 0 || meta.nscopes != 0 || nents <= 0 || ents == NULL || tlen == 0 ||
		!sift_col_plan_synopsis_decode(&meta, raw, tlen, schema_hash, ncols, &syn))
	{
		if (ents != NULL)
			pfree(ents);
		return NULL;
	}
	for (int i = 0; i < nents; i++)
	{
		total_parts += ents[i].nparts;
		if (ents[i].l0_count > 0 ||
			(sift_partentry_is_tail_backed(&ents[i])
			 ? BlockNumberIsValid(sift_partentry_disk_tail_blk(&ents[i]))
			 : BlockNumberIsValid(ents[i].l0_slab_blk)))
			has_l0 = true;
	}
	if (total_parts >= 2 && syn.hdr.nfiles == total_parts && syn.hdr.total_live_rows == live)
		v = materialize_synopsis_view(rel, &syn, ents, nents, live, ncols, timed, has_l0, is_table, card_cx);
	pfree(ents);
	return v;
}

SiftCardStatsView *
sift_col_plan_synopsis_load_view(Relation rel, const SiftPlanSnapshot *plan,
								 uint32 schema_hash, uint32 ncols, bool timed,
								 bool has_l0, bool is_table, MemoryContext card_cx)
{
	SiftColPlanSynopsis syn;
	char		raw[SIFT_PAGE_PAYLOAD];
	Size		tlen = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail(rel, raw, sizeof(raw), &tlen);
	const uint64 live = plan->total_rows > plan->total_dead ? plan->total_rows - plan->total_dead : 0;
	uint32		total_parts = 0;

	if (tlen == 0 || meta.nscopes != 0 || !sift_col_plan_synopsis_decode(&meta, raw, tlen, schema_hash, ncols, &syn))
		return NULL;
	for (int i = 0; i < plan->npartitions; i++)
		total_parts += plan->partlists[i].nparts;
	if (total_parts < 2 ||
		syn.hdr.manifest_version > plan->manifest_version ||
		syn.hdr.nfiles != total_parts ||
		syn.hdr.total_live_rows != live)
		return NULL;
	return materialize_synopsis_view(rel, &syn, plan->partitions, plan->npartitions,
									 live, ncols, timed, has_l0, is_table, card_cx);
}

bool
sift_col_plan_synopsis_stats(Relation rel, uint64 *live_rows_out)
{
	SiftColPlanSynopsis syn;
	char		raw[SIFT_PAGE_PAYLOAD];
	Size		tlen = 0;
	SiftPartitionEntry *ents = NULL;
	int			nents = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail_inline(rel, &ents, &nents, raw, sizeof(raw), &tlen);
	const uint64 live = meta.total_rows > meta.total_dead ? meta.total_rows - meta.total_dead : 0;
	uint32		total_parts = 0;
	bool		ok = false;

	if (nents > 0 && ents != NULL && tlen > 0 && meta.total_dead == 0 && meta.nscopes == 0 &&
		sift_col_plan_synopsis_decode(&meta, raw, tlen, 0, 0, &syn))
	{
		for (int i = 0; i < nents; i++)
			total_parts += ents[i].nparts;
		if (syn.hdr.nfiles == total_parts && syn.hdr.total_live_rows == live)
		{
			*live_rows_out = live;
			ok = true;
		}
	}
	if (ents != NULL)
		pfree(ents);
	return ok;
}

bool
sift_col_plan_synopsis_has_preagg_meta(Relation rel, bool *known_out)
{
	SiftColPlanSynopsis syn;
	char		raw[SIFT_PAGE_PAYLOAD];
	Size		tlen = 0;
	SiftPartitionEntry *ents = NULL;
	int			nents = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail_inline(rel, &ents, &nents, raw, sizeof(raw), &tlen);
	const uint64 live = meta.total_rows > meta.total_dead ? meta.total_rows - meta.total_dead : 0;
	uint32		total_parts = 0;
	bool		has_preagg = false;

	*known_out = false;
	if (nents > 0 && ents != NULL && tlen > 0 &&
		sift_col_plan_synopsis_decode(&meta, raw, tlen, 0, 0, &syn))
	{
		for (int i = 0; i < nents; i++)
			total_parts += ents[i].nparts;
		if (syn.hdr.nfiles == total_parts && syn.hdr.total_live_rows == live)
		{
			*known_out = true;
			has_preagg = (syn.hdr.flags & SIFT_CSYN_HAS_PREAGG) != 0;
		}
	}
	if (ents != NULL)
		pfree(ents);
	return has_preagg;
}

bool
sift_col_plan_synopsis_has_preagg(Relation rel, const SiftPlanSnapshot *plan, bool *known_out)
{
	SiftColPlanSynopsis syn;
	char		raw[SIFT_PAGE_PAYLOAD];
	Size		tlen = 0;
	const SiftColMetaPageData meta = sift_col_meta_read_tail(rel, raw, sizeof(raw), &tlen);
	uint32		total_parts = 0;
	const uint64 live = plan->total_rows > plan->total_dead ? plan->total_rows - plan->total_dead : 0;

	*known_out = false;
	if (tlen == 0 || !sift_col_plan_synopsis_decode(&meta, raw, tlen, 0, 0, &syn))
		return false;
	for (int i = 0; i < plan->npartitions; i++)
		total_parts += plan->partlists[i].nparts;
	if (syn.hdr.manifest_version > plan->manifest_version ||
		syn.hdr.nfiles != total_parts ||
		syn.hdr.total_live_rows != live)
		return false;
	*known_out = true;
	return (syn.hdr.flags & SIFT_CSYN_HAS_PREAGG) != 0;
}

static bool
build_col_synopsis(Relation rel, bool is_table, bool single_part, SiftColPlanSynopsis *out, uint64 *target_version_out)
{
	MemoryContext scratch = AllocSetContextCreate(CurrentMemoryContext, "sift col plan synopsis", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPlanSnapshot *plan = NULL;
	SiftPlanSnapshot local_plan = {0};
	SiftPlanPartList local_pl = {0};
	F2CardView *fv;
	const SiftCardStatsView *v;
	uint32		schema_hash = 0;
	bool		ok = false;

	memset(out, 0, sizeof(*out));
	*target_version_out = 0;
	if (single_part)
	{
		SiftStructRead read;
		SiftPartitionEntry *ents = NULL;
		int			nents = 0;
		SiftColMetaPageData m = {0};
		bool		have_local = false;

		sift_struct_read_begin(rel, &read);
		PG_TRY();
		{
			m = sift_col_meta_read_inline(rel, &ents, &nents);
			if (m.nscopes == 0 && m.npartitions == 1 && nents == 1 && ents != NULL &&
				m.total_rows > m.total_dead && ents[0].nparts >= 2)
			{
				local_pl.part_id = ents[0].part_id;
				local_pl.manifest_gen = ents[0].manifest_gen;
				local_pl.parts = sift_manifest_read_parts(rel, &ents[0], &local_pl.nparts);
				have_local = local_pl.nparts >= 2;
			}
		}
		PG_FINALLY();
		{
			sift_struct_read_end(&read);
		}
		PG_END_TRY();
		if (have_local)
		{
			local_plan.locator = rel->rd_locator;
			local_plan.manifest_version = m.manifest_version;
			local_plan.total_rows = m.total_rows;
			local_plan.total_dead = m.total_dead;
			local_plan.total_bytes = m.total_bytes;
			local_plan.npartitions = 1;
			local_plan.partitions = ents;
			local_plan.partlists = &local_pl;
			local_plan.cx = scratch;
			plan = &local_plan;
		}
	}
	else
		plan = sift_plan_cache_get(rel, scratch);
	if (plan != NULL && plan->total_rows > plan->total_dead)
	{
		fv = sift_f2_card_build_full(rel, is_table, plan, scratch, &schema_hash);
		if (fv != NULL && fv->view.ncols > 0 && fv->view.ncols <= SIFT_COL_SYNOPSIS_MAX_COLS)
		{
			v = &fv->view;
			out->hdr.magic = SIFT_COL_SYNOPSIS_MAGIC;
			out->hdr.version = SIFT_COL_SYNOPSIS_VERSION;
			out->hdr.ncols = (uint16) v->ncols;
			out->hdr.njoints = (uint16) Min(v->n_joints, SIFT_CARD_JOINT_MAX);
			out->hdr.flags = (fv->all_parts ? SIFT_CSYN_ALL_PARTS : 0) |
				(v->total_bytes < plan->total_bytes ? SIFT_CSYN_HAS_PREAGG : 0);
			out->hdr.manifest_version = plan->manifest_version;
			out->hdr.schema_hash = schema_hash;
			out->hdr.nfiles = v->nfiles;
			out->hdr.total_live_rows = v->total_live_rows;
			out->hdr.total_granules = v->total_granules;
			out->hdr.column_bytes = v->total_bytes;

			for (uint32 c = 0; c < v->ncols; c++)
			{
				const SiftColCardStats *cs = &v->cols[c];
				SiftColPlanSynopsisCol *sc = &out->cols[c];

				sc->flags = cs->flags & ~(SIFT_CSTAT_HAS_HIST | SIFT_CSTAT_HAS_MCV | SIFT_CSTAT_HIST_REST);
				sc->ndv_est = (float4) cs->ndv_est;
				sc->avg_comp_bytes_row = (float4) cs->avg_comp_bytes_row;
				sc->zone_overlap_ratio = (float4) cs->zone_overlap_ratio;
				sc->zone_monotonicity = (float4) cs->zone_monotonicity;
				sc->null_frac = safe_frac(cs->null_rows, v->total_live_rows);
				sc->key_present_frac = safe_frac(cs->key_present_rows, v->total_live_rows);
				sc->unheld_frac = safe_frac(cs->unheld_rows, v->total_live_rows);
				sc->skip_cover = (float4) cs->skip_cover;
				sc->skip_keys = (float4) cs->skip_keys;
				sc->mean = (float4) cs->mean;
				sc->min_i64 = cs->min_i64;
				sc->max_i64 = cs->max_i64;
			}
			if (out->hdr.njoints > 0 && v->joints != NULL)
				memcpy(out->joints, v->joints, (Size) out->hdr.njoints * sizeof(out->joints[0]));
			*target_version_out = plan->manifest_version;
			ok = true;
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return ok;
}

void
sift_col_plan_synopsis_refresh(Relation rel, bool is_table, bool local_only)
{
	SiftColPlanSynopsis syn;
	uint64		target_version = 0;
	Size		syn_bytes;
	SiftManifestPublish publish = {0};
	Buffer		buf = InvalidBuffer;
	SiftXlog	x = {0};
	uint32		holdoff;
	char		wire[SIFT_PAGE_PAYLOAD];
	bool		single_part = false;

	if (rel == NULL || !sift_f24_ext_write_allowed() || RecoveryInProgress() ||
		sift_am_is_derived(sift_derived_kind(rel->rd_rel->relam)))
		return;
	{
		SiftPartitionEntry *ents = NULL;
		int			nents = 0;
		const SiftColMetaPageData m = sift_col_meta_read_inline(rel, &ents, &nents);
		uint32		total_parts = 0;

		if (m.nscopes != 0 || m.total_rows <= m.total_dead || (local_only && m.npartitions > 1))
		{
			if (ents != NULL)
				pfree(ents);
			return;
		}
		for (int i = 0; i < nents; i++)
			total_parts += ents[i].nparts;
		if (ents != NULL)
			pfree(ents);
		if (nents > 0 && total_parts < 2)
			return;
		single_part = m.npartitions == 1 && nents == 1;
	}
	if (!build_col_synopsis(rel, is_table, single_part, &syn, &target_version))
		return;

	syn_bytes = sift_col_plan_synopsis_bytes(syn.hdr.ncols, syn.hdr.njoints);
	if (syn_bytes > sizeof(wire))
		return;

	publish = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
		{
			const SiftColMetaPageData *cur = SIFT_COL_META(BufferGetPage(buf));
			const Size	base_end = sift_col_meta_base_size(cur);

			if (cur->manifest_version == target_version &&
				base_end + syn_bytes <= SIFT_PAGE_PAYLOAD)
			{
				Page		page;
				SiftColMetaPageData *m;
				Size		prev_size;
				char	   *wp = wire;

				x = sift_xlog_start(rel);
				page = sift_xlog_register(&x, buf, 0);
				buf = InvalidBuffer;
				m = SIFT_COL_META(page);
				prev_size = m->common.struct_size;

				memcpy(wp, &syn.hdr, sizeof(syn.hdr));
				wp += sizeof(syn.hdr);
				memcpy(wp, syn.cols, (Size) syn.hdr.ncols * sizeof(syn.cols[0]));
				wp += (Size) syn.hdr.ncols * sizeof(syn.cols[0]);
				if (syn.hdr.njoints > 0)
					memcpy(wp, syn.joints, (Size) syn.hdr.njoints * sizeof(syn.joints[0]));
				{
					uint32		crc = sift_crc32c(wire + COL_SYN_CRC_FROM, syn_bytes - COL_SYN_CRC_FROM);

					memcpy(wire + offsetof(SiftColPlanSynopsisHdr, crc32c), &crc, sizeof(crc));
				}

				memcpy(SiftPageGetData(page) + base_end, wire, syn_bytes);
				if (prev_size > base_end + syn_bytes)
					memset(SiftPageGetData(page) + base_end + syn_bytes, 0, prev_size - (base_end + syn_bytes));
				m->common.compat_flags &= ~SIFT_META_TAIL_SYNOPSIS_MASK;
				m->common.compat_flags |= SIFT_F25_COL_SYNOPSIS;
				if (m->common.format_minor < SIFT_F2_FMT_2_4)
					m->common.format_minor = SIFT_F2_FMT_2_4;
				sift_meta_seal(page, base_end + syn_bytes);
				sift_xlog_done(&x);
				sift_meta_memo_inval(rel);
			}
			else
			{
				UnlockReleaseBuffer(buf);
				buf = InvalidBuffer;
			}
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&x, holdoff, buf);
		if (publish.lock != NULL)
			sift_manifest_publish_unlock(publish);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (publish.lock != NULL)
		sift_manifest_publish_unlock(publish);
}
