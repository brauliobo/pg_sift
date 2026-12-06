/*
 * col/skip/join.c - the skipping indexes of parts joined as they are: the payloads of the granules do not depend on the place of the granule in the part, so each granule keeps its own
 * and an entry that a part lacks is flagged for its granules (col/skip_index.h).
 */
/* check-memory: allow-allocs every array here follows the columns, the granules or the predicates of one part, whose rows are bounded by the build buffer, not the rows of the table */
#include "core/host.h"

#include "col/skip/int.h"
#include "core/limits.h"
#include "core/page_io.h"

typedef struct PartSkip
{
	const SiftPart *part;
	const char *sec;
	uint64		len;
	const SiftSkipColDesc *desc;
	uint32 nentries;
	uint32 cur;                 /* the entry of desc the keys asked for, in order, have got to */
	bool sorted;                /* desc ascends by (col, kind), as the writers make it: the entries are then found by one pass over them */
} PartSkip;

typedef struct JoinKey
{
	uint16		col;
	uint8		kind;
	uint8		flags;
	uint16		param;
	uint32		seq;			/* the order the entries came in: of the entries of one (col, kind) the first one's param is kept */
} JoinKey;

static const PartSkip *
open_part(Relation rel, const SiftPart *part, PartSkip *ps)
{
	const SiftSkipIndexHeader *h;

	*ps = (PartSkip) {.part = part};
	ps->sec = sift_part_read_section(rel, part, SEC_SKIP_INDEX, &ps->len);
	if (ps->sec == NULL)
		return ps;
	h = (const SiftSkipIndexHeader *) ps->sec;
	if (ps->len < sizeof(*h) || h->magic != SIFT_SKIP_MAGIC || h->version != SIFT_SKIP_VERSION || h->ngranules != part->hdr.ngranules ||
		ps->len < sizeof(*h) + (uint64) h->nentries * sizeof(SiftSkipColDesc))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The skipping indexes of the part do not start with their header.");
	ps->desc = (const SiftSkipColDesc *) (ps->sec + sizeof(*h));
	ps->nentries = h->nentries;
	ps->sorted = true;
	for (uint32 e = 1; e < ps->nentries && ps->sorted; e++)
		ps->sorted = ps->desc[e - 1].col < ps->desc[e].col || (ps->desc[e - 1].col == ps->desc[e].col && ps->desc[e - 1].kind < ps->desc[e].kind);
	return ps;
}

static int
cmp_key(const void *a, const void *b)
{
	const JoinKey *x = a,
			   *y = b;

	if (x->col != y->col)
		return (x->col > y->col) - (x->col < y->col);
	if (x->kind != y->kind)
		return (x->kind > y->kind) - (x->kind < y->kind);
	return (x->seq > y->seq) - (x->seq < y->seq);
}

/* The entry of the part for a key; the keys come in ascending order, so a part whose entries ascend as well is read once from its first entry to its last */
static const SiftSkipColDesc *
find_desc(PartSkip *ps, const JoinKey *k)
{
	if (ps->sorted)
	{
		while (ps->cur < ps->nentries && (ps->desc[ps->cur].col < k->col || (ps->desc[ps->cur].col == k->col && ps->desc[ps->cur].kind < k->kind)))
			ps->cur++;
		if (ps->cur < ps->nentries && ps->desc[ps->cur].col == k->col && ps->desc[ps->cur].kind == k->kind &&
			sift_skip_param_joins(k->kind, ps->desc[ps->cur].param, k->param))
			return &ps->desc[ps->cur];
		return NULL;
	}
	for (uint32 i = 0; i < ps->nentries; i++)
		if (ps->desc[i].col == k->col && ps->desc[i].kind == k->kind && sift_skip_param_joins(k->kind, ps->desc[i].param, k->param))
			return &ps->desc[i];
	return NULL;
}

/* The payloads of the granules of one part for one entry, appended to data: the running total of their bytes into *total, the end of each into ends and the flags; false if limit is exceeded */
static bool
append_entry(Relation rel, const PartSkip *ps, const SiftSkipColDesc *d, SiftPartBuf *data, uint64 *total, uint32 *ends, uint8 *flags, uint64 limit)
{
	uint32		ng = ps->part->hdr.ngranules;
	const uint8 *goff = NULL,
			   *gflags = NULL;

	if (d != NULL)
	{
		if ((uint64) d->meta_off + MAXALIGN(((uint64) ng + 1) * 4 + ng) > ps->len || d->data_off > ps->len)
			SIFT_SEG_CORRUPT(rel, ps->part->hdr.part_gen, "An entry of the skipping indexes lies outside its section.");
		goff = (const uint8 *) ps->sec + d->meta_off;
		gflags = goff + ((uint64) ng + 1) * 4;
	}
	for (uint32 g = 0; g < ng; g++)
	{
		flags[g] = d != NULL ? gflags[g] : SIFT_SKIP_GRAN_NONE;
		if (flags[g] == SIFT_SKIP_GRAN_PRESENT)
		{
			uint32		at[2],
						glen;

			memcpy(at, goff + (uint64) g * 4, sizeof(at));
			if (at[1] < at[0] || (uint64) d->data_off + at[1] > ps->len)
				SIFT_SEG_CORRUPT(rel, ps->part->hdr.part_gen, "A payload of the skipping indexes lies outside its section.");
			glen = at[1] - at[0];
			if (*total + glen > limit)
				return false;
			sift_part_buf_append(data, ps->sec + d->data_off + at[0], glen);
			*total += glen;
		}
		ends[g] = (uint32) *total;
	}
	return true;
}

