/*
 * col/f2/cube/opt_stream.c - Format 2.3 physically separate optional cube streams:
 *   SEC_SCOPE_DSET_STREAMS (0x041E) and SEC_SCOPE_LAZY_GROUPS (0x0421).
 *
 * Container layout:
 *   [frame 0..nframes-1 raw payloads]
 *   [pad to 8 bytes]
 *   [uint64 restart_off[nrestarts]]  (byte offset of frame b*256 in payload)
 *   [uint32 frame_len[nframes]]      (parallel length stream)
 *   [SiftScopeOptStreamFooter (32 B)]
 *
 * Portable (core/host.h only).
 */
/* check-memory: allow-allocs frame decode buffers follow one cube's dset (<= SIFT_SCOPE_DSET_CAP) or dim/rollup groups (<= SIFT_SCOPE_DIM_GROUPS) */
#include "core/host.h"

#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/wire.h"
#include "col/f2/cube/extrema_wire.h"

#ifdef SIFT_TESTING
SiftScopeOptStreamStats sift_f2_scope_opt_stats;
#endif

static void
writer_init_one(SiftOptStreamWriter *w, uint32 magic, MemoryContext mcxt, uint64 limit, SiftScopePoolBudget *budget)
{
	memset(w, 0, sizeof(*w));
	w->magic = magic;
	w->mcxt = mcxt;
	w->limit = limit;
	w->budget = budget;
}

static void
writer_activate(SiftOptStreamWriter *w)
{
	if (w->active)
		return;
	sift_scpool_init(&w->payload, w->mcxt, w->limit);
	sift_scpool_init(&w->restarts, w->mcxt, w->limit / 8 > 4096 ? w->limit / 8 : 4096);
	sift_scpool_init(&w->lengths, w->mcxt, w->limit / 4 > 8192 ? w->limit / 4 : 8192);
	if (w->budget != NULL)
	{
		sift_scpool_attach_budget(&w->payload, w->budget);
		sift_scpool_attach_budget(&w->restarts, w->budget);
		sift_scpool_attach_budget(&w->lengths, w->budget);
	}
	w->active = true;
}

static void
writer_close_one(SiftOptStreamWriter *w, bool unwind)
{
	if (!w->active)
		return;
	if (unwind)
	{
		sift_scpool_close_unwind(&w->payload);
		sift_scpool_close_unwind(&w->restarts);
		sift_scpool_close_unwind(&w->lengths);
	}
	else
	{
		sift_scpool_close(&w->payload);
		sift_scpool_close(&w->restarts);
		sift_scpool_close(&w->lengths);
	}
	w->active = false;
}

void
sift_opt_writers_init(SiftOptWriters *w, MemoryContext mcxt, uint64 limit, SiftScopePoolBudget *budget)
{
	writer_init_one(&w->dset, SIFT_OPT_STREAM_MAGIC_DSET, mcxt, limit, budget);
	writer_init_one(&w->group, SIFT_OPT_STREAM_MAGIC_GROUP, mcxt, limit, budget);
}

static bool opt_read_footer(const SiftScopeSection *sec, uint32 expect_magic, SiftScopeOptStreamFooter *ft);

static bool
writer_seed_one(SiftOptStreamWriter *w, const SiftScopeSection *sec)
{
	SiftScopeOptStreamFooter ft;
	uint64		last_off = 0;
	uint32		last_cnt;
	uint32		lens[SIFT_OPT_STREAM_RESTART];

	if (sec->len == 0)
		return true;
	if (!opt_read_footer(sec, w->magic, &ft))
		return false;
	last_cnt = ft.nframes - (ft.nrestarts - 1U) * SIFT_OPT_STREAM_RESTART;
	sift_scope_bytes_read(sec, ft.restarts_off + (uint64) (ft.nrestarts - 1U) * sizeof(uint64), sizeof(last_off), &last_off);
	sift_scope_bytes_read(sec, ft.lengths_off + (uint64) (ft.nrestarts - 1U) * SIFT_OPT_STREAM_RESTART * sizeof(uint32),
						  (uint64) last_cnt * sizeof(uint32), lens);
	for (uint32 i = 0; i < last_cnt; i++)
		last_off += lens[i];
	w->base_sec = *sec;
	w->base_nframes = ft.nframes;
	w->base_nrestarts = ft.nrestarts;
	w->base_pay_len = last_off;
	w->base_restarts_off = ft.restarts_off;
	w->base_lengths_off = ft.lengths_off;
	w->nframes = ft.nframes;
	w->nrestarts = ft.nrestarts;
	return true;
}

void
sift_opt_writers_seed(SiftOptWriters *w, const SiftScopeMeta *old)
{
	if (w == NULL || old == NULL)
		return;
	if (writer_seed_one(&w->dset, &old->dset_streams) && writer_seed_one(&w->group, &old->lazy_groups))
		w->base_src = old;
}

void
sift_opt_writers_close(SiftOptWriters *w, bool unwind)
{
	writer_close_one(&w->dset, unwind);
	writer_close_one(&w->group, unwind);
}

