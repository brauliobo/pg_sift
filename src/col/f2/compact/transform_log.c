/* check-memory: allow-allocs transformation log buffers are bounded by compaction batch and directory size */
/*
 * col/f2/compact/transform_log.c - Format 2.3 unified durable transformation log.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/f2/extent.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/u64set.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"

bool
sift_transform_find_lineage_ref(Relation rel, const SiftColMetaPageData *meta, SiftManifestScopeRef *out)
{
	int			n = 0;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, meta, &n);
	bool		found = n > 0 && refs[n - 1].scope_ord == SIFT_SCOPE_LINEAGE_ORD &&
		(refs[n - 1].flags & SIFT_SCOPEREF_LINEAGE) && BlockNumberIsValid(refs[n - 1].header_blk);

	if (found)
		*out = refs[n - 1];
	if (refs != NULL)
		pfree(refs);
	return found;
}

bool
sift_transform_has_preagg(Relation rel)
{
	if (rel->rd_index != NULL)
		return sift_derived_has_preagg(rel);
	{
		const Oid	am = sift_catalog()->preagg_am;
		List	   *indexes = RelationGetIndexList(rel);
		bool		found = false;

		foreach_oid(oid, indexes)
			if (sift_relid_relam(oid) == am)
			{
				found = true;
				break;
			}
		list_free(indexes);
		return found;
	}
}

bool
sift_transform_needed(Relation rel)
{
	return sift_transform_has_preagg(rel) || sift_f2s_bridge_needed(rel);
}

static bool
parse_root_bytes(Relation rel, uint64 gen, void *raw, uint64 len, SiftTransformRootView *out)
{
	const char *p = (const char *) raw;
	uint64		need;

	memset(out, 0, sizeof(*out));
	if (len < sizeof(SiftTransformRoot))
		return false;
	memcpy(&out->root, p, sizeof(out->root));
	if (out->root.magic != SIFT_TRANSFORM_ROOT_MAGIC)
		return false;
	if (out->root.version != SIFT_TRANSFORM_VERSION)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root has unsupported version %u.", out->root.version);
	if (len < sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr))
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root is truncated.");
	memcpy(&out->dir_hdr, p + sizeof(SiftTransformRoot), sizeof(out->dir_hdr));
	need = sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr) +
		(uint64) out->dir_hdr.ndir * sizeof(SiftTransformDirEntry) +
		(uint64) out->dir_hdr.nout_idx * sizeof(SiftTransformOutEntry);
	if (need != len)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation log root has invalid length.");
	p += sizeof(SiftTransformRoot) + sizeof(SiftTransformDirHdr);
	out->dir = out->dir_hdr.ndir > 0 ? (const SiftTransformDirEntry *) p : NULL;
	p += (uint64) out->dir_hdr.ndir * sizeof(SiftTransformDirEntry);
	out->out_idx = out->dir_hdr.nout_idx > 0 ? (const SiftTransformOutEntry *) p : NULL;
	out->backing = raw;
	return true;
}

bool
sift_transform_read_root(Relation rel, SiftTransformRootView *out)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef ref;
	SiftPart   *part;
	uint64		len = 0;
	void	   *raw;

	memset(out, 0, sizeof(*out));
	if (!sift_transform_find_lineage_ref(rel, &meta, &ref))
		return false;
	part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
	raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL)
		return false;
	if (!parse_root_bytes(rel, ref.meta_gen, raw, len, out))
	{
		pfree(raw);
		return false;
	}
	return true;
}

void
sift_transform_root_free(SiftTransformRootView *v)
{
	if (v == NULL)
		return;
	if (v->backing != NULL)
		pfree(v->backing);
	memset(v, 0, sizeof(*v));
}

static bool
parse_event_bytes(Relation rel, uint64 gen, void *raw, uint64 len, SiftTransformEventView *out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, parse_event_bytes_visits, count));
	const char *p = (const char *) raw;
	uint64		need;
	uint32		crc;

	if (len < sizeof(SiftTransformEvent))
		SIFT_SEG_CORRUPT(rel, gen, "The transformation event section is truncated.");
	memcpy(&out->hdr, p, sizeof(out->hdr));
	if (out->hdr.magic != SIFT_TRANSFORM_EVENT_MAGIC || out->hdr.version != SIFT_TRANSFORM_VERSION)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation event header is invalid.");
	if (out->hdr.bytes != len)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation event byte length does not match.");
	crc = sift_crc32c(p + offsetof(SiftTransformEvent, seq), len - offsetof(SiftTransformEvent, seq));
	if (crc != out->hdr.crc32c)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation event checksum does not match.");
	const uint64 sz[] = {
		(uint64) out->hdr.nsrc * sizeof(SiftTransformPart),
		(uint64) out->hdr.nout * sizeof(SiftTransformPart),
		(uint64) out->hdr.nruns * sizeof(SiftTransformRun),
		(uint64) out->hdr.nstates * sizeof(SiftTransformState),
		(uint64) out->hdr.ndicts * sizeof(SiftTransformDict),
		(uint64) out->hdr.ncodes * sizeof(uint32)
	};
	need = sizeof(SiftTransformEvent) + sz[0] + sz[1] + sz[2] + sz[3] + sz[4] + sz[5];
	if (need != len)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation event payload size does not match counts.");
	p += sizeof(SiftTransformEvent);
	out->srcs = sz[0] ? (const SiftTransformPart *) p : NULL; p += sz[0];
	out->outs = sz[1] ? (const SiftTransformPart *) p : NULL; p += sz[1];
	out->runs = sz[2] ? (const SiftTransformRun *) p : NULL; p += sz[2];
	out->states = sz[3] ? (const SiftTransformState *) p : NULL; p += sz[3];
	out->dicts = sz[4] ? (const SiftTransformDict *) p : NULL; p += sz[4];
	out->codes = sz[5] ? (const uint32 *) p : NULL;
	for (uint32 i = 0; i < out->hdr.ndicts; i++)
		if ((uint64) out->dicts[i].code_off + out->dicts[i].ncodes > out->hdr.ncodes)
			SIFT_SEG_CORRUPT(rel, gen, "The transformation event dictionary remap is out of range.");
	out->backing = raw;
	return true;
}

static void
parse_corr_bytes(Relation rel, uint64 gen, void *raw, uint64 len, SiftTransformEventView *out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, parse_corr_bytes_visits, count));
	SiftTransformCorrHdr ch;
	uint64		need;
	const char *p = (const char *) raw;

	if (len < sizeof(ch))
		SIFT_SEG_CORRUPT(rel, gen, "The transformation corrections section is truncated.");
	memcpy(&ch, p, sizeof(ch));
	if (ch.magic != SIFT_TRANSFORM_CORR_MAGIC || ch.version != SIFT_TRANSFORM_VERSION)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation corrections header is invalid.");
	need = sizeof(ch) + (uint64) ch.ncorrections * sizeof(SiftTransformCorrection) + ch.payload_bytes;
	if (need != len || ch.ncorrections != out->hdr.ncorrections)
		SIFT_SEG_CORRUPT(rel, gen, "The transformation corrections section length is invalid.");
	p += sizeof(ch);
	out->corrs = ch.ncorrections > 0 ? (const SiftTransformCorrection *) p : NULL;
	p += (uint64) ch.ncorrections * sizeof(SiftTransformCorrection);
	out->corr_payload = ch.payload_bytes > 0 ? (const uint8 *) p : NULL;
	out->corr_payload_bytes = ch.payload_bytes;
	for (uint32 i = 0; i < ch.ncorrections; i++)
		if ((uint64) out->corrs[i].payload_off + out->corrs[i].payload_len > ch.payload_bytes)
			SIFT_SEG_CORRUPT(rel, gen, "The transformation correction payload is out of range.");
	out->corr_backing = raw;
}

bool
sift_transform_read_event(Relation rel, const SiftTransformDirEntry *e, bool load_corrs,
						  SiftTransformEventView *out)
{
	SiftPart   *part;
	uint64		len = 0;
	void	   *raw;

	memset(out, 0, sizeof(*out));
	if (e == NULL || !BlockNumberIsValid(e->header_blk))
		return false;
	part = sift_part_open(rel, e->header_blk, e->event_gen, 0);
	raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL)
		SIFT_SEG_CORRUPT(rel, e->event_gen, "The transformation event part is missing SEC_TRANSFORM_EVENT.");
	parse_event_bytes(rel, e->event_gen, raw, len, out);
	if (load_corrs && out->hdr.ncorrections > 0)
	{
		uint64		clen = 0;
		void	   *craw = sift_part_read_section(rel, part, SEC_TRANSFORM_CORRECTIONS, &clen);

		if (craw == NULL)
			SIFT_SEG_CORRUPT(rel, e->event_gen, "The transformation event part is missing SEC_TRANSFORM_CORRECTIONS.");
		parse_corr_bytes(rel, e->event_gen, craw, clen, out);
	}
	return true;
}

bool
sift_transform_read_part_event(Relation rel, const SiftPart *part, SiftTransformEventView *out)
{
	uint64		len = 0;
	void	   *raw;

	memset(out, 0, sizeof(*out));
	if (part == NULL || sift_part_section(part, SEC_TRANSFORM_EVENT) == NULL)
		return false;
	raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL)
		return false;
	parse_event_bytes(rel, part->hdr.part_gen, raw, len, out);
	return true;
}

void
sift_transform_event_free(SiftTransformEventView *v)
{
	if (v == NULL)
		return;
	if (v->backing != NULL)
		pfree(v->backing);
	if (v->corr_backing != NULL)
		pfree(v->corr_backing);
	memset(v, 0, sizeof(*v));
}

int
sift_transform_find_output(const SiftTransformRootView *rv, uint64 out_gen, uint32 *dst_idx_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, find_output_visits, count));
	uint32		lo = 0,
				hi = rv->dir_hdr.nout_idx;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (rv->out_idx[mid].out_gen < out_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo < rv->dir_hdr.nout_idx && rv->out_idx[lo].out_gen == out_gen)
	{
		if (dst_idx_out != NULL)
			*dst_idx_out = rv->out_idx[lo].dst_idx;
		return (int) rv->out_idx[lo].dir_idx;
	}
	return -1;
}

static int
out_entry_cmp(const void *a, const void *b)
{
	const SiftTransformOutEntry *x = (const SiftTransformOutEntry *) a;
	const SiftTransformOutEntry *y = (const SiftTransformOutEntry *) b;

	if (x->out_gen != y->out_gen)
		return x->out_gen < y->out_gen ? -1 : 1;
	if (x->dir_idx != y->dir_idx)
		return x->dir_idx < y->dir_idx ? -1 : 1;
	return 0;
}

static void *
encode_event_bytes(const SiftTransformDraft *d, uint64 seq, uint64 manifest_before,
				   uint64 manifest_after, uint64 *len_out)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, encode_event_bytes_visits, count));
	SiftTransformEvent hdr = {
		.magic = SIFT_TRANSFORM_EVENT_MAGIC,
		.version = SIFT_TRANSFORM_VERSION,
		.flags = d->flags,
		.seq = seq,
		.manifest_before = manifest_before,
		.manifest_after = manifest_after,
		.part_id = d->part_id,
		.nsrc = d->nsrc,
		.nout = d->nout,
		.nruns = d->nruns,
		.nstates = d->nstates,
		.ndicts = d->ndicts,
		.ncodes = d->ncodes,
		.ncorrections = d->ncorrections
	};
	SiftPartBuf ev_buf = {0};
	const struct { const void *p; uint64 sz; } chunks[] = {
		{&hdr, sizeof(hdr)},
		{d->srcs, (uint64) d->nsrc * sizeof(*d->srcs)},
		{d->outs, (uint64) d->nout * sizeof(*d->outs)},
		{d->runs, (uint64) d->nruns * sizeof(*d->runs)},
		{d->states, (uint64) d->nstates * sizeof(*d->states)},
		{d->dicts, (uint64) d->ndicts * sizeof(*d->dicts)},
		{d->codes, (uint64) d->ncodes * sizeof(*d->codes)}
	};

	for (int i = 0; i < (int) lengthof(chunks); i++)
		if (chunks[i].sz > 0)
			sift_part_buf_append(&ev_buf, chunks[i].p, chunks[i].sz);
	hdr.bytes = (uint32) ev_buf.len;
	hdr.crc32c = sift_crc32c(ev_buf.data + offsetof(SiftTransformEvent, seq),
							 ev_buf.len - offsetof(SiftTransformEvent, seq));
	memcpy(ev_buf.data, &hdr, sizeof(hdr));
	*len_out = ev_buf.len;
	return ev_buf.data;
}

void *
sift_transform_encode_inline(SiftTransformDraft *d, uint32 ngranules, uint64 *len_out)
{
	*len_out = 0;
	if (d == NULL || !d->populated || d->nout != 1 || d->outs == NULL)
		return NULL;
	d->outs[0].ngranules = ngranules;
	d->embedded = true;
	return encode_event_bytes(d, 0, 0, 0, len_out);
}

static SiftManifestScopeRef
write_event_part(Relation rel, const SiftTransformDraft *d, uint64 seq,
				 uint64 manifest_before, uint64 manifest_after)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, assemble_lineage_visits, count));
	uint64		ev_len = 0;
	void	   *ev_data = encode_event_bytes(d, seq, manifest_before, manifest_after, &ev_len);
	SiftPartBuf corr_buf = {0};
	SiftSecInput secs[2];
	int			nsec = 1;
	uint64		gen = sift_manifest_new_gen(rel, 1);
	SiftManifestScopeRef ref;

	secs[0] = (SiftSecInput) {
		.tag = SEC_TRANSFORM_EVENT,
		.flags = SIFT_SEC_FLAG_REQUIRED,
		.data = ev_data,
		.len = ev_len
	};
	if (d->ncorrections > 0)
	{
		SiftTransformCorrHdr ch = {
			.magic = SIFT_TRANSFORM_CORR_MAGIC,
			.version = SIFT_TRANSFORM_VERSION,
			.flags = (uint16) (d->fold_overflow ? SIFT_XFORM_STATE_OVERFLOW : 0),
			.ncorrections = d->ncorrections,
			.payload_bytes = d->corr_payload_bytes
		};

		sift_part_buf_append(&corr_buf, &ch, sizeof(ch));
		sift_part_buf_append(&corr_buf, d->corrs, (uint64) d->ncorrections * sizeof(*d->corrs));
		if (d->corr_payload_bytes > 0)
			sift_part_buf_append(&corr_buf, d->corr_payload, d->corr_payload_bytes);
		nsec = lengthof(secs);
		secs[1] = (SiftSecInput) {
			.tag = SEC_TRANSFORM_CORRECTIONS,
			.flags = (d->flags & SIFT_XFORM_F_COMPLETE_CORR) ? SIFT_SEC_FLAG_REQUIRED : 0,
			.data = corr_buf.data,
			.len = corr_buf.len
		};
	}
	ref = sift_f2s_write_sections(rel, SIFT_SCOPE_LINEAGE_ORD, secs, nsec, gen, d->nout, NULL);
	ref.flags = SIFT_SCOPEREF_LINEAGE;
	if (ev_data != NULL)
		pfree(ev_data);
	if (corr_buf.data != NULL)
		pfree(corr_buf.data);
	return ref;
}

static SiftManifestScopeRef
write_root_part(Relation rel, uint64 next_seq, uint64 retired_seq,
				const SiftTransformDirEntry *dir, uint32 ndir,
				const SiftTransformOutEntry *out_idx, uint32 nout_idx)
{
	uint64		gen = sift_manifest_new_gen(rel, 1);
	SiftTransformRoot root = {
		.magic = SIFT_TRANSFORM_ROOT_MAGIC,
		.version = SIFT_TRANSFORM_VERSION,
		.flags = 0,
		.next_seq = next_seq,
		.first_seq = ndir > 0 ? dir[0].seq : 0,
		.last_seq = ndir > 0 ? dir[ndir - 1].seq : 0,
		.by_output_blk = InvalidBlockNumber,
		.by_sequence_blk = InvalidBlockNumber,
		.directory_gen = gen
	};
	SiftTransformDirHdr dh = {
		.ndir = ndir,
		.nout_idx = nout_idx,
		.retired_seq = retired_seq
	};
	SiftPartBuf buf = {0};
	SiftSecInput sec;
	SiftManifestScopeRef ref;

	sift_part_buf_append(&buf, &root, sizeof(root));
	sift_part_buf_append(&buf, &dh, sizeof(dh));
	if (ndir > 0)
		sift_part_buf_append(&buf, dir, (uint64) ndir * sizeof(*dir));
	if (nout_idx > 0)
		sift_part_buf_append(&buf, out_idx, (uint64) nout_idx * sizeof(*out_idx));
	sec = (SiftSecInput) {
		.tag = SEC_TRANSFORM_EVENT,
		.flags = SIFT_SEC_FLAG_REQUIRED,
		.data = buf.data,
		.len = buf.len
	};
	ref = sift_f2s_write_sections(rel, SIFT_SCOPE_LINEAGE_ORD, &sec, 1, gen, ndir, NULL);
	ref.flags = SIFT_SCOPEREF_LINEAGE;
	if (buf.data != NULL)
		pfree(buf.data);
	return ref;
}

static SiftTransformPart *
copy_legacy_part_refs(const SiftLineagePartRef *src, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, copy_legacy_part_refs_visits, count));
	SiftTransformPart *out;

	if (n == 0)
		return NULL;
	out = palloc0_array(SiftTransformPart, n);
	for (uint32 i = 0; i < n; i++)
		out[i] = (SiftTransformPart) {
			.gen = src[i].part_gen, .rows = src[i].nrows, .ndead = src[i].ndead, .ngranules = src[i].ngranules
		};
	return out;
}

/* Convert a legacy SLNG event into a draft so Format 2.2 -> 2.3 upgrade loses zero history. */
static void
draft_from_legacy_event(const SiftLineageEvent *ev, SiftTransformDraft *d)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, draft_from_legacy_event_visits, count));
	memset(d, 0, sizeof(*d));
	d->populated = true;
	d->part_id = ev->hdr.part_id;
	d->flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST | SIFT_XFORM_F_WHOLE_UNION;
	if (ev->hdr.flags & SIFT_LINEAGE_F_GRANULE_MAP)
		d->flags |= SIFT_XFORM_F_EXACT_RUNS;
	if (ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DEL)
		d->flags |= SIFT_XFORM_F_DV_EXCISED;
	if (ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA)
		d->flags |= SIFT_XFORM_F_DELTA_FOLDED;
	d->nsrc = ev->hdr.nold;
	d->nout = ev->hdr.nnew;
	d->nruns = ev->hdr.nmap;
	d->srcs = copy_legacy_part_refs(ev->old_parts, d->nsrc);
	d->outs = copy_legacy_part_refs(ev->new_parts, d->nout);
	if (d->nruns > 0)
	{
		d->runs = palloc0_array(SiftTransformRun, d->nruns);
		for (uint32 i = 0; i < d->nruns; i++)
		{
			uint32		si = 0;

			for (uint32 j = 0; j < d->nsrc; j++)
				if (d->srcs[j].gen == ev->gran_map[i].old_gen)
				{
					si = j;
					break;
				}
			d->runs[i] = (SiftTransformRun) {
				.src_idx = si,
				.src_first = ev->gran_map[i].old_granule,
				.dst_idx = 0,
				.dst_first = ev->gran_map[i].new_granule,
				.count = ev->gran_map[i].ngranules,
				.flags = SIFT_XFORM_RUN_EXACT
			};
		}
	}
}

