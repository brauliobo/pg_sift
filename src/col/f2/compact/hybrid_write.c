/*
 * col/f2/compact/hybrid_write.c - L2 key-subrange splitting (<= 2 key-disjoint L2 parts/tier)
 * and streaming part write for hybrid zero-decode compaction.
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "access/transam.h"
#include "miscadmin.h"

#include "col/f2/aux_budget.h"
#include "col/f2/mstats.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/corr_row.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/kll/kll.h"
#include "col/f2/meta.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/granule/part/vers_codec.h"
#include "core/maint/sched.h"
#include "core/page_io.h"

typedef struct HybFill
{
	const SiftHybridCtx *hx;
	const SiftHybridOutGran *grans;
	const SiftGranuleDesc *dir;
	SiftCompactResult *res;
	uint32		ng;
	uint32		at;
	char	   *rec;
	bool		own_rec;
	uint64		held_max;
} HybFill;

static void
hyb_fill_cb(void *arg, uint64 off, uint64 n, char *out)
{
	HybFill	   *f = arg;

	if (off < f->dir[f->at].data_off)
	{
		if (f->own_rec && f->rec != NULL)
			pfree(f->rec);
		f->rec = NULL;
		f->own_rec = false;
		f->at = 0;
	}
	while (n > 0)
	{
		uint64		end;
		uint64		take;

		while (f->at + 1 < f->ng && f->dir[f->at].data_off + (uint64) TYPEALIGN(8, f->dir[f->at].data_len) <= off)
		{
			f->at++;
			if (f->own_rec && f->rec != NULL)
				pfree(f->rec);
			f->rec = NULL;
			f->own_rec = false;
		}
		end = f->dir[f->at].data_off + (uint64) TYPEALIGN(8, f->dir[f->at].data_len);
		take = Min(n, end - off);
		if (off < f->dir[f->at].data_off + f->dir[f->at].data_len)
		{
			uint64		in_rec = off - f->dir[f->at].data_off,
						real = Min(take, f->dir[f->at].data_len - in_rec);

			if (f->rec == NULL)
			{
				const SiftHybridOutGran *og = &f->grans[f->at];

				if (og->rec != NULL)
				{
					f->rec = og->rec;
					f->own_rec = false;
				}
				else if (og->remapped)
				{
					SiftGranuleDesc gd;
					bool		ok;

					ok = sift_hybrid_remap_pass_granule(f->hx, og->src_part, og->src_g, &gd, NULL, &f->rec, f->res);
					Assert(ok && f->rec != NULL && gd.data_len == f->dir[f->at].data_len && gd.crc32c == f->dir[f->at].crc32c);
					(void) ok;
					f->own_rec = true;
				}
				else
				{
					SiftGranuleDesc gd;

					f->rec = sift_part_read_granule(f->hx->rel, f->hx->in[og->src_part].part, og->src_g, &gd);
					f->own_rec = true;
				}
				f->held_max = Max(f->held_max, f->dir[f->at].data_len);
			}
			memcpy(out, f->rec + in_rec, real);
			memset(out + real, 0, take - real);
		}
		else
			memset(out, 0, take);
		out += take;
		off += take;
		n -= take;
	}
}

static bool
lead_key_breaks(const SiftKeySpec *km, const uint8 *hi, const uint8 *lo)
{
	if (km->ncols <= 1)
		return memcmp(hi, lo, km->key_bytes) < 0;
	switch (km->cols[0].kind)
	{
		case SIFT_KK_BOOL:
			return memcmp(hi, lo, 2) < 0;
		case SIFT_KK_INT2:
		case SIFT_KK_INT4:
		case SIFT_KK_INT8:
		case SIFT_KK_FLOAT4:
		case SIFT_KK_FLOAT8:
			return memcmp(hi, lo, 9) < 0;
		case SIFT_KK_UUID:
			return memcmp(hi, lo, 17) < 0;
		default:
			return memcmp(hi, lo, km->key_bytes) < 0;
	}
}

bool
sift_hybrid_granule_xid_passable(const SiftHybridCtx *hx, const SiftGranuleDesc *gd)
{
	SiftHorizonStatus st;

	if ((gd->flags & SIFT_GDESC_ALL_FROZEN) != 0)
		return true;
	/*
	 * Zero-decode pass-through (and in-place freeze) for SINGLE_XACT granules when merging
	 * into an existing L2 part; pure L1->L2 promotion builds fresh L2 dictionaries/encodings.
	 */
	if (hx->in[hx->dp.dominant].d.level < SIFT_MAX_PART_LEVEL)
		return false;
	if (!(gd->flags & SIFT_GDESC_SINGLE_XACT) || hx->hc == NULL || !FullTransactionIdIsValid(gd->min_xid))
		return false;
	st = sift_xid_horizon_status(hx->hc, XidFromFullTransactionId(gd->min_xid));
	return st == SIFT_H_COMMITTED_OLD || st == SIFT_H_COMMITTED_NEW;
}

