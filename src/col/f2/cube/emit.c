/*
 * col/f2/cube/emit.c - the writer of the immutable scope summary object (col/f2/cube/object.c holds the reader and canonical dictionary).
 *
 * Layout: the sections in the order level 0, level 1, ring, month map, level 2, key directory, dictionary, header; then the directory of the
 * sections and the trailer. Each section is written front to back and its counts sit in a footer, so a section is appended without a pass back.
 * Every offset inside a section is from the start of that section.
 */
/* check-memory: allow-allocs the arrays follow the keys and level-1 nodes of one summary, which the build holds by design (88 bytes a node, 104 a key) */
#include "core/host.h"
#include "core/bounds.h"
#include "common/hashfn.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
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

uint32
sift_scope_write_months_ex(StringInfo blk, const SiftScopeMonthTable *months, uint32 all_off, uint32 all_len,
						   SiftOptWriters *opt, uint32 top2_min_rows)
{
	SiftScopeMonthCell *cells = palloc(sizeof(*cells) * months->n);
	uint32		dir;

	sift_phase_visit(sift_resource_id(scope_cube_pack, scope_write_months_visits, count));
	for (uint32 i = 0; i < months->n; i++)
	{
		uint32		at = blk->len;
		uint32		len;

		sift_scube_write_ex(blk, &months->e[i].cube, opt, top2_min_rows);
		len = blk->len - at;
		if (opt == NULL && months->n == 1 && len == all_len && memcmp(blk->data + all_off, blk->data + at, len) == 0)
		{
			blk->len = at;
			at = all_off;
		}
		cells[i] = (SiftScopeMonthCell) {months->e[i].month_id, at, len};
	}
	dir = blk->len;
	appendBinaryStringInfo(blk, (char *) cells, months->n * sizeof(*cells));
	pfree(cells);
	return dir;
}

static bool
same_cube_inline(const SiftScopeCubeAcc *a, const SiftScopeCubeAcc *b)
{
	StringInfoData sa,
				sb;
	bool		eq;

	if (a->row_count != b->row_count || a->has_time != b->has_time)
		return false;
	initStringInfo(&sa);
	initStringInfo(&sb);
	sift_scube_write(&sa, a);
	sift_scube_write(&sb, b);
	eq = sa.len == sb.len && memcmp(sa.data, sb.data, sa.len) == 0;
	pfree(sa.data);
	pfree(sb.data);
	return eq;
}

/* The level-2 block of a key: its all-time cube, the cubes of its months, their directory */
void
sift_l2_block_ex(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all,
				 const SiftScopeMonthTable *months, SiftOptWriters *opt, uint32 top2_min_rows)
{
	root->all_cube_off = blk->len;
	sift_scube_write_ex(blk, all, opt, top2_min_rows);
	root->all_cube_len = blk->len - root->all_cube_off;
	sift_smonth_sort(months);
	if (months->n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary month count %u exceeds %u limit", months->n, UINT16_MAX),
						errhint("Narrow the timestamp range per scope key.")));
	root->nmonths = (uint16) months->n;
	if (months->n > 0)
	{
		if (opt != NULL && months->n == 1 && same_cube_inline(all, &months->e[0].cube))
		{
			SiftScopeMonthCell cell = {months->e[0].month_id, root->all_cube_off, root->all_cube_len};

			root->month_dir_off = blk->len;
			appendBinaryStringInfo(blk, (char *) &cell, sizeof(cell));
		}
		else
			root->month_dir_off = sift_scope_write_months_ex(blk, months, root->all_cube_off, root->all_cube_len, opt, top2_min_rows);
	}
}

void
sift_l2_block_opt(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all,
				  const SiftScopeMonthTable *months, SiftOptWriters *opt)
{
	sift_l2_block_ex(blk, root, all, months, opt, SIFT_EXT_TOP2_MIN_ROWS);
}

