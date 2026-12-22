/*
 * col/f2/scope/lineage.c - durable compaction lineage log and metadata-only scope handoff.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/table.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/cube/int.h"
#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/quarantine/quarantine.h"
#include "core/sift.h"
#include "core/steps.h"
#include "core/subxact.h"
#include "core/u64set.h"


void
sift_f2s_lineage_fold_add(SiftLineageFoldBuf *buf, uint64 old_gen, uint64 tid,
						  uint32 old_granule, uint16 old_row, uint16 flags)
{
	if (buf == NULL)
		return;
	if (flags & SIFT_LINEAGE_ROW_DEL)
		buf->ndel++;
	if (flags & SIFT_LINEAGE_ROW_DELTA)
		buf->nupd++;
	if (buf->overflow)
		return;
	if (buf->n >= SIFT_LINEAGE_MAX_FOLDED)
	{
		buf->overflow = true;
		return;
	}
	if (buf->n == buf->cap)
	{
		uint32		cap = Min(SIFT_LINEAGE_MAX_FOLDED, Max(32U, buf->cap * 2));
		MemoryContext mcxt = buf->cx != NULL ? buf->cx : CurrentMemoryContext;

		/* check-memory: allow bounded by SIFT_LINEAGE_MAX_FOLDED (4096 rows, <= 128 KiB) */
		buf->rows = buf->rows == NULL ? MemoryContextAlloc(mcxt, cap * sizeof(*buf->rows)) :
			/* check-memory: allow bounded by SIFT_LINEAGE_MAX_FOLDED (4096 rows, <= 128 KiB) */
			repalloc(buf->rows, cap * sizeof(*buf->rows));
		buf->cap = cap;
	}
	buf->rows[buf->n++] = (SiftLineageFoldedRow) {
		.old_gen = old_gen,
		.tid = tid,
		.old_granule = old_granule,
		.old_row = old_row,
		.flags = flags
	};
}

static bool
find_lineage_ref(Relation rel, const SiftColMetaPageData *meta, SiftManifestScopeRef *out)
{
	return sift_transform_find_lineage_ref(rel, meta, out);
}

