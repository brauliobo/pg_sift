/*
 * col/f2/gbuf/pin.c - ResourceOwner holds for Format 2.0 part pins and granule buffers (col/f2/gbuf/gbuf.h).
 */
#include "postgres.h"

#include "utils/resowner.h"

#include "col/f2/gbuf/gbuf.h"

static void
pin_hold_gone(Datum res)
{
	sift_f2_pin_release((SiftF2PartPin *) DatumGetPointer(res));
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
	sift_f2_gbuf_unref((SiftF2GranuleBuf *) DatumGetPointer(res));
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
	ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(gb), &gbuf_hold_desc);
	sift_f2_gbuf_unref(gb);
}
