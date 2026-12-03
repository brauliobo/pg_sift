/*
 * col/f2/build/stream_aux.c - single-pass streaming builders for auxiliary
 * sections (zones, tstrides, key marks, skip index, point directory, preagg shrink)
 * in the F2 streaming part writer.
 *
 * check-memory: allow-allocs bounded by one granule and configured aux caps
 */
#include "postgres.h"

#include <math.h>
#include "lib/stringinfo.h"
#include "utils/memutils.h"

#include "col/f2/build/stream_int.h"
#include "col/f2/point_dir.h"
#include "col/skip/int.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/popcount.h"
#include "core/sbbf.h"

static void
zone_add_float(SiftZone *z, double v)
{
	if (!(z->flags & SIFT_ZONE_FLOAT))
		z->flags |= SIFT_ZONE_FLOAT | SIFT_ZONE_ALL_INT_EXACT;
	if (!sift_f8_exact_int(v))
		z->flags &= ~SIFT_ZONE_ALL_INT_EXACT;
	if (isnan(v))
		z->flags |= SIFT_ZONE_HAS_NAN;
	else if (z->flags & SIFT_ZONE_NONE)
	{
		z->fmin = z->fmax = v == 0 ? 0.0 : v;
		z->flags &= ~SIFT_ZONE_NONE;
	}
	else
	{
		z->fmin = Min(z->fmin, v == 0 ? 0.0 : v);
		z->fmax = Max(z->fmax, v == 0 ? 0.0 : v);
	}
}

void
sift_stream_zone_of_values(SiftZone *z, const SiftColIn *col, int nv)
{
	const bool	is_float = col->kind == SIFT_CELL_F8;

	z->flags = SIFT_ZONE_NONE;
	z->nnull = 0;
	for (int r = 0; r < nv; r++)
	{
		if (col->isnull && col->isnull[r])
			z->nnull++;
		else if (is_float)
			zone_add_float(z, col->f[r]);
		else if (col->kind != SIFT_CELL_INT)
			continue;
		else if (z->flags & SIFT_ZONE_NONE)
		{
			z->min = z->max = col->i[r];
			z->flags &= ~SIFT_ZONE_NONE;
		}
		else
		{
			z->min = Min(z->min, col->i[r]);
			z->max = Max(z->max, col->i[r]);
		}
	}
}

void
sift_stream_put_strides(SiftPartBuf *out, const SiftColIn *time, int cnt)
{
	for (int from = 0; from < cnt; from += SIFT_TSTRIDE_ROWS)
	{
		SiftTimeStride st = {.time_min = PG_INT64_MAX,.time_max = PG_INT64_MIN};

		for (int r = from; r < Min(from + SIFT_TSTRIDE_ROWS, cnt); r++)
			if (time->isnull == NULL || !time->isnull[r])
			{
				st.time_min = Min(st.time_min, time->i[r]);
				st.time_max = Max(st.time_max, time->i[r]);
			}
		sift_part_buf_append(out, &st, sizeof(st));
	}
}

static SiftKeyVal
km_cell_val(const SiftColIn *c, int row)
{
	SiftKeyVal	v = {0};

	if (c->isnull != NULL && c->isnull[row])
	{
		v.isnull = true;
		return v;
	}
	if (c->kind == SIFT_CELL_INT)
		v.i = c->i[row];
	else if (c->kind == SIFT_CELL_F8)
		v.f = c->f[row];
	else if (c->s != NULL)
	{
		v.p = (const uint8 *) c->s[row];
		v.len = c->slen[row];
	}
	else
	{
		v.p = (const uint8 *) c->pdict->p[c->dcode[row]];
		v.len = c->pdict->len[c->dcode[row]];
	}
	return v;
}

static int
km_tuple_cmp(const SiftKeySpec *spec, const SiftKeyVal *a, const SiftKeyVal *b)
{
	for (int k = 0; k < spec->ncols; k++)
	{
		int			c;

		if (a[k].isnull || b[k].isnull)
			c = a[k].isnull == b[k].isnull ? 0 : (a[k].isnull ? 1 : -1) * ((spec->cols[k].flags & SIFT_KEYCOL_NULLS_FIRST) ? -1 : 1);
		else
			c = sift_key_val_cmp(&spec->cols[k], &a[k], &b[k]) * ((spec->cols[k].flags & SIFT_KEYCOL_DESC) ? -1 : 1);
		if (c != 0)
			return c;
	}
	return 0;
}