bool
sift_f2s_lineage_parse_bytes(char *raw, uint64 len, SiftLineageLog *log)
{
	const uint32 valid_ev_flags = SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP |
		SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW;
	uint64		off = sizeof(SiftLineageLogHdr);
	uint64		prev_seq = 0;

	memset(log, 0, sizeof(*log));
	if (len < sizeof(SiftLineageLogHdr))
		return false;
	memcpy(&log->hdr, raw, sizeof(log->hdr));
	if (log->hdr.magic != SIFT_LINEAGE_MAGIC || log->hdr.version != SIFT_LINEAGE_VERSION ||
		log->hdr.nevents > SIFT_LINEAGE_MAX_EVENTS)
		return false;
	if (log->hdr.nevents == 0)
	{
		if (off != len)
			return false;
		log->raw = raw;
		return true;
	}
	log->nevents = log->hdr.nevents;
	log->raw = raw;
	log->events = palloc0(log->hdr.nevents * sizeof(SiftLineageEvent));
	for (uint16 i = 0; i < log->hdr.nevents; i++)
	{
		SiftLineageEvent *ev = &log->events[i];
		uint32		nfolded;
		uint32		seen_del = 0;
		uint32		seen_upd = 0;
		uint64		need;

		if (len - off < sizeof(ev->hdr))
			goto fail;
		memcpy(&ev->hdr, raw + off, sizeof(ev->hdr));
		off += sizeof(ev->hdr);
		if ((ev->hdr.flags & ~valid_ev_flags) != 0 || ev->hdr.pad != 0)
			goto fail;
		if (ev->hdr.seq >= log->hdr.next_seq || (i > 0 && ev->hdr.seq <= prev_seq))
			goto fail;
		prev_seq = ev->hdr.seq;
		nfolded = (uint32) ev->hdr.nfolded_del + (uint32) ev->hdr.nfolded_upd;
		if (ev->hdr.nold == 0 || nfolded > SIFT_LINEAGE_MAX_FOLDED)
			goto fail;
		if ((ev->hdr.flags & SIFT_LINEAGE_F_PURE) != 0 &&
			((ev->hdr.flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW)) != 0 ||
			 nfolded != 0))
			goto fail;
		if (((ev->hdr.flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0) != (ev->hdr.nmap != 0))
			goto fail;
		if (ev->hdr.nfolded_del > 0 && !(ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DEL))
			goto fail;
		if (ev->hdr.nfolded_upd > 0 && !(ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA))
			goto fail;
		need = (uint64) ev->hdr.nold * sizeof(SiftLineagePartRef) +
			(uint64) ev->hdr.nnew * sizeof(SiftLineagePartRef) +
			(uint64) ev->hdr.nmap * sizeof(SiftLineageGranMap) +
			(uint64) nfolded * sizeof(SiftLineageFoldedRow);
		if (need > len - off)
			goto fail;
		ev->old_parts = (SiftLineagePartRef *) (raw + off);
		off += (uint64) ev->hdr.nold * sizeof(SiftLineagePartRef);
		ev->new_parts = ev->hdr.nnew > 0 ? (SiftLineagePartRef *) (raw + off) : NULL;
		off += (uint64) ev->hdr.nnew * sizeof(SiftLineagePartRef);
		ev->gran_map = ev->hdr.nmap > 0 ? (SiftLineageGranMap *) (raw + off) : NULL;
		off += (uint64) ev->hdr.nmap * sizeof(SiftLineageGranMap);
		ev->folded = nfolded > 0 ? (SiftLineageFoldedRow *) (raw + off) : NULL;
		off += (uint64) nfolded * sizeof(SiftLineageFoldedRow);
		for (uint16 j = 0; j < ev->hdr.nold; j++)
			if (ev->old_parts[j].pad != 0)
				goto fail;
		for (uint16 j = 0; j < ev->hdr.nnew; j++)
			if (ev->new_parts[j].pad != 0)
				goto fail;
		for (uint16 j = 0; j < ev->hdr.nmap; j++)
			if (ev->gran_map[j].flags != 0 || ev->gran_map[j].ngranules == 0)
				goto fail;
		for (uint32 j = 0; j < nfolded; j++)
		{
			const uint16 rf = ev->folded[j].flags;

			if (rf == SIFT_LINEAGE_ROW_DEL)
				seen_del++;
			else if (rf == SIFT_LINEAGE_ROW_DELTA)
				seen_upd++;
			else
				goto fail;
		}
		if (seen_del != ev->hdr.nfolded_del || seen_upd != ev->hdr.nfolded_upd)
			goto fail;
	}
	if (off != len)
		goto fail;
	return true;
fail:
	if (log->events != NULL)
		pfree(log->events);
	memset(log, 0, sizeof(*log));
	return false;
}

bool
sift_f2s_lineage_read(Relation rel, SiftLineageLog *log)
{
	SiftColMetaPageData meta;
	SiftManifestScopeRef ref;
	SiftPart   *part;
	uint64		len = 0;
	char	   *raw;

	memset(log, 0, sizeof(*log));
	if (sift_transform_to_scope_log(rel, log))
		return true;
	meta = sift_col_meta_read(rel);
	if (!find_lineage_ref(rel, &meta, &ref))
		return false;
	part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
	raw = sift_part_read_section(rel, part, SEC_SCOPE_LINEAGE, &len);
	if (raw == NULL)
		return false;
	if (!sift_f2s_lineage_parse_bytes(raw, len, log))
	{
		pfree(raw);
		return false;
	}
	return true;
}

void
sift_f2s_lineage_free(SiftLineageLog *log)
{
	if (log == NULL)
		return;
	if (log->events != NULL)
		pfree(log->events);
	if (log->raw != NULL)
		pfree(log->raw);
	memset(log, 0, sizeof(*log));
}

static void
append_event_bytes(StringInfo buf, const SiftLineageEvent *ev)
{
	const uint32 nfolded = (uint32) ev->hdr.nfolded_del + ev->hdr.nfolded_upd;

	appendBinaryStringInfo(buf, (const char *) &ev->hdr, sizeof(ev->hdr));
	if (ev->hdr.nold > 0)
		appendBinaryStringInfo(buf, (const char *) ev->old_parts, (int) (ev->hdr.nold * sizeof(SiftLineagePartRef)));
	if (ev->hdr.nnew > 0)
		appendBinaryStringInfo(buf, (const char *) ev->new_parts, (int) (ev->hdr.nnew * sizeof(SiftLineagePartRef)));
	if (ev->hdr.nmap > 0)
		appendBinaryStringInfo(buf, (const char *) ev->gran_map, (int) (ev->hdr.nmap * sizeof(SiftLineageGranMap)));
	if (nfolded > 0)
		appendBinaryStringInfo(buf, (const char *) ev->folded, (int) (nfolded * sizeof(SiftLineageFoldedRow)));
}

