/*
 * col/f2/cube/object.c - the object of a scope summary as bytes: the canonical dictionary, the member Bloom filter, the writer that lays the sections
 * out and the reader that finds a key in them in place.
 *
 * Layout: the sections in the order level 0, level 1, ring, month map, level 2, key directory, dictionary, header; then the directory of the
 * sections and the trailer. Each section is written front to back and its counts sit in a footer, so a section is appended without a pass back.
 * Every offset inside a section is from the start of that section.
 */
/* check-memory: allow-allocs the arrays follow the keys and level-1 nodes of one summary, which the build holds by design (88 bytes a node, 104 a key) */
#include "core/host.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

/* ---------------------------------------------------------------------------
 * 1. Canonical dictionary
 * ------------------------------------------------------------------------- */

void
sift_sdict_init(SiftScopeDict *d, MemoryContext mcxt)
{
	memset(d, 0, sizeof(*d));
	d->mcxt = mcxt;
}

static void
sdict_rehash(SiftScopeDict *d, uint32 nslot)
{
	if (d->slot != NULL)
		pfree(d->slot);
	d->nslot = nslot;
	d->slot = MemoryContextAllocZero(d->mcxt, sizeof(uint32) * nslot);
	for (uint32 c = 0; c < d->n; c++)
	{
		uint32		h = hash_bytes((const unsigned char *) d->str[c], d->len[c]) & (nslot - 1);

		while (d->slot[h] != 0)
			h = (h + 1) & (nslot - 1);
		d->slot[h] = c + 1;
	}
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

		if (d->len[c] == len && memcmp(d->str[c], s, len) == 0)
			return c;
	}
	if (d->n == d->cap)
	{
		d->cap = d->cap == 0 ? 64 : d->cap * 2;
		d->str = d->str == NULL ? MemoryContextAlloc(d->mcxt, d->cap * sizeof(char *)) : repalloc(d->str, d->cap * sizeof(char *));
		d->len = d->len == NULL ? MemoryContextAlloc(d->mcxt, d->cap * sizeof(uint32)) : repalloc(d->len, d->cap * sizeof(uint32));
	}
	d->str[d->n] = MemoryContextAlloc(d->mcxt, len + 1);
	memcpy(d->str[d->n], s, len);
	d->len[d->n] = len;
	d->n++;
	if (d->n * 2 > d->nslot)
		sdict_rehash(d, d->nslot * 2);
	else
		d->slot[h] = d->n;
	return d->n - 1;
}

void
sift_sdict_write(const SiftScopeDict *d, StringInfo out)
{
	uint32		off = 0;

	appendBinaryStringInfo(out, (char *) &d->n, sizeof(uint32));
	for (uint32 i = 0; i < d->n; i++)
	{
		appendBinaryStringInfo(out, (char *) &off, sizeof(uint32));
		off += d->len[i];
	}
	appendBinaryStringInfo(out, (char *) &off, sizeof(uint32));
	for (uint32 i = 0; i < d->n; i++)
		appendBinaryStringInfo(out, d->str[i], d->len[i]);
}

const char *
sift_scope_dict_get(const SiftScopeMeta *m, uint32 code, uint32 *len, char **owned)
{
	uint32		n,
				a,
				b;
	const SiftScopeSection *s = &m->dict;

	sift_scope_bytes_read(s, 0, 4, &n);
	SIFT_INVARIANT(4 + ((uint64) n + 1) * 4 <= s->len, "scope object: invalid dictionary size");
	if (code >= n)
		return NULL;
	sift_scope_bytes_read(s, 4 + (uint64) code * 4, 4, &a);
	sift_scope_bytes_read(s, 4 + ((uint64) code + 1) * 4, 4, &b);
	SIFT_INVARIANT(b >= a, "scope object: invalid dictionary offsets");
	*len = b - a;
	return sift_scope_bytes_view(s, 4 + ((uint64) n + 1) * 4 + a, *len, owned);
}

/* ---------------------------------------------------------------------------
 * 2. Writer
 * ------------------------------------------------------------------------- */

uint32
sift_block_end(const SiftScopeL1Node *n)
{
	return n->nmonths > 0 ? n->month_dir_off + n->nmonths * (uint32) sizeof(SiftScopeMonthCell) : n->all_cube_off + n->all_cube_len;
}