uint32
sift_opt_stream_append(SiftOptStreamWriter *w, const void *data, uint32 len)
{
	const uint32 ord = w->nframes;

	writer_activate(w);
	if ((ord % SIFT_OPT_STREAM_RESTART) == 0)
	{
		const uint64 off = w->base_pay_len + w->payload.len;

		sift_scpool_append(&w->restarts, &off, sizeof(off));
		w->nrestarts++;
	}
	if (len > 0)
		sift_scpool_append(&w->payload, data, len);
	sift_scpool_append(&w->lengths, &len, sizeof(len));
	w->nframes++;
	return ord;
}

void
sift_opt_stream_emit(SiftOptStreamWriter *w, SiftScopeWrite *out,
					 SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag)
{
	uint64		s;
	SiftScopeOptStreamFooter ft = {0};

	if ((!w->active && w->base_nframes == 0) || w->nframes == 0)
	{
		writer_close_one(w, false);
		return;
	}
	s = sift_emit_begin_section(out, dir, nsec, tag);
	if (w->base_pay_len > 0)
		sift_scope_stream_range(out, &w->base_sec, 0, w->base_pay_len);
	if (w->active)
		sift_scpool_stream_and_close(out, &w->payload);
	sift_scope_write_pad(out);
	ft.magic = w->magic;
	ft.version = SIFT_OPT_STREAM_VER;
	ft.nframes = w->nframes;
	ft.nrestarts = w->nrestarts;
	ft.restarts_off = out->len - s;
	if (w->base_nrestarts > 0)
		sift_scope_stream_range(out, &w->base_sec, w->base_restarts_off, (uint64) w->base_nrestarts * sizeof(uint64));
	if (w->active)
		sift_scpool_stream_and_close(out, &w->restarts);
	ft.lengths_off = out->len - s;
	if (w->base_nframes > 0)
		sift_scope_stream_range(out, &w->base_sec, w->base_lengths_off, (uint64) w->base_nframes * sizeof(uint32));
	if (w->active)
		sift_scpool_stream_and_close(out, &w->lengths);
	sift_scope_write(out, &ft, sizeof(ft));
	sift_emit_end_section(out, dir, nsec, s);
	w->active = false;
}

static bool
opt_read_footer(const SiftScopeSection *sec, uint32 expect_magic, SiftScopeOptStreamFooter *ft)
{
	uint64		rbytes,
				lbytes;

	if (sec->len < sizeof(*ft))
		return false;
	sift_scope_bytes_read(sec, sec->len - sizeof(*ft), sizeof(*ft), ft);
	if (ft->magic != expect_magic || ft->version != SIFT_OPT_STREAM_VER || ft->flags != 0 || ft->nframes == 0)
		return false;
	if (ft->nrestarts != (ft->nframes + SIFT_OPT_STREAM_RESTART - 1U) / SIFT_OPT_STREAM_RESTART)
		return false;
	rbytes = (uint64) ft->nrestarts * sizeof(uint64);
	lbytes = (uint64) ft->nframes * sizeof(uint32);
	if (ft->restarts_off > sec->len - sizeof(*ft) ||
		rbytes > sec->len - sizeof(*ft) - ft->restarts_off ||
		ft->lengths_off != ft->restarts_off + rbytes ||
		lbytes != sec->len - sizeof(*ft) - ft->lengths_off)
		return false;
	return true;
}

bool
sift_opt_stream_read_frame(const SiftScopeSection *sec, uint32 expect_magic, uint32 ordinal,
						   bool is_dset, bool count_stats, char **buf_out, uint32 *len_out)
{
	SiftScopeOptStreamFooter ft;
	uint32		block,
				in_block;
	uint64		base_off = 0,
				off;
	uint32		lens[SIFT_OPT_STREAM_RESTART];
	uint32		flen;
	char	   *buf;

	if (!opt_read_footer(sec, expect_magic, &ft) || ordinal >= ft.nframes)
		return false;
	block = ordinal / SIFT_OPT_STREAM_RESTART;
	in_block = ordinal % SIFT_OPT_STREAM_RESTART;
	sift_scope_bytes_read(sec, ft.restarts_off + (uint64) block * sizeof(uint64), sizeof(base_off), &base_off);
	sift_scope_bytes_read(sec, ft.lengths_off + (uint64) block * SIFT_OPT_STREAM_RESTART * sizeof(uint32),
						  (uint64) (in_block + 1U) * sizeof(uint32), lens);
	off = base_off;
	for (uint32 i = 0; i < in_block; i++)
	{
		if (off > ft.restarts_off || lens[i] > ft.restarts_off - off)
			return false;
		off += lens[i];
	}
	flen = lens[in_block];
	if (off > ft.restarts_off || flen > ft.restarts_off - off)
		return false;
	buf = palloc(Max(flen, 1U));
	if (flen > 0)
		sift_scope_bytes_read(sec, off, flen, buf);
#ifdef SIFT_TESTING
	if (count_stats)
	{
		if (is_dset)
		{
			sift_f2_scope_opt_stats.dset_stream_reads++;
			sift_f2_scope_opt_stats.dset_stream_bytes += (int64) flen;
		}
		else
		{
			sift_f2_scope_opt_stats.lazy_group_reads++;
			sift_f2_scope_opt_stats.lazy_group_bytes += (int64) flen;
		}
	}
#else
	(void) is_dset;
	(void) count_stats;
#endif
	*buf_out = buf;
	*len_out = flen;
	return true;
}