static SiftManifestScopeRef
write_lineage_log(Relation rel, const SiftLineageLogHdr *hdr, const SiftLineageEvent *events, int nevents)
{
	StringInfoData buf;
	SiftSecInput sec;
	SiftManifestScopeRef ref;
	uint64		gen = sift_manifest_new_gen(rel, 1);

	initStringInfo(&buf);
	appendBinaryStringInfo(&buf, (const char *) hdr, sizeof(*hdr));
	for (int i = 0; i < nevents; i++)
		append_event_bytes(&buf, &events[i]);
	sec = (SiftSecInput) {.tag = SEC_SCOPE_LINEAGE, .flags = SIFT_SEC_FLAG_REQUIRED, .data = buf.data, .len = buf.len};
	ref = sift_f2s_write_sections(rel, SIFT_SCOPE_LINEAGE_ORD, &sec, 1, gen, (uint32) nevents, NULL);
	ref.flags = SIFT_SCOPEREF_LINEAGE;
	pfree(buf.data);
	return ref;
}

SiftLineagePrepared
sift_f2s_lineage_prepare(Relation rel, uint64 part_id,
						 const char *inputs, Size stride, int nold,
						 const SiftPartDesc *outputs, int nnew,
						 bool pure_granule_order,
						 uint64 dead_dropped, uint64 aborted_dropped,
						 bool folded_deltas,
						 const SiftLineageFoldBuf *fold_buf)
{
	SiftLineagePrepared prep = {0};
	SiftTransformDraft draft = {0};

	if (nold <= 0)
		return prep;
	sift_transform_draft_capture_generic(&draft, rel, part_id, inputs, stride, nold, outputs, nnew,
										 pure_granule_order, dead_dropped, aborted_dropped, folded_deltas, fold_buf);
	if (draft.populated)
	{
		prep.xform = sift_transform_prepare_batch(rel, &draft, 1);
		prep.active = prep.xform.active;
		sift_transform_draft_free(&draft);
	}
	return prep;
}

static void
attach_prepared(SiftLineagePrepared *prep, SiftManifestEdit *edit, SiftExtent **rel_ext, int *nrel)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, attach_prepared_visits, count));
	if (!prep->active)
		return;
	if (prep->xform.nold_ext > 0)
	{
		*rel_ext = repalloc(*rel_ext, (*nrel + prep->xform.nold_ext) * sizeof(SiftExtent));
		memcpy(*rel_ext + *nrel, prep->xform.old_ext, prep->xform.nold_ext * sizeof(SiftExtent));
		*nrel += prep->xform.nold_ext;
	}
	edit->update_scopes = &prep->xform.ref;
	edit->nupdate_scopes = 1;
	edit->release = *rel_ext;
	edit->nrelease = *nrel;
}

void
sift_f2s_lineage_attach_run(Relation rel, uint64 part_id, SiftTransformDraft *draft,
							const char *inputs, Size stride, int nold,
							const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
							uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas,
							const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep,
							SiftManifestEdit *edit, SiftExtent **rel_ext, int *nrel)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, lineage_attach_run_visits, count));
	if (draft != NULL && draft->populated)
	{
		SiftTransformDraft *promoted = NULL;
		int			nprom;

		memset(prep, 0, sizeof(*prep));
		draft->part_id = part_id;
		sift_transform_draft_add_folds(draft, fold_buf);
		nprom = sift_transform_collect_inline_inputs(rel, inputs, stride, nold, &promoted);
		if (nprom > 0)
		{
			SiftTransformDraft *batch = palloc0_array(SiftTransformDraft, nprom + 1);

			memcpy(batch, promoted, (Size) nprom * sizeof(*batch));
			batch[nprom] = *draft;
			prep->xform = sift_transform_prepare_batch(rel, batch, nprom + 1);
			for (int i = 0; i < nprom; i++)
				sift_transform_draft_free(&promoted[i]);
			pfree(promoted);
			pfree(batch);
		}
		else
			prep->xform = sift_transform_prepare_batch(rel, draft, 1);
		prep->active = prep->xform.active;
		attach_prepared(prep, edit, rel_ext, nrel);
		return;
	}
	sift_f2s_lineage_attach(rel, part_id, inputs, stride, nold, outputs, nnew,
							pure_granule_order, dead_dropped, aborted_dropped, folded_deltas,
							fold_buf, prep, edit, rel_ext, nrel);
}