static void
km_save_prev(SiftPartStreamWriter *w, const SiftKeyVal *last)
{
	static const uint8 empty_byte = 0;
	uint64		off[SIFT_KEY_COLS_MAX] = {0};
	uint64		total = 0;

	for (int k = 0; k < w->km_spec.ncols; k++)
	{
		if (!last[k].isnull && last[k].p != NULL && last[k].len > 0)
		{
			off[k] = total;
			total += last[k].len;
		}
	}
	if (total > 0)
	{
		MemoryContext old = w->cx != NULL ? MemoryContextSwitchTo(w->cx) : CurrentMemoryContext;

		sift_part_buf_reset(&w->prev_km_buf);
		sift_part_buf_reserve(&w->prev_km_buf, total);
		for (int k = 0; k < w->km_spec.ncols; k++)
			if (!last[k].isnull && last[k].p != NULL && last[k].len > 0)
				sift_part_buf_append(&w->prev_km_buf, last[k].p, last[k].len);
		if (w->cx != NULL)
			MemoryContextSwitchTo(old);
	}
	memcpy(w->prev_km, last, (Size) w->km_spec.ncols * sizeof(SiftKeyVal));
	for (int k = 0; k < w->km_spec.ncols; k++)
	{
		if (w->prev_km[k].isnull || w->prev_km[k].p == NULL)
			continue;
		w->prev_km[k].p = w->prev_km[k].len > 0
			? (const uint8 *) w->prev_km_buf.data + off[k]
			: &empty_byte;
	}
	w->has_prev_km = true;
}

void
sift_stream_km_add(SiftPartStreamWriter *w, const SiftColIn *gcols, int cnt)
{
	SiftKeyVal	first[SIFT_KEY_COLS_MAX],
				last[SIFT_KEY_COLS_MAX];

	if (!w->has_km_spec || w->km_broken)
		return;
	for (int k = 0; k < w->km_spec.ncols; k++)
	{
		const SiftColIn *c = &gcols[w->f->key_cols[k]];

		for (int r = 0; r < cnt; r++)
		{
			if ((c->tag != NULL && c->tag[r] != 0) ||
				(c->kind == SIFT_CELL_F8 && (c->isnull == NULL || !c->isnull[r]) && isnan(c->f[r])))
			{
				w->km_broken = true;
				return;
			}
		}
		first[k] = km_cell_val(c, 0);
		last[k] = km_cell_val(c, cnt - 1);
	}
	if (km_tuple_cmp(&w->km_spec, first, last) > 0 ||
		(w->has_prev_km && km_tuple_cmp(&w->km_spec, w->prev_km, first) > 0))
	{
		w->km_broken = true;
		return;
	}
	km_save_prev(w, last);
	sift_key_marks_add(w->km_builder, first, last);
}

/* ---- Streaming Skip Index ---- */

static void
skip_stream_ensure_gcap(SkipStreamCol *s, uint32 need)
{
	uint32		old_c;

	if (s->gcap >= need)
		return;
	old_c = s->gcap;
	s->gcap = need;
	s->plen = s->plen != NULL
		? repalloc(s->plen, (Size) s->gcap * sizeof(uint32))
		: palloc0((Size) s->gcap * sizeof(uint32));
	s->flags = s->flags != NULL
		? repalloc(s->flags, (Size) s->gcap)
		: palloc((Size) s->gcap);
	if (old_c > 0)
		memset(s->plen + old_c, 0, (Size) (s->gcap - old_c) * sizeof(uint32));
	memset(s->flags + old_c, SIFT_SKIP_GRAN_NONE, (Size) (s->gcap - old_c));
}

