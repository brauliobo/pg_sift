/*
 * col/granule/part/join.c - parts joined as they are: the granules of several parts of one schema and dictionaries copied into one, with their zones, address index, time strides and exceptions.
 */
#include "core/host.h"

#include "access/transam.h"
#include "lib/stringinfo.h"

#include "col/granule/part/int.h"
#include "col/granule/part/range_zone.h"
#include "col/f2/kll/kll.h"
#include "col/f2/marks.h"
#include "col/f2/tid/hash.h"
#include "col/f2/preagg/v2.h"
#include "col/skip/skip.h"
#include "core/page_io.h"

bool
sift_parts_joinable(Relation rel, SiftPart *const *src, int n, bool freeze)
{
	static const uint16 same[] = {SEC_SCHEMA, SEC_DICTS};
	static const uint16 never[] = {SEC_VERS, SEC_PREAGG_SUPER, SEC_PREAGG_ROLLUP, SEC_PREAGG_EXCEPT, SEC_SETS, SEC_HLL, SEC_KTAB, SEC_RUNS, SEC_ROW_PACK};
	void	   *base[lengthof(same)] = {NULL};
	uint64		blen[lengthof(same)] = {0};
	bool		ok = true;

	for (int t = 0; n > 1 && t < lengthof(same); t++)
		base[t] = sift_part_read_section(rel, src[0], same[t], &blen[t]);
	for (int i = 0; ok && i < n; i++)
	{
		if (src[i]->hdr.ncols != src[0]->hdr.ncols || (!freeze && (src[i]->hdr.flags & SIFT_PART_FLAG_UNFROZEN)) || (sift_part_section(src[i], SEC_GRANULE_TSTRIDE) != NULL) != (sift_part_section(src[0], SEC_GRANULE_TSTRIDE) != NULL) ||
			(sift_part_section(src[i], SEC_PREAGG) != NULL) != (sift_part_section(src[0], SEC_PREAGG) != NULL) ||
			(sift_part_section(src[i], SEC_KLL) != NULL) != (sift_part_section(src[0], SEC_KLL) != NULL))
			ok = false;
		for (int t = 0; ok && t < lengthof(never); t++)
			ok = sift_part_section(src[i], never[t]) == NULL;
		for (int t = 0; ok && i > 0 && t < lengthof(same); t++)
		{
			uint64		b = 0;
			void	   *y = sift_part_read_section(rel, src[i], same[t], &b);

			ok = (base[t] == NULL) == (y == NULL) && blen[t] == b && (y == NULL || memcmp(base[t], y, b) == 0);
			if (y != NULL)
				pfree(y);
		}
	}
	for (int t = 0; t < lengthof(same); t++)
		if (base[t] != NULL)
			pfree(base[t]);
	return ok;
}

/* Parts a compaction wrote whole are joined into one it wrote whole: without the flag the planner merges it again by size, and the writer cuts it where it was cut */
static uint32
joined_built(const SiftPartDesc *sdesc, int n, uint16 level)
{
	bool		all = level > 0;

	if (level >= 2)
		return SIFT_PART_FLAG_BUILT;
	for (int i = 0; i < n && all; i++)
		all = (sdesc[i].flags & SIFT_PART_FLAG_BUILT) != 0;
	return all ? SIFT_PART_FLAG_BUILT : 0;
}

/* The bounds of the parts as one: the tier they all share and, for each time column that every one of them has, the union of the ranges */
static uint32
joined_time_bounds(const SiftPartDesc *sdesc, int n, int64 *tmin, int64 *tmax)
{
	uint32		flags = sdesc[0].flags & (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD);

	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		uint32		has = s == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;
		bool		all = true;

		tmin[s] = PG_INT64_MAX;
		tmax[s] = PG_INT64_MIN;
		for (int i = 0; i < n; i++)
		{
			all &= (sdesc[i].flags & has) != 0;
			tmin[s] = Min(tmin[s], sdesc[i].time_min[s]);
			tmax[s] = Max(tmax[s], sdesc[i].time_max[s]);
		}
		if (all)
			flags |= has;
		else
			tmin[s] = tmax[s] = 0;
	}
	return flags;
}