/* Moves the offsets of a cube block that was copied from delta bytes away: the month cells inside it */
static void
rebase_cells(char *cells, uint32 nmonths, int64 delta)
{
	for (uint32 i = 0; i < nmonths; i++)
	{
		SiftScopeMonthCell c;

		memcpy(&c, cells + i * sizeof(c), sizeof(c));
		c.cube_off = (uint32) ((int64) c.cube_off + delta);
		memcpy(cells + i * sizeof(c), &c, sizeof(c));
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
	root->nmonths = months->n;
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

/* The rings of a record that came from an object of the other width, written in the width of this one */

static void
write_flat(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, n);
}

static void
emit_section(SiftScopeWrite *out, const SiftScopeSection *section)
{
	if (section->p != NULL)
		sift_scope_write(out, section->p, section->len);
	else if (section->len != 0)
	{
		const uint64 cap = 64 * 1024;
		char	   *buf = palloc(Min(cap, section->len));

		for (uint64 off = 0; off < section->len;)
		{
			uint64		n = Min(cap, section->len - off);

			CHECK_FOR_INTERRUPTS();
			sift_scope_bytes_read(section, off, n, buf);
			sift_scope_write(out, buf, n);
			off += n;
		}
		pfree(buf);
	}
}

static void
emit_block(SiftScopeWrite *out, const char *p, const SiftScopeSection *section, uint64 lo, uint32 len,
		   uint32 base_off, uint32 cells, uint32 nmonths, int64 delta)
{
	char	   *owned = NULL;
	const char *bytes = p != NULL ? p : sift_scope_bytes_view(section, lo, len, &owned);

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

static uint64
begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag)
{
	sift_scope_write_pad(out);
	dir[*nsec] = (SiftScopeSecEntry) {tag, 0, 0, out->len, 0};
	return out->len;
}

static void
end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start)
{
	dir[(*nsec)++].len = out->len - start;
}


