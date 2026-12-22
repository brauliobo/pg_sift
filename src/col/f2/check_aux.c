/*
 * col/f2/check_aux.c - the auxiliary sections of a part of format major 2 checked whole for sift.check() (col/f2/check_aux.h): the sizes their headers and the part imply, the offsets
 * they hold inside them (sift_range_within, which cannot wrap) and the granules, rows and columns they name inside the part.
 */
#include "core/host.h"

#include "col/compress.h"
#include "col/granule/part/vers_codec.h"
#include "col/f2/check_aux.h"
#include "col/f2/daymask.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/defaults.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/lookup/raw_cube.h"
#include "col/f2/lookup/route.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/format.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/distinct.h"
#include "col/hll.h"
#include "col/kll.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/stats.h"
#include "col/f2/mstats.h"
#include "col/f2/preagg/cell_counts.h"
#include "col/granule/part/int.h"
#include "col/granule/part/range_zone.h"
#include "col/granule/tstride.h"

static const char *
check_zones(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return len == (uint64) p->ncols * p->ngranules * sizeof(SiftZone) ? NULL : "the zones are not one for each column and granule";
}

static const char *
check_tid_index(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	if (len != (uint64) p->ngranules * sizeof(SiftTidIndexEntry))
		return "the row address index is not one entry for each granule";
	for (uint32 g = 0; g < p->ngranules; g++)
	{
		SiftTidIndexEntry e;

		memcpy(&e, sec + (uint64) g * sizeof(e), sizeof(e));
		if (p->dir[g].nrows > 0 && e.tid_min > e.tid_max)
			return "a granule's least row address is above its greatest";
	}
	return NULL;
}

static const char *
check_tid_offsets(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	if (len != (uint64) p->ngranules * sizeof(uint32))
		return "the row address offsets are not one for each granule";
	for (uint32 g = 0; g < p->ngranules; g++)
	{
		uint32		end;

		memcpy(&end, sec + (uint64) g * sizeof(end), sizeof(end));
		if (end > p->dir[g].data_len || end < offsetof(SiftGranuleHeader, chunks) + ((uint64) p->ncols + 1) * sizeof(SiftChunkRef))
			return "the row addresses of a granule end past its bytes, or inside its header";
	}
	return NULL;
}

/* The rows whose versions SEC_VERS keeps: those of the granules neither frozen nor of one transaction and command */
static uint64
vers_rows(const SiftAuxPart *p)
{
	uint64		rows = 0;

	for (uint32 g = 0; g < p->ngranules; g++)
		if (!(p->dir[g].flags & (SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT)))
			rows += p->dir[g].nrows;
	return rows;
}

static const char *
check_vers(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	if (p->compact_vers)
		return sift_vers_v2_validate(sec, len, vers_rows(p));
	return len == vers_rows(p) * sizeof(SiftRowVer) ? NULL : "the row versions are not one for each row of the granules that keep them";
}

/* Entries of size bytes whose first uint32 is a granule and next uint16 a column: inside the part and by ascending granule */
static const char *
check_granule_entries(const SiftAuxPart *p, const uint8 *sec, uint64 len, uint64 size)
{
	uint32		prev = 0;

	if (len % size != 0)
		return "the entries are not whole";
	for (uint64 at = 0; at < len; at += size)
	{
		uint32		g;
		uint16		col;

		memcpy(&g, sec + at, sizeof(g));
		memcpy(&col, sec + at + sizeof(g), sizeof(col));
		if (g >= p->ngranules || col >= p->ncols || g < prev)
			return "an entry names a granule or a column the part does not have, or the granules do not ascend";
		prev = g;
	}
	return NULL;
}

static const char *
check_range_zones(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return check_granule_entries(p, sec, len, sizeof(SiftRangeZone));
}

static const char *
check_variant_exc(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return check_granule_entries(p, sec, len, sizeof(SiftVariantExcSummary));
}

static const char *
check_tstride(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return sift_tstride_check((const char *) sec, len, p->ngranules);
}

