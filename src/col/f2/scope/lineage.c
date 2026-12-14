/*
 * col/f2/scope/lineage.c - durable compaction lineage log and metadata-only scope handoff.
 */
#include "postgres.h"

#include "access/table.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"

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
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/part_lock.h"
#include "core/steps.h"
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

static bool
parse_lineage_bytes(char *raw, uint64 len, SiftLineageLog *log)
{
	uint64		off = sizeof(SiftLineageLogHdr);

	memset(log, 0, sizeof(*log));
	if (len < sizeof(SiftLineageLogHdr))
		return false;
	memcpy(&log->hdr, raw, sizeof(log->hdr));
	if (log->hdr.magic != SIFT_LINEAGE_MAGIC || log->hdr.version != SIFT_LINEAGE_VERSION ||
		log->hdr.nevents > SIFT_LINEAGE_MAX_EVENTS)
		return false;
	log->raw = raw;
	if (log->hdr.nevents == 0)
		return true;
	log->events = palloc0(log->hdr.nevents * sizeof(SiftLineageEvent));
	for (uint16 i = 0; i < log->hdr.nevents; i++)
	{
		SiftLineageEvent *ev = &log->events[i];
		uint64		need;

		if (off + sizeof(ev->hdr) > len)
			return false;
		memcpy(&ev->hdr, raw + off, sizeof(ev->hdr));
		off += sizeof(ev->hdr);
		need = (uint64) ev->hdr.nold * sizeof(SiftLineagePartRef) +
			(uint64) ev->hdr.nnew * sizeof(SiftLineagePartRef) +
			(uint64) ev->hdr.nmap * sizeof(SiftLineageGranMap) +
			(uint64) (ev->hdr.nfolded_del + ev->hdr.nfolded_upd) * sizeof(SiftLineageFoldedRow);
		if (off + need > len)
			return false;
		ev->old_parts = ev->hdr.nold > 0 ? (SiftLineagePartRef *) (raw + off) : NULL;
		off += (uint64) ev->hdr.nold * sizeof(SiftLineagePartRef);
		ev->new_parts = ev->hdr.nnew > 0 ? (SiftLineagePartRef *) (raw + off) : NULL;
		off += (uint64) ev->hdr.nnew * sizeof(SiftLineagePartRef);
		ev->gran_map = ev->hdr.nmap > 0 ? (SiftLineageGranMap *) (raw + off) : NULL;
		off += (uint64) ev->hdr.nmap * sizeof(SiftLineageGranMap);
		ev->folded = (ev->hdr.nfolded_del + ev->hdr.nfolded_upd) > 0 ? (SiftLineageFoldedRow *) (raw + off) : NULL;
		off += (uint64) (ev->hdr.nfolded_del + ev->hdr.nfolded_upd) * sizeof(SiftLineageFoldedRow);
	}
	return true;
}

