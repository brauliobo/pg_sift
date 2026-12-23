/*
 * col/f2/cube/dayblock_sparse.c - sparse DayBlock and key-packed DayBlock codec. Portable (core/host.h only).
 */
/* check-memory: allow-allocs day/year accumulators are bounded by build memory budget and flushed/spilled */
#include "core/host.h"

#include "col/compress.h"
#include "col/f2/cube/dayblock_int.h"

static inline bool
leaf_sum_f_is_zero(double v)
{
	uint64		bits;

	memcpy(&bits, &v, sizeof(bits));
	return bits == 0;
}

static inline bool bins_zero5(const uint64 b[5]) { return (b[0] | b[1] | b[2] | b[3] | b[4]) == 0; }
static inline bool bins_at_most_one5(const uint64 b[5]) { return b[0] <= 1 && b[1] <= 1 && b[2] <= 1 && b[3] <= 1 && b[4] <= 1 && (b[0] + b[1] + b[2] + b[3] + b[4]) <= 1; }

static bool
day_is_singleton(const SiftScopeDayTable *dt, uint32 idx, uint64 *time_off_out, bool *all_normal_out)
{
	const SiftScopeDayEntry *de = &dt->e[idx];
	const SiftScopeShape *sh = &dt->shape;
	const SiftScopeLeafAgg *leaf = sh->nmeas > 0 ? dt->meas + (Size) de->slot * sh->nmeas : NULL;
	int64		dstart,
				dend;
	bool		all_norm = true;

	if (de->row_count != 1 || !de->has_time || de->time_min != de->time_max ||
		de->time_nn != 1 || de->time_min_cnt != 1 || de->time_max_cnt != 1 ||
		sh->nmeas > SIFT_SCOPE_MEAS_CAP)
		return false;
	dstart = sift_scope_day_start(de->day_id);
	dend = sift_scope_day_end(de->day_id);
	if (de->time_min < dstart || de->time_min >= dend)
		return false;
	for (uint32 m = 0; m < sh->nmeas; m++)
	{
		const SiftScopeLeafAgg *l = &leaf[m];
		const bool	is_flt = sift_mm_test(sh->float_meas, m);
		const bool	is_bin = sift_mm_test(sh->bin_meas, m);
		const uint16 base_flags = (is_flt ? SIFT_SLA_FLOAT : 0) | (is_bin ? SIFT_SLA_BINS : 0);

		if (l->zflags & SIFT_SLA_SKIP)
		{
			if (l->zflags != (base_flags | SIFT_SLA_SKIP) || l->nnull != 0 || l->min != 0 || l->max != 0 ||
				l->sum != 0 || l->min_cnt != 0 || l->max_cnt != 0 || !leaf_sum_f_is_zero(l->sum_f) || !bins_zero5(l->bin_n))
				return false;
			all_norm = false;
			continue;
		}
		if (l->zflags != base_flags)
			return false;
		if (l->nnull == 1)
		{
			if (l->min != 0 || l->max != 0 || l->sum != 0 || l->min_cnt != 0 || l->max_cnt != 0 ||
				!leaf_sum_f_is_zero(l->sum_f) || !bins_zero5(l->bin_n))
				return false;
			all_norm = false;
			continue;
		}
		if (l->nnull != 0 || l->min != l->max || l->min_cnt != 1 || l->max_cnt != 1)
			return false;
		if (is_flt)
		{
			double		x,
						s = 0.0;

			memcpy(&x, &l->min, sizeof(x));
			s += x;
			if (l->sum != 0 || memcmp(&l->sum_f, &s, sizeof(s)) != 0)
				return false;
		}
		else if (l->sum != (SiftCI128_a8) l->min || !leaf_sum_f_is_zero(l->sum_f))
			return false;
		if (is_bin ? !bins_at_most_one5(l->bin_n) : !bins_zero5(l->bin_n))
			return false;
	}
	if (time_off_out != NULL)
		*time_off_out = (uint64) (de->time_min - dstart);
	if (all_normal_out != NULL)
		*all_normal_out = all_norm;
	return true;
}

