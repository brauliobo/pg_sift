/*
 * col/f2/cube/sdict.c - canonical string dictionary for immutable scope summaries
 * (interning during build and 32/64-bit offset lookup from SEC_SCOPE_DICT).
 */
/* check-memory: allow-allocs dictionary arrays follow distinct dimension strings of one summary */
#include "core/host.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

void
sift_sdict_init(SiftScopeDict *d, MemoryContext mcxt)
{
	memset(d, 0, sizeof(*d));
	d->mcxt = mcxt;
}

static void
sdict_rehash(SiftScopeDict *d, uint32 nslot)
{
	uint32	   *slot = MemoryContextAllocZero(d->mcxt, sizeof(uint32) * nslot);

	for (uint32 c = 0; c < d->n; c++)
	{
		uint32		h = hash_bytes((const unsigned char *) d->str[c], d->len[c]) & (nslot - 1);

		while (slot[h] != 0)
			h = (h + 1) & (nslot - 1);
		slot[h] = c + 1;
	}
	if (d->slot != NULL)
		pfree(d->slot);
	d->slot = slot;
	d->nslot = nslot;
}

uint32
sift_sdict_intern(SiftScopeDict *d, const char *s, uint32 len)
{
	uint32		h;

	if (d->nslot == 0)
		sdict_rehash(d, 64);
	h = hash_bytes((const unsigned char *) s, len) & (d->nslot - 1);
	for (; d->slot[h] != 0; h = (h + 1) & (d->nslot - 1))
	{
		uint32		c = d->slot[h] - 1;

		if (d->len[c] == len && (len == 0 || memcmp(d->str[c], s, len) == 0))
			return c;
	}
	if (d->n == d->cap)
	{
		const uint32 cap = d->cap == 0 ? 64 : d->cap * 2;

		d->str = d->str == NULL ? MemoryContextAlloc(d->mcxt, cap * sizeof(char *)) : repalloc(d->str, cap * sizeof(char *));
		d->len = d->len == NULL ? MemoryContextAlloc(d->mcxt, cap * sizeof(uint32)) : repalloc(d->len, cap * sizeof(uint32));
		d->cap = cap;
	}
	if ((d->n + 1) * 2 > d->nslot)
	{
		sdict_rehash(d, d->nslot * 2);
		for (h = hash_bytes((const unsigned char *) s, len) & (d->nslot - 1); d->slot[h] != 0; h = (h + 1) & (d->nslot - 1))
			;
	}
	d->str[d->n] = MemoryContextAlloc(d->mcxt, len + 1);
	if (len > 0)
		memcpy(d->str[d->n], s, len);
	d->len[d->n] = len;
	d->slot[h] = ++d->n;
	return d->n - 1;
}

const char *
sift_scope_dict_get(const SiftScopeMeta *m, uint32 code, uint32 *len, char **owned)
{
	uint32		n;
	uint64		a,
				b;
	const SiftScopeSection *s = &m->dict;
	bool		wide = (m->hdr.flags & SIFT_SMETA_DICT64) != 0;
	uint64		off_sz = wide ? sizeof(uint64) : sizeof(uint32);

	sift_scope_bytes_read(s, 0, 4, &n);
	SIFT_INVARIANT(4 + ((uint64) n + 1) * off_sz <= s->len, "scope object: invalid dictionary size");
	if (code >= n)
		return NULL;
	if (wide)
	{
		sift_scope_bytes_read(s, 4 + (uint64) code * sizeof(uint64), sizeof(uint64), &a);
		sift_scope_bytes_read(s, 4 + ((uint64) code + 1) * sizeof(uint64), sizeof(uint64), &b);
	}
	else
	{
		uint32		a32,
					b32;

		sift_scope_bytes_read(s, 4 + (uint64) code * sizeof(uint32), sizeof(uint32), &a32);
		sift_scope_bytes_read(s, 4 + ((uint64) code + 1) * sizeof(uint32), sizeof(uint32), &b32);
		a = a32;
		b = b32;
	}
	SIFT_INVARIANT(b >= a && b - a <= UINT32_MAX, "scope object: invalid dictionary offsets");
	*len = (uint32) (b - a);
	return sift_scope_bytes_view(s, 4 + ((uint64) n + 1) * off_sz + a, *len, owned);
}

uint32
sift_scope_dict_count(const SiftScopeMeta *m)
{
	uint32		n = 0;

	if (m->dict.len < 4)
		return 0;
	sift_scope_bytes_read(&m->dict, 0, 4, &n);
	return n;
}

int64
sift_scope_dict_find(const SiftScopeMeta *m, const char *s, uint32 len)
{
	const uint32 n = sift_scope_dict_count(m);

	for (uint32 code = 0; code < n; code++)
	{
		char	   *owned = NULL;
		uint32		clen = 0;
		const char *p = sift_scope_dict_get(m, code, &clen, &owned);
		const bool	match = p != NULL && clen == len && (len == 0 || memcmp(p, s, len) == 0);

		if (owned != NULL)
			pfree(owned);
		if (match)
			return (int64) code;
	}
	return -1;
}
