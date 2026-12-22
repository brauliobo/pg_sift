/* check-memory: allow-allocs per-granule column digest arrays are bounded by column count and compaction granule count */
/*
 * col/f2/compact/col_digest.c - Format 2.5 Bit 58 (SIFT_F25_COL_LINEAGE_DIGEST)
 * per-column 128-bit content digests and rewritten-granule lineage matching.
 */
#include "core/host.h"
#include "common/hashfn.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/meta.h"
#include "col/f2/part/granule_state.h"
#include "col/f2/store/store.h"
#include "core/f2/col_delta/col_delta.h"

bool
sift_col_lineage_write_allowed(Relation rel)
{
	return rel != NULL &&
		sift_f24_ext_write_allowed() &&
		sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4;
}

static inline void
digest_mix(uint64 *h0, uint64 *h1, const void *data, int len)
{
	*h0 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h0));
	*h1 = DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, len, *h1));
}

static bool
digest_one_col(const SiftColIn *cols, int c, int nrows, int16 attnum, SiftTransformColDigest *out)
{
	const SiftColIn *col = &cols[c];
	const int	nv = nrows;
	uint64		h0 = SIFT_GSTATE_HASH_SEED0 ^ ((uint64) (uint16) attnum * UINT64CONST(0x9e3779b97f4a7c15));
	uint64		h1 = SIFT_GSTATE_HASH_SEED1 ^ ((uint64) nrows << 32 | (uint64) (uint32) nv);
	const uint8 kind_byte = (uint8) col->kind;

	if (col->group1 > 0 || col->eoff != NULL)
		return false;
	if (col->tag != NULL)
		for (int r = 0; r < nv; r++)
			if (col->tag[r] != 0)
				return false;
	digest_mix(&h0, &h1, &kind_byte, 1);
	if (nv > 0)
	{
		if (col->isnull != NULL)
			digest_mix(&h0, &h1, col->isnull, nv);
		if (col->kind == SIFT_CELL_INT)
		{
			if (col->i == NULL)
				return false;
			if (col->isnull == NULL)
				digest_mix(&h0, &h1, col->i, nv * (int) sizeof(int64));
			else
				for (int r = 0; r < nv; r++)
				{
					int64		v = col->isnull[r] ? 0 : col->i[r];

					digest_mix(&h0, &h1, &v, (int) sizeof(v));
				}
		}
		else if (col->kind == SIFT_CELL_F8)
		{
			if (col->f == NULL)
				return false;
			if (col->isnull == NULL)
				digest_mix(&h0, &h1, col->f, nv * (int) sizeof(double));
			else
				for (int r = 0; r < nv; r++)
				{
					double		v = col->isnull[r] ? 0.0 : col->f[r];

					digest_mix(&h0, &h1, &v, (int) sizeof(v));
				}
		}
		else if (col->kind == SIFT_CELL_STR)
		{
			if (col->s == NULL || col->slen == NULL)
				return false;
			for (int r = 0; r < nv; r++)
			{
				if (col->isnull != NULL && col->isnull[r])
					continue;
				uint32		len = col->slen[r];

				digest_mix(&h0, &h1, &len, (int) sizeof(len));
				if (len > 0 && col->s[r] != NULL)
					digest_mix(&h0, &h1, col->s[r], (int) len);
			}
		}
		else
			return false;
	}
	if (h0 == 0 && h1 == 0)
		h0 = 1;
	*out = (SiftTransformColDigest) {
		.attnum = attnum,
		.hash_lo = h0,
		.hash_hi = h1
	};
	return true;
}

SiftTransformColDigest *
sift_col_digest_cols(Relation rel, const SiftColIn *cols, int ncols, int nrows)
{
	const SiftF2Store *store = sift_f2_store_open(rel);
	SiftTransformColDigest *out;

	if (store == NULL || cols == NULL || ncols <= 0)
		return NULL;
	out = palloc0_array(SiftTransformColDigest, ncols);
	for (int c = 0; c < ncols; c++)
	{
		int16		att = c < store->ncols ? sift_f2_delta_attnum(store, c) : (int16) (c + 1);

		if (!digest_one_col(cols, c, nrows, att, &out[c]))
		{
			pfree(out);
			return NULL;
		}
	}
	return out;
}

