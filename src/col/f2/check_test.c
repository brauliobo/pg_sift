/*
 * col/f2/check_test.c - test-only SQL functions sift_test_check_* (SIFT_TESTING builds): one byte of a relation of format major 2 damaged where no checksum covers it, or a section of its first
 * part written again with a value its checksum covers but its meaning rules out, for the tests of sift.check() (test/sql/col/f2/check_payloads.sql).
 */
#include "postgres.h"
#include "core/sift.h"

#ifdef SIFT_TESTING

#include "col/codec/codec.h"
#include "col/f2/key_sig.h"
#include "col/f2/key/marks.h"
#include "col/f2/l0/href.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/del/delvec.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/store.h"
#include "col/f2/test_int.h"
#include "col/granule/part/int.h"
#include "table/f2/blob.h"

PG_FUNCTION_INFO_V1(sift_test_check_flip);
PG_FUNCTION_INFO_V1(sift_test_check_legacy_delvec);
PG_FUNCTION_INFO_V1(sift_test_check_rewrite);

typedef struct First
{
	SiftPartitionEntry entry;
	SiftPartDesc desc;
	SiftPart   *part;
} First;

static First
first_part(Relation rel)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		int			np;
		SiftPartDesc *pd = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		if (np > 0)
			return (First) {mr.entries[i], pd[0], sift_part_open_desc(rel, &pd[0], (uint32) mr.entries[i].part_id)};
	}
	elog(ERROR, "the relation has no part");
	pg_unreachable();
}

/* Byte off of the stream of the part xored with 0x55 on its page, which keeps no checksum */
static void
flip_stream(Relation rel, const SiftPart *part, uint64 off)
{
	Buffer		buf;

	if (part->is_packed || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM))
		elog(ERROR, "the part keeps its stream in its header page: give the table more rows");
	buf = sift_blk_read(rel, sift_part_page_block(part, SIFT_PAYLOAD_PAGE(off)), BUFFER_LOCK_EXCLUSIVE);
	SiftPageGetData(BufferGetPage(buf))[SIFT_PAYLOAD_OFF(off)] ^= 0x55;
	MarkBufferDirty(buf);
	UnlockReleaseBuffer(buf);
}

/* Byte off of the chunk of column col of the first granule of the part: its encoding */
static char *
flip_chunk(Relation rel, const SiftPart *part, int col, uint32 off)
{
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule(rel, part, 0, &gd);
	const SiftChunkRef *ref = &((const SiftGranuleHeader *) rec)->chunks[col + 1];

	if (off >= ref->len)
		elog(ERROR, "the chunk holds %u bytes", ref->len);
	flip_stream(rel, part, sift_part_section(part, SEC_GRANULES)->off + gd.data_off + ref->off + off);
	return psprintf("encoding %u", (unsigned) (ref->enc & SIFT_ENC_MASK));
}

/* The first micro-slab of the relation marked as a chain of references to heap tuples */
static void
slab_heapref(Relation rel)
{
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		BlockNumber l0_head = sift_part_l0_head(rel, &mr.entries[i]);

		if (l0_head != InvalidBlockNumber)
		{
			Buffer		buf = sift_blk_read(rel, l0_head, BUFFER_LOCK_EXCLUSIVE);
			char	   *pg = BufferGetPage(buf);

			if (sift_l0_page_is_dir(pg))
				SIFT_L0_DIR(pg)->dir_flags |= SIFT_L0_DIR_HEAPREF;
			else
				SIFT_L0_SL(pg)->flags |= SIFT_L0_SLAB_HEAPREF;
			MarkBufferDirty(buf);
			UnlockReleaseBuffer(buf);
			return;
		}
	}
	elog(ERROR, "the relation has no micro-slab");
}

static const SiftPart *
first_derived_part(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftDerivedLedger ledger;

	if (!sift_am_is_derived(meta.common.am_kind))
		elog(ERROR, "the relation is not a derived index");
	sift_derived_ledger_read(rel, &meta, &ledger, false);
	for (int i = 0; i < ledger.n; i++)
		if (ledger.records[i].part.part_gen != 0)
			return sift_part_open(rel, ledger.records[i].part.header_blk, ledger.records[i].part.part_gen, sift_derived_part_id(rel));
	elog(ERROR, "the relation has no derived part");
	pg_unreachable();
}

static char *
derived_image(const SiftPart *part, Page page)
{
	char	   *data = SiftPageGetData(page);

	if (part->is_packed)
		data += ((SiftPackedPageData *) data)->slots[part->pack_slot].off;
	return data;
}

static const SiftPart *
delvec_part(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftDerivedLedger ledger;

	if (!sift_am_is_derived(meta.common.am_kind))
		elog(ERROR, "the relation is not a derived index");
	sift_derived_ledger_read(rel, &meta, &ledger, false);
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftPart *part;

		if (ledger.records[i].part.part_gen == 0)
			continue;
		part = sift_part_open(rel, ledger.records[i].part.header_blk, ledger.records[i].part.part_gen, sift_derived_part_id(rel));
		if (sift_part_section(part, SEC_DELVEC) != NULL)
			return part;
	}
	elog(ERROR, "the relation has no deletion vector");
	pg_unreachable();
}

