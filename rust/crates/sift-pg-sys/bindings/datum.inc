/* heap_datum_check came with a minor release, and the library must load in servers before it */
void sift_shim_datum_check(HeapTupleHeader tuple, TupleDesc desc)
{
#ifdef VersionedDatumOffsetNumber
	StaticAssertStmt(VersionedDatumOffsetNumber == 0xfffc, "unexpected versioned datum offset");
	if (HeapTupleHeaderIsVersionedDatum(tuple))
		heap_datum_check(tuple, desc);
#endif
}