SiftTransformColDigest *
sift_col_digest_rowbuf(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec)
{
	SiftColIn  *cols;
	SiftRows	rows;
	SiftTransformColDigest *out;

	if (rb == NULL || rb->n <= 0 || spec == NULL || spec->ncols <= 0)
		return NULL;
	cols = palloc0_array(SiftColIn, spec->ncols);
	rows = sift_rowbuf_rows(rb, cols, spec);
	out = sift_col_digest_cols(rel, rows.cols, spec->ncols, rb->n);
	pfree(cols);
	return out;
}

void
sift_hybrid_match_col_lineage(const SiftHybridCtx *hx, const SiftHybClassItem *items, uint32 total,
							  int64 epoch_id, SiftHybridOutGran *out, uint32 ng)
{
	const int	nc = hx->spec->ncols;
	const uint8 kb = hx->km_spec.key_bytes;
	bool	   *used;

	if (hx->draft == NULL || nc <= 0 || ng == 0 || total == 0)
		return;
	used = palloc0_array(bool, total);
	for (uint32 g = 0; g < ng; g++)
	{
		int			match = -1;

		if (out[g].is_pass || out[g].out_col_digests == NULL || out[g].gd.nrows == 0)
			continue;
		if (out[g].has_lineage_src)
		{
			for (uint32 i = 0; i < total; i++)
				if (!used[i] && items[i].rewrite && items[i].p == out[g].src_part &&
					items[i].g == out[g].src_g && items[i].src_col_digests != NULL &&
					items[i].src_nrows == out[g].gd.nrows)
				{
					match = (int) i;
					break;
				}
		}
		else
		{
			for (uint32 i = 0; i < total; i++)
			{
				if (used[i] || !items[i].rewrite || items[i].epoch_id != epoch_id ||
					items[i].src_col_digests == NULL || items[i].src_nrows != out[g].gd.nrows)
					continue;
				if (kb > 0 &&
					(memcmp(items[i].lo, out[g].key_hi, kb) > 0 || memcmp(out[g].key_lo, items[i].hi, kb) > 0))
					continue;
				if (match >= 0)
				{
					match = -2;
					break;
				}
				match = (int) i;
			}
		}
		if (match < 0)
			continue;
		{
			const SiftTransformColDigest *sd = items[match].src_col_digests;
			const SiftTransformColDigest *dd = out[g].out_col_digests;
			uint64		diff_bloom = 0;
			int			same_cols = 0;

			for (int c = 0; c < nc; c++)
			{
				if (sd[c].attnum != dd[c].attnum ||
					sd[c].hash_lo != dd[c].hash_lo || sd[c].hash_hi != dd[c].hash_hi)
					diff_bloom |= sift_cd_att_bit(dd[c].attnum);
				else
					same_cols++;
			}
			if (same_cols > 0 && (!out[g].has_lineage_src || diff_bloom != 0))
			{
				used[match] = true;
				out[g].has_col_lineage = true;
				out[g].src_part = items[match].p;
				out[g].src_g = items[match].g;
				out[g].col_diff_bloom = diff_bloom;
			}
		}
	}
	pfree(used);
}

