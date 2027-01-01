use crate::abi_readers::{part_hdr_dims, read_zone_at};
use crate::preagg::dist::sift_agg_preagg_read_zones;
use core::ffi::c_int;
use core::ptr;
use sift_f2_part::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_host::SiftError;
use sift_pg_f2_storage::consts::{SEC_ZONES, SIFT_SEC_FLAG_INLINE};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::part::base::api::sift_part_section;

const MAX_BYTES: u64 = 64 * 1024;

/// Integer zones of the last two columns asked in the current part.
#[derive(Copy, Clone, Debug)]
pub struct ZoneCache {
    leaf: [c_int; 2],
    zones: [*const SiftZone; 2],
    loaded: usize,
}
impl ZoneCache {
    pub(crate) fn clear(&mut self) {
        *self = Self { leaf: [-1; 2], zones: [ptr::null(); 2], loaded: 0 };
    }
    pub(crate) unsafe fn zone(
        &mut self,
        o: &GranuleOffer<'_>,
        phys: c_int,
        g: u32,
    ) -> Result<Option<SiftZone>, SiftError> {
        if phys < 0 || o.part().is_null() || !o.gd().is_some() {
            return Ok(None);
        }
        unsafe {
            let (_, ng) = part_hdr_dims(o.part().cast());
            if g >= ng {
                return Ok(None);
            }
            if let Some(i) = self.leaf[..self.loaded].iter().position(|&leaf| leaf == phys) {
                return Ok(self.at(i, g));
            }
            let Some(section) = sift_part_section(o.part(), SEC_ZONES).as_ref() else {
                return Ok(None);
            };
            if (section.flags & SIFT_SEC_FLAG_INLINE) != 0 {
                let mut zone = SiftZone::default();
                let found = read_zone_at(o.rel(), o.part().cast(), ptr::from_ref(section).cast(), phys, g, &mut zone)?;
                return Ok((found && is_integer(&zone)).then_some(zone));
            }
            if u64::from(ng) * size_of::<SiftZone>() as u64 > MAX_BYTES {
                return Ok(None);
            }
            let i = self.loaded.min(self.zones.len() - 1);
            self.zones[i] = sift_agg_preagg_read_zones(o, ptr::null_mut(), phys);
            self.leaf[i] = phys;
            self.loaded = i + 1;
            Ok(self.at(i, g))
        }
    }
    unsafe fn at(&self, i: usize, g: u32) -> Option<SiftZone> {
        if self.zones[i].is_null() {
            return None;
        }
        Some(unsafe { *self.zones[i].add(g as usize) }).filter(is_integer)
    }
    pub(crate) unsafe fn granules_overlap(&mut self, o: &GranuleOffer<'_>, phys: c_int) -> Result<bool, SiftError> {
        if o.part().is_null() {
            return Ok(false);
        }
        unsafe {
            let (_, ng) = part_hdr_dims(o.part().cast());
            if ng < 2 {
                return Ok(false);
            }
            let (Some(first), Some(last)) = (self.zone(o, phys, 0)?, self.zone(o, phys, ng - 1)?) else {
                return Ok(false);
            };
            Ok((first.min_bits as i64) <= (last.max_bits as i64) && (last.min_bits as i64) <= (first.max_bits as i64))
        }
    }
}
fn is_integer(zone: &SiftZone) -> bool {
    (zone.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}