void
sift_l2_block(StringInfo blk, SiftScopeL2Root *root, const SiftScopeCubeAcc *all, const SiftScopeMonthTable *months)
{
	sift_l2_block_opt(blk, root, all, months, NULL);
}

void
sift_scope_write_flat(void *arg, const void *bytes, uint64 n)
{
	sift_phase_visit(sift_resource_id(scope_build_flat, scope_write_flat_visits, count));
	appendBinaryStringInfo(arg, bytes, n);
}

void
sift_scope_stream_range(SiftScopeWrite *out, const SiftScopeSection *section, uint64 off, uint64 len)
{
	if (section->p != NULL)
	{
		sift_scope_bytes_check(section, off, len);
		sift_scope_write(out, section->p + off, len);
	}
	else if (len != 0)
	{
		const uint64 cap = 64 * 1024;
		char	   *buf;

		sift_scope_bytes_check(section, off, len);
		if (out->borrow != NULL && out->borrow(out->arg, section, off, len))
		{
			out->len += len;
			return;
		}
		buf = palloc(Min(cap, len));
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

static void
emit_aligned_block(SiftScopeWrite *out, const char *p, const SiftScopeSection *sec, uint64 off, uint32 len,
				   uint32 base, uint32 cells, uint32 nmonths, int64 delta)
{
	const uint64 aligned = MAXALIGN((uint64) len);

	if (p == NULL && delta == 0 && out->borrow != NULL && sift_scope_bytes_fit(sec, off, aligned) &&
		out->borrow(out->arg, sec, off, aligned))
		out->len += aligned;
	else
		sift_emit_block(out, p, sec, off, len, base, cells, nmonths, delta);
}

void
sift_emit_relocate_l1_node(SiftScopeL1Node *d, uint32 old_base, uint64 at)
{
	d->flags = (d->flags & ~SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
	d->ref_off = (uint32) at;
	if (d->bloom_len > 0)
		d->bloom_off = (uint32) (at + (d->bloom_off - old_base));
	d->all_cube_off = (uint32) (at + (d->all_cube_off - old_base));
	if (d->nmonths > 0)
		d->month_dir_off = (uint32) (at + (d->month_dir_off - old_base));
	if (d->day_len > 0)
		d->day_off = (uint32) (at + (d->day_off - old_base));
	if (d->excl_len > 0)
		d->excl_off = (uint32) (at + (d->excl_off - old_base));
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

#define L0_EMIT_BATCH 64

static uint32
l0_read_batch(const SiftEmit *em, uint32 pos, SiftScopeL0SliceEntry *buf, uint32 cap)
{
	uint32		take = Min(cap, em->l0_nentries - pos);

	if (em->l0_entries != NULL)
		memcpy(buf, em->l0_entries + pos, (Size) take * sizeof(*buf));
	else
	{
		const Size entry_bytes = sift_scope_l0_entry_bytes(em->l0_entries_untimed);

		/* Read into the tail so emission can expand each entry without overwriting the next. */
		sift_scope_bytes_read(&em->l0_entries_sec, (uint64) pos * entry_bytes, (uint64) take * entry_bytes,
							  (char *) (buf + take) - take * entry_bytes);
	}
	return take;
}

static const SiftScopeL0SliceEntry *
l0_batch_entry(const SiftEmit *em, SiftScopeL0SliceEntry *batch, uint32 take, uint32 i)
{
	SiftScopeL0SliceEntry *entry = batch + i;

	if (em->l0_entries_untimed)
	{
		const Size bytes = sift_scope_l0_entry_bytes(true);
		const char *src = (char *) (batch + take) - (take - i) * bytes;

		memmove(entry, src, bytes);
		memset((char *) entry + bytes, 0, sizeof(*entry) - bytes);
	}
	return entry;
}

void
sift_emit_l0_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em, bool *off64)
{
	bool		use64 = em->l0.len > UINT32_MAX;
	uint64		cur = 0;
#ifdef SIFT_TESTING
	uint64		entry_hash = 0;
	uint64		memberships = 0;
	uint32		visited = 0;
#endif

	dir[*nsec] = (SiftScopeSecEntry) {SEC_SCOPE_L0_SLICE, 0, 0, 0, 0};
	if (out->len == 0)
		sift_scope_stream_range(out, &em->l0, 0, em->l0.len);
	else
		SIFT_INVARIANT(em->l0.p == NULL && em->l0.read == NULL && out->len == em->l0.len,
					   "scope object: unexpected bytes before slice directory");
	sift_scope_write_pad(out);
	for (uint32 pos = 0; pos < em->l0_nentries;)
	{
		SiftScopeL0SliceEntry batch[L0_EMIT_BATCH];
		uint32		take = l0_read_batch(em, pos, batch, L0_EMIT_BATCH);

		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < take; i++)
		{
			const SiftScopeL0SliceEntry *entry = l0_batch_entry(em, batch, take, i);

			if (entry->cube_len == 0)
				continue;
			uint64		off = use64 ? cur + (uint32) (entry->cube_off - (uint32) cur) : entry->cube_off;

			SIFT_INVARIANT(sift_scope_bytes_fit(&em->l0, off, entry->cube_len),
						   "scope object: level-0 slice outside pool");
			cur = off + entry->cube_len;
#ifdef SIFT_TESTING
			entry_hash = hash_bytes_extended((const unsigned char *) entry, sizeof(*entry), entry_hash);
			memberships += entry->row_count;
			visited++;
#endif
		}
		sift_scope_write(out, (char *) batch, (uint64) take * sizeof(SiftScopeL0SliceEntry));
		pos += take;
	}
#ifdef SIFT_TESTING
	if (em->l0_entries == NULL && em->l0_nentries != 0)
	{
		const SiftScopeSection *sec = &em->l0_entries_sec;
		const bool	spilled = sec->read == sift_scpool_read;
		const bool	merged = sec->p == NULL && !spilled;
		Size		bytes = L0_EMIT_BATCH * sizeof(SiftScopeL0SliceEntry);

		if (!merged)
		{
			const SiftScopePool *pool = sec->arg;

			bytes += sizeof(SiftScopePool) + GetMemoryChunkSpace(spilled ? (void *) pool->spill.file : (void *) sec->p);
		}
		elog(DEBUG1, "scope directory pid=%d visited=%u memberships=%llu bytes=%zu written=%llu read=%llu spill=%d merge=%d hash=%llu",
			 MyProcPid, visited, (unsigned long long) memberships, bytes, merged ? 0ULL : (unsigned long long) sec->len,
			 (unsigned long long) visited * sift_scope_l0_entry_bytes(em->l0_entries_untimed),
			 spilled, merged, (unsigned long long) entry_hash);
	}
#endif
	if (use64)
	{
		cur = 0;
		for (uint32 pos = 0; pos < em->l0_nentries;)
		{
			SiftScopeL0SliceEntry batch[L0_EMIT_BATCH];
			uint32		hi[L0_EMIT_BATCH];
			uint32		take = l0_read_batch(em, pos, batch, L0_EMIT_BATCH);

			CHECK_FOR_INTERRUPTS();
			for (uint32 i = 0; i < take; i++)
			{
				const SiftScopeL0SliceEntry *entry = l0_batch_entry(em, batch, take, i);
				const uint64 off = entry->cube_len > 0 ? cur + (uint32) (entry->cube_off - (uint32) cur) : cur;

				hi[i] = (uint32) (off >> 32);
				cur = off + entry->cube_len;
			}
			sift_scope_write(out, (char *) hi, (uint64) take * sizeof(uint32));
			pos += take;
		}
		if (off64 != NULL)
			*off64 = true;
	}
	{
		uint32		f[2] = {em->l0_nentries, use64 ? SIFT_SEC_FOOTER_OFF64 : 0};

		sift_scope_write(out, (char *) f, sizeof(f));
		sift_scope_write(out, (char *) &em->l0.len, sizeof(uint64));
	}
	sift_emit_end_section(out, dir, nsec, 0);
}

void
sift_emit_parts(SiftEmit *em, const SiftScopePartSource *source, const SiftScopePartMapEntry *parts, uint32 n)
{
	sift_phase_visit(sift_resource_id(scope_build_merge, emit_parts_visits, count));
	em->source = source;
	em->parts = parts;
	em->hdr.nparts = source != NULL ? source->nparts : n;
	em->hdr.max_part_gen = source != NULL ? source->max_gen : 0;
	for (uint32 i = 0; i < n; i++)
		em->hdr.max_part_gen = Max(em->hdr.max_part_gen, parts[i].part_gen);
}

void
sift_emit_l1_node(SiftScopeWrite *out, uint64 l1_start, uint32 node_id, uint32 key_ord,
				  const SiftKeyNodeRec *nr, SiftScopeL1Node *out_desc, uint32 *out_hi, bool *l1_off64)
{
	SiftScopeL1Node d = nr->node;
	const SiftScopeSection *sec = nr->sec != NULL ? nr->sec : (nr->from != NULL ? &nr->from->l1 : NULL);
	const uint32 old_base = (d.flags & SIFT_L1_REL_OFF) != 0 ? 0 : d.ref_off;
	const bool	src_cell_rel = (d.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0;
	const int64 cell_delta = (!src_cell_rel && old_base != 0) ? -(int64) old_base : 0;
	uint64		at;

	sift_scope_write_pad(out);
	at = out->len - l1_start;
	emit_aligned_block(out, nr->block, sec, nr->block_off, nr->block_len,
					old_base, d.month_dir_off, d.nmonths, cell_delta);
	d.node_id = node_id;
	d.key_ordinal = key_ord;
	if (at + nr->block_len <= UINT32_MAX)
	{
		sift_emit_relocate_l1_node(&d, old_base, at);
		*out_hi = 0;
	}
	else
	{
		d.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
		d.ref_off = (uint32) at;
		if (d.bloom_len > 0)
			d.bloom_off = d.bloom_off - old_base;
		d.all_cube_off = d.all_cube_off - old_base;
		if (d.nmonths > 0)
			d.month_dir_off = d.month_dir_off - old_base;
		if (d.day_len > 0)
			d.day_off = d.day_off - old_base;
		if (d.excl_len > 0)
			d.excl_off = d.excl_off - old_base;
		*out_hi = (uint32) (at >> 32);
		*l1_off64 = true;
	}
	*out_desc = d;
}

void
sift_emit_l2_root(SiftScopeWrite *out, uint64 l2_start, const SiftKeyRec *rec,
				  SiftScopeL2Root *out_root, bool *off64, SiftOptWriters *opt)
{
	const uint32 old_base = (rec->root.flags & SIFT_L2_REL_OFF) != 0 ? 0 : rec->root.all_cube_off;
	const bool	src_cell_rel = (rec->root.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0;
	const int64 cell_delta = (!src_cell_rel && old_base != 0) ? -(int64) old_base : 0;
	const uint64 src_lo = rec->from != NULL ? sift_scope_l2_base(&rec->root) : (uint64) rec->l2block_off;
	uint64		at;
	uint32		blk_len = rec->l2block_len;
	uint32		mdir_rel = rec->root.month_dir_off - old_base;

	if (rec->l2block_len == 0)
		return;
	sift_scope_write_pad(out);
	at = out->len - l2_start;
	if (rec->from != NULL && (opt != NULL || rec->from->dset_streams.len > 0 || rec->from->lazy_groups.len > 0) &&
		!(opt != NULL && opt->base_src == rec->from))
	{
		const SiftScopeMeta *sm = rec->from;
		const uint64 base = (rec->root.flags & SIFT_L2_REL_OFF) != 0 ? src_lo : 0;
		const uint64 cbase = src_cell_rel ? src_lo : 0;
		StringInfoData blk;

		const uint64 all_abs = (rec->root.flags & SIFT_L2_REL_OFF) != 0 ? src_lo : (uint64) rec->root.all_cube_off;

		initStringInfo(&blk);
		if (rec->root.all_cube_len > 0)
			sift_opt_rebind_cube(&blk, sm, &sm->l2, all_abs, rec->root.all_cube_len, opt);
		out_root->all_cube_len = (uint32) blk.len;
		if (rec->root.nmonths > 0)
		{
			SiftScopeMonthCell *cells = palloc(sizeof(*cells) * rec->root.nmonths);

			sift_scope_bytes_read(&sm->l2, base + rec->root.month_dir_off,
								  (uint64) rec->root.nmonths * sizeof(*cells), cells);
			for (uint32 i = 0; i < rec->root.nmonths; i++)
			{
				if (cells[i].cube_len == rec->root.all_cube_len && cbase + cells[i].cube_off == all_abs)
				{
					cells[i].cube_off = 0;
					cells[i].cube_len = out_root->all_cube_len;
				}
				else
				{
					const uint32 cat = (uint32) blk.len;

					if (cells[i].cube_len > 0)
						sift_opt_rebind_cube(&blk, sm, &sm->l2, cbase + cells[i].cube_off, cells[i].cube_len, opt);
					cells[i].cube_off = cat;
					cells[i].cube_len = (uint32) blk.len - cat;
				}
			}
			mdir_rel = (uint32) blk.len;
			appendBinaryStringInfo(&blk, (char *) cells, (int) (rec->root.nmonths * sizeof(*cells)));
			pfree(cells);
		}
		blk_len = (uint32) blk.len;
		if (cell_delta == 0 && blk_len == rec->l2block_len)
		{
			char	   *owned = NULL;
			const char *prev = sift_scope_bytes_view(&sm->l2, src_lo, blk_len, &owned);
			const bool	same = memcmp(prev, blk.data, blk_len) == 0;

			if (owned != NULL)
				pfree(owned);
			if (same)
				sift_scope_stream_range(out, &sm->l2, src_lo, blk_len);
			else
				sift_scope_write(out, blk.data, (uint64) blk_len);
		}
		else
			sift_scope_write(out, blk.data, (uint64) blk_len);
		pfree(blk.data);
	}
	else
		emit_aligned_block(out, rec->from == NULL ? rec->l2block : NULL,
						   rec->from != NULL ? &rec->from->l2 : &rec->l2section, src_lo, rec->l2block_len,
						   old_base, rec->root.month_dir_off, rec->root.nmonths, cell_delta);
	if (at + blk_len <= UINT32_MAX)
	{
		out_root->flags = (out_root->flags & ~SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
		out_root->all_cube_off = (uint32) at;
		if (out_root->nmonths > 0)
			out_root->month_dir_off = (uint32) (at + mdir_rel);
		out_root->reserved1[1] &= UINT64CONST(0xFFFFFFFF);
	}
	else
	{
		out_root->flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
		out_root->all_cube_off = (uint32) at;
		if (out_root->nmonths > 0)
			out_root->month_dir_off = mdir_rel;
		out_root->reserved1[1] = (out_root->reserved1[1] & UINT64CONST(0xFFFFFFFF)) | ((at >> 32) << 32);
		*off64 = true;
	}
}

static void
emit_buf_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag, StringInfo buf)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, tag);

	sift_scope_write(out, buf->data, buf->len);
	sift_emit_end_section(out, dir, nsec, s);
	resetStringInfo(buf);
}

static void
sift_emit_stream_sec(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag, const SiftScopeSection *sec)
{
	uint64		s = sift_emit_begin_section(out, dir, nsec, tag);

	sift_scope_stream_range(out, sec, 0, sec->len);
	sift_emit_end_section(out, dir, nsec, s);
}

void
sift_emit_tail_sections(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, const SiftEmit *em,
						SiftScopeMetaHeader *hdr, uint32 nkeys, uint32 nnodes,
						const int64 *keydir, uint32 nkeydir, SiftOptWriters *opt)
{
	SiftScopeTrailer tr;
	StringInfoData buf;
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

	initStringInfo(&buf);
	if (em->map_meas != NULL && em->map_meas->n > 0)
	{
		hdr->flags |= SIFT_SMETA_MAP_MEAS;
		sift_scope_map_meas_write(&buf, em->map_meas);
		emit_buf_section(out, dir, nsec, SEC_SCOPE_MAP_MEAS, &buf);
	}
	if (em->base_bins != NULL && sift_mm_any(em->base_bins->bin_meas))
	{
		sift_scope_base_bins_write(&buf, em->base_bins);
		emit_buf_section(out, dir, nsec, SEC_SCOPE_BASE_BINS, &buf);
	}
	if (em->list_meas != NULL && em->list_meas->n > 0)
	{
		hdr->flags |= SIFT_SMETA_LIST_MEAS;
		sift_scope_list_meas_write(&buf, em->list_meas);
		emit_buf_section(out, dir, nsec, SEC_SCOPE_LIST_MEAS, &buf);
	}
	pfree(buf.data);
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
	const bool	has_owners = (em->source != NULL && em->source->write_owners != NULL) || em->part_owners != NULL;

	hdr->magic = SIFT_SCOPE_META_MAGIC;
	hdr->version = has_owners ? SIFT_SCOPE_META_VER_V3 : SIFT_SCOPE_META_VER;
	if (has_owners)
		hdr->flags |= SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3;
	else
		hdr->flags &= ~(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
	hdr->nkeys = nkeys;
	hdr->nl1_nodes = nnodes;
	hdr->nl0_slices = em->l0_nentries;
	s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_HDR);
	sift_scope_write(out, (char *) hdr, sizeof(*hdr));
	if (!has_owners)
	{
		if (em->source != NULL)
			em->source->write(em->source->arg, out);
		else
			sift_scope_write(out, (char *) em->parts, (uint64) hdr->nparts * sizeof(SiftScopePartMapEntry));
	}
	sift_emit_end_section(out, dir, nsec, s);

	if (has_owners)
		sift_v3_emit_part_dir(out, dir, nsec, em, hdr);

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

	if (em->route_parts.len > 0 && !em->route_merge)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ENT_ROUTE);
		sift_ent_route_write_parts(out, &em->route_parts, hdr->max_part_gen);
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

	if (em->pair_ckpt_v2.len > 0)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2);
		sift_scope_stream_range(out, &em->pair_ckpt_v2, 0, em->pair_ckpt_v2.len);
		sift_emit_end_section(out, dir, nsec, s);
	}
	else if (em->pairs != NULL)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_PAIR_CKPT_V2);
		sift_pck2_write_pairs(out, em->pairs);
		sift_emit_end_section(out, dir, nsec, s);
	}
	if (em->member_postings.len > 0)
		sift_emit_stream_sec(out, dir, nsec, SEC_SCOPE_MEMBER_POSTINGS, &em->member_postings);
	if (em->part_contrib.len > 0)
	{
		if (has_owners)
			sift_v3_emit_part_cubes(out, dir, nsec, &em->part_contrib);
		else
		{
			s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_PART_CONTRIB);
			sift_scope_stream_range(out, &em->part_contrib, 0, em->part_contrib.len);
			sift_emit_end_section(out, dir, nsec, s);
		}
	}
	if (em->absorbed != NULL && (em->absorbed->nentries > 0 || FullTransactionIdIsValid(em->absorbed->seen)))
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_ABSORBED);
		sift_scope_absorbed_write(out, em->absorbed);
		sift_emit_end_section(out, dir, nsec, s);
	}
	if (em->list_cube.len > 0)
	{
		s = sift_emit_begin_section(out, dir, nsec, SEC_SCOPE_LIST_CUBE);
		sift_scope_stream_range(out, &em->list_cube, 0, em->list_cube.len);
		sift_emit_end_section(out, dir, nsec, s);
	}

	if (opt != NULL)
	{
		if (opt->v2)
			sift_opt_writers_emit_v2(opt, out, dir, nsec);
		else
		{
			sift_opt_stream_emit(&opt->dset, out, dir, nsec, SEC_SCOPE_DSET_STREAMS);
			sift_opt_stream_emit(&opt->group, out, dir, nsec, SEC_SCOPE_LAZY_GROUPS);
		}
	}

	sift_scope_write_pad(out);
	tr = (SiftScopeTrailer) {SIFT_SCOPE_META_MAGIC, *nsec, out->len};
	sift_scope_write(out, (char *) dir, (uint64) *nsec * sizeof(dir[0]));
	sift_scope_write(out, (char *) &tr, sizeof(tr));
}