SiftGranuleStateSec *
sift_xform_build_folded_gs(const SiftTransformEventView *ev, uint32 nsrcs, const SiftCompactLineageSrc *srcs)
{
	uint32	   *src_base;
	SiftPartBuf entries = {0};
	SiftPartBuf cols_buf = {0};
	uint64		len = 0;
	SiftGranuleStateSec *sec;

	if (ev == NULL || ev->hdr.version < SIFT_TRANSFORM_VERSION_V2 ||
		!(ev->hdr.flags & SIFT_XFORM_F_COL_LINEAGE) || ev->hdr.nstates == 0)
		return NULL;
	src_base = palloc_array(uint32, Max(nsrcs, 1U));
	for (uint32 i = 0, base = 0; i < nsrcs; i++)
	{
		src_base[i] = base;
		base += srcs[i].ngranules;
	}
	for (uint32 i = 0; i < ev->hdr.nstates; i++)
	{
		const SiftTransformState *st = &ev->states[i];
		uint32		col_off = 0,
					col_count = 0;
		uint32		out_off = (uint32) (cols_buf.len / sizeof(SiftGranuleColDigest));
		SiftGranuleState gs;

		if (!(st->flags & SIFT_XFORM_STATE_GRAN_FOLD))
			continue;
		if (st->src_idx >= nsrcs || st->granule >= srcs[st->src_idx].ngranules)
			continue;
		sift_xform_state_unpack_cols(st->delta_hash_hi, &col_off, &col_count);
		if (col_count == 0 || (uint64) col_off + col_count > ev->ncol_digests)
			continue;
		for (uint32 c = 0; c < col_count; c++)
		{
			SiftGranuleColDigest cd = {
				.attnum = ev->col_digests[col_off + c].attnum,
				.hash_lo = ev->col_digests[col_off + c].hash_lo,
				.hash_hi = ev->col_digests[col_off + c].hash_hi
			};

			sift_part_buf_append(&cols_buf, &cd, sizeof(cd));
		}
		gs = (SiftGranuleState) {
			.slot = src_base[st->src_idx] + st->granule,
			.flags = SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_EXACT_DIGEST |
				(st->dv_gen != 0 ? (SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED) : 0),
			.dv_gen = st->dv_gen,
			.delta_cut = st->delta_cut,
			.hash_lo = st->delta_hash_lo,
			.hash_hi = st->delta_hash_hi,
			.ndead = st->ndead,
			.dv_slice = SIFT_GSTATE_NO_DV_SLICE,
			.col_off = out_off,
			.col_count = col_count
		};
		sift_part_buf_append(&entries, &gs, sizeof(gs));
	}
	pfree(src_base);
	if (entries.len == 0)
	{
		if (cols_buf.data != NULL)
			pfree(cols_buf.data);
		return NULL;
	}
	sec = (SiftGranuleStateSec *) sift_granule_state_serialize_cols(
		(const SiftGranuleState *) entries.data,
		(uint32) (entries.len / sizeof(SiftGranuleState)),
		(const SiftGranuleColDigest *) cols_buf.data,
		(uint32) (cols_buf.len / sizeof(SiftGranuleColDigest)),
		SIFT_GSTATE_HDR_FOLDED, &len);
	pfree(entries.data);
	if (cols_buf.data != NULL)
		pfree(cols_buf.data);
	return sec;
}

uint64
sift_xform_event_gran_bloom(const SiftTransformEventView *ev, uint32 src_idx, uint32 src_granule, bool *found_out)
{
	uint64		bloom = 0;
	bool		found = false;

	if (ev != NULL && ev->hdr.version >= SIFT_TRANSFORM_VERSION_V2 &&
		(ev->hdr.flags & SIFT_XFORM_F_COL_LINEAGE) != 0)
	{
		for (uint32 i = 0; i < ev->hdr.nstates; i++)
		{
			const SiftTransformState *st = &ev->states[i];

			if ((st->flags & (SIFT_XFORM_STATE_GRAN_FOLD | SIFT_XFORM_STATE_COL_LINEAGE)) != 0 &&
				st->src_idx == src_idx && st->granule == src_granule)
			{
				bloom |= st->delta_hash_lo;
				found = true;
			}
		}
	}
	if (found_out != NULL)
		*found_out = found;
	return bloom;
}

uint64 *
sift_xform_init_gran_blooms(const SiftTransformEventView *ev, SiftCompactLineageGran *gmap, uint32 ng)
{
	uint64	   *blooms;

	if (ev == NULL || gmap == NULL || ng == 0 ||
		ev->hdr.version < SIFT_TRANSFORM_VERSION_V2 ||
		!(ev->hdr.flags & SIFT_XFORM_F_COL_LINEAGE))
		return NULL;
	blooms = palloc0_array(uint64, ng);
	for (uint32 g = 0; g < ng; g++)
	{
		bool		found = false;

		if (!(gmap[g].flags & SIFT_CLNG_GRAN_EXACT))
			continue;
		blooms[g] = sift_xform_event_gran_bloom(ev, gmap[g].src_idx, gmap[g].src_granule, &found);
		if (!found && (gmap[g].flags & SIFT_CLNG_GRAN_FOLDED) != 0 &&
			!(gmap[g].flags & SIFT_CLNG_GRAN_COL_LINEAGE))
			gmap[g].flags &= ~SIFT_CLNG_GRAN_FOLDED;
	}
	return blooms;
}

