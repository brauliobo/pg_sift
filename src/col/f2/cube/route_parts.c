/*
 * col/f2/cube/route_parts.c - Part-provenance entity route writer and streaming k-way merge
 * (sift_ent_route_write_parts, sift_ent_route_delta_merge, sift_ent_route_union).
 *
 * Uses small open-addressed hash sets for distinct home keys and part generations, and a
 * two-pass streaming k-way merge with bounded SiftScopePool buffers so peak RAM stays
 * O(nkeys + nparts + nsources) instead of O(nmembers * nparts). Portable (core/host.h).
 */
/* check-memory: allow-allocs hash sets hold distinct scope keys and part generations of one summary */
#include "core/host.h"
#include "storage/fd.h"

#include "core/cmp.h"
#include "col/f2/cube/int.h"

static uint32
u64_index(const uint64 *v, uint32 n, uint64 x)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	SIFT_INVARIANT(lo < n && v[lo] == x, "scope route: part_gen missing from table");
	return lo;
}

static uint32
i64_index(const int64 *v, uint32 n, int64 x)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	SIFT_INVARIANT(lo < n && v[lo] == x, "scope route: home key missing from table");
	return lo;
}

typedef struct U64Set
{
	uint64	   *vals;
	uint32	   *slots;
	uint32		n;
	uint32		cap;
	uint32		nslots;
} U64Set;

static inline uint32
u64_hash(uint64 v)
{
	v ^= v >> 33;
	v *= UINT64CONST(0xff51afd7ed558ccd);
	v ^= v >> 33;
	return (uint32) v;
}

static void
u64set_grow_ht(U64Set *s, uint32 nslots)
{
	s->nslots = nslots;
	if (s->slots != NULL)
		pfree(s->slots);
	s->slots = palloc0((Size) nslots * sizeof(uint32));
	for (uint32 i = 0; i < s->n; i++)
	{
		uint32		mask = nslots - 1;
		uint32		h = u64_hash(s->vals[i]) & mask;

		while (s->slots[h] != 0)
			h = (h + 1) & mask;
		s->slots[h] = i + 1;
	}
}

static void
u64set_add(U64Set *s, uint64 v)
{
	uint32		mask,
				h;

	if (s->nslots == 0)
		u64set_grow_ht(s, 64);
	else if (s->n * 2 >= s->nslots)
		u64set_grow_ht(s, s->nslots * 2);
	mask = s->nslots - 1;
	h = u64_hash(v) & mask;
	while (s->slots[h] != 0)
	{
		if (s->vals[s->slots[h] - 1] == v)
			return;
		h = (h + 1) & mask;
	}
	if (s->n == s->cap)
	{
		s->cap = s->cap == 0 ? 32 : s->cap * 2;
		s->vals = s->vals == NULL ? palloc((Size) s->cap * sizeof(uint64)) : repalloc(s->vals, (Size) s->cap * sizeof(uint64));
	}
	s->vals[s->n++] = v;
	s->slots[h] = s->n;
}

static void
u64set_free(U64Set *s)
{
	if (s->vals != NULL)
		pfree(s->vals);
	if (s->slots != NULL)
		pfree(s->slots);
}

static void
write_empty_route_parts(SiftScopeWrite *out, uint64 max_part_gen)
{
	SiftEntRouteHeader hd = {SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_ENT_ROUTE_HAS_PARTS, 0, 0, 0, 0, max_part_gen};
	SiftEntRoutePartsHdr ph = {.magic = SIFT_ENT_ROUTE_PARTS_MAGIC};

	sift_scope_write(out, &hd, sizeof(hd));
	sift_scope_write(out, &ph, sizeof(ph));
	sift_scope_write_pad(out);
}

static void
check_route_limits(uint64 nent, uint32 nkeys, uint64 words, uint64 nentries)
{
	if (nentries > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope entity route part provenance exceeds %u entries (%llu)",
							   UINT32_MAX, (unsigned long long) nentries),
						errhint("Use fewer entities or compact parts more frequently.")));
	if (nent > UINT32_MAX || nkeys >= SIFT_ENT_ROUTE_MULTI || words >= SIFT_ENT_ROUTE_MULTI)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope entity route exceeds limit (%llu entities, %u keys, %llu overflow words)",
							   (unsigned long long) nent, nkeys, (unsigned long long) words),
						errhint("Use fewer entities or keys, or disable primary-key clustering.")));
}

