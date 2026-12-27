use core::ffi::c_void;

pub trait FramePointers {
    fn write<const N: usize>(self, slots: &mut [*mut c_void; N]);
}

impl FramePointers for () {
    #[inline]
    fn write<const N: usize>(self, _: &mut [*mut c_void; N]) {}
}

macro_rules! pointer_tuples {
    ($($ty:ident $slot:tt),+) => {
        impl<$($ty),+> FramePointers for ($(*mut $ty,)+) {
            #[inline]
            fn write<const N: usize>(self, slots: &mut [*mut c_void; N]) {
                $(const { assert!($slot < N) };
                slots[$slot] = self.$slot.cast();)+
            }
        }
    };
}

pointer_tuples!(A 0);
pointer_tuples!(A 0, B 1);
pointer_tuples!(A 0, B 1, C 2);
pointer_tuples!(A 0, B 1, C 2, D 3);
pointer_tuples!(A 0, B 1, C 2, D 3, E 4);
pointer_tuples!(A 0, B 1, C 2, D 3, E 4, F 5);
pointer_tuples!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
pointer_tuples!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
pointer_tuples!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8);

#[macro_export]
macro_rules! frame_pointers {
    () => {
        #[inline]
        pub fn p<T>(mut self, slot: usize, value: *mut T) -> Self {
            self.p[slot] = value.cast();
            self
        }

        #[inline]
        pub fn ptrs(mut self, values: impl $crate::frame::FramePointers) -> Self {
            values.write(&mut self.p);
            self
        }
    };
}
