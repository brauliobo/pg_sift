/*
 * test/unit/col/f2/preagg/v2_soa_fact.c - PAG2 v8 SoA columnar float measures and per-fact streams: a legacy slice (AoS
 * float MEAS, row FACT) and the columnar encoding decode to the same cells, IEEE-754 bits included; truncated input fails.
 */
#include "postgres.h"

#include "port/pg_crc32c.h"
#include "utils/rel.h"

#include "col/f2/meta.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/journal.h"
#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}

const char *
sift_index_ident(Relation index)
{
	return "v2_soa_fact_idx";
}

static uint32
wc_crc32c(const void *data, size_t len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, data, len);
	FIN_CRC32C(crc);
	return crc;
}

static void
wc_put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n, bool is_signed)
{
	SiftPartBuf tmp = {0};
	uint8		codec = sift_soa_encode_u64(vals, n, is_signed, false, &tmp);

	sift_pag_put_u8(out, codec);
	if (codec != SIFT_SOA_CODEC_OMIT)
	{
		sift_pag_put_varint(out, tmp.len);
		sift_part_buf_append(out, tmp.data, tmp.len);
	}
	sift_part_buf_free(&tmp);
}

/* Build a legacy PAG2 v8 SoA slice with old AoS float MEAS (no FLOAT_SOA) and old row FACT (CODEC_RAW). */
static void
build_legacy_v8_soa_slice(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
						  bool all_singleton, SiftPartBuf *out)
{
	SiftPartBuf rows_b = {0};
	SiftPartBuf dim_b = {0};
	SiftPartBuf meas_b = {0};
	SiftPartBuf bins_b = {0};
	SiftPartBuf fact_b = {0};
	SiftPartBuf blk = {0};
	SiftPartBuf dir = {0};
	uint64	   *rows = palloc_array(uint64, n);
	uint64	   *dims = palloc_array(uint64, n);
	uint64	   *cnts = palloc_array(uint64, n);
	uint64	   *flgs = palloc_array(uint64, n);
	uint8	   *pres = palloc0_array(uint8, n);
	uint8		rows_c,
				dim_c;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
		const SiftPreaggMeasure *pm = sift_pag_measure(cd, grp, 0);

		rows[i] = grp->row_count;
		dims[i] = (uint64) grp->keys[0];
		cnts[i] = pm->count_nonnull;
		flgs[i] = pm->flags;
		if (pm->count_nonnull > 0 || (pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN)))
			pres[i] = 1;
	}
	rows_c = sift_soa_encode_u64(rows, n, false, false, &rows_b);
	dim_c = sift_soa_encode_u64(dims, n, true, false, &dim_b);

	/* Legacy float MEAS stream (no SIFT_SOA_MEAS_FLOAT_SOA) */
	{
		uint64	   *spv = palloc_array(uint64, n);
		bool		any_sp = false;
		uint8		mflags;

		for (uint32 i = 0; i < n; i++)
		{
			spv[i] = sift_pag_measure(cd, sift_pag_group(cd, cells, i), 0)->special;
			if (spv[i] != 0)
				any_sp = true;
		}
		mflags = SIFT_SOA_MEAS_IS_FLOAT | (all_singleton ? SIFT_SOA_MEAS_SINGLETON : 0) |
			(any_sp ? SIFT_SOA_MEAS_HAS_SPECIAL : 0);

		sift_pag_put_u8(&meas_b, mflags);
		wc_put_sub_vec(&meas_b, cnts, n, false);
		wc_put_sub_vec(&meas_b, flgs, n, false);
		if (any_sp)
			wc_put_sub_vec(&meas_b, spv, n, false);
		pfree(spv);
		sift_soa_put_bitmap(pres, n, &meas_b);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggMeasure *pm = sift_pag_measure(cd, sift_pag_group(cd, cells, i), 0);

			if (!pres[i])
				continue;
			if (all_singleton)
				sift_part_buf_append(&meas_b, &pm->u.f.sum_hi, sizeof(double));
			else
				sift_part_buf_append(&meas_b, &pm->u.f, sizeof(pm->u.f));
		}
	}

	/* Legacy BINS stream */
	if (cd->bin_meas != 0)
	{
		uint8	   *bp = palloc0_array(uint8, n);
		uint32		np = 0;

		for (uint32 i = 0; i < n; i++)
			if (sift_pag_bins_nonzero(sift_pag_bins(cd, sift_pag_group(cd, cells, i))))
			{
				bp[i] = 1;
				np++;
			}
		if (np > 0)
		{
			uint64	   *bv = palloc_array(uint64, np);

			sift_soa_put_bitmap(bp, n, &bins_b);
			for (int b = 0; b < SIFT_PAG_NBINS; b++)
			{
				uint32		p = 0;

				for (uint32 i = 0; i < n; i++)
					if (bp[i])
						bv[p++] = sift_pag_bins(cd, sift_pag_group(cd, cells, i))->n[b];
				wc_put_sub_vec(&bins_b, bv, np, false);
			}
			pfree(bv);
		}
		pfree(bp);
	}

	/* Legacy row-oriented FACT stream (SIFT_SOA_CODEC_RAW) */
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		uint8	   *fp = palloc0_array(uint8, n);

		for (uint32 i = 0; i < n; i++)
			fp[i] = 1;
		sift_soa_put_bitmap(fp, n, &fact_b);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, cells, i);
			uint32		fmmask = 0;
			uint8		emask = 0;
			uint8		fflags = sift_pag_fact_flags(cd, grp, &fmmask, &emask);

			sift_pag_pack_fact_body(cd, grp, fflags, fmmask, emask, &fact_b);
		}
		pfree(fp);
	}

	/* Assemble 1-block SIFT_SOA_SLICE_BLOCKS */
	{
		uint32		nent = 3u + (bins_b.len > 0 ? 1u : 0u) + (fact_b.len > 0 ? 1u : 0u);
		uint32		crc;

		sift_pag_put_varint(&blk, nent);
		sift_pag_put_u8(&blk, SIFT_SOA_STR_ROWS);
		sift_pag_put_u8(&blk, rows_c);
		sift_pag_put_varint(&blk, rows_b.len);
		crc = wc_crc32c(rows_b.data, rows_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		sift_pag_put_u8(&blk, (uint8) SIFT_SOA_STR_DIM(0));
		sift_pag_put_u8(&blk, dim_c);
		sift_pag_put_varint(&blk, dim_b.len);
		crc = wc_crc32c(dim_b.data, dim_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		sift_pag_put_u8(&blk, (uint8) SIFT_SOA_STR_MEAS(0));
		sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
		sift_pag_put_varint(&blk, meas_b.len);
		crc = wc_crc32c(meas_b.data, meas_b.len);
		sift_part_buf_append(&blk, &crc, sizeof(uint32));

		if (bins_b.len > 0)
		{
			sift_pag_put_u8(&blk, SIFT_SOA_STR_BINS);
			sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
			sift_pag_put_varint(&blk, bins_b.len);
			crc = wc_crc32c(bins_b.data, bins_b.len);
			sift_part_buf_append(&blk, &crc, sizeof(uint32));
		}
		if (fact_b.len > 0)
		{
			sift_pag_put_u8(&blk, SIFT_SOA_STR_FACT);
			sift_pag_put_u8(&blk, SIFT_SOA_CODEC_RAW);
			sift_pag_put_varint(&blk, fact_b.len);
			crc = wc_crc32c(fact_b.data, fact_b.len);
			sift_part_buf_append(&blk, &crc, sizeof(uint32));
		}
		sift_part_buf_append(&blk, rows_b.data, rows_b.len);
		sift_part_buf_append(&blk, dim_b.data, dim_b.len);
		sift_part_buf_append(&blk, meas_b.data, meas_b.len);
		if (bins_b.len > 0)
			sift_part_buf_append(&blk, bins_b.data, bins_b.len);
		if (fact_b.len > 0)
			sift_part_buf_append(&blk, fact_b.data, fact_b.len);
	}

	sift_pag_put_varint(&dir, n);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, blk.len);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, 0);
	sift_pag_put_varint(&dir, sift_zigzag(0));
	sift_pag_put_varint(&dir, n - 1);

	sift_pag_put_u8(out, SIFT_SOA_SLICE_BLOCKS);
	sift_pag_put_varint(out, 1);
	sift_pag_put_varint(out, n);
	sift_pag_put_varint(out, dir.len);
	sift_part_buf_append(out, dir.data, dir.len);
	sift_part_buf_append(out, blk.data, blk.len);

	sift_part_buf_free(&rows_b);
	sift_part_buf_free(&dim_b);
	sift_part_buf_free(&meas_b);
	sift_part_buf_free(&bins_b);
	sift_part_buf_free(&fact_b);
	sift_part_buf_free(&blk);
	sift_part_buf_free(&dir);
	pfree(rows);
	pfree(dims);
	pfree(cnts);
	pfree(flgs);
	pfree(pres);
}

