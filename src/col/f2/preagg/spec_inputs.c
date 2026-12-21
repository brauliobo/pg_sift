/*
 * col/f2/preagg/spec_inputs.c - input leaf tracking for sift_preagg index specs (col/f2/preagg/am.h).
 */
#include "postgres.h"

#include "col/f2/preagg/am.h"
#include "col/f2/store/schema.h"
#include "core/phase.h"

void
sift_preagg_spec_mark_inputs(SiftPreaggIndexSpec *s, const SiftDerivedBase *base)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, mark_inputs_visits, count));
	for (int k = 0; k < s->plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *c = &s->plan.cube[k];

		for (int i = 0; i < c->ndims; i++)
			if (c->dim_leaf[i] < s->plan.ncols)
				s->input_leaves = bms_add_member(s->input_leaves, c->dim_leaf[i]);
		for (int i = 0; i < c->nmeasures; i++) s->input_leaves = bms_add_member(s->input_leaves, c->meas_leaf[i]);
		for (int i = 0; i < c->ndistinct; i++) s->input_leaves = bms_add_member(s->input_leaves, c->dist_leaf[i]);
		for (int i = 0; i < c->nsketches; i++) s->input_leaves = bms_add_member(s->input_leaves, s->plan.sketches[k][i].leaf);
	}
	for (int bit = -1; (bit = bms_next_member(base->required, bit)) >= 0;)
	{
		const int first = base->leaf[bit + FirstLowInvalidHeapAttributeNumber];
		const int n = sift_f2_store_attr_leaves(base->store, base->store->leaf_attno[first]);
		s->input_leaves = bms_add_range(s->input_leaves, first, first + n - 1);
	}
	for (int leaf = -1; (leaf = bms_next_member(s->input_leaves, leaf)) >= 0;)
	{
		const int parent = base->store->schema->cols[leaf].parent;
		if (parent >= 0) s->input_leaves = bms_add_member(s->input_leaves, parent);
	}
}
