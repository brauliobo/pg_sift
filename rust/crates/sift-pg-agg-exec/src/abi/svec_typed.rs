use super::vec::*;
use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::views::VecView;
use core::mem::MaybeUninit;
use core::ops::Range;
use sift_host::SiftError;

macro_rules! vector_types {
    ($($tag:ident => $variant:ident($ty:ty)),+ $(,)?) => {
        #[derive(Debug)]
        pub enum SvecSlice<'a> {
            $($variant(&'a [$ty])),+
        }

        #[derive(Debug, Copy, Clone)]
        pub enum SvecPtr {
            $($variant(*const $ty)),+
        }

        impl SvecPtr {
            #[inline]
            pub fn from_vec(v: &CSiftVec) -> Option<Self> {
                match v.ty() {
                    $($tag => Some(Self::$variant(v.data_mut_ptr().cast::<$ty>())),)+
                    _ => None,
                }
            }
        }

        #[derive(Debug)]
        pub enum SvecMut<'a> {
            $($variant(&'a mut [MaybeUninit<$ty>])),+
        }

        #[inline]
        pub const fn width(tag: u32) -> Option<usize> {
            match tag {
                $($tag => Some(size_of::<$ty>()),)+
                _ => None,
            }
        }

        impl<'a> SvecSlice<'a> {
            /// # Safety
            /// The specified lanes must be initialized and shared for 'a.
            #[inline]
            pub unsafe fn from_raw(tag: u32, data: *const u8, len: usize) -> Option<Self> {
                match tag {
                    $($tag => {
                        let p = data.cast::<$ty>();
                        if !valid(p, len) {
                            return None;
                        }
                        // SAFETY: The caller provides initialized storage for this tag.
                        Some(Self::$variant(unsafe { opt_slice(p, len) }))
                    },)+
                    _ => None,
                }
            }

            /// The lane of one row. A loop over rows borrows the whole vector with `from_raw` instead.
            ///
            /// # Safety
            /// The lane at `row` must be initialized.
            #[inline]
            pub(crate) fn selected(v: &'a CSiftVec, row: usize) -> Option<Self> {
                let len = usize::from(v.parts().len);
                if row >= len {
                    return None;
                }
                match v.ty() {
                    $($tag => {
                        let p = v.data_mut_ptr().cast::<$ty>().cast_const();
                        // SAFETY: The caller provides initialized storage for `len` lanes.
                        valid(p, len).then(|| Self::$variant(unsafe { &opt_slice(p, len)[row..row + 1] }))
                    },)+
                    _ => None,
                }
            }
        }

        impl<'a> SvecMut<'a> {
            /// Copies lane `src` into every lane in `dst`, dispatching on the vector type once.
            #[inline]
            pub fn fill_from(&mut self, src: usize, dst: Range<usize>) -> Result<(), SiftError> {
                let err_at = src.max(dst.end.saturating_sub(1));
                match self {
                    $(Self::$variant(xs) => {
                        let v = *xs.get(src).ok_or_else(|| invalid_lane(err_at))?;
                        xs.get_mut(dst).ok_or_else(|| invalid_lane(err_at))?.fill(v);
                    },)+
                }
                Ok(())
            }

            /// Copies each active lane `r` from `dup_src[r]`, dispatching on the vector type once.
            pub fn scatter_copies(
                &mut self,
                dup_src: &[u16],
                mask: Option<&[u64]>,
                valid: Option<&mut [u64]>,
                nan: Option<&mut [u64]>,
            ) -> Result<(), SiftError> {
                match self {
                    $(Self::$variant(xs) => scatter_slice(xs, dup_src, mask, valid, nan),)+
                }
            }

            #[inline]
            fn try_copy(&mut self, src: usize, dst: usize) -> Option<()> {
                match self {
                    $(Self::$variant(xs) => {
                        let value = *xs.get(src)?;
                        *xs.get_mut(dst)? = value;
                    },)+
                }
                Some(())
            }

            /// # Safety
            /// The specified lanes must be writable and exclusive for 'a.
            #[inline]
            pub unsafe fn from_raw(tag: u32, data: *mut u8, len: usize) -> Result<Self, SiftError> {
                match tag {
                    $($tag => {
                        let p = data.cast::<MaybeUninit<$ty>>();
                        if !valid(p, len) {
                            return Err(invalid_layout(tag, len));
                        }
                        // SAFETY: The caller provides exclusive storage, possibly uninitialized.
                        Ok(Self::$variant(unsafe { opt_slice_mut(p, len) }))
                    },)+
                    _ => Err(invalid_layout(tag, len)),
                }
            }
        }
    };
}

vector_types! {
    SVEC_BOOL => Bool(u8),
    SVEC_I32 => I32(i32),
    SVEC_DICT32 => Dict32(u32),
    SVEC_I64 => I64(i64),
    SVEC_F64 => F64(u64),
    SVEC_NUM64 => Num64(i64),
    SVEC_DATUM => Datum(u64),
    SVEC_STRVIEW => StrView(CSiftStrView),
    SVEC_UUID => Uuid([u8; 16]),
    SVEC_NUM128 => Num128(CSiftI128),
    SVEC_INTERVAL => Interval(CSiftInterval16),
    SVEC_NUM256 => Num256([u64; 4]),
}

#[inline]
fn valid<T>(p: *const T, len: usize) -> bool {
    !p.is_null() && p.is_aligned() && len <= isize::MAX as usize / size_of::<T>()
}

impl<'a> VecView<'a> {
    /// Borrows all `self.len()` lanes as a typed slice once before a row loop.
    #[inline]
    pub fn typed(&self) -> Option<SvecSlice<'a>> {
        let v = self.raw();
        // SAFETY: The view guarantees initialized storage for `self.len()` lanes.
        unsafe { SvecSlice::from_raw(v.ty(), v.data_mut_ptr(), self.len()) }
    }

    #[inline]
    pub fn typed_lane(&self, row: usize) -> Option<SvecSlice<'a>> {
        let v = self.raw();
        if row >= self.len() {
            return None;
        }
        // SAFETY: The view guarantees storage for this row and the tag determines its stride.
        SvecSlice::selected(v, row)
    }

    #[inline]
    pub fn read_scalar_lane(&self, row: usize) -> Result<i64, SiftError> {
        self.typed_lane(row)
            .and_then(|lane| lane.scalar(0))
            .ok_or_else(|| SiftError::invariant("invalid scalar vector lane"))
    }
}

