/*
 * col/f2/scope/map_rows.c - map measures read from rows: the values of granules decoded into map slots, and the rows of a slab.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/map_dispatch.h"
#include "col/f2/scope/map_leaf.h"
#include "col/f2/scope/map_meas.h"
#include "core/memtrack.h"

int32
sift_scope_dict_code(uint32 n, const uint32 *off, const char *bytes, const char *key)
{
	const uint32 len = strlen(key);
	uint32		lo = 0, hi = n;

	while (lo < hi)
	{
		const uint32 mid = (lo + hi) / 2;
		const uint32 size = off[mid + 1] - off[mid];
		int			cmp = memcmp(bytes + off[mid], key, Min(size, len));

		if (cmp == 0)
			cmp = (size > len) - (size < len);
		if (cmp == 0)
			return (int32) mid;
		if (cmp < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

static void
decode_values(const SiftGranuleView *v, SiftMapProjection *proj, SiftMeasMask slots, uint32 n, SiftMeasMask float_meas)
{
	while (sift_mm_any(slots))
	{
		SiftMeasMask tmp = slots;
		const int	slot = sift_mm_next(&tmp);
		const int	val = proj[slot].val;
		int64	   *values = palloc(n * sizeof(int64));
		bool	   *nulls = palloc(n * sizeof(bool));
		SiftMeasMask rest = slots;
		int			j;

		if (sift_mm_test(float_meas, (uint32) slot))
			sift_granule_f8(v, val, (double *) values, nulls);
		else
			sift_granule_ints(v, val, values, nulls);
		while ((j = sift_mm_next(&rest)) >= 0)
		{
			if (proj[j].val == val)
			{
				proj[j].values = values;
				proj[j].nulls = nulls;
				sift_mm_clear(&slots, (uint32) j);
			}
		}
	}
}

static void
project_rows(const SiftScopeRows *r, const uint16 *at, const uint32 *eoff, const SiftStrCell *keys, const uint32 *code,
			 const bool *key_null, const MapDispatch *dispatch, const SiftMapProjection *proj, SiftMeasMask slots)
{
#ifdef SIFT_TESTING
	uint64		probes = 0;
	uint32		elements = 0;
#endif
	for (uint32 i = 0; i < r->n; i++)
	{
		const uint32 row = at == NULL ? i : at[i];

#ifdef SIFT_TESTING
		elements += eoff[row + 1] - eoff[row];
#endif
		for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
		{
			if (code != NULL ? key_null[e] : keys[e].isnull)
				continue;
			const uint32 bucket = code != NULL ? map_bucket(code[e]) : string_bucket(keys[e].p, keys[e].len);
			SiftMeasMask candidates = sift_mm_and(dispatch->bucket[bucket], slots);
			int			ci;

#ifdef SIFT_TESTING
			probes++;
#endif
			while ((ci = sift_mm_next(&candidates)) >= 0)
			{
				const SiftMapProjection *m = &proj[ci];
				const bool	match = code != NULL ? code[e] == (uint32) m->code :
					keys[e].len == m->key_len && memcmp(keys[e].p, m->m->key, keys[e].len) == 0;

#ifdef SIFT_TESTING
				probes++;
#endif
				if (match && !m->nulls[e])
				{
					m->out[i] = m->values[e];
					m->out_null[i] = false;
				}
			}
		}
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift scope map probes %s %u %u " UINT64_FORMAT, code != NULL ? "codes" : "bytes", sift_mm_popcount(slots), elements, probes);
#endif
}

static void
decode_group(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, int parent, int key, SiftMapProjection *proj, SiftMeasMask slots,
			 const uint16 *at, const SiftScopeRows *r)
{
	const uint32 nr = v->hdr->nrows;
	int64	   *len = palloc(nr * sizeof(int64));
	bool	   *len_null = palloc(nr * sizeof(bool));
	uint32	   *eoff = palloc((nr + 1) * sizeof(uint32));
	SiftStrCell *keys = NULL;
	uint32	   *code;
	bool	   *key_null;
	SiftGranuleDict d;
	MapDispatch local = {0};
	const MapDispatch *dispatch;
	uint32		n;

	sift_granule_ints(v, parent, len, len_null);
	eoff[0] = 0;
	for (uint32 row = 0; row < nr; row++)
		eoff[row + 1] = eoff[row] + (len_null[row] ? 0 : len[row]);
	n = eoff[nr];
	if (n == 0)
		return;
	code = palloc(n * sizeof(uint32));
	key_null = palloc(n * sizeof(bool));
	if (!sift_granule_str_codes(v, key, code, key_null, &d))
	{
		code = NULL;
		keys = palloc(n * sizeof(*keys));
		sift_granule_strs(v, key, keys);
		dispatch = sift_f2s_map_strings(p);
	}
	else if (d.part)
		dispatch = s->map_codes;
	else
	{
		sift_f2s_map_local_codes(&local, &d, proj, slots);
		dispatch = &local;
	}
	decode_values(v, proj, slots, n, p->sc->shape.float_meas);
	project_rows(r, at, eoff, keys, code, key_null, dispatch, proj, slots);
}

void
sift_f2s_maps_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftMeasMask map_mask, SiftScopeRows *r)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	SiftMeasMask done = SIFT_MM_ZERO;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const int	group = parent_leaf(p, &maps->entry[i]);
		SiftMapProjection proj[SIFT_SCOPE_MEAS_CAP];
		SiftMeasMask slots = SIFT_MM_ZERO;
		int			parent = -1, key = -1;

		if (sift_mm_test(done, (uint32) i) || !sift_mm_test(map_mask, maps->entry[i].slot))
			continue;
		for (int j = i; j < maps->n; j++)
		{
			const SiftScopeMapMeasure *m = &maps->entry[j];
			int64	   *out;
			uint8	   *nulls;
			int			g, k, val;
			int32		code = -1;

			if (parent_leaf(p, m) != group || !sift_mm_test(map_mask, m->slot))
				continue;
			sift_mm_set(&done, (uint32) j);
			r->meas[m->slot] = out = palloc0(Max(r->n, 1) * sizeof(*out));
			r->meas_null[m->slot] = nulls = palloc(Max(r->n, 1));
			memset(nulls, 1, r->n);
			if (!m->key[0] || !map_phys(p, s, m, &g, &k, &val))
				continue;
			if ((v->hdr->chunks[k + 1].enc & (SIFT_ENC_MASK | SIFT_ENC_PART_DICT)) == (SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT))
			{
				code = sift_f2s_map_part_code(p, s, m, k);
				if (code < 0)
					continue;
			}
			parent = g;
			key = k;
			sift_mm_set(&slots, m->slot);
			proj[m->slot] = (SiftMapProjection) {.m = m,.val = val,.code = code,.key_len = strlen(m->key),.out = out,.out_null = nulls};
		}
		if (sift_mm_any(slots))
			decode_group(p, s, v, parent, key, proj, slots, at, r);
	}
}

static bool
slab_tag_exact(uint8 tag)
{
	return tag == 0 || tag == SIFT_COLTAG_JNULL;
}

static bool
map_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeMapMeasure *m, const SiftScopeSpan *span)
{
	const int	parent = parent_leaf(p, m);
	const int	tl = p->sc->time_leaf;

	if (!sift_rowbuf_is_group(rb, parent))
		return false;
	for (int r = 0; r < rb->n; r++)
	{
		if (!span->all && tl >= 0 && (rb->isnull[tl][r] || !sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false)))
			continue;
		if (!slab_tag_exact(rb->tag[parent][r]))
			return false;
		for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
			if (!slab_tag_exact(rb->tag[m->key_leaf][e]) || !slab_tag_exact(rb->tag[m->val_leaf][e]))
				return false;
	}
	return true;
}

SiftMeasMask
sift_f2s_maps_slab_exact(const SiftF2ScopeParts *p, const SiftRowBuf *rb, SiftMeasMask want, const SiftScopeSpan *span)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	SiftMeasMask exact = want;

	for (int i = 0; sift_mm_any(want) && maps != NULL && i < maps->n; i++)
		if (sift_mm_test(want, maps->entry[i].slot) && !map_slab_exact(p, rb, &maps->entry[i], span))
			sift_mm_clear(&exact, maps->entry[i].slot);
	return exact;
}

static bool
slab_tag_clean(const SiftRowBuf *rb, int leaf, uint32 idx)
{
	return rb->tag == NULL || rb->tag[leaf] == NULL || rb->tag[leaf][idx] == 0;
}

bool
sift_f2s_maps_slab_complete(const SiftF2ScopeParts *p, const SiftRowBuf *rb, const SiftScopeSpan *span)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;
	const int	tl = p->sc->time_leaf;

	for (int i = 0; maps != NULL && i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];
		const int	parent = parent_leaf(p, m);
		bool		first = true;

		if (!sift_mm_test(p->map_meas, m->slot))
			continue;
		for (int j = 0; j < i && first; j++)
			if (sift_mm_test(p->map_meas, maps->entry[j].slot) && maps->entry[j].val_leaf == m->val_leaf)
				first = false;
		if (!first)
			continue;
		if (!m->complete || !sift_rowbuf_is_group(rb, parent))
			return false;
		for (int r = 0; r < rb->n; r++)
		{
			if (!span->all && tl >= 0 && (rb->isnull[tl][r] || !sift_scope_span_has(span, sift_scope_scale_time(rb->i[tl][r], p->sc->time_unit), false)))
				continue;
			if (!slab_tag_clean(rb, parent, (uint32) r))
				return false;
			for (uint32 e = rb->estart[parent][r]; e < rb->estart[parent][r + 1]; e++)
			{
				if (!slab_tag_clean(rb, m->key_leaf, e) || !slab_tag_clean(rb, m->val_leaf, e) ||
					rb->isnull[m->key_leaf][e] || rb->isnull[m->val_leaf][e])
					return false;
				if (!maps_have_key(maps, m->val_leaf, rb->s[m->key_leaf][e], rb->slen[m->key_leaf][e]))
					return false;
			}
		}
	}
	return true;
}

void
sift_f2s_map_slab(const SiftF2ScopeParts *p, const SiftRowBuf *rb, int row, int m, int64 *value, uint8 *isnull)
{
	const SiftScopeMapMeasure *map = &p->sc->map_meas->entry[m - sift_f2s_base_measures(p->sc)];
	const uint32 *eoff = rb->estart[parent_leaf(p, map)];
	const int	key = map->key_leaf, val = map->val_leaf;
	const uint32 len = strlen(map->key);

	*value = 0;
	*isnull = true;
	if (len == 0)
		return;
	for (uint32 e = eoff[row]; e < eoff[row + 1]; e++)
		if (!rb->isnull[key][e] && rb->slen[key][e] == len && memcmp(rb->s[key][e], map->key, len) == 0)
		{
			if (rb->isnull[val][e])
				return;
			if (sift_mm_test(p->sc->shape.float_meas, (uint32) m))
				memcpy(value, &rb->f[val][e], sizeof(*value));
			else
				*value = rb->i[val][e];
			*isnull = false;
			return;
		}
}
