/*
 * col/f2/cube/ent_month_read.c - reader, streaming output builder, and k-way
 * section merger for SEC_SCOPE_ENTITY_MONTH. Portable (core/host.h only).
 */
/* check-memory: allow-allocs entry/fence tables stream into bounded SiftScopePool buffers; cursors follow source count */
#include "core/host.h"
#include "storage/fd.h"

#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/bounds.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/ent_month_int.h"
#include "col/f2/cube/part_contrib.h"

void
sift_em_out_init_budget(EmOut *eo, SiftScopeWrite *out, uint64 pool_limit, SiftScopePoolBudget *budget)
{
	if (pool_limit == 0)
		pool_limit = temp_file_limit == 0 ? (uint64) SIFT_MEM_POOL_MAX_INLINE :
			Min(sift_scope_inline_pool_cap((uint64) sift_mem_pool_cap(sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, 1, 1), 8)),
				(uint64) SIFT_EMIT_STREAM_POOL_CAP);

	memset(eo, 0, sizeof(*eo));
	eo->out = out;
	eo->base = out->len;
	sift_scpool_init(&eo->entries_pool, CurrentMemoryContext, pool_limit);
	sift_scpool_init(&eo->fences_pool, CurrentMemoryContext, pool_limit);
	if (budget != NULL)
	{
		sift_scpool_attach_budget(&eo->entries_pool, budget);
		sift_scpool_attach_budget(&eo->fences_pool, budget);
	}
	eo->pools_open = true;
	initStringInfo(&eo->scratch);
}

void
sift_em_out_init(EmOut *eo, SiftScopeWrite *out)
{
	sift_em_out_init_budget(eo, out, 0, NULL);
}

void
sift_em_out_free(EmOut *eo)
{
	if (eo->scratch.data != NULL)
		pfree(eo->scratch.data);
	if (eo->part_ids != NULL)
		pfree(eo->part_ids);
	eo->scratch = (StringInfoData) {0};
	eo->part_ids = NULL;
	eo->npart_ids = eo->cap_part_ids = 0;
	if (eo->pools_open)
	{
		sift_scpool_close(&eo->entries_pool);
		sift_scpool_close(&eo->fences_pool);
		eo->pools_open = false;
	}
}

static uint32
em_out_part_slot(EmOut *eo, uint64 part_id)
{
	if (part_id == 0)
		return 0;
	if (eo->npart_ids > 0 && eo->part_ids[eo->npart_ids - 1] == part_id)
		return eo->npart_ids;
	for (uint32 i = 0; i < eo->npart_ids; i++)
		if (eo->part_ids[i] == part_id)
			return i + 1;
	if (eo->npart_ids == eo->cap_part_ids)
		eo->part_ids = sift_scope_grow_array(eo->part_ids, &eo->cap_part_ids, sizeof(*eo->part_ids), "entity month partitions");
	eo->part_ids[eo->npart_ids++] = part_id;
	return eo->npart_ids;
}

void
sift_em_out_push(EmOut *eo, const EmKey *k, uint64 cube_off, uint32 cube_len, uint8 day_mask_len)
{
	SiftScopeEntityMonthEntry e = {
		.entity_id = k->entity_id,
		.month_id = k->month_id,
		.cube_len = cube_len,
		.cube_off = cube_off,
		.is_excl = k->is_excl,
		.day_mask_len = day_mask_len,
		.part_slot = em_out_part_slot(eo, k->part_id)
	};

	if ((eo->n % SIFT_ENT_MONTH_FENCE) == 0)
	{
		sift_scpool_append(&eo->fences_pool, &k->entity_id, sizeof(int64));
		eo->nfences++;
	}
	sift_scpool_append(&eo->entries_pool, &e, sizeof(e));
	eo->n++;
}