void
sift_emit_object(StringInfo flat, SiftScopeWrite *stream, SiftEmit *em, SiftKeyRec *recs, uint32 nrecs)
{
	SiftScopeWrite local = {.append = write_flat, .arg = flat, .len = flat->len};
	SiftScopeWrite *out = stream == NULL ? &local : stream;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec = 0;
	uint64		s;
	SiftScopeL1Node *descs;
	uint32		nnodes = 0,
				nl2 = 0;
	SiftScopeTrailer tr;
	SiftScopeMetaHeader hdr = em->hdr;
	uint64		pool;
	bool		wide = hdr.total_granules > SIFT_TOPK_COMPACT_GRANS;
	uint32		nrings = sift_hdr_rings(&hdr);

	SIFT_INVARIANT(out->len == 0, "scope object: the output is not empty");
	hdr.flags = (wide ? hdr.flags | SIFT_SMETA_TOPK_WIDE : hdr.flags & ~SIFT_SMETA_TOPK_WIDE) | SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	for (uint32 i = 0; i < nrecs; i++)
		nnodes += recs[i].nnodes;
	descs = palloc(sizeof(*descs) * Max(nnodes, 1));

	s = begin_section(out, dir, &nsec, SEC_SCOPE_L0_SLICE);
	emit_section(out, &em->l0);
	sift_scope_write_pad(out);
	if (em->l0_nentries > 0)
		sift_scope_write(out, (char *) em->l0_entries, em->l0_nentries * sizeof(SiftScopeL0SliceEntry));
	{
		uint32		f[2] = {em->l0_nentries, 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &em->l0.len, sizeof(uint64));
	}
	end_section(out, dir, &nsec, s);

	s = begin_section(out, dir, &nsec, SEC_SCOPE_L1);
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
			SIFT_INVARIANT(at + nr->block_len <= UINT32_MAX, "scope object: level-1 offset does not fit");
			delta = (int64) at - (int64) d.ref_off;
			emit_block(out, nr->block, sec, nr->block_off, nr->block_len,
					   d.ref_off, d.month_dir_off, d.nmonths, delta);
			d.node_id = nnodes;
			d.key_ordinal = i;
			d.ref_off = (uint32) ((int64) d.ref_off + delta);
			if (d.bloom_len > 0)
				d.bloom_off = (uint32) ((int64) d.bloom_off + delta);
			d.all_cube_off = (uint32) ((int64) d.all_cube_off + delta);
			if (d.nmonths > 0)
				d.month_dir_off = (uint32) ((int64) d.month_dir_off + delta);
			descs[nnodes++] = d;
		}
		if (r->root.flags & SIFT_L2_SINGLE_L1)
		{
			r->root.all_cube_off = descs[r->root.l1_first].all_cube_off;
			r->root.all_cube_len = descs[r->root.l1_first].all_cube_len;
			r->root.month_dir_off = descs[r->root.l1_first].month_dir_off;
		}
	}
	pool = out->len - s;
	sift_scope_write_pad(out);
	sift_scope_write(out, (char *) descs, nnodes * sizeof(*descs));
	{
		uint32		f[2] = {nnodes, 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &pool, sizeof(uint64));
	}
	end_section(out, dir, &nsec, s);

	s = begin_section(out, dir, &nsec, SEC_SCOPE_TOPK);
	dir[nsec].flags = sift_scope_topk_write(out, recs, nrecs, nrings, wide);
	end_section(out, dir, &nsec, s);

	s = begin_section(out, dir, &nsec, SEC_SCOPE_MONTHMAP);
	for (uint32 i = 0; i < nrecs; i++)
		if (recs[i].root.flags & SIFT_L2_HAS_MONTHMAP)
		{
			uint32		off = out->len - s;

			if (recs[i].from != NULL)
				emit_block(out, NULL, &recs[i].from->monthmap, recs[i].root.monthmap_off, recs[i].root.monthmap_len, 0, 0, 0, 0);
			else
				sift_scope_write(out, recs[i].monthmap, recs[i].root.monthmap_len);
			recs[i].root.monthmap_off = off;
			sift_scope_write_pad(out);
		}
	end_section(out, dir, &nsec, s);

	s = begin_section(out, dir, &nsec, SEC_SCOPE_L2);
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
			SIFT_INVARIANT(at + r->l2block_len <= UINT32_MAX, "scope object: level-2 offset does not fit");
			delta = (int64) at - (int64) r->l2block_off;
			emit_block(out, r->from == NULL ? r->l2block : NULL, r->from != NULL ? &r->from->l2 : NULL, r->l2block_off, r->l2block_len,
					   r->l2block_off, r->root.month_dir_off, r->root.nmonths, delta);
			r->root.all_cube_off = (uint32) ((int64) r->root.all_cube_off + delta);
			if (r->root.nmonths > 0)
				r->root.month_dir_off = (uint32) ((int64) r->root.month_dir_off + delta);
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
	end_section(out, dir, &nsec, s);

	s = begin_section(out, dir, &nsec, SEC_SCOPE_KEYDIR);
	for (uint32 i = 0; i < nrecs; i += SIFT_SCOPE_KEY_BLOCK)
		sift_scope_write(out, (char *) &recs[i].root.scope_key, sizeof(int64));
	end_section(out, dir, &nsec, s);

	if (em->route_len > 0)
	{
		s = begin_section(out, dir, &nsec, SEC_SCOPE_ENT_ROUTE);
		sift_scope_write(out, em->route, em->route_len);
		end_section(out, dir, &nsec, s);
	}

	if (em->pairs != NULL && em->pairs->probe == NULL)
	{
		s = begin_section(out, dir, &nsec, SEC_SCOPE_MEMBER_KEYS);
		sift_ent_route_write_pairs(out, em->pairs, hdr.max_part_gen);
		end_section(out, dir, &nsec, s);
	}

	s = begin_section(out, dir, &nsec, SEC_SCOPE_DICT);
	emit_section(out, &em->dict);
	end_section(out, dir, &nsec, s);

	if (em->map_meas != NULL && em->map_meas->n > 0)
	{
		hdr.flags |= SIFT_SMETA_MAP_MEAS;
		s = begin_section(out, dir, &nsec, SEC_SCOPE_MAP_MEAS);
		StringInfoData maps;

		initStringInfo(&maps);
		sift_scope_map_meas_write(&maps, em->map_meas);
		sift_scope_write(out, maps.data, maps.len);
		pfree(maps.data);
		end_section(out, dir, &nsec, s);
	}
	hdr.magic = SIFT_SCOPE_META_MAGIC;
	hdr.version = SIFT_SCOPE_META_VER;
	hdr.nkeys = nrecs;
	hdr.nl1_nodes = nnodes;
	hdr.nl0_slices = em->l0_nentries;
	s = begin_section(out, dir, &nsec, SEC_SCOPE_HDR);
	sift_scope_write(out, (char *) &hdr, sizeof(hdr));
	sift_scope_write(out, (char *) em->parts, hdr.nparts * sizeof(SiftScopePartMapEntry));
	end_section(out, dir, &nsec, s);

	sift_scope_write_pad(out);
	tr = (SiftScopeTrailer) {SIFT_SCOPE_META_MAGIC, nsec, out->len};
	sift_scope_write(out, (char *) dir, nsec * sizeof(dir[0]));
	sift_scope_write(out, (char *) &tr, sizeof(tr));
	pfree(descs);
}