static SkipStreamCol *
skip_stream_of(SiftPartStreamWriter *w, int col, SiftSkipKind kind, int param)
{
	int			slot = col * (SIFT_SKIP_NKINDS + 1) + (int) kind;
	SkipStreamCol *s;

	if (w->skip_sidx[slot] >= 0)
	{
		s = &w->skip_streams[w->skip_sidx[slot]];
		skip_stream_ensure_gcap(s, w->gcap);
		return s;
	}
	if (w->nskip_streams == w->skip_cap)
	{
		w->skip_cap = Max(16, w->skip_cap * 2);
		w->skip_streams = w->skip_streams ? repalloc(w->skip_streams, (Size) w->skip_cap * sizeof(SkipStreamCol))
			: palloc((Size) w->skip_cap * sizeof(SkipStreamCol));
	}
	s = &w->skip_streams[w->nskip_streams];
	*s = (SkipStreamCol) {
		.col = (uint16) col,.kind = (uint8) kind,.param = (uint16) param
	};
	skip_stream_ensure_gcap(s, w->gcap);
	w->skip_sidx[slot] = w->nskip_streams++;
	return s;
}

static void
skip_put(SkipStreamCol *s, uint32 g, const void *payload, uint32 len)
{
	s->flags[g] = SIFT_SKIP_GRAN_PRESENT;
	s->plen[g] = len;
	sift_part_buf_append(&s->data, payload, len);
}

static int
skip_distinct_hashes(SiftPartStreamWriter *w, const SiftColIn *c, int n, int cap)
{
	int			nd = 0;
	uint32		gen = ++w->skip_gen;

	for (int r = 0; r < n; r++)
	{
		uint64		h;
		uint32		at;

		if (c->isnull != NULL && c->isnull[r])
			continue;
		if (c->kind == SIFT_CELL_INT)
			h = sift_skip_hash_i64(c->i[r]);
		else
		{
			const char *p = c->s != NULL ? c->s[r] : c->pdict->p[c->dcode[r]];
			uint32		len = c->s != NULL ? c->slen[r] : c->pdict->len[c->dcode[r]];

			h = sift_skip_hash_bytes(p, len);
		}
		for (at = (uint32) (h >> 40) & (SKIP_TAB_N - 1);
			 w->skip_tab_gen[at] == gen && w->skip_tab[at] != h;
			 at = (at + 1) & (SKIP_TAB_N - 1))
			;
		if (w->skip_tab_gen[at] != gen)
		{
			w->skip_tab_gen[at] = gen;
			w->skip_tab[at] = h;
			if (++nd > cap)
				return nd;
		}
	}
	return nd;
}

/* The exact set of the n distinct 8-byte values of a column in granule g, sorted */
static void
skip_put_exact(SkipStreamCol *s, uint32 g, const void *vals, uint32 n)
{
	uint8		buf[8 + SIFT_SKIP_EXACT_MAX * 8] = {0};

	Assert(n <= SIFT_SKIP_EXACT_MAX);
	memcpy(buf, &n, 4);
	memcpy(buf + 8, vals, (Size) n * 8);
	skip_put(s, g, buf, 8 + n * 8);
}

static void
skip_put_unsaturated(SiftPartStreamWriter *w, SkipStreamCol *s, uint32 g, const uint8 *blocks, uint32 nb, bool is_explicit)
{
	uint64		set = 0,
				len = (uint64) nb * SIFT_SBBF_BLOCK_BYTES;

	for (uint64 i = 0; i < len; i += 8)
	{
		uint64		word;

		memcpy(&word, blocks + i, 8);
		set += sift_pc64(word);
	}
	if (set * 100 < len * 8 * SIFT_SKIP_SATURATED_PCT)
	{
		skip_put(s, g, blocks, (uint32) len);
		if (is_explicit)
		{
			s->is_explicit = true;
			w->skip_explicit_bytes += len;
		}
		else
			w->skip_filter_bytes += len;
	}
}