uint8
sift_dayblock_sparse_analyze(const SiftScopeDayTable *dt, uint32 start, uint32 nentries)
{
	uint8		vf = SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_ALL_NORMAL;

	if (sift_mm_any(dt->shape.bin_meas))
		vf |= SP_HAS_BINS;
	if (sift_mm_any(dt->shape.float_meas))
		vf |= SP_HAS_FLOATS;
	if (dt->shape.minmax)
		vf |= SP_MINMAX;
	for (uint32 i = 0; i < nentries; i++)
	{
		uint64		toff = 0;
		bool		an = true;

		if (!day_is_singleton(dt, start + i, &toff, &an))
		{
			vf &= ~SP_ALL_SINGLETON;
			continue;
		}
		if (toff != 0)
			vf &= ~SP_ALL_MIDNIGHT;
		if (!an)
			vf &= ~SP_ALL_NORMAL;
	}
	return vf;
}

void
sift_dayblock_sparse_write_header(StringInfo out, const SiftScopeShape *sh, uint8 vf)
{
	wire_put_u8(out, vf);
	wire_put_var(out, sh->nmeas);
	if (vf & SP_HAS_FLOATS)
		wire_put_mm(out, sh->float_meas, sh->nmeas);
	if (vf & SP_HAS_BINS)
		wire_put_mm(out, sh->bin_meas, sh->nmeas);
}

void
sift_dayblock_sparse_write_day(StringInfo out, const SiftScopeDayTable *dt, uint32 idx, uint8 vf)
{
	uint64		toff = 0;
	bool		an = true;

	if (!day_is_singleton(dt, idx, &toff, &an))
	{
		StringInfoData cb;

		SIFT_INVARIANT(!(vf & SP_ALL_SINGLETON), "dayblock sparse: non-singleton in all-singleton block");
		wire_put_u8(out, 1);
		initStringInfo(&cb);
		sift_sday_write_cube(dt, idx, &cb);
		wire_put_var(out, cb.len);
		appendBinaryStringInfo(out, cb.data, cb.len);
		pfree(cb.data);
		return;
	}
	if (!(vf & SP_ALL_SINGLETON))
		wire_put_u8(out, 0);
	if (!(vf & SP_ALL_MIDNIGHT))
		wire_put_var(out, toff);
	{
		const SiftScopeDayEntry *de = &dt->e[idx];
		const SiftScopeShape *sh = &dt->shape;
		const SiftScopeLeafAgg *leaf = sh->nmeas > 0 ? dt->meas + (Size) de->slot * sh->nmeas : NULL;

		if (!(vf & SP_ALL_NORMAL) && sh->nmeas > 0)
		{
			uint8		stat[(SIFT_SCOPE_MEAS_CAP + 3) / 4] = {0};
			uint32		nstat = (sh->nmeas + 3) / 4;

			for (uint32 m = 0; m < sh->nmeas; m++)
			{
				uint8		code = (leaf[m].zflags & SIFT_SLA_SKIP) ? 2 : (leaf[m].nnull > 0 ? 1 : 0);

				stat[m >> 2] |= (uint8) (code << ((m & 3) * 2));
			}
			appendBinaryStringInfo(out, (const char *) stat, (int) nstat);
		}
		for (uint32 m = 0; m < sh->nmeas; m++)
		{
			const SiftScopeLeafAgg *l = &leaf[m];

			if ((l->zflags & SIFT_SLA_SKIP) || l->nnull > 0)
				continue;
			if (sift_mm_test(sh->float_meas, m))
				appendBinaryStringInfo(out, (const char *) &l->min, sizeof(int64));
			else
				wire_put_var(out, wire_zig(l->min));
			if (sift_mm_test(sh->bin_meas, m))
			{
				uint8		bi = 5;

				for (uint8 b = 0; b < 5; b++)
					if (l->bin_n[b] == 1)
					{
						bi = b;
						break;
					}
				wire_put_u8(out, bi);
			}
		}
	}
}

