/*
 * col/f2/cube/emit.c - the writer of the immutable scope summary object (col/f2/cube/object.c holds the reader and canonical dictionary).
 *
 * Layout: the sections in the order level 0, level 1, ring, month map, level 2, key directory, dictionary, header; then the directory of the
 * sections and the trailer. Each section is written front to back and its counts sit in a footer, so a section is appended without a pass back.
 * Every offset inside a section is from the start of that section.
 */
/* check-memory: allow-allocs the arrays follow the keys and level-1 nodes of one summary, which the build holds by design (88 bytes a node, 104 a key) */
#include "core/host.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/wire.h"

uint64
sift_block_end(const SiftScopeL1Node *n)
{
	if (n->excl_len > 0)
		return (uint64) n->excl_off + n->excl_len;
	if (n->day_len > 0)
		return (uint64) n->day_off + n->day_len;
	return n->nmonths > 0 ? (uint64) n->month_dir_off + (uint64) n->nmonths * sizeof(SiftScopeMonthCell) :
		(uint64) n->all_cube_off + n->all_cube_len;
}

uint32
sift_scope_shift_u32(uint32 off, int64 delta, const char *what)
{
	int64		v = (int64) off + delta;

	if (v < 0 || v > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s offset exceeds 4 GiB limit", what),
						errhint("Use fewer scope keys or granules per summary.")));
	return (uint32) v;
}

void
sift_sdict_write(const SiftScopeDict *d, StringInfo out)
{
	uint64		off = 0;

	for (uint32 i = 0; i < d->n; i++)
	{
		if (d->len[i] > UINT32_MAX - off)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary dictionary exceeds 4 GiB offset limit"),
							errhint("Reduce distinct dictionary strings in scope dimensions.")));
		off += d->len[i];
	}
	off = 0;
	appendBinaryStringInfo(out, (char *) &d->n, sizeof(uint32));
	for (uint32 i = 0; i < d->n; i++)
	{
		uint32		o32 = (uint32) off;

		appendBinaryStringInfo(out, (char *) &o32, sizeof(uint32));
		off += d->len[i];
	}
	{
		uint32		o32 = (uint32) off;

		appendBinaryStringInfo(out, (char *) &o32, sizeof(uint32));
	}
	for (uint32 i = 0; i < d->n; i++)
		appendBinaryStringInfo(out, d->str[i], d->len[i]);
}

void
sift_sdict_write_stream(SiftScopeWrite *out, const SiftScopeDict *d, bool *wide)
{
	uint64		total = 0,
				off = 0;

	for (uint32 i = 0; i < d->n; i++)
		total += d->len[i];
	*wide = total > UINT32_MAX;
	sift_scope_write(out, &d->n, sizeof(uint32));
	for (uint32 i = 0; i < d->n; i++)
	{
		if (*wide)
			sift_scope_write(out, &off, sizeof(uint64));
		else
		{
			uint32		o32 = (uint32) off;

			sift_scope_write(out, &o32, sizeof(uint32));
		}
		off += d->len[i];
	}
	if (*wide)
		sift_scope_write(out, &off, sizeof(uint64));
	else
	{
		uint32		o32 = (uint32) off;

		sift_scope_write(out, &o32, sizeof(uint32));
	}
	for (uint32 i = 0; i < d->n; i++)
		sift_scope_write(out, d->str[i], d->len[i]);
}

/* Moves the offsets of a cube block that was copied from delta bytes away: the month cells inside it */
static void
rebase_cells(char *cells, uint32 nmonths, int64 delta)
{
	for (uint32 i = 0; i < nmonths; i++)
	{
		SiftScopeMonthCell c;

		memcpy(&c, cells + (Size) i * sizeof(c), sizeof(c));
		c.cube_off = sift_scope_shift_u32(c.cube_off, delta, "scope month cell");
		memcpy(cells + (Size) i * sizeof(c), &c, sizeof(c));
	}
}

void
sift_put_refs(StringInfo out, const SiftScopeGranRef *refs, uint32 n)
{
	int64		prev = 0;

	for (uint32 i = 0; i < n; i++)
	{
		wire_put_var(out, wire_zig(i == 0 ? (int64) refs[i].global_granule_idx : (int64) refs[i].global_granule_idx - prev));
		wire_put_var(out, (uint32) (refs[i].slice_id + 1));
		prev = refs[i].global_granule_idx;
	}
}