Datum
sift_test_check_legacy_delvec(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	int			first_row = PG_GETARG_INT32(1);
	bool		keep = PG_GETARG_BOOL(2);
	const SiftPart *part = delvec_part(rel);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DELVEC);
	Buffer		buf, dbuf = InvalidBuffer;
	Page		page;
	char	   *image, *base;
	SiftSecDirEntry *entry;
	SiftDvHeaderData *hdr;
	SiftDvGranuleEntry *gran;

	if (sec->flags & SIFT_SEC_FLAG_COMPRESSED)
		elog(ERROR, "the test requires an uncompressed deletion vector");
	buf = sift_blk_read(rel, part->header_blk, BUFFER_LOCK_EXCLUSIVE);
	page = BufferGetPage(buf);
	image = derived_image(part, page);
	entry = (SiftSecDirEntry *) (image + part->hdr.secdir_off) + (sec - part->secdir);
	if (entry->flags & SIFT_SEC_FLAG_INLINE)
		base = image + entry->off;
	else if (SIFT_PAYLOAD_OFF(entry->off) + entry->len > SIFT_PAGE_PAYLOAD)
		elog(ERROR, "the deletion vector spans a page");
	else
	{
		dbuf = sift_blk_read(rel, sift_part_page_block(part, SIFT_PAYLOAD_PAGE(entry->off)), BUFFER_LOCK_EXCLUSIVE);
		base = SiftPageGetData(BufferGetPage(dbuf)) + SIFT_PAYLOAD_OFF(entry->off);
	}
	hdr = (SiftDvHeaderData *) base;
	gran = (SiftDvGranuleEntry *) (base + sift_dv_entries_off(base));
	if (hdr->ndirty_granules != 1 || (gran->kind & SIFT_DVG_KIND_MASK) != SIFT_DV_ARRAY16 || gran->ndead != 2)
		elog(ERROR, "the test requires one granule with two dead rows (granules %u kind %u ndead %u len %u stream %u)",
			 hdr->ndirty_granules, gran->kind, gran->ndead, (unsigned) entry->len, hdr->stream_len);
	if (first_row >= 0)
		memcpy(base + gran->payload_off, &(uint16) {(uint16) first_row}, sizeof(uint16));
	hdr->crc32c = sift_crc32c((char *) hdr + 12, hdr->stream_len - 12);
	if (!keep)
		entry->len = hdr->stream_len;
	entry->crc32c = sift_crc32c(hdr, entry->len);
	if (dbuf != InvalidBuffer)
	{
		sift_page_seal(BufferGetPage(dbuf));
		MarkBufferDirty(dbuf);
		UnlockReleaseBuffer(dbuf);
	}
	sift_page_seal(page);
	MarkBufferDirty(buf);
	UnlockReleaseBuffer(buf);
	relation_close(rel, NoLock);
	PG_RETURN_VOID();
}

static const SiftPart *
first_scope_part(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);

	for (int i = 0; i < n; i++)
		if ((refs[i].flags & SIFT_SCOPEREF_HELD) && refs[i].header_blk != InvalidBlockNumber)
			return sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0);
	elog(ERROR, "the relation has no scope summary");
	pg_unreachable();
}

static bool
first_wide_block_cb(const SiftGranuleView *v pg_attribute_unused(), int col pg_attribute_unused(), uint16 row pg_attribute_unused(),
					const char *bytes, uint32 len pg_attribute_unused(), void *arg)
{
	const SiftTblBlobRef *ref = (const SiftTblBlobRef *) bytes;

	if (ref != NULL && ref->nextents > 0)
	{
		*(BlockNumber *) arg = ref->ext[0].start;
		return true;
	}
	return false;
}

/* The first block of the first wide value of the first granule of the part */
static BlockNumber
first_wide_block(const SiftPart *part, Relation rel)
{
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule(rel, part, 0, &gd);
	SiftGranuleView v = sift_granule_open_part(rel, part, rec, gd.data_len, &gd);
	BlockNumber blk = InvalidBlockNumber;

	if (sift_granule_visit_wide(&v, 0, v.hdr->nchunks - 1, NULL, 0, gd.nrows, first_wide_block_cb, &blk))
		return blk;
	elog(ERROR, "the first granule holds no wide value in an extent");
	pg_unreachable();
}

/*
 * One byte xored where no checksum covers it, by target: 0, of the chunk of column col of the first granule of the first part, off bytes in; 1, the same of the first part of the first
 * projection; 2, byte off of the summary of the first scope (its section keeps a checksum and its sub-chunks theirs); 3, byte off of the payload of the first page of the first wide value;
 * 4, the first micro-slab marked as references to heap tuples
 */