bool
sift_opt_stream_verify(const SiftScopeSection *sec, uint32 expect_magic)
{
	SiftScopeOptStreamFooter ft;
	uint64		off = 0;
	uint32		lens[SIFT_OPT_STREAM_RESTART];

	if (sec->len == 0)
		return true;
	if (!opt_read_footer(sec, expect_magic, &ft))
		return false;
	for (uint32 b = 0; b < ft.nrestarts; b++)
	{
		uint64		roff = 0;
		const uint32 cnt = Min(SIFT_OPT_STREAM_RESTART, ft.nframes - b * SIFT_OPT_STREAM_RESTART);

		sift_scope_bytes_read(sec, ft.restarts_off + (uint64) b * sizeof(uint64), sizeof(roff), &roff);
		if (roff != off)
			return false;
		sift_scope_bytes_read(sec, ft.lengths_off + (uint64) b * SIFT_OPT_STREAM_RESTART * sizeof(uint32),
							  (uint64) cnt * sizeof(uint32), lens);
		for (uint32 i = 0; i < cnt; i++)
		{
			if (off > ft.restarts_off || lens[i] > ft.restarts_off - off)
				return false;
			off += lens[i];
		}
	}
	return off <= ft.restarts_off && ft.restarts_off - off < MAXIMUM_ALIGNOF;
}

uint8
sift_opt_dset_present_mask(const SiftScopeCubeAcc *a)
{
	uint8		mask = 0;

	for (uint32 d = 0; d < a->shape.ndsets; d++)
		if (a->dset[d] != NULL && (a->dset[d]->overflow || a->dset[d]->n > 0))
			mask |= (uint8) (1U << d);
	return mask;
}

uint16
sift_opt_group_present_mask(const SiftScopeCubeAcc *a)
{
	uint16		mask = 0;
	const uint32 n = a->shape.ndims + a->shape.nrollups;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];

		if (d->ngroups > 0 || d->overflow)
			mask |= (uint16) (1U << i);
	}
	return mask;
}

static void
flush_sub_frames(StringInfo out, StringInfoData *subs, uint32 nsub)
{
	for (uint32 i = 0; i < nsub; i++)
		wire_put_var(out, (uint64) subs[i].len);
	for (uint32 i = 0; i < nsub; i++)
	{
		if (subs[i].len > 0)
			appendBinaryStringInfo(out, subs[i].data, subs[i].len);
		pfree(subs[i].data);
	}
}

static bool
read_sub_lens(WireCur *c, uint16 mask, uint32 n, uint64 *sub_len, uint32 capacity)
{
	uint32		nsub = 0;

	for (uint32 i = 0; i < n; i++)
		if ((mask >> i) & 1U)
		{
			if (nsub >= capacity)
				return false;
			sub_len[nsub++] = wire_get_var(c);
		}
	return !c->bad;
}

static bool
slice_sub_frame(WireCur *c, uint64 sl, WireCur *sub)
{
	if (sl > (uint64) (c->end - c->p))
		return false;
	wire_cur(sub, c->p, sl);
	c->p += sl;
	return true;
}

void
sift_opt_put_one_dset(StringInfo out, const SiftScopeCubeAcc *a, uint32 d)
{
	uint32		n;
	const int64 *ids;

	if (a->dset[d] != NULL && a->dset[d]->overflow)
	{
		wire_put_var(out, UINT64_MAX);
		return;
	}
	ids = sift_scube_dset_ids(a, d, &n);
	wire_put_var(out, n);
	for (uint32 i = 0; i < n; i++)
		wire_put_var(out, i == 0 ? wire_zig(ids[0]) : (uint64) ids[i] - (uint64) ids[i - 1]);
}

void
sift_opt_put_dset_frame(StringInfo out, const SiftScopeCubeAcc *a, uint8 present_mask)
{
	StringInfoData subs[SIFT_SCOPE_DSETS_CAP];
	uint32		nsub = 0;

	wire_put_u8(out, present_mask);
	for (uint32 d = 0; d < a->shape.ndsets; d++)
	{
		if (!((present_mask >> d) & 1U))
			continue;
		initStringInfo(&subs[nsub]);
		sift_opt_put_one_dset(&subs[nsub], a, d);
		nsub++;
	}
	flush_sub_frames(out, subs, nsub);
}

