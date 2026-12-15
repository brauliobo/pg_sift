/*
 * agg/win/dict.c - partition-owned string dictionary for window frame buffers (agg/win/dict.h).
 */
/* check-memory: allow-allocs dictionary storage inside partition context bounded by frame max_bytes */
#include "postgres.h"

#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/memutils.h"

#include "agg/kern/kern.h"
#include "agg/win/dict.h"
#include "core/sift.h"

void
sift_win_dict_reset(SiftWinDict *d)
{
	d->vals = NULL;
	d->len = NULL;
	d->hashes = NULL;
	d->ht = NULL;
	d->n = 0;
	d->cap = 0;
	d->ht_cap = 0;
	d->bytes = 0;
}

static bool
dict_find(const SiftWinDict *d, const uint8 *p, uint32 len, uint64 h, uint32 *code_out)
{
	uint32		mask,
				slot;

	if (d->ht_cap == 0)
		return false;
	mask = d->ht_cap - 1;
	slot = (uint32) h & mask;
	for (;;)
	{
		const uint32 ent = d->ht[slot];

		if (ent == 0)
			return false;
		{
			const uint32 c = ent - 1;

			if (d->hashes[c] == h && d->len[c] == len &&
				(len == 0 || memcmp(VARDATA_ANY(d->vals[c]), p, len) == 0))
			{
				if (code_out != NULL)
					*code_out = c;
				return true;
			}
		}
		slot = (slot + 1) & mask;
	}
}

uint64
sift_win_dict_extra_bytes(const SiftWinDict *d, const uint8 *p, uint32 len)
{
	const uint64 h = sift_aggk_hash_bytes(p, len);

	if (dict_find(d, p, len, h, NULL))
		return 0;
	return (uint64) VARHDRSZ + len + sizeof(text *) + sizeof(uint32) + sizeof(uint64);
}

static void
dict_rehash(SiftWinDict *d, uint32 new_ht_cap)
{
	uint32	   *nht = palloc0((Size) new_ht_cap * sizeof(uint32));
	const uint32 mask = new_ht_cap - 1;

	for (uint32 c = 0; c < d->n; c++)
	{
		uint32		slot = (uint32) d->hashes[c] & mask;

		while (nht[slot] != 0)
			slot = (slot + 1) & mask;
		nht[slot] = c + 1;
	}
	if (d->ht != NULL)
		pfree(d->ht);
	d->ht = nht;
	d->ht_cap = new_ht_cap;
}

uint32
sift_win_dict_intern(SiftWinDict *d, MemoryContext cx, const uint8 *p, uint32 len, uint64 *added)
{
	const uint64 h = sift_aggk_hash_bytes(p, len);
	uint32		code;
	MemoryContext old;
	uint64		inc = 0;

	if (dict_find(d, p, len, h, &code))
	{
		d->hits++;
		*added = 0;
		return code;
	}
	old = MemoryContextSwitchTo(cx);
	if (d->n == d->cap)
	{
		const uint32 ncap = d->cap ? d->cap * 2 : 32;
		const uint64 old_arr = (uint64) d->cap * (sizeof(text *) + sizeof(uint32) + sizeof(uint64));
		const uint64 new_arr = (uint64) ncap * (sizeof(text *) + sizeof(uint32) + sizeof(uint64));

		d->vals = d->vals ? repalloc(d->vals, (Size) ncap * sizeof(text *)) : palloc((Size) ncap * sizeof(text *));
		d->len = d->len ? repalloc(d->len, (Size) ncap * sizeof(uint32)) : palloc((Size) ncap * sizeof(uint32));
		d->hashes = d->hashes ? repalloc(d->hashes, (Size) ncap * sizeof(uint64)) : palloc((Size) ncap * sizeof(uint64));
		d->cap = ncap;
		inc += new_arr - old_arr;
	}
	if ((uint64) (d->n + 1) * 10 >= (uint64) d->ht_cap * 7)
	{
		const uint32 nht = d->ht_cap ? d->ht_cap * 2 : 64;

		inc += (uint64) (nht - d->ht_cap) * sizeof(uint32);
		dict_rehash(d, nht);
	}
	code = d->n++;
	d->vals[code] = cstring_to_text_with_len((const char *) p, (int) len);
	d->len[code] = len;
	d->hashes[code] = h;
	{
		const uint32 mask = d->ht_cap - 1;
		uint32		slot = (uint32) h & mask;

		while (d->ht[slot] != 0)
			slot = (slot + 1) & mask;
		d->ht[slot] = code + 1;
	}
	MemoryContextSwitchTo(old);
	inc += (uint64) VARHDRSZ + len;
	d->bytes += inc;
	d->entries++;
	*added = inc;
	return code;
}

SiftWinVarLoc *
sift_win_dict_spill(const SiftWinDict *d, MemoryContext cx, BufFile *var_spill, int64 *var_off)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftWinVarLoc *locs = palloc((Size) d->n * sizeof(SiftWinVarLoc));

	MemoryContextSwitchTo(old);
	for (uint32 c = 0; c < d->n; c++)
	{
		const text *t = d->vals[c];
		const Size	sz = VARSIZE_ANY(t);

		locs[c] = (SiftWinVarLoc) {.off = *var_off,.len = (uint32) sz};
		BufFileWrite(var_spill, (void *) t, sz);
		*var_off += (int64) sz;
	}
	return locs;
}

SiftWinVarLoc
sift_win_var_write(MemoryContext cxt, BufFile **var_spill, int64 *var_off,
				   bool is_str, bool typbyval, int16 typlen, Datum d, bool seek)
{
	Size		sz;
	char	   *buf;
	SiftWinVarLoc loc;

	if (*var_spill == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(cxt);

		*var_spill = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	if (is_str)
	{
		const text *t = (const text *) DatumGetPointer(d);

		sz = VARSIZE_ANY(t);
		buf = (char *) t;
	}
	else
	{
		char	   *at;

		sz = datumEstimateSpace(d, false, typbyval, typlen);
		buf = palloc(sz);
		at = buf;
		datumSerialize(d, false, typbyval, typlen, &at);
		sz = (Size) (at - buf);
	}
	if (seek)
		BufFileSeek(*var_spill, 0, *var_off, SEEK_SET);
	BufFileWrite(*var_spill, buf, sz);
	if (!is_str)
		pfree(buf);
	loc = (SiftWinVarLoc) {.off = *var_off,.len = (uint32) sz};
	*var_off += (int64) sz;
	return loc;
}

Datum
sift_win_var_read(BufFile *var_spill, const SiftWinVarLoc *loc, bool is_str, MemoryContext tmp_cx)
{
	MemoryContext old;
	char	   *buf;
	Datum		res;

	SIFT_INVARIANT(BufFileSeek(var_spill, 0, loc->off, SEEK_SET) == 0,
				   "window: could not seek frame varlena spill");
	old = MemoryContextSwitchTo(tmp_cx);
	buf = palloc(loc->len);
	BufFileReadExact(var_spill, buf, loc->len);
	if (is_str)
		res = PointerGetDatum(buf);
	else
	{
		bool		isnull = false;
		char	   *p = buf;

		res = datumRestore(&p, &isnull);
		pfree(buf);
	}
	MemoryContextSwitchTo(old);
	return res;
}