typedef struct UnpackIntoArgs
{
	const SiftPreaggCubeDesc *cd;
	const void *wire;
	uint64		wlen;
	SiftPartBuf *decoded;
	uint32	   *ncells;
	bool		ok;
} UnpackIntoArgs;

static void
unpack_into_try(void *arg)
{
	UnpackIntoArgs *a = (UnpackIntoArgs *) arg;

	a->ok = sift_preagg_soa_gran_unpack_into(a->cd, a->wire, a->wlen, a->decoded, a->ncells);
}

static void
test_soa_v8_float_fact_compat(void)
{
	SiftPreaggCubeDesc cd;
	const uint32 n = 128;
	uint32		csize;
	SiftPartBuf raw = {0};
	SiftPartBuf legacy_wire = {0};
	SiftPartBuf new_wire = {0};
	SiftPartBuf decoded = {0};
	uint32		ncells = 0;
	const uint64 h0 = sift_pag_enum_hash("alpha", 5);
	const uint64 h1 = sift_pag_enum_hash("beta", 4);
	const uint64 h2 = sift_pag_enum_hash("gamma", 5);

	memset(&cd, 0, sizeof(cd));
	cd.ndims = 1;
	cd.dim_kind[0] = SIFT_PDIM_INT64;
	cd.nmeasures = 1;
	cd.meas_kind[0] = SIFT_PMEAS_F8;
	cd.bin_meas = 1;
	cd.bin_cut[0] = 6.0;
	cd.bin_cut[1] = 8.0;
	cd.flags = SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN;
	csize = sift_pag_cell_size(&cd);

	/* 1. Populate 128 cells covering singletons, multi-row, +0.0, -0.0, NaN, +/-Inf, non-zero sum_lo, fact==elem & fact!=elem */
	sift_part_buf_reserve(&raw, (uint64) n * csize);
	memset(raw.data, 0, (size_t) n * csize);
	raw.len = (uint64) n * csize;
	for (uint32 i = 0; i < n; i++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (raw.data + (uint64) i * csize);
		SiftPreaggMeasure *em = (SiftPreaggMeasure *) sift_pag_measure(&cd, grp, 0);
		SiftPreaggBins *eb = (SiftPreaggBins *) sift_pag_bins(&cd, grp);
		SiftPreaggMeasure *fm = (SiftPreaggMeasure *) sift_pag_fact_meas(&cd, grp, 0);
		SiftPreaggBins *fb = (SiftPreaggBins *) sift_pag_fact_bins(&cd, grp);
		SiftPreaggElemEnum *ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(&cd, grp);
		uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(&cd, grp);

		grp->keys[0] = (int64) i;
		em->flags = SIFT_PM_IS_FLOAT;
		fm->flags = SIFT_PM_IS_FLOAT;

		if (i == 0)
		{
			/* NULL measure cell */
			grp->row_count = 1;
		}
		else if (i == 1)
		{
			/* -0.0 singleton */
			grp->row_count = 1;
			em->count_nonnull = 1;
			em->flags |= SIFT_PM_HAS_NONNAN | SIFT_PM_SUM_NEG_ZERO;
			em->special = 1;
			em->u.f.sum_hi = -0.0;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = -0.0;
			em->u.f.max_f = -0.0;
		}
		else if (i == 2)
		{
			/* NaN with payload + non-zero sum_lo */
			double		nanv = nan("42");

			grp->row_count = 2;
			em->count_nonnull = 2;
			em->flags |= SIFT_PM_HAS_NAN | SIFT_PM_HAS_NONNAN;
			em->special = 1;
			em->u.f.sum_hi = nanv;
			em->u.f.sum_lo = nanv;
			em->u.f.min_f = 3.0;
			em->u.f.max_f = nanv;
		}
		else if (i == 3)
		{
			/* +Inf / -Inf */
			grp->row_count = 2;
			em->count_nonnull = 2;
			em->flags |= SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN;
			em->special = 2;
			em->u.f.sum_hi = INFINITY;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = -INFINITY;
			em->u.f.max_f = INFINITY;
		}
		else if (i % 16 == 4)
		{
			/* Multi-row with non-zero Kahan sum_lo */
			grp->row_count = 3;
			em->count_nonnull = 3;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = 0.6000000000000001;
			em->u.f.sum_lo = -2.7755575615628914e-17;
			em->u.f.min_f = 0.1;
			em->u.f.max_f = 0.3;
		}
		else if (i % 4 == 0)
		{
			/* Uniform multi-row (min == max, sum_lo == 0) */
			double		v = (double) (5 + (i % 6));

			grp->row_count = 3;
			em->count_nonnull = 3;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = v * 3.0;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = v;
			em->u.f.max_f = v;
		}
		else
		{
			/* Singleton exact integer */
			double		v = (i % 10 == 0) ? 0.0 : (double) (4 + (i % 7));

			grp->row_count = 1;
			em->count_nonnull = 1;
			em->flags |= SIFT_PM_HAS_NONNAN;
			em->u.f.sum_hi = v;
			em->u.f.sum_lo = 0.0;
			em->u.f.min_f = v;
			em->u.f.max_f = v;
		}
		eb->n[i % SIFT_PAG_NBINS] = (uint32) grp->row_count;

		/* Mostly fact == elem, with some fact != elem cells */
		if (i % 19 == 5)
		{
			*(uint64 *) sift_pag_fact_count(&cd, grp) = 1;
			fm->count_nonnull = 1;
			fm->flags = SIFT_PM_IS_FLOAT | SIFT_PM_HAS_NONNAN;
			fm->u.f.sum_hi = 6.5;
			fm->u.f.sum_lo = 0.0;
			fm->u.f.min_f = 6.5;
			fm->u.f.max_f = 6.5;
			fb->n[2] = 1;
		}
		else
		{
			*(uint64 *) sift_pag_fact_count(&cd, grp) = grp->row_count;
			*fm = *em;
			*fb = *eb;
		}
		ee->hash[0] = (i % 3 == 0) ? h0 : ((i % 3 == 1) ? h1 : h2);
		ee->cnt[0] = (uint32) grp->row_count;
		nn[0] = (i == 0) ? 0u : ee->cnt[0];
		if (i % 5 == 0)
		{
			ee->hash[1] = h1;
			ee->cnt[1] = 2;
			nn[1] = 2;
		}
	}

	/* 2. Old-layout PAG2 v8 compatibility: decode legacy AoS float MEAS + CODEC_RAW FACT */
	build_legacy_v8_soa_slice(&cd, raw.data, n, false, &legacy_wire);
	SIFT_CHECK(sift_preagg_soa_gran_unpack_into(&cd, legacy_wire.data, legacy_wire.len, &decoded, &ncells));
	SIFT_CHECK(ncells == n);
	SIFT_CHECK(memcmp(decoded.data, raw.data, (size_t) n * csize) == 0);

	/* 3. New columnar PAG2 v8 layout: exact bit-for-bit round-trip */
	sift_preagg_soa_gran_pack(&cd, raw.data, n, &new_wire);
	SIFT_CHECK(new_wire.len < legacy_wire.len / 2u);
	decoded.len = 0;
	ncells = 0;
	SIFT_CHECK(sift_preagg_soa_gran_unpack_into(&cd, new_wire.data, new_wire.len, &decoded, &ncells));
	SIFT_CHECK(ncells == n);
	SIFT_CHECK(memcmp(decoded.data, raw.data, (size_t) n * csize) == 0);

	/* 4. Projected decode with lazy fact projection:
	 *    (a) need_fact=true with meas_mask=0, need_bins=false skips fact measures & bins
	 *        while decoding fact_count and fact_enum;
	 *    (b) need_fact=true with meas_mask=1, need_bins=true resolves aliased/mixed elem streams. */
	{
		SiftPreaggReadSpec spec;
		SiftPreaggMeasure def_fm;
		SiftPreaggBins zero_fb;
		void	   *proj_cells = NULL;
		uint32		pnc = 0;

		memset(&def_fm, 0, sizeof(def_fm));
		def_fm.flags = SIFT_PM_IS_FLOAT;
		memset(&zero_fb, 0, sizeof(zero_fb));

		memset(&spec, 0, sizeof(spec));
		spec.dim_mask = 1u;
		spec.need_fact = true;
		SIFT_CHECK(sift_preagg_soa_gran_unpack_projected(&cd, new_wire.data, new_wire.len, &spec,
														 &proj_cells, NULL, &pnc, NULL));
		SIFT_CHECK(pnc == n && proj_cells != NULL);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *exp = sift_pag_group(&cd, raw.data, i);
			const SiftPreaggGroupHdr *got = sift_pag_group(&cd, proj_cells, i);

			SIFT_CHECK(*sift_pag_fact_count(&cd, got) == *sift_pag_fact_count(&cd, exp));
			SIFT_CHECK(memcmp(sift_pag_fact_meas(&cd, got, 0), &def_fm, sizeof(SiftPreaggMeasure)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_bins(&cd, got), &zero_fb, sizeof(SiftPreaggBins)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum(&cd, got), sift_pag_fact_enum(&cd, exp), sizeof(SiftPreaggElemEnum)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum_nn(&cd, got), sift_pag_fact_enum_nn(&cd, exp), SIFT_PAG_ENUM_SLOTS * sizeof(uint32)) == 0);
		}
		pfree(proj_cells);

		proj_cells = NULL;
		pnc = 0;
		spec.meas_mask = 1u;
		spec.need_bins = true;
		SIFT_CHECK(sift_preagg_soa_gran_unpack_projected(&cd, new_wire.data, new_wire.len, &spec,
														 &proj_cells, NULL, &pnc, NULL));
		SIFT_CHECK(pnc == n && proj_cells != NULL);
		for (uint32 i = 0; i < n; i++)
		{
			const SiftPreaggGroupHdr *exp = sift_pag_group(&cd, raw.data, i);
			const SiftPreaggGroupHdr *got = sift_pag_group(&cd, proj_cells, i);

			SIFT_CHECK(*sift_pag_fact_count(&cd, got) == *sift_pag_fact_count(&cd, exp));
			SIFT_CHECK(memcmp(sift_pag_fact_meas(&cd, got, 0), sift_pag_fact_meas(&cd, exp, 0), sizeof(SiftPreaggMeasure)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_bins(&cd, got), sift_pag_fact_bins(&cd, exp), sizeof(SiftPreaggBins)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum(&cd, got), sift_pag_fact_enum(&cd, exp), sizeof(SiftPreaggElemEnum)) == 0);
			SIFT_CHECK(memcmp(sift_pag_fact_enum_nn(&cd, got), sift_pag_fact_enum_nn(&cd, exp), SIFT_PAG_ENUM_SLOTS * sizeof(uint32)) == 0);
		}
		pfree(proj_cells);
	}

	/* 5. Truncated new_wire must fail cleanly without crashing or leaking */
	for (uint64 cut = 1; cut < new_wire.len; cut += Max((uint64) 1, new_wire.len / 23u))
	{
		UnpackIntoArgs args = {
			.cd = &cd,
			.wire = new_wire.data,
			.wlen = cut,
			.decoded = &decoded,
			.ncells = &ncells,
			.ok = true,
		};

		decoded.len = 0;
		ncells = 0;
		SIFT_CHECKF(!pgshim_try(unpack_into_try, &args) && pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED,
					"cut=%llu ok=%d sqlstate=%d msg=%s",
					(unsigned long long) cut, args.ok, pgshim_sqlstate, pgshim_errmsg);
	}

	sift_part_buf_free(&raw);
	sift_part_buf_free(&legacy_wire);
	sift_part_buf_free(&new_wire);
	sift_part_buf_free(&decoded);
	pgshim_reset();
}