bool
sift_opt_get_one_dset(WireCur *c, SiftScopeCubeAcc *a, uint32 d, bool signed64)
{
	uint64		n = wire_get_var(c);
	int64		prev = 0;
	int64	   *ids;

	if (c->bad)
		return false;
	if (n == UINT64_MAX)
	{
		sift_scube_dset_append(a, d, NULL, 1);
		return true;
	}
	if (n > SIFT_SCOPE_DSET_CAP || n > (uint64) (c->end - c->p))
		return false;
	ids = palloc(sizeof(int64) * Max(n, 1U));
	for (uint64 i = 0; i < n; i++)
	{
		uint64		v = wire_get_var(c);

		if (c->bad || (i > 0 && v == 0))
		{
			pfree(ids);
			return false;
		}
		if (signed64)
		{
			int64		next = i == 0 ? wire_unzig(v) : (int64) ((uint64) prev + v);

			if (i > 0 && next <= prev)
			{
				pfree(ids);
				return false;
			}
			ids[i] = prev = next;
		}
		else
		{
			uint64		next = i == 0 ? v : (uint64) prev + v;

			if (next > UINT32_MAX)
			{
				pfree(ids);
				return false;
			}
			ids[i] = prev = (int64) next;
		}
	}
	sift_scube_dset_append(a, d, ids, (uint32) n);
	pfree(ids);
	return true;
}

bool
sift_opt_get_dset_frame(const char *p, uint32 len, SiftScopeCubeAcc *a, uint8 expect_mask, uint8 want_mask)
{
	WireCur		c;
	uint8		mask;
	uint64		sub_len[SIFT_SCOPE_DSETS_CAP];
	uint32		si = 0;

	wire_cur(&c, p, len);
	mask = wire_get_u8(&c);
	if (c.bad || mask != expect_mask || (mask >> a->shape.ndsets) != 0)
		return false;
	if (!read_sub_lens(&c, mask, a->shape.ndsets, sub_len, lengthof(sub_len)))
		return false;
	for (uint32 d = 0; d < a->shape.ndsets; d++)
	{
		WireCur		sub;

		if (!((mask >> d) & 1U))
			continue;
		if (!slice_sub_frame(&c, sub_len[si++], &sub))
			return false;
		if (((want_mask >> d) & 1U) && (!sift_opt_get_one_dset(&sub, a, d, true) || sub.bad || sub.p != sub.end))
			return false;
	}
	return !c.bad && c.p == c.end;
}

static inline bool
opt_is_float(const SiftScopeCubeAcc *a, uint32 m)
{
	return ((a->shape.float_meas >> m) & 1U) != 0;
}

void
sift_opt_put_dim_sparse(StringInfo out, const SiftScopeCubeAcc *a, uint32 i, uint32 wire_bin_meas, bool float_bits, bool ext_counts)
{
	const SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];
	const uint32 nk = d->nk;
	const uint32 mask_bytes = (d->ngroups + 7U) / 8U;
	uint8	   *nn_bits = d->ngroups > 0 ? palloc0(mask_bytes) : NULL;

	sift_sdim_sort(&a->shape, (SiftScopeDim *) d);
	if (i >= a->shape.ndims)
	{
		const SiftScopeRollupDef *def = &a->shape.rollup[i - a->shape.ndims];

		wire_put_u8(out, def->nd);
		appendBinaryStringInfo(out, (char *) def->dim, def->nd);
	}
	wire_put_var(out, d->ngroups);
	wire_put_u8(out, d->overflow);
	for (uint32 g = 0; g < d->ngroups; g++)
	{
		const int64 *k = sift_rec_key(sift_dim_rec(&a->shape, d, g));
		const int64 *prev = g == 0 ? NULL : sift_rec_key(sift_dim_rec(&a->shape, d, g - 1));

		for (uint32 j = 0; j < nk; j++)
			wire_put_var(out, nk == 1 ? (prev == NULL ? wire_zig(k[j]) : (uint64) k[j] - (uint64) prev[j]) :
						 wire_zig((int64) ((uint64) k[j] - (prev == NULL ? 0 : (uint64) prev[j]))));
	}
	for (uint32 g = 0; g < d->ngroups; g++)
		wire_put_var(out, *sift_rec_cnt(sift_dim_rec(&a->shape, d, g), nk));
	for (uint32 m = 0; m < a->shape.nmeas; m++)
	{
		uint32		nn_cnt = 0;

		if (mask_bytes > 0)
			memset(nn_bits, 0, mask_bytes);
		for (uint32 g = 0; g < d->ngroups; g++)
			if (sift_rec_m(sift_dim_rec(&a->shape, d, g), nk)[m].nn > 0)
			{
				nn_bits[g >> 3] |= (uint8) (1U << (g & 7U));
				nn_cnt++;
			}
		if (nn_cnt == 0)
		{
			wire_put_u8(out, 0);
			continue;
		}
		if (nn_cnt == d->ngroups)
			wire_put_u8(out, 1);
		else
		{
			wire_put_u8(out, 2);
			appendBinaryStringInfo(out, (char *) nn_bits, (int) mask_bytes);
		}
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			const uint64 nn = sift_rec_m(sift_dim_rec(&a->shape, d, g), nk)[m].nn;

			if (nn > 0)
				wire_put_var(out, nn - 1U);
		}
		for (uint32 g = 0; g < d->ngroups; g++)
		{
			const SiftScopeGroupM *gm = sift_rec_m(sift_dim_rec(&a->shape, d, g), nk) + m;

			if (gm->nn == 0)
				continue;
			if (opt_is_float(a, m))
				appendBinaryStringInfo(out, (char *) &gm->sum_f, sizeof(double));
			else
				wire_put_var128(out, wire_zig128(gm->sum));
		}
		if (a->shape.minmax)
			for (uint32 g = 0; g < d->ngroups; g++)
			{
				char	   *rec = sift_dim_rec(&a->shape, d, g);
				const SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, nk) + m;

				if (sift_rec_m(rec, nk)[m].nn == 0)
					continue;
				if (float_bits && opt_is_float(a, m))
				{
					appendBinaryStringInfo(out, (char *) &ext->min, sizeof(int64));
					appendBinaryStringInfo(out, (char *) &ext->max, sizeof(int64));
				}
				else
				{
					wire_put_var(out, wire_zig(ext->min));
					wire_put_var(out, wire_zig(ext->max));
				}
			}
		if (ext_counts && a->shape.minmax)
			put_dim_ext_counts(out, a, d, m);
		if ((wire_bin_meas >> m) & 1U)
		{
			const uint32 ord = sift_shape_bin_ord(&a->shape, m);

			for (int b = 0; b < 5; b++)
				for (uint32 g = 0; g < d->ngroups; g++)
				{
					char	   *rec = sift_dim_rec(&a->shape, d, g);

					if (sift_rec_m(rec, nk)[m].nn > 0)
						wire_put_var(out, sift_rec_bins(&a->shape, rec, nk)[ord].bin_n[b]);
				}
		}
	}
	if (nn_bits != NULL)
		pfree(nn_bits);
}

