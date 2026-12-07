/*
 * col/f2/gbuf/pin.c - ResourceOwner holds for Format 2.0 part pins and granule buffers (col/f2/gbuf/gbuf.h).
 */
#include "postgres.h"

#include "access/xact.h"
#include "utils/resowner.h"

#include "col/f2/gbuf/gbuf.h"
#include "col/f2/gbuf/int.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/memtrack.h"

static void
pin_hold_gone(Datum res)
{
	SiftF2PartPin *pin = (SiftF2PartPin *) DatumGetPointer(res);

	pin->ext_holds--;
	sift_f2_pin_release(pin);
}

static const ResourceOwnerDesc pin_hold_desc = {
	.name = "sift f2 part pin reference",
	.release_phase = RESOURCE_RELEASE_AFTER_LOCKS,
	.release_priority = RELEASE_PRIO_FIRST,
	.ReleaseResource = pin_hold_gone
};

SiftF2PartPin *
sift_f2_pin_hold(SiftF2PartPin *pin)
{
	ResourceOwnerEnlarge(CurrentResourceOwner);
	pin->ext_holds++;
	ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(pin), &pin_hold_desc);
	return pin;
}

SiftF2PartPin *
sift_f2_pin_hold_ref(SiftF2PartPin *pin)
{
	ResourceOwnerEnlarge(CurrentResourceOwner);
	pin->refcnt++;
	return sift_f2_pin_hold(pin);
}

void
sift_f2_pin_disown(SiftF2PartPin *pin)
{
	pin->ext_holds--;
	ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(pin), &pin_hold_desc);
}

void
sift_f2_pin_unhold(SiftF2PartPin *pin)
{
	sift_f2_pin_disown(pin);
	sift_f2_pin_release(pin);
}

static void
gbuf_hold_gone(Datum res)
{
	SiftF2GranuleBuf *gb = (SiftF2GranuleBuf *) DatumGetPointer(res);

	gb->ext_holds--;
	sift_f2_gbuf_unref(gb);
}

static const ResourceOwnerDesc gbuf_hold_desc = {
	.name = "sift f2 granule reference",
	.release_phase = RESOURCE_RELEASE_AFTER_LOCKS,
	.release_priority = RELEASE_PRIO_FIRST,
	.ReleaseResource = gbuf_hold_gone
};

SiftF2GranuleBuf *
sift_f2_gbuf_hold(SiftF2GranuleBuf *gb)
{
	ResourceOwnerEnlarge(CurrentResourceOwner);
	gb->ext_holds++;
	ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(gb), &gbuf_hold_desc);
	return gb;
}

SiftF2GranuleBuf *
sift_f2_gbuf_hold_ref(SiftF2GranuleBuf *gb)
{
	ResourceOwnerEnlarge(CurrentResourceOwner);
	return sift_f2_gbuf_hold(sift_f2_gbuf_ref(gb));
}

void
sift_f2_gbuf_unhold(SiftF2GranuleBuf *gb)
{
	gb->ext_holds--;
	ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(gb), &gbuf_hold_desc);
	sift_f2_gbuf_unref(gb);
}

static dlist_head xact_gbufs = DLIST_STATIC_INIT(xact_gbufs);
static dlist_head xact_pins = DLIST_STATIC_INIT(xact_pins);
static bool xact_hooked;

static void
gbuf_xact_end(XactEvent event, void *arg pg_attribute_unused())
{
	dlist_mutable_iter it;

	if (!sift_xact_is_end(event))
		return;
	dlist_foreach_modify(it, &xact_gbufs)
	{
		SiftF2GranuleBuf *gb = dlist_container(SiftF2GranuleBuf, xact_node, it.cur);

		dlist_delete(&gb->xact_node);
		gb->on_xact_list = false;
	}
	dlist_foreach_modify(it, &xact_pins)
	{
		SiftF2PartPin *pin = dlist_container(SiftF2PartPin, xact_node, it.cur);

		dlist_delete(&pin->xact_node);
		pin->on_xact_list = false;
	}
}

static void
gbuf_subxact_end(SubXactEvent event, SubTransactionId mySubid, SubTransactionId parentSubid, void *arg pg_attribute_unused())
{
	dlist_mutable_iter it;

	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	dlist_foreach_modify(it, &xact_gbufs)
	{
		SiftF2GranuleBuf *gb = dlist_container(SiftF2GranuleBuf, xact_node, it.cur);

		if (gb->subid < mySubid)
			continue;
		if (event == SUBXACT_EVENT_COMMIT_SUB)
			gb->subid = parentSubid;
		else if (gb->ext_holds == 0)
		{
			Size		freed = sift_f2_gbuf_bytes(gb);

			dlist_delete(&gb->xact_node);
			gb->on_xact_list = false;
			sift_cache_delete_context(gb->cx);
			sift_mem_release_os(freed);
		}
	}
	dlist_foreach_modify(it, &xact_pins)
	{
		SiftF2PartPin *pin = dlist_container(SiftF2PartPin, xact_node, it.cur);

		if (pin->subid < mySubid)
			continue;
		if (event == SUBXACT_EVENT_COMMIT_SUB)
			pin->subid = parentSubid;
		else if (pin->ext_holds == 0)
		{
			dlist_delete(&pin->xact_node);
			pin->on_xact_list = false;
			sift_cache_delete_context(pin->cx);
		}
	}
}

static void
gbuf_ensure_subxact(void)
{
	sift_xact_touch();
	if (!xact_hooked)
	{
		sift_xact_callback(gbuf_xact_end, NULL);
		sift_subxact_callback(gbuf_subxact_end, NULL);
		xact_hooked = true;
	}
}

void
sift_f2_gbuf_track_xact(SiftF2GranuleBuf *gb)
{
	gbuf_ensure_subxact();
	gb->subid = GetCurrentSubTransactionId();
	if (!gb->on_xact_list)
	{
		gb->on_xact_list = true;
		dlist_push_tail(&xact_gbufs, &gb->xact_node);
	}
}

void
sift_f2_gbuf_untrack_xact(SiftF2GranuleBuf *gb)
{
	if (gb->on_xact_list)
	{
		dlist_delete(&gb->xact_node);
		gb->on_xact_list = false;
	}
}

void
sift_f2_pin_track_xact(SiftF2PartPin *pin)
{
	gbuf_ensure_subxact();
	pin->subid = GetCurrentSubTransactionId();
	if (!pin->on_xact_list)
	{
		pin->on_xact_list = true;
		dlist_push_tail(&xact_pins, &pin->xact_node);
	}
}

void
sift_f2_pin_untrack_xact(SiftF2PartPin *pin)
{
	if (pin->on_xact_list)
	{
		dlist_delete(&pin->xact_node);
		pin->on_xact_list = false;
	}
}