static const char *
check_col_stats(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftColStats cs;

	return sift_col_stats_open(sec, len, p->ncols, p->ngranules, &cs);
}

static const char *
check_mstats(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftMStats	ms;

	return sift_mstats_open(sec, len, p->ncols, p->ngranules, &ms);
}

static const char *
check_key_marks(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	if (p->km_spec == NULL)
		return "the part has key marks and its sort order has no key they can be of";
	return sift_key_marks_verify(sec, len, p->km_spec, p->ngranules);
}

static const char *
check_time_daymask(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return sift_daymask_verify(sec, len, p->ngranules);
}

static const char *
check_dicts(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	uint32		hdr[2];
	uint64		table;

	if (len < sizeof(hdr))
		return "the dictionaries are shorter than their header";
	memcpy(hdr, sec, sizeof(hdr));
	table = sizeof(hdr) + (uint64) hdr[0] * sizeof(SiftDictsEntry);
	if (hdr[0] > p->ncols || table > len)
		return "the directory of the dictionaries has more entries than the part has columns, or is past their end";
	for (uint32 i = 0; i < hdr[0]; i++)
	{
		SiftDictsEntry e;
		SiftDictKind kind;

		memcpy(&e, sec + sizeof(hdr) + (uint64) i * sizeof(e), sizeof(e));
		kind = SIFT_DICT_ENTRY_KIND(e.nchunks);
		if (e.col >= p->ncols || kind > SIFT_DICT_KIND_ZSTD || e.off < table || !sift_range_within(e.off, e.len, len))
			return "a dictionary names a column or a kind the part does not have, or lies outside its bytes";
		if (kind == SIFT_DICT_KIND_STR && e.n == 0)
			return "a dictionary of strings holds none";
		if (kind == SIFT_DICT_KIND_ZSTD && (e.len != e.n || e.len < SIFT_ZSTD_DICT_MIN_BYTES || e.len > SIFT_ZSTD_DICT_MAX_BYTES))
			return "a zstd dictionary has a length this build does not read";
	}
	return NULL;
}

/* nwords uint32s at off ascend from 0 to last */
static bool
words_ascend(const uint8 *sec, uint64 off, uint64 nwords, uint32 last)
{
	uint32		prev = 0;

	for (uint64 i = 0; i < nwords; i++)
	{
		uint32		w;

		memcpy(&w, sec + off + i * sizeof(w), sizeof(w));
		if (w < prev || (i == 0 && w != 0))
			return false;
		prev = w;
	}
	return prev == last;
}

static const char *
check_point(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftPointHdr h;

	if (len < sizeof(h))
		return "the point directory is shorter than its header";
	memcpy(&h, sec, sizeof(h));
	if (h.magic != SIFT_POINT_MAGIC || h.version != SIFT_POINT_VERSION || h.ncols == 0 || h.ncols > SIFT_POINT_MAX_COLS ||
		!sift_range_within(sizeof(h), (uint64) h.ncols * sizeof(SiftPointCol), len))
		return "the point directory has a header this build does not read";
	for (int k = 0; k < h.ncols; k++)
	{
		SiftPointCol c;
		uint64		nb;

		memcpy(&c, sec + sizeof(h) + (uint64) k * sizeof(c), sizeof(c));
		nb = UINT64CONST(1) << Min(c.log2_buckets, 32);
		if (c.nleaves == 0 || c.nleaves > SIFT_POINT_MAX_COMP || c.log2_buckets < 1 || c.log2_buckets > 31 ||
			!sift_range_within(c.off_buckets, (nb + 1) * sizeof(uint32), len) || !sift_range_within(c.off_entries, (uint64) c.nentries * sizeof(uint32), len))
			return "a key of the point directory lies past its end";
		if (!words_ascend(sec, c.off_buckets, nb + 1, c.nentries))
			return "the buckets of a key of the point directory do not ascend from 0 to its entries";
		for (uint32 i = 0; i < c.nentries; i++)
		{
			uint32		ref;

			memcpy(&ref, sec + c.off_entries + (uint64) i * sizeof(ref), sizeof(ref));
			if ((ref >> SIFT_POINT_ROW_BITS) >= p->ngranules || (ref & ((1U << SIFT_POINT_ROW_BITS) - 1)) >= p->dir[ref >> SIFT_POINT_ROW_BITS].nrows)
				return "an entry of the point directory names a row the part does not have";
		}
	}
	return NULL;
}

