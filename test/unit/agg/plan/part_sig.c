/*
 * agg/plan/part_sig.c - unit+ASan test for build_source_sig() in agg/plan/part.c (T4-14):
 * verifies JSONB leaf schema, scope layout, and indexprs/indpred fingerprints produce
 * non-empty cacheable signatures without false collisions or location-driven false misses.
 */
#include "postgres.h"

#include <string.h>

#include "catalog/pg_type_d.h"

#include "host_pg/agg_plan_pl_part.c"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static bool stub_scope_readable = true;
static int	stub_scope_nscopes = 1;
static SiftScopeLayout stub_scope_layout;

static bool
mock_scope_readable(Relation rel)
{
	(void) rel;
	return stub_scope_readable;
}

static int
mock_scope_nscopes(Relation rel)
{
	(void) rel;
	return stub_scope_nscopes;
}

static bool
mock_scope_layout(Relation rel, int ord, SiftScopeLayout *out)
{
	(void) rel;
	(void) ord;
	*out = stub_scope_layout;
	return true;
}

static const SiftScopeOps mock_scope_ops = {
	.readable = mock_scope_readable,
	.nscopes = mock_scope_nscopes,
	.layout = mock_scope_layout,
};

static const SiftStoreOps mock_store_ops = {
	.scope = &mock_scope_ops,
};

/* Minimal TupleDesc builder (pgshim-backed) */
static TupleDesc
make_desc(int natts, const Oid *types)
{
	TupleDesc	desc = palloc0(4096);

	desc->natts = natts;
	for (int i = 0; i < natts; i++)
	{
		TupleDescAttr(desc, i)->atttypid = types[i];
		TupleDescAttr(desc, i)->atttypmod = -1;
	}
	return desc;
}

static bool
sig_equal(const StringInfoData *a, const StringInfoData *b)
{
	return a->len == b->len && (a->len == 0 || memcmp(a->data, b->data, a->len) == 0);
}

static void
test_jsonb_leaf_signature(void)
{
	Oid			types[2] = {INT4OID, JSONBOID};
	TupleDesc	desc = make_desc(2, types);
	RelationData rel = {.rd_att = desc};
	SiftColDef	defs_a[2] = {
		{.id = 0,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.attno = 1,.type = SIFT_COLT_INT4,.path = ""},
		{.id = 1,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.attno = 2,.type = SIFT_COLT_INT4,.path = "doc.k",.name = "k"},
	};
	SiftColDef	defs_b[2] = {
		{.id = 0,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.attno = 1,.type = SIFT_COLT_INT4,.path = ""},
		{.id = 1,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.attno = 2,.type = SIFT_COLT_INT4,.path = "doc.k",.name = "other"},
	};
	SiftColSchema *sa = sift_cschema_create(CurrentMemoryContext, defs_a, 2);
	SiftColSchema *sb = sift_cschema_create(CurrentMemoryContext, defs_b, 2);
	int			keys[2] = {1, 2};
	Oid			opf[2] = {1976, 4033};
	Oid			opc[2] = {INT4OID, JSONBOID};
	Oid			coll[2] = {0, 0};
	IndexOptInfo ix = {.ncolumns = 2,.nkeycolumns = 2,.indexkeys = keys,.opfamily = opf,.opcintype = opc,.indexcollations = coll};
	int			att_first[3] = {-1, 0, 1};
	int			att_nleaves_a[3] = {0, 1, 1};
	int			att_nleaves_b[3] = {0, 1, 0};
	SiftCellKind kinds_a[2] = {(SiftCellKind) 1, (SiftCellKind) 1};
	SiftCellKind kinds_b[2] = {(SiftCellKind) 1, (SiftCellKind) 2};
	uint8		hints[2] = {0, 1};
	AggPlan		pa = {.ops = &mock_store_ops,.index = &ix,.sch = {.natts = 2,.has_jsonb = true,.leaves = sa,.att_first = att_first,.att_nleaves = att_nleaves_a,.leaf_kinds = kinds_a,.leaf_hints = hints}};
	AggPlan		pb = pa;
	StringInfoData sig_a = {0},
				sig_a2 = {0},
				sig_name = {0},
				sig_kind = {0},
				sig_nleaves = {0};

	build_source_sig(&pa, &rel, &sig_a);
	build_source_sig(&pa, &rel, &sig_a2);
	SIFT_CHECKF(sig_a.len > 0, "JSONB partition signature must be non-empty (got len=%d)", sig_a.len);
	SIFT_CHECK(sig_equal(&sig_a, &sig_a2));

	/* Different leaf name must not collide */
	pb.sch.leaves = sb;
	build_source_sig(&pb, &rel, &sig_name);
	SIFT_CHECK(sig_name.len > 0 && !sig_equal(&sig_a, &sig_name));

	/* Different leaf_kinds must not collide */
	pb = pa;
	pb.sch.leaf_kinds = kinds_b;
	build_source_sig(&pb, &rel, &sig_kind);
	SIFT_CHECK(sig_kind.len > 0 && !sig_equal(&sig_a, &sig_kind));

	/* Different att_nleaves must not collide */
	pb = pa;
	pb.sch.att_nleaves = att_nleaves_b;
	build_source_sig(&pb, &rel, &sig_nleaves);
	SIFT_CHECK(sig_nleaves.len > 0 && !sig_equal(&sig_a, &sig_nleaves));

	pgshim_reset();
}