void
sift_f2s_lineage_attach(Relation rel, uint64 part_id, const char *inputs, Size stride, int nold,
						const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
						uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas,
						const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep,
						SiftManifestEdit *edit, SiftExtent **rel_ext, int *nrel)
{
	*prep = sift_f2s_lineage_prepare(rel, part_id, inputs, stride, nold, outputs, nnew,
									 pure_granule_order, dead_dropped, aborted_dropped, folded_deltas, fold_buf);
	attach_prepared(prep, edit, rel_ext, nrel);
}

void
sift_f2s_lineage_abort(Relation rel, SiftLineagePrepared *prep)
{
	if (prep == NULL)
		return;
	sift_transform_abort(rel, &prep->xform);
	prep->active = false;
}

bool
sift_f2s_lineage_has_folded(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows)
{
	SiftTransformRootView rv = {0};
	SiftLineageLog log;
	const uint32 flag_mask = deltas_only ? SIFT_LINEAGE_F_FOLDED_DELTA :
		(SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW);
	bool		folded = false;

	if (nretired == 0)
		return false;
	if (sift_transform_read_root(rel, &rv))
	{
		sift_transform_root_free(&rv);
		return sift_transform_has_folded(rel, retired, nretired, deltas_only, rows);
	}
	if (!sift_f2s_lineage_read(rel, &log))
		return false;
	{
		SiftU64Set	retired_set;

		sift_u64set_init(&retired_set, Max(nretired, 4U));
		for (uint32 k = 0; k < nretired; k++)
			(void) sift_u64set_add(&retired_set, retired[k]);
		for (uint32 i = 0; i < log.nevents && (rows != NULL || !folded); i++)
		{
			const SiftLineageEvent *ev = &log.events[i];
			bool		matched = false;

			if (!(ev->hdr.flags & flag_mask))
				continue;
			for (uint16 j = 0; j < ev->hdr.nold && !matched; j++)
				if (sift_u64set_has(&retired_set, ev->old_parts[j].part_gen))
					matched = true;
			if (matched)
			{
				folded = true;
				if (rows != NULL)
					*rows += ev->hdr.nfolded_del + ev->hdr.nfolded_upd;
			}
		}
		sift_u64set_free(&retired_set);
	}
	sift_f2s_lineage_free(&log);
	return folded;
}

bool
sift_f2s_lineage_retired_lossless(Relation rel, const SiftF2PartDiff *diff, const struct SiftF2ScopeParts *parts)
{
	SiftLineageLog log = {0};
	SiftU64Set	need,
				covered,
				added;
	const uint32 lossy_flags = SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW;
	const uint32 xform_lossy = SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED;
	bool		ok = true;

	if (diff == NULL || diff->nretired == 0 || diff->nadded == 0)
		return false;
	sift_u64set_init(&need, Max(diff->nretired, 4U));
	sift_u64set_init(&covered, Max(diff->nretired, 4U));
	sift_u64set_init(&added, Max(diff->nadded, 4U));
	for (uint32 i = 0; i < diff->nretired; i++)
		(void) sift_u64set_add(&need, diff->retired[i]);
	for (uint32 i = 0; i < diff->nadded; i++)
		(void) sift_u64set_add(&added, diff->added[i].part_gen);
	/* Check inline SEC_TRANSFORM_EVENT on newly added parts first (embedded single-output compactions). */
	if (parts != NULL)
	{
		for (int i = 0; i < parts->n + parts->nadd && ok; i++)
		{
			const SiftF2ScopeSlot *sl = &parts->s[i];
			SiftPart   *part = sl->part;
			SiftTransformEventView ev = {0};
			bool		matched = false;

			if (!sift_u64set_has(&added, sl->part_gen))
				continue;
			if (part == NULL && BlockNumberIsValid(sl->d.header_blk))
				part = sift_part_open(rel, sl->d.header_blk, sl->d.part_gen, 0);
			if (part == NULL || !sift_transform_read_part_event(rel, part, &ev))
				continue;
			for (uint32 j = 0; j < ev.hdr.nsrc; j++)
				if (sift_u64set_has(&need, ev.srcs[j].gen))
					matched = true;
			if (matched)
			{
				if ((ev.hdr.flags & xform_lossy) != 0)
					ok = false;
				else
					for (uint32 j = 0; j < ev.hdr.nsrc; j++)
						if (sift_u64set_has(&need, ev.srcs[j].gen))
							(void) sift_u64set_add(&covered, ev.srcs[j].gen);
			}
			sift_transform_event_free(&ev);
		}
	}
	if (ok && covered.n < need.n && sift_f2s_lineage_read(rel, &log))
	{
		for (uint32 i = 0; i < log.nevents && ok; i++)
		{
			const SiftLineageEvent *ev = &log.events[i];
			bool		matched = false;

			for (uint16 j = 0; j < ev->hdr.nold; j++)
				if (sift_u64set_has(&need, ev->old_parts[j].part_gen))
					matched = true;
			if (!matched)
				continue;
			if ((ev->hdr.flags & lossy_flags) != 0 || ev->hdr.nnew == 0)
			{
				ok = false;
				break;
			}
			for (uint16 j = 0; j < ev->hdr.nold; j++)
				if (sift_u64set_has(&need, ev->old_parts[j].part_gen))
					(void) sift_u64set_add(&covered, ev->old_parts[j].part_gen);
			for (uint16 k = 0; k < ev->hdr.nnew; k++)
				if (!sift_u64set_has(&added, ev->new_parts[k].part_gen))
					(void) sift_u64set_add(&need, ev->new_parts[k].part_gen);
		}
		sift_f2s_lineage_free(&log);
	}
	ok = ok && covered.n == need.n;
	sift_u64set_free(&added);
	sift_u64set_free(&covered);
	sift_u64set_free(&need);
	return ok;
}

