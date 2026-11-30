use crate::AppWindow;
use image::{GenericImageView, RgbaImage};
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer};
use std::cell::Cell;
use tiny_skia::Pixmap;

type Point = [f32; 3];
struct Face {
    corners: [Point; 3],
    texture: Pixmap,
}
pub struct Model {
    faces: Vec<Face>,
    avatar: RgbaImage,
}
impl Model {
    pub fn new(skin: &RgbaImage, slim: bool) -> anyhow::Result<Self> {
        let modern = skin.height() == skin.width();
        let arm = if modern && slim { 3 } else { 4 };
        let scale = skin.width() / 64;
        let mut avatar = skin
            .view(8 * scale, 8 * scale, 8 * scale, 8 * scale)
            .to_image();
        image::imageops::overlay(
            &mut avatar,
            &skin
                .view(40 * scale, 8 * scale, 8 * scale, 8 * scale)
                .to_image(),
            0,
            0,
        );
        let mut model = Self {
            faces: Vec::new(),
            avatar,
        };
        // Center, dimensions, base UV, overlay UV, and legacy limb mirroring.
        for (center, [w, h, d], base, layer, mirror) in [
            ([0., -12., 0.], [8, 8, 8], (0, 0), Some((32, 0)), false),
            (
                [0., -2., 0.],
                [8, 12, 4],
                (16, 16),
                modern.then_some((16, 32)),
                false,
            ),
            (
                [-4. - arm as f32 / 2., -2., 0.],
                [arm, 12, 4],
                (40, 16),
                modern.then_some((40, 32)),
                false,
            ),
            (
                [4. + arm as f32 / 2., -2., 0.],
                [arm, 12, 4],
                if modern { (32, 48) } else { (40, 16) },
                modern.then_some((48, 48)),
                !modern,
            ),
            (
                [-2., 10., 0.],
                [4, 12, 4],
                (0, 16),
                modern.then_some((0, 32)),
                false,
            ),
            (
                [2., 10., 0.],
                [4, 12, 4],
                if modern { (16, 48) } else { (0, 16) },
                modern.then_some((0, 48)),
                !modern,
            ),
        ] {
            let [cx, cy, cz] = center;
            let point = |x: f32, y: f32, z: f32| {
                [
                    cx + x * w as f32 / 2.,
                    cy + y * h as f32 / 2.,
                    cz + z * d as f32 / 2.,
                ]
            };
            let faces = [
                (
                    [point(-1., -1., 1.), point(1., -1., 1.), point(-1., 1., 1.)],
                    (d, d, w, h),
                ),
                (
                    [
                        point(1., -1., -1.),
                        point(-1., -1., -1.),
                        point(1., 1., -1.),
                    ],
                    (2 * d + w, d, w, h),
                ),
                (
                    [
                        point(-1., -1., -1.),
                        point(-1., -1., 1.),
                        point(-1., 1., -1.),
                    ],
                    (0, d, d, h),
                ),
                (
                    [point(1., -1., 1.), point(1., -1., -1.), point(1., 1., 1.)],
                    (d + w, d, d, h),
                ),
                (
                    [
                        point(-1., -1., -1.),
                        point(1., -1., -1.),
                        point(-1., -1., 1.),
                    ],
                    (d, 0, w, d),
                ),
                (
                    [point(-1., 1., 1.), point(1., 1., 1.), point(-1., 1., -1.)],
                    (d + w, 0, w, d),
                ),
            ];
            for (i, (corners, _)) in faces.iter().enumerate() {
                let uv_index = if mirror && i == 2 {
                    3
                } else if mirror && i == 3 {
                    2
                } else {
                    i
                };
                let (u, v, width, height) = faces[uv_index].1;
                let crop = |(x, y): (u32, u32)| {
                    skin.view(
                        (x + u) * scale,
                        (y + v) * scale,
                        width * scale,
                        height * scale,
                    )
                    .to_image()
                };
                for (uv, inflate) in std::iter::once((base, 0.0))
                    .chain(layer.map(|uv| (uv, if base == (0, 0) { 0.5 } else { 0.25 })))
                {
                    let mut tex = crop(uv);
                    if !tex.pixels().any(|pixel| pixel[3] != 0) {
                        continue;
                    }
                    if mirror {
                        image::imageops::flip_horizontal_in_place(&mut tex);
                    }
                    let mut texture = Pixmap::new(tex.width(), tex.height())
                        .ok_or_else(|| anyhow::anyhow!("Invalid skin face"))?;
                    for (dst, src) in texture.pixels_mut().iter_mut().zip(tex.pixels()) {
                        *dst = {
                            let light = [1.0, 0.82, 0.78, 0.87, 1.0, 0.65][i];
                            let shade = |v: u8| (v as f32 * light) as u8;
                            tiny_skia::ColorU8::from_rgba(
                                shade(src[0]),
                                shade(src[1]),
                                shade(src[2]),
                                src[3],
                            )
                            .premultiply()
                        };
                    }
                    model.faces.push(Face {
                        corners: corners.map(|[x, y, z]| {
                            [
                                x + (x - cx).signum() * inflate,
                                y + (y - cy).signum() * inflate,
                                z + (z - cz).signum() * inflate,
                            ]
                        }),
                        texture,
                    });
                }
            }
        }
        Ok(model)
    }
    fn render(&self, yaw: f32, pitch: f32) -> slint::Image {
        let mut frame = Pixmap::new(204, 310).unwrap();
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let project = |[x, y, z]: Point| {
            let depth = z * cy - x * sy;
            [
                102. + 8.4 * (x * cy + z * sy),
                155. + 8.4 * (y * cp + depth * sp),
                depth * cp - y * sp,
            ]
        };
        let width = frame.width() as usize;
        let mut depths = vec![f32::NEG_INFINITY; frame.pixels().len()];
        let mut translucent = Vec::new();
        for face in &self.faces {
            let [a, b, c] = face.corners.map(project);
            let (ux, uy, vx, vy) = (b[0] - a[0], b[1] - a[1], c[0] - a[0], c[1] - a[1]);
            let determinant = ux * vy - uy * vx;
            if determinant <= 0.001 {
                continue;
            }
            let bounds = |axis: usize, limit: u32| {
                let fourth = b[axis] + c[axis] - a[axis];
                (a[axis]
                    .min(b[axis])
                    .min(c[axis])
                    .min(fourth)
                    .floor()
                    .max(0.) as usize)
                    ..(a[axis]
                        .max(b[axis])
                        .max(c[axis])
                        .max(fourth)
                        .ceil()
                        .min(limit as f32) as usize)
            };
            let columns = bounds(0, frame.width());
            let tex_width = face.texture.width() as usize;
            let tex_height = face.texture.height() as usize;
            let texels = face.texture.pixels();
            for y in bounds(1, frame.height()) {
                let dy = y as f32 + 0.5 - a[1];
                for x in columns.clone() {
                    let dx = x as f32 + 0.5 - a[0];
                    let u = (dx * vy - dy * vx) / determinant;
                    let v = (dy * ux - dx * uy) / determinant;
                    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                        continue;
                    }
                    let index = y * width + x;
                    let z = a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]);
                    if z <= depths[index] {
                        continue;
                    }
                    let pixel = texels[(v * tex_height as f32) as usize * tex_width
                        + (u * tex_width as f32) as usize];
                    match pixel.alpha() {
                        0 => (),
                        255 => {
                            depths[index] = z;
                            frame.pixels_mut()[index] = pixel;
                        }
                        _ => translucent.push((z, index, pixel)),
                    }
                }
            }
        }
        // Composite partial coverage behind nearer glass, but never through solid texels.
        translucent.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for (z, index, src) in translucent {
            if z <= depths[index] {
                continue;
            }
            let dst = frame.pixels()[index];
            let blend =
                |s: u8, d: u8| s + ((d as u16 * (255 - src.alpha() as u16) + 127) / 255) as u8;
            frame.pixels_mut()[index] = tiny_skia::PremultipliedColorU8::from_rgba(
                blend(src.red(), dst.red()),
                blend(src.green(), dst.green()),
                blend(src.blue(), dst.blue()),
                blend(src.alpha(), dst.alpha()),
            )
            .unwrap();
        }
        slint::Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            frame.data(),
            204,
            310,
        ))
    }
    pub fn install(self, window: &AppWindow) {
        window.set_skin_head(slint::Image::from_rgba8(
            SharedPixelBuffer::clone_from_slice(
                self.avatar.as_raw(),
                self.avatar.width(),
                self.avatar.height(),
            ),
        ));
        let angles = Cell::new((0.47_f32, 0.14_f32));
        window.set_skin_preview(self.render(angles.get().0, angles.get().1));
        let weak = window.as_weak();
        window.on_rotate_skin(move |dx, dy| {
            let (yaw, pitch) = angles.get();
            let next = (
                (yaw + dx * 0.015).rem_euclid(std::f32::consts::TAU),
                (pitch + dy * 0.012).clamp(-1.25, 1.25),
            );
            angles.set(next);
            if let Some(window) = weak.upgrade() {
                window.set_skin_preview(self.render(next.0, next.1));
            }
        });
    }
}
