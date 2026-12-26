/*
 * col/f2/scan/bridge_core.h - what a scan of an index of format major 2 decides from a TID bridge before it reads a column: whether a part, a granule or a slab holds a row of the bridge.
 * bridge.c binds it to the scan of f2_scan.c; the rules are here so that a program with no database can test them. Portable (core/host.h).
 *
 * The order of a scan with a bridge:
 *   1. a part whose key envelope misses the bridge is not opened (a remote part costs a round trip to open);
 *   2. the TID index of the part is loaded whenever there is a bridge, not only when a pending delete is (a part that no delete touched has the index too);
 *   3. a granule whose envelope, blocks or pages miss the bridge is not read;
 *   4. of a granule that is read, only the _tid chunk is decoded first: the dead rows leave, then the rows of the bridge, and when none is left no other chunk is loaded.
 * The addresses of a row are those the column delta chain gave it (col/f2/col_delta/idx.h), never the ones the part stored: a part or a granule with a moved row is judged on the rows' addresses.
 */
#ifndef SIFT_F2_SCAN_BRIDGE_CORE_H
#define SIFT_F2_SCAN_BRIDGE_CORE_H

#include "core/host.h"
#include "core/tidbridge.h"

typedef bool (*SiftBridgeDeadFn) (void *arg, uint64 tid);

/* The part carries a TID index that the scan needs: a pending delete names rows of it, or a bridge asks which granules hold its TIDs */
static inline bool
sift_f2_bridge_needs_tix(bool pending_deletes, const SiftTidBridge *br, bool tid_range)
{
	return pending_deletes || br != NULL || tid_range;
}

#endif							/* SIFT_F2_SCAN_BRIDGE_CORE_H */