/* The strings of the dictionary of the part of column col, 0: the part has none */
static uint32
dict_strings(const SiftAuxPart *p, uint16 col)
{
	if (col >= SIFT_DERIVED_LEAF_BASE && col < SIFT_DERIVED_LEAF(p->nderived))
		return p->derived_n[col - SIFT_DERIVED_LEAF_BASE];
	return p->dict_n != NULL && col < p->ncols ? p->dict_n[col] : 0;
}

/* A set of distinct values of the codes of a dictionary of n strings, or of integers: ascending, inside the dictionary, of the length its mode makes (a bitmap may omit its trailing zero bytes) */
static const char *
check_dist_set(const SiftAuxPart *p, const SiftPreaggDistRef *ref, const uint8 *set, uint16 leaf)
{
	const uint32 n = dict_strings(p, leaf);
	const uint32 mb = (ref->count + 3) / 4;

	switch (ref->mode)
	{
		case SIFT_PDIST_EMPTY:
		case SIFT_PDIST_OVERFLOW:
			return ref->len == 0 ? NULL : "an empty or overflowed set of distinct values of the pre-aggregates holds bytes";
		case SIFT_PDIST_DICT_BM:
			if (n == 0 || ref->len == 0 || ref->len > (n + 7) / 8 || (ref->len == (n + 7) / 8 && (n & 7) != 0 && (set[ref->len - 1] >> (n & 7)) != 0))
				return "a bitmap of distinct codes of the pre-aggregates holds a bit past the strings of the dictionary";
			return NULL;
		case SIFT_PDIST_U32_LIST:
			if (n == 0 || ref->len == 0 || ref->len % sizeof(uint32) != 0 || ref->len / sizeof(uint32) > SIFT_PAG_DIST_LIST_MAX)
				return "a list of distinct codes of the pre-aggregates has a length its codes cannot have";
			for (uint32 i = 0, prev = 0; i < ref->len / sizeof(uint32); i++)
			{
				uint32		code;

				memcpy(&code, set + (uint64) i * sizeof(code), sizeof(code));
				if (code >= n || (i > 0 && code <= prev))
					return "a list of distinct codes of the pre-aggregates does not ascend inside the dictionary";
				prev = code;
			}
			return NULL;
		case SIFT_PDIST_INLINE_I64:
			return n == 0 && ref->len == 0 && ref->count >= 1 && ref->count <= 3 ? NULL :
				"an inline integer distinct set of the pre-aggregates is invalid";
		case SIFT_PDIST_INLINE_U32:
			return n > 0 && ref->len == 0 && ref->off < n ? NULL :
				"an inline dictionary distinct code of the pre-aggregates lies past the dictionary";
		case SIFT_PDIST_I64_DELTA:
		case SIFT_PDIST_I64_FIXED:
		case SIFT_PDIST_I64_DELTA_C:
		case SIFT_PDIST_I64_COUNTED:
			return n == 0 && sift_preagg_distinct_unpack(ref, set, NULL, NULL, 0) != UINT32_MAX ? NULL :
				"a packed set of distinct values is not a sorted integer set";
		case SIFT_PDIST_I64_LIST:
			if (ref->count == 0 || ref->count > SIFT_PAG_DIST_LIST_MAX || ref->len != (uint64) ref->count * sizeof(int64) + mb)
				return "a list of distinct values of the pre-aggregates has a length its values cannot have";
			for (uint32 i = 1; i < ref->count; i++)
			{
				int64		a,
							b;

				memcpy(&a, set + (uint64) (i - 1) * sizeof(a), sizeof(a));
				memcpy(&b, set + (uint64) i * sizeof(b), sizeof(b));
				if (a >= b)
					return "a list of distinct values of the pre-aggregates does not ascend";
			}
			return NULL;
		default:
			return "a set of distinct values of the pre-aggregates has a mode this build does not read";
	}
}

