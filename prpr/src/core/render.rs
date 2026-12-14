use macroquad::{
    texture::{render_target, render_target_with_texture, RenderTarget, RenderTargetParams},
    window::get_internal_gl,
};

/// Chart input and two effect outputs. Both backends resolve the MSAA pass
/// at the same boundary, and macroquad owns all passes and attachments.
pub struct MSRenderTarget {
    input: Option<RenderTarget>,
    output: [RenderTarget; 2],
    copied_first_output: bool,
}

impl MSRenderTarget {
    pub fn new(dim: (u32, u32), samples: u32) -> Self {
        let first = render_target(dim.0, dim.1);
        let second = render_target(dim.0, dim.1);
        let input = (samples > 1).then(|| {
            render_target_with_texture(
                first.texture.clone(),
                RenderTargetParams {
                    sample_count: samples as i32,
                    depth: false,
                },
            )
        });
        Self {
            input,
            output: [first, second],
            copied_first_output: false,
        }
    }

    pub fn blit(&self) {
        unsafe { get_internal_gl() }.flush();
    }

    pub fn swap(&mut self) {
        self.output.swap(0, 1);
        // Initialize pixels outside the first effect's viewport once.
        if !self.copied_first_output {
            let mut gl = unsafe { get_internal_gl() };
            gl.flush();
            if !self.output[1].texture.copy_to_texture_in_frame(&self.output[0].texture) {
                let source = self.output[1].texture.get_texture_data();
                self.output[0].texture.update(&source);
            }
            self.copied_first_output = true;
        }
    }

    pub fn begin_frame(&mut self) {
        self.copied_first_output = false;
        if let Some(input) = &self.input {
            if self.output[0].texture != input.texture {
                self.output.swap(0, 1);
            }
        }
    }

    pub fn input(&self) -> RenderTarget {
        self.input.as_ref().unwrap_or(&self.output[0]).clone()
    }
    pub fn output(&self) -> RenderTarget {
        self.output[0].clone()
    }
    pub fn old(&self) -> RenderTarget {
        self.output[1].clone()
    }
}

impl Drop for MSRenderTarget {
    fn drop(&mut self) {
        let mut gl = unsafe { get_internal_gl() };
        gl.flush();
        let reset = gl.quad_gl.get_active_render_pass().is_some_and(|active| {
            self.input.as_ref().is_some_and(|t| t.render_pass.raw_miniquad_id() == active)
                || self.output.iter().any(|t| t.render_pass.raw_miniquad_id() == active)
        });
        if reset {
            macroquad::camera::set_default_camera();
        }
    }
}