bool
sift_dayblock_sparse_read_header(WireCur *c, SiftScopeShape *sh, uint8 *vf_out)
{
	uint8		vf = wire_get_u8(c);
	uint64		nmeas;
	SiftMeasMask fmask = SIFT_MM_ZERO,
				bmask = SIFT_MM_ZERO;

	memset(sh, 0, sizeof(*sh));
	if (c->bad || (vf & ~SP_KNOWN) != 0)
	{
		c->bad = true;
		return false;
	}
	nmeas = wire_get_var(c);
	if (c->bad || nmeas > SIFT_SCOPE_MEAS_CAP)
	{
		c->bad = true;
		return false;
	}
	if (vf & SP_HAS_FLOATS)
		fmask = wire_get_mm(c, (uint32) nmeas);
	if (vf & SP_HAS_BINS)
		bmask = wire_get_mm(c, (uint32) nmeas);
	if (c->bad ||
		sift_mm_any(sift_mm_andnot(sift_mm_or(fmask, bmask), sift_mm_low_bits((uint32) nmeas))))
	{
		c->bad = true;
		return false;
	}
	sh->nmeas = (uint16) nmeas;
	sh->float_meas = fmask;
	sh->bin_meas = bmask;
	sh->minmax = (vf & SP_MINMAX) != 0;
	*vf_out = vf;
	return true;
}

bool
sift_dayblock_sparse_read_day(WireCur *c, const SiftScopeShape *sh, uint8 vf, int32 day_id, bool want, SiftScopeCubeAcc *cube_out)
{
	uint64		toff = 0;
	uint8		stat[(SIFT_SCOPE_MEAS_CAP + 3) / 4] = {0};

	if (!(vf & SP_ALL_SINGLETON))
	{
		uint8		kind = wire_get_u8(c);

		if (c->bad || kind > 1)
		{
			c->bad = true;
			return false;
		}
		if (kind == 1)
		{
			uint64		clen = wire_get_var(c);

			if (c->bad || clen > (uint64) (c->end - c->p))
			{
				c->bad = true;
				return false;
			}
			if (want && !sift_scube_read(c->p, (uint32) clen, cube_out))
			{
				c->bad = true;
				return false;
			}
			c->p += clen;
			return true;
		}
	}
	if (!(vf & SP_ALL_MIDNIGHT))
	{
		toff = wire_get_var(c);
		if (c->bad || toff >= (uint64) SIFT_AGG_USECS_PER_DAY)
		{
			c->bad = true;
			return false;
		}
	}
	if (!(vf & SP_ALL_NORMAL) && sh->nmeas > 0)
	{
		uint32		nstat = (sh->nmeas + 3) / 4;

		wire_get_bytes(c, stat, nstat);
		if (c->bad)
			return false;
		for (uint32 m = sh->nmeas; m < nstat * 4; m++)
			if (((stat[m >> 2] >> ((m & 3) * 2)) & 3) != 0)
			{
				c->bad = true;
				return false;
			}
	}
	{
		const int64 dstart = sift_scope_day_start(day_id);
		const int64 dend = sift_scope_day_end(day_id);

		if (dstart >= dend || toff >= (uint64) (dend - dstart))
		{
			c->bad = true;
			return false;
		}
		if (want)
		{
			int64		ts = dstart + (int64) toff;

			sift_scube_init(cube_out, *sh);
			cube_out->row_count = 1;
			cube_out->has_time = true;
			cube_out->time_min = ts;
			cube_out->time_max = ts;
			cube_out->time_nn = 1;
			cube_out->time_min_cnt = 1;
			cube_out->time_max_cnt = 1;
		}
	}
	for (uint32 m = 0; m < sh->nmeas; m++)
	{
		uint8		code = (vf & SP_ALL_NORMAL) ? 0 : ((stat[m >> 2] >> ((m & 3) * 2)) & 3);
		SiftScopeLeafAgg *l = want ? &cube_out->leaf[m] : NULL;

		if (code == 3)
		{
			c->bad = true;
			break;
		}
		if (code == 1)
		{
			if (want)
				l->nnull = 1;
			continue;
		}
		if (code == 2)
		{
			if (want)
				l->zflags |= SIFT_SLA_SKIP;
			continue;
		}
		if (sift_mm_test(sh->float_meas, m))
		{
			int64		bits = 0;

			wire_get_bytes(c, &bits, sizeof(bits));
			if (c->bad)
				break;
			if (want)
			{
				double		x;

				memcpy(&x, &bits, sizeof(x));
				l->min = l->max = bits;
				l->min_cnt = l->max_cnt = 1;
				l->sum_f = 0.0;
				sift_scube_leaf_add_f(l, x);
			}
		}
		else
		{
			int64		v = wire_unzig(wire_get_var(c));

			if (c->bad)
				break;
			if (want)
			{
				l->min = l->max = v;
				l->sum = (SiftCI128_a8) v;
				l->min_cnt = l->max_cnt = 1;
			}
		}
		if (sift_mm_test(sh->bin_meas, m))
		{
			uint8		bi = wire_get_u8(c);

			if (c->bad || bi > 5)
			{
				c->bad = true;
				break;
			}
			if (want && bi < 5)
				l->bin_n[bi] = 1;
		}
	}
	if (c->bad && want)
		sift_scube_free(cube_out);
	return !c->bad;
}