/* The sets of distinct values the cells of a cube name lie in the stream of the section and hold what their mode says */
static const char *
check_cells_dist(const SiftAuxPart *p, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd,
				 const uint8 *sec, uint64 len, const uint8 *cells, uint32 csize, uint32 ncells)
{
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint32 per = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (uint64 i = 0; i < ncells; i++)
		for (uint32 d = 0; d < nd; d++)
		{
			SiftPreaggDistRef ref;
			const char *err;

			memcpy(&ref, cells + (i + 1) * csize - (uint64) (nd - d) * sizeof(ref), sizeof(ref));
			if (ref.len > 0 && (h->dist_off == 0 || !sift_range_within(ref.off, ref.len, len - h->dist_off)))
				return "a set of distinct values of the pre-aggregates lies past their end";
			if ((err = check_dist_set(p, &ref, ref.len > 0 ? sec + h->dist_off + ref.off : NULL, cd->dist_leaf[d / per])) != NULL)
				return err;
		}
	return NULL;
}

/* The leaves and kinds of a cube are of the part */
static const char *
check_cube_leaves(const SiftAuxPart *p, const SiftPreaggCubeDesc *cd)
{
	bool		has_derived = false;

	for (int d = 0; d < cd->ndims; d++)
	{
		const uint16 leaf = cd->dim_leaf[d];
		bool		derived = leaf >= SIFT_DERIVED_LEAF_BASE && leaf < SIFT_DERIVED_LEAF(p->nderived);

		has_derived |= derived;
		if (derived ? cd->dim_kind[d] != SIFT_PDIM_DICT32 :
			leaf >= p->ncols || cd->dim_kind[d] < SIFT_PDIM_INT64 || cd->dim_kind[d] > SIFT_PDIM_MONTH ||
			(cd->dim_kind[d] == SIFT_PDIM_DICT32 && dict_strings(p, leaf) == 0))
			return "a dimension of a cube of the pre-aggregates is no column of the part, or of a kind it cannot be";
	}
	if (p->nderived && (!has_derived || (cd->flags & (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT)) != (SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT)))
		return "a derived list cube has no derived dimension or per-fact cells";
	for (int m = 0; m < cd->nmeasures; m++)
		if (cd->meas_leaf[m] >= p->ncols || cd->meas_kind[m] < SIFT_PMEAS_INT64 || cd->meas_kind[m] > SIFT_PMEAS_F8)
			return "a measure of a cube of the pre-aggregates is no column of the part, or of a kind it cannot be";
	for (int d = 0; d < cd->ndistinct; d++)
		if (cd->dist_leaf[d] >= p->ncols)
			return "a set of distinct values of a cube of the pre-aggregates is of no column of the part";
	if ((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) || !cd->bin_meas))
		return "non-null enum counts require a bucketed enum cube";
	if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) != 0 &&
		(!(cd->flags & SIFT_PCUBE_PER_FACT) || cd->enum_leaf >= p->ncols ||
		 dict_strings(p, cd->enum_leaf) == 0 || dict_strings(p, cd->enum_leaf) > SIFT_PAG_ENUM_SLOTS))
		return "an enum column of a cube of the pre-aggregates is no valid low-cardinality string column of the part";
	return NULL;
}

