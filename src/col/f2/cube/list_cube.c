/*
 * col/f2/cube/list_cube.c - Format 2.5 SEC_SCOPE_LIST_CUBE (0x0425) builder,
 * merger, and reader. Portable (core/host.h only).
 */
/* check-memory: allow-allocs bounded by SIFT_SLC_MAX_STRINGS and SIFT_SLC_MAX_CELLS */
#include "core/host.h"
#include "col/f2/cube/list_cube.h"
#include "col/f2/cube/meta.h"
#include "col/compress.h"
#include "core/memtrack.h"
#include <math.h>

typedef struct SlcCellKey
{
	int64		scope_key;
	uint8		group_idx;
	int32		month;
	int32		str_id[SIFT_SLC_MAX_STR];
} SlcCellKey;

typedef struct SlcCellEntry
{
	SlcCellKey	key;
	uint64		elem_count;
	uint64		val_count[SIFT_SLC_MAX_VAL];
	double		val_sum[SIFT_SLC_MAX_VAL];
	double		val_comp[SIFT_SLC_MAX_VAL];
	double		val_min[SIFT_SLC_MAX_VAL];
	double		val_max[SIFT_SLC_MAX_VAL];
} SlcCellEntry;

struct SiftScopeListCubeBuilder
{
	MemoryContext mcxt;
	uint16		ngroups;
	SiftScopeListCubeGroup groups[SIFT_SLC_MAX_GROUPS];
	/* String dictionary */
	uint32		nstrings;
	uint32		str_cap;
	char	  **strs;
	uint32	   *str_lens;
	uint32	   *str_slots;
	uint32		str_nslots;
	/* Cell hash table */
	uint32		ncells;
	uint32		cell_cap;
	SlcCellEntry *cells;
	uint32	   *cell_slots;
	uint32		cell_nslots;
};

static uint32
slc_hash_bytes(const char *s, uint32 len)
{
	uint32		h = 2166136261U;

	for (uint32 i = 0; i < len; i++)
		h = (h ^ (uint8) s[i]) * 16777619U;
	return h;
}

static uint32
hash_cell_key(const SlcCellKey *k)
{
	uint64		h = (uint64) k->scope_key * UINT64CONST(0x9E3779B97F4A7C15);

	h ^= ((uint64) k->group_idx << 32) | (uint32) k->month;
	for (int i = 0; i < SIFT_SLC_MAX_STR; i++)
	{
		h ^= (uint32) k->str_id[i];
		h *= UINT64CONST(0xBF58476D1CE4E5B9);
	}
	return (uint32) (h ^ (h >> 32));
}

static bool
cell_key_eq(const SlcCellKey *a, const SlcCellKey *b)
{
	if (a->scope_key != b->scope_key || a->group_idx != b->group_idx || a->month != b->month)
		return false;
	for (int i = 0; i < SIFT_SLC_MAX_STR; i++)
		if (a->str_id[i] != b->str_id[i])
			return false;
	return true;
}

static void
slc_kahan_add(double *sum, double *comp, double v)
{
	double		t = *sum + v;

	*comp += fabs(*sum) >= fabs(v) ? (*sum - t) + v : (v - t) + *sum;
	*sum = t;
}

SiftScopeListCubeBuilder *
sift_slc_builder_new(const SiftScopeListCubeGroup *groups, uint16 ngroups)
{
	MemoryContext mcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift scope list cube");
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftScopeListCubeBuilder *b = palloc0(sizeof(*b));

	b->mcxt = mcxt;
	b->ngroups = Min(ngroups, (uint16) SIFT_SLC_MAX_GROUPS);
	if (b->ngroups > 0)
		memcpy(b->groups, groups, b->ngroups * sizeof(*groups));
	b->str_cap = 64;
	b->strs = palloc(b->str_cap * sizeof(char *));
	b->str_lens = palloc(b->str_cap * sizeof(uint32));
	b->str_nslots = 128;
	b->str_slots = palloc0(b->str_nslots * sizeof(uint32));
	b->cell_cap = 256;
	b->cells = palloc(b->cell_cap * sizeof(SlcCellEntry));
	b->cell_nslots = 512;
	b->cell_slots = palloc0(b->cell_nslots * sizeof(uint32));
	MemoryContextSwitchTo(old);
	return b;
}