void
sift_opt_get_extrema(WireCur *c, int64 *mn, int64 *mx, bool float_bits)
{
	if (float_bits)
	{
		wire_get_bytes(c, mn, sizeof(int64));
		wire_get_bytes(c, mx, sizeof(int64));
	}
	else
	{
		*mn = wire_unzig(wire_get_var(c));
		*mx = wire_unzig(wire_get_var(c));
	}
}

SiftScopeDim *
sift_opt_get_dim_head(WireCur *c, SiftScopeCubeAcc *a, uint32 i)
{
	SiftScopeDim *d = i < a->shape.ndims ? &a->dim[i] : &a->rollup[i - a->shape.ndims];
	uint64		ng;
	uint32		nk;

	if (i >= a->shape.ndims)
	{
		SiftScopeRollupDef *def = &a->shape.rollup[i - a->shape.ndims];

		def->nd = wire_get_u8(c);
		if (def->nd < 1 || def->nd > SIFT_SCOPE_RDIMS_CAP)
			c->bad = true;
		if (c->bad)
			return NULL;
		wire_get_bytes(c, def->dim, def->nd);
		for (uint32 j = 0; j < def->nd; j++)
			if (def->dim[j] >= a->shape.ndims)
				c->bad = true;
		d->nk = def->nd;
	}
	nk = d->nk;
	ng = wire_get_var(c);
	d->overflow = wire_get_u8(c);
	if (c->bad || ng > sift_dim_limit(d))
	{
		c->bad = true;
		return NULL;
	}
	if (ng > 0)
		sift_dim_size(a, d, (uint32) ng);
	for (uint32 g = 0; g < ng; g++)
	{
		int64	   *k = sift_rec_key(sift_dim_rec(&a->shape, d, g));
		const int64 *prev = g == 0 ? NULL : sift_rec_key(sift_dim_rec(&a->shape, d, g - 1));

		for (uint32 j = 0; j < nk; j++)
		{
			const uint64 v = wire_get_var(c);

			if (nk == 1)
				k[j] = prev == NULL ? wire_unzig(v) : (int64) ((uint64) prev[j] + v);
			else
				k[j] = (int64) ((prev == NULL ? 0 : (uint64) prev[j]) + (uint64) wire_unzig(v));
		}
	}
	for (uint32 g = 0; g < ng; g++)
		*sift_rec_cnt(sift_dim_rec(&a->shape, d, g), nk) = wire_get_var(c);
	return d;
}