static void
collect_summary_gens(const SiftScopeMeta *m, SiftU64Set *named)
{
	for (uint32 i = 0; i < m->hdr.nparts; i++)
	{
		SiftScopePartMapEntry e;

		sift_scope_part_at(m, i, &e);
		if (e.part_gen != 0)
			(void) sift_u64set_add(named, e.part_gen);
	}
}

static List *
collect_derived_oids(Relation rel, Oid am)
{
	const Oid	base = RelationGetRelid(rel);
	Relation	heap = rel;
	List	   *oids;
	List	   *matched = NIL;

	if (rel->rd_index != NULL)
		heap = table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock);
	oids = RelationGetIndexList(heap);
	SIFT_LINEAR_WALK(walk, list_length(oids));
	foreach_oid(oid, oids)
	{
		SIFT_WALK_STEP(walk);
		if (sift_relid_relam(oid) == am && sift_derived_base_oid(heap, oid) == base)
			matched = lappend_oid(matched, oid);
	}
	list_free(oids);
	if (heap != rel)
		table_close(heap, AccessShareLock);
	return matched;
}

List *
sift_f2s_scope_dependents(Relation rel)
{
	return collect_derived_oids(rel, sift_catalog()->scope_am);
}

typedef struct VisitDerivedCtx
{
	Relation	base;
	Oid			oid;
	void		(*fn) (const SiftScopeMeta *, void *);
	void	   *arg;
	bool		ok;
} VisitDerivedCtx;

static void
visit_derived_cb(void *arg)
{
	VisitDerivedCtx *ctx = arg;
	Relation	index = sift_try_index_open_nowait(ctx->oid, AccessShareLock, NULL);

	if (index == NULL)
		return;
	if (!sift_index_ready(index) || sift_index_quarantined(index))
	{
		index_close(index, AccessShareLock);
		return;
	}
	sift_horizon_vacuum_read_begin(index);
	PG_TRY();
	{
		SiftScopeStorage storage = {.base = ctx->base, .summaries = index};
		SiftScopeMeta summary;

		if (sift_scope_storage_open(&storage, 0, &summary, SIFT_SMETA_OPEN_LAZY_TOPK))
		{
			ctx->fn(&summary, ctx->arg);
			sift_scope_meta_close(&summary);
		}
		ctx->ok = true;
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(index);
		index_close(index, AccessShareLock);
	}
	PG_END_TRY();
}