static void
test_scope_and_pred_signature(void)
{
	Oid			types[2] = {INT4OID, INT4OID};
	TupleDesc	desc = make_desc(2, types);
	RelationData rel = {.rd_att = desc};
	SiftColDef	defs[2] = {
		{.id = 0,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.flags = SIFT_COLD_SCOPE,.attno = 1,.type = SIFT_COLT_INT4,.path = ""},
		{.id = 1,.parent = -1,.kind = SIFT_COLK_SCALAR,.store = SIFT_COLS_INT,.attno = 2,.type = SIFT_COLT_INT4,.path = ""},
	};
	SiftColSchema *sc = sift_cschema_create(CurrentMemoryContext, defs, 2);
	int			keys[2] = {1, 2};
	Oid			opf[2] = {1976, 1976};
	Oid			opc[2] = {INT4OID, INT4OID};
	Oid			coll[2] = {0, 0};
	Var			v1 = {.xpr.type = T_Var,.varno = 1,.varattno = 2,.vartype = INT4OID,.location = 10};
	Var			v2 = {.xpr.type = T_Var,.varno = 1,.varattno = 2,.vartype = INT4OID,.location = 99};
	Const		c1 = {.xpr.type = T_Const,.consttype = INT4OID,.constlen = 4,.constbyval = true,.constvalue = Int32GetDatum(0),.location = 15};
	Const		c2 = {.xpr.type = T_Const,.consttype = INT4OID,.constlen = 4,.constbyval = true,.constvalue = Int32GetDatum(10),.location = 15};
	ListCell	args1_cells[2] = {{.ptr_value = &v1}, {.ptr_value = &c1}};
	ListCell	args2_cells[2] = {{.ptr_value = &v2}, {.ptr_value = &c1}};
	ListCell	args3_cells[2] = {{.ptr_value = &v1}, {.ptr_value = &c2}};
	List		args1 = {.type = T_List,.length = 2,.max_length = 2,.elements = args1_cells};
	List		args2 = {.type = T_List,.length = 2,.max_length = 2,.elements = args2_cells};
	List		args3 = {.type = T_List,.length = 2,.max_length = 2,.elements = args3_cells};
	OpExpr		op1 = {.xpr.type = T_OpExpr,.opno = 521,.args = &args1,.location = 12};
	OpExpr		op2 = {.xpr.type = T_OpExpr,.opno = 521,.args = &args2,.location = 101};
	OpExpr		op3 = {.xpr.type = T_OpExpr,.opno = 521,.args = &args3,.location = 12};
	ListCell	pred1_cell[1] = {{.ptr_value = &op1}};
	ListCell	pred2_cell[1] = {{.ptr_value = &op2}};
	ListCell	pred3_cell[1] = {{.ptr_value = &op3}};
	List		pred1 = {.type = T_List,.length = 1,.max_length = 1,.elements = pred1_cell};
	List		pred2 = {.type = T_List,.length = 1,.max_length = 1,.elements = pred2_cell};
	List		pred3 = {.type = T_List,.length = 1,.max_length = 1,.elements = pred3_cell};
	IndexOptInfo ix1 = {.ncolumns = 2,.nkeycolumns = 2,.indexkeys = keys,.opfamily = opf,.opcintype = opc,.indexcollations = coll,.indpred = &pred1,.predOK = true};
	IndexOptInfo ix2 = ix1;
	IndexOptInfo ix3 = ix1;
	AggPlan		p = {.ops = &mock_store_ops,.index = &ix1,.sch = {.natts = 2,.leaves = sc}};
	StringInfoData sig1 = {0},
				sig2 = {0},
				sig3 = {0},
				sig_scope_diff = {0};

	ix2.indpred = &pred2;
	ix3.indpred = &pred3;

	memset(&stub_scope_layout, 0, sizeof(stub_scope_layout));
	stub_scope_readable = true;
	stub_scope_nscopes = 1;
	stub_scope_layout.member_col = 1;
	stub_scope_layout.nmeas = 1;
	stub_scope_layout.meas_col[0] = 2;

	/* Scoped + indpred produces non-empty sig; different parse locations produce identical sig */
	build_source_sig(&p, &rel, &sig1);
	p.index = &ix2;
	build_source_sig(&p, &rel, &sig2);
	SIFT_CHECKF(sig1.len > 0, "scoped+indpred signature must be non-empty (got len=%d)", sig1.len);
	SIFT_CHECKF(sig_equal(&sig1, &sig2), "different parse locations must not cause signature miss");

	/* Different predicate constant produces different sig */
	p.index = &ix3;
	build_source_sig(&p, &rel, &sig3);
	SIFT_CHECKF(sig3.len > 0 && !sig_equal(&sig1, &sig3), "different indpred must not collide");

	/* Different scope layout produces different sig */
	p.index = &ix1;
	stub_scope_layout.meas_col[0] = 1;
	build_source_sig(&p, &rel, &sig_scope_diff);
	SIFT_CHECKF(sig_scope_diff.len > 0 && !sig_equal(&sig1, &sig_scope_diff), "different scope layout must not collide");

	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_jsonb_leaf_signature();
	test_scope_and_pred_signature();
	return sift_check_summary();
}