/* ---------------------------------------------------------------------------
 * 3. Reader
 * ------------------------------------------------------------------------- */

static bool
section_find(const SiftScopeSection *obj, uint64 len, const SiftScopeSecEntry *dir, uint32 nsec, uint16 tag, SiftScopeSection *s)
{
	for (uint32 i = 0; i < nsec; i++)
		if (dir[i].tag == tag)
		{
			if (dir[i].off > len || dir[i].len > len - dir[i].off)
				return false;
			*s = *obj;
			s->p = obj->p != NULL ? obj->p + dir[i].off : NULL;
			s->off += dir[i].off;
			s->len = dir[i].len;
			return true;
		}
	return false;
}

/* The footer of a counted section: {count, pad, pool bytes} in its last 16 bytes; false when the section cannot hold what it says */
static bool
footer_read(const SiftScopeSection *s, uint32 *count, uint64 *pool, uint64 rec_size, uint64 *recs_off)
{
	uint32		f[2];

	if (s->len < 16)
		return false;
	sift_scope_bytes_read(s, s->len - 16, 8, f);
	sift_scope_bytes_read(s, s->len - 8, 8, pool);
	*count = f[0];
	if ((uint64) f[0] * rec_size + 16 > s->len || *pool > s->len)
		return false;
	*recs_off = s->len - 16 - (uint64) f[0] * rec_size;
	return *recs_off >= *pool;
}

/* The null_filter leaf of a header: none without SIFT_SMETA_NULL_FILTERED, else a leaf number */
static bool
filter_valid(const SiftScopeMetaHeader *h)
{
	return (h->flags & SIFT_SMETA_NULL_FILTERED) ? h->reserved[1] <= INT16_MAX : h->reserved[1] == 0;
}

int
sift_scope_null_filter_leaf(const SiftScopeMeta *m)
{
	return (m->hdr.flags & SIFT_SMETA_NULL_FILTERED) ? (int) m->hdr.reserved[1] : -1;
}

bool
sift_scope_serves_null_filter(const SiftScopeMeta *m, int is_null_leaf)
{
	return !(m->hdr.flags & SIFT_SMETA_NULL_FILTERED) || is_null_leaf == sift_scope_null_filter_leaf(m);
}

/* The description of the rings of a header: none without SIFT_SMETA_MULTI_TOPK, else 2..SIFT_SCOPE_TOPK_RINGS_CAP rings of leaves that are there */
static bool
rings_valid(const SiftScopeMetaHeader *h, uint32 *nrings)
{
	SiftScopeTopKDesc d;

	memcpy(&d, &h->reserved[0], sizeof(d));
	*nrings = 1;
	if (!(h->flags & SIFT_SMETA_MULTI_TOPK))
		return h->reserved[0] == 0;
	if (d.ntopk_rings < 2 || d.ntopk_rings > SIFT_SCOPE_TOPK_RINGS_CAP || h->time_leaf < 0 || d.nulls_last_mask != (1U << d.ntopk_rings) - 1)
		return false;
	for (uint32 i = 0; i < SIFT_SCOPE_TOPK_RINGS_CAP - 1; i++)
		if ((i < (uint32) d.ntopk_rings - 1) != (d.extra_leaf[i] >= 0))
			return false;
	*nrings = d.ntopk_rings;
	return true;
}