/* The keys of the cells of a cube: a NULL of a dimension it has, a code inside the dictionary of a string, a flag of NULLs that is 0 or 1 */
static const char *
check_cells_keys(const SiftAuxPart *p, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd,
				 const uint8 *cells, uint32 wsize, uint32 hdr_size, bool legacy_hdr, uint32 ncells)
{
	for (uint32 i = 0; i < ncells; i++)
	{
		const uint8 *raw = cells + (uint64) i * wsize;
		SiftPreaggGroupHdr gh;

		if (legacy_hdr)
			sift_preagg_group_hdr_unpack(h->version, raw, &gh);
		else
			memcpy(&gh, raw, sizeof(gh));
		if (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN)
		{
			const uint8 *body = raw + hdr_size;
			const uint8 *fact = body + cd->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(cd);
			const uint8 *ep = fact + sizeof(uint64) + cd->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(cd);
			SiftPreaggElemEnum counts;
			uint32		nn[SIFT_PAG_ENUM_SLOTS];
			uint64		total = 0;
			uint64		nonnull;

			memcpy(&counts, ep, sizeof(counts));
			memcpy(nn, ep + sizeof(counts), sizeof(nn));
			memcpy(&nonnull, body + (cd->bin_meas - 1) * sizeof(SiftPreaggMeasure), sizeof(nonnull));
			for (int slot = 0; slot < SIFT_PAG_ENUM_SLOTS; slot++)
			{
				if (nn[slot] > counts.cnt[slot])
					return "a non-null enum count exceeds the count of its value";
				total += nn[slot];
			}
			if (total > nonnull)
				return "non-null enum counts exceed the count of the bucketed measure";
		}
		if ((gh.dim_null_mask >> cd->ndims) != 0)
			return "a cell of the pre-aggregates has a NULL of a dimension its cube does not have";
		for (int d = 0; d < cd->ndims; d++)
		{
			const int64 k = gh.keys[d];

			if (gh.dim_null_mask & (1 << d))
				continue;
			if ((cd->dim_kind[d] == SIFT_PDIM_DICT32 && (k < 0 || k >= dict_strings(p, cd->dim_leaf[d]))) || (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG && (k < 0 || k > 1)))
				return "a cell of the pre-aggregates has a key its dimension cannot hold";
		}
	}
	return NULL;
}

static const char *
check_cells_sketches(const SiftAuxPart *p, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd,
					 const uint8 *sec, uint64 len, const uint8 *cells, uint32 wsize, uint32 ncells)
{
	const uint64 off = sift_pag_sketches_offset(cd, h->ngranules);
	const uint32 nd = sift_pag_cell_ndist(cd);

	if (cd->nsketches == 0)
		return NULL;
	if (cd->cells_off != off + cd->nsketches * sizeof(SiftPreaggSketchSpec))
		return "the sketch specs do not precede the cells of their cube";
	for (int s = 0; s < cd->nsketches; s++)
	{
		SiftPreaggSketchSpec spec;

		memcpy(&spec, sec + off + s * sizeof(spec), sizeof(spec));
		if (!sift_preagg_sketch_spec_ok(&spec, p->ncols))
			return "a sketch spec is not of a base column or has an invalid parameter";
		for (uint32 i = 0; i < ncells; i++)
		{
			SiftPreaggSketchRef ref;
			const uint8 *blob;

			memcpy(&ref, cells + (uint64) (i + 1) * wsize -
				   (uint64) nd * sizeof(SiftPreaggDistRef) -
				   (uint64) (cd->nsketches - s) * sizeof(ref), sizeof(ref));
			if (ref.len == 0)
				continue;
			if (h->dist_off == 0 || !sift_range_within(ref.off, ref.len, len - h->dist_off))
				return "a sketch lies past the end of its section";
			blob = sec + h->dist_off + ref.off;
			if (!(spec.kind < SIFT_PSK_KLL ? sift_hll_check(blob, ref.len) : sift_kll_check(blob, ref.len)))
				return "a sketch has invalid bytes";
		}
	}
	return NULL;
}