Datum
sift_test_check_flip(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	const int	target = PG_GETARG_INT32(1),
				col = PG_GETARG_INT32(2),
				off = PG_GETARG_INT32(3);
	char	   *what = "ok";
	Buffer		buf;

	switch (target)
	{
		case 0:
			what = flip_chunk(rel, first_part(rel).part, col, off);
			break;
		case 1:
			what = flip_chunk(rel, first_derived_part(rel), col, off);
			break;
		case 2:
			{
				const SiftPart *part = first_scope_part(rel);

				const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);

				if (sec == NULL)
					sec = sift_part_section(part, SEC_SCOPE_ROOT);
				flip_stream(rel, part, sec->off + off);
			}
			break;
		case 3:
			buf = sift_blk_read(rel, first_wide_block(first_part(rel).part, rel), BUFFER_LOCK_EXCLUSIVE);
			SiftPageGetData(BufferGetPage(buf))[off] ^= 0x55;
			MarkBufferDirty(buf);
			UnlockReleaseBuffer(buf);
			break;
		case 4:
			slab_heapref(rel);
			break;
		default:
			elog(ERROR, "no such target");
	}
	relation_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(what));
}

/* ---- a section written again with its checksum ---- */

typedef struct Rewrite
{
	Relation	rel;
	const SiftPart *part;
	int			col;
	StringInfoData sec;
	char	   *what;
} Rewrite;

static void
zones_nnull(Rewrite *w)
{
	SiftZone   *z = (SiftZone *) w->sec.data + (Size) w->col * w->part->hdr.ngranules;

	z->nnull++;
	w->what = psprintf("nnull %u", z->nnull);
}

/* The cells of granule 0 of each cube, call fn on each until it says it is done */
static void
preagg_cells(Rewrite *w, bool (*fn) (Rewrite *w, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp))
{
	const SiftPreaggSecHdr *h = (const SiftPreaggSecHdr *) w->sec.data;
	const SiftPreaggCubeDesc *cds = (const SiftPreaggCubeDesc *) (w->sec.data + h->cubes_off);
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES] = {{{0}}};
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}};
	SiftPartBuf dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	bool		done = false;
	uint64		nlen = 0;
	void	   *repacked;

	if (h->dist_off != 0 && (uint64) w->sec.len > h->dist_off)
		sift_part_buf_append(&dist, w->sec.data + h->dist_off, (uint64) w->sec.len - h->dist_off);
	for (int k = 0; k < h->ncubes; k++)
	{
		const uint32 *pf = (const uint32 *) (w->sec.data + cds[k].gran_dir_off);
		const uint32 csize = sift_pag_cell_size(&cds[k]);

		first[k] = palloc0_array(uint32, (Size) h->ngranules + 1);
		if (cds[k].nsketches != 0)
			memcpy(sketches[k], w->sec.data + cds[k].cells_off - cds[k].nsketches * sizeof(SiftPreaggSketchSpec),
				   cds[k].nsketches * sizeof(SiftPreaggSketchSpec));
		for (uint32 g = 0; g < h->ngranules; g++)
		{
			uint32		nc = 0;

			first[k][g] = (uint32) (cells[k].len / csize);
			if (pf[g] < pf[g + 1] &&
				!sift_preagg_gran_unpack_into(&cds[k], w->sec.data + cds[k].cells_off + pf[g], pf[g + 1] - pf[g], &cells[k], &nc))
				elog(ERROR, "failed to unpack compact preagg granule");
		}
		first[k][h->ngranules] = (uint32) (cells[k].len / csize);
	}
	for (int k = 0; k < h->ncubes && !done; k++)
	{
		const uint32 csize = sift_pag_cell_size(&cds[k]);

		for (uint32 i = first[k][0]; i < first[k][1]; i++)
			if (fn(w, h, &cds[k], (SiftPreaggGroupHdr *) (cells[k].data + (uint64) i * csize)))
			{
				done = true;
				break;
			}
	}
	if (!done)
		elog(ERROR, "no cell of the pre-aggregates is of the kind the test needs");
	if (h->dist_off != 0 && (uint64) w->sec.len > h->dist_off)
	{
		dist.len = 0;
		sift_part_buf_append(&dist, w->sec.data + h->dist_off, (uint64) w->sec.len - h->dist_off);
	}
	repacked = sift_preagg_v2_assemble(h->ncubes, cds, sketches, h->ngranules, h->flags, first, cells, &dist, &nlen);
	w->sec.data = repacked;
	w->sec.len = (int) nlen;
	w->sec.maxlen = (int) nlen;
}

static bool
dict_key_past(Rewrite *w, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && !(grp->dim_null_mask & (1 << d)))
		{
			grp->keys[d] = 1000000;
			w->what = "code 1000000";
			return true;
		}
	return false;
}

static bool
dist_set_broken(Rewrite *w, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp)
{
	for (uint32 d = 0; d < sift_pag_cell_ndist(cd); d++)
	{
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) d);
		uint8	   *set = (uint8 *) w->sec.data + h->dist_off + ref->off;

		switch (ref->mode)
		{
			case SIFT_PDIST_INLINE_U32:
				ref->off = 0xFFFFFFFFu;
				w->what = "a code past the dictionary";
				return true;
			case SIFT_PDIST_INLINE_I64:
				ref->count = 0;
				w->what = "an inline integer with zero multiplicity";
				return true;
			case SIFT_PDIST_I64_DELTA_C:
			case SIFT_PDIST_I64_COUNTED:
				ref->count++;
				w->what = "a count past the values";
				return true;
			case SIFT_PDIST_U32_LIST:
				memset(set, 0xFF, sizeof(uint32));
				w->what = "a code past the dictionary";
				return true;
			case SIFT_PDIST_I64_LIST:
				ref->count++;
				w->what = "a count past the values";
				return true;
			case SIFT_PDIST_DICT_BM:
				ref->len++;
				w->what = "a bitmap a byte long";
				return true;
		}
	}
	return false;
}