/* Unpacks the ring section of an object that stored it LZ4-compressed: topk then reads the raw bytes, as the offsets of the roots count them */
static bool
topk_unpack(SiftScopeMeta *m, bool lz4)
{
	uint32		raw_len;
	uint64		clen;
	char	   *raw, *owned;
	bool		ok;

	m->topk_stored = m->topk.len;
	if (!lz4)
		return true;
	if (m->topk.len <= sizeof(raw_len) || !sift_colz_available(SIFT_CC_ALG_LZ4))
		return false;
	sift_scope_bytes_read(&m->topk, 0, sizeof(raw_len), &raw_len);
	clen = m->topk.len - sizeof(raw_len);
	/* LZ4 cannot expand more than 255 to 1, and the writer keeps a block only when it is smaller: anything else is a damaged length, and the buffer is never larger than the bytes can fill */
	if (raw_len <= clen || raw_len / 255 > clen ||
		raw_len > (uint64) m->hdr.nkeys * m->ntopk_rings * SIFT_SCOPE_TOPK_CAP * sizeof(SiftScopeTopKEntryWide))
		return false;
	/* MEM[MEM-SCOPE-08]: LZ4 ring section unpacked whole in lazy rings cx (nkeys*rings*depth*12 B) */
	raw = palloc(raw_len);
	ok = sift_colz_decompress(SIFT_CC_ALG_LZ4, sift_scope_bytes_view(&m->topk, sizeof(raw_len), clen, &owned), clen, raw, raw_len);
	if (owned != NULL)
		pfree(owned);
	if (!ok)
	{
		pfree(raw);
		return false;
	}
	m->topk_raw = raw;
	m->topk.p = raw;
	m->topk.len = raw_len;
	return true;
}

void
sift_scope_meta_close(SiftScopeMeta *m)
{
	if (m->owner != NULL)
		MemoryContextDelete(m->owner);
	else if (m->topk_cx != NULL && m->topk.read == sift_scope_topk_read_blocks)
		MemoryContextDelete(m->topk_cx);
	else if (m->topk_raw != NULL)
		pfree(m->topk_raw);
	m->owner = NULL;
	m->topk_raw = NULL;
}

bool
sift_scope_meta_open(SiftScopeMeta *m, const char *base, uint64 len)
{
	return sift_scope_meta_open_ex(m, base, len, 0);
}

bool
sift_scope_meta_ensure_topk(SiftScopeMeta *m)
{
	bool		ok = true;

	if (m->topk_packed)
	{
		MemoryContext old = MemoryContextSwitchTo(m->topk_cx);

		ok = topk_unpack(m, true);
		MemoryContextSwitchTo(old);
		m->topk_packed = !ok;
	}
	return ok;
}

bool
sift_scope_meta_open_ex(SiftScopeMeta *m, const char *base, uint64 len, uint32 flags)
{
	return sift_scope_meta_open_range(m, &(SiftScopeSection) {.p = base,.len = len}, flags);
}