static const char *
check_preagg(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftPreaggSecHdr h;
	SiftPreaggWireLayout layout;
	bool		narrow;
	uint8		max_dims, max_meas, max_dist, max_sketches;
	uint32		cd_size;

	if (len < sizeof(h))
		return "the pre-aggregates are shorter than their header";
	memcpy(&h, sec, sizeof(h));
	layout = sift_preagg_wire_layout_buf(sec, len);
	if (h.magic != SIFT_PREAGG_MAGIC || layout == SIFT_PAG_WIRE_INVALID || h.ncubes < 1 || h.ncubes > SIFT_PREAGG_MAX_CUBES ||
		h.ngranules != p->ngranules || !sift_range_within(h.cubes_off, (uint64) h.ncubes * sift_preagg_layout_cube_desc_size(layout), len) || h.dist_off > len)
		return "the pre-aggregates have a header that is not of the part";
	narrow = layout == SIFT_PAG_WIRE_LEGACY_V2;
	max_dims = narrow ? SIFT_PREAGG_V2_MAX_DIMS : SIFT_PREAGG_MAX_DIMS;
	max_meas = narrow ? SIFT_PREAGG_V2_MAX_MEAS : SIFT_PREAGG_MAX_MEAS;
	max_dist = narrow ? SIFT_PREAGG_V2_MAX_DIST : SIFT_PREAGG_MAX_DIST;
	max_sketches = narrow ? SIFT_PREAGG_V2_MAX_SKETCHES : SIFT_PREAGG_MAX_SKETCHES;
	cd_size = sift_preagg_layout_cube_desc_size(layout);
	for (int k = 0; k < h.ncubes; k++)
	{
		SiftPreaggCubeDesc cd;
		uint32		ncells;
		const char *err;

		sift_preagg_layout_cube_desc_unpack(layout, sec + h.cubes_off + (uint64) k * cd_size, &cd);
		if (cd.bin_meas > cd.nmeasures || (cd.bin_meas != 0 && (!isfinite(cd.bin_cut[0]) || !isfinite(cd.bin_cut[1]) || !(cd.bin_cut[0] < cd.bin_cut[1]))))
			return "a cube of the pre-aggregates has bins of no measure or cuts that are not finite and ascending";
		if (cd.ndims > max_dims || cd.nmeasures > max_meas || cd.ndistinct > max_dist ||
			cd.nsketches > max_sketches || (cd.nsketches != 0 && !sift_preagg_version_has_sketches(h.version)) ||
			!sift_range_within(cd.gran_dir_off, ((uint64) h.ngranules + 1) * sizeof(uint32), len))
			return "a cube of the pre-aggregates lies past their end";
		memcpy(&ncells, sec + cd.gran_dir_off + (uint64) h.ngranules * sizeof(uint32), sizeof(ncells));
		if (!words_ascend(sec, cd.gran_dir_off, (uint64) h.ngranules + 1, ncells))
			return "the first cells of the granules of a cube do not ascend from 0";
		if (!sift_pag_layout_is_byte_dir(layout))
		{
			const uint32 wsize = sift_pag_layout_wire_cell_size(&cd, layout);
			const uint32 hdr_size = narrow ? (uint32) sizeof(SiftPreaggGroupHdrV2) : (uint32) sizeof(SiftPreaggGroupHdr);

			if (!sift_range_within(cd.cells_off, (uint64) ncells * wsize, len))
				return "the cells of a cube of the pre-aggregates lie past their end";
			if ((err = check_cube_leaves(p, &cd)) != NULL ||
				(err = check_cells_keys(p, &h, &cd, sec + cd.cells_off, wsize, hdr_size, narrow, ncells)) != NULL ||
				(err = check_cells_dist(p, &h, &cd, sec, len, sec + cd.cells_off, wsize, ncells)) != NULL ||
				(err = check_cells_sketches(p, &h, &cd, sec, len, sec + cd.cells_off, wsize, ncells)) != NULL)
				return err;
		}
		else
		{
			const uint32 csize = sift_pag_cell_size(&cd);
			SiftPartBuf unpacked = {0};

			if (!sift_range_within(cd.cells_off, (uint64) ncells, len))
				return "the cells of a cube of the pre-aggregates lie past their end";
			if ((err = check_cube_leaves(p, &cd)) != NULL)
				return err;
			for (uint32 g = 0; g < h.ngranules; g++)
			{
				uint32		g0, g1, gc = 0;

				memcpy(&g0, sec + cd.gran_dir_off + (uint64) g * sizeof(uint32), sizeof(g0));
				memcpy(&g1, sec + cd.gran_dir_off + (uint64) (g + 1) * sizeof(uint32), sizeof(g1));
				if (g0 == g1)
					continue;
				sift_part_buf_reset(&unpacked);
				if (layout == SIFT_PAG_WIRE_SOA ?
					!sift_preagg_soa_gran_unpack_into(&cd, sec + cd.cells_off + g0, g1 - g0, &unpacked, &gc) :
					!sift_preagg_gran_unpack_into(&cd, sec + cd.cells_off + g0, g1 - g0, &unpacked, &gc))
				{
					sift_part_buf_free(&unpacked);
					return "the cells of a cube of the pre-aggregates are corrupt";
				}
				err = check_cells_keys(p, &h, &cd, (const uint8 *) unpacked.data, csize, sizeof(SiftPreaggGroupHdr), false, gc);
				if (err == NULL)
					err = check_cells_dist(p, &h, &cd, sec, len, (const uint8 *) unpacked.data, csize, gc);
				if (err == NULL)
					err = check_cells_sketches(p, &h, &cd, sec, len, (const uint8 *) unpacked.data, csize, gc);
				if (err != NULL)
				{
					sift_part_buf_free(&unpacked);
					return err;
				}
			}
			sift_part_buf_free(&unpacked);
		}
	}
	return NULL;
}