/* A bitmap of codes whose last byte is zero cut by that byte, as hybrid compaction writes one of a dictionary that grew past the codes of its granule */
static bool
dist_bitmap_trimmed(Rewrite *w, const SiftPreaggSecHdr *h, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp)
{
	for (uint32 d = 0; d < sift_pag_cell_ndist(cd); d++)
	{
		SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) d);

		if (ref->mode == SIFT_PDIST_DICT_BM && ref->len > 1 && ((uint8 *) w->sec.data)[h->dist_off + ref->off + ref->len - 1] == 0)
		{
			ref->len--;
			w->what = "a bitmap without its trailing zero byte";
			return true;
		}
	}
	return false;
}

static void
preagg_dist_trimmed(Rewrite *w)
{
	preagg_cells(w, dist_bitmap_trimmed);
}

static void
repack_legacy_dist_ref(SiftPreaggDistRef *ref, const char *sec, uint64 dist_off, SiftPartBuf *ldist)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

	if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW)
		return;
	if (mode == SIFT_PDIST_INLINE_I64)
	{
		int64		v = (int32) ref->off;
		uint8		m = ref->count;

		ref->off = (uint32) ldist->len;
		sift_part_buf_append(ldist, &v, sizeof(v));
		sift_part_buf_append(ldist, &m, 1);
		ref->len = sizeof(v) + 1;
		ref->mode = SIFT_PDIST_I64_LIST;
		ref->count = 1;
		return;
	}
	if (mode == SIFT_PDIST_INLINE_U32)
	{
		uint32		code = ref->off;

		ref->off = (uint32) ldist->len;
		sift_part_buf_append(ldist, &code, sizeof(code));
		ref->len = sizeof(code);
		ref->mode = SIFT_PDIST_U32_LIST;
		ref->count = 0;
		return;
	}
	if (mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED)
	{
		int64	   *vals = palloc_array(int64, SIFT_PAG_DIST_PACKED_MAX);
		uint32	   *mult = palloc_array(uint32, SIFT_PAG_DIST_PACKED_MAX);
		uint32		n = sift_preagg_distinct_unpack(ref, (const uint8 *) sec + dist_off + ref->off, vals, mult, SIFT_PAG_DIST_PACKED_MAX);
		uint32		nmult = (n + 3) / 4;
		uint8	   *mbuf = palloc0(nmult);

		if (n == UINT32_MAX || n > SIFT_PAG_DIST_PACKED_MAX)
			elog(ERROR, "failed to unpack compact distinct set");
		for (uint32 i = 0; i < n; i++)
			mbuf[i >> 2] |= (uint8) (Min(mult[i], 3) << ((i & 3) * 2));
		ref->off = (uint32) ldist->len;
		if (n <= SIFT_PAG_DIST_LIST_MAX)
		{
			sift_part_buf_append(ldist, vals, (uint64) n * sizeof(int64));
			sift_part_buf_append(ldist, mbuf, nmult);
			ref->len = (uint16) (ldist->len - ref->off);
			ref->mode = SIFT_PDIST_I64_LIST;
			ref->count = (uint8) n;
		}
		else
		{
			uint16		n16 = (uint16) n;

			sift_part_buf_append(ldist, &n16, sizeof(n16));
			sift_part_buf_append(ldist, &vals[0], sizeof(int64));
			for (uint32 i = 1; i < n; i++)
			{
				uint8		buf[10];
				uint8	   *end = sift_put_varint(buf, (uint64) vals[i] - (uint64) vals[i - 1]);

				sift_part_buf_append(ldist, buf, (uint64) (end - buf));
			}
			sift_part_buf_append(ldist, mbuf, nmult);
			ref->len = (uint16) (ldist->len - ref->off);
			ref->mode = SIFT_PDIST_I64_DELTA;
			ref->count = 0;
		}
		pfree(mbuf);
		pfree(vals);
		pfree(mult);
		return;
	}
	if (ref->len > 0)
	{
		uint32		old_off = ref->off;

		ref->off = (uint32) ldist->len;
		sift_part_buf_append(ldist, sec + dist_off + old_off, ref->len);
	}
}