void
sift_ent_route_write_parts(SiftScopeWrite *out, SiftEntRoutePartRec *recs, uint64 n, uint64 max_part_gen)
{
	U64Set		key_set = {0},
				pgen_set = {0};
	uint64		u = 0,
				nent = 0,
				words = 0;
	uint32		overflow = 0,
				e_idx = 0;
	SiftEntRouteHeader hd = {SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_ENT_ROUTE_HAS_PARTS, 0, 0, 0, 0, max_part_gen};
	SiftEntRoutePartsHdr ph = {.magic = SIFT_ENT_ROUTE_PARTS_MAGIC};
	int64	   *keys;
	uint64	   *pgens;

	if (n == 0)
	{
		write_empty_route_parts(out, max_part_gen);
		return;
	}
	if (n > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope entity route entry count %llu exceeds %u limit",
							   (unsigned long long) n, UINT32_MAX),
						errhint("Split the scope or reduce the number of parts per summary.")));
	qsort(recs, n, sizeof(*recs), sift_ent_route_part_rec_cmp);
	for (uint64 i = 0; i < n; i++)
		if (i == 0 || sift_ent_route_part_rec_cmp(&recs[i - 1], &recs[i]) != 0)
			recs[u++] = recs[i];
	n = u;

	for (uint64 i = 0, j; i < n; i = j)
	{
		uint64		dhomes = 0;

		for (j = i; j < n && recs[j].entity_id == recs[i].entity_id; j++)
		{
			if (j == i || recs[j].home != recs[j - 1].home)
			{
				u64set_add(&key_set, (uint64) recs[j].home);
				dhomes++;
			}
			u64set_add(&pgen_set, recs[j].part_gen);
		}
		nent++;
		words += dhomes > 1 ? 1 + dhomes : 0;
	}
	check_route_limits(nent, key_set.n, words, n);

	keys = (int64 *) key_set.vals;
	pgens = pgen_set.vals;
	qsort(keys, key_set.n, sizeof(int64), sift_cmp_i64);
	qsort(pgens, pgen_set.n, sizeof(uint64), sift_cmp_u64);

	hd.nentities = (uint32) nent;
	hd.noverflow = (uint32) words;
	hd.nhome_keys = key_set.n;
	hd.nfences = (hd.nentities + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE;
	sift_scope_write(out, &hd, sizeof(hd));
	sift_scope_write(out, keys, (uint64) key_set.n * sizeof(int64));
	for (uint64 i = 0, j, e = 0; i < n; i = j, e++)
	{
		for (j = i + 1; j < n && recs[j].entity_id == recs[i].entity_id; j++)
			;
		if (e % SIFT_ENT_ROUTE_FENCE == 0)
			sift_scope_write(out, &recs[i].entity_id, sizeof(int64));
	}
	for (uint64 i = 0, j; i < n; i = j)
	{
		for (j = i + 1; j < n && recs[j].entity_id == recs[i].entity_id; j++)
			;
		sift_scope_write(out, &recs[i].entity_id, sizeof(int64));
	}
	for (uint64 i = 0, j; i < n; i = j)
	{
		uint32		dhomes = 0,
					ref;

		for (j = i; j < n && recs[j].entity_id == recs[i].entity_id; j++)
			dhomes += (j == i || recs[j].home != recs[j - 1].home);
		if (dhomes == 1)
			ref = i64_index(keys, key_set.n, recs[i].home);
		else
		{
			ref = overflow | SIFT_ENT_ROUTE_MULTI;
			overflow += 1 + dhomes;
		}
		sift_scope_write(out, &ref, sizeof(ref));
	}
	sift_scope_write_pad(out);
	for (uint64 i = 0, j; i < n; i = j)
	{
		uint32		dhomes = 0;

		for (j = i; j < n && recs[j].entity_id == recs[i].entity_id; j++)
			dhomes += (j == i || recs[j].home != recs[j - 1].home);
		if (dhomes > 1)
		{
			sift_scope_write(out, &dhomes, sizeof(dhomes));
			for (uint64 q = i; q < j; q++)
				if (q == i || recs[q].home != recs[q - 1].home)
				{
					uint32		k = i64_index(keys, key_set.n, recs[q].home);

					sift_scope_write(out, &k, sizeof(k));
				}
		}
	}
	sift_scope_write_pad(out);

	ph.nparts = pgen_set.n;
	ph.nentries = (uint32) n;
	sift_scope_write(out, &ph, sizeof(ph));
	sift_scope_write(out, pgens, (uint64) pgen_set.n * sizeof(uint64));
	for (uint64 i = 0; i < n; i++)
	{
		SiftEntRoutePartTriple tr;

		if (i > 0 && recs[i].entity_id != recs[i - 1].entity_id)
			e_idx++;
		tr = (SiftEntRoutePartTriple) {
			.entity_idx = e_idx,
			.home_idx = i64_index(keys, key_set.n, recs[i].home),
			.part_idx = u64_index(pgens, pgen_set.n, recs[i].part_gen)
		};
		sift_scope_write(out, &tr, sizeof(tr));
	}
	sift_scope_write_pad(out);
	u64set_free(&key_set);
	u64set_free(&pgen_set);
}