void
sift_em_out_emit_cube(EmOut *eo, const EmKey *k, const SiftScopeCubeAcc *cube, const SiftEmDayMasks *dm)
{
	uint64		off = eo->out->len - eo->base;
	uint32		clen;
	uint8		dmlen;

	resetStringInfo(&eo->scratch);
	sift_scube_write(&eo->scratch, cube);
	clen = (uint32) eo->scratch.len;
	dmlen = dm != NULL ? sift_em_dm_encode(dm, cube->shape.nmeas, &eo->scratch) : 0;
	sift_scope_write(eo->out, eo->scratch.data, (uint64) eo->scratch.len);
	sift_em_out_push(eo, k, off, clen, dmlen);
}

void
sift_em_out_finish(EmOut *eo)
{
	SiftScopeEntityMonthHeader hdr = {.magic = SIFT_ENT_MONTH_MAGIC};

	sift_scope_write_pad(eo->out);
	hdr.nentries = eo->n;
	hdr.nfences = eo->nfences;
	hdr.npart_ids = eo->npart_ids;
	hdr.cubes_off = 0;
	hdr.fences_off = eo->out->len - eo->base;
	sift_scpool_stream_and_close(eo->out, &eo->fences_pool);
	hdr.entries_off = eo->out->len - eo->base;
	sift_scpool_stream_and_close(eo->out, &eo->entries_pool);
	eo->pools_open = false;
	if (eo->npart_ids > 0)
		sift_scope_write(eo->out, eo->part_ids, (uint64) eo->npart_ids * sizeof(uint64));
	sift_scope_write(eo->out, &hdr, sizeof(hdr));
}

bool
sift_em_open_sec_hdr(const SiftScopeSection *sec, SiftScopeEntityMonthHeader *hdr)
{
	uint64		body_end;

	if (sec->len < sizeof(*hdr))
		return false;
	body_end = sec->len - sizeof(*hdr);
	sift_scope_bytes_read(sec, body_end, sizeof(*hdr), hdr);
	return hdr->magic == SIFT_ENT_MONTH_MAGIC &&
		hdr->nfences == (hdr->nentries + SIFT_ENT_MONTH_FENCE - 1) / SIFT_ENT_MONTH_FENCE &&
		hdr->cubes_off <= body_end &&
		hdr->fences_off <= body_end &&
		hdr->entries_off <= body_end &&
		(uint64) hdr->nfences * sizeof(int64) <= body_end - hdr->fences_off &&
		(uint64) hdr->nentries * sizeof(SiftScopeEntityMonthEntry) <= body_end - hdr->entries_off &&
		(uint64) hdr->npart_ids * sizeof(uint64) <=
		body_end - hdr->entries_off - (uint64) hdr->nentries * sizeof(SiftScopeEntityMonthEntry);
}

bool
sift_em_has_parts(const SiftScopeSection *sec)
{
	SiftScopeEntityMonthHeader hdr;

	return sift_em_open_sec_hdr(sec, &hdr) && hdr.npart_ids > 0;
}

bool
sift_em_has_unowned(const SiftScopeSection *sec)
{
	SiftScopeEntityMonthHeader hdr;
	SiftScopeEntityMonthEntry buf[64];

	if (!sift_em_open_sec_hdr(sec, &hdr) || hdr.npart_ids == 0)
		return false;
	for (uint32 pos = 0; pos < hdr.nentries; pos++)
	{
		const uint32 off = pos % (uint32) lengthof(buf);

		if (off == 0)
		{
			const uint32 take = Min((uint32) lengthof(buf), hdr.nentries - pos);

			sift_scope_bytes_read(sec, hdr.entries_off + (uint64) pos * sizeof(SiftScopeEntityMonthEntry),
								  (uint64) take * sizeof(SiftScopeEntityMonthEntry), buf);
		}
		if (buf[off].part_slot == 0)
			return true;
	}
	return false;
}

uint32
sift_em_nentries(const SiftScopeSection *sec)
{
	SiftScopeEntityMonthHeader hdr;

	return sift_em_open_sec_hdr(sec, &hdr) ? hdr.nentries : 0;
}