static char *
preagg_repack_legacy(const char *sec, uint64 len, uint64 *out_len, uint16 *old_ver, uint16 *new_ver)
{
	SiftPreaggSecHdr hdr;
	SiftPreaggCubeDescV2 v2cd[SIFT_PREAGG_MAX_CUBES];
	const SiftPreaggCubeDesc *cd;
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}};
	uint32	   *cdir[SIFT_PREAGG_MAX_CUBES] = {0};
	SiftPartBuf ldist = {0};
	SiftPartBuf out = {0};
	uint64		at;

	if (len < sizeof(hdr))
		elog(ERROR, "preagg section shorter than header");
	memcpy(&hdr, sec, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC || sift_preagg_version_is_legacy(hdr.version) || !sift_preagg_version_ok(hdr.version))
		elog(ERROR, "expected compact PAG2 section (v5..v7), got version %u", hdr.version);
	*old_ver = hdr.version;
	*new_ver = hdr.version - 3;
	cd = (const SiftPreaggCubeDesc *) (sec + hdr.cubes_off);
	at = sizeof(hdr) + (uint64) hdr.ncubes * sizeof(SiftPreaggCubeDescV2);
	for (int k = 0; k < hdr.ncubes; k++)
	{
		const uint32 *pf = (const uint32 *) (sec + cd[k].gran_dir_off);
		const uint32 csize = sift_pag_cell_size(&cd[k]);
		const uint32 wsize = sift_pag_wire_cell_size(&cd[k], *new_ver);
		const uint32 nd = sift_pag_cell_ndist(&cd[k]);
		uint32		ncells;

		if (cd[k].ndims > SIFT_PREAGG_V2_MAX_DIMS || cd[k].nmeasures > SIFT_PREAGG_V2_MAX_MEAS ||
			cd[k].ndistinct > SIFT_PREAGG_V2_MAX_DIST || cd[k].nsketches > SIFT_PREAGG_V2_MAX_SKETCHES)
			elog(ERROR, "cube %d exceeds legacy PAG2 v2..v4 limits", k);
		cdir[k] = palloc0_array(uint32, (Size) hdr.ngranules + 1);
		for (uint32 g = 0; g < hdr.ngranules; g++)
		{
			uint32		gc = 0;

			cdir[k][g] = (uint32) (cells[k].len / csize);
			if (pf[g] < pf[g + 1] &&
				!sift_preagg_gran_unpack_into(&cd[k], sec + cd[k].cells_off + pf[g], pf[g + 1] - pf[g], &cells[k], &gc))
				elog(ERROR, "failed to unpack compact preagg cube %d granule %u", k, g);
		}
		ncells = (uint32) (cells[k].len / csize);
		cdir[k][hdr.ngranules] = ncells;
		for (uint32 i = 0; i < ncells; i++)
		{
			SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (cells[k].data + (uint64) i * csize);

			if (!sift_preagg_copy_sketches(&cd[k], grp, sec, len, &ldist))
				elog(ERROR, "failed to copy sketch for legacy downgrade");
			for (uint32 d = 0; d < nd; d++)
				repack_legacy_dist_ref((SiftPreaggDistRef *) sift_pag_dist(&cd[k], grp, (int) d), sec, hdr.dist_off, &ldist);
		}
		memset(&v2cd[k], 0, sizeof(v2cd[k]));
		v2cd[k].ndims = cd[k].ndims;
		v2cd[k].nmeasures = cd[k].nmeasures;
		v2cd[k].ndistinct = cd[k].ndistinct;
		v2cd[k].flags = cd[k].flags;
		v2cd[k].gran_dir_off = (uint32) at;
		at += MAXALIGN(((uint64) hdr.ngranules + 1) * sizeof(uint32));
		at += cd[k].nsketches * sizeof(SiftPreaggSketchSpec);
		v2cd[k].cells_off = at;
		at += (uint64) ncells * wsize;
		memcpy(v2cd[k].dim_leaf, cd[k].dim_leaf, sizeof(v2cd[k].dim_leaf));
		memcpy(v2cd[k].dim_kind, cd[k].dim_kind, sizeof(v2cd[k].dim_kind));
		memcpy(v2cd[k].meas_kind, cd[k].meas_kind, sizeof(v2cd[k].meas_kind));
		memcpy(v2cd[k].meas_leaf, cd[k].meas_leaf, sizeof(v2cd[k].meas_leaf));
		memcpy(v2cd[k].dist_leaf, cd[k].dist_leaf, sizeof(v2cd[k].dist_leaf));
		v2cd[k].max_groups_per_gran = cd[k].max_groups_per_gran;
		v2cd[k].bin_meas = cd[k].bin_meas;
		v2cd[k].nsketches = cd[k].nsketches;
		v2cd[k].enum_leaf = cd[k].enum_leaf;
		v2cd[k].bin_cut[0] = cd[k].bin_cut[0];
		v2cd[k].bin_cut[1] = cd[k].bin_cut[1];
	}
	hdr.version = *new_ver;
	hdr.flags &= ~SIFT_PAG_HAS_DIM_NULLS;
	hdr.cubes_off = sizeof(hdr);
	hdr.dist_off = ldist.len > 0 ? at : 0;
	sift_part_buf_reserve(&out, at + ldist.len);
	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	sift_part_buf_append(&out, v2cd, (uint64) hdr.ncubes * sizeof(SiftPreaggCubeDescV2));
	for (int k = 0; k < hdr.ncubes; k++)
	{
		const uint32 ncells = cdir[k][hdr.ngranules];
		const uint32 csize = sift_pag_cell_size(&cd[k]);
		const uint32 tail = csize - (uint32) sizeof(SiftPreaggGroupHdr);

		sift_part_buf_append(&out, cdir[k], ((uint64) hdr.ngranules + 1) * sizeof(uint32));
		sift_part_buf_pad8(&out);
		if (cd[k].nsketches != 0)
			sift_part_buf_append(&out, sec + cd[k].cells_off - cd[k].nsketches * sizeof(SiftPreaggSketchSpec),
								 cd[k].nsketches * sizeof(SiftPreaggSketchSpec));
		for (uint32 i = 0; i < ncells; i++)
		{
			const SiftPreaggGroupHdr *gh = (const SiftPreaggGroupHdr *) (cells[k].data + (uint64) i * csize);
			SiftPreaggGroupHdrV2 gh2 = {0};

			gh2.row_count = gh->row_count;
			gh2.dim_null_mask = (uint8) gh->dim_null_mask;
			gh2.flags = gh->flags;
			memcpy(gh2.keys, gh->keys, sizeof(gh2.keys));
			sift_part_buf_append(&out, &gh2, sizeof(gh2));
			if (tail > 0)
				sift_part_buf_append(&out, (const char *) gh + sizeof(SiftPreaggGroupHdr), tail);
		}
		sift_part_buf_free(&cells[k]);
		pfree(cdir[k]);
	}
	if (ldist.len > 0)
		sift_part_buf_append(&out, ldist.data, ldist.len);
	sift_part_buf_free(&ldist);
	*out_len = out.len;
	return out.data;
}