bool
sift_dayblock_pack_key(uint32 key_ord, const SiftScopeDayTable *dt, StringInfo out_buf, SiftScopeDayBlockEntry *entry)
{
	int32		first_mid,
				last_mid;
	int64		span;
	uint32		nmonths = 0,
				i = 0;
	uint8		vf;
	StringInfoData raw;
	char	   *packed = NULL;
	Size		clen = 0,
				stored;

	if (sift_test_scope_force_dense || dt == NULL || dt->n == 0)
		return false;
	first_mid = sift_scope_month_of(sift_scope_day_start(dt->e[0].day_id));
	last_mid = sift_scope_month_of(sift_scope_day_start(dt->e[dt->n - 1].day_id));
	span = (int64) last_mid - (int64) first_mid;
	if (span < 0 || span > UINT32_MAX)
		return false;
	for (uint32 k = 0; k < dt->n;)
	{
		int32		mid = sift_scope_month_of(sift_scope_day_start(dt->e[k].day_id));

		nmonths++;
		k++;
		while (k < dt->n && sift_scope_month_of(sift_scope_day_start(dt->e[k].day_id)) == mid)
			k++;
	}
	if (nmonths <= 1)
		return false;
	vf = sift_dayblock_sparse_analyze(dt, 0, dt->n);
	initStringInfo(&raw);
	sift_dayblock_sparse_write_header(&raw, &dt->shape, vf);
	wire_put_var(&raw, nmonths);
	{
		int32		prev_mid = first_mid;

		while (i < dt->n)
		{
			const int32 mid = sift_scope_month_of(sift_scope_day_start(dt->e[i].day_id));
			const int32 mstart = sift_scope_day_of(sift_scope_month_start(mid));
			uint32		j = i,
						mask = 0;

			while (j < dt->n && sift_scope_month_of(sift_scope_day_start(dt->e[j].day_id)) == mid)
			{
				const int32 d = dt->e[j].day_id - mstart;

				SIFT_INVARIANT(d >= 0 && d < 31, "dayblock: day %d outside month %d", dt->e[j].day_id, mid);
				mask |= UINT32_C(1) << d;
				j++;
			}
			if (i > 0)
				wire_put_var(&raw, (uint64) ((int64) mid - (int64) prev_mid - 1));
			wire_put_var(&raw, mask);
			for (uint32 k = i; k < j; k++)
				sift_dayblock_sparse_write_day(&raw, dt, k, vf);
			if (raw.len > SIFT_DAYBLOCK_KEY_PACK_MAX_RAW)
			{
				pfree(raw.data);
				return false;
			}
			prev_mid = mid;
			i = j;
		}
	}
	sift_dayblock_compress_buf(&raw, &packed, &clen);
	stored = packed != NULL ? clen : (Size) raw.len;
	*entry = (SiftScopeDayBlockEntry) {
		.key_ord = key_ord,
		.month_id = first_mid,
		.day_mask = (uint32) span,
		.len = (uint32) stored,
		.off = 0,
		.raw_len = (uint32) raw.len,
		.flags = SIFT_DAYBLOCK_KEY_PACK | (packed != NULL ? SIFT_DAYBLOCK_LZ4 : 0)
	};
	appendBinaryStringInfo(out_buf, packed != NULL ? packed : raw.data, (int) stored);
	if (packed != NULL)
		pfree(packed);
	pfree(raw.data);
	return true;
}