bool
sift_scope_meta_open_range(SiftScopeMeta *m, const SiftScopeSection *obj, uint32 flags)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint64		len = obj->len;
	SiftScopeSection hdr, maps;
	uint32		cnt;
	uint64		pool,
				off;
	uint32		topk_flags = 0;

	memset(m, 0, sizeof(*m));
	if (len < sizeof(tr))
		return false;
	sift_scope_bytes_read(obj, len - sizeof(tr), sizeof(tr), &tr);
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP || tr.dir_off > len - sizeof(tr) ||
		len - sizeof(tr) - tr.dir_off != (uint64) tr.nsec * sizeof(*dir))
		return false;
	sift_scope_bytes_read(obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	if (!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_HDR, &hdr) || hdr.len < sizeof(m->hdr))
		return false;
	sift_scope_bytes_read(&hdr, 0, sizeof(m->hdr), &m->hdr);
	if (m->hdr.magic != SIFT_SCOPE_META_MAGIC || m->hdr.version != SIFT_SCOPE_META_VER ||
		hdr.len != sizeof(m->hdr) + (uint64) m->hdr.nparts * sizeof(SiftScopePartMapEntry) ||
		((m->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0) != (m->hdr.total_granules > SIFT_TOPK_COMPACT_GRANS) || (m->hdr.flags & (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA)) != (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA))
		return false;
	if (!rings_valid(&m->hdr, &m->ntopk_rings) || !filter_valid(&m->hdr))
		return false;
	if ((m->hdr.flags & SIFT_SMETA_MAP_MEAS) &&
		(!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MAP_MEAS, &maps) || !sift_scope_map_meas_read(&m->map_meas, &maps)))
		return false;
	m->len = len;
	m->partmap = hdr;
	m->partmap.off += sizeof(m->hdr);
	m->partmap.len -= sizeof(m->hdr);
	if (hdr.p != NULL)
		m->partmap.p += sizeof(m->hdr);
	m->parts = (const SiftScopePartMapEntry *) m->partmap.p;
	if (!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L0_SLICE, &m->l0) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L1, &m->l1) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_TOPK, &m->topk) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MONTHMAP, &m->monthmap) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_L2, &m->l2) || !section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_KEYDIR, &m->keydir) ||
		!section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_DICT, &m->dict))
		return false;
	if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_ENT_ROUTE, &m->ent_route) &&
		(!(m->hdr.flags & SIFT_SMETA_CLUSTERED_PP) || !sift_ent_route_check(&m->ent_route)))
		return false;
	if (section_find(obj, tr.dir_off, dir, tr.nsec, SEC_SCOPE_MEMBER_KEYS, &m->member_keys) &&
		!sift_ent_route_check(&m->member_keys))
		return false;
	if (!footer_read(&m->l0, &cnt, &pool, sizeof(SiftScopeL0SliceEntry), &off) || cnt != m->hdr.nl0_slices)
		return false;
	m->slices_off = off;
	if (m->l0.p != NULL)
		m->slices = (const SiftScopeL0SliceEntry *) (m->l0.p + off);
	if (!footer_read(&m->l1, &cnt, &pool, sizeof(SiftScopeL1Node), &off) || cnt != m->hdr.nl1_nodes)
		return false;
	m->nodes_off = off;
	if (m->l1.p != NULL)
		m->nodes = (const SiftScopeL1Node *) (m->l1.p + off);
	if (!footer_read(&m->l2, &cnt, &pool, sizeof(SiftScopeL2Root), &off) || cnt != m->hdr.nkeys)
		return false;
	m->roots_off = off;
	if (m->l2.p != NULL)
		m->roots = (const SiftScopeL2Root *) (m->l2.p + off);
	if (m->keydir.len != (uint64) ((m->hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK) * sizeof(int64))
		return false;
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].tag == SEC_SCOPE_TOPK)
			topk_flags = dir[i].flags;
		else if (dir[i].flags != 0)
			return false;
	}
	if (topk_flags == SIFT_SEC_TOPK_BLOCKS || topk_flags == SIFT_SEC_TOPK_BLOCKS64)
		return sift_scope_topk_open_blocks(m, topk_flags == SIFT_SEC_TOPK_BLOCKS64);
	if (topk_flags != 0 && topk_flags != SIFT_SEC_LZ4)
		return false;

	if (topk_flags == SIFT_SEC_LZ4 && (flags & SIFT_SMETA_OPEN_LAZY_TOPK))
	{
		m->topk_stored = m->topk.len;
		m->topk_cx = CurrentMemoryContext;
		m->topk_packed = true;
		return true;
	}
	return topk_unpack(m, topk_flags == SIFT_SEC_LZ4);
}