void
sift_emit_object(StringInfo flat, SiftScopeWrite *stream, SiftEmit *em, SiftKeyRec *recs, uint32 nrecs)
{
	SiftScopeWrite local = {.append = sift_scope_write_flat, .arg = flat, .len = flat != NULL ? flat->len : 0};
	SiftScopeWrite *out = stream == NULL ? &local : stream;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		nsec = 0;
	uint64		s;
	SiftScopeL1Node *descs;
	uint32	   *l1_hi;
	bool		l0_off64 = false,
				l1_off64 = false,
				any_off64 = false;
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
	hdr.flags &= ~(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64);
	for (uint32 i = 0; i < nrecs; i++)
		nnodes += recs[i].nnodes;
	/* check-memory: allow descriptor array follows the level-1 nodes of one summary */
	descs = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*descs) * Max(nnodes, 1));
	/* check-memory: allow 4-byte high-offset table follows level-1 nodes of one summary */
	l1_hi = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*l1_hi) * Max(nnodes, 1));

	sift_emit_l0_section(out, dir, &nsec, em, &l0_off64);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L1);
	nnodes = 0;
	for (uint32 i = 0; i < nrecs; i++)
	{
		SiftKeyRec *r = &recs[i];

		r->root.l1_first = nnodes;
		r->root.l1_count = r->nnodes;
		for (uint32 j = 0; j < r->nnodes; j++)
		{
			sift_emit_l1_node(out, s, nnodes, i, &r->nodes[j], &descs[nnodes], &l1_hi[nnodes], &l1_off64);
			nnodes++;
		}
	}
	pool = out->len - s;
	sift_scope_write_pad(out);
	sift_scope_write(out, (char *) descs, (uint64) nnodes * sizeof(*descs));
	if (l1_off64)
	{
		if (nnodes > 0)
			sift_scope_write(out, (char *) l1_hi, (uint64) nnodes * sizeof(*l1_hi));
		any_off64 = true;
	}
	{
		uint32		f[2] = {nnodes, l1_off64 ? SIFT_SEC_FOOTER_OFF64 : 0};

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
				any_off64 = true;
			sift_scope_write_pad(out);
		}
	sift_emit_end_section(out, dir, &nsec, s);

	s = sift_emit_begin_section(out, dir, &nsec, SEC_SCOPE_L2);
	for (uint32 i = 0; i < nrecs; i++)
		sift_emit_l2_root(out, s, &recs[i], &recs[i].root, &any_off64, NULL);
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

	if (l0_off64)
		hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64;
	if (l1_off64)
		hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64;
	if (any_off64)
		hdr.flags |= SIFT_SMETA_OFF64;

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
	sift_emit_tail_sections(out, dir, &nsec, em, &hdr, nrecs, nnodes, keydir, nkeydir, NULL);
	if (keydir != NULL)
		pfree(keydir);
	pfree(l1_hi);
	pfree(descs);
}
