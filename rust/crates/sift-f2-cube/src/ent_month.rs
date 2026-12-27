//! `SEC_SCOPE_ENTITY_MONTH` (`0x040F`, `EMN2`) accumulator, hash-partitioned
//! spill/replay (`8cb9107053` 128-measure `SiftMeasMask`), dynamically sized
//! `EmCursor` merge (`327dc1106d`), day-mask legacy + wide (`day_mask_len == 255`)
//! codecs, and section reader matching `src/col/f2/cube/ent_month*.{h,c}`.

use sift_host::SiftError;

use crate::le;

pub const EM_ENTRY_SIZE: usize = 32;

// ---------------------------------------------------------------------------
// Keys, Headers, Entries
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeEntityMonthEntry {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub part_slot: u32,
}

impl SiftScopeEntityMonthEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.entity_id.to_le_bytes());
        out.extend_from_slice(&self.month_id.to_le_bytes());
        out.extend_from_slice(&self.cube_len.to_le_bytes());
        out.extend_from_slice(&self.cube_off.to_le_bytes());
        out.push(self.is_excl);
        out.push(self.day_mask_len);
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&self.part_slot.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let Some(b) = bytes.get(..EM_ENTRY_SIZE) else {
            return Err(SiftError::corrupt_data(
                "truncated SiftScopeEntityMonthEntry",
            ));
        };
        let mut c = crate::wire_cur::WireCur::new(b);
        let entity_id = c.get_i64_le();
        let month_id = le::i32_at(c.get_bytes(4), 0);
        let cube_len = le::u32_at(c.get_bytes(4), 0);
        let cube_off = le::u64_at(c.get_bytes(8), 0);
        let is_excl = c.get_u8();
        let day_mask_len = c.get_u8();
        let _pad = c.get_bytes(2);
        let part_slot = le::u32_at(c.get_bytes(4), 0);
        Ok(Self {
            entity_id,
            month_id,
            cube_len,
            cube_off,
            is_excl,
            day_mask_len,
            part_slot,
        })
    }
}

// ---------------------------------------------------------------------------
// EntityMonthAcc + Dynamic-Leaf EmCursor Merge (`327dc1106d`, `8cb9107053`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// EntityMonthReader (`ent_month_read.c` & `ent_month_day.c`)
// ---------------------------------------------------------------------------
