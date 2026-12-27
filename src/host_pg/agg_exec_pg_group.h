#ifndef SIFT_AGG_EXEC_PG_GROUP_H
#define SIFT_AGG_EXEC_PG_GROUP_H

typedef struct FirstPgState {
	TupleDesc	desc;
	FmgrInfo	hashfn[SIFT_AGG_FIRST_MAX_COLS];
	FmgrInfo	eqfn[SIFT_AGG_FIRST_MAX_COLS];
	SortSupportData ss[SIFT_AGG_FIRST_MAX_COLS];
	TupleTableSlot *held, *spilled;
	TupleDesc	sdesc;
	TupleTableSlot *sput, *sget;
	MemoryContext row_cx;
} FirstPgState;
typedef struct R3HashRow {
	MinimalTuple tuple;
	uint64		hash;
	bool		matched;
	int64		next;
	Datum	   *key;
	bool	   *isnull;
} R3HashRow;
typedef struct R3TwoHashPg {
	ExprState **cell_key, **spine_key;
	FmgrInfo   *eq, *spine_eq, *cell_hash, *spine_hash;
	ExprState  *match;
	ExprContext *econtext;
} R3TwoHashPg;
typedef struct R3TwoHash {
	int			nkeys;
	R3TwoHashPg *pg_keys;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;
	bool	   *key_byval;
	Oid		   *spine_typid;
	int16	   *cell_len;
	bool	   *cell_byval;
	bool		left, allow_spill, unique_keys, has_match;
	TupleTableSlot *slot;
	R3HashRow  *row;
	int64		nrows;
	Size		bytes;
	uint64		budget;
	MemoryContext cx, rows_cx, eval_cx, probe_cx;
	SiftSpillSet *spill, *cell_spill;
	uint32		nparts;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *cell_buf;
	uint32		cell_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int64	   *bucket;
	uint64		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint64		probe_hash;
	int64		at;
} R3TwoHash;

#endif