static void
skip_add_trigram(SiftPartStreamWriter *w, int c, uint32 g, const SiftColIn *col, int cnt)
{
	const uint32 tab_n = 32768;
	int			nt = 0;
	uint32		nb;
	uint8	   *blocks;

	if (w->skip_tri_tab == NULL || w->skip_explicit_bytes >= SIFT_AUX_EXPLICIT_SKIP_CAP)
		return;
	memset(w->skip_tri_tab, 0, tab_n * sizeof(uint32));
	for (int r = 0; r < cnt; r++)
	{
		const char *p;
		uint32		len;

		if (col->isnull != NULL && col->isnull[r])
			continue;
		p = col->s != NULL ? col->s[r] : col->pdict->p[col->dcode[r]];
		len = col->s != NULL ? col->slen[r] : col->pdict->len[col->dcode[r]];
		for (uint32 i = 0; i + 3 <= len; i++)
		{
			uint32		t = sift_skip_trigram(p + i) + 1,
						at = (t * UINT32_C(0x9E3779B1)) >> 17;

			while (w->skip_tri_tab[at] != 0 && w->skip_tri_tab[at] != t)
				at = (at + 1) & (tab_n - 1);
			if (w->skip_tri_tab[at] == 0)
			{
				if (nt == SIFT_TRIGRAM_SATURATE)
					return;
				w->skip_tri_tab[at] = t;
				w->skip_tris[nt++] = t - 1;
			}
		}
	}
	if (nt <= 0)
		return;
	nb = Min(SIFT_TRIGRAM_MAX_BLOCKS, sift_sbbf_nblocks((uint32) nt, SIFT_SBBF_BPK));
	blocks = palloc0((Size) nb * SIFT_SBBF_BLOCK_BYTES);
	for (int i = 0; i < nt; i++)
		sift_sbbf_insert(blocks, nb, sift_skip_hash_trigram(w->skip_tris[i]));
	skip_put_unsaturated(w, skip_stream_of(w, c, SIFT_SKIP_TRIGRAM_SB, SIFT_SBBF_BPK), g, blocks, nb, true);
	pfree(blocks);
}