static void
preagg_downgrade_v2(Rewrite *w)
{
	uint64		nlen = 0;
	uint16		old_ver = 0, new_ver = 0;
	char	   *repacked = preagg_repack_legacy(w->sec.data, (uint64) w->sec.len, &nlen, &old_ver, &new_ver);

	w->sec.data = repacked;
	w->sec.len = (int) nlen;
	w->sec.maxlen = (int) nlen;
	w->what = psprintf("v%u->v%u", old_ver, new_ver);
}

static char *
preagg_wire_op(Relation rel, bool inspect_only)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);

	if (meta.common.am_kind == SIFT_AM_PREAGG)
	{
		SiftDerivedLedger ledger = {0}, next = {0};
		SiftUncommittedGuard guard = {0};
		uint16		old_ver = 0, new_ver = 0;
		int			rewritten = 0;

		sift_derived_ledger_read(rel, &meta, &ledger, false);
		if (inspect_only)
		{
			for (int i = 0; i < ledger.n; i++)
			{
				SiftDerivedRecord rec;
				SiftPart   *part;
				uint64		slen = 0;
				char	   *sec;

				sift_derived_get(&ledger, i, &rec);
				if (rec.link.derived_gen == 0)
					continue;
				part = sift_part_open_desc(rel, &rec.part, sift_derived_part_id(rel));
				sec = sift_part_read_section(rel, part, SEC_PREAGG, &slen);
				if (sec != NULL && slen >= sizeof(SiftPreaggSecHdr))
					return psprintf("v%u", ((const SiftPreaggSecHdr *) sec)->version);
			}
			elog(ERROR, "derived preagg index has no SEC_PREAGG part");
		}
		next = ledger;
		next.records = palloc(Max(ledger.n, 1) * sizeof(SiftDerivedRecord));
		next.header.total_derived_bytes = 0;
		next.total_slack_bytes = 0;
		for (int i = 0; i < ledger.n; i++)
		{
			SiftDerivedRecord rec;
			SiftPart   *part;
			SiftSecInput *secs;
			SiftPartIn	in;
			bool		changed = false;

			sift_derived_get(&ledger, i, &rec);
			if (rec.link.derived_gen == 0)
			{
				next.records[i] = rec;
				continue;
			}
			part = sift_part_open_desc(rel, &rec.part, sift_derived_part_id(rel));
			secs = palloc0(Max(part->hdr.nsec, 1) * sizeof(SiftSecInput));
			for (int s = 0; s < part->hdr.nsec; s++)
			{
				uint64		len;
				char	   *data = sift_part_read_section(rel, part, part->secdir[s].tag, &len);

				if (part->secdir[s].tag == SEC_PREAGG)
				{
					data = preagg_repack_legacy(data, len, &len, &old_ver, &new_ver);
					changed = true;
				}
				secs[s] = (SiftSecInput) {.tag = part->secdir[s].tag,.flags = part->secdir[s].flags & (SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC),.data = data,.len = len};
			}
			if (changed)
			{
				in = (SiftPartIn) {.part_id = sift_derived_part_id(rel),.part_gen = sift_manifest_new_gen(rel, 1),.level = rec.part.level,.ncols = part->hdr.ncols,
					.flags = part->hdr.flags & ~SIFT_PART_FLAG_INLINE_STREAM,.nrows = part->hdr.nrows,.ngranules = part->hdr.ngranules,.granule_rows = part->hdr.granule_rows,
					.min_xid = rec.part.min_xid,.max_xid = rec.part.max_xid,.sections = secs,.nsections = part->hdr.nsec};
				rec.part = sift_part_write(rel, &in);
				rec.link.derived_gen = rec.part.part_gen;
				sift_uncommitted_guard_track_part(&guard, &rec.part, sift_derived_part_id(rel));
				rewritten++;
			}
			next.header.total_derived_bytes += rec.part.nbytes;
			if (rec.part.nbytes > 0)
				next.total_slack_bytes += (uint64) (SIFT_PAYLOAD_PAGES(rec.part.nbytes) * BLCKSZ - rec.part.nbytes);
			next.records[i] = rec;
		}
		if (rewritten == 0)
			elog(ERROR, "derived preagg index has no SEC_PREAGG part");
		sift_derived_ledger_write(rel, &next, &ledger, &guard);
		return psprintf("v%u->v%u", old_ver, new_ver);
	}
	if (inspect_only)
	{
		First		f = first_part(rel);
		uint64		slen = 0;
		char	   *sec = sift_part_read_section(rel, f.part, SEC_PREAGG, &slen);

		if (sec == NULL || slen < sizeof(SiftPreaggSecHdr))
			elog(ERROR, "the first part has no SEC_PREAGG section");
		return psprintf("v%u", ((const SiftPreaggSecHdr *) sec)->version);
	}
	return NULL;
}