bool
sift_scope_months_cover(const SiftScopeMonthTable *months, uint64 rows)
{
	uint64		in_months = 0;

	for (uint32 i = 0; i < months->n; i++)
		in_months += months->e[i].cube.row_count;
	return in_months == rows;
}

/* The level-2 block of a key: its all-time cube, the cubes of its months, their directory */
void
sift_l2_block(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months)
{
	SiftScopeMonthCell *cells = NULL;

	root->all_cube_off = blk->len;
	sift_scube_write(blk, all);
	root->all_cube_len = blk->len - root->all_cube_off;
	sift_smonth_sort(months);
	if (months->n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary month count %u exceeds %u limit", months->n, UINT16_MAX),
						errhint("Narrow the timestamp range per scope key.")));
	root->nmonths = (uint16) months->n;
	if (months->n > 0)
		cells = palloc(sizeof(*cells) * months->n);
	for (uint32 i = 0; i < months->n; i++)
	{
		uint32		at = blk->len;

		sift_scube_write(blk, &months->e[i].cube);
		cells[i] = (SiftScopeMonthCell) {months->e[i].month_id, at, blk->len - at};
	}
	if (cells != NULL)
	{
		root->month_dir_off = blk->len;
		appendBinaryStringInfo(blk, (char *) cells, months->n * sizeof(*cells));
		pfree(cells);
	}
}

static void
write_flat(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, n);
}

void
sift_scope_stream_range(SiftScopeWrite *out, const SiftScopeSection *section, uint64 off, uint64 len)
{
	if (section->p != NULL)
	{
		SIFT_INVARIANT(sift_scope_bytes_fit(section, off, len), "scope object: byte range outside section");
		sift_scope_write(out, section->p + off, len);
	}
	else if (len != 0)
	{
		const uint64 cap = 64 * 1024;
		char	   *buf = palloc(Min(cap, len));

		for (uint64 at = 0; at < len;)
		{
			uint64		n = Min(cap, len - at);

			CHECK_FOR_INTERRUPTS();
			sift_scope_bytes_read(section, off + at, n, buf);
			sift_scope_write(out, buf, n);
			at += n;
		}
		pfree(buf);
	}
}

void
sift_emit_block(SiftScopeWrite *out, const char *p, const SiftScopeSection *section, uint64 lo, uint32 len,
				uint32 base_off, uint32 cells, uint32 nmonths, int64 delta)
{
	char	   *owned = NULL;
	const char *bytes;

	if (p == NULL && (nmonths == 0 || delta == 0))
	{
		sift_scope_stream_range(out, section, lo, len);
		return;
	}
	bytes = p != NULL ? p : sift_scope_bytes_view(section, lo, len, &owned);
	if (nmonths != 0 && delta != 0)
	{
		uint32		at = cells - base_off;
		uint32		size = nmonths * sizeof(SiftScopeMonthCell);
		char	   *rebased = memcpy(palloc(size), bytes + at, size);

		rebase_cells(rebased, nmonths, delta);
		sift_scope_write(out, bytes, at);
		sift_scope_write(out, rebased, size);
		sift_scope_write(out, bytes + at + size, len - at - size);
		pfree(rebased);
	}
	else
		sift_scope_write(out, bytes, len);
	if (owned != NULL)
		pfree(owned);
}

uint64
sift_emit_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag)
{
	sift_scope_write_pad(out);
	dir[*nsec] = (SiftScopeSecEntry) {tag, 0, 0, out->len, 0};
	return out->len;
}

void
sift_emit_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start)
{
	dir[(*nsec)++].len = out->len - start;
}

void
sift_emit_l0_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_L0_SLICE);

	for (uint32 i = 0; i < em->l0_nentries; i++)
		if (em->l0_entries[i].cube_len > 0)
			SIFT_INVARIANT(sift_scope_bytes_fit(&em->l0, em->l0_entries[i].cube_off, em->l0_entries[i].cube_len),
						   "scope object: level-0 slice outside pool");
	sift_scope_stream_range(out, &em->l0, 0, em->l0.len);
	sift_scope_write_pad(out);
	if (em->l0_nentries > 0)
		sift_scope_write(out, (char *) em->l0_entries, (uint64) em->l0_nentries * sizeof(SiftScopeL0SliceEntry));
	{
		uint32		f[2] = {em->l0_nentries, 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &em->l0.len, sizeof(uint64));
	}
	sift_emit_end_section(out, dir, nsec, s);
}