void
sift_slc_builder_free(SiftScopeListCubeBuilder *b)
{
	if (b != NULL)
		MemoryContextDelete(b->mcxt);
}

void
sift_slc_builder_invalidate(SiftScopeListCubeBuilder *b, uint8 group_idx)
{
	if (b != NULL && group_idx < b->ngroups)
		b->groups[group_idx].complete = 0;
}

static void
slc_grow_strings(SiftScopeListCubeBuilder *b)
{
	uint32		ncap = Min(b->str_cap * 2, (uint32) SIFT_SLC_MAX_STRINGS);

	b->strs = repalloc(b->strs, (Size) ncap * sizeof(char *));
	b->str_lens = repalloc(b->str_lens, (Size) ncap * sizeof(uint32));
	b->str_cap = ncap;
}

static void
slc_grow_cells(SiftScopeListCubeBuilder *b)
{
	uint32		ncap = Min(b->cell_cap * 2, (uint32) SIFT_SLC_MAX_CELLS);

	b->cells = repalloc(b->cells, (Size) ncap * sizeof(SlcCellEntry));
	b->cell_cap = ncap;
}

void
sift_slc_rehash_slots(uint32 **slots_ptr, uint32 *nslots_ptr, uint32 n,
					  uint32 (*hash_fn) (const void *ctx, uint32 idx), const void *ctx)
{
	uint32		ns = *nslots_ptr * 2;
	uint32	   *slots = palloc0((Size) ns * sizeof(uint32));
	uint32		nmask = ns - 1;

	for (uint32 i = 0; i < n; i++)
	{
		uint32		p = hash_fn(ctx, i) & nmask;

		while (slots[p] != 0)
			p = (p + 1) & nmask;
		slots[p] = i + 1;
	}
	pfree(*slots_ptr);
	*slots_ptr = slots;
	*nslots_ptr = ns;
}

static uint32
slc_cell_hash_at(const void *ctx, uint32 idx)
{
	const SiftScopeListCubeBuilder *b = (const SiftScopeListCubeBuilder *) ctx;

	return hash_cell_key(&b->cells[idx].key);
}

static uint32
slc_str_hash_at(const void *ctx, uint32 idx)
{
	const SiftScopeListCubeBuilder *b = (const SiftScopeListCubeBuilder *) ctx;

	return slc_hash_bytes(b->strs[idx], b->str_lens[idx]);
}

static int32
slc_intern_str(SiftScopeListCubeBuilder *b, const char *s, uint32 len)
{
	uint32		mask = b->str_nslots - 1;
	uint32		pos = slc_hash_bytes(s, len) & mask;

	while (b->str_slots[pos] != 0)
	{
		uint32		id = b->str_slots[pos] - 1;

		if (b->str_lens[id] == len && (len == 0 || memcmp(b->strs[id], s, len) == 0))
			return (int32) id;
		pos = (pos + 1) & mask;
	}
	if (b->nstrings >= SIFT_SLC_MAX_STRINGS)
		return -2;
	{
		MemoryContext old = MemoryContextSwitchTo(b->mcxt);
		uint32		id = b->nstrings++;
		char	   *copy = palloc(len + 1);

		if (len > 0)
			memcpy(copy, s, len);
		copy[len] = '\0';
		if (b->nstrings > b->str_cap)
			slc_grow_strings(b);
		b->strs[id] = copy;
		b->str_lens[id] = len;
		b->str_slots[pos] = id + 1;
		if (b->nstrings * 2 >= b->str_nslots)
			sift_slc_rehash_slots(&b->str_slots, &b->str_nslots, b->nstrings, slc_str_hash_at, b);
		MemoryContextSwitchTo(old);
		return (int32) id;
	}
}