void
sift_stream_skip_add(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt)
{
	int			lead = w->f->spec.nsort > 0 ? w->f->spec.sort_cols[0] : -1;
	uint64		stream_cap = Max((uint64) 65536, (w->gdata_bytes + (UINT64CONST(1) << 20)) * SIFT_AUX_SKIP_COMP_PERMILLE / 1000);

	if (!w->want_skip)
		return;
	for (int c = 0; c < w->f->ncols; c++)
	{
		const SiftColIn *col = &gcols[c];
		const SiftDictEnc *dict = w->shared != NULL ? w->shared->dicts[c] : NULL;
		const uint8 decl = w->f->spec.skip_decl != NULL ? w->f->spec.skip_decl[c] : 0;
		const bool	exp_bloom = (decl & SIFT_SKIP_DECL_BLOOM) != 0;
		const bool	exp_trigram = (decl & SIFT_SKIP_DECL_TRIGRAM) != 0;
		bool		exact_done = false;
		bool		eligible = col->group1 == 0 && col->eoff == NULL &&
			((col->kind == SIFT_CELL_INT && (col->hint == SIFT_CHINT_AUTO || col->hint == SIFT_CHINT_NUM64 || col->hint == SIFT_CHINT_BOOL)) ||
			 (col->kind == SIFT_CELL_STR && (col->hint == SIFT_CHINT_AUTO || col->hint == SIFT_CHINT_VIEW || col->hint == SIFT_CHINT_UUID)));
		int			nn = 0;

		if (!eligible)
			continue;
		for (int r = 0; r < cnt; r++)
			nn += col->isnull == NULL || !col->isnull[r];
		if (nn == 0)
			continue;
		if (col->kind == SIFT_CELL_INT)
		{
			int64		min = PG_INT64_MAX,
						max = PG_INT64_MIN,
						vals[SIFT_SKIP_EXACT_MAX + 1];
			int			nd = 0;
			bool		few = true;

			for (int r = 0; r < cnt; r++)
				if (col->isnull == NULL || !col->isnull[r])
				{
					min = Min(min, col->i[r]);
					max = Max(max, col->i[r]);
				}
			if ((uint64) max - (uint64) min < SIFT_SKIP_SPAN)
			{
				SiftSkipIntBitset64 bs = {.base = min};

				for (int r = 0; r < cnt; r++)
					if (col->isnull == NULL || !col->isnull[r])
						bs.bits |= UINT64CONST(1) << (col->i[r] - min);
				skip_put(skip_stream_of(w, c, SIFT_SKIP_INT_BITSET64, 0), g, &bs, sizeof(bs));
				exact_done = true;
			}
			else
			{
				for (int r = 0; r < cnt && few; r++)
				{
					int			k = 0;

					if (col->isnull != NULL && col->isnull[r])
						continue;
					while (k < nd && vals[k] != col->i[r])
						k++;
					if (k == nd)
					{
						few = nd < SIFT_SKIP_EXACT_MAX;
						if (few)
							vals[nd++] = col->i[r];
					}
				}
				if (few)
				{
					sift_sort_i64(vals, (uint32) nd);
					skip_put_exact(skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, 0), g, vals, (uint32) nd);
					exact_done = true;
				}
			}
		}
		else
		{
			int			nd;

			if (dict != NULL && dict->n <= SIFT_SKIP_DICT_MAX)
			{
				uint32		nwords = (dict->n + 63) / 64;
				uint64		bits[SIFT_SKIP_DICT_MAX / 64] = {0};

				for (int r = 0; r < cnt; r++)
				{
					uint32		code;

					if (col->isnull != NULL && col->isnull[r])
						continue;
					code = col->dcode != NULL ? col->dcode[r] : sift_shared_dict_code(w->shared, c, col->s[r], col->slen[r]);
					SIFT_INVARIANT(code < dict->n, "sift: dictionary code out of range in stream skip");
					bits[code >> 6] |= UINT64CONST(1) << (code & 63);
				}
				skip_put(skip_stream_of(w, c, SIFT_SKIP_DICT_BITSET, (int) nwords), g, bits, nwords * 8);
				exact_done = true;
			}
			else
			{
				nd = skip_distinct_hashes(w, col, cnt, SIFT_SKIP_EXACT_MAX);
				if (nd <= SIFT_SKIP_EXACT_MAX)
				{
					uint64		h[SIFT_SKIP_EXACT_MAX];
					uint32		m = 0;

					for (uint32 i = 0; i < SKIP_TAB_N && m < lengthof(h); i++)
						if (w->skip_tab_gen[i] == w->skip_gen)
							h[m++] = w->skip_tab[i];
					sift_sort_u64(h, m);
					skip_put_exact(skip_stream_of(w, c, SIFT_SKIP_EXACT_SET, SIFT_SKIP_EXACT_HASHES), g, h, m);
					exact_done = true;
				}
			}
		}
		if (exp_trigram && col->kind == SIFT_CELL_STR)
			skip_add_trigram(w, c, g, col, cnt);
		if (exact_done && !exp_bloom)
			continue;
		if ((exp_bloom && w->skip_explicit_bytes < SIFT_AUX_EXPLICIT_SKIP_CAP) ||
			(!exact_done && cnt >= SIFT_SKIP_FILTER_MIN_ROWS && (c != lead || col->kind == SIFT_CELL_STR) &&
			 (c >= 64 || w->shared == NULL || (w->shared->skip_colmask & (UINT64CONST(1) << c))) &&
			 w->skip_filter_bytes < stream_cap))
		{
			uint32		bpk = exp_bloom ? SIFT_SBBF_BPK : SIFT_SBBF_BPK_LEAN;
			uint32		nd = (uint32) skip_distinct_hashes(w, col, cnt, SKIP_TAB_N);
			uint32		nb = sift_sbbf_nblocks(nd, bpk);
			uint8	   *blocks = palloc0((Size) nb * SIFT_SBBF_BLOCK_BYTES);

			for (uint32 i = 0; i < SKIP_TAB_N; i++)
				if (w->skip_tab_gen[i] == w->skip_gen)
					sift_sbbf_insert(blocks, nb, w->skip_tab[i]);
			skip_put_unsaturated(w, skip_stream_of(w, c, SIFT_SKIP_BLOOM_SB, (int) bpk), g, blocks, nb, exp_bloom);
			pfree(blocks);
		}
	}
}

static int
skip_desc_cmp(const void *a, const void *b)
{
	const SkipStreamCol *x = *(SkipStreamCol *const *) a;
	const SkipStreamCol *y = *(SkipStreamCol *const *) b;

	return x->col != y->col ? (x->col > y->col) - (x->col < y->col) : (x->kind > y->kind) - (x->kind < y->kind);
}