SiftTransformPrepared
sift_transform_prepare_batch(Relation rel, const SiftTransformDraft *drafts, int ndrafts)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, prepare_batch_visits, count));
	SiftTransformPrepared prep = {0};
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef old_ref = {0};
	SiftTransformRootView prev = {0};
	SiftTransformDirEntry *dir = NULL;
	SiftTransformOutEntry *out_idx = NULL;
	uint32		ndir = 0,
				nout_idx = 0;
	uint32		dir_cap = 0,
				out_cap = 0;
	uint64		next_seq = 1,
				retired_seq = 0;
	int			nnew_alloc = ndrafts;

	if (ndrafts <= 0)
		return prep;

	/* Skip persisting no-op compaction events when no preagg or external lineage consumer is pinned. */
	if (!sift_transform_has_preagg(rel) && !sift_f2s_lineage_has_consumers(rel))
	{
		const uint16 useful_flags = SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_DV_EXCISED |
			SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_COMPLETE_CORR | SIFT_XFORM_F_ABORTED_REMOVED;
		bool		any_useful = false;

		for (int i = 0; i < ndrafts; i++)
			if (drafts[i].nruns > 0 || drafts[i].ncorrections > 0 || (drafts[i].flags & useful_flags) != 0)
			{
				any_useful = true;
				break;
			}
		if (!any_useful)
			return prep;
	}

	if (sift_transform_find_lineage_ref(rel, &meta, &old_ref))
	{
		SiftPart   *old_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
		uint64		len = 0;
		void	   *raw = sift_part_read_section(rel, old_part, SEC_TRANSFORM_EVENT, &len);

		prep.old_ext = sift_part_blocks(old_part, &prep.nold_ext);
		if (raw != NULL && parse_root_bytes(rel, old_ref.meta_gen, raw, len, &prev))
		{
			next_seq = Max(next_seq, prev.root.next_seq);
			retired_seq = prev.dir_hdr.retired_seq;
			ndir = prev.dir_hdr.ndir;
			nout_idx = prev.dir_hdr.nout_idx;
		}
		else
		{
			SiftLineageLog legacy = {0};

			if (raw != NULL)
				pfree(raw);
			if (sift_f2s_lineage_read(rel, &legacy) && legacy.hdr.nevents > 0)
			{
				nnew_alloc += legacy.hdr.nevents;
				next_seq = Max(next_seq, legacy.hdr.next_seq);
				dir_cap = (uint32) legacy.hdr.nevents + (uint32) ndrafts;
				out_cap = dir_cap * 2;
				dir = palloc0_array(SiftTransformDirEntry, dir_cap);
				out_idx = palloc0_array(SiftTransformOutEntry, out_cap);
				prep.new_events = palloc0_array(SiftManifestScopeRef, nnew_alloc);
				for (uint32 i = 0; i < legacy.hdr.nevents; i++)
				{
					SiftTransformDraft ld;
					SiftManifestScopeRef eref;

					draft_from_legacy_event(&legacy.events[i], &ld);
					eref = write_event_part(rel, &ld, legacy.events[i].hdr.seq,
											legacy.events[i].hdr.base_manifest_version,
											legacy.events[i].hdr.base_manifest_version + 1);
					prep.new_events[prep.nnew_events++] = eref;
					dir[ndir] = (SiftTransformDirEntry) {
						.seq = legacy.events[i].hdr.seq,
						.event_gen = eref.meta_gen,
						.header_blk = eref.header_blk,
						.flags = ld.flags,
						.manifest_after = legacy.events[i].hdr.base_manifest_version + 1
					};
					for (uint32 o = 0; o < ld.nout; o++)
					{
						if (nout_idx == out_cap)
						{
							out_cap = Max(out_cap * 2, 16U);
							out_idx = repalloc(out_idx, out_cap * sizeof(*out_idx));
						}
						out_idx[nout_idx++] = (SiftTransformOutEntry) {
							.out_gen = ld.outs[o].gen,
							.dir_idx = ndir,
							.dst_idx = o
						};
					}
					ndir++;
					sift_transform_draft_free(&ld);
				}
				sift_f2s_lineage_free(&legacy);
			}
		}
	}

	if (dir == NULL)
	{
		uint32		extra_outs = 0;

		for (int i = 0; i < ndrafts; i++)
			extra_outs += drafts[i].nout;
		dir_cap = ndir + (uint32) ndrafts;
		out_cap = nout_idx + extra_outs;
		dir = palloc0_array(SiftTransformDirEntry, Max(dir_cap, 1U));
		out_idx = palloc0_array(SiftTransformOutEntry, Max(out_cap, 1U));
		if (ndir > 0)
			memcpy(dir, prev.dir, (Size) ndir * sizeof(*dir));
		if (nout_idx > 0)
			memcpy(out_idx, prev.out_idx, (Size) nout_idx * sizeof(*out_idx));
		prep.new_events = palloc0_array(SiftManifestScopeRef, nnew_alloc);
	}

	for (int i = 0; i < ndrafts; i++)
	{
		const SiftTransformDraft *d = &drafts[i];
		uint64		seq = next_seq++;
		uint64		m_after = meta.manifest_version + 1;
		SiftManifestScopeRef eref = write_event_part(rel, d, seq, meta.manifest_version, m_after);

		prep.new_events[prep.nnew_events++] = eref;
		dir[ndir] = (SiftTransformDirEntry) {
			.seq = seq,
			.event_gen = eref.meta_gen,
			.header_blk = eref.header_blk,
			.flags = d->flags,
			.manifest_after = m_after
		};
		for (uint32 o = 0; o < d->nout; o++)
		{
			if (nout_idx == out_cap)
			{
				out_cap = Max(out_cap * 2, 16U);
				out_idx = repalloc(out_idx, out_cap * sizeof(*out_idx));
			}
			out_idx[nout_idx++] = (SiftTransformOutEntry) {
				.out_gen = d->outs[o].gen,
				.dir_idx = ndir,
				.dst_idx = o
			};
		}
		ndir++;
	}

	if (nout_idx > 1)
		qsort(out_idx, nout_idx, sizeof(*out_idx), out_entry_cmp);

	sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_TRANSFORM_LOG);
	prep.ref = write_root_part(rel, next_seq, retired_seq, dir, ndir, out_idx, nout_idx);
	prep.active = true;
	pfree(dir);
	pfree(out_idx);
	sift_transform_root_free(&prev);
	return prep;
}