/* Whether a part has the address hash directory, which the joined part gets back, built from the addresses of its rows */
static bool
any_tid_hash(SiftPart *const *src, int n)
{
	for (int i = 0; i < n; i++)
		if (sift_part_section(src[i], SEC_TID_HASH) != NULL)
			return true;
	return false;
}

/* The directory of the joined part built in a single pass over the _tid granules: row buckets and fingerprints are buffered once so _tid is never read twice */
static char *
join_tid_hash(Relation rel, SiftPart *const *src, int n, const uint32 *first, const SiftGranuleDesc *dir, uint32 ng, uint64 nrows, uint64 *len)
{
	SiftTidHashHdr *hdr = sift_tid_hash_alloc(nrows, ng, false, len);
	uint32		nb = UINT32_C(1) << hdr->log2_buckets;
	uint32		log2_buckets = hdr->log2_buckets;
	uint32	   *start = (uint32 *) (hdr + 1);
	const bool	v3 = hdr->version == SIFT_TID_HASH_VER_V3;
	/* check-memory: allow single-pass bucket/fp staging for one joined part */
	uint32	   *row_bkts = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint32));
	/* check-memory: allow single-pass bucket/fp staging for one joined part */
	uint16	   *row_fps = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint16));
	uint64		pos = 0;

	for (int i = 0; i < n; i++)
	{
		SiftGranuleDesc *pdir = sift_part_granule_dir(rel, src[i]);

		for (uint32 g = 0; g < src[i]->hdr.ngranules; g++)
		{
			uint64	   *tids = sift_part_read_tids(rel, src[i], pdir, g);
			uint32		gr_rows = dir[first[i] + g].nrows;

			for (uint32 r = 0; r < gr_rows; r++)
			{
				uint32		bkt = sift_tid_hash_bucket(tids[r], log2_buckets);

				row_bkts[pos] = bkt;
				row_fps[pos] = sift_tid_hash_fp(tids[r]);
				start[bkt + 1]++;
				pos++;
			}
			pfree(tids);
		}
		pfree(pdir);
	}
	for (uint32 k = 0; k < nb; k++)
		start[k + 1] += start[k];
	if (v3)
	{
		SiftTidHashSlotV3 *slots3 = (SiftTidHashSlotV3 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
		{
			uint64		base = dir[g].row_base;

			for (uint32 r = 0; r < dir[g].nrows; r++)
			{
				uint64		p = base + r;
				uint32		idx = start[row_bkts[p]]++;

				slots3[idx] = (SiftTidHashSlotV3) {(uint32) p, g, row_fps[p], 0};
			}
		}
	}
	else
	{
		SiftTidHashSlotV2 *slots2 = (SiftTidHashSlotV2 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
		{
			uint64		base = dir[g].row_base;

			for (uint32 r = 0; r < dir[g].nrows; r++)
			{
				uint64		p = base + r;
				uint32		idx = start[row_bkts[p]]++;

				slots2[idx] = (SiftTidHashSlotV2) {(uint32) p, row_fps[p], (uint16) g};
			}
		}
	}
	pfree(row_bkts);
	pfree(row_fps);
	sift_tid_hash_restore_offsets(start, nb);
	return (char *) hdr;
}

/* The granules of the parts as the one section they become: asked for a range of its bytes, it reads the granule that holds it from its part (one at a time) and the padding between the granules is zero */
typedef struct JoinFill
{
	Relation	rel;
	SiftPart  **src;
	const uint32 *first;		/* the first granule of each part among the granules of all, and past the last part the number of all */
	const SiftGranuleDesc *dir;
	uint32		ng;
	uint32		at;				/* the granule whose record is held */
	int			part_idx;		/* the part it is in: the granules are asked for in ascending order, so this only moves forward */
	char	   *rec;
	uint64		held_max;		/* the greatest record held at once */
} JoinFill;

static void
join_fill(void *arg, uint64 off, uint64 n, char *out)
{
	JoinFill   *f = arg;

	while (n > 0)
	{
		uint64		end;
		uint64		take;

		while (f->at + 1 < f->ng && f->dir[f->at].data_off + (uint64) TYPEALIGN(8, f->dir[f->at].data_len) <= off)
		{
			f->at++;
			if (f->rec != NULL)
			{
				pfree(f->rec);
				f->rec = NULL;
			}
		}
		end = f->dir[f->at].data_off + (uint64) TYPEALIGN(8, f->dir[f->at].data_len);
		take = Min(n, end - off);
		if (off < f->dir[f->at].data_off + f->dir[f->at].data_len)
		{
			uint64		in_rec = off - f->dir[f->at].data_off,
						real = Min(take, f->dir[f->at].data_len - in_rec);

			if (f->rec == NULL)
			{
				SiftGranuleDesc gd;

				while (f->first[f->part_idx + 1] <= f->at)
					f->part_idx++;
				f->rec = sift_part_read_granule(f->rel, f->src[f->part_idx], f->at - f->first[f->part_idx], &gd);
				f->held_max = Max(f->held_max, gd.data_len);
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

/* A section of a part a join copies: at least need bytes, the entries its granules index */
static void *
join_section(Relation rel, const SiftPart *p, uint16 tag, uint64 need)
{
	uint64		len;
	void	   *sec = sift_part_read_section(rel, p, tag, &len);

	if (sec == NULL || len < need)
		SIFT_SEG_CORRUPT(rel, p->hdr.part_gen, "Section 0x%04x of the part lacks the %llu bytes a join of parts copies.", tag, (unsigned long long) need);
	return sec;
}

/* The time stride index of a part a join copies: its header, a granule offset per granule and the strides they count */
static const char *
join_tstride(Relation rel, const SiftPart *p)
{
	uint64		len;
	const char *pts = sift_part_read_section(rel, p, SEC_GRANULE_TSTRIDE, &len);
	SiftTStrideHeader h;

	if (pts == NULL || len < sizeof(h))
		SIFT_SEG_CORRUPT(rel, p->hdr.part_gen, "The part lacks the time stride index a join of parts copies.");
	memcpy(&h, pts, sizeof(h));
	if (h.ngranules != p->hdr.ngranules || len != MAXALIGN(sizeof(h) + ((uint64) h.ngranules + 1) * sizeof(uint32)) + (uint64) h.total_strides * sizeof(SiftTimeStride))
		SIFT_SEG_CORRUPT(rel, p->hdr.part_gen, "The time stride index of the part does not hold its granules.");
	return pts;
}

SiftPartDesc
sift_part_write_joined(Relation rel, uint32 part_id, uint64 part_gen, uint16 level, SiftPart *const *src, const SiftPartDesc *sdesc, int n, bool freeze, const struct SiftPreaggDecl *preagg_decl, SiftF2KllBuild *kll, uint64 *granules,
					   uint64 *writer_bytes)
{
	SiftPartBuf excs = {0},
				tstrides = {0},
				range_zones = {0},
				skipsec = {0};
	uint32	   *first;
	uint64		gtotal = 0;
	JoinFill	fill;
	uint32		ng = 0,
				nc = src[0]->hdr.ncols,
				goff = 0,
				tstride_total = 0;
	uint64		nrows = 0,
				ng64 = 0;
	SiftGranuleDesc *dir;
	SiftTidIndexEntry *tix;
	uint32	   *tid_end;
	SiftZone   *zones;
	uint32	   *tstride_off;
	bool		has_tstride = sift_part_section(src[0], SEC_GRANULE_TSTRIDE) != NULL,
				has_preagg = sift_part_section(src[0], SEC_PREAGG) != NULL;
	FullTransactionId pmin = InvalidFullTransactionId,
				pmax = InvalidFullTransactionId;
	SiftSecInput secs[22];
	int			nsec = 0;
	SiftPartIn in = {0};
	SiftPartDesc d;
	uint64		len = 0,
				dict_len = 0,
				deflen;
	uint8		ext_flags = 0;
	void	   *schema,
			   *defaults,
			   *dicts,
			   *point;
	int64		tmin[SIFT_MANIFEST_TIME_COLS] = {0},
				tmax[SIFT_MANIFEST_TIME_COLS] = {0};

	for (int i = 0; i < n; i++)
		ng64 += src[i]->hdr.ngranules;
	if (ng64 > PG_UINT32_MAX)
		SIFT_SEG_CORRUPT(rel, src[0]->hdr.part_gen, "A join of parts would hold %llu granules.", (unsigned long long) ng64);
	ng = (uint32) ng64;
	/* check-memory: allow one entry per granule of the joined part */
	dir = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftGranuleDesc));
	/* check-memory: allow one entry per granule of the joined part */
	tix = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(SiftTidIndexEntry));
	/* check-memory: allow one entry per granule of the joined part */
	tid_end = MemoryContextAllocHuge(CurrentMemoryContext, (Size) Max(ng, 1) * sizeof(uint32));
	/* check-memory: allow per-(column, granule) zones of one joined part */
	zones = MemoryContextAllocExtended(CurrentMemoryContext, sift_part_zones_bytes((int) nc, ng), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	/* check-memory: allow one entry per granule of the joined part */
	tstride_off = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) ng + 1) * sizeof(uint32));
	first = palloc((n + 1) * sizeof(uint32));
	for (int i = 0; i < n; i++)
	{
		const SiftPart *p = src[i];
		uint32		pg = p->hdr.ngranules;
		SiftTidIndexEntry *ptix = join_section(rel, p, SEC_TID_INDEX, (uint64) pg * sizeof(SiftTidIndexEntry));
		uint32	   *ptid_end = join_section(rel, p, SEC_TID_OFFSETS, (uint64) pg * sizeof(uint32));
		SiftZone   *pz = join_section(rel, p, SEC_ZONES, (uint64) nc * pg * sizeof(SiftZone));
		SiftVariantExcSummary *pe = sift_part_read_section(rel, p, SEC_VARIANT_EXC, &len);
		uint64		nexc = pe ? len / sizeof(*pe) : 0;
		const char *pts = has_tstride ? join_tstride(rel, p) : NULL;
		const SiftGranuleDesc *pdir = sift_part_granule_dir(rel, src[i]);

		sift_range_zone_join(&range_zones, rel, p, goff);
		first[i] = goff;
		for (uint32 g = 0; g < pg; g++)
		{
			SiftGranuleDesc *gd = &dir[goff + g];

			*gd = pdir[g];
			gd->data_off = gtotal;
			gd->row_base = nrows;
			if (freeze)
			{
				gd->flags = (gd->flags & ~SIFT_GDESC_SINGLE_XACT) | SIFT_GDESC_ALL_FROZEN;
				gd->single_cmin = 0;
				gd->min_xid = gd->max_xid = sift_xid_to_fxid(FrozenTransactionId);
			}
			gtotal += TYPEALIGN(8, pdir[g].data_len);
			nrows += pdir[g].nrows;
			tix[goff + g] = ptix[g];
			tid_end[goff + g] = ptid_end[g];
			for (uint32 c = 0; c < nc; c++)
				zones[(uint64) c * ng + goff + g] = pz[(uint64) c * pg + g];
		}
		for (uint64 e = 0; e < nexc; e++)
		{
			SiftVariantExcSummary es = pe[e];

			es.granule += goff;
			sift_part_buf_append(&excs, &es, sizeof(es));
		}
		if (has_tstride)
		{
			const SiftTStrideHeader *h = (const SiftTStrideHeader *) pts;
			const uint32 *off = (const uint32 *) (pts + sizeof(*h));
			uint64		first = MAXALIGN(sizeof(*h) + ((uint64) h->ngranules + 1) * sizeof(uint32));

			if ((uint64) tstride_total + h->total_strides > PG_UINT32_MAX)
				SIFT_SEG_CORRUPT(rel, p->hdr.part_gen, "A join of parts would hold more than %u time strides.", PG_UINT32_MAX);
			for (uint32 g = 0; g < pg; g++)
				tstride_off[goff + g] = tstride_total + off[g];
			sift_part_buf_append(&tstrides, pts + first, (uint64) h->total_strides * sizeof(SiftTimeStride));
			tstride_total += h->total_strides;
		}
		if (!FullTransactionIdIsValid(pmin) || FullTransactionIdPrecedes(p->hdr.min_xid, pmin))
			pmin = p->hdr.min_xid;
		if (!FullTransactionIdIsValid(pmax) || FullTransactionIdFollows(p->hdr.max_xid, pmax))
			pmax = p->hdr.max_xid;
		goff += pg;
	}
	schema = sift_part_read_section(rel, src[0], SEC_SCHEMA, &len);
	sift_part_add_section(secs, &nsec, SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, schema, len, false);
	defaults = sift_part_read_section(rel, src[0], SEC_SCHEMA_DEFAULTS, &deflen);
	if (defaults != NULL)
		sift_part_add_section(secs, &nsec, SEC_SCHEMA_DEFAULTS, 0, defaults, deflen, false);
	sift_part_add_section(secs, &nsec, SEC_GRANULE_DIR, SIFT_SEC_FLAG_REQUIRED, dir, (uint64) ng * sizeof(SiftGranuleDesc), false);
	first[n] = ng;
	fill = (JoinFill) {.rel = rel,.src = (SiftPart **) src,.first = first,.dir = dir,.ng = ng};
	secs[nsec++] = (SiftSecInput) {.tag = SEC_GRANULES,.flags = SIFT_SEC_FLAG_REQUIRED,.len = gtotal,.fill = join_fill,.fill_arg = &fill};
	dicts = sift_part_read_section(rel, src[0], SEC_DICTS, &dict_len);
	if (dicts != NULL)
		sift_part_add_section(secs, &nsec, SEC_DICTS, SIFT_SEC_FLAG_REQUIRED, dicts, dict_len, false);
	sift_part_add_section(secs, &nsec, SEC_TID_INDEX, 0, tix, (uint64) ng * sizeof(SiftTidIndexEntry), false);
	sift_part_add_section(secs, &nsec, SEC_TID_OFFSETS, 0, tid_end, (uint64) ng * sizeof(uint32), false);
	sift_part_add_section(secs, &nsec, SEC_ZONES, 0, zones, (uint64) nc * ng * sizeof(SiftZone), false);
	if (has_preagg)
	{
		uint64		pa_len;
		void	   *pa_sec = sift_preagg_v2_join(rel, (SiftPart *const *) src, n, dir, preagg_decl, &pa_len);

		if (pa_sec != NULL)
			sift_part_add_section(secs, &nsec, SEC_PREAGG, 0, pa_sec, pa_len, false);
		has_preagg = pa_sec != NULL;
	}
	if (has_tstride)
	{
		SiftPartBuf ts = {0};
		SiftTStrideHeader th = {.ngranules = ng,.total_strides = tstride_total};

		tstride_off[ng] = tstride_total;
		sift_part_buf_append(&ts, &th, sizeof(th));
		sift_part_buf_append(&ts, tstride_off, ((Size) ng + 1) * sizeof(uint32));
		sift_part_buf_pad8(&ts);
		sift_part_buf_append(&ts, tstrides.data, tstrides.len);
		sift_part_add_section(secs, &nsec, SEC_GRANULE_TSTRIDE, 0, ts.data, ts.len, false);
	}
	if (nrows <= UINT32_MAX && any_tid_hash(src, n))
	{
		uint64		hash_len;
		char	   *hash = join_tid_hash(rel, src, n, first, dir, ng, nrows, &hash_len);

		ext_flags |= SIFT_PART_EXT_TID_HASH;
		sift_part_add_section(secs, &nsec, SEC_TID_HASH, 0, hash, hash_len, false);
	}
	if (range_zones.len > 0)
		sift_part_add_section(secs, &nsec, SEC_RANGE_ZONES, 0, range_zones.data, range_zones.len, false);
	if (excs.len > 0)
		sift_part_add_section(secs, &nsec, SEC_VARIANT_EXC, 0, excs.data, excs.len, false);
	if (n == 1 && (point = sift_part_read_section(rel, src[0], SEC_POINT, &len)) != NULL)
		sift_part_add_section(secs, &nsec, SEC_POINT, 0, point, len, false);
	{
		SiftAuxBudget aux;
		uint64		fixed = 0;
		int			before;

		for (int i = 0; i < nsec; i++)
			fixed += secs[i].tag == SEC_GRANULES || secs[i].tag == SEC_DICTS ? 0 : secs[i].len;
		sift_aux_begin(&aux, gtotal + dict_len, gtotal + dict_len, fixed, (uint32) Min(nrows, PG_UINT32_MAX), ng, level);
		before = nsec;
		sift_f2_marks_join(rel, src, n, secs, &nsec, &ext_flags);
		for (int i = before; i < nsec; i++)
			if (secs[i].tag == SEC_KEY_MARKS)
				(void) sift_aux_marks(&aux, secs[i].len);
			else if (secs[i].tag == SEC_COL_STATS)
				(void) sift_aux_charge(&aux, secs[i].len);
		if (sift_skip_join(rel, src, n, &aux, &skipsec))
		{
			sift_aux_charge(&aux, skipsec.len);
			sift_part_add_section(secs, &nsec, SEC_SKIP_INDEX, 0, skipsec.data, skipsec.len, false);
		}
	}
	if (kll != NULL)
		sift_f2_kll_add_section(kll, secs, &nsec);
	in.part_id = part_id;
	in.part_gen = part_gen;
	in.level = level;
	in.ncols = nc;
	in.flags = (src[0]->hdr.flags & SIFT_PART_FLAG_UNKEYED) | joined_built(sdesc, n, level) | SIFT_PART_FLAG_ALL_VISIBLE | joined_time_bounds(sdesc, n, tmin, tmax);
	in.nrows = nrows;
	in.ngranules = ng;
	in.granule_rows = SIFT_GRANULE_ROWS;
#ifdef SIFT_TESTING
	in.granule_rows = src[0]->hdr.granule_rows;
	for (int i = 1; i < n; i++)
		in.granule_rows = Max(in.granule_rows, src[i]->hdr.granule_rows);
#endif
	in.min_xid = freeze ? sift_xid_to_fxid(FrozenTransactionId) : pmin;
	in.max_xid = freeze ? in.min_xid : pmax;
	in.sections = secs;
	in.nsections = nsec;
	in.inline_extent_cap = -1;
	in.bulk_tail = true;
	d = sift_part_write(rel, &in);
	d.ext_flags = ext_flags | (has_preagg ? SIFT_PART_EXT_PREAGG : 0);
	if (fill.rec != NULL)
		pfree(fill.rec);
	*writer_bytes = fill.held_max + SIFT_PAGE_PAYLOAD;
	for (int i = 0; i < nsec; i++)
		*writer_bytes += secs[i].fill == NULL ? secs[i].len : 0;
	memcpy(d.key_lo, sdesc[0].key_lo, SIFT_BOUND_BYTES);
	memcpy(d.key_hi, sdesc[n - 1].key_hi, SIFT_BOUND_BYTES);
	memcpy(d.time_min, tmin, sizeof(tmin));
	memcpy(d.time_max, tmax, sizeof(tmax));
	*granules = ng;
	return d;
}