static bool
gen_in_sorted(const uint64 *sorted, uint32 n, uint64 g)
{
	return n > 0 && bsearch(&g, sorted, n, sizeof(uint64), sift_cmp_u64) != NULL;
}

#define ROUTE_CUR_BATCH 256

typedef struct RoutePartCur
{
	SiftRouteView v;
	bool		open;
	bool		valid;
	bool		has_parts;
	uint64		fallback_gen;
	int64	   *keys;
	uint64	   *pgens;
	bool	   *is_ret;
	uint64		tr_off;
	uint32		tr_total;
	uint32		tr_pos;
	uint32		tr_buf_lo;
	uint32		tr_buf_n;
	SiftEntRoutePartTriple tr_buf[ROUTE_CUR_BATCH];
	uint32		id_buf_lo;
	uint32		id_buf_n;
	int64		id_buf[ROUTE_CUR_BATCH];
	uint32		ent_pos;
	uint32		home_pos;
	uint32		home_cnt;
	int64	   *home_buf;
	uint32		home_cap;
	SiftEntRoutePartRec cur;
} RoutePartCur;

static int64
cur_entity_id(RoutePartCur *c, uint32 idx)
{
	if (idx < c->id_buf_lo || idx >= c->id_buf_lo + c->id_buf_n)
	{
		c->id_buf_lo = idx;
		c->id_buf_n = Min(ROUTE_CUR_BATCH, c->v.h.nentities - idx);
		sift_scope_bytes_read(c->v.s, c->v.ids + (uint64) idx * sizeof(int64),
							  (uint64) c->id_buf_n * sizeof(int64), c->id_buf);
	}
	return c->id_buf[idx - c->id_buf_lo];
}

static void
route_cur_next(RoutePartCur *c)
{
	c->valid = false;
	if (!c->open)
		return;
	if (c->has_parts)
	{
		while (c->tr_pos < c->tr_total)
		{
			SiftEntRoutePartTriple tr;

			if (c->tr_pos >= c->tr_buf_lo + c->tr_buf_n)
			{
				c->tr_buf_lo = c->tr_pos;
				c->tr_buf_n = Min(ROUTE_CUR_BATCH, c->tr_total - c->tr_pos);
				sift_scope_bytes_read(c->v.s, c->tr_off + (uint64) c->tr_buf_lo * sizeof(tr),
									  (uint64) c->tr_buf_n * sizeof(tr), c->tr_buf);
			}
			tr = c->tr_buf[c->tr_pos - c->tr_buf_lo];
			c->tr_pos++;
			if (c->is_ret != NULL && c->is_ret[tr.part_idx])
				continue;
			c->cur = (SiftEntRoutePartRec) {
				.entity_id = cur_entity_id(c, tr.entity_idx),
				.home = c->keys[tr.home_idx],
				.part_gen = c->pgens[tr.part_idx]
			};
			c->valid = true;
			return;
		}
	}
	else
	{
		while (c->home_pos < c->home_cnt || c->ent_pos < c->v.h.nentities)
		{
			if (c->home_pos < c->home_cnt)
			{
				c->cur = (SiftEntRoutePartRec) {
					.entity_id = cur_entity_id(c, c->ent_pos - 1),
					.home = c->home_buf[c->home_pos++],
					.part_gen = c->fallback_gen
				};
				c->valid = true;
				return;
			}
			{
				uint32		cnt = sift_ent_route_view_homes(&c->v, c->ent_pos, c->home_buf, c->home_cap);

				if (cnt > c->home_cap)
				{
					c->home_cap = cnt;
					c->home_buf = c->home_buf == NULL ? palloc(cnt * sizeof(int64)) : repalloc(c->home_buf, cnt * sizeof(int64));
					(void) sift_ent_route_view_homes(&c->v, c->ent_pos, c->home_buf, c->home_cap);
				}
				c->home_cnt = cnt;
				c->home_pos = 0;
				c->ent_pos++;
			}
		}
	}
}