void
sift_transform_commit(Relation rel, SiftTransformPrepared *prep)
{
	if (prep == NULL)
		return;
	if (prep->active)
		sift_f2s_unnamed_named(rel);
	if (prep->new_events != NULL)
		pfree(prep->new_events);
	if (prep->old_ext != NULL)
		pfree(prep->old_ext);
	memset(prep, 0, sizeof(*prep));
}

void
sift_transform_abort(Relation rel, SiftTransformPrepared *prep)
{
	if (prep == NULL)
		return;
	if (prep->active)
	{
		SiftManifestScopeRef ref = prep->ref;

		sift_f2s_release_made_quiet(rel, &ref, 1);
		if (prep->nnew_events > 0 && prep->new_events != NULL)
			sift_f2s_release_made_quiet(rel, prep->new_events, prep->nnew_events);
		sift_f2s_unnamed_named(rel);
		prep->active = false;
	}
	if (prep->new_events != NULL)
		pfree(prep->new_events);
	if (prep->old_ext != NULL)
		pfree(prep->old_ext);
	memset(prep, 0, sizeof(*prep));
}

bool
sift_transform_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep,
						   SiftExtent **out_ext, int *out_n)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, part_blocks_visits, count));
	uint64		len = 0;
	void	   *raw;
	SiftTransformRootView rv;
	SiftU64Set	kept = {0};
	bool		have_kept = false;
	int			nbase = 0;
	SiftExtent *base;
	SiftExtVec	vec;
	MemoryContext cx;

	if (sift_part_section(part, SEC_TRANSFORM_EVENT) == NULL)
		return false;
	raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL || !parse_root_bytes(rel, part->hdr.part_gen, raw, len, &rv))
	{
		if (raw != NULL)
			pfree(raw);
		return false;
	}
	if (keep != NULL && sift_part_section(keep, SEC_TRANSFORM_EVENT) != NULL)
	{
		uint64		klen = 0;
		void	   *kraw = sift_part_read_section(rel, keep, SEC_TRANSFORM_EVENT, &klen);
		SiftTransformRootView krv;

		if (kraw != NULL && parse_root_bytes(rel, keep->hdr.part_gen, kraw, klen, &krv))
		{
			sift_u64set_init(&kept, Max(krv.dir_hdr.ndir, 4U));
			for (uint32 i = 0; i < krv.dir_hdr.ndir; i++)
				(void) sift_u64set_add(&kept, krv.dir[i].event_gen);
			have_kept = true;
			sift_transform_root_free(&krv);
		}
		else if (kraw != NULL)
			pfree(kraw);
	}
	base = sift_part_blocks(part, &nbase);
	vec = (SiftExtVec) {.ext = base, .n = nbase, .cap = nbase};
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift transform blocks");
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		int			nb = 0;
		MemoryContext prev_cx;
		SiftPart   *ep;
		SiftExtent *eext;

		if (have_kept && sift_u64set_has(&kept, rv.dir[i].event_gen))
			continue;
		prev_cx = MemoryContextSwitchTo(cx);
		ep = sift_part_open(rel, rv.dir[i].header_blk, rv.dir[i].event_gen, 0);
		eext = sift_part_blocks(ep, &nb);
		MemoryContextSwitchTo(prev_cx);
		for (int j = 0; j < nb; j++)
			sift_ext_vec_add(&vec, &eext[j]);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	if (have_kept)
		sift_u64set_free(&kept);
	sift_transform_root_free(&rv);
	*out_ext = vec.ext;
	*out_n = vec.n;
	return true;
}

