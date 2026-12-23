use std::{mem, slice};

use crate::{ffi, handle, Error, OwnedPtr, Result, VideoStreamFormat};

#[repr(transparent)]
pub struct AVFrame(pub(crate) OwnedPtr<ffi::AVFrame>);
impl AVFrame {
    pub fn new() -> Result<Self> {
        unsafe { Ok(Self(OwnedPtr::new(ffi::av_frame_alloc()).ok_or(Error::AllocationFailed)?)) }
    }

    pub fn set_video_format(&mut self, format: &VideoStreamFormat) {
        unsafe {
            let this = self.0.as_mut();
            this.width = format.width;
            this.height = format.height;
            this.format = format.pix_fmt.0;
        }
    }

    pub fn set_audio_format(&mut self, format: &crate::AudioStreamFormat) {
        unsafe {
            let this = self.0.as_mut();
            this.ch_layout = format.channel_layout;
            this.format = format.sample_fmt;
            this.sample_rate = format.sample_rate;
        }
    }

    pub fn number_of_samples(&self) -> i32 {
        unsafe { self.0.as_ref().nb_samples }
    }

    pub fn set_number_of_samples(&mut self, samples: i32) {
        unsafe {
            self.0.as_mut().nb_samples = samples;
        }
    }

    pub fn pts(&self) -> i64 {
        unsafe { self.0.as_ref().pts }
    }

    pub fn get_buffer(&mut self) -> Result<()> {
        unsafe { handle(ffi::av_frame_get_buffer(self.0 .0, 0)) }
    }

    pub fn raw_data(&self) -> &[*const u8; 8] {
        unsafe { mem::transmute::<&[*mut u8; 8], &[*const u8; 8]>(&self.0.as_ref().data) }
    }
    pub fn raw_data_mut(&mut self) -> &mut [*mut u8; 8] {
        unsafe { &mut self.0.as_mut().data }
    }

    /// Returns the first `rows` rows of a plane, padding included.
    ///
    /// Panics if they go past the buffer that holds the plane. The height of the frame is not enough to know that, it can
    /// be changed after the buffers are allocated.
    fn plane(&self, index: usize, rows: usize) -> &[u8] {
        unsafe {
            let this = self.0.as_ref();

            let src_ptr = this.data[index] as *const u8;
            let len = (this.linesize[index] as usize).saturating_mul(rows);

            let in_buffer = this.buf.iter().filter_map(|buf| buf.as_ref()).any(|buf| {
                let offset = (src_ptr as usize).wrapping_sub(buf.data as usize);
                offset <= buf.size && len <= buf.size - offset
            });
            assert!(in_buffer, "plane {index} does not have {rows} rows");

            slice::from_raw_parts(src_ptr, len)
        }
    }

    pub fn get_data(&self, index: usize, dest: &mut Vec<u8>) {
        unsafe {
            let this = self.0.as_ref();

            let linesize = this.linesize[index] as usize;

            let w = this.width as usize;
            let h = this.height as usize;
            let plane = self.plane(index, h);

            dest.clear();
            dest.reserve(w * h);

            for row in plane.chunks_exact(linesize) {
                dest.extend_from_slice(&row[..w]);
            }
        }
    }

    pub fn get_data_half(&self, index: usize, dest: &mut Vec<u8>) {
        unsafe {
            let this = self.0.as_ref();

            let linesize = this.linesize[index] as usize;

            let w = (this.width as usize).div_ceil(2);
            let h = (this.height as usize).div_ceil(2);
            let plane = self.plane(index, h);

            dest.clear();
            dest.reserve(w * h);

            for row in plane.chunks_exact(linesize) {
                dest.extend_from_slice(&row[..w]);
            }
        }
    }

    pub fn line_size(&self) -> i32 {
        unsafe { self.0.as_ref().linesize[0] }
    }
}

impl Drop for AVFrame {
    fn drop(&mut self) {
        unsafe {
            ffi::av_frame_free(self.0.as_self_mut());
        }
    }
}

unsafe impl Send for AVFrame {}
unsafe impl Sync for AVFrame {}

#[cfg(test)]
mod tests {
    use super::AVFrame;
    use crate::{AVPixelFormat, VideoStreamFormat};

    fn format(height: i32) -> VideoStreamFormat {
        VideoStreamFormat {
            width: 4,
            height,
            pix_fmt: AVPixelFormat::YUV420P,
        }
    }

    fn frame(height: i32) -> AVFrame {
        let mut frame = AVFrame::new().unwrap();
        frame.set_video_format(&format(height));
        frame.get_buffer().unwrap();
        frame
    }

    #[test]
    fn copies_planes_without_padding() {
        let mut frame = frame(4);
        for (index, rows) in [(0, 4), (1, 2), (2, 2)] {
            let linesize = unsafe { frame.0.as_ref().linesize[index] } as usize;
            for i in 0..linesize * rows {
                unsafe { *frame.raw_data_mut()[index].add(i) = (i / linesize * 10 + i % linesize) as u8 };
            }
        }

        let mut dest = Vec::new();
        frame.get_data(0, &mut dest);
        assert_eq!(dest, [0, 1, 2, 3, 10, 11, 12, 13, 20, 21, 22, 23, 30, 31, 32, 33]);
        for index in [1, 2] {
            frame.get_data_half(index, &mut dest);
            assert_eq!(dest, [0, 1, 10, 11]);
        }
    }

    #[test]
    #[should_panic(expected = "plane 0 does not have 4000 rows")]
    fn rejects_a_height_changed_after_allocation() {
        let mut frame = frame(4);
        frame.set_video_format(&format(4000));
        frame.get_data(0, &mut Vec::new());
    }

    #[test]
    #[should_panic(expected = "plane 1 does not have 2000 rows")]
    fn rejects_a_half_height_changed_after_allocation() {
        let mut frame = frame(4);
        frame.set_video_format(&format(4000));
        frame.get_data_half(1, &mut Vec::new());
    }

    #[test]
    #[should_panic(expected = "plane 2 does not have 4000 rows")]
    fn rejects_full_height_for_a_chroma_plane() {
        frame(4000).get_data(2, &mut Vec::new());
    }

    #[test]
    #[should_panic(expected = "plane 0 does not have 4 rows")]
    fn rejects_an_unallocated_frame() {
        let mut frame = AVFrame::new().unwrap();
        frame.set_video_format(&format(4));
        frame.get_data(0, &mut Vec::new());
    }
}