bool
sift_stream_skip_finish(SiftPartStreamWriter *w, const SiftAuxBudget *aux, SiftPartBuf *out)
{
	uint64		budget = sift_aux_skip_budget(aux);
	SkipStreamCol **list;
	SiftSkipIndexHeader h = {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.ngranules = w->ngranules};
	uint64		at,
				meta,
				off_max = (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF),
				auto_cap,
				exp_cap,
				auto_used = 0;
	SiftSkipColDesc *desc;
	SiftPartBuf body = {0};
	int			kept = 0;

	if (!w->want_skip || w->nskip_streams == 0 || (budget == 0 && !w->has_explicit_skip))
		return false;
	auto_cap = Min(budget, off_max);
	exp_cap = Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), off_max);
	list = palloc((Size) w->nskip_streams * sizeof(SkipStreamCol *));
	for (int i = 0; i < w->nskip_streams; i++)
		list[i] = &w->skip_streams[i];
	qsort(list, w->nskip_streams, sizeof(SkipStreamCol *), skip_desc_cmp);
	at = sizeof(h) + (uint64) w->nskip_streams * sizeof(SiftSkipColDesc);
	meta = MAXALIGN(((uint64) w->ngranules + 1) * sizeof(uint32) + w->ngranules);
	desc = palloc0((Size) w->nskip_streams * sizeof(SiftSkipColDesc));
	for (int i = 0; i < w->nskip_streams; i++)
	{
		SkipStreamCol *s = list[i];
		uint64		entry_start;
		uint64		off = 0;

		if (s->data.len == 0)
			continue;
		if (s->is_explicit)
		{
			if (at + body.len + meta + s->data.len > exp_cap)
				continue;
		}
		else if (at + auto_used + meta + s->data.len > auto_cap || at + body.len + meta + s->data.len > off_max)
			continue;
		else
			auto_used += meta + s->data.len;
		skip_stream_ensure_gcap(s, w->ngranules);
		entry_start = body.len;
		desc[kept++] = (SiftSkipColDesc) {
			.col = s->col,.kind = s->kind,.flags = s->is_explicit ? SIFT_SKIP_DESC_EXPLICIT : 0,.param = s->param,
			.meta_off = (uint32) (at + body.len),.data_off = (uint32) (at + body.len + meta)
		};
		for (uint32 g = 0; g <= w->ngranules; g++)
		{
			uint32		off32 = (uint32) off;

			sift_part_buf_append(&body, &off32, 4);
			if (g < w->ngranules)
				off += s->flags[g] == SIFT_SKIP_GRAN_PRESENT ? s->plen[g] : 0;
		}
		SIFT_INVARIANT(off == s->data.len,
					   "sift: stream skip payload offset sum %llu != data length %llu",
					   (unsigned long long) off, (unsigned long long) s->data.len);
		sift_part_buf_append(&body, s->flags, w->ngranules);
		sift_part_buf_pad8(&body);
		SIFT_INVARIANT(body.len == entry_start + meta,
					   "sift: stream skip metadata size %llu != expected %llu",
					   (unsigned long long) (body.len - entry_start), (unsigned long long) meta);
		sift_part_buf_append(&body, s->data.data, s->data.len);
		SIFT_INVARIANT(body.len == entry_start + meta + s->data.len,
					   "sift: stream skip entry size %llu != expected %llu",
					   (unsigned long long) (body.len - entry_start), (unsigned long long) (meta + s->data.len));
	}
	if (kept == 0)
	{
		sift_part_buf_free(&body);
		pfree(desc);
		pfree(list);
		return false;
	}
	if (kept < w->nskip_streams)
	{
		uint32		shift = (uint32) ((w->nskip_streams - kept) * sizeof(SiftSkipColDesc));

		for (int i = 0; i < kept; i++)
		{
			desc[i].meta_off -= shift;
			desc[i].data_off -= shift;
		}
	}
	h.nentries = (uint32) kept;
	sift_part_buf_append(out, &h, sizeof(h));
	sift_part_buf_append(out, desc, (uint64) kept * sizeof(SiftSkipColDesc));
	sift_part_buf_append(out, body.data, body.len);
	sift_part_buf_free(&body);
	pfree(desc);
	pfree(list);
	return true;
}

/* ---- Streaming Point Directory ---- */