impl SvecSlice<'_> {
    #[inline]
    pub fn scalar(&self, row: usize) -> Option<i64> {
        Some(match self {
            Self::Bool(xs) => i64::from(*xs.get(row)?),
            Self::I32(xs) => i64::from(*xs.get(row)?),
            Self::Dict32(xs) => i64::from(*xs.get(row)?),
            Self::I64(xs) | Self::Num64(xs) => *xs.get(row)?,
            Self::F64(xs) | Self::Datum(xs) => *xs.get(row)? as i64,
            _ => return None,
        })
    }
}

#[cold]
fn invalid_layout(tag: u32, len: usize) -> SiftError {
    SiftError::invariant(format!("vector type {tag} has no valid storage for {len} lanes"))
}

#[cold]
fn invalid_lane(row: usize) -> SiftError {
    SiftError::invariant(format!("vector lane {row} does not take this value"))
}

fn scatter_slice<T: Copy>(
    xs: &mut [MaybeUninit<T>],
    dup_src: &[u16],
    mask: Option<&[u64]>,
    mut valid: Option<&mut [u64]>,
    mut nan: Option<&mut [u64]>,
) -> Result<(), SiftError> {
    let (n, nw) = (dup_src.len(), dup_src.len().div_ceil(64));
    let Some(xs) = xs.get_mut(..n) else {
        return Err(invalid_lane(n.saturating_sub(1)));
    };
    if mask.is_none() && valid.is_none() && nan.is_none() {
        for (r, &ds) in dup_src.iter().enumerate() {
            let src = usize::from(ds);
            if src < r {
                xs[r] = xs[src];
            } else if src != r {
                xs[r] = *xs.get(src).ok_or_else(|| invalid_lane(src))?;
            }
        }
        return Ok(());
    }
    if valid.as_deref().is_some_and(|v| v.len() < nw) || nan.as_deref().is_some_and(|v| v.len() < nw) {
        return Err(invalid_lane(n.saturating_sub(1)));
    }
    let mut copy_one = |r: usize| -> Result<(), SiftError> {
        let src = usize::from(dup_src[r]);
        if src == r {
            return Ok(());
        }
        let val = if src < r { xs[src] } else { *xs.get(src).ok_or_else(|| invalid_lane(src))? };
        if let Some(v) = valid.as_deref_mut() {
            if ((v[src >> 6] >> (src & 63)) & 1) != 0 {
                (v[r >> 6] |= 1u64 << (r & 63), xs[r] = val);
            }
        } else {
            xs[r] = val;
        }
        if let Some(nb) = nan.as_deref_mut()
            && ((nb[src >> 6] >> (src & 63)) & 1) != 0
        {
            nb[r >> 6] |= 1u64 << (r & 63);
        }
        Ok(())
    };
    if let Some(m) = mask {
        for (wi, &word) in m.iter().take(nw).enumerate() {
            let (mut bits, base) = (word, wi << 6);
            while bits != 0 {
                let r = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if r < n {
                    copy_one(r)?;
                }
            }
        }
        return Ok(());
    }
    (0..n).try_for_each(copy_one)
}

