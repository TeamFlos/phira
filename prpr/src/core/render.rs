use macroquad::miniquad::{self as miniquad, gl::GLuint};
use macroquad::{
    texture::{RenderTarget, Texture2D},
    window::get_internal_gl,
};

pub struct MSRenderTarget {
    dim: (u32, u32),
    fbo: GLuint,
    input: RenderTarget,
    output: [Option<(RenderTarget, GLuint)>; 2],
    other_dirty: bool,
}

pub fn copy_fbo(src: GLuint, dst: GLuint, dim: (u32, u32)) -> bool {
    unsafe {
        use miniquad::gl::*;
        glBindFramebuffer(GL_READ_FRAMEBUFFER, src);
        glBindFramebuffer(GL_DRAW_FRAMEBUFFER, dst);
        let (w, h) = (dim.0 as i32, dim.1 as i32);
        glBlitFramebuffer(0, 0, w, h, 0, 0, w, h, GL_COLOR_BUFFER_BIT, GL_NEAREST);
        glGetError() == GL_NO_ERROR
    }
}

fn get_fbo(target: &RenderTarget) -> GLuint {
    let gl = unsafe { get_internal_gl() };
    let rp = target.render_pass.raw_miniquad_id();
    unsafe {
        gl.quad_context.begin_pass(Some(rp), miniquad::PassAction::Nothing);
        let mut fbo: GLuint = 0;
        miniquad::gl::glGetIntegerv(miniquad::gl::GL_FRAMEBUFFER_BINDING, &mut fbo as *mut _ as *mut _);
        gl.quad_context.end_render_pass();
        fbo
    }
}

pub fn internal_id(target: RenderTarget) -> GLuint {
    get_fbo(&target)
}

fn create_render_target_rgb8(width: u32, height: u32, sample_count: i32) -> (RenderTarget, GLuint) {
    let gl = unsafe { get_internal_gl() };
    let ctx = gl.quad_context;

    let color_texture = ctx.new_render_texture(miniquad::TextureParams {
        width,
        height,
        format: miniquad::TextureFormat::RGB8,
        sample_count,
        ..Default::default()
    });

    let render_pass = if sample_count > 1 {
        ctx.new_render_pass_mrt(&[color_texture], None, None)
    } else {
        ctx.new_render_pass(color_texture, None)
    };

    let target = RenderTarget {
        texture: Texture2D::from_miniquad_texture(color_texture),
        render_pass: macroquad::texture::RenderPass {
            color_texture: Texture2D::from_miniquad_texture(color_texture),
            depth_texture: None,
            render_pass: std::sync::Arc::new(render_pass),
        },
    };
    let fbo = get_fbo(&target);
    (target, fbo)
}

impl MSRenderTarget {
    pub fn new(dim: (u32, u32), samples: u32) -> Self {
        let (input, fbo) = create_render_target_rgb8(dim.0, dim.1, samples as i32);
        let output = create_render_target_rgb8(dim.0, dim.1, 1);
        Self {
            dim,
            fbo,
            input,
            output: [Some(output), None],
            other_dirty: true,
        }
    }

    pub fn dim(&self) -> (u32, u32) {
        self.dim
    }

    /// Marks the secondary ping-pong buffer as stale outside the chart viewport
    /// after a new frame's background has been drawn into the active buffer.
    pub fn invalidate_secondary(&mut self) {
        self.other_dirty = true;
    }

    pub fn blit(&self) {
        if let Some((_, dst_fbo)) = &self.output[0] {
            copy_fbo(self.fbo, *dst_fbo, self.dim);
        }
    }

    pub fn swap(&mut self, preserve_outer: bool) {
        self.output.swap(0, 1);
        if self.output[0].is_none() {
            let (target, dst_fbo) = create_render_target_rgb8(self.dim.0, self.dim.1, 1);
            if let Some((_, src_fbo)) = &self.output[1] {
                copy_fbo(*src_fbo, dst_fbo, self.dim);
            }
            self.output[0] = Some((target, dst_fbo));
            self.other_dirty = false;
        } else if preserve_outer {
            if self.other_dirty {
                if let (Some((_, src_fbo)), Some((_, dst_fbo))) = (&self.output[1], &self.output[0]) {
                    copy_fbo(*src_fbo, *dst_fbo, self.dim);
                }
                self.other_dirty = false;
            }
        } else {
            self.other_dirty = true;
        }
    }

    pub fn input(&self) -> RenderTarget {
        self.input.clone()
    }

    pub fn output(&self) -> RenderTarget {
        self.output[0].as_ref().unwrap().0.clone()
    }

    pub fn old(&self) -> RenderTarget {
        self.output[1].as_ref().unwrap().0.clone()
    }
}

impl Drop for MSRenderTarget {
    fn drop(&mut self) {
        // Render pass and texture cleanup is handled by macroquad's RenderPass Drop impl
    }
}