/* LZ4 expands a byte to at most 255 (a run): a block that claims more holds a damaged length, not a bigger allocation */


static bool
sparse_read_key_month_hdr(WireCur *c, uint64 mi, int64 *cur_mid, uint64 *mask64)
{
	if (mi > 0)
	{
		uint64		dm = wire_get_var(c);

		if (c->bad || dm > (uint64) INT32_MAX || *cur_mid + 1 + (int64) dm > INT32_MAX)
		{
			c->bad = true;
			return false;
		}
		*cur_mid += 1 + (int64) dm;
	}
	*mask64 = wire_get_var(c);
	if (c->bad || *mask64 == 0 || (*mask64 >> 31) != 0)
	{
		c->bad = true;
		return false;
	}
	return true;
}

bool
sift_dayblock_sparse_merge_day(WireCur *c, const SiftScopeShape *sh, uint8 vf, int32 day_id, SiftScopeDayTable *dst)
{
	SiftScopeCubeAcc cube;

	if (!sift_dayblock_sparse_read_day(c, sh, vf, day_id, true, &cube))
		return false;
	if (dst->cap != 0 && !sift_scope_shape_compatible(&dst->shape, &cube.shape))
	{
		sift_scube_free(&cube);
		c->bad = true;
		return false;
	}
	sift_sday_merge_cube(dst, cube.shape, day_id, &cube, NULL);
	sift_scube_free(&cube);
	return true;
}

static bool
sparse_key_open(WireCur *c, const SiftScopeDayBlockEntry *entry, SiftScopeShape *sh, uint8 *vf, uint64 *nmonths, int64 *cur_mid)
{
	if (!sift_dayblock_sparse_read_header(c, sh, vf))
		return false;
	*nmonths = wire_get_var(c);
	if (c->bad || *nmonths == 0)
	{
		c->bad = true;
		return false;
	}
	*cur_mid = entry->month_id;
	return true;
}