static void
point_stream_init(SiftPartStreamWriter *w, const SiftColIn *gcols)
{
	w->point_inited = true;
	if (!w->want_point)
		return;
	for (int c = 0; c < w->f->ncols && w->npt_cols < SIFT_POINT_MAX_COLS; c++)
	{
		const SiftColIn *col = &gcols[c];

		if (c + 1 == w->f->spec.time_col || c + 1 == w->f->spec.time_cols[0] || c + 1 == w->f->spec.time_cols[1] ||
			(w->f->spec.nsort != 0 && c == w->f->spec.sort_cols[0]))
			continue;
		if (col->key_leaf || col->group1 != 0 || col->eoff != NULL || col->promo != NULL || col->astext)
			continue;
		if (col->kind == SIFT_CELL_INT && col->hint != SIFT_CHINT_AUTO)
			continue;
		if (col->kind == SIFT_CELL_STR && ((col->hint != SIFT_CHINT_AUTO && col->hint != SIFT_CHINT_UUID) || col->s == NULL || col->slen == NULL))
			continue;
		if (col->kind != SIFT_CELL_INT && col->kind != SIFT_CELL_STR)
			continue;
		if (w->shared != NULL && c < 64 && !(w->shared->point_dir_colmask & (UINT64CONST(1) << c)))
			continue;
		w->pt_cols[w->npt_cols++] = (PointStreamCol) {
			.col = (uint16) c,
			.key_kind = (uint8) (col->kind == SIFT_CELL_INT ? SIFT_PK_INT64 : col->hint == SIFT_CHINT_UUID ? SIFT_PK_UUID16 : SIFT_PK_TEXT)
		};
	}
}

void
sift_stream_point_add(SiftPartStreamWriter *w, uint32 g, const SiftColIn *gcols, int cnt)
{
	if (!w->point_inited)
		point_stream_init(w, gcols);
	if (!w->want_point || w->npt_cols == 0)
		return;
	for (int k = 0; k < w->npt_cols; k++)
	{
		PointStreamCol *pc = &w->pt_cols[k];
		const SiftColIn *c = &gcols[pc->col];

		if (pc->dropped)
			continue;
		if (c->tag != NULL)
		{
			for (int r = 0; r < cnt; r++)
				if (c->tag[r] != 0)
				{
					pc->dropped = true;
					break;
				}
			if (pc->dropped)
				continue;
		}
		for (int r = 0; r < cnt; r++)
		{
			uint64		h;

			if (c->isnull != NULL && c->isnull[r])
				continue;
			if (pc->n == pc->cap)
			{
				uint32		nc = Max(256, pc->cap * 2);
				Size		add_bytes = (Size) (nc - pc->cap) * (sizeof(uint64) + sizeof(uint32));

				if (w->pt_mem_used + add_bytes > w->pt_mem_cap)
				{
					pc->dropped = true;
					break;
				}
				pc->hashes = pc->hashes ? repalloc_huge(pc->hashes, (Size) nc * sizeof(uint64)) : MemoryContextAllocHuge(w->cx, (Size) nc * sizeof(uint64));	/* check-memory: allow bounded by pt_mem_cap */
				pc->refs = pc->refs ? repalloc_huge(pc->refs, (Size) nc * sizeof(uint32)) : MemoryContextAllocHuge(w->cx, (Size) nc * sizeof(uint32));	/* check-memory: allow bounded by pt_mem_cap */
				pc->cap = nc;
				w->pt_mem_used += add_bytes;
			}
			h = c->kind == SIFT_CELL_INT ? sift_point_hash_i64(c->i[r]) : sift_point_hash_bytes(c->s[r], c->slen[r]);
			pc->hashes[pc->n] = h;
			pc->refs[pc->n++] = (g << SIFT_POINT_ROW_BITS) | (uint32) r;
		}
	}
}