bool
sift_f2s_lineage_read(Relation rel, SiftLineageLog *log)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef ref;
	SiftPart   *part;
	uint64		len = 0;
	char	   *raw;

	memset(log, 0, sizeof(*log));
	if (!find_lineage_ref(rel, &meta, &ref))
		return false;
	part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
	raw = sift_part_read_section(rel, part, SEC_SCOPE_LINEAGE, &len);
	if (raw == NULL)
		return false;
	if (!parse_lineage_bytes(raw, len, log))
	{
		if (log->events != NULL)
			pfree(log->events);
		pfree(raw);
		memset(log, 0, sizeof(*log));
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

static int
desc_by_key_cmp(const void *a, const void *b)
{
	const SiftPartDesc *x = *(const SiftPartDesc *const *) a;
	const SiftPartDesc *y = *(const SiftPartDesc *const *) b;

	return memcmp(x->key_lo, y->key_lo, SIFT_BOUND_BYTES);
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
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef old_ref = {0};
	SiftLineageLog prev = {0};
	SiftLineageLogHdr next_hdr = {.magic = SIFT_LINEAGE_MAGIC, .version = SIFT_LINEAGE_VERSION, .next_seq = 1};
	SiftLineageEvent *all;
	SiftLineageEvent ev = {0};
	SiftLineagePartRef old_refs[SIFT_LINEAGE_MAX_OLD];
	SiftLineagePartRef new_refs[SIFT_LINEAGE_MAX_NEW];
	SiftLineageGranMap gmap[SIFT_LINEAGE_MAX_OLD];
	const SiftPartDesc *ordered[SIFT_LINEAGE_MAX_OLD];
	int			keep_from = 0,
				nkeep = 0;
	uint32		out_g = 0;

	if (nold <= 0 || nold > SIFT_LINEAGE_MAX_OLD || nnew > SIFT_LINEAGE_MAX_NEW)
		return prep;
	if (find_lineage_ref(rel, &meta, &old_ref))
	{
		SiftPart   *old_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
		uint64		len = 0;
		char	   *raw = sift_part_read_section(rel, old_part, SEC_SCOPE_LINEAGE, &len);

		prep.old_ext = sift_part_blocks(old_part, &prep.nold_ext);
		if (raw != NULL && !parse_lineage_bytes(raw, len, &prev))
		{
			prev.raw = raw;
			sift_f2s_lineage_free(&prev);
		}
		if (prev.hdr.next_seq > next_hdr.next_seq)
			next_hdr.next_seq = prev.hdr.next_seq;
	}

	for (int i = 0; i < nold; i++)
		ordered[i] = (const SiftPartDesc *) (inputs + i * stride);
	if (pure_granule_order && nold > 1)
		qsort(ordered, nold, sizeof(ordered[0]), desc_by_key_cmp);

	for (int i = 0; i < nold; i++)
	{
		old_refs[i] = (SiftLineagePartRef) {
			.part_gen = ordered[i]->part_gen,
			.ngranules = ordered[i]->ngranules,
			.nrows = ordered[i]->nrows,
			.ndead = ordered[i]->ndead
		};
	}
	for (int i = 0; i < nnew; i++)
	{
		new_refs[i] = (SiftLineagePartRef) {
			.part_gen = outputs[i].part_gen,
			.ngranules = outputs[i].ngranules,
			.nrows = outputs[i].nrows,
			.ndead = outputs[i].ndead
		};
	}

	ev.hdr.seq = next_hdr.next_seq++;
	ev.hdr.base_manifest_version = meta.manifest_version;
	ev.hdr.part_id = part_id;
	ev.hdr.nold = (uint16) nold;
	ev.hdr.nnew = (uint16) nnew;
	ev.old_parts = old_refs;
	ev.new_parts = new_refs;

	if (dead_dropped > 0 || aborted_dropped > 0)
		ev.hdr.flags |= SIFT_LINEAGE_F_FOLDED_DEL;
	if (folded_deltas)
		ev.hdr.flags |= SIFT_LINEAGE_F_FOLDED_DELTA;
	if (pure_granule_order && nnew == 1)
	{
		uint32		sum_g = 0;

		for (int i = 0; i < nold; i++)
			sum_g += old_refs[i].ngranules;
		if (sum_g == new_refs[0].ngranules && sum_g > 0)
		{
			for (int i = 0; i < nold; i++)
			{
				gmap[i] = (SiftLineageGranMap) {
					.old_gen = old_refs[i].part_gen,
					.old_granule = 0,
					.ngranules = old_refs[i].ngranules,
					.new_gen = new_refs[0].part_gen,
					.new_granule = out_g
				};
				out_g += old_refs[i].ngranules;
			}
			ev.hdr.nmap = (uint16) nold;
			ev.gran_map = gmap;
			ev.hdr.flags |= SIFT_LINEAGE_F_GRANULE_MAP;
			if (!(ev.hdr.flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA)))
				ev.hdr.flags |= SIFT_LINEAGE_F_PURE;
		}
	}
	if (fold_buf != NULL)
	{
		if (fold_buf->overflow)
			ev.hdr.flags |= SIFT_LINEAGE_F_OVERFLOW;
		else if (fold_buf->n > 0)
		{
			ev.hdr.nfolded_del = (uint16) fold_buf->ndel;
			ev.hdr.nfolded_upd = (uint16) fold_buf->nupd;
			ev.folded = fold_buf->rows;
		}
	}

	/* Skip persisting a lineage event that carries no handoff map or folded changes when no external consumer is pinned. */
	if (ev.hdr.flags == 0 && !sift_f2s_lineage_has_consumers(rel))
	{
		if (prep.old_ext != NULL)
			pfree(prep.old_ext);
		sift_f2s_lineage_free(&prev);
		return (SiftLineagePrepared) {0};
	}

	if (prev.hdr.nevents >= SIFT_LINEAGE_MAX_EVENTS)
		keep_from = prev.hdr.nevents - (SIFT_LINEAGE_MAX_EVENTS - 1);
	nkeep = prev.hdr.nevents - keep_from;
	next_hdr.nevents = (uint16) (nkeep + 1);
	all = palloc(next_hdr.nevents * sizeof(SiftLineageEvent));
	for (int i = 0; i < nkeep; i++)
		all[i] = prev.events[keep_from + i];
	all[nkeep] = ev;

	prep.ref = write_lineage_log(rel, &next_hdr, all, next_hdr.nevents);
	prep.active = true;
	pfree(all);
	sift_f2s_lineage_free(&prev);
	return prep;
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
	if (!prep->active)
		return;
	if (prep->nold_ext > 0)
	{
		*rel_ext = repalloc(*rel_ext, (*nrel + prep->nold_ext) * sizeof(SiftExtent));
		memcpy(*rel_ext + *nrel, prep->old_ext, prep->nold_ext * sizeof(SiftExtent));
		*nrel += prep->nold_ext;
	}
	edit->update_scopes = &prep->ref;
	edit->nupdate_scopes = 1;
	edit->release = *rel_ext;
	edit->nrelease = *nrel;
}

void
sift_f2s_lineage_abort(Relation rel, SiftLineagePrepared *prep)
{
	if (prep == NULL)
		return;
	if (prep->active)
	{
		SiftManifestScopeRef ref = prep->ref;

		sift_f2s_release_made_quiet(rel, &ref, 1);
		prep->active = false;
	}
	if (prep->old_ext != NULL)
	{
		pfree(prep->old_ext);
		prep->old_ext = NULL;
		prep->nold_ext = 0;
	}
}