static void
route_cur_rewind(RoutePartCur *c)
{
	c->tr_pos = c->tr_buf_lo = c->tr_buf_n = 0;
	c->id_buf_lo = c->id_buf_n = 0;
	c->ent_pos = c->home_pos = c->home_cnt = 0;
	route_cur_next(c);
}

static void
route_cur_init(RoutePartCur *c, const SiftScopeSection *sec, const uint64 *ret_sorted, uint32 nretired, uint64 fallback_gen)
{
	memset(c, 0, sizeof(*c));
	if (sec == NULL || sec->len == 0 || !sift_ent_route_view_open(sec, &c->v))
		return;
	c->open = true;
	c->fallback_gen = fallback_gen;
	c->has_parts = (c->v.h.flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0;
	if (c->has_parts)
	{
		uint64		tail_off = sift_ent_route_base_len(&c->v.h);
		SiftEntRoutePartsHdr ph;

		sift_scope_bytes_read(sec, tail_off, sizeof(ph), &ph);
		c->tr_total = ph.nentries;
		c->tr_off = tail_off + sizeof(ph) + (uint64) ph.nparts * sizeof(uint64);
		c->pgens = palloc(Max(ph.nparts, 1) * sizeof(uint64));
		c->keys = palloc(Max(c->v.h.nhome_keys, 1) * sizeof(int64));
		if (ph.nparts > 0)
			sift_scope_bytes_read(sec, tail_off + sizeof(ph), (uint64) ph.nparts * sizeof(uint64), c->pgens);
		if (c->v.h.nhome_keys > 0)
			sift_scope_bytes_read(sec, c->v.keys, (uint64) c->v.h.nhome_keys * sizeof(int64), c->keys);
		if (nretired > 0 && ph.nparts > 0)
		{
			c->is_ret = palloc0(ph.nparts);
			for (uint32 i = 0; i < ph.nparts; i++)
				c->is_ret[i] = gen_in_sorted(ret_sorted, nretired, c->pgens[i]);
		}
	}
	else
	{
		c->home_cap = 16;
		c->home_buf = palloc(c->home_cap * sizeof(int64));
	}
	route_cur_rewind(c);
}

static void
route_cur_close(RoutePartCur *c)
{
	if (c->keys != NULL)
		pfree(c->keys);
	if (c->pgens != NULL)
		pfree(c->pgens);
	if (c->is_ret != NULL)
		pfree(c->is_ret);
	if (c->home_buf != NULL)
		pfree(c->home_buf);
}

static void
rheap_push(uint32 *heap, uint32 *hsize, uint32 idx, const RoutePartCur *curs)
{
	uint32		p = (*hsize)++;

	while (p > 0)
	{
		uint32		par = (p - 1) >> 1;

		if (sift_ent_route_part_rec_cmp(&curs[heap[par]].cur, &curs[idx].cur) <= 0)
			break;
		heap[p] = heap[par];
		p = par;
	}
	heap[p] = idx;
}

static void
rheap_sift_down(uint32 *heap, uint32 hsize, const RoutePartCur *curs)
{
	uint32		p = 0;

	for (;;)
	{
		uint32		l = p * 2 + 1,
					r = l + 1,
					best = p;

		if (l < hsize && sift_ent_route_part_rec_cmp(&curs[heap[l]].cur, &curs[heap[best]].cur) < 0)
			best = l;
		if (r < hsize && sift_ent_route_part_rec_cmp(&curs[heap[r]].cur, &curs[heap[best]].cur) < 0)
			best = r;
		if (best == p)
			break;
		{
			uint32		tmp = heap[p];

			heap[p] = heap[best];
			heap[best] = tmp;
		}
		p = best;
	}
}

static bool
kway_next(RoutePartCur *curs, uint32 *heap, uint32 *hsize, SiftEntRoutePartRec *out)
{
	SiftEntRoutePartRec best;

	if (*hsize == 0)
		return false;
	best = curs[heap[0]].cur;
	while (*hsize > 0 && sift_ent_route_part_rec_cmp(&curs[heap[0]].cur, &best) == 0)
	{
		uint32		s = heap[0];

		route_cur_next(&curs[s]);
		if (curs[s].valid)
			rheap_sift_down(heap, *hsize, curs);
		else if (--(*hsize) > 0)
		{
			heap[0] = heap[*hsize];
			rheap_sift_down(heap, *hsize, curs);
		}
	}
	*out = best;
	return true;
}

static void
route_merge_parts(SiftScopeWrite *out, const SiftScopeSection *secs, uint32 nsecs,
				  const uint64 *retired_gens, uint32 nretired, uint64 max_part_gen)
{
	RoutePartCur *curs;
	uint32	   *heap;
	uint32		hsize = 0;
	uint64	   *ret_sorted = NULL;
	U64Set		key_set = {0},
				pgen_set = {0};
	uint64		nent = 0,
				words = 0,
				nentries = 0;
	SiftEntRoutePartRec rec;
	bool		have_ent = false;
	int64		cur_ent = 0,
				last_home = 0;
	uint64		cur_dhomes = 0;

	if (nsecs == 0)
	{
		write_empty_route_parts(out, max_part_gen);
		return;
	}
	if (nretired > 0)
	{
		ret_sorted = memcpy(palloc(nretired * sizeof(uint64)), retired_gens, nretired * sizeof(uint64));
		qsort(ret_sorted, nretired, sizeof(uint64), sift_cmp_u64);
	}
	curs = palloc0(nsecs * sizeof(*curs));
	heap = palloc(nsecs * sizeof(uint32));
	for (uint32 i = 0; i < nsecs; i++)
	{
		route_cur_init(&curs[i], &secs[i], i == 0 ? ret_sorted : NULL, i == 0 ? nretired : 0, max_part_gen);
		if (curs[i].valid)
			rheap_push(heap, &hsize, i, curs);
	}

	while (kway_next(curs, heap, &hsize, &rec))
	{
		CHECK_FOR_INTERRUPTS();
		nentries++;
		u64set_add(&pgen_set, rec.part_gen);
		if (!have_ent || rec.entity_id != cur_ent)
		{
			if (have_ent)
			{
				nent++;
				words += cur_dhomes > 1 ? 1 + cur_dhomes : 0;
			}
			have_ent = true;
			cur_ent = rec.entity_id;
			last_home = rec.home;
			cur_dhomes = 1;
			u64set_add(&key_set, (uint64) rec.home);
		}
		else if (rec.home != last_home)
		{
			last_home = rec.home;
			cur_dhomes++;
			u64set_add(&key_set, (uint64) rec.home);
		}
	}
	if (have_ent)
	{
		nent++;
		words += cur_dhomes > 1 ? 1 + cur_dhomes : 0;
	}
	if (nentries == 0)
	{
		write_empty_route_parts(out, max_part_gen);
		goto done;
	}
	check_route_limits(nent, key_set.n, words, nentries);

	{
		int64	   *keys = (int64 *) key_set.vals;
		uint64	   *pgens = pgen_set.vals;
		SiftEntRouteHeader hd = {
			.magic = SIFT_ENT_ROUTE_MAGIC,
			.version = SIFT_ENT_ROUTE_VER,
			.flags = SIFT_ENT_ROUTE_HAS_PARTS,
			.nentities = (uint32) nent,
			.noverflow = (uint32) words,
			.nhome_keys = key_set.n,
			.nfences = (uint32) ((nent + SIFT_ENT_ROUTE_FENCE - 1) / SIFT_ENT_ROUTE_FENCE),
			.max_part_gen = max_part_gen
		};
		SiftEntRoutePartsHdr ph = {.magic = SIFT_ENT_ROUTE_PARTS_MAGIC, .nparts = pgen_set.n, .nentries = (uint32) nentries};
		uint64		plim = temp_file_limit == 0 ? (uint64) (MaxAllocSize / 2) - 1 : (uint64) SIFT_SCPOOL_BLK;
		SiftScopePool ids_p,
					refs_p,
					over_p,
					tr_p;
		uint32	   *ehomes = palloc((Size) Max(key_set.n, 1) * sizeof(uint32));
		uint32		en = 0,
					overflow = 0,
					e_idx = 0;

		qsort(keys, key_set.n, sizeof(int64), sift_cmp_i64);
		qsort(pgens, pgen_set.n, sizeof(uint64), sift_cmp_u64);
		sift_scope_write(out, &hd, sizeof(hd));
		sift_scope_write(out, keys, (uint64) key_set.n * sizeof(int64));

		sift_scpool_init(&ids_p, CurrentMemoryContext, plim);
		sift_scpool_init(&refs_p, CurrentMemoryContext, plim);
		sift_scpool_init(&over_p, CurrentMemoryContext, plim);
		sift_scpool_init(&tr_p, CurrentMemoryContext, plim);

		hsize = 0;
		for (uint32 i = 0; i < nsecs; i++)
		{
			route_cur_rewind(&curs[i]);
			if (curs[i].valid)
				rheap_push(heap, &hsize, i, curs);
		}
		have_ent = false;
		while (kway_next(curs, heap, &hsize, &rec))
		{
			uint32		hidx = i64_index(keys, key_set.n, rec.home);
			uint32		pidx = u64_index(pgens, pgen_set.n, rec.part_gen);
			SiftEntRoutePartTriple tr;

			CHECK_FOR_INTERRUPTS();
			if (!have_ent || rec.entity_id != cur_ent)
			{
				if (have_ent)
				{
					uint32		ref = en == 1 ? ehomes[0] : (overflow | SIFT_ENT_ROUTE_MULTI);

					sift_scpool_append(&refs_p, &ref, sizeof(ref));
					if (en > 1)
					{
						sift_scpool_append(&over_p, &en, sizeof(en));
						sift_scpool_append(&over_p, ehomes, (uint64) en * sizeof(uint32));
						overflow += 1 + en;
					}
					e_idx++;
				}
				have_ent = true;
				cur_ent = rec.entity_id;
				if (e_idx % SIFT_ENT_ROUTE_FENCE == 0)
					sift_scope_write(out, &cur_ent, sizeof(cur_ent));
				sift_scpool_append(&ids_p, &cur_ent, sizeof(cur_ent));
				ehomes[0] = hidx;
				en = 1;
			}
			else if (ehomes[en - 1] != hidx)
			{
				SIFT_INVARIANT(en < key_set.n, "scope route: entity home count exceeds distinct keys");
				ehomes[en++] = hidx;
			}
			tr = (SiftEntRoutePartTriple) {.entity_idx = e_idx, .home_idx = hidx, .part_idx = pidx};
			sift_scpool_append(&tr_p, &tr, sizeof(tr));
		}
		if (have_ent)
		{
			uint32		ref = en == 1 ? ehomes[0] : (overflow | SIFT_ENT_ROUTE_MULTI);

			sift_scpool_append(&refs_p, &ref, sizeof(ref));
			if (en > 1)
			{
				sift_scpool_append(&over_p, &en, sizeof(en));
				sift_scpool_append(&over_p, ehomes, (uint64) en * sizeof(uint32));
			}
		}
		pfree(ehomes);
		{
			SiftScopeSection sec;

			sec = sift_scpool_section(&ids_p);
			sift_scope_stream_range(out, &sec, 0, sec.len);
			sift_scpool_close(&ids_p);

			sec = sift_scpool_section(&refs_p);
			sift_scope_stream_range(out, &sec, 0, sec.len);
			sift_scpool_close(&refs_p);
			sift_scope_write_pad(out);

			sec = sift_scpool_section(&over_p);
			sift_scope_stream_range(out, &sec, 0, sec.len);
			sift_scpool_close(&over_p);
			sift_scope_write_pad(out);

			sift_scope_write(out, &ph, sizeof(ph));
			sift_scope_write(out, pgens, (uint64) pgen_set.n * sizeof(uint64));
			sec = sift_scpool_section(&tr_p);
			sift_scope_stream_range(out, &sec, 0, sec.len);
			sift_scpool_close(&tr_p);
			sift_scope_write_pad(out);
		}
	}

done:
	for (uint32 i = 0; i < nsecs; i++)
		route_cur_close(&curs[i]);
	pfree(curs);
	pfree(heap);
	if (ret_sorted != NULL)
		pfree(ret_sorted);
	u64set_free(&key_set);
	u64set_free(&pgen_set);
}

void
sift_ent_route_delta_merge(SiftScopeWrite *out, const SiftScopeSection *old_sec,
						   const SiftScopeSection *new_sec,
						   const uint64 *retired_gens, uint32 nretired,
						   uint64 max_part_gen)
{
	SiftScopeSection secs[2] = {
		old_sec != NULL ? *old_sec : (SiftScopeSection) {0},
		new_sec != NULL ? *new_sec : (SiftScopeSection) {0}
	};

	route_merge_parts(out, secs, 2, retired_gens, nretired, max_part_gen);
}

void
sift_ent_route_union(SiftScopeWrite *out, const SiftScopeSection *secs, uint32 nsecs, uint64 max_part_gen)
{
	route_merge_parts(out, secs, nsecs, NULL, 0, max_part_gen);
}