bool
sift_stream_point_finish(SiftPartStreamWriter *w, uint64 part_bytes, StringInfo out)
{
	PointStreamCol *kept[SIFT_POINT_MAX_COLS];
	int			nkeep = 0;
	uint64		spent = sizeof(SiftPointHdr);
	SiftPointHdr hdr = {.magic = SIFT_POINT_MAGIC,.version = SIFT_POINT_VERSION};
	SiftPointCol cols[SIFT_POINT_MAX_COLS] = {0};

	if (!w->want_point || w->total_rows < SIFT_POINT_MIN_ROWS || w->ngranules == 0 ||
		(uint64) w->ngranules > (UINT64CONST(1) << (32 - SIFT_POINT_ROW_BITS)))
		return false;
	for (int k = 0; k < w->npt_cols && nkeep < SIFT_POINT_MAX_COLS; k++)
	{
		PointStreamCol *pc = &w->pt_cols[k];
		uint64		cost;

		if (pc->dropped || pc->n == 0)
			continue;
		cost = sift_point_col_bytes(pc->n);
		if (sift_point_dir_fits(spent, cost, part_bytes, out->len))
		{
			kept[nkeep++] = pc;
			spent += cost;
		}
	}
	if (nkeep == 0)
		return false;
	hdr.ncols = (uint16) nkeep;
	appendBinaryStringInfo(out, (const char *) &hdr, sizeof(hdr));
	appendStringInfoSpaces(out, nkeep * (int) sizeof(SiftPointCol));
	for (int k = 0; k < nkeep; k++)
	{
		PointStreamCol *pc = kept[k];

		cols[k].key_kind = pc->key_kind;
		cols[k].nleaves = 1;
		cols[k].leaves[0] = pc->col;
		for (int i = 1; i < SIFT_POINT_MAX_COMP; i++)
			cols[k].leaves[i] = SIFT_POINT_NO_LEAF;
		sift_point_col_put(pc->hashes, pc->refs, pc->n, out, &cols[k]);
	}
	memcpy(out->data + sizeof(hdr), cols, (Size) nkeep * sizeof(SiftPointCol));
	return true;
}

uint32
sift_stream_part_time_bounds(SiftPartStreamWriter *w)
{
	uint32		flags = 0;
	int			nc = w->f->ncols;

	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		int			c = w->f->spec.time_cols[s] - 1;

		if (c < 0)
			continue;
		w->tmin[s] = PG_INT64_MAX;
		w->tmax[s] = PG_INT64_MIN;
		for (uint32 g = 0; g < w->ngranules; g++)
		{
			const SiftZone *z = &w->zones[(Size) g * nc + c];

			if (!(z->flags & SIFT_ZONE_NONE))
			{
				w->tmin[s] = Min(w->tmin[s], z->min);
				w->tmax[s] = Max(w->tmax[s], z->max);
			}
		}
		flags |= s == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;
	}
	return flags;
}

void *
sift_stream_shrink_preagg(SiftPreaggBuild *pa, uint32 actual_ng, uint64 *len_out)
{
	uint64		raw_len = 0;
	void	   *raw = sift_preagg_v2_finish(pa, &raw_len);
	const SiftPreaggSecHdr *ph = (const SiftPreaggSecHdr *) raw;
	const SiftPreaggCubeDesc *cd = (const SiftPreaggCubeDesc *) ((const char *) raw + ph->cubes_off);
	uint32	   *first[SIFT_PREAGG_MAX_CUBES];
	uint32	   *padded[SIFT_PREAGG_MAX_CUBES] = {NULL};
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}};
	SiftPartBuf dist = {0};
	void	   *out;

	if (ph->ngranules == actual_ng)
	{
		*len_out = raw_len;
		return raw;
	}
	for (int k = 0; k < ph->ncubes; k++)
	{
		uint64		end_off = k + 1 < ph->ncubes ? cd[k + 1].gran_dir_off : (ph->dist_off ? ph->dist_off : raw_len);
		uint32	   *src = (uint32 *) ((char *) raw + cd[k].gran_dir_off);

		if (actual_ng > ph->ngranules)
		{
			uint32		tail = src[ph->ngranules];

			padded[k] = palloc(((Size) actual_ng + 1) * sizeof(uint32));
			memcpy(padded[k], src, ((Size) ph->ngranules + 1) * sizeof(uint32));
			for (uint32 g = ph->ngranules + 1; g <= actual_ng; g++)
				padded[k][g] = tail;
			first[k] = padded[k];
		}
		else
			first[k] = src;
		cells[k].data = (char *) raw + cd[k].cells_off;
		cells[k].len = end_off - cd[k].cells_off;
	}
	if (ph->dist_off > 0)
	{
		dist.data = (char *) raw + ph->dist_off;
		dist.len = raw_len - ph->dist_off;
	}
	out = sift_preagg_v2_assemble(ph->ncubes, cd, actual_ng, ph->flags, first, cells, &dist, len_out);
	for (int k = 0; k < ph->ncubes; k++)
		if (padded[k] != NULL)
			pfree(padded[k]);
	pfree(raw);
	return out;
}
