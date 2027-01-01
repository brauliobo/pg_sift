/* The macros and inline functions of PostgreSQL that src/pg ports, for tests/macros.rs to compare with. What they reach in the server is a stand-in that records its call. */
#include "../bindings/headers.h"
#include "../bindings/datum.inc"
#include "access/multixact.h"

#define C(ret, name, args, value) ret c_##name args; ret c_##name args { return value; }
#define CALL(...) do { uint64 now[] = {__VA_ARGS__}; memcpy(seen, now, sizeof(now)); } while (0)
#define P(pointer) ((uint64) (uintptr_t) (pointer))

extern uint64 seen[8];
uint64		seen[8];
char	   *BufferBlocks;
Block	   *LocalBufferBlockPointers;
TransactionId CheckXidAlive;
bool		bsysscan;
MemoryContext CurrentMemoryContext;

/* only a call below c_caught may raise, and none may count */
static sigjmp_buf *caught;
static uint64 report[4];
bool errstart(int level, const char *domain) { if (caught == NULL) abort(); report[0] = level, report[1] = P(domain); return true; }
bool errstart_cold(int level, const char *domain) { return errstart(level, domain); }
int errmsg_internal(const char *format,...) { va_list args; va_start(args, format); report[2] = P(format), report[3] = va_arg(args, int); va_end(args); return 0; }
void errfinish(const char *file, int line, const char *function) { CALL(12, report[0], report[1], report[2], report[3], file != NULL, function != NULL); siglongjmp(*caught, 1); }
extern bool c_caught(void (*call) (void));
bool c_caught(void (*call) (void))
{
	sigjmp_buf jump;

	caught = &jump;
	if (sigsetjmp(jump, 0) == 0)
		return call(), caught = NULL, false;
	return caught = NULL, true;
}
extern const char raised[];
const char raised[] = "attribute %d";
extern void c_raise(void);
void c_raise(void) { elog(ERROR, raised, 7); }

TupleDesc
CreateTemplateTupleDesc(int natts)
{
	static TupleDescData descriptor;

	descriptor.natts = natts;
	CALL(natts);
	return &descriptor;
}

#if PG_VERSION_NUM >= 190000
void
TupleDescFinalize(TupleDesc desc)
{
	seen[2] = seen[1];
	seen[3] = P(desc);
}
#endif

extern TupleDesc c_tuple_desc(int natts);
TupleDesc
c_tuple_desc(int natts)
{
	TupleDesc	desc = CreateTemplateTupleDesc(natts);

	seen[1] = P(desc);
#if PG_VERSION_NUM >= 190000
	TupleDescFinalize(desc);
#endif
	return desc;
}

void *palloc0(Size size) { CALL(1, size); return calloc(1, size); }
Datum nocachegetattr(HeapTuple tuple, int att, TupleDesc desc) { CALL(2, P(tuple), att, P(desc)); return 21; }
Datum getmissingattr(TupleDesc desc, int att, bool *isnull) { CALL(3, P(desc), att); *isnull = true; return 22; }
Datum heap_getsysattr(HeapTuple tuple, int att, TupleDesc desc, bool *isnull) { CALL(4, P(tuple), att, P(desc)); *isnull = false; return 23; }
#ifdef VersionedDatumOffsetNumber
extern uint64 datum_checks;
uint64		datum_checks;
C(uint16, datum_flag, (void), HEAP_IS_DATUM)
void heap_datum_check(HeapTupleHeader tuple, TupleDesc desc) { datum_checks++; }
#else
uint64		datum_checks;
C(uint16, datum_flag, (void), 0)
#endif

static void fill(TupleTableSlot *slot, int att) { CALL(5, P(slot), att); slot->tts_nvalid = att; }
static void materialize(TupleTableSlot *slot) { CALL(13, P(slot)); }
static const TupleTableSlotOps ops = {.getsomeattrs = fill, .materialize = materialize};
C(const void *, slot_ops, (void), &ops)
#if PG_VERSION_NUM < 190000
void slot_getsomeattrs_int(TupleTableSlot *slot, int att) { fill(slot, att); }
#endif

