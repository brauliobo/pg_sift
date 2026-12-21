/* Plane-span validation for Format 2 scope chunk streams. */
#include "postgres.h"

#include "col/f2/scope/chunk_tree.h"
#include "core/bounds.h"

bool
sift_scope_spans_valid(const ScopePlaneSpan *spans, uint32 nspans, uint64 rawlen)
{
	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == 0 || !sift_range_within(spans[i].off, (uint64) spans[i].nrec * spans[i].width, rawlen))
			return false;
	return true;
}