bool
sift_dayblock_sparse_key_walk(const char *bytes, const SiftScopeDayBlockEntry *entry, int32 lo_day, int32 hi_day,
				SiftScopeCubeAcc *out, bool *any, bool per_day, SiftScopeDayTable *dst)
{
	char	   *raw_buf = NULL;
	WireCur		c;
	SiftScopeShape sh;
	uint8		vf;
	uint64		nmonths;
	int64		cur_mid;

	if ((entry->flags & ~SIFT_DAYBLOCK_KNOWN) != 0 || !(entry->flags & SIFT_DAYBLOCK_KEY_PACK))
		return false;
	if (!sift_dayblock_raw(bytes, entry, &raw_buf))
		return false;
	wire_cur(&c, raw_buf != NULL ? raw_buf : bytes, entry->raw_len);
	if (sparse_key_open(&c, entry, &sh, &vf, &nmonths, &cur_mid))
	{
		for (uint64 mi = 0; mi < nmonths && !c.bad; mi++)
		{
			uint64		mask64;
			int32		mstart;

			if (!sparse_read_key_month_hdr(&c, mi, &cur_mid, &mask64))
				break;
			mstart = sift_scope_day_of(sift_scope_month_start((int32) cur_mid));
			for (uint32 d = 0; d < 31 && !c.bad; d++)
			{
				const int32 day_id = mstart + (int32) d;

				if (!((mask64 >> d) & 1))
					continue;
				if (dst != NULL)
				{
					if (!sift_dayblock_sparse_merge_day(&c, &sh, vf, day_id, dst))
						break;
				}
				else
				{
					const bool	want = day_id >= lo_day && day_id <= hi_day;
					const int32 at = (per_day && want) ? day_id - lo_day : 0;
					SiftScopeCubeAcc day_cube;

					if (!sift_dayblock_sparse_read_day(&c, &sh, vf, day_id, want, &day_cube))
						break;
					if (want && !sift_dayblock_put(&out[at], &any[at], &day_cube))
					{
						c.bad = true;
						break;
					}
				}
			}
		}
	}
	if (raw_buf != NULL)
		pfree(raw_buf);
	return !c.bad && c.p == c.end;
}

bool
sift_dayblock_unpack_key_range(const char *bytes, const SiftScopeDayBlockEntry *entry, int32 lo_day, int32 hi_day,
							   SiftScopeCubeAcc *out, bool *any, bool per_day)
{
	return sift_dayblock_sparse_key_walk(bytes, entry, lo_day, hi_day, out, any, per_day, NULL);
}

void
sift_dayblock_lz4_wrap_write_alg(const StringInfoData *raw, uint8 alg_base, StringInfo out)
{
	Size		clen = 0;
	char	   *packed = NULL;
	uint8		alg = alg_base;

	if (raw->len >= 128 && sift_scope_inner_lz4())
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_LZ4, raw->len);

		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw->data, raw->len, packed, cap);
	}
	if (clen > 0 && clen < (Size) raw->len)
	{
		uint32		rlen = raw->len;

		alg = (uint8) (alg_base + 1);
		wire_put_u8(out, alg);
		appendBinaryStringInfo(out, (char *) &rlen, sizeof(rlen));
		appendBinaryStringInfo(out, packed, (int) clen);
	}
	else
	{
		wire_put_u8(out, alg);
		appendBinaryStringInfo(out, raw->data, raw->len);
	}
	if (packed != NULL)
		pfree(packed);
}


bool
sift_dayblock_lz4_wrap_read_ex(const char *bytes, uint32 len, char **raw_out, uint32 *raw_len, bool *owned, bool *is_sparse)
{
	uint8		alg;
	uint32		rlen;
	char	   *raw;

	*owned = false;
	if (is_sparse != NULL)
		*is_sparse = false;
	if (len < 1)
		return false;
	alg = (uint8) bytes[0];
	if (alg == 0 || (is_sparse != NULL && alg == 2))
	{
		if (is_sparse != NULL)
			*is_sparse = (alg == 2);
		*raw_out = (char *) bytes + 1;
		*raw_len = len - 1;
		return true;
	}
	if ((alg != 1 && !(is_sparse != NULL && alg == 3)) || len < 5)
		return false;
	if (is_sparse != NULL)
		*is_sparse = (alg == 3);
	sift_colz_require(SIFT_CC_ALG_LZ4, "cube dayblock");
	memcpy(&rlen, bytes + 1, sizeof(rlen));
	if (rlen == 0 || rlen / 255 > len - 5 || !AllocSizeIsValid(rlen))
		return false;
	raw = palloc(rlen);
	if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, bytes + 5, len - 5, raw, rlen))
	{
		pfree(raw);
		return false;
	}
	*raw_out = raw;
	*raw_len = rlen;
	*owned = true;
	return true;
}