/* A sorted dimension with a narrow range (days of a block, a few cells a day) is delta-coded at one bit a cell */
static void
test_soa_sorted_narrow_vec_delta(void)
{
	const uint32 n = 512;
	uint64		vals[512];
	uint64		got[512];
	SiftPartBuf enc = {0};
	uint8		codec;

	for (uint32 i = 0; i < n; i++)
		vals[i] = 19800 + i / 3;
	codec = sift_soa_encode_u64(vals, n, true, false, &enc);
	SIFT_CHECK(codec == SIFT_SOA_CODEC_DELTA_FOR);
	SIFT_CHECK(enc.len <= n / 8 + 8);
	SIFT_CHECK(sift_soa_decode_u64(codec, (const uint8 *) enc.data, (uint32) enc.len, n, true, got));
	SIFT_CHECK(memcmp(got, vals, sizeof(vals)) == 0);
	sift_part_buf_free(&enc);
	pgshim_reset();
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_preagg_off_max] = SIFT_PREAGG_MAX_OFF;
	pgshim_keep();
	test_soa_v8_float_fact_compat();
	test_soa_sorted_narrow_vec_delta();
	printf("preagg v2_soa_fact: v8 SoA float/fact columnar encoding matches the legacy slice, truncated input fails, "
		   "sorted narrow vectors are delta-coded\n");
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_col_stats_open(void) { pgshim_unreached("sift_col_stats_open"); }
void sift_defaults_decode(void) { pgshim_unreached("sift_defaults_decode"); }
void sift_defaults_free(void) { pgshim_unreached("sift_defaults_free"); }
void sift_defaults_status_text(void) { pgshim_unreached("sift_defaults_status_text"); }
const char *sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules) { pgshim_unreached("sift_deps_sec_validate"); }
void sift_derived_list_decode(void) { pgshim_unreached("sift_derived_list_decode"); }
void sift_key_marks_verify(void) { pgshim_unreached("sift_key_marks_verify"); }
void sift_lookup_raw_decode(void) { pgshim_unreached("sift_lookup_raw_decode"); }
void sift_lookup_route_validate(void) { pgshim_unreached("sift_lookup_route_validate"); }
const char *sift_mstats_open(const void *blob, uint64 len, uint16 ncols, uint32 ngranules, SiftMStats *ms) { pgshim_unreached("sift_mstats_open"); }
void sift_preagg_cell_counts_validate(void) { pgshim_unreached("sift_preagg_cell_counts_validate"); }