static const char *
check_derived_preagg(const SiftAuxPart *p, const uint8 *sec, uint64 off, uint64 len,
					 int n_dicts, const SiftPartDict dict[2])
{
	SiftAuxPart pag = *p;

	pag.nderived = n_dicts;
	for (int i = 0; i < n_dicts; i++)
		pag.derived_n[i] = dict[i].n;
	return check_preagg(&pag, sec + off, len);
}

static const char *
check_derived_list(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftDerivedListHdr h;
	SiftPartDict dict[2];
	const char *err = sift_derived_list_decode(sec, len, p->ncols, &h, dict);

	return err ? err : check_derived_preagg(p, sec, h.preagg_off, h.preagg_len, h.n_out, dict);
}

static const char *
check_lookup_deps(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return sift_deps_sec_validate(sec, len, p->ngranules);
}

static const char *
check_lookup_raw_cube(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftLookupRawHdr h;
	SiftPartDict dict[2];
	const char *err = sift_lookup_raw_decode(sec, len, p->ncols, &h, dict);

	return err ? err : check_derived_preagg(p, sec, h.preagg_off, h.preagg_len, h.n_raw, dict);
}

static const char *
check_lookup_route(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	(void) p;
	return sift_lookup_route_validate(sec, len);
}

static uint64
align8(uint64 n)
{
	return (n + 7) & ~(uint64) 7;
}