void
sift_opt_get_dim_meas_tail(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m, bool wire_dim_bins, bool float_bits, bool ext_counts)
{
	const uint32 nk = d->nk;

	for (uint32 g = 0; g < d->ngroups && !c->bad; g++)
	{
		SiftScopeGroupM *gm = sift_rec_m(sift_dim_rec(&a->shape, d, g), nk) + m;

		if (gm->nn == 0)
			continue;
		if (opt_is_float(a, m))
			wire_get_bytes(c, &gm->sum_f, sizeof(double));
		else
			gm->sum = wire_unzig128(wire_get_var128(c));
	}
	if (a->shape.minmax)
		for (uint32 g = 0; g < d->ngroups && !c->bad; g++)
		{
			char	   *rec = sift_dim_rec(&a->shape, d, g);
			SiftScopeGroupExt *ext = sift_rec_ext(&a->shape, rec, nk) + m;

			if (sift_rec_m(rec, nk)[m].nn == 0)
				continue;
			sift_opt_get_extrema(c, &ext->min, &ext->max, float_bits && opt_is_float(a, m));
		}
	if (ext_counts && a->shape.minmax && !c->bad)
		get_dim_ext_counts(c, a, d, m);
	if (wire_dim_bins && ((a->shape.bin_meas >> m) & 1U))
	{
		const uint32 ord = sift_shape_bin_ord(&a->shape, m);

		for (int b = 0; b < 5 && !c->bad; b++)
			for (uint32 g = 0; g < d->ngroups && !c->bad; g++)
			{
				char	   *rec = sift_dim_rec(&a->shape, d, g);
				const uint64 nn = sift_rec_m(rec, nk)[m].nn;
				uint64		v;

				if (nn == 0)
					continue;
				v = wire_get_var(c);
				if (v > nn)
					c->bad = true;
				if (a->shape.dim_bins)
					sift_rec_bins(&a->shape, rec, nk)[ord].bin_n[b] = v;
			}
	}
}

static void
get_dim_sparse_meas(WireCur *c, SiftScopeCubeAcc *a, SiftScopeDim *d, uint32 m,
					bool wire_dim_bins, bool float_bits, uint8 *nn_bits, uint32 mask_bytes, bool ext_counts)
{
	const uint32 nk = d->nk;
	const uint8 mode = wire_get_u8(c);

	if (c->bad || mode > 2)
	{
		c->bad = true;
		return;
	}
	if (mode == 0)
		return;
	if (mode == 2)
		wire_get_bytes(c, nn_bits, mask_bytes);
	for (uint32 g = 0; g < d->ngroups && !c->bad; g++)
	{
		char	   *rec = sift_dim_rec(&a->shape, d, g);
		const bool	has = mode == 1 || ((nn_bits[g >> 3] >> (g & 7U)) & 1U) != 0;

		if (!has)
			continue;
		{
			const uint64 cnt = *sift_rec_cnt(rec, nk);
			const uint64 nn = wire_get_var(c) + 1U;

			if (nn == 0 || nn > cnt)
				c->bad = true;
			sift_rec_m(rec, nk)[m].nn = nn;
		}
	}
	sift_opt_get_dim_meas_tail(c, a, d, m, wire_dim_bins, float_bits, ext_counts);
}

void
sift_opt_get_dim_sparse(WireCur *c, SiftScopeCubeAcc *a, uint32 i, bool wire_dim_bins, bool float_bits, bool ext_counts)
{
	SiftScopeDim *d = sift_opt_get_dim_head(c, a, i);
	uint32		mask_bytes;
	uint8	   *nn_bits = NULL;

	if (d == NULL)
		return;
	mask_bytes = (d->ngroups + 7U) / 8U;
	if (mask_bytes > 0)
		nn_bits = palloc(mask_bytes);
	for (uint32 m = 0; m < a->shape.nmeas && !c->bad; m++)
		get_dim_sparse_meas(c, a, d, m, wire_dim_bins, float_bits, nn_bits, mask_bytes, ext_counts);
	if (nn_bits != NULL)
		pfree(nn_bits);
}