void
sift_emit_tail_sections(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em,
						SiftScopeMetaHeader *hdr, uint32 nkeys, uint32 nnodes,
						const int64 *keydir, uint32 nkeydir)
{
	SiftScopeTrailer tr;
	uint64		s;

	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_KEYDIR);
	if (nkeydir > 0)
		sift_scope_write(out, (const char *) keydir, (uint64) nkeydir * sizeof(int64));
	sift_emit_end_section(out, dir, nsec, s);

	if (em->ndims_meta > 0 && em->dim_desc != NULL)
	{
		SiftScopeDimsMetaHdr dmh = {.ndims = em->ndims_meta, .nrollups = em->rollup_def != NULL ? em->nrollups_meta : 0};

		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_DIMS_META);
		sift_scope_write(out, (char *) &dmh, sizeof(dmh));
		sift_scope_write(out, (char *) em->dim_desc, (uint64) dmh.ndims * sizeof(SiftScopeDimDesc));
		if (dmh.nrollups > 0)
			sift_scope_write(out, (char *) em->rollup_def, (uint64) dmh.nrollups * sizeof(SiftScopeRollupDef));
		sift_emit_end_section(out, dir, nsec, s);
	}

	if (em->map_meas != NULL && em->map_meas->n > 0)
	{
		StringInfoData maps;

		hdr->flags |= SIFT_SMETA_MAP_MEAS;
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_MAP_MEAS);
		initStringInfo(&maps);
		sift_scope_map_meas_write(&maps, em->map_meas);
		sift_scope_write(out, maps.data, maps.len);
		pfree(maps.data);
		sift_emit_end_section(out, dir, nsec, s);
	}
	if (em->dict_src != NULL)
	{
		uint64		total = 0;

		for (uint32 i = 0; i < em->dict_src->n; i++)
			total += em->dict_src->len[i];
		if (total > UINT32_MAX)
			hdr->flags |= SIFT_SMETA_DICT64;
		else
			hdr->flags &= ~SIFT_SMETA_DICT64;
	}
	hdr->magic = SIFT_SCOPE_META_MAGIC;
	hdr->version = SIFT_SCOPE_META_VER;
	hdr->nkeys = nkeys;
	hdr->nl1_nodes = nnodes;
	hdr->nl0_slices = em->l0_nentries;
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_HDR);
	sift_scope_write(out, (char *) hdr, sizeof(*hdr));
	sift_scope_write(out, (char *) em->parts, (uint64) hdr->nparts * sizeof(SiftScopePartMapEntry));
	sift_emit_end_section(out, dir, nsec, s);

	/* SEC_SCOPE_DICT sits after SEC_SCOPE_HDR so chunk_tree packs it in its own sub-chunked section outside hot_hdr */
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_DICT);
	if (em->dict_src != NULL)
	{
		bool		dict64 = false;

		sift_sdict_write_stream(out, em->dict_src, &dict64);
		SIFT_INVARIANT(dict64 == ((hdr->flags & SIFT_SMETA_DICT64) != 0), "scope object: dictionary width mismatch");
	}
	else
		sift_scope_stream_range(out, &em->dict, 0, em->dict.len);
	sift_emit_end_section(out, dir, nsec, s);

	if ((hdr->flags & SIFT_SMETA_ENTITY_MONTH) && em->entity_month.len > 0)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENTITY_MONTH);
		sift_scope_stream_range(out, &em->entity_month, 0, em->entity_month.len);
		sift_emit_end_section(out, dir, nsec, s);
	}

	if (em->route_parts != NULL && !em->route_merge)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_ent_route_write_parts(out, em->route_parts, em->route_nparts, hdr->max_part_gen);
		sift_emit_end_section(out, dir, nsec, s);
	}
	else if (em->route_homes != NULL && !em->route_merge)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_ent_route_write_stream(out, em->route_homes, em->route_nhomes, hdr->max_part_gen);
		sift_emit_end_section(out, dir, nsec, s);
	}
	else if (em->route_nunion > 0)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_ent_route_union(out, em->route_union, em->route_nunion, hdr->max_part_gen);
		sift_emit_end_section(out, dir, nsec, s);
	}
	else if (em->route_merge)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_ent_route_delta_merge(out, &em->route_a, &em->route_b, em->retired_gens, em->nretired_gens, em->route_max_gen);
		sift_emit_end_section(out, dir, nsec, s);
	}
	else if (em->route_len > 0)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_scope_write(out, em->route, em->route_len);
		sift_emit_end_section(out, dir, nsec, s);
	}

	if (em->pairs != NULL && !em->pairs->from_btree)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_MEMBER_KEYS);
		sift_ent_route_write_pairs(out, em->pairs, hdr->max_part_gen);
		sift_emit_end_section(out, dir, nsec, s);
	}

	sift_scope_write_pad(out);
	tr = (SiftScopeTrailer) {SIFT_SCOPE_META_MAGIC, *nsec, out->len};
	sift_scope_write(out, (char *) dir, (uint64) *nsec * sizeof(dir[0]));
	sift_scope_write(out, (char *) &tr, sizeof(tr));
}