const SiftScopeL2Root *
sift_scope_l2_find(const SiftScopeMeta *m, int64 scope_key, SiftScopeL2Root *out)
{
	uint32		nf = m->keydir.len / sizeof(int64),
				lo = 0,
				hi = nf,
				f;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		fence;

		sift_scope_bytes_read(&m->keydir, (uint64) mid * sizeof(fence), sizeof(fence), &fence);
		if (fence <= scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == 0)
		return NULL;
	f = lo - 1;
	lo = f * SIFT_SCOPE_KEY_BLOCK;
	hi = Min(m->hdr.nkeys, lo + SIFT_SCOPE_KEY_BLOCK);
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		const SiftScopeL2Root *r = sift_scope_root_at(m, mid, out);

		if (r->scope_key == scope_key)
			return r;
		if (r->scope_key < scope_key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return NULL;
}

bool
sift_scope_gidx_part(const SiftScopeMeta *m, uint32 gidx, uint64 *part_gen, uint32 *granule_id)
{
	uint32		lo = 0,
				hi = m->hdr.nparts;

	const SiftScopePartMapEntry *part;
	SiftScopePartMapEntry entry;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		part = sift_scope_part_at(m, mid, &entry);
		if (part->base_granule_idx + part->ngranules <= gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo == m->hdr.nparts)
		return false;
	part = sift_scope_part_at(m, lo, &entry);
	if (part->base_granule_idx > gidx || part->part_gen == 0)
		return false;
	*part_gen = part->part_gen;
	*granule_id = gidx - part->base_granule_idx;
	return true;
}

uint32
sift_scope_node_refs(const SiftScopeMeta *m, const SiftScopeL1Node *n, SiftScopeGranRef *out)
{
	WireCur		c;
	int64		prev = 0;

	char *owned;

	wire_cur(&c, sift_scope_bytes_view(&m->l1, n->ref_off, n->ref_len, &owned), n->ref_len);
	for (uint32 i = 0; i < n->nrefs; i++)
	{
		uint64		g = wire_get_var(&c);
		uint32		slice = (uint32) wire_get_var(&c) - 1;

		prev = i == 0 ? wire_unzig(g) : prev + wire_unzig(g);
		out[i] = (SiftScopeGranRef) {(uint32) prev, slice};
	}
	if (owned != NULL)
		pfree(owned);
	SIFT_INVARIANT(!c.bad, "scope object: a damaged ref list");
	return n->nrefs;
}

uint32
sift_scope_key_refs(const SiftScopeMeta *m, const SiftScopeL2Root *r, SiftScopeGranRef *out)
{
	uint32		n = 0;

	for (uint32 i = 0; i < r->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + i, &(SiftScopeL1Node) {0});

		if (out != NULL)
			sift_scope_node_refs(m, nd, out + n);
		n += nd->nrefs;
	}
	return n;
}

static const uint32 bloom_salt[8] = {0x47b6137bU, 0x44974d91U, 0x8824ad5bU, 0xa2b7289dU, 0x705495c7U, 0x2df1424bU, 0x9efc4947U, 0x5c6bfb31U};

/* STOR[STOR-SCOPE-09]: member Bloom sized by node member count (32 B blocks; no skew sizing) */
uint32
sift_bloom_blocks(uint32 members)
{
	return Max(1, (members * 10 + 255) / 256);
}

static inline uint64
member_hash(int64 member)
{
	return hash_bytes_uint32_extended((uint32) member, (uint64) (member >> 32));
}

void
sift_bloom_add(char *bits, uint32 nblocks, int64 member)
{
	uint64		h = member_hash(member);
	uint32	   *blk = (uint32 *) (bits + (uint64) ((h >> 32) % nblocks) * 32);

	for (int i = 0; i < 8; i++)
		blk[i] |= 1U << (((uint32) h * bloom_salt[i]) >> 27);
}

bool
sift_bloom_has(const char *bits, uint32 len, int64 member)
{
	uint64		h = member_hash(member);
	uint32		nblocks = len / 32;
	uint32		blk[8];

	memcpy(blk, bits + (uint64) ((h >> 32) % nblocks) * 32, 32);
	for (int i = 0; i < 8; i++)
		if (!(blk[i] & (1U << (((uint32) h * bloom_salt[i]) >> 27))))
			return false;
	return true;
}

/* The exact members of a node: ascending int64 */
static bool
sorted_list_has(const SiftScopeSection *s, uint32 off, uint32 n, int64 member)
{
	uint32		lo = 0;

	while (lo < n)
	{
		uint32		mid = lo + (n - lo) / 2;
		int64		v;

		sift_scope_bytes_read(s, off + (uint64) mid * sizeof(v), sizeof(v), &v);

		if (v == member)
			return true;
		if (v < member)
			lo = mid + 1;
		else
			n = mid;
	}
	return false;
}

