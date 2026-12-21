/*
 * col/f2/derived/ledger_retain.c - retaining superseded source generation links in derived ledgers.
 */
#include "postgres.h"
#include "core/bounds.h"
#include "core/spool.h"
#include "core/u64set.h"
#include "utils/memutils.h"

#include "col/f2/compact/lineage.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/preagg/am.h"
#include "core/memtrack.h"

void
sift_derived_retain_superseded(Relation base_rel, const SiftDerivedLedger *previous, SiftDerivedBuild *build, SiftSpool *pending)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, retain_superseded_visits, count));
	SiftDerivedLedger *cur = &build->ledger;
	SiftU64Set	retain;
	SiftSpool  *merged;
	int			i = 0, j = 0, out_n = 0;
	SiftDerivedRecord a, b;
	bool		have_a = false, have_b = false;

	if (build->checked_missing_prev && !build->has_missing_prev) return;
	sift_u64set_init(&retain, 0);
	sift_spool_rewind(pending);
	for (uint64 d = 0; d < sift_spool_len(pending); d += sizeof(SiftDerivedSourcePart))
	{
		SiftDerivedSourcePart source;

		sift_spool_read(pending, &source, sizeof(source));
		MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift retain lineage");
		MemoryContext old = MemoryContextSwitchTo(tmp);
		SiftPart   *part = sift_part_open_desc(base_rel, &source.part, source.part_id);

		sift_compact_lineage_source_gens(base_rel, part, &retain);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(tmp);
	}
	if (retain.n == 0) return;
	if (cur->output == NULL)
	{
		SiftU64Set	have;

		sift_u64set_init(&have, (uint64) Max(cur->n, 1));
		for (int k = 0; k < cur->n; k++)
			sift_u64set_add(&have, cur->records[k].link.src_gen);
		for (int k = 0; k < previous->n; k++)
		{
			sift_derived_get(previous, k, &b);
			if (!sift_derived_is_synthetic_gen(b.link.src_gen) && sift_u64set_has(&retain, b.link.src_gen) &&
				!sift_u64set_has(&have, b.link.src_gen))
				b.link.flags |= SIFT_DERIVED_RETAINED, sift_derived_append_carried(build, &b);
		}
		sift_u64set_free(&have);
		sift_u64set_free(&retain);
		return;
	}
	merged = sift_spool_budget(build->budget / 16);
	sift_spool_rewind(cur->output->records);
	while (i < cur->n || have_b || j < previous->n)
	{
		if (!have_a && i < cur->n) { sift_spool_read(cur->output->records, &a, sizeof(a)); have_a = true; }
		while (!have_b && j < previous->n)
		{
			sift_derived_get(previous, j++, &b);
			if (!sift_derived_is_synthetic_gen(b.link.src_gen) && sift_u64set_has(&retain, b.link.src_gen))
				b.link.flags |= SIFT_DERIVED_RETAINED, have_b = true;
		}
		if (have_a && (!have_b || sift_derived_record_cmp(cur, &a, &b) <= 0))
		{
			if (have_b && a.link.src_gen == b.link.src_gen) have_b = false;
			sift_spool_write(merged, &a, sizeof(a));
			have_a = false; i++; out_n++;
		}
		else if (have_b)
		{
			sift_spool_write(merged, &b, sizeof(b));
			if (sift_derived_track_payload_gen(build, b.link.derived_gen))
				sift_derived_ledger_account_part(cur, &b, true);
			cur->output->lookup_refs |= (b.link.flags & SIFT_DERIVED_LOOKUP_REFS) != 0;
			cur->output->has_slices |= sift_derived_is_slice(&b);
			have_b = false; out_n++;
		}
	}
	sift_spool_close(cur->output->records);
	cur->output->records = merged;
	cur->n = out_n;
	sift_u64set_free(&retain);
}
