#pragma once

typedef struct SiftTestTable
{
	TupleDesc	desc;
	int			nkeys;
	AttrNumber	keys[INDEX_MAX_KEYS];
	int			nrows;
	HeapTuple  *rows;
} SiftTestTable;

extern SiftTestTable *sift_test_load_rows(MemoryContext cx, EState *estate, Oid indexoid);
extern const SiftStoreOps sift_test_bridge_ops;
extern SiftCardStatsView sift_test_card_view;
extern void sift_test_bridge_init(void);