static TableScanDesc scan_begin(Relation rel, Snapshot snapshot, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc parallel, uint32 flags)
{ CALL(6, P(rel), P(snapshot), nkeys, P(key), P(parallel), flags); return (TableScanDesc) key; }
static void scan_end(TableScanDesc scan) { CALL(7, P(scan)); }
static bool scan_getnextslot(TableScanDesc scan, ScanDirection direction, TupleTableSlot *slot) { CALL(8, P(scan), (uint32) direction, P(slot)); return direction == ForwardScanDirection; }
static const TableAmRoutine table = {.scan_begin = scan_begin, .scan_end = scan_end, .scan_getnextslot = scan_getnextslot};
C(const void *, table_routine, (void), &table)
#if PG_VERSION_NUM >= 190000
C(TableScanDesc, table_beginscan, (Relation r, Snapshot s, int n, struct ScanKeyData *k), table_beginscan(r, s, n, k, SO_NONE))
void UnlockBuffer(Buffer buffer) { CALL(9, buffer); }
void LockBufferInternal(Buffer buffer, BufferLockMode mode) { CALL(10, buffer, mode); }
extern void c_LockBuffer(Buffer buffer, int mode);
void c_LockBuffer(Buffer buffer, int mode) { LockBuffer(buffer, mode); }
#else
C(TableScanDesc, table_beginscan, (Relation r, Snapshot s, int n, struct ScanKeyData *k), table_beginscan(r, s, n, k))
#endif
C(TableScanDesc, table_beginscan_strat, (Relation r, Snapshot s, int n, struct ScanKeyData *k, bool a, bool b), table_beginscan_strat(r, s, n, k, a, b))
extern void c_table_endscan(TableScanDesc scan);
void c_table_endscan(TableScanDesc scan) { table_endscan(scan); }
C(bool, table_scan_getnextslot, (TableScanDesc s, int d, TupleTableSlot *t), table_scan_getnextslot(s, d, t))
C(Datum, slot_getattr, (TupleTableSlot *s, int a, bool *n), slot_getattr(s, a, n))
extern void c_slot_getsomeattrs(TupleTableSlot *slot, int att);
void c_slot_getsomeattrs(TupleTableSlot *slot, int att) { slot_getsomeattrs(slot, att); }
extern void c_ExecMaterializeSlot(TupleTableSlot *slot);
void c_ExecMaterializeSlot(TupleTableSlot *slot) { ExecMaterializeSlot(slot); }

C(Datum, CharGetDatum, (char v), CharGetDatum(v))
C(Datum, Int16GetDatum, (int16 v), Int16GetDatum(v))
C(Datum, Int32GetDatum, (int32 v), Int32GetDatum(v))
C(Datum, ObjectIdGetDatum, (Oid v), ObjectIdGetDatum(v))
C(Datum, PointerGetDatum, (const void *v), PointerGetDatum(v))
C(char, DatumGetChar, (Datum v), DatumGetChar(v))
C(int16, DatumGetInt16, (Datum v), DatumGetInt16(v))
C(int32, DatumGetInt32, (Datum v), DatumGetInt32(v))
C(Oid, DatumGetObjectId, (Datum v), DatumGetObjectId(v))
C(void *, DatumGetPointer, (Datum v), DatumGetPointer(v))
C(Datum, fetch_att, (const void *p, bool byval, int len), fetch_att(p, byval, len))

C(bool, VARATT_IS_SHORT, (const void *p), VARATT_IS_SHORT(p))
C(bool, VARATT_IS_EXTERNAL, (const void *p), VARATT_IS_EXTERNAL(p))
C(uint32, VARTAG_EXTERNAL, (const void *p), VARTAG_EXTERNAL(p))
C(Size, VARSIZE, (const void *p), VARSIZE(p))
extern void c_SET_VARSIZE(void *p, Size size);
void c_SET_VARSIZE(void *p, Size size) { SET_VARSIZE(p, size); }
C(Size, VARSIZE_ANY, (const void *p), VARSIZE_ANY(p))
C(Size, VARSIZE_ANY_EXHDR, (const void *p), VARSIZE_ANY_EXHDR(p))
C(const void *, VARDATA_ANY, (const void *p), VARDATA_ANY(p))

