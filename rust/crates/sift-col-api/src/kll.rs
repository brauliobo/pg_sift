use core::ffi::c_int;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};

pub const SIFT_F2_KLL_MAX_COLS: usize = 256;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KllCols {
    pub n: c_int,
    pub col: [u16; SIFT_F2_KLL_MAX_COLS],
    pub k: [u16; SIFT_F2_KLL_MAX_COLS],
    pub typid: [u32; SIFT_F2_KLL_MAX_COLS],
}

impl Default for CSiftF2KllCols {
    fn default() -> Self {
        Self {
            n: 0,
            col: [0; SIFT_F2_KLL_MAX_COLS],
            k: [0; SIFT_F2_KLL_MAX_COLS],
            typid: [0; SIFT_F2_KLL_MAX_COLS],
        }
    }
}

impl CSiftF2KllCols {
    pub fn initialize<T>(
        &self,
        slots: &mut [core::mem::MaybeUninit<T>],
        part_gen: u64,
        mut init: impl FnMut(&mut core::mem::MaybeUninit<T>, u16, u64) -> bool,
    ) -> bool {
        slots.iter_mut().enumerate().all(|(i, slot)| {
            let seed = part_gen
                .wrapping_mul(1_000_003)
                .wrapping_add(u64::from(self.col[i]));
            init(slot, self.k[i], seed)
        })
    }

    pub fn insert(&mut self, leaf: c_int, k: u16, typid: u32) {
        let n = self.n as usize;
        let at = self.col[..n].partition_point(|&col| c_int::from(col) <= leaf);
        self.col.copy_within(at..n, at + 1);
        self.k.copy_within(at..n, at + 1);
        self.typid.copy_within(at..n, at + 1);
        self.col[at] = leaf as u16;
        self.k[at] = k;
        self.typid[at] = typid;
        self.n += 1;
    }
}

pub fn integer_values(
    values: impl Iterator<Item = i64>,
    typid: u32,
    scale: u8,
) -> impl Iterator<Item = f64> {
    let divisor = (0..scale).fold(1.0, |div, _| div * 10.0);
    values.filter_map(move |value| {
        let infinite = match typid {
            DATEOID => matches!(value as i32, i32::MIN | i32::MAX),
            TIMESTAMPOID | TIMESTAMPTZOID => matches!(value, i64::MIN | i64::MAX),
            _ => false,
        };
        (!infinite).then(|| value as f64 / divisor)
    })
}

pub fn add_values(
    values: impl Iterator<Item = i64>,
    float: bool,
    typid: u32,
    scale: u8,
    add: impl FnMut(f64),
) {
    if float {
        values
            .map(|bits| f64::from_bits(bits as u64))
            .filter(|v| v.is_finite())
            .for_each(add);
    } else {
        integer_values(values, typid, scale).for_each(add);
    }
}

pub fn present_values<'a, T>(values: &'a [T], nulls: &'a [bool]) -> impl Iterator<Item = &'a T> {
    values
        .iter()
        .enumerate()
        .filter_map(|(i, value)| (!nulls.get(i).copied().unwrap_or(false)).then_some(value))
}