impl SvecMut<'_> {
    #[inline]
    pub fn fill_scalars(&mut self, rows: Range<usize>, mut next: impl FnMut() -> u64) -> Result<(), SiftError> {
        let err_at = rows.end.saturating_sub(1);
        macro_rules! put {
            ($xs:expr, $conv:expr) => {
                for slot in $xs.get_mut(rows).ok_or_else(|| invalid_lane(err_at))? {
                    slot.write($conv(next()));
                }
            };
        }
        match self {
            Self::Bool(xs) => put!(xs, |b| u8::from(b != 0)),
            Self::I32(xs) => put!(xs, |b| b as i32),
            Self::Dict32(xs) => put!(xs, |b| b as u32),
            Self::I64(xs) | Self::Num64(xs) => put!(xs, |b| b as i64),
            Self::F64(xs) | Self::Datum(xs) => put!(xs, |b| b),
            _ => return Err(invalid_lane(err_at)),
        }
        Ok(())
    }

    #[inline]
    pub fn write_scalar(&mut self, row: usize, bits: u64) -> Result<(), SiftError> {
        self.try_scalar(row, bits).ok_or_else(|| invalid_lane(row))
    }

    #[inline]
    pub fn write_key(&mut self, row: usize, words: [u64; 2]) -> Result<(), SiftError> {
        self.try_key(row, words).ok_or_else(|| invalid_lane(row))
    }

    #[inline]
    pub fn copy_lane(&mut self, src: usize, dst: usize) -> Result<(), SiftError> {
        self.try_copy(src, dst).ok_or_else(|| invalid_lane(src.max(dst)))
    }

    #[inline]
    fn try_scalar(&mut self, row: usize, bits: u64) -> Option<()> {
        match self {
            Self::Bool(xs) => {
                xs.get_mut(row)?.write(u8::from(bits != 0));
            }
            Self::I32(xs) => {
                xs.get_mut(row)?.write(bits as i32);
            }
            Self::Dict32(xs) => {
                xs.get_mut(row)?.write(bits as u32);
            }
            Self::I64(xs) | Self::Num64(xs) => {
                xs.get_mut(row)?.write(bits as i64);
            }
            Self::F64(xs) | Self::Datum(xs) => {
                xs.get_mut(row)?.write(bits);
            }
            _ => return None,
        }
        Some(())
    }

    #[inline]
    fn try_key(&mut self, row: usize, words: [u64; 2]) -> Option<()> {
        match self {
            Self::StrView(xs) => {
                let [a, b, c, d, e, f, g, h] = words[0].to_ne_bytes();
                xs.get_mut(row)?.write(CSiftStrView {
                    len: u32::from_ne_bytes([a, b, c, d]),
                    prefix: [e, f, g, h],
                    u: CSiftStrViewTail { offset: words[1] },
                });
            }
            Self::Uuid(xs) => {
                let dst = xs.get_mut(row)?.write([0; 16]);
                dst[..8].copy_from_slice(&words[0].to_ne_bytes());
                dst[8..].copy_from_slice(&words[1].to_ne_bytes());
            }
            Self::Num128(xs) => {
                xs.get_mut(row)?.write(CSiftI128 { lo: words[0], hi: words[1] as i64 });
            }
            Self::Interval(xs) => {
                let [a, b, c, d, e, f, g, h] = words[1].to_ne_bytes();
                xs.get_mut(row)?.write(CSiftInterval16 {
                    time: words[0] as i64,
                    day: i32::from_ne_bytes([a, b, c, d]),
                    month: i32::from_ne_bytes([e, f, g, h]),
                });
            }
            _ => return self.try_scalar(row, words[0]),
        }
        Some(())
    }
}