void
sift_hybrid_pass_freeze_gd(const SiftHybridCtx *hx, SiftGranuleDesc *gd, SiftCompactResult *res)
{
	if ((gd->flags & SIFT_GDESC_ALL_FROZEN) != 0 || !(gd->flags & SIFT_GDESC_SINGLE_XACT) || hx->hc == NULL)
		return;
	if (sift_xid_horizon_status(hx->hc, XidFromFullTransactionId(gd->min_xid)) == SIFT_H_COMMITTED_OLD)
	{
		FullTransactionId orig = gd->max_xid;

		gd->flags = (gd->flags & ~SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
		gd->single_cmin = 0;
		gd->min_xid = gd->max_xid = sift_xid_to_fxid(FrozenTransactionId);
		res->frozen += gd->nrows;
		res->stripped = sift_fxid_max(res->stripped, orig);
	}
}

/*
 * Multi-way key-disjoint range splitter: partitions grans[0..ng) into K >= 2 subparts
 * bounded to SIFT_HYBRID_PART_TARGET_BYTES..SIFT_HYBRID_PART_MAX_BYTES (128..512 MB),
 * preferring leading-key boundaries and falling back to full-key boundaries.
 */
static int
choose_subrange_splits(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
					   uint32 *cuts, int max_cuts)
{
	uint64		total = 0;
	uint32		nparts;
	uint64		target_part;
	int			ncuts = 0;
	uint32		prev_g = 0;
	uint64		prev_bytes = 0;

	for (uint32 g = 0; g < ng; g++)
		total += TYPEALIGN(8, grans[g].gd.data_len);
	if (total <= SIFT_HYBRID_PART_TARGET_BYTES || ng < 2 || max_cuts < 1)
		return 0;
	nparts = (uint32) ((total + SIFT_HYBRID_PART_TARGET_BYTES - 1) / SIFT_HYBRID_PART_TARGET_BYTES);
	if (nparts < 2)
		nparts = 2;
	if ((int) nparts - 1 > max_cuts)
		nparts = (uint32) max_cuts + 1;
	target_part = total / nparts;
	if (target_part > SIFT_HYBRID_PART_MAX_BYTES)
		target_part = SIFT_HYBRID_PART_MAX_BYTES;
	for (uint32 m = 1; m < nparts && prev_g + 1 < ng; m++)
	{
		uint64		want = (uint64) m * target_part;
		uint64		acc = prev_bytes;
		uint64		best_dist = UINT64_MAX;
		uint32		best_g = ng;

		for (uint32 g = prev_g + 1; g < ng; g++)
		{
			acc += TYPEALIGN(8, grans[g - 1].gd.data_len);
			if (lead_key_breaks(&hx->km_spec, grans[g - 1].key_hi, grans[g].key_lo))
			{
				uint64		dist = acc > want ? acc - want : want - acc;

				if (dist < best_dist)
				{
					best_dist = dist;
					best_g = g;
				}
			}
		}
		if (best_g == ng)
		{
			acc = prev_bytes;
			for (uint32 g = prev_g + 1; g < ng; g++)
			{
				acc += TYPEALIGN(8, grans[g - 1].gd.data_len);
				if (memcmp(grans[g - 1].key_hi, grans[g].key_lo, hx->km_spec.key_bytes) < 0)
				{
					uint64		dist = acc > want ? acc - want : want - acc;

					if (dist < best_dist)
					{
						best_dist = dist;
						best_g = g;
					}
				}
			}
		}
		if (best_g >= ng || best_g <= prev_g)
			break;
		for (uint32 g = prev_g; g < best_g; g++)
			prev_bytes += TYPEALIGN(8, grans[g].gd.data_len);
		cuts[ncuts++] = best_g;
		prev_g = best_g;
	}
	return ncuts;
}

static void
granule_range(const SiftHybridCtx *hx, const SiftHybridOutGran *og, SiftGranuleKeyRange *kr)
{
	const SiftPartSpec *spec = hx->spec;
	const int	nint = sift_spec_int_keys(spec);
	bool	   *want = palloc0(Max(spec->ncols, 1));
	SiftGranuleDesc gd = og->gd;
	char	   *rec = og->rec;
	SiftGranuleView v;

	for (int k = 0; k < nint; k++)
		want[spec->sort_cols[k]] = true;
	if (rec == NULL)
		rec = sift_part_read_granule_cols(hx->rel, hx->in[og->src_part].part, og->src_g, want, &gd);
	v = sift_granule_open(hx->rel, rec, gd.data_len, &gd);
	sift_granule_key_range(spec, &v, kr);
	if (rec != og->rec)
		pfree(rec);
	pfree(want);
}

/* The bounds of the manifest of a part: the least key of the granules whose sort cells tie with its first row's, the greatest of those that tie with its last row's */
static void
part_key_bounds(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint8 *lo, uint8 *hi)
{
	SiftGranuleKeyRange kr,
				first,
				last;

	memset(lo, 0, SIFT_BOUND_BYTES);
	memset(hi, 0, SIFT_BOUND_BYTES);
	if (sift_spec_int_keys(hx->spec) == 0)
		return;
	granule_range(hx, &grans[0], &first);
	memcpy(lo, first.lo, SIFT_BOUND_BYTES);
	kr = first;
	for (uint32 g = 1; g < ng && memcmp(kr.phi, first.plo, SIFT_BOUND_BYTES) == 0; g++)
	{
		granule_range(hx, &grans[g], &kr);
		if (memcmp(kr.lo, lo, SIFT_BOUND_BYTES) < 0)
			memcpy(lo, kr.lo, SIFT_BOUND_BYTES);
	}
	granule_range(hx, &grans[ng - 1], &last);
	memcpy(hi, last.hi, SIFT_BOUND_BYTES);
	kr = last;
	for (uint32 g = ng - 1; g > 0 && memcmp(kr.plo, last.phi, SIFT_BOUND_BYTES) == 0; g--)
	{
		granule_range(hx, &grans[g - 1], &kr);
		if (memcmp(kr.hi, hi, SIFT_BOUND_BYTES) > 0)
			memcpy(hi, kr.hi, SIFT_BOUND_BYTES);
	}
}

void
sift_hybrid_granule_key_bounds(const SiftHybridCtx *hx, const SiftHybridIn *in, uint32 g, uint8 *lo, uint8 *hi)
{
	const SiftGranuleDesc *gd = &in->dir[g];
	/* check-memory: allow one granule of an input part for its key bounds */
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	SiftGranuleView v;
	/* check-memory: allow bounded to one small L0 granule for key bounds */
	SiftRowBuf *rb = sift_rowbuf_new(hx->spec);
	bool	   *want = palloc0(Max(hx->spec->ncols, 1) * sizeof(bool));
	uint8		kb = hx->km_spec.key_bytes;

	for (int k = 0; k < hx->spec->nsort; k++)
		want[hx->spec->sort_cols[k]] = true;
	sift_part_read_granule_into(hx->rel, in->part, g, NULL, gd, rec);
	v = sift_granule_open_part(hx->rel, in->part, rec, gd->data_len, gd);
	sift_rowbuf_add_granule_rows(rb, &v, hx->spec, 0, gd->nrows, want);
	if (rb->n > 0)
	{
		sift_hybrid_row_key_bytes(hx, rb, 0, lo, NULL);
		memcpy(hi, lo, kb);
		for (int r = 1; r < rb->n; r++)
		{
			uint8		tmp[SIFT_KEY_BYTES_MAX];

			sift_hybrid_row_key_bytes(hx, rb, r, tmp, NULL);
			if (memcmp(tmp, lo, kb) < 0)
				memcpy(lo, tmp, kb);
			if (memcmp(tmp, hi, kb) > 0)
				memcpy(hi, tmp, kb);
		}
	}
	else
		memset(hi, 0xFF, kb);
	sift_rowbuf_free(rb);
	pfree(want);
	pfree(rec);
}

static void
add_source_generations(const SiftHybridCtx *hx, uint64 nrows, bool ordered, SiftSecInput *secs, int *nsec)
{
	uint64      total = 0;
	uint64     *gens;

	for (int i = 0; i < hx->ngens; i++)
		total += hx->in[i].d.nrows;
	if (hx->fold != NULL || nrows != total)
		return;
	gens = palloc_array(uint64, hx->ngens);
	for (int i = 0; i < hx->ngens; i++)
		gens[i] = hx->in[i].d.part_gen;
	sift_part_add_section(secs, nsec, ordered ? SEC_GRANULE_SOURCE_GENS : SEC_COMPACT_SOURCE_GENS, 0, gens, (uint64) hx->ngens * sizeof(*gens), false);
}

static void
add_kll_section(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 gen, SiftSecInput *secs, int *nsec)
{
	const SiftPartSpec *spec = hx->spec;
	SiftF2KllBuild *kll = sift_f2_kll_begin(CurrentMemoryContext, spec->kll, gen);
	bool	   *want = palloc0(spec->ncols * sizeof(bool));
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid quantiles");
	MemoryContext old = MemoryContextSwitchTo(scratch);

	for (int slot = 0; slot < kll->n; slot++)
		want[kll->col[slot]] = true;
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		const SiftPart *part = og->is_pass ? hx->in[og->src_part].part : NULL;
		SiftGranuleDesc gd = og->gd;
		const char *rec = part != NULL ? sift_part_read_granule_cols(hx->rel, part, og->src_g, want, &gd) : og->rec;
		SiftGranuleView v = sift_granule_open_part(hx->rel, part, rec, gd.data_len, &gd);

		sift_f2_kll_add_granule(kll, &v, spec->kinds, spec->scales);
		MemoryContextReset(scratch);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	pfree(want);
	sift_f2_kll_add_section(kll, secs, nsec);
	sift_f2_kll_free(kll);
}

static SiftPartDesc
emit_subpart(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, int64 epoch_id,
			 SiftCompactResult *res)
{
	int			nc = hx->spec->ncols;
	/* check-memory: allow one entry per granule of the output part */
	SiftGranuleDesc *dir = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftGranuleDesc));
	/* check-memory: allow one entry per granule of the output part */
	SiftTidIndexEntry *tix = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftTidIndexEntry));
	/* check-memory: allow one entry per granule of the output part */
	uint32	   *tid_end = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(uint32));
	/* check-memory: allow per-(column, granule) zones of one output part */
	SiftZone   *zones = MemoryContextAllocExtended(CurrentMemoryContext, sift_part_zones_bytes(nc, ng), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	/* check-memory: allow one entry per granule of the output part */
	uint32	   *tstride_off = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) ng + 1) * sizeof(uint32));
	SiftPartBuf excs = {0},
				tstrides = {0},
				rz = {0},
				vers = {0},
				skipsec = {0},
				pointsec = {0},
				dictsec = sift_hybrid_build_dicts_section(hx);
	uint64		gtotal = 0,
				nrows = 0,
				len;
	uint32		tstride_total = 0;
	bool		unfrozen = false;
	int			source = 0;
	uint32		source_g = 0;
	FullTransactionId pmin = InvalidFullTransactionId,
				pmax = InvalidFullTransactionId;
	SiftSecInput secs[30];
	int			nsec = 0;
	void	   *schema,
			   *defaults,
			   *marks,
			   *stats_sec;
	uint64		marks_len = 0,
				stats_len = 0;
	uint8		ext_flags = 0;
	HybFill		fill = {.hx = hx,.grans = grans,.dir = dir,.res = res,.ng = ng};
	SiftPartIn	in = {0};
	SiftPartDesc d;
	uint64		gen = sift_manifest_new_gen(hx->rel, 1);
	int64		tmin[SIFT_MANIFEST_TIME_COLS] = {0},
				tmax[SIFT_MANIFEST_TIME_COLS] = {0};
	uint32		time_flags;
	int		   *exc_cur = palloc0(Max(hx->ngens, 1) * sizeof(int));
	int		   *rz_cur = palloc0(Max(hx->ngens, 1) * sizeof(int));

	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		SiftGranuleDesc *gd = &dir[g];

		if (!og->is_pass || og->src_part != source || og->src_g != source_g)
			source = -1;
		else if (++source_g == hx->in[source].ngranules)
		{
			source++;
			source_g = 0;
		}
		*gd = og->gd;
		gd->data_off = gtotal;
		gd->row_base = nrows;
		gtotal += TYPEALIGN(8, gd->data_len);
		nrows += gd->nrows;
		tix[g] = og->tix;
		tid_end[g] = og->tid_end;
		if (!FullTransactionIdIsValid(pmin) || FullTransactionIdPrecedes(gd->min_xid, pmin))
			pmin = gd->min_xid;
		if (!FullTransactionIdIsValid(pmax) || FullTransactionIdFollows(gd->max_xid, pmax))
			pmax = gd->max_xid;
		if (!(gd->flags & SIFT_GDESC_ALL_FROZEN))
		{
			unfrozen = true;
			if (!(gd->flags & SIFT_GDESC_SINGLE_XACT) && og->vers != NULL)
				sift_part_buf_append(&vers, og->vers, (uint64) gd->nrows * sizeof(SiftRowVer));
		}
		if (og->is_pass)
		{
			const SiftHybridIn *hin = &hx->in[og->src_part];
			int			e = exc_cur[og->src_part],
						r = rz_cur[og->src_part];

			for (int c = 0; c < nc; c++)
				zones[(Size) c * ng + g] = hin->zones[(Size) c * hin->ngranules + og->src_g];
			while (e < hin->nexcs && hin->excs[e].granule < og->src_g)
				e++;
			while (e < hin->nexcs && hin->excs[e].granule == og->src_g)
			{
				SiftVariantExcSummary es = hin->excs[e++];

				es.granule = g;
				sift_part_buf_append(&excs, &es, sizeof(es));
			}
			exc_cur[og->src_part] = e;
			while (r < hin->nrz && hin->rz[r].granule < og->src_g)
				r++;
			while (r < hin->nrz && hin->rz[r].granule == og->src_g)
			{
				SiftRangeZone zr = hin->rz[r++];

				zr.granule = g;
				sift_part_buf_append(&rz, &zr, sizeof(zr));
			}
			rz_cur[og->src_part] = r;
			if (hx->has_tstride && hin->tstride_sec != NULL)
			{
				const SiftTStrideHeader *th = (const SiftTStrideHeader *) hin->tstride_sec;
				const uint32 *off = (const uint32 *) (hin->tstride_sec + sizeof(*th));
				uint64		first = MAXALIGN(sizeof(*th) + ((uint64) th->ngranules + 1) * sizeof(uint32));
				uint32		sc = off[og->src_g + 1] - off[og->src_g];

				tstride_off[g] = tstride_total;
				if (sc > 0)
					sift_part_buf_append(&tstrides, hin->tstride_sec + first + (uint64) off[og->src_g] * sizeof(SiftTimeStride), (uint64) sc * sizeof(SiftTimeStride));
				tstride_total += sc;
			}
			else if (hx->has_tstride)
				tstride_off[g] = tstride_total;
		}
		else
		{
			for (int c = 0; c < nc; c++)
				zones[(Size) c * ng + g] = og->zones[c];
			for (int e = 0; e < og->nexcs; e++)
			{
				SiftVariantExcSummary es = og->excs[e];

				es.granule = g;
				sift_part_buf_append(&excs, &es, sizeof(es));
			}
			for (int r = 0; r < og->nrz; r++)
			{
				SiftRangeZone zr = og->rz[r];

				zr.granule = g;
				sift_part_buf_append(&rz, &zr, sizeof(zr));
			}
			if (hx->has_tstride)
			{
				tstride_off[g] = tstride_total;
				if (og->ntstrides > 0)
					sift_part_buf_append(&tstrides, og->tstrides, (uint64) og->ntstrides * sizeof(SiftTimeStride));
				tstride_total += og->ntstrides;
			}
		}
	}
	pfree(exc_cur);
	pfree(rz_cur);
	schema = sift_part_read_section(hx->rel, hx->in[hx->dp.dominant].part, SEC_SCHEMA, &len);
	sift_part_add_section(secs, &nsec, SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, schema, len, false);
	defaults = sift_part_read_section(hx->rel, hx->in[hx->dp.dominant].part, SEC_SCHEMA_DEFAULTS, &len);
	if (defaults != NULL)
		sift_part_add_section(secs, &nsec, SEC_SCHEMA_DEFAULTS, 0, defaults, len, false);
	sift_part_add_section(secs, &nsec, SEC_GRANULE_DIR, SIFT_SEC_FLAG_REQUIRED, dir, (uint64) ng * sizeof(SiftGranuleDesc), false);
	Assert(nsec < lengthof(secs));
	secs[nsec++] = (SiftSecInput) {.tag = SEC_GRANULES,.flags = SIFT_SEC_FLAG_REQUIRED,.len = gtotal,.fill = hyb_fill_cb,.fill_arg = &fill};
	if (dictsec.len > 0)
		sift_part_add_section(secs, &nsec, SEC_DICTS, SIFT_SEC_FLAG_REQUIRED, dictsec.data, dictsec.len, false);
	if (vers.len > 0)
	{
		const bool	allow_compact = hx->rel != NULL ? sift_meta_resolve_minor(hx->rel) >= SIFT_F2_FMT_2_4 : sift_format_version >= SIFT_F2_FMT_2_4;

		sift_vers_v2_maybe_compact(allow_compact, &vers, &in.fmt21_flags);
		sift_part_add_section(secs, &nsec, SEC_VERS, SIFT_SEC_FLAG_REQUIRED, vers.data, vers.len, false);
	}
	sift_part_add_section(secs, &nsec, SEC_TID_INDEX, 0, tix, (uint64) ng * sizeof(SiftTidIndexEntry), false);
	sift_part_add_section(secs, &nsec, SEC_TID_OFFSETS, 0, tid_end, (uint64) ng * sizeof(uint32), false);
	sift_part_add_section(secs, &nsec, SEC_ZONES, 0, zones, (uint64) nc * ng * sizeof(SiftZone), false);
	if (hx->has_preagg)
	{
		uint64		pa_len = 0;
		void	   *pa = sift_hybrid_splice_preagg(hx, grans, ng, dir, &pa_len);

		if (pa != NULL)
		{
			sift_part_add_section(secs, &nsec, SEC_PREAGG, 0, pa, pa_len, false);
			ext_flags |= SIFT_PART_EXT_PREAGG;
		}
	}
	if (hx->derived != NULL)
	{
		uint64		derived_len = 0;
		void	   *derived = sift_hybrid_lookup_splice(hx, grans, ng, &derived_len);

		if (derived != NULL)
			sift_part_add_section(secs, &nsec, SEC_DERIVED_LIST, 0, derived, derived_len, false);
	}
	if (hx->has_tstride)
		sift_part_add_tstride_section(secs, &nsec, ng, tstride_off, &tstrides);
	if (nrows <= UINT32_MAX && hx->any_tid_hash)
	{
		uint64		hash_len = 0;
		char	   *hash = sift_hybrid_tid_hash_single_pass(hx, grans, dir, ng, nrows, &hash_len);

		sift_part_add_section(secs, &nsec, SEC_TID_HASH, 0, hash, hash_len, false);
		ext_flags |= SIFT_PART_EXT_TID_HASH;
	}
	if (rz.len > 0)
		sift_part_add_section(secs, &nsec, SEC_RANGE_ZONES, 0, rz.data, rz.len, false);
	if (excs.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VARIANT_EXC, 0, excs.data, excs.len, false);
	{
		SiftAuxBudget aux;

		sift_aux_begin(&aux, gtotal + dictsec.len, gtotal + dictsec.len, sift_part_inline_sec_bytes(secs, nsec), (uint32) Min(nrows, PG_UINT32_MAX), ng, SIFT_MAX_PART_LEVEL);
		marks = sift_hybrid_splice_marks(hx, grans, ng, &marks_len);
		if (marks != NULL && sift_aux_marks(&aux, sift_key_marks_aux_bytes(marks, marks_len)))
		{
			sift_part_add_section(secs, &nsec, SEC_KEY_MARKS, 0, marks, marks_len, false);
			ext_flags |= SIFT_PART_EXT_KEY_MARKS;
		}
		stats_sec = sift_hybrid_splice_col_stats(hx, grans, ng, &stats_len);
		if (stats_sec != NULL && sift_aux_col_stats(&aux, stats_len))
		{
			sift_part_add_section(secs, &nsec, SEC_COL_STATS, 0, stats_sec, stats_len, false);
			ext_flags |= SIFT_PART_EXT_COL_STATS;
		}
		if (hx->ngens > 0)
		{
			const void **mblobs = palloc0((size_t) hx->ngens * sizeof(void *));
			uint64	   *mlens = palloc0((size_t) hx->ngens * sizeof(uint64));
			int			mhave = 0;

			for (int p = 0; p < hx->ngens; p++)
				if (hx->in[p].ms_blob != NULL)
				{
					mblobs[mhave] = hx->in[p].ms_blob;
					mlens[mhave] = hx->in[p].ms_len;
					mhave++;
				}
			if (mhave == hx->ngens)
			{
				uint64		mlen = 0;
				void	   *mmerged = sift_mstats_merge(mblobs, mlens, mhave, &mlen);

				if (mmerged != NULL && mlen >= sizeof(SiftMStatsHdr))
				{
					SiftMStatsHdr mhdr;

					memcpy(&mhdr, mmerged, sizeof(mhdr));
					mhdr.ngranules = ng;
					mhdr.total_rows = nrows;
					memcpy(mmerged, &mhdr, sizeof(mhdr));
					sift_part_add_section(secs, &nsec, SEC_MERGEABLE_STATS, 0, mmerged, mlen, false);
				}
			}
			pfree(mblobs);
			pfree(mlens);
		}
		if (sift_hybrid_splice_skip_index(hx, grans, ng, &aux, &skipsec))
		{
			sift_aux_charge(&aux, skipsec.len);
			sift_part_add_section(secs, &nsec, SEC_SKIP_INDEX, 0, skipsec.data, skipsec.len, false);
		}
	}
	if (sift_hybrid_rebuild_point_dir(hx, grans, ng, nrows, gtotal, &pointsec))
		sift_part_add_section(secs, &nsec, SEC_POINT, 0, pointsec.data, pointsec.len, false);
	if (hx->spec->kll != NULL)
		add_kll_section(hx, grans, ng, gen, secs, &nsec);
	add_source_generations(hx, nrows, source == hx->ngens, secs, &nsec);
	if (hx->draft != NULL && hx->draft->inline_ok && hx->single_out && !hx->draft->populated)
	{
		SiftPartDesc tmp_d = {.part_gen = gen, .ngranules = ng};
		uint64		ev_len = 0;
		void	   *ev;
		MemoryContext prev = MemoryContextSwitchTo(hx->out_cx);

		sift_transform_draft_capture_hybrid(hx->draft, hx, grans, ng, nrows, source == hx->ngens, res, &tmp_d);
		MemoryContextSwitchTo(prev);
		ev = sift_transform_encode_inline(hx->draft, ng, &ev_len);
		if (ev != NULL && ev_len > 0)
		{
			if ((hx->draft->flags & SIFT_XFORM_F_COL_LINEAGE) != 0)
				sift_col_meta_upgrade_minor(hx->rel, SIFT_F2_FMT_2_4, SIFT_F25_COL_LINEAGE_DIGEST);
			sift_part_add_section(secs, &nsec, SEC_TRANSFORM_EVENT, 0, ev, ev_len, false);
		}
	}
	if (hx->draft == NULL || hx->fold != NULL)
	{
		uint64		lin_len = 0, gs_len = 0;
		void	   *lin = hx->draft != NULL ? NULL : sift_compact_lineage_build_hybrid(hx, grans, ng, nrows, source == hx->ngens, res, &lin_len);
		void	   *gs = hx->draft != NULL || lin != NULL ? sift_compact_granule_state_build_hybrid(hx, &gs_len) : NULL;

		if (lin != NULL && lin_len > 0)
			sift_part_add_section(secs, &nsec, SEC_COMPACT_LINEAGE, 0, lin, lin_len, false);
		if (gs != NULL && gs_len > 0)
			sift_part_add_section(secs, &nsec, SEC_GRANULE_STATE, 0, gs, gs_len, false);
	}
	time_flags = sift_part_zones_time_bounds(zones, ng, ng, 1, hx->spec->time_cols, tmin, tmax);
	in.part_id = (uint32) hx->part_id;
	in.part_gen = gen;
	in.level = SIFT_MAX_PART_LEVEL;
	in.ncols = nc;
	in.flags = SIFT_PART_FLAG_BUILT | (unfrozen ? SIFT_PART_FLAG_UNFROZEN : SIFT_PART_FLAG_ALL_VISIBLE) |
		(hx->split ? sift_epoch_part_flag(hx->cut, epoch_id) : 0) | time_flags;
	in.nrows = nrows;
	in.ngranules = ng;
	in.granule_rows = hx->in[hx->dp.dominant].part->hdr.granule_rows;
	in.min_xid = pmin;
	in.max_xid = pmax;
	in.sections = secs;
	in.nsections = nsec;
	in.inline_extent_cap = -1;
	in.bulk_tail = true;
	d = sift_part_write(hx->rel, &in);
	d.ext_flags |= ext_flags;
	memcpy(d.time_min, tmin, sizeof(tmin));
	memcpy(d.time_max, tmax, sizeof(tmax));
	part_key_bounds(hx, grans, ng, d.key_lo, d.key_hi);
	if (hx->draft != NULL && hx->single_out && !hx->draft->populated)
	{
		MemoryContext prev = MemoryContextSwitchTo(hx->out_cx);

		sift_transform_draft_capture_hybrid(hx->draft, hx, grans, ng, nrows, source == hx->ngens, res, &d);
		sift_corr_row_attach_draft(hx->draft, hx->corr_buf);
		MemoryContextSwitchTo(prev);
	}
	if (fill.own_rec && fill.rec != NULL)
		pfree(fill.rec);
	{
		uint64		wb = fill.held_max + SIFT_PAGE_PAYLOAD;

		for (int i = 0; i < nsec; i++)
			wb += secs[i].fill == NULL ? secs[i].len : 0;
		res->writer_bytes = Max(res->writer_bytes, wb);
	}
	res->new_gen = res->new_gen == 0 ? gen : res->new_gen;
	res->granules_written += ng;
	res->bytes_out += d.nbytes;
	sift_maint_objects(d.nbytes);
	res->rows_out += nrows;
	return d;
}