int32
sift_slc_probe_slot(const uint32 *slots, uint32 nslots, uint32 hash,
					bool (*eq_fn) (const void *ctx, uint32 idx, const void *key),
					const void *ctx, const void *key, uint32 *pos_out)
{
	uint32		mask = nslots - 1;
	uint32		pos = hash & mask;

	while (slots[pos] != 0)
	{
		uint32		id = slots[pos] - 1;

		if (eq_fn(ctx, id, key))
			return (int32) id;
		pos = (pos + 1) & mask;
	}
	*pos_out = pos;
	return -1;
}

static bool
slc_cell_eq_at(const void *ctx, uint32 idx, const void *key)
{
	const SiftScopeListCubeBuilder *b = (const SiftScopeListCubeBuilder *) ctx;

	return cell_key_eq(&b->cells[idx].key, (const SlcCellKey *) key);
}

static SlcCellEntry *
slc_find_or_add_cell(SiftScopeListCubeBuilder *b, const SlcCellKey *k)
{
	uint32		pos = 0;
	int32		found = sift_slc_probe_slot(b->cell_slots, b->cell_nslots, hash_cell_key(k),
											slc_cell_eq_at, b, k, &pos);

	if (found >= 0)
		return &b->cells[found];
	if (b->ncells >= SIFT_SLC_MAX_CELLS)
		return NULL;
	{
		MemoryContext old = MemoryContextSwitchTo(b->mcxt);
		uint32		id = b->ncells++;

		if (b->ncells > b->cell_cap)
			slc_grow_cells(b);
		memset(&b->cells[id], 0, sizeof(SlcCellEntry));
		b->cells[id].key = *k;
		b->cell_slots[pos] = id + 1;
		if (b->ncells * 2 >= b->cell_nslots)
			sift_slc_rehash_slots(&b->cell_slots, &b->cell_nslots, b->ncells, slc_cell_hash_at, b);
		MemoryContextSwitchTo(old);
		return &b->cells[id];
	}
}

void
sift_slc_builder_add(SiftScopeListCubeBuilder *b, uint8 group_idx, int64 scope_key, int32 month,
					 const char *const *strs, const uint32 *str_lens, const bool *str_nulls,
					 const double *vals, const bool *val_nulls)
{
	SiftScopeListCubeGroup *g;
	SlcCellKey	k;
	SlcCellEntry *e;

	if (b == NULL || group_idx >= b->ngroups || !b->groups[group_idx].complete)
		return;
	g = &b->groups[group_idx];
	k.scope_key = scope_key;
	k.group_idx = group_idx;
	k.month = month;
	for (int i = 0; i < SIFT_SLC_MAX_STR; i++)
	{
		if (i < g->nstr && !str_nulls[i])
		{
			int32		sid = slc_intern_str(b, strs[i], str_lens[i]);

			if (sid < 0)
			{
				g->complete = 0;
				return;
			}
			k.str_id[i] = sid;
		}
		else
			k.str_id[i] = -1;
	}
	e = slc_find_or_add_cell(b, &k);
	if (e == NULL)
	{
		g->complete = 0;
		return;
	}
	e->elem_count++;
	for (int v = 0; v < g->nval; v++)
	{
		if (val_nulls[v])
			continue;
		if (!isfinite(vals[v]))
		{
			g->complete = 0;
			return;
		}
		if (e->val_count[v] == 0)
			e->val_min[v] = e->val_max[v] = vals[v];
		else
		{
			if (vals[v] < e->val_min[v])
				e->val_min[v] = vals[v];
			if (vals[v] > e->val_max[v])
				e->val_max[v] = vals[v];
		}
		e->val_count[v]++;
		slc_kahan_add(&e->val_sum[v], &e->val_comp[v], vals[v]);
	}
}

