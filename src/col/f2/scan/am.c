/* Index AM beginscan/rescan entry points for sift_col format major 2. */
#include "postgres.h"

#include "access/relscan.h"
#include "utils/memutils.h"

#include "col/f2/scan/ord_int.h"
#include "col/f2/view.h"
#include "core/memtrack.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"

IndexScanDesc
sift_f2_ambeginscan(Relation index, int nkeys, int norderbys)
{
	IndexScanDesc scan = RelationGetIndexScan(index, nkeys, norderbys);
	F2Scan	   *s = palloc0(sizeof(F2Scan));
	bool		ordered,
				ordpair;

	sift_quarantine_net(index, sift_meta_peek_format(index).flags);
	SIFT_COL_OPEN_GATE();
	s->hdr.ops = &sift_col_v2_ops;
	s->cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift f2 scan");
	scan->opaque = s;
	scan->xs_hitupdesc = s->itupdesc = RelationGetDescr(index);
	s->project = sift_col_ioss_take(index, &ordered, &ordpair, &s->want);
	return scan;
}

void
sift_f2_amrescan(IndexScanDesc scan, ScanKey scankey, int nscankeys, ScanKey orderbys, int norderbys)
{
	F2Scan	   *s = scan->opaque;

	if (sift_f2_rescan_replay(scan, s, scankey, nscankeys, norderbys))
		return;
	if (nscankeys > 0)
		memcpy(scan->keyData, scankey, nscankeys * sizeof(ScanKeyData));
	sift_f2_scan_sort_end(s);
	MemoryContextReset(s->cx);
	*s = (F2Scan) {.hdr = s->hdr,.cx = s->cx,.itupdesc = s->itupdesc,.want = s->want,.project = s->project,
				   .ord_off = s->ord_off,.rescans = s->rescans + 1,.rescan = s->rescan};
}