extern void c_ItemPointerSet(ItemPointer tid, BlockNumber block, OffsetNumber offset);
void c_ItemPointerSet(ItemPointer tid, BlockNumber block, OffsetNumber offset) { ItemPointerSet(tid, block, offset); }
C(uint32, ItemIdGetLength, (ItemId i), ItemIdGetLength(i))
C(bool, ItemIdIsNormal, (ItemId i), ItemIdIsNormal(i))
C(OffsetNumber, PageGetMaxOffsetNumber, (Page p), PageGetMaxOffsetNumber(p))
C(ItemId, PageGetItemId, (Page p, OffsetNumber o), PageGetItemId(p, o))
C(void *, PageGetItem, (Page p, ItemId i), PageGetItem(p, i))
C(Page, BufferGetPage, (Buffer b), BufferGetPage(b))
#if PG_VERSION_NUM >= 190000
C(bool, MultiXactIdPrecedes, (MultiXactId a, MultiXactId b), MultiXactIdPrecedes(a, b))
#endif
C(BlockNumber, RelationGetNumberOfBlocks, (Relation r), RelationGetNumberOfBlocks(r))
BlockNumber RelationGetNumberOfBlocksInFork(Relation rel, ForkNumber fork) { CALL(11, P(rel), fork); return 77; }

C(void *, TupleDescAttr, (TupleDesc d, int i), TupleDescAttr(d, i))
#if PG_VERSION_NUM >= 180000
C(void *, TupleDescCompactAttr, (TupleDesc d, int i), TupleDescCompactAttr(d, i))
#endif
C(bool, att_isnull, (int i, const uint8 *b), att_isnull(i, b))
C(int, HeapTupleHeaderGetNatts, (HeapTupleHeader t), HeapTupleHeaderGetNatts(t))
C(void *, GETSTRUCT, (HeapTuple t), GETSTRUCT(t))
C(Datum, heap_getattr, (HeapTuple t, int a, TupleDesc d, bool *n), heap_getattr(t, a, d, n))

C(Oid, RelationGetRelid, (Relation r), RelationGetRelid(r))
C(TupleDesc, RelationGetDescr, (Relation r), RelationGetDescr(r))
C(const char *, RelationGetRelationName, (Relation r), RelationGetRelationName(r))
C(int, RelationGetNumberOfAttributes, (Relation r), RelationGetNumberOfAttributes(r))
C(Datum, PG_GETARG_DATUM, (FunctionCallInfo fcinfo, int n), PG_GETARG_DATUM(n))

extern void c_vacuum_delay(void);
#if PG_VERSION_NUM >= 180000
void vacuum_delay_point(bool is_analyze) { CALL(13, is_analyze); }
void c_vacuum_delay(void) { vacuum_delay_point(false); }
#else
void vacuum_delay_point(void) { CALL(13); }
void c_vacuum_delay(void) { vacuum_delay_point(); }
#endif

C(int, list_length, (const List *l), list_length(l))
C(void *, list_nth_cell, (const List *l, int n), list_nth_cell(l, n))
C(void *, lfirst, (ListCell *c), lfirst(c))
C(int, lfirst_int, (ListCell *c), lfirst_int(c))
C(uint64, foreach_oid, (const List *l), ({ uint64 sum = 0; ListCell *c; foreach(c, l) sum = sum * 31 + lfirst_oid(c); sum; }))
C(uint32, nodeTag, (const void *n), nodeTag(n))
C(bool, IsA, (const void *n), n != NULL && IsA(n, Const))
C(void *, makeNode_Const, (void), makeNode(Const))
C(void *, makeNode_Query, (void), makeNode(Query))
C(void *, makeNode_CustomPath, (void), makeNode(CustomPath))
C(void *, makeNode_IndexAmRoutine, (void), makeNode(IndexAmRoutine))
C(uint64, foreach, (const List *l), ({ uint64 sum = 0; ListCell *c; foreach(c, l) sum = sum * 31 + P(lfirst(c)); sum; }))