uint32
sift_em_find_entity(const SiftScopeSection *sec, const SiftScopeEntityMonthHeader *hdr, int64 entity_id)
{
	uint32		lo = 0,
				hi = hdr->nfences,
				f;

	if (hdr->nentries == 0)
		return 0;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		fv;

		sift_scope_bytes_read(sec, hdr->fences_off + (uint64) mid * sizeof(fv), sizeof(fv), &fv);
		if (fv < entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	f = lo == 0 ? 0 : lo - 1;
	lo = f * SIFT_ENT_MONTH_FENCE;
	hi = Min(hdr->nentries, lo + SIFT_ENT_MONTH_FENCE);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		SiftScopeEntityMonthEntry e;

		sift_scope_bytes_read(sec, hdr->entries_off + (uint64) mid * sizeof(e), sizeof(e), &e);
		if (e.entity_id < entity_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The cubes of one entity and month that the section or the sections keep, summed: one shape is the section's, another is damage */
static void
em_merge_cube(SiftScopeCubeAcc *acc, SiftScopeCubeAcc *c)
{
	if (!sift_scope_shape_compatible(&acc->shape, &c->shape))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: the cubes of an entity and month differ in shape"));
	sift_scube_merge(acc, c, NULL);
	sift_scube_free(c);
}

static bool
em_next_entry(const SiftScopeMeta *m, const SiftScopeEntityMonthHeader *hdr, uint32 *at, int64 entity_id,
			  bool include_live, bool include_excl, int32 month_lo, int32 month_hi, SiftScopeEntityMonthEntry *e)
{
	while (*at < hdr->nentries)
	{
		sift_scope_bytes_read(&m->entity_month, hdr->entries_off + (uint64) (*at) * sizeof(*e), sizeof(*e), e);
		(*at)++;
		if (e->entity_id != entity_id)
			return false;
		if ((e->is_excl == 0 && !include_live) || (e->is_excl != 0 && !include_excl))
			continue;
		if (month_lo != SIFT_SCOPE_NO_MONTH && (e->month_id < month_lo || e->month_id > month_hi))
			continue;
		return true;
	}
	return false;
}

bool
sift_scope_entity_month_cube(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi,
							 bool include_live, bool include_excl, SiftScopeShape shape, SiftScopeCubeAcc *out)
{
	SiftScopeEntityMonthHeader hdr;
	uint32		at;
	bool		any = false;

	(void) shape;
	if (!sift_em_open_sec_hdr(&m->entity_month, &hdr))
		return false;
	at = sift_em_find_entity(&m->entity_month, &hdr, entity_id);
	for (SiftScopeEntityMonthEntry e;
		 em_next_entry(m, &hdr, &at, entity_id, include_live, include_excl, month_lo, month_hi, &e);)
	{
		char	   *owned;
		const char *bytes;
		SiftScopeCubeAcc c;

		if (!sift_scope_bytes_fit(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len))
			continue;
		bytes = sift_scope_bytes_view(&m->entity_month, hdr.cubes_off + e.cube_off, e.cube_len, &owned);
		if (sift_scube_read(bytes, e.cube_len, &c))
		{
			if (!any)
			{
				*out = c;
				any = true;
			}
			else
				em_merge_cube(out, &c);
		}
		if (owned != NULL)
			pfree(owned);
	}
	return sift_scope_meta_fitted(m, any, out);
}

void
sift_em_read_cube_presence(const SiftScopeMeta *m, const SiftScopeEntityMonthHeader *hdr,
						   const SiftScopeEntityMonthEntry *e, SiftMeasMask meas_mask,
						   bool require_rows, bool *any_io, SiftMeasMask *present_io, SiftMeasMask *skip_io)
{
	char		cbuf[4096];
	char	   *owned = NULL;
	const char *bytes;
	uint64		row_count = 0;
	uint64		nnull[SIFT_SCOPE_MEAS_CAP];
	uint16		zflags[SIFT_SCOPE_MEAS_CAP];
	uint16		nmeas = 0;

	if (!sift_scope_bytes_fit(&m->entity_month, hdr->cubes_off + e->cube_off, e->cube_len))
		return;
	if (m->entity_month.p != NULL)
		bytes = m->entity_month.p + hdr->cubes_off + e->cube_off;
	else if (e->cube_len <= sizeof(cbuf))
	{
		sift_scope_bytes_read(&m->entity_month, hdr->cubes_off + e->cube_off, e->cube_len, cbuf);
		bytes = cbuf;
	}
	else
		bytes = sift_scope_bytes_view(&m->entity_month, hdr->cubes_off + e->cube_off, e->cube_len, &owned);
	if (sift_scube_read_leaf_nn(bytes, e->cube_len, meas_mask, &row_count, nnull, zflags, &nmeas) &&
		(!require_rows || row_count > 0))
	{
		SiftMeasMask mm = meas_mask;

		*any_io = true;
		for (uint32 att = 0; att < nmeas && sift_mm_any(mm); att++)
		{
			if (!sift_mm_test(mm, att))
				continue;
			sift_mm_clear(&mm, att);
			if (zflags[att] & SIFT_SLA_SKIP)
				sift_mm_set(skip_io, att);
			else if (row_count > nnull[att])
				sift_mm_set(present_io, att);
		}
		if (sift_mm_any(mm))
			*skip_io = sift_mm_or(*skip_io, mm);
	}
	if (owned != NULL)
		pfree(owned);
}

bool
sift_em_presence_done(SiftMeasMask present, SiftMeasMask meas_mask, const SiftMeasMask *grp_masks, int ngrps)
{
	if (ngrps > 0 && grp_masks != NULL)
	{
		for (int g = 0; g < ngrps; g++)
			if (!sift_mm_any(sift_mm_and(present, grp_masks[g])))
				return false;
		return true;
	}
	return sift_mm_any(meas_mask) && sift_mm_eq(sift_mm_and(present, meas_mask), meas_mask);
}

bool
sift_scope_entity_month_presence(const SiftScopeMeta *m, int64 entity_id, int32 month_lo, int32 month_hi,
								 bool include_live, bool include_excl, SiftMeasMask meas_mask,
								 const SiftMeasMask *grp_masks, int ngrps,
								 SiftMeasMask *present_mask_out, SiftMeasMask *skip_mask_out)
{
	SiftScopeEntityMonthHeader hdr;
	uint32		at;
	SiftMeasMask present = SIFT_MM_ZERO,
				skip = SIFT_MM_ZERO;
	bool		any = false;

	*present_mask_out = SIFT_MM_ZERO;
	*skip_mask_out = SIFT_MM_ZERO;
	if (!sift_em_open_sec_hdr(&m->entity_month, &hdr))
		return false;
	at = sift_em_find_entity(&m->entity_month, &hdr, entity_id);
	for (SiftScopeEntityMonthEntry e;
		 em_next_entry(m, &hdr, &at, entity_id, include_live, include_excl, month_lo, month_hi, &e);)
	{
		sift_em_read_cube_presence(m, &hdr, &e, meas_mask, false, &any, &present, &skip);
		if (sift_mm_any(sift_mm_and(skip, meas_mask)))
			break;
		if (sift_em_presence_done(present, meas_mask, grp_masks, ngrps))
			break;
	}
	*present_mask_out = present;
	*skip_mask_out = skip;
	return any;
}

uint32
sift_scope_entity_months(const SiftScopeMeta *m, int64 entity_id, bool include_live, bool include_excl, int32 *months, uint32 max)
{
	SiftScopeEntityMonthHeader hdr;
	uint32		at,
				n = 0;
	int32		last_month = SIFT_SCOPE_NO_MONTH;

	if (!sift_em_open_sec_hdr(&m->entity_month, &hdr))
		return 0;
	at = sift_em_find_entity(&m->entity_month, &hdr, entity_id);
	for (SiftScopeEntityMonthEntry e;
		 em_next_entry(m, &hdr, &at, entity_id, include_live, include_excl, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_NO_MONTH, &e);)
	{
		if (e.month_id == SIFT_SCOPE_NO_MONTH)
			continue;
		if (n == 0 || last_month != e.month_id)
		{
			if (n < max)
				months[n] = e.month_id;
			last_month = e.month_id;
			n++;
		}
	}
	return n;
}

#define EM_SEC_BATCH 64

typedef struct EmSecCur
{
	const SiftScopeSection *sec;
	SiftScopeEntityMonthHeader hdr;
	uint32		pos;
	uint32		buf_at;
	uint32		buf_n;
	SiftScopeEntityMonthEntry buf[EM_SEC_BATCH];
	const int64 *drop_ents;
	uint32		ndrop;
	uint32		drop_pos;
	const uint64 *drop_parts;
	uint32		ndrop_parts;
	uint64	   *part_ids;
	EmKey		k;
	SiftScopeEntityMonthEntry cur;
	bool		valid;
} EmSecCur;

static void
em_seccur_load_parts(EmSecCur *c)
{
	if (c->hdr.npart_ids > 0)
	{
		const uint64 off = c->hdr.entries_off + (uint64) c->hdr.nentries * sizeof(SiftScopeEntityMonthEntry);

		c->part_ids = palloc(sizeof(uint64) * c->hdr.npart_ids);
		sift_scope_bytes_read(c->sec, off, (uint64) c->hdr.npart_ids * sizeof(uint64), c->part_ids);
	}
}

static void
em_seccur_next(EmSecCur *c)
{
	c->valid = false;
	while (c->pos < c->hdr.nentries)
	{
		uint64		pid;

		if (c->buf_at >= c->buf_n)
		{
			uint32		take = Min((uint32) EM_SEC_BATCH, c->hdr.nentries - c->pos);

			sift_scope_bytes_read(c->sec, c->hdr.entries_off + (uint64) c->pos * sizeof(SiftScopeEntityMonthEntry),
								  (uint64) take * sizeof(SiftScopeEntityMonthEntry), c->buf);
			c->buf_at = 0;
			c->buf_n = take;
		}
		c->cur = c->buf[c->buf_at++];
		c->pos++;
		pid = (c->cur.part_slot > 0 && c->cur.part_slot <= c->hdr.npart_ids && c->part_ids != NULL) ?
			c->part_ids[c->cur.part_slot - 1] : 0;
		if (c->drop_parts != NULL && c->ndrop_parts > 0)
		{
			const bool	part_hit = pid != 0 && sift_u64_in_sorted(c->drop_parts, c->ndrop_parts, pid);

			if (c->drop_ents == NULL)
			{
				if (part_hit)
					continue;
			}
			else
			{
				while (c->drop_pos < c->ndrop && c->drop_ents[c->drop_pos] < c->cur.entity_id)
					c->drop_pos++;
				if (part_hit && c->drop_pos < c->ndrop && c->drop_ents[c->drop_pos] == c->cur.entity_id)
					continue;
			}
		}
		else if (c->drop_ents != NULL)
		{
			while (c->drop_pos < c->ndrop && c->drop_ents[c->drop_pos] < c->cur.entity_id)
				c->drop_pos++;
			if (c->drop_pos < c->ndrop && c->drop_ents[c->drop_pos] == c->cur.entity_id)
				continue;
		}
		c->k = (EmKey) {c->cur.entity_id, pid, c->cur.month_id, c->cur.is_excl};
		c->valid = true;
		return;
	}
}

static inline bool
em_seccur_before(const EmSecCur *cur, const uint32 *a, const uint32 *b)
{
	return em_key_cmp(&cur[*a].k, &cur[*b].k) < 0;
}

SIFT_DEFINE_HEAP(em_secheap, uint32, const EmSecCur *, em_seccur_before)

uint32
sift_em_split(const SiftScopeMergeJob *job, int64 *cuts, uint32 np)
{
	const SiftScopeSection *largest = NULL;
	SiftScopeEntityMonthHeader hdr = {0};
	uint32		sources = 0, n = 0;
	uint64		total = 0;

	sift_phase_visit(sift_resource_id(scope_build_members, em_split_visits, count));
	for (uint32 s = 0; s < job->nsrc; s++)
	{
		const SiftScopeMeta *m = job->src[s].meta;
		SiftScopeEntityMonthHeader h;

		if (!(m->hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			return 0;
		if (!sift_em_open_sec_hdr(&m->entity_month, &h) || h.nentries == 0)
			continue;
		total += h.nentries;
		sources++;
		if (h.nentries > hdr.nentries)
		{
			largest = &m->entity_month;
			hdr = h;
		}
	}
	if (sources < 2 || total < SIFT_ENT_MONTH_FENCE)
		return 0;
	for (uint32 i = 0; i < np; i++)
	{
		SiftScopeEntityMonthEntry e;
		uint64		at = (uint64) i * hdr.nentries / np;

		sift_scope_bytes_read(largest, hdr.entries_off + at * sizeof(e), sizeof(e), &e);
		if (n == 0 || cuts[n - 1] != e.entity_id)
			cuts[n++] = e.entity_id;
	}
	return n > 1 ? n : 0;
}

void
sift_em_stitch(EmOut *eo, const SiftScopeSection *sec)
{
	EmSecCur	c = {.sec = sec};
	uint64		base = eo->out->len - eo->base;
	uint64		end_off = 0;

	sift_phase_visit(sift_resource_id(scope_build_members, em_stitch_visits, count));
	SIFT_INVARIANT(sift_em_open_sec_hdr(sec, &c.hdr), "scope merge: invalid entity-month shard");
	em_seccur_load_parts(&c);
	em_seccur_next(&c);
	while (c.valid)
	{
		uint32		dm_bytes = 0;
		uint64		eend;

		SIFT_INVARIANT(sift_em_dm_wire_len(sec, c.hdr.cubes_off + c.cur.cube_off + c.cur.cube_len,
										   c.cur.day_mask_len, &dm_bytes),
					   "scope merge: invalid entity-month day mask length");
		eend = c.cur.cube_off + c.cur.cube_len + dm_bytes;
		if (eend > end_off)
			end_off = eend;
		sift_em_out_push(eo, &c.k, base + c.cur.cube_off, c.cur.cube_len, c.cur.day_mask_len);
		em_seccur_next(&c);
	}
	if (c.part_ids != NULL)
		pfree(c.part_ids);
	sift_scope_stream_range(eo->out, sec, c.hdr.cubes_off, end_off);
}

/* Shared k-way min-heap streaming merge; when drop_ents/drop_parts are set, matching entries of secs[0] are skipped */
static void
em_merge_sections_impl(const SiftScopeSection *secs, uint32 nsecs,
					   const int64 *drop_ents, uint32 ndrop,
					   const uint64 *drop_parts, uint32 ndrop_parts,
					   const int64 *lo, const int64 *hi, SiftScopeWrite *out,
					   uint64 pool_limit, SiftScopePoolBudget *budget)
{
	EmSecCur   *cur;
	uint32	   *heap;
	uint32		hsize = 0;
	EmOut		eo;

	if (nsecs == 0)
		return;
	cur = palloc0(nsecs * sizeof(EmSecCur));
	heap = palloc(nsecs * sizeof(uint32));
	for (uint32 s = 0; s < nsecs; s++)
	{
		if (secs[s].len == 0 || !sift_em_open_sec_hdr(&secs[s], &cur[s].hdr) || cur[s].hdr.nentries == 0)
			continue;
		cur[s].sec = &secs[s];
		em_seccur_load_parts(&cur[s]);
		if (lo != NULL)
			cur[s].pos = sift_em_find_entity(&secs[s], &cur[s].hdr, *lo);
		if (hi != NULL)
			cur[s].hdr.nentries = sift_em_find_entity(&secs[s], &cur[s].hdr, *hi);
		if (s == 0 && drop_ents != NULL && ndrop > 0)
		{
			cur[s].drop_ents = drop_ents;
			cur[s].ndrop = ndrop;
		}
		if (s == 0 && drop_parts != NULL && ndrop_parts > 0)
		{
			cur[s].drop_parts = drop_parts;
			cur[s].ndrop_parts = ndrop_parts;
		}
		em_seccur_next(&cur[s]);
		if (cur[s].valid)
			em_secheap_push(heap, (size_t) hsize++, s, cur);
	}
	if (hsize == 0)
	{
		for (uint32 s = 0; s < nsecs; s++)
			if (cur[s].part_ids != NULL)
				pfree(cur[s].part_ids);
		pfree(heap);
		pfree(cur);
		return;
	}
	sift_em_out_init_budget(&eo, out, pool_limit, budget);
	while (hsize > 0)
	{
		uint32		s0 = heap[0];
		EmKey		best = cur[s0].k;
		SiftScopeEntityMonthEntry e0 = cur[s0].cur;

		CHECK_FOR_INTERRUPTS();

		em_seccur_next(&cur[s0]);
		if (cur[s0].valid)
			em_secheap_sift_down(heap, 0, (size_t) hsize, cur);
		else if (--hsize > 0)
		{
			heap[0] = heap[hsize];
			em_secheap_sift_down(heap, 0, (size_t) hsize, cur);
		}
		if (hsize == 0 || em_key_cmp(&cur[heap[0]].k, &best) != 0)
		{
			uint64		off = eo.out->len - eo.base;
			uint32		dm_bytes = 0;

			SIFT_INVARIANT(sift_em_dm_wire_len(cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off + e0.cube_len,
											   e0.day_mask_len, &dm_bytes),
						   "scope merge: invalid entity-month day mask length");
			sift_scope_stream_range(eo.out, cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off,
									(uint64) e0.cube_len + dm_bytes);
			sift_em_out_push(&eo, &best, off, e0.cube_len, e0.day_mask_len);
		}
		else
		{
			SiftScopeCubeAcc acc;
			SiftEmDayMasks dm_acc = {0};
			char	   *owned;
			uint32		dm0_bytes = 0;
			const char *bytes;
			bool		have;

			SIFT_INVARIANT(sift_em_dm_wire_len(cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off + e0.cube_len,
											   e0.day_mask_len, &dm0_bytes),
						   "scope merge: invalid entity-month day mask length");
			bytes = sift_scope_bytes_view(cur[s0].sec, cur[s0].hdr.cubes_off + e0.cube_off,
										  e0.cube_len + dm0_bytes, &owned);
			have = sift_scube_read(bytes, e0.cube_len, &acc);

			if (have && dm0_bytes > 0)
				(void) sift_em_dm_decode(bytes + e0.cube_len, dm0_bytes, e0.day_mask_len == SIFT_EM_DM_WIDE_LEN, &dm_acc);
			if (owned != NULL)
				pfree(owned);
			while (hsize > 0 && em_key_cmp(&cur[heap[0]].k, &best) == 0)
			{
				uint32		sr = heap[0];
				SiftScopeEntityMonthEntry er = cur[sr].cur;
				SiftScopeCubeAcc cb;
				SiftEmDayMasks dm_r = {0};
				char	   *ob;
				uint32		dmr_bytes = 0;
				const char *bb;

				SIFT_INVARIANT(sift_em_dm_wire_len(cur[sr].sec, cur[sr].hdr.cubes_off + er.cube_off + er.cube_len,
												   er.day_mask_len, &dmr_bytes),
							   "scope merge: invalid entity-month day mask length");
				bb = sift_scope_bytes_view(cur[sr].sec, cur[sr].hdr.cubes_off + er.cube_off,
										   er.cube_len + dmr_bytes, &ob);

				if (sift_scube_read(bb, er.cube_len, &cb))
				{
					if (dmr_bytes > 0)
						(void) sift_em_dm_decode(bb + er.cube_len, dmr_bytes, er.day_mask_len == SIFT_EM_DM_WIDE_LEN, &dm_r);
					if (!have)
					{
						acc = cb;
						dm_acc = dm_r;
						have = true;
					}
					else
					{
						em_merge_cube(&acc, &cb);
						sift_em_dm_merge(&dm_acc, &dm_r);
					}
				}
				if (ob != NULL)
					pfree(ob);
				em_seccur_next(&cur[sr]);
				if (cur[sr].valid)
					em_secheap_sift_down(heap, 0, (size_t) hsize, cur);
				else if (--hsize > 0)
				{
					heap[0] = heap[hsize];
					em_secheap_sift_down(heap, 0, (size_t) hsize, cur);
				}
			}
			if (have)
			{
				sift_em_out_emit_cube(&eo, &best, &acc, &dm_acc);
				sift_scube_free(&acc);
			}
		}
	}
	sift_em_out_finish(&eo);
	sift_em_out_free(&eo);
	for (uint32 s = 0; s < nsecs; s++)
		if (cur[s].part_ids != NULL)
			pfree(cur[s].part_ids);
	pfree(heap);
	pfree(cur);
}

/* Single k-way min-heap streaming merge of nsecs sorted SEC_SCOPE_ENTITY_MONTH sections */
void
sift_em_merge_sections(const SiftScopeSection *secs, uint32 nsecs, SiftScopeWrite *out)
{
	sift_em_merge_range(secs, nsecs, NULL, NULL, out);
}

void
sift_em_merge_range_budget(const SiftScopeSection *secs, uint32 nsecs, const int64 *lo, const int64 *hi,
						   SiftScopeWrite *out, uint64 pool_limit, SiftScopePoolBudget *budget)
{
	em_merge_sections_impl(secs, nsecs, NULL, 0, NULL, 0, lo, hi, out, pool_limit, budget);
}

void
sift_em_merge_range(const SiftScopeSection *secs, uint32 nsecs, const int64 *lo, const int64 *hi, SiftScopeWrite *out)
{
	em_merge_sections_impl(secs, nsecs, NULL, 0, NULL, 0, lo, hi, out, 0, NULL);
}

/* Streaming merge of old_sec (excluding drop_ents/drop_parts) with extras[0..nextras) */
void
sift_em_merge_filtered_parts(const SiftScopeSection *old_sec, const int64 *drop_ents, uint32 ndrop,
							 const uint64 *drop_parts, uint32 ndrop_parts,
							 const SiftScopeSection *extras, uint32 nextras, SiftScopeWrite *out)
{
	SiftScopeSection *all = palloc(sizeof(SiftScopeSection) * (nextras + 1));

	all[0] = old_sec != NULL ? *old_sec : (SiftScopeSection) {0};
	for (uint32 i = 0; i < nextras; i++)
		all[i + 1] = extras[i];
	em_merge_sections_impl(all, nextras + 1, drop_ents, ndrop, drop_parts, ndrop_parts, NULL, NULL, out, 0, NULL);
	pfree(all);
}

void
sift_em_merge_filtered(const SiftScopeSection *old_sec, const int64 *drop_ents, uint32 ndrop,
					   const SiftScopeSection *extras, uint32 nextras, SiftScopeWrite *out)
{
	sift_em_merge_filtered_parts(old_sec, drop_ents, ndrop, NULL, 0, extras, nextras, out);
}