static int
cmp_cell_entry(const void *a, const void *b)
{
	const SlcCellEntry *ca = (const SlcCellEntry *) a;
	const SlcCellEntry *cb = (const SlcCellEntry *) b;

	if (ca->key.scope_key != cb->key.scope_key)
		return ca->key.scope_key < cb->key.scope_key ? -1 : 1;
	if (ca->key.group_idx != cb->key.group_idx)
		return ca->key.group_idx < cb->key.group_idx ? -1 : 1;
	if (ca->key.month != cb->key.month)
		return ca->key.month < cb->key.month ? -1 : 1;
	for (int i = 0; i < SIFT_SLC_MAX_STR; i++)
		if (ca->key.str_id[i] != cb->key.str_id[i])
			return ca->key.str_id[i] < cb->key.str_id[i] ? -1 : 1;
	return 0;
}

bool
sift_slc_builder_finish(SiftScopeListCubeBuilder *b, StringInfo out)
{
	bool		any_complete = false;
	uint32		kept = 0;
	uint32		nkeys = 0;
	uint32	   *dict_offs;
	uint64		dict_bytes = 0;
	SiftScopeListCubeHdr hdr;
	SiftScopeListCubeKeyEntry *kdir = NULL;
	StringInfoData payload;

	if (b == NULL || b->ngroups == 0)
		return false;
	for (uint16 g = 0; g < b->ngroups; g++)
		if (b->groups[g].complete)
			any_complete = true;
	if (!any_complete)
		return false;

	for (uint32 i = 0; i < b->ncells; i++)
		if (b->groups[b->cells[i].key.group_idx].complete)
			b->cells[kept++] = b->cells[i];
	if (kept > 1)
		qsort(b->cells, kept, sizeof(SlcCellEntry), cmp_cell_entry);

	for (uint32 i = 0; i < kept;)
	{
		int64		sk = b->cells[i].key.scope_key;

		nkeys++;
		while (i < kept && b->cells[i].key.scope_key == sk)
			i++;
	}

	initStringInfo(&payload);
	if (nkeys > 0)
		kdir = palloc0(nkeys * sizeof(*kdir));

	{
		uint32		ki = 0;

		for (uint32 i = 0; i < kept;)
		{
			int64		sk = b->cells[i].key.scope_key;
			uint32		j = i;
			uint32		nc;
			SiftScopeListCubeCell *raw;
			uint32		raw_len;

			while (j < kept && b->cells[j].key.scope_key == sk)
				j++;
			nc = j - i;
			raw_len = nc * sizeof(SiftScopeListCubeCell);
			raw = palloc0(raw_len);
			for (uint32 c = 0; c < nc; c++)
			{
				const SlcCellEntry *src = &b->cells[i + c];
				SiftScopeListCubeCell *dst = &raw[c];

				dst->group_idx = src->key.group_idx;
				dst->month = src->key.month;
				memcpy(dst->str_id, src->key.str_id, sizeof(dst->str_id));
				dst->elem_count = src->elem_count;
				for (int v = 0; v < SIFT_SLC_MAX_VAL; v++)
				{
					dst->val_count[v] = src->val_count[v];
					dst->val_sum[v] = src->val_sum[v] + src->val_comp[v];
					dst->val_min[v] = src->val_min[v];
					dst->val_max[v] = src->val_max[v];
				}
			}
			kdir[ki].scope_key = sk;
			kdir[ki].off = (uint64) payload.len;
			kdir[ki].raw_len = raw_len;
			kdir[ki].ncells = nc;

			Size		bound = sift_colz_available(SIFT_CC_ALG_LZ4) ? sift_colz_bound(SIFT_CC_ALG_LZ4, raw_len) : 0;
			char	   *comp = bound > 0 ? palloc(bound) : NULL;
			Size		clen = comp != NULL ? sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw, raw_len, comp, bound) : 0;

			if (clen > 0 && clen < raw_len)
			{
				appendBinaryStringInfo(&payload, comp, (int) clen);
				kdir[ki].comp_len = (uint32) clen;
				kdir[ki].flags = SIFT_SLC_KEY_LZ4;
			}
			else
			{
				appendBinaryStringInfo(&payload, (const char *) raw, (int) raw_len);
				kdir[ki].comp_len = raw_len;
				kdir[ki].flags = 0;
			}
			if (comp != NULL)
				pfree(comp);
			pfree(raw);
			ki++;
			i = j;
		}
	}

	dict_offs = palloc((b->nstrings + 1) * sizeof(uint32));
	for (uint32 i = 0; i < b->nstrings; i++)
	{
		dict_offs[i] = (uint32) dict_bytes;
		dict_bytes += b->str_lens[i];
	}
	dict_offs[b->nstrings] = (uint32) dict_bytes;

	memset(&hdr, 0, sizeof(hdr));
	hdr.magic = SIFT_SLC_MAGIC;
	hdr.version = SIFT_SLC_VER;
	hdr.ngroups = b->ngroups;
	hdr.nkeys = nkeys;
	hdr.nstrings = b->nstrings;
	hdr.groups_off = sizeof(hdr);
	hdr.dict_off = hdr.groups_off + (uint64) b->ngroups * sizeof(SiftScopeListCubeGroup);
	hdr.dict_bytes = dict_bytes;
	hdr.key_dir_off = hdr.dict_off + (uint64) (b->nstrings + 1) * sizeof(uint32) + dict_bytes;
	hdr.payload_off = hdr.key_dir_off + (uint64) nkeys * sizeof(SiftScopeListCubeKeyEntry);

	appendBinaryStringInfo(out, (const char *) &hdr, (int) sizeof(hdr));
	appendBinaryStringInfo(out, (const char *) b->groups, (int) (b->ngroups * sizeof(SiftScopeListCubeGroup)));
	appendBinaryStringInfo(out, (const char *) dict_offs, (int) ((b->nstrings + 1) * sizeof(uint32)));
	for (uint32 i = 0; i < b->nstrings; i++)
		if (b->str_lens[i] > 0)
			appendBinaryStringInfo(out, b->strs[i], (int) b->str_lens[i]);
	if (nkeys > 0)
		appendBinaryStringInfo(out, (const char *) kdir, (int) (nkeys * sizeof(SiftScopeListCubeKeyEntry)));
	if (payload.len > 0)
		appendBinaryStringInfo(out, payload.data, payload.len);

	pfree(dict_offs);
	if (kdir != NULL)
		pfree(kdir);
	pfree(payload.data);
	return true;
}