bool
sift_f2s_lineage_has_folded(Relation rel, const uint64 *retired, uint32 nretired, uint64 *rows)
{
	SiftLineageLog log;
	bool		folded = false;

	if (nretired == 0 || !sift_f2s_lineage_read(rel, &log))
		return false;
	for (uint16 i = 0; i < log.hdr.nevents && (rows != NULL || !folded); i++)
	{
		const SiftLineageEvent *ev = &log.events[i];

		bool matched = false;

		if (!(ev->hdr.flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW)))
			continue;
		for (uint16 j = 0; j < ev->hdr.nold && !matched; j++)
			for (uint32 k = 0; k < nretired && !matched; k++)
				if (ev->old_parts[j].part_gen == retired[k])
					matched = true;
		if (matched)
		{
			folded = true;
			if (rows != NULL)
				*rows += ev->hdr.nfolded_del + ev->hdr.nfolded_upd;
		}
	}
	sift_f2s_lineage_free(&log);
	return folded;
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

List *
sift_f2s_scope_dependents(Relation rel)
{
	const Oid	base = RelationGetRelid(rel);
	const Oid	am = sift_catalog()->scope_am;
	Relation	heap = rel;
	List	   *oids;
	List	   *scopes = NIL;

	if (rel->rd_index != NULL)
		heap = table_open(sift_rel_must_exist(rel->rd_index->indrelid), AccessShareLock);
	oids = RelationGetIndexList(heap);

	SIFT_LINEAR_WALK(walk, list_length(oids));

	foreach_oid(oid, oids)
	{
		SIFT_WALK_STEP(walk);
		if (sift_relid_relam(oid) == am && sift_derived_base_oid(heap, oid) == base)
			scopes = lappend_oid(scopes, oid);
	}
	list_free(oids);
	if (heap != rel)
		table_close(heap, AccessShareLock);
	return scopes;
}

static void
visit_derived(Relation base, Oid oid, void (*fn) (const SiftScopeMeta *, void *), void *arg)
{
	Relation	index = try_index_open(oid, AccessShareLock);

	if (index == NULL)
		return;
	sift_horizon_vacuum_read_begin(index);
	PG_TRY();
	{
		SiftScopeStorage storage = {.base = base, .summaries = index};
		SiftScopeMeta summary;

		if (sift_index_ready(index) && sift_scope_storage_open(&storage, 0, &summary, SIFT_SMETA_OPEN_LAZY_TOPK))
		{
			fn(&summary, arg);
			sift_scope_meta_close(&summary);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(index);
		index_close(index, AccessShareLock);
	}
	PG_END_TRY();
}

void
sift_f2s_foreach_summary(Relation rel, void (*fn) (const SiftScopeMeta *, void *), void *arg)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &n);
	List	   *deps;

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
		visit_derived(rel, oid, fn, arg);
	}
	list_free(deps);
}

static void
collect_summary_cb(const SiftScopeMeta *summary, void *arg)
{
	collect_summary_gens(summary, (SiftU64Set *) arg);
}

static void
collect_named_gens(Relation rel, SiftU64Set *named)
{
	sift_f2s_foreach_summary(rel, collect_summary_cb, named);
}

void
sift_f2s_lineage_prune(Relation rel)
{
	SiftColMetaPageData meta;
	SiftManifestScopeRef old_ref;
	SiftLineageLog log = {0};
	SiftU64Set	named;
	bool	   *keep;
	int			nkeep = 0;
	MemoryContext cx,
				old_cx;

	if (sift_f2s_lineage_has_consumers(rel))
		return;
	meta = sift_col_meta_read(rel);
	if (!find_lineage_ref(rel, &meta, &old_ref))
		return;
	if (!ConditionalLockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock))
		return;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift lineage prune");
	old_cx = MemoryContextSwitchTo(cx);
	PG_TRY();
	{
		if (!sift_f2s_lineage_has_consumers(rel) && sift_f2s_lineage_read(rel, &log) && log.hdr.nevents > 0)
		{
			sift_u64set_init(&named, 64);
			sift_horizon_vacuum_read_begin(rel);
			PG_TRY(_read);
			{
				collect_named_gens(rel, &named);
			}
			PG_FINALLY(_read);
			{
				sift_horizon_vacuum_read_end(rel);
			}
			PG_END_TRY(_read);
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
				volatile bool applied = false;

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
				(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {
					.update_scopes = &new_ref, .nupdate_scopes = 1,
					.expect_scopes = &old_ref, .scope_applied = &applied,
					.release = rel_ext, .nrelease = nrel
				});
				if (!applied && (new_ref.flags & SIFT_SCOPEREF_LINEAGE))
					sift_f2s_release_made_quiet(rel, &new_ref, 1);
			}
			sift_u64set_free(&named);
		}
	}
	PG_FINALLY();
	{
		sift_f2s_lineage_free(&log);
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(cx);
		UnlockPage(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
	}
	PG_END_TRY();
}