bool
sift_skip_join(Relation rel, SiftPart *const *src, int n, const SiftAuxBudget *aux, SiftPartBuf *out)
{
	PartSkip   *ps = palloc(n * sizeof(PartSkip));
	JoinKey    *keys;
	int			nkeys = 0;
	uint64		ng = 0,
				total_entries = 0;
	bool		any = false;

	for (int i = 0; i < n; i++)
	{
		open_part(rel, src[i], &ps[i]);
		ng += src[i]->hdr.ngranules;
		any |= ps[i].sec != NULL;
		total_entries += ps[i].nentries;
	}
	keys = palloc(Max(total_entries, 1) * sizeof(JoinKey));
	for (int i = 0; i < n; i++)
		for (uint32 e = 0; e < ps[i].nentries; e++)
		{
			keys[nkeys] = (JoinKey) {ps[i].desc[e].col, ps[i].desc[e].kind, ps[i].desc[e].flags, ps[i].desc[e].param, (uint32) nkeys};
			nkeys++;
		}
	qsort(keys, nkeys, sizeof(JoinKey), cmp_key);
	{
		int			m = 0;

		for (int k = 0; k < nkeys; k++)
			if (m == 0 || keys[m - 1].col != keys[k].col || keys[m - 1].kind != keys[k].kind)
				keys[m++] = keys[k];
			else
				keys[m - 1].flags |= keys[k].flags;
		nkeys = m;
	}
	if (!any)
		return false;
	{
		const uint64 off_max = (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF);
		const uint64 budget = aux != NULL ? sift_aux_skip_budget(aux) : PG_UINT32_MAX;
		const uint64 auto_cap = Min(budget, off_max);
		const uint64 agg_cap = Min(off_max, SIFT_AUX_SKIP_AGG_CAP);
		const uint64 exp_cap = Max(Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), agg_cap), auto_cap);
		SiftSkipIndexHeader h = {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.ngranules = (uint32) ng};
		uint64		at = sizeof(h) + (uint64) nkeys * sizeof(SiftSkipColDesc),
					meta = MAXALIGN((ng + 1) * 4 + ng),
					auto_used = 0;
		SiftSkipColDesc *desc = palloc0(Max(nkeys, 1) * sizeof(SiftSkipColDesc));
		SiftPartBuf body = {0};
		uint32	   *off = palloc((ng + 1) * sizeof(uint32));
		uint8	   *flags = palloc(Max(ng, 1));
		int			kept = 0;

		for (int k = 0; k < nkeys; k++)
		{
			SiftPartBuf data = {0};
			uint64		total = 0;
			uint64		g0 = 0;
			uint64		limit;
			bool		is_exp = (keys[k].flags & SIFT_SKIP_DESC_EXPLICIT) != 0;
			bool		fit = true;

			if (is_exp)
			{
				if (at + body.len + meta > exp_cap)
					continue;
				limit = exp_cap - (at + body.len + meta);
			}
			else
			{
				if (at + auto_used + meta > auto_cap || at + body.len + meta > off_max || at + body.len + meta > exp_cap)
					continue;
				limit = Min(auto_cap - (at + auto_used + meta), Min(off_max, exp_cap) - (at + body.len + meta));
			}
			off[0] = 0;
			for (int i = 0; i < n && fit; i++)
			{
				const SiftSkipColDesc *d = ps[i].sec != NULL ? find_desc(&ps[i], &keys[k]) : NULL;

				fit = append_entry(rel, &ps[i], d, &data, &total, off + g0 + 1, flags + g0, limit);
				g0 += src[i]->hdr.ngranules;
			}
			if (!fit || (is_exp ? at + body.len + meta + data.len > exp_cap :
						 (at + auto_used + meta + data.len > auto_cap || at + body.len + meta + data.len > off_max || at + body.len + meta + data.len > exp_cap)))
			{
				sift_part_buf_free(&data);
				continue;
			}
			if (!is_exp)
				auto_used += meta + data.len;
			desc[kept++] = (SiftSkipColDesc) {.col = keys[k].col,.kind = keys[k].kind,.flags = keys[k].flags,.param = keys[k].param,.meta_off = (uint32) (at + body.len),.data_off = (uint32) (at + body.len + meta)};
			sift_part_buf_append(&body, off, (ng + 1) * 4);
			sift_part_buf_append(&body, flags, ng);
			sift_part_buf_pad8(&body);
			sift_part_buf_append(&body, data.data, data.len);
			sift_part_buf_free(&data);
		}
		pfree(off);
		pfree(flags);
		if (kept == 0)
		{
			sift_part_buf_free(&body);
			pfree(desc);
			return false;
		}
		if (kept < nkeys)
		{
			uint32		shift = (uint32) ((nkeys - kept) * sizeof(SiftSkipColDesc));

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
	}
	return true;
}