const char *
sift_aux_schema(const SiftAuxPart *p, const uint8 *sec, uint64 len, SiftAuxSchema *s)
{
	uint16		hdr[2];
	uint64		off;
	uint16		npromo;

	if (len < sizeof(hdr))
		return "the schema is shorter than its header";
	memcpy(hdr, sec, sizeof(hdr));
	if (hdr[0] != p->ncols)
		return "the schema names another number of columns than the part has";
	s->ncols = hdr[0];
	s->nsort = hdr[1] & 0x00FF;
	off = (4 + (uint64) hdr[0] + 1) & ~(uint64) 1;
	if (s->nsort > SIFT_KEY_ORDER_MAX || off + (uint64) s->nsort * (sizeof(uint16) + 1) > len)
		return "the schema does not hold the sort columns it names";
	memcpy(s->sort_cols, sec + off, s->nsort * sizeof(uint16));
	memcpy(s->sort_flags, sec + off + s->nsort * sizeof(uint16), s->nsort);
	off += (uint64) s->nsort * (sizeof(uint16) + 1);
	for (int k = 0; k < s->nsort; k++)
		if (s->sort_cols[k] >= hdr[0])
			return "the schema sorts by a column the part does not have";
	if ((hdr[1] & SIFT_SCHEMA_EXT_PROMO) != 0)
	{
		off = align8(off);
		if (off + sizeof(npromo) > len)
			return "the schema does not hold its promotions";
		memcpy(&npromo, sec + off, sizeof(npromo));
		off = align8(off + sizeof(npromo)) + (uint64) npromo * sizeof(SiftColPromo);
		if (off > len)
			return "the schema does not hold its promotions";
	}
	s->ids = NULL;
	if ((hdr[1] & SIFT_SCHEMA_EXT_ATTNUM) == 0)
		return NULL;
	off = align8(off);
	if (off + (uint64) hdr[0] * sizeof(SiftPartColIdentity) > len)
		return "the schema does not hold the identities of its columns";
	s->ids = (const SiftPartColIdentity *) (sec + off);
	return NULL;
}

static const char *
check_agg_totals(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	return sift_agg_totals_check(sec, len, p->ngranules, p->ncols);
}

static const char *
check_schema_defaults(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	SiftSchemaDefaults *d;
	SiftDefaultsStatus st = sift_defaults_decode(sec, len, &d);

	if (st != SIFT_DEFAULTS_OK)
		return sift_defaults_status_text(st);
	sift_defaults_free(d);
	return NULL;
}

static const char *
check_preagg_cell_counts(const SiftAuxPart *p, const uint8 *sec, uint64 len)
{
	(void) p;
	return sift_preagg_cell_counts_validate(sec, len, NULL, 0) ? NULL : "preagg cell counts section is malformed";
}

typedef const char *(*AuxCheck) (const SiftAuxPart *p, const uint8 *sec, uint64 len);

static const struct
{
	uint16		tag;
	AuxCheck	fn;
}			checks[] = {
	{SEC_DICTS, check_dicts},
	{SEC_VERS, check_vers},
	{SEC_TID_INDEX, check_tid_index},
	{SEC_TID_OFFSETS, check_tid_offsets},
	{SEC_ZONES, check_zones},
	{SEC_PREAGG, check_preagg},
	{SEC_PREAGG_CELL_COUNTS, check_preagg_cell_counts},
	{SEC_DERIVED_LIST, check_derived_list},
	{SEC_LOOKUP_DEPS, check_lookup_deps},
	{SEC_LOOKUP_RAW_CUBE, check_lookup_raw_cube},
	{SEC_LOOKUP_ROUTE, check_lookup_route},
	{SEC_GRANULE_TSTRIDE, check_tstride},
	{SEC_RANGE_ZONES, check_range_zones},
	{SEC_VARIANT_EXC, check_variant_exc},
	{SEC_KEY_MARKS, check_key_marks},
	{SEC_TIME_DAYMASK, check_time_daymask},
	{SEC_COL_STATS, check_col_stats},
	{SEC_MERGEABLE_STATS, check_mstats},
	{SEC_POINT, check_point},
	{SEC_AGG_TOTALS, check_agg_totals},
	{SEC_SCHEMA_DEFAULTS, check_schema_defaults},
};

bool
sift_aux_checked(uint16 tag)
{
	for (int i = 0; i < lengthof(checks); i++)
		if (checks[i].tag == tag)
			return true;
	return false;
}

const char *
sift_aux_check_absent(const SiftAuxPart *p, uint16 tag)
{
	return tag == SEC_VERS && vers_rows(p) > 0 ? "the part has no row versions and some of its granules keep them" : NULL;
}

const char *
sift_aux_check(const SiftAuxPart *p, uint16 tag, const void *sec, uint64 len)
{
	for (int i = 0; i < lengthof(checks); i++)
		if (checks[i].tag == tag)
			return checks[i].fn(p, sec, len);
	return NULL;
}