void
sift_transform_verify(Relation rel, const SiftPart *root_part)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, verify_visits, count));
	uint64		len = 0;
	void	   *raw;
	SiftTransformRootView rv;
	MemoryContext cx;

	if (sift_part_section(root_part, SEC_TRANSFORM_EVENT) == NULL)
		return;
	raw = sift_part_read_section(rel, root_part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL || !parse_root_bytes(rel, root_part->hdr.part_gen, raw, len, &rv))
	{
		if (raw != NULL)
			pfree(raw);
		return;
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift transform verify");
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		MemoryContext prev = MemoryContextSwitchTo(cx);
		SiftTransformEventView ev;

		CHECK_FOR_INTERRUPTS();
		if (sift_transform_read_event(rel, &rv.dir[i], true, &ev))
			sift_transform_event_free(&ev);
		MemoryContextSwitchTo(prev);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	sift_transform_root_free(&rv);
}

void
sift_transform_prune(Relation rel, SiftU64Set *named, uint64 min_preagg_version, uint64 min_corr_ack_seq)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, prune_visits, count));
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef old_ref = {0};
	SiftTransformRootView rv = {0};
	bool	   *keep;
	uint32		nkeep = 0;
	SiftPart   *old_part;
	SiftManifestScopeRef new_ref = {.scope_ord = SIFT_SCOPE_LINEAGE_ORD, .header_blk = InvalidBlockNumber};
	SiftExtent *rel_ext = NULL;
	int			nrel = 0;
	uint64		retired_seq;

	if (!sift_transform_find_lineage_ref(rel, &meta, &old_ref) || !sift_transform_read_root(rel, &rv) || rv.dir_hdr.ndir == 0)
	{
		sift_transform_root_free(&rv);
		return;
	}
	keep = palloc0_array(bool, rv.dir_hdr.ndir);
	retired_seq = rv.dir_hdr.retired_seq;
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		SiftTransformEventView ev;

		if ((min_preagg_version != UINT64_MAX && rv.dir[i].manifest_after > min_preagg_version) ||
			(min_corr_ack_seq != UINT64_MAX && rv.dir[i].seq > min_corr_ack_seq))
		{
			keep[i] = true;
			nkeep++;
			continue;
		}
		if (!sift_transform_read_event(rel, &rv.dir[i], false, &ev))
			continue;
		for (uint32 j = 0; j < ev.hdr.nsrc && !keep[i]; j++)
			keep[i] = sift_u64set_has(named, ev.srcs[j].gen);
		if (keep[i])
		{
			nkeep++;
			for (uint32 j = 0; j < ev.hdr.nout; j++)
				(void) sift_u64set_add(named, ev.outs[j].gen);
		}
		else if (rv.dir[i].seq > retired_seq)
			retired_seq = rv.dir[i].seq;
		sift_transform_event_free(&ev);
	}
	if (nkeep < rv.dir_hdr.ndir)
	{
		SiftPart   *new_part = NULL;

		old_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
		if (nkeep > 0)
		{
			SiftTransformDirEntry *kdir = palloc0_array(SiftTransformDirEntry, nkeep);
			uint32	   *old_to_new = palloc0_array(uint32, rv.dir_hdr.ndir);
			SiftTransformOutEntry *kout = palloc0_array(SiftTransformOutEntry, Max(rv.dir_hdr.nout_idx, 1U));
			uint32		kd = 0,
						ko = 0;

			for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
				if (keep[i])
				{
					old_to_new[i] = kd;
					kdir[kd++] = rv.dir[i];
				}
			for (uint32 i = 0; i < rv.dir_hdr.nout_idx; i++)
				if (keep[rv.out_idx[i].dir_idx])
				{
					kout[ko] = rv.out_idx[i];
					kout[ko].dir_idx = old_to_new[rv.out_idx[i].dir_idx];
					ko++;
				}
			new_ref = write_root_part(rel, rv.root.next_seq, retired_seq, kdir, kd, kout, ko);
			new_part = sift_part_open(rel, new_ref.header_blk, new_ref.meta_gen, 0);
			pfree(kdir);
			pfree(old_to_new);
			pfree(kout);
		}
		(void) sift_transform_part_blocks(rel, old_part, new_part, &rel_ext, &nrel);
		sift_f2s_commit_lineage_cas(rel, &new_ref, &old_ref, rel_ext, nrel);
		if (rel_ext != NULL)
			pfree(rel_ext);
	}
	pfree(keep);
	sift_transform_root_free(&rv);
}