bool
sift_slc_read_header(const SiftScopeSection *sec, SiftScopeListCubeHdr *hdr,
					 SiftScopeListCubeGroup *groups)
{
	if (sec == NULL || sec->len < sizeof(*hdr))
		return false;
	sift_scope_bytes_read(sec, 0, sizeof(*hdr), hdr);
	if (hdr->magic != SIFT_SLC_MAGIC || hdr->version != SIFT_SLC_VER ||
		hdr->ngroups == 0 || hdr->ngroups > SIFT_SLC_MAX_GROUPS)
		return false;
	if (hdr->groups_off + (uint64) hdr->ngroups * sizeof(SiftScopeListCubeGroup) > sec->len ||
		hdr->dict_off + (uint64) (hdr->nstrings + 1) * sizeof(uint32) + hdr->dict_bytes > sec->len ||
		hdr->key_dir_off + (uint64) hdr->nkeys * sizeof(SiftScopeListCubeKeyEntry) > sec->len ||
		hdr->payload_off > sec->len)
		return false;
	if (groups != NULL)
		sift_scope_bytes_read(sec, hdr->groups_off, (uint64) hdr->ngroups * sizeof(SiftScopeListCubeGroup), groups);
	return true;
}

bool
sift_slc_read_dict(const SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
				   uint32 **offs_out, char **data_out)
{
	uint64		olen = (uint64) (hdr->nstrings + 1) * sizeof(uint32);
	uint32	   *offs;
	char	   *data;

	offs = palloc(olen);
	sift_scope_bytes_read(sec, hdr->dict_off, olen, offs);
	data = palloc(Max(hdr->dict_bytes, 1));
	if (hdr->dict_bytes > 0)
		sift_scope_bytes_read(sec, hdr->dict_off + olen, hdr->dict_bytes, data);
	*offs_out = offs;
	*data_out = data;
	return true;
}