static bool
visit_derived(Relation base, Oid oid, void (*fn) (const SiftScopeMeta *, void *), void *arg)
{
	VisitDerivedCtx ctx = {.base = base, .oid = oid, .fn = fn, .arg = arg, .ok = false};
	ErrorData  *e = sift_run_in_subxact(visit_derived_cb, &ctx, NULL, NULL, 0);

	if (e != NULL)
	{
		sift_subxact_warn_free(e, "derived scope index %s failed to report references during cleanup of \"%s\"; retaining bridge and lineage",
							   sift_rel_label(oid), RelationGetRelationName(base));
		return false;
	}
	return ctx.ok;
}

bool
sift_f2s_foreach_summary(Relation rel, void (*fn) (const SiftScopeMeta *, void *), void *arg)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);
	List	   *deps;
	bool		all_ok = true;

	for (int i = 0; i < n; i++)
	{
		SiftScopeMeta summary;

		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE))
			continue;
		sift_f2_scope_open_ref(rel, &refs[i], &summary, SIFT_SMETA_OPEN_LAZY_TOPK);
		fn(&summary, arg);
		sift_scope_meta_close(&summary);
	}
	if (refs != NULL)
		pfree(refs);
	deps = sift_f2s_scope_dependents(rel);
	SIFT_LINEAR_WALK(walk, list_length(deps));

	foreach_oid(oid, deps)
	{
		SIFT_WALK_STEP(walk);
		if (!visit_derived(rel, oid, fn, arg))
			all_ok = false;
	}
	list_free(deps);
	return all_ok;
}

static void
collect_summary_cb(const SiftScopeMeta *summary, void *arg)
{
	collect_summary_gens(summary, (SiftU64Set *) arg);
}

static bool
collect_named_gens(Relation rel, SiftU64Set *named)
{
	return sift_f2s_foreach_summary(rel, collect_summary_cb, named);
}

typedef struct PreaggFloorCtx
{
	Oid			oid;
	uint64		synced_ver;
	uint64		corr_ack_seq;
	bool		has_logical;
	bool		quarantined;
	bool		ok;
} PreaggFloorCtx;

static void
read_preagg_floor_cb(void *arg)
{
	PreaggFloorCtx *ctx = arg;
	Relation	idx = sift_try_index_open_nowait(ctx->oid, AccessShareLock, NULL);

	if (idx == NULL)
		return;
	if (sift_index_quarantined(idx))
		ctx->quarantined = true;
	else if (sift_index_ready(idx))
	{
		bool		guarded = sift_horizon_read_guard(idx);
		SiftColMetaPageData imeta = sift_col_meta_read(idx);
		SiftDerivedLedger ledger = {0};

		sift_derived_ledger_read(idx, &imeta, &ledger, true);
		sift_horizon_read_unguard(idx, guarded);
		ctx->synced_ver = ledger.header.synced_base_manifest_version;
		ctx->corr_ack_seq = ledger.corr_ack_seq;
		ctx->has_logical = (imeta.common.compat_flags & SIFT_F24_LOGICAL_LINEAGE) != 0;
		ctx->ok = true;
	}
	index_close(idx, AccessShareLock);
}

static uint64
min_preagg_synced_version(Relation rel, uint64 *min_ack_out)
{
	List	   *oids = collect_derived_oids(rel, sift_catalog()->preagg_am);
	uint64		min_ver = UINT64_MAX;
	uint64		min_ack = UINT64_MAX;

	SIFT_LINEAR_WALK(walk, list_length(oids));
	foreach_oid(oid, oids)
	{
		PreaggFloorCtx ctx = {.oid = oid};
		ErrorData  *e;

		SIFT_WALK_STEP(walk);
		e = sift_run_in_subxact(read_preagg_floor_cb, &ctx, NULL, NULL, 0);
		if (e != NULL)
		{
			sift_subxact_warn_free(e, "derived index %s failed to report synced version during lineage prune of \"%s\"; holding retention floor",
								   sift_rel_label(oid), RelationGetRelationName(rel));
			min_ver = 0;
			min_ack = 0;
		}
		else if (ctx.quarantined)
			continue;
		else if (ctx.ok)
		{
			if (ctx.synced_ver < min_ver)
				min_ver = ctx.synced_ver;
			if (ctx.has_logical && ctx.corr_ack_seq < min_ack)
				min_ack = ctx.corr_ack_seq;
		}
		else
		{
			min_ver = 0;
			min_ack = 0;
		}
	}
	list_free(oids);
	if (min_ack_out != NULL)
		*min_ack_out = min_ack;
	return min_ver;
}