bool
sift_scope_node_has_member(const SiftScopeMeta *m, const SiftScopeL1Node *n, int64 member)
{
	if (member < n->member_lo || member > n->member_hi)
		return false;
	if (n->bloom_len == 0)
		return true;
	if (n->flags & SIFT_L1_HAS_BLOOM)
		{
		uint32		block = (member_hash(member) >> 32) % (n->bloom_len / 32);
		char		bits[32];

		sift_scope_bytes_read(&m->l1, n->bloom_off + (uint64) block * sizeof(bits), sizeof(bits), bits);
		return sift_bloom_has(bits, sizeof(bits), member);
	}
	return sorted_list_has(&m->l1, n->bloom_off, n->bloom_len / 8, member);
}

bool
sift_scope_node_hits_any(const SiftScopeMeta *m, const SiftScopeL1Node *n, const int64 *sorted, uint32 nm)
{
	uint32		lo = 0,
				hi = nm;

	if (nm == 0 || sorted[nm - 1] < n->member_lo || sorted[0] > n->member_hi)
		return false;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (sorted[mid] < n->member_lo)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (n->bloom_len == 0)
		return lo < nm && sorted[lo] <= n->member_hi;
	for (; lo < nm && sorted[lo] <= n->member_hi; lo++)
		if (sift_scope_node_has_member(m, n, sorted[lo]))
			return true;
	return false;
}

static bool
cube_at(const SiftScopeSection *s, uint32 off, uint32 len, SiftScopeCubeAcc *out)
{
	char	   *owned;
	bool		ok;

	if (!sift_scope_bytes_fit(s, off, len))
		return false;
	ok = sift_scube_read(sift_scope_bytes_view(s, off, len, &owned), len, out);
	if (owned != NULL)
		pfree(owned);
	return ok;
}

/* The cell of month in a directory of nmonths cells at off in s */
static bool
month_cell(const SiftScopeSection *s, uint32 off, uint32 nmonths, int32 month, SiftScopeMonthCell *cell)
{
	uint32		lo = 0,
				hi = nmonths;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		sift_scope_bytes_read(s, off + (uint64) mid * sizeof(*cell), sizeof(*cell), cell);
		if (cell->month_id == month)
			return true;
		if (cell->month_id < month)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

bool
sift_scope_key_cube(const SiftScopeMeta *m, const SiftScopeL2Root *r, int32 month, SiftScopeCubeAcc *out)
{
	const SiftScopeSection *s = (r->flags & SIFT_L2_SINGLE_L1) ? &m->l1 : &m->l2;
	SiftScopeMonthCell c;

	if (month == SIFT_SCOPE_NO_MONTH)
		return cube_at(s, r->all_cube_off, r->all_cube_len, out);
	return month_cell(s, r->month_dir_off, r->nmonths, month, &c) && cube_at(s, c.cube_off, c.cube_len, out);
}

bool
sift_scope_node_cube(const SiftScopeMeta *m, const SiftScopeL1Node *n, int32 month, SiftScopeCubeAcc *out)
{
	SiftScopeMonthCell c;

	if (month == SIFT_SCOPE_NO_MONTH)
		return cube_at(&m->l1, n->all_cube_off, n->all_cube_len, out);
	return month_cell(&m->l1, n->month_dir_off, n->nmonths, month, &c) && cube_at(&m->l1, c.cube_off, c.cube_len, out);
}

bool
sift_scope_slice_cube(const SiftScopeMeta *m, uint32 slice_id, SiftScopeCubeAcc *out)
{
	const SiftScopeL0SliceEntry *slice;

	if (slice_id >= m->hdr.nl0_slices)
		return false;
	slice = sift_scope_slice_at(m, slice_id, &(SiftScopeL0SliceEntry) {0});
	return cube_at(&m->l0, slice->cube_off, slice->cube_len, out);
}

uint32
sift_scope_group_by(const SiftScopeMeta *m, int32 month, void (*fn) (void *arg, const SiftScopeL2Root *r, const SiftScopeCubeAcc *c), void *arg)
{
	uint32		n = 0;

	for (uint32 i = 0; i < m->hdr.nkeys; i++)
	{
		const SiftScopeL2Root *r = sift_scope_root_at(m, i, &(SiftScopeL2Root) {0});
		SiftScopeCubeAcc c;

		if (!sift_scope_key_cube(m, r, month, &c))
			continue;
		fn(arg, r, &c);
		sift_scube_free(&c);
		n++;
	}
	return n;
}
