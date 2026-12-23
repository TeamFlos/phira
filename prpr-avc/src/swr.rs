use crate::{ffi, handle, AudioStreamFormat, Error, OwnedPtr, Result};
use std::ptr::null_mut;

pub struct SwrContext(OwnedPtr<ffi::SwrContext>);
impl SwrContext {
    pub fn new(in_format: &AudioStreamFormat, out_format: &AudioStreamFormat) -> Result<Self> {
        unsafe {
            let mut ptr = null_mut();
            handle(ffi::swr_alloc_set_opts2(
                &mut ptr,
                &out_format.channel_layout,
                out_format.sample_fmt,
                out_format.sample_rate,
                &in_format.channel_layout,
                in_format.sample_fmt,
                in_format.sample_rate,
                0,
                null_mut(),
            ))?;
            OwnedPtr::new(ptr).map(Self).ok_or(Error::AllocationFailed)
        }
    }

    pub fn init(&mut self) -> Result<()> {
        unsafe { handle(ffi::swr_init(self.0.as_mut())) }
    }

    pub fn get_delay(&self, base: i32) -> i64 {
        unsafe { ffi::swr_get_delay(self.0.as_ref(), base) }
    }

    /// # Safety
    ///
    /// The output format must be interleaved. `in_frame` must hold a pointer to `in_count` valid samples for every plane of
    /// the input format, and `out_frame` must be valid for writing `out_count` samples in the output format.
    pub unsafe fn convert(&mut self, in_frame: &[*const u8; 8], in_count: i32, mut out_frame: *mut u8, out_count: i32) -> Result<usize> {
        unsafe {
            let old_out_frame = out_frame;
            let res = ffi::swr_convert(self.0.as_mut(), &mut out_frame as *mut *mut _, out_count, in_frame.as_ptr(), in_count);
            assert_eq!(old_out_frame, out_frame, "reallocation ocurred");

            if res < 0 {
                Err(Error::from_error_code(res))
            } else {
                Ok(res as usize)
            }
        }
    }
}

unsafe impl Send for SwrContext {}
unsafe impl Sync for SwrContext {}

impl Drop for SwrContext {
    fn drop(&mut self) {
        unsafe { ffi::swr_free(self.0.as_self_mut()) }
    }
}