bool
sift_slc_read_key(const SiftScopeSection *sec, const SiftScopeListCubeHdr *hdr,
				  int64 scope_key, SiftScopeListCubeCell **cells_out, uint32 *ncells_out)
{
	uint32		lo = 0,
				hi = hdr->nkeys;
	SiftScopeListCubeKeyEntry ke;
	bool		found = false;

	*cells_out = NULL;
	*ncells_out = 0;
	while (lo < hi)
	{
		uint32		mid = lo + ((hi - lo) >> 1);

		sift_scope_bytes_read(sec, hdr->key_dir_off + (uint64) mid * sizeof(ke), sizeof(ke), &ke);
		if (ke.scope_key == scope_key)
		{
			found = true;
			break;
		}
		if (ke.scope_key < scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (!found || ke.ncells == 0)
		return true;
	if (hdr->payload_off + ke.off + ke.comp_len > sec->len ||
		ke.raw_len != ke.ncells * sizeof(SiftScopeListCubeCell))
		return false;
	{
		SiftScopeListCubeCell *cells = palloc(ke.raw_len);

		if (ke.flags & SIFT_SLC_KEY_LZ4)
		{
			char	   *comp = palloc(ke.comp_len);
			bool		ok_dec;

			sift_scope_bytes_read(sec, hdr->payload_off + ke.off, ke.comp_len, comp);
			ok_dec = sift_colz_decompress(SIFT_CC_ALG_LZ4, comp, ke.comp_len, cells, ke.raw_len);
			pfree(comp);
			if (!ok_dec)
			{
				pfree(cells);
				return false;
			}
		}
		else
			sift_scope_bytes_read(sec, hdr->payload_off + ke.off, ke.raw_len, cells);
		*cells_out = cells;
		*ncells_out = ke.ncells;
	}
	return true;
}

static void
slc_builder_merge_cell(SiftScopeListCubeBuilder *b, uint8 gidx, int64 sk, int32 month,
					   const int32 *str_ids, const SiftScopeListCubeCell *c)
{
	SlcCellKey	k;
	SlcCellEntry *e;

	if (!b->groups[gidx].complete)
		return;
	k.scope_key = sk;
	k.group_idx = gidx;
	k.month = month;
	memcpy(k.str_id, str_ids, sizeof(k.str_id));
	e = slc_find_or_add_cell(b, &k);
	if (e == NULL)
	{
		b->groups[gidx].complete = 0;
		return;
	}
	e->elem_count += c->elem_count;
	for (int v = 0; v < b->groups[gidx].nval; v++)
	{
		if (c->val_count[v] == 0)
			continue;
		if (e->val_count[v] == 0)
		{
			e->val_min[v] = c->val_min[v];
			e->val_max[v] = c->val_max[v];
		}
		else
		{
			if (c->val_min[v] < e->val_min[v])
				e->val_min[v] = c->val_min[v];
			if (c->val_max[v] > e->val_max[v])
				e->val_max[v] = c->val_max[v];
		}
		e->val_count[v] += c->val_count[v];
		slc_kahan_add(&e->val_sum[v], &e->val_comp[v], c->val_sum[v]);
	}
}

bool
sift_slc_merge(const SiftScopeMeta *const *src, uint32 nsrc, StringInfo out)
{
	SiftScopeListCubeHdr h0;
	SiftScopeListCubeGroup g0[SIFT_SLC_MAX_GROUPS];
	SiftScopeListCubeBuilder *b;
	bool		ok;

	if (nsrc == 0)
		return false;
	for (uint32 i = 0; i < nsrc; i++)
		if (src[i]->list_cube.len == 0)
			return false;
	if (!sift_slc_read_header(&src[0]->list_cube, &h0, g0))
		return false;
	for (uint32 i = 1; i < nsrc; i++)
	{
		SiftScopeListCubeHdr hi;
		SiftScopeListCubeGroup gi[SIFT_SLC_MAX_GROUPS];

		if (!sift_slc_read_header(&src[i]->list_cube, &hi, gi) || hi.ngroups != h0.ngroups)
			return false;
		for (uint16 g = 0; g < h0.ngroups; g++)
		{
			if (gi[g].parent_leaf != g0[g].parent_leaf || gi[g].nstr != g0[g].nstr || gi[g].nval != g0[g].nval ||
				memcmp(gi[g].str_leaf, g0[g].str_leaf, sizeof(g0[g].str_leaf)) != 0 ||
				memcmp(gi[g].val_leaf, g0[g].val_leaf, sizeof(g0[g].val_leaf)) != 0)
				return false;
			if (!gi[g].complete)
				g0[g].complete = 0;
		}
	}

	b = sift_slc_builder_new(g0, h0.ngroups);
	for (uint32 i = 0; i < nsrc; i++)
	{
		SiftScopeListCubeHdr hi;
		uint32	   *offs = NULL;
		char	   *data = NULL;
		int32	   *smap = NULL;

		if (!sift_slc_read_header(&src[i]->list_cube, &hi, NULL))
		{
			sift_slc_builder_free(b);
			return false;
		}
		sift_slc_read_dict(&src[i]->list_cube, &hi, &offs, &data);
		if (hi.nstrings > 0)
		{
			smap = palloc(hi.nstrings * sizeof(int32));
			for (uint32 s = 0; s < hi.nstrings; s++)
				smap[s] = slc_intern_str(b, data + offs[s], offs[s + 1] - offs[s]);
		}
		for (uint32 k = 0; k < hi.nkeys; k++)
		{
			SiftScopeListCubeKeyEntry ke;
			SiftScopeListCubeCell *cells = NULL;
			uint32		ncells = 0;

			sift_scope_bytes_read(&src[i]->list_cube, hi.key_dir_off + (uint64) k * sizeof(ke), sizeof(ke), &ke);
			if (!sift_slc_read_key(&src[i]->list_cube, &hi, ke.scope_key, &cells, &ncells))
			{
				if (smap != NULL) pfree(smap);
				pfree(offs);
				pfree(data);
				sift_slc_builder_free(b);
				return false;
			}
			for (uint32 c = 0; c < ncells; c++)
			{
				uint8		gidx = cells[c].group_idx;
				int32		mapped[SIFT_SLC_MAX_STR];
				bool		bad = false;

				if (gidx >= b->ngroups || !b->groups[gidx].complete)
					continue;
				for (int s = 0; s < SIFT_SLC_MAX_STR; s++)
				{
					int32		old_id = cells[c].str_id[s];

					if (old_id < 0)
						mapped[s] = -1;
					else if ((uint32) old_id >= hi.nstrings || smap[old_id] < 0)
					{
						bad = true;
						break;
					}
					else
						mapped[s] = smap[old_id];
				}
				if (bad)
					b->groups[gidx].complete = 0;
				else
					slc_builder_merge_cell(b, gidx, ke.scope_key, cells[c].month, mapped, &cells[c]);
			}
			if (cells != NULL)
				pfree(cells);
		}
		if (smap != NULL)
			pfree(smap);
		pfree(offs);
		pfree(data);
	}
	ok = sift_slc_builder_finish(b, out);
	sift_slc_builder_free(b);
	return ok;
}