void
sift_f2s_commit_lineage_cas(Relation rel, SiftManifestScopeRef *new_ref, const SiftManifestScopeRef *old_ref, SiftExtent *rel_ext, int nrel)
{
	bool		applied = false;

	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {
		.update_scopes = new_ref, .nupdate_scopes = 1,
		.expect_scopes = old_ref, .scope_applied = &applied,
		.release = rel_ext, .nrelease = nrel
	});
	if (!applied && (new_ref->flags & SIFT_SCOPEREF_LINEAGE))
		sift_f2s_release_made_quiet(rel, new_ref, 1);
	sift_f2s_unnamed_named(rel);
}

static bool
collect_named_gens_guarded(Relation rel, SiftU64Set *named)
{
	volatile bool all_ok = false;

	sift_u64set_init(named, 64);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		all_ok = collect_named_gens(rel, named);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return all_ok;
}

void
sift_f2s_lineage_prune(Relation rel)
{
	SiftColMetaPageData meta;
	SiftManifestScopeRef old_ref;
	SiftLineageLog log = {0};
	SiftU64Set	named = {0};
	bool	   *keep;
	int			nkeep = 0;
	uint64		min_ack = UINT64_MAX;
	uint64		min_preagg_ver = UINT64_MAX;
	bool		all_ok = false;
	volatile bool locked = false;
	MemoryContext cx,
				old_cx;

	if (sift_f2s_lineage_has_consumers(rel))
		return;
	meta = sift_col_meta_read(rel);
	if (!find_lineage_ref(rel, &meta, &old_ref))
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lineage prune");
	old_cx = MemoryContextSwitchTo(cx);
	PG_TRY();
	{
		SiftTransformRootView rv = {0};
		bool		is_xform = sift_transform_read_root(rel, &rv);

		if (is_xform)
		{
			sift_transform_root_free(&rv);
			/* Probe derived children before acquiring SIFT_F2_LINEAGE_LOCK_BLKNO. */
			min_preagg_ver = min_preagg_synced_version(rel, &min_ack);
		}
		all_ok = collect_named_gens_guarded(rel, &named);
		if (all_ok && (locked = ConditionalLockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock)))
		{
			if (!sift_f2s_lineage_has_consumers(rel) && sift_transform_read_root(rel, &rv))
			{
				sift_transform_root_free(&rv);
				sift_transform_prune(rel, &named, min_preagg_ver, min_ack);
			}
			else if (!sift_f2s_lineage_has_consumers(rel) && sift_f2s_lineage_read(rel, &log) && log.hdr.nevents > 0)
			{
				keep = palloc0(log.hdr.nevents * sizeof(bool));
				for (uint16 i = 0; i < log.hdr.nevents; i++)
				{
					const SiftLineageEvent *ev = &log.events[i];

					for (uint16 j = 0; j < ev->hdr.nold && !keep[i]; j++)
						keep[i] = sift_u64set_has(&named, ev->old_parts[j].part_gen);
					if (keep[i])
						for (uint16 j = 0; j < ev->hdr.nnew; j++)
							(void) sift_u64set_add(&named, ev->new_parts[j].part_gen);
				}
				for (uint16 i = 0; i < log.hdr.nevents; i++)
					nkeep += keep[i];
				if (nkeep < log.hdr.nevents)
				{
					SiftPart   *old_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
					int			nrel = 0;
					SiftExtent *rel_ext = sift_part_blocks(old_part, &nrel);
					SiftManifestScopeRef new_ref = {.scope_ord = SIFT_SCOPE_LINEAGE_ORD, .header_blk = InvalidBlockNumber};

					if (nkeep > 0)
					{
						SiftLineageLogHdr hdr = log.hdr;
						SiftLineageEvent *kept = palloc(nkeep * sizeof(SiftLineageEvent));
						int			k = 0;

						for (uint16 i = 0; i < log.hdr.nevents; i++)
							if (keep[i])
								kept[k++] = log.events[i];
						hdr.nevents = (uint16) nkeep;
						new_ref = write_lineage_log(rel, &hdr, kept, nkeep);
					}
					sift_f2s_commit_lineage_cas(rel, &new_ref, &old_ref, rel_ext, nrel);
				}
			}
		}
	}
	PG_FINALLY();
	{
		sift_f2s_lineage_free(&log);
		sift_u64set_free(&named);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		if (locked)
			UnlockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
	}
	PG_END_TRY();
}