static void
preagg_dict_key(Rewrite *w)
{
	preagg_cells(w, dict_key_past);
}

static void
preagg_dist_set(Rewrite *w)
{
	preagg_cells(w, dist_set_broken);
}

/* The strings of the first dictionary of strings of the part with its first two swapped, as one list of the codec */
/* The first column of the part that has a dictionary of strings */
static int
first_str_dict(const uint8 *sec)
{
	const uint32 *hdr = (const uint32 *) sec;

	for (uint32 i = 0; i < hdr[0]; i++)
	{
		SiftDictsEntry e;

		memcpy(&e, sec + 8 + (uint64) i * sizeof(e), sizeof(e));
		if (SIFT_DICT_ENTRY_KIND(e.nchunks) == SIFT_DICT_KIND_STR)
			return e.col;
	}
	elog(ERROR, "the part has no dictionary of strings");
	pg_unreachable();
}

static void
dicts_unsorted(Rewrite *w)
{
	const SiftPartDict *d = sift_part_dict_load(w->rel, w->part, w->col = first_str_dict((const uint8 *) w->sec.data), SIFT_DICT_KIND_STR);
	const uint32 *hdr = (const uint32 *) w->sec.data;
	SiftDictsEntry *ents = palloc(hdr[0] * sizeof(SiftDictsEntry));
	StringInfoData out,
				bytes,
				blob;
	uint32	   *off;
	SiftCcPolicy pol = {0};

	if (d == NULL || d->n < 2)
		elog(ERROR, "column %d has no dictionary of two strings", w->col);
	off = palloc((d->n + 1) * sizeof(uint32));
	initStringInfo(&bytes);
	initStringInfo(&blob);
	off[0] = 0;
	for (uint32 i = 0; i < d->n; i++)
	{
		uint32		k = i < 2 ? 1 - i : i;

		appendBinaryStringInfo(&bytes, d->bytes + d->off[k], d->off[k + 1] - d->off[k]);
		off[i + 1] = bytes.len;
	}
	sift_cc_encode_strs(&blob, off, bytes.data, d->n, &pol, NULL);
	memcpy(ents, w->sec.data + 8, hdr[0] * sizeof(SiftDictsEntry));
	initStringInfo(&out);
	appendBinaryStringInfo(&out, w->sec.data, 8 + hdr[0] * sizeof(SiftDictsEntry));
	for (uint32 i = 0; i < hdr[0]; i++)
	{
		uint64		at = out.len;

		if (ents[i].col == w->col && SIFT_DICT_ENTRY_KIND(ents[i].nchunks) == SIFT_DICT_KIND_STR)
		{
			uint32		ch[2] = {blob.len, d->n};

			appendBinaryStringInfo(&out, (char *) ch, sizeof(ch));
			appendBinaryStringInfo(&out, blob.data, blob.len);
			ents[i].nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 1);
		}
		else
			appendBinaryStringInfo(&out, w->sec.data + ents[i].off, ents[i].len);
		while (out.len % 8 != 0)
			appendStringInfoChar(&out, '\0');
		ents[i].off = at;
		ents[i].len = out.len - at;
	}
	memcpy(out.data + 8, ents, hdr[0] * sizeof(SiftDictsEntry));
	w->sec = out;
	w->what = "two strings swapped";
}

static void
marks_low(Rewrite *w)
{
	const SiftKeyMarksHdr *h = (const SiftKeyMarksHdr *) w->sec.data;

	memset(w->sec.data + sizeof(*h), 0, h->key_bytes);
	w->what = "the first mark zeroed";
}

static void
tid_offset_short(Rewrite *w)
{
	((uint32 *) w->sec.data)[0] -= 8;
	w->what = "the end of the addresses 8 bytes early";
}

/* The chunk of column col of the first granule read as a list of strings, and the checksum of the granule header sealed again over that encoding */
static uint16
str_list_enc(uint16 was)
{
	return (was & ~SIFT_ENC_MASK) | SIFT_CENC_STR_BLOCK;
}

static void
granule_enc_str(Rewrite *w)
{
	SiftGranuleDesc gd;
	SiftChunkRef *ref;

	(void) sift_part_read_granule(w->rel, w->part, 0, &gd);
	ref = &((SiftGranuleHeader *) (w->sec.data + gd.data_off))->chunks[w->col + 1];
	w->what = psprintf("encoding %u to %u", (unsigned) (ref->enc & SIFT_ENC_MASK), (unsigned) SIFT_CENC_STR_BLOCK);
	ref->enc = str_list_enc(ref->enc);
}