void
sift_emit_object(StringInfo flat, SiftScopeWrite *stream, SiftEmit *em, SiftKeyRec *recs, uint32 nrecs)
{
	SiftScopeWrite local = {.append = write_flat, .arg = flat, .len = flat != NULL ? flat->len : 0};
	SiftScopeWrite *out = stream == NULL ? &local : stream;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec = 0;
	uint64		s;
	SiftScopeL1Node *descs;
	uint32		nnodes = 0,
				nl2 = 0,
				nkeydir = (nrecs + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK;
	int64	   *keydir = NULL;
	SiftScopeMetaHeader hdr = em->hdr;
	uint64		pool;
	bool		wide = hdr.total_granules > SIFT_TOPK_COMPACT_GRANS;
	uint32		nrings = sift_hdr_rings(&hdr);

	SIFT_INVARIANT(out->len == 0, "scope object: the output is not empty");
	hdr.flags = (wide ? hdr.flags | SIFT_SMETA_TOPK_WIDE : hdr.flags & ~SIFT_SMETA_TOPK_WIDE) | SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	hdr.flags &= ~SIFT_SMETA_OFF64;
	for (uint32 i = 0; i < nrecs; i++)
		nnodes += recs[i].nnodes;
	/* check-memory: allow descriptor array follows the level-1 nodes of one summary */
	descs = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*descs) * Max(nnodes, 1));

	sift_emit_l0_section(out, dir, &nsec, em);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L1);
	nnodes = 0;
	for (uint32 i = 0; i < nrecs; i++)
	{
		SiftKeyRec *r = &recs[i];

		r->root.l1_first = nnodes;
		r->root.l1_count = r->nnodes;
		for (uint32 j = 0; j < r->nnodes; j++)
		{
			SiftKeyNodeRec *nr = &r->nodes[j];
			SiftScopeL1Node d = nr->node;
			const SiftScopeSection *sec = nr->sec != NULL ? nr->sec : (nr->from != NULL ? &nr->from->l1 : NULL);
			int64		delta;
			uint64		at;

			sift_scope_write_pad(out);
			at = out->len - s;
			if (at + nr->block_len > UINT32_MAX)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope summary level-1 section exceeds 4 GiB offset limit"),
								errhint("Use fewer scope keys or granules per summary.")));
			delta = (int64) at - (int64) d.ref_off;
			sift_emit_block(out, nr->block, sec, nr->block_off, nr->block_len,
							d.ref_off, d.month_dir_off, d.nmonths, delta);
			d.node_id = nnodes;
			d.key_ordinal = i;
			d.ref_off = sift_scope_shift_u32(d.ref_off, delta, "scope level-1 ref");
			if (d.bloom_len > 0)
				d.bloom_off = sift_scope_shift_u32(d.bloom_off, delta, "scope level-1 bloom");
			d.all_cube_off = sift_scope_shift_u32(d.all_cube_off, delta, "scope level-1 cube");
			if (d.nmonths > 0)
				d.month_dir_off = sift_scope_shift_u32(d.month_dir_off, delta, "scope level-1 month directory");
			if (d.day_len > 0)
				d.day_off = sift_scope_shift_u32(d.day_off, delta, "scope level-1 days");
			if (d.excl_len > 0)
				d.excl_off = sift_scope_shift_u32(d.excl_off, delta, "scope level-1 excl");
			descs[nnodes++] = d;
		}
	}
	pool = out->len - s;
	sift_scope_write_pad(out);
	sift_scope_write(out, (char *) descs, (uint64) nnodes * sizeof(*descs));
	{
		uint32		f[2] = {nnodes, 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &pool, sizeof(uint64));
	}
	sift_emit_end_section(out, dir, &nsec, s);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_TOPK);
	dir[nsec].flags = sift_scope_topk_write(out, recs, nrecs, nrings, wide);
	sift_emit_end_section(out, dir, &nsec, s);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_MONTHMAP);
	for (uint32 i = 0; i < nrecs; i++)
		if (recs[i].root.flags & SIFT_L2_HAS_MONTHMAP)
		{
			uint64		off = out->len - s;
			uint64		src_off = recs[i].from != NULL ? sift_scope_monthmap_offset(recs[i].from, &recs[i].root) : 0;

			if (recs[i].from != NULL)
				sift_emit_block(out, NULL, &recs[i].from->monthmap, src_off, recs[i].root.monthmap_len, 0, 0, 0, 0);
			else
				sift_scope_write(out, recs[i].monthmap, recs[i].root.monthmap_len);
			recs[i].root.monthmap_off = (uint32) off;
			recs[i].root.reserved1[1] = (recs[i].root.reserved1[1] & ~UINT64CONST(0xFFFFFFFF)) | (off >> 32);
			if (off > UINT32_MAX)
				hdr.flags |= SIFT_SMETA_OFF64;
			sift_scope_write_pad(out);
		}
	sift_emit_end_section(out, dir, &nsec, s);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L2);
	for (uint32 i = 0; i < nrecs; i++)
	{
		SiftKeyRec *r = &recs[i];

		if (r->l2block_len == 0)
			continue;
		{
			int64		delta;
			uint64		at;

			sift_scope_write_pad(out);
			at = out->len - s;
			if (at + r->l2block_len > UINT32_MAX)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope summary level-2 section exceeds 4 GiB offset limit"),
								errhint("Use fewer scope keys or dimensions per summary.")));
			delta = (int64) at - (int64) r->l2block_off;
			sift_emit_block(out, r->from == NULL ? r->l2block : NULL, r->from != NULL ? &r->from->l2 : NULL, r->l2block_off, r->l2block_len,
							r->l2block_off, r->root.month_dir_off, r->root.nmonths, delta);
			r->root.all_cube_off = sift_scope_shift_u32(r->root.all_cube_off, delta, "scope level-2 cube");
			if (r->root.nmonths > 0)
				r->root.month_dir_off = sift_scope_shift_u32(r->root.month_dir_off, delta, "scope level-2 month directory");
		}
	}
	pool = out->len - s;
	sift_scope_write_pad(out);
	for (uint32 i = 0; i < nrecs; i++)
		sift_scope_write(out, (char *) &recs[i].root, sizeof(SiftScopeL2Root));
	nl2 = nrecs;
	{
		uint32		f[2] = {nl2, 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &pool, sizeof(uint64));
	}
	sift_emit_end_section(out, dir, &nsec, s);

	if (hdr.time_leaf >= 0)
	{
		s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L2_YEAR);
		sift_emit_years(out, recs, nrecs);
		sift_emit_end_section(out, dir, &nsec, s);

		s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_DAYBLOCKS);
		sift_emit_dayblocks(out, recs, nrecs);
		sift_emit_end_section(out, dir, &nsec, s);
	}
	if (hdr.flags & SIFT_SMETA_DUAL_EXCL)
	{
		s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_EXCL);
		sift_emit_excl(out, recs, nrecs);
		sift_emit_end_section(out, dir, &nsec, s);
	}

	if (nkeydir > 0)
	{
		keydir = palloc(sizeof(*keydir) * nkeydir);
		for (uint32 i = 0, k = 0; i < nrecs; i += SIFT_SCOPE_KEY_BLOCK)
			keydir[k++] = recs[i].root.scope_key;
	}
	sift_emit_tail_sections(out, dir, &nsec, em, &hdr, nrecs, nnodes, keydir, nkeydir);
	if (keydir != NULL)
		pfree(keydir);
	pfree(descs);
}