void
sift_opt_put_group_frame(StringInfo out, const SiftScopeCubeAcc *a, uint16 present_mask, uint32 wire_bin_meas, bool ext_counts)
{
	const uint32 n = a->shape.ndims + a->shape.nrollups;
	StringInfoData subs[SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
	uint32		nsub = 0;

	appendBinaryStringInfo(out, (char *) &present_mask, sizeof(present_mask));
	wire_put_var(out, wire_bin_meas);
	for (uint32 i = 0; i < n; i++)
	{
		if (!((present_mask >> i) & 1U))
			continue;
		initStringInfo(&subs[nsub]);
		sift_opt_put_dim_sparse(&subs[nsub], a, i, wire_bin_meas, true, ext_counts);
		nsub++;
	}
	flush_sub_frames(out, subs, nsub);
}

bool
sift_opt_get_group_frame(const char *p, uint32 len, SiftScopeCubeAcc *a,
						 uint16 expect_mask, uint16 want_mask, bool want_dim_bins, bool ext_counts)
{
	const uint32 n = a->shape.ndims + a->shape.nrollups;
	WireCur		c;
	uint16		mask = 0;
	uint64		wire_bin_meas;
	uint64		sub_len[SIFT_SCOPE_DIMS_CAP + SIFT_SCOPE_ROLLUPS_CAP];
	uint32		si = 0;

	wire_cur(&c, p, len);
	wire_get_bytes(&c, &mask, sizeof(mask));
	wire_bin_meas = wire_get_var(&c);
	if (c.bad || mask != expect_mask || (n < 16 && (mask >> n) != 0))
		return false;
	if (wire_bin_meas != 0 && ((wire_bin_meas & ~a->shape.bin_meas) != 0))
		return false;
	a->shape.dim_bins = wire_bin_meas != 0 && want_dim_bins && a->shape.bin_meas != 0;
	if (!read_sub_lens(&c, mask, n, sub_len, lengthof(sub_len)))
		return false;
	for (uint32 i = 0; i < n; i++)
	{
		WireCur		sub;

		if (!((mask >> i) & 1U))
			continue;
		if (!slice_sub_frame(&c, sub_len[si++], &sub))
			return false;
		if ((want_mask >> i) & 1U)
		{
			sift_opt_get_dim_sparse(&sub, a, i, wire_bin_meas != 0, true, ext_counts);
			if (sub.bad || sub.p != sub.end)
				return false;
		}
	}
	return !c.bad && c.p == c.end;
}

void
sift_opt_rebind_cube(StringInfo out, const SiftScopeMeta *src, const SiftScopeSection *sec,
					 uint64 off, uint32 len, SiftOptWriters *dst_opt)
{
	SiftScopeCubeHeader h;
	char	   *owned = NULL;
	const char *bytes;
	const bool	src_ext = src != NULL && (src->dset_streams.len > 0 || src->lazy_groups.len > 0);

	if (len < sizeof(h))
		SIFT_INVARIANT(false, "scope opt rebind: truncated cube (%u bytes)", len);
	bytes = sift_scope_bytes_view(sec, off, len, &owned);
	memcpy(&h, bytes, sizeof(h));
	if (!(h.flags & (SIFT_SCUBE_EXTERNAL_DSETS | SIFT_SCUBE_EXTERNAL_GROUPS)))
	{
		if (dst_opt == NULL)
			appendBinaryStringInfo(out, bytes, (int) len);
		else
		{
			SiftScopeCubeAcc c;
			bool		ok = sift_scube_read_ext(src, sec, off, len, SIFT_SCOPE_NEED_ALL, &c);

			SIFT_INVARIANT(ok, "scope opt rebind: damaged inline cube");
			sift_scube_write_opt(out, &c, dst_opt);
			sift_scube_free(&c);
		}
	}
	else if (dst_opt == NULL)
	{
		SiftScopeCubeAcc c;
		bool		ok = sift_scube_read_ext(src, sec, off, len, SIFT_SCOPE_NEED_ALL, &c);

		SIFT_INVARIANT(ok, "scope opt rebind: damaged external cube");
		sift_scube_write(out, &c);
		sift_scube_free(&c);
	}
	else
	{
		WireCur		c;
		uint8		dmask = 0;
		uint16		gmask = 0;
		uint64		dord = 0,
					gord = 0;
		const uint32 body_end = (uint32) sizeof(h) + h.comp_len;

		SIFT_INVARIANT(src_ext && body_end <= len, "scope opt rebind: invalid external cube framing");
		wire_cur(&c, bytes + body_end, len - body_end);
		dmask = wire_get_u8(&c);
		wire_get_bytes(&c, &gmask, sizeof(gmask));
		if ((h.flags & SIFT_SCUBE_EXTERNAL_DSETS) && dmask != 0)
			dord = wire_get_var(&c);
		if ((h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) && gmask != 0)
			gord = wire_get_var(&c);
		SIFT_INVARIANT(!c.bad && c.p == c.end, "scope opt rebind: malformed external reference");
		appendBinaryStringInfo(out, bytes, (int) body_end);
		wire_put_u8(out, dmask);
		appendBinaryStringInfo(out, (char *) &gmask, sizeof(gmask));
		if ((h.flags & SIFT_SCUBE_EXTERNAL_DSETS) && dmask != 0)
		{
			char	   *fbuf = NULL;
			uint32		flen = 0;
			bool		ok = sift_opt_stream_read_frame(&src->dset_streams, SIFT_OPT_STREAM_MAGIC_DSET,
														(uint32) dord, true, false, &fbuf, &flen);

			SIFT_INVARIANT(ok, "scope opt rebind: missing dset frame %llu", (unsigned long long) dord);
			wire_put_var(out, sift_opt_stream_append(&dst_opt->dset, fbuf, flen));
			pfree(fbuf);
		}
		if ((h.flags & SIFT_SCUBE_EXTERNAL_GROUPS) && gmask != 0)
		{
			char	   *fbuf = NULL;
			uint32		flen = 0;
			bool		ok = sift_opt_stream_read_frame(&src->lazy_groups, SIFT_OPT_STREAM_MAGIC_GROUP,
														(uint32) gord, false, false, &fbuf, &flen);

			SIFT_INVARIANT(ok, "scope opt rebind: missing group frame %llu", (unsigned long long) gord);
			wire_put_var(out, sift_opt_stream_append(&dst_opt->group, fbuf, flen));
			pfree(fbuf);
		}
	}
	if (owned != NULL)
		pfree(owned);
}

uint32
sift_opt_rebind_months(const SiftScopeMeta *src, const SiftScopeSection *sec, uint64 dir_abs, uint32 nmonths,
					   uint64 cbase, uint64 orig_all_abs, uint32 orig_all_len,
					   uint32 new_all_rel, uint32 new_all_len, SiftOptWriters *opt, StringInfo blk)
{
	SiftScopeMonthCell *cells = palloc(sizeof(*cells) * nmonths);
	uint32		mdir_rel;

	sift_scope_bytes_read(sec, dir_abs, (uint64) nmonths * sizeof(*cells), cells);
	for (uint32 i = 0; i < nmonths; i++)
	{
		if (cells[i].cube_len == orig_all_len && orig_all_len > 0 && cbase + cells[i].cube_off == orig_all_abs)
		{
			cells[i].cube_off = new_all_rel;
			cells[i].cube_len = new_all_len;
			continue;
		}
		const uint32 cat = (uint32) blk->len;

		if (cells[i].cube_len > 0)
			sift_opt_rebind_cube(blk, src, sec, cbase + cells[i].cube_off, cells[i].cube_len, opt);
		cells[i].cube_off = cat;
		cells[i].cube_len = (uint32) blk->len - cat;
	}
	mdir_rel = (uint32) blk->len;
	appendBinaryStringInfo(blk, (char *) cells, (int) (nmonths * sizeof(*cells)));
	pfree(cells);
	return mdir_rel;
}

void
sift_opt_rebind_l1_block(const SiftScopeMeta *src, const SiftScopeSection *sec, uint64 l1_sec_off, uint64 local_at,
						 SiftScopeL1Node *d, SiftOptWriters *opt, StringInfo blk)
{
	const uint64 src_lo = l1_sec_off + local_at;
	const uint32 old_base = (d->flags & SIFT_L1_REL_OFF) != 0 ? 0 : d->ref_off;
	const uint64 base = (d->flags & SIFT_L1_REL_OFF) != 0 ? src_lo : l1_sec_off;
	const uint64 cbase = (d->flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? src_lo : l1_sec_off;
	const uint64 orig_all_abs = base + d->all_cube_off;
	const uint32 orig_all_len = d->all_cube_len;
	const uint32 head_len = d->all_cube_off - old_base;
	const uint32 bloom_rel = d->bloom_len > 0 ? d->bloom_off - old_base : 0;
	uint32		all_rel, mdir_rel = 0, day_rel = 0, excl_rel = 0;

	if (head_len > 0) sift_scope_bytes_append(blk, sec, src_lo, head_len);
	all_rel = (uint32) blk->len;
	if (orig_all_len > 0) sift_opt_rebind_cube(blk, src, sec, orig_all_abs, orig_all_len, opt);
	d->all_cube_len = (uint32) blk->len - all_rel;
	if (d->nmonths > 0)
		mdir_rel = sift_opt_rebind_months(src, sec, base + d->month_dir_off, d->nmonths, cbase, orig_all_abs, orig_all_len, all_rel, d->all_cube_len, opt, blk);
	if (d->day_len > 0) { day_rel = (uint32) blk->len; sift_scope_bytes_append(blk, sec, base + d->day_off, d->day_len); }
	if (d->excl_len > 0) { excl_rel = (uint32) blk->len; sift_scope_bytes_append(blk, sec, base + d->excl_off, d->excl_len); }
	d->flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
	d->ref_off = 0;
	d->bloom_off = d->bloom_len > 0 ? bloom_rel : 0;
	d->all_cube_off = all_rel;
	d->month_dir_off = d->nmonths > 0 ? mdir_rel : 0;
	d->day_off = d->day_len > 0 ? day_rel : 0;
	d->excl_off = d->excl_len > 0 ? excl_rel : 0;
}

void
sift_opt_rebind_l1_node(const SiftScopeMeta *src, const SiftScopeSection *sec, uint64 l1_sec_off, SiftScopeL1Node *d, uint32 local_hi,
						SiftScopeWrite *out, uint64 l1_start, SiftOptWriters *opt, uint32 *new_hi, bool *need_off64)
{
	StringInfoData blk;
	uint64		new_at;

	initStringInfo(&blk);
	sift_opt_rebind_l1_block(src, sec, l1_sec_off, ((uint64) local_hi << 32) | d->ref_off, d, opt, &blk);
	sift_scope_write_pad(out);
	new_at = out->len - l1_start;
	sift_scope_write(out, blk.data, (uint64) blk.len);
	*new_hi = 0; *need_off64 = false;
	d->ref_off = (uint32) new_at;
	if (new_at + (uint64) blk.len <= UINT32_MAX)
	{
		d->flags = (d->flags & ~SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
		if (d->bloom_len > 0) d->bloom_off += (uint32) new_at;
		d->all_cube_off += (uint32) new_at;
		if (d->nmonths > 0) d->month_dir_off += (uint32) new_at;
		if (d->day_len > 0) d->day_off += (uint32) new_at;
		if (d->excl_len > 0) d->excl_off += (uint32) new_at;
	}
	else { *new_hi = (uint32) (new_at >> 32); *need_off64 = true; }
	pfree(blk.data);
}