bool
sift_compact_hybrid_parts_disjoint(const SiftPartDesc *const *at, int ngens)
{
	const SiftPartDesc **ord;

	if (ngens <= 1)
		return true;
	for (int i = 0; i < ngens; i++)
		if (at[i]->flags & SIFT_PART_FLAG_UNKEYED)
			return false;
	ord = memcpy(palloc(ngens * sizeof(*ord)), at, ngens * sizeof(*ord));
	for (int i = 1; i < ngens; i++)
	{
		const SiftPartDesc *cur = ord[i];
		int			j = i;

		while (j > 0 && memcmp(ord[j - 1]->key_lo, cur->key_lo, SIFT_BOUND_BYTES) > 0)
		{
			ord[j] = ord[j - 1];
			j--;
		}
		ord[j] = cur;
	}
	for (int i = 0; i + 1 < ngens; i++)
		if (memcmp(ord[i]->key_hi, ord[i + 1]->key_lo, SIFT_BOUND_BYTES) >= 0)
		{
			pfree(ord);
			return false;
		}
	pfree(ord);
	return true;
}

static void
append_emitted_part(SiftHybridCtx *hx, SiftPartDesc **out, int *nout, SiftPartDesc d)
{
	if (hx->out_cap > 0 && *nout >= hx->out_cap)
	{
		int			ncap = hx->out_cap * 2;
		MemoryContext old = hx->out_cx != NULL ? MemoryContextSwitchTo(hx->out_cx) : NULL;

		*out = repalloc(*out, (Size) ncap * sizeof(SiftPartDesc));
		if (old != NULL)
			MemoryContextSwitchTo(old);
		hx->out_cap = ncap;
	}
	(*out)[(*nout)++] = d;
}

void
sift_hybrid_emit_side(SiftHybridCtx *hx, SiftHybridOutGran *grans, uint32 ng, int64 epoch_id,
					  SiftCompactResult *res, SiftPartDesc **out, int *nout)
{
	uint32		cuts[64];
	int			ncuts = choose_subrange_splits(hx, grans, ng, cuts, lengthof(cuts));
	uint32		from = 0;

	for (int s = 0; s < ncuts; s++)
	{
		append_emitted_part(hx, out, nout, emit_subpart(hx, grans + from, cuts[s] - from, epoch_id, res));
		from = cuts[s];
	}
	if (from < ng)
		append_emitted_part(hx, out, nout, emit_subpart(hx, grans + from, ng - from, epoch_id, res));
}