static void
granule_dir_sealed(Rewrite *w)
{
	SiftGranuleDesc gd;
	char	   *rec = sift_part_read_granule(w->rel, w->part, 0, &gd);
	SiftGranuleHeader *h = (SiftGranuleHeader *) rec;

	h->chunks[w->col + 1].enc = str_list_enc(h->chunks[w->col + 1].enc);
	((SiftGranuleDesc *) w->sec.data)[0].crc32c = sift_crc32c(rec, offsetof(SiftGranuleHeader, chunks) + h->nchunks * sizeof(SiftChunkRef));
}

static const struct
{
	uint16		tag;
	void		(*fn) (Rewrite *w);
	uint16		tag2;
	void		(*fn2) (Rewrite *w);
}			rewrites[] = {
	{SEC_ZONES, zones_nnull},
	{SEC_PREAGG, preagg_dict_key},
	{SEC_PREAGG, preagg_dist_set},
	{SEC_DICTS, dicts_unsorted},
	{SEC_KEY_MARKS, marks_low},
	{SEC_TID_OFFSETS, tid_offset_short},
	{SEC_PREAGG, preagg_dist_trimmed},
	{SEC_GRANULES, granule_enc_str, SEC_GRANULE_DIR, granule_dir_sealed},
	{SEC_PREAGG, preagg_downgrade_v2},
};

/* The first part written again, its section changed by the rewrite: the new part takes the place of the old one in the manifest */
static char *
rewrite_part(Relation rel, int mode, int col)
{
	First		f = first_part(rel);
	const SiftPart *part = f.part;
	SiftSecInput *secs = palloc0(Max(part->hdr.nsec, 1) * sizeof(SiftSecInput));
	Rewrite		w = {.rel = rel,.part = part,.col = col};
	SiftPartIn	in = {.part_id = (uint32) f.entry.part_id,.part_gen = sift_manifest_new_gen(rel, 1),.level = f.desc.level,.ncols = part->hdr.ncols,
	.flags = part->hdr.flags & ~SIFT_PART_FLAG_INLINE_STREAM,.nrows = part->hdr.nrows,.ngranules = part->hdr.ngranules,.granule_rows = part->hdr.granule_rows,
	.min_xid = f.desc.min_xid,.max_xid = f.desc.max_xid,.sections = secs,.nsections = part->hdr.nsec};
	SiftPartDesc d = f.desc,
				nd;
	SiftExtent *old;
	int			nold;
	SiftManifestEdit e = {.part_id = f.entry.part_id,.key_lo = f.entry.key_lo,.drop_gens = &f.desc.part_gen,.ndrop = 1,.add_parts = &d,.nadd = 1,
	.key_sig = rel->rd_rel->relkind == RELKIND_INDEX ? 0 : sift_f2_spec_key_sig(&sift_f2_store_open(rel)->spec)};

	if (part->is_packed)
		elog(ERROR, "the part is packed: give the table more rows");
	for (int i = 0; i < part->hdr.nsec; i++)
	{
		uint64		len;
		char	   *data = sift_part_read_section(rel, part, part->secdir[i].tag, &len);

		if (part->secdir[i].tag == rewrites[mode].tag || (rewrites[mode].fn2 != NULL && part->secdir[i].tag == rewrites[mode].tag2))
		{
			w.sec = (StringInfoData) {.data = data,.len = (int) len,.maxlen = (int) len};
			(part->secdir[i].tag == rewrites[mode].tag ? rewrites[mode].fn : rewrites[mode].fn2) (&w);
			data = w.sec.data;
			len = w.sec.len;
		}
		secs[i] = (SiftSecInput) {.tag = part->secdir[i].tag,.flags = part->secdir[i].flags & (SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC),.data = data,.len = len};
	}
	if (w.what == NULL)
		elog(ERROR, "the part has no section 0x%04x", rewrites[mode].tag);
	old = sift_part_blocks(part, &nold);
	nd = sift_part_write(rel, &in);
	d.part_gen = nd.part_gen;
	d.header_blk = nd.header_blk;
	d.nbytes = nd.nbytes;
	d.flags = nd.flags;
	d.ext_flags = nd.ext_flags;
	e.release = old;
	e.nrelease = nold;
	sift_manifest_commit(rel, &e);
	return w.what;
}

/* The first part written again with one section changed (rewrites[mode]), on column col where the change is of one */
Datum
sift_test_check_rewrite(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), RowExclusiveLock);
	const int	mode = PG_GETARG_INT32(1);
	char	   *what;

	if (mode < 0 || mode >= lengthof(rewrites))
		elog(ERROR, "no such rewrite");
	if (mode == 8 && (PG_GETARG_INT32(2) != 0 || sift_col_meta_read(rel).common.am_kind == SIFT_AM_PREAGG))
		what = preagg_wire_op(rel, PG_GETARG_INT32(2) != 0);
	else
		what = rewrite_part(rel, mode, PG_GETARG_INT32(2));
	relation_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(what));
}

#endif							/* SIFT_TESTING */
