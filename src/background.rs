use gtk::gdk::prelude::GdkCairoContextExt;
use gtk::{cairo, gdk_pixbuf};

use gtk::{gio, glib};
use std::io::{BufRead, Seek};
use std::path::Path;

fn decode(
    reader: impl BufRead + Seek,
    size: Option<(u32, u32)>,
) -> Result<image::RgbaImage, image::ImageError> {
    let mut reader = image::ImageReader::new(reader).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    reader.limits(limits);
    let image = reader.decode()?;
    Ok(match size {
        Some((width, height)) => image.thumbnail(width, height).into_rgba8(),
        None => image.into_rgba8(),
    })
}

fn pixbuf(image: image::RgbaImage) -> gdk_pixbuf::Pixbuf {
    let (width, height) = image.dimensions();
    gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from_owned(image.into_raw()),
        gdk_pixbuf::Colorspace::Rgb,
        true,
        8,
        width as i32,
        height as i32,
        width as i32 * 4,
    )
}

fn decode_file(
    path: &Path,
    size: Option<(u32, u32)>,
) -> Result<image::RgbaImage, image::ImageError> {
    decode(std::io::BufReader::new(std::fs::File::open(path)?), size)
}

pub(crate) fn load_image(
    path: impl AsRef<Path>,
    size: Option<(u32, u32)>,
) -> Result<gdk_pixbuf::Pixbuf, glib::Error> {
    let path = path.as_ref();
    match decode_file(path, size) {
        Ok(image) => Ok(pixbuf(image)),
        Err(image::ImageError::Unsupported(_)) => match size {
            Some((width, height)) => {
                gdk_pixbuf::Pixbuf::from_file_at_scale(path, width as i32, height as i32, true)
            }
            None => gdk_pixbuf::Pixbuf::from_file(path),
        },
        Err(error) => Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            &error.to_string(),
        )),
    }
}

pub(crate) async fn load_thumbnail(
    path: &Path,
    width: u32,
    height: u32,
) -> Result<gdk_pixbuf::Pixbuf, glib::Error> {
    let file = path.to_owned();
    match gio::spawn_blocking(move || decode_file(&file, Some((width, height)))).await {
        Ok(Ok(image)) => Ok(pixbuf(image)),
        Ok(Err(image::ImageError::Unsupported(_))) => {
            use gtk::prelude::*;
            let stream = gio::File::for_path(path)
                .read_future(glib::Priority::DEFAULT)
                .await?;
            gdk_pixbuf::Pixbuf::from_stream_at_scale_future(
                &stream,
                width as i32,
                height as i32,
                true,
            )
            .await
        }
        Ok(Err(error)) => Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            &error.to_string(),
        )),
        Err(_) => Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            "Image decoder stopped unexpectedly",
        )),
    }
}

pub(crate) async fn preview_bytes(
    bytes: Vec<u8>,
    width: u32,
    height: u32,
) -> Option<gdk_pixbuf::Pixbuf> {
    let decoded = gio::spawn_blocking(move || {
        let result = decode(std::io::Cursor::new(&bytes), Some((width, height)));
        (result, bytes)
    })
    .await
    .ok()?;
    match decoded {
        (Ok(image), _) => Some(pixbuf(image)),
        (Err(image::ImageError::Unsupported(_)), bytes) => {
            let input = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
            gdk_pixbuf::Pixbuf::from_stream_at_scale_future(
                &input,
                width as i32,
                height as i32,
                true,
            )
            .await
            .ok()
        }
        _ => None,
    }
}

pub const MODES: [&str; 5] = ["fill", "fit", "stretch", "center", "tile"];

pub fn mode_index(value: Option<&str>) -> u32 {
    MODES
        .iter()
        .position(|mode| Some(*mode) == value)
        .unwrap_or_default() as u32
}

#[derive(Clone)]
pub struct Background {
    pattern: cairo::Pattern,
    width: f64,
    height: f64,
}

impl Background {
    pub fn new(pixbuf: &gdk_pixbuf::Pixbuf) -> Option<Self> {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
        let context = cairo::Context::new(&surface).ok()?;
        context.set_source_pixbuf(pixbuf, 0.0, 0.0);
        Some(Self {
            pattern: context.source(),
            width: pixbuf.width().into(),
            height: pixbuf.height().into(),
        })
    }

    pub fn draw(
        &self,
        context: &cairo::Context,
        width: i32,
        height: i32,
        mode: &str,
        native_scale: f64,
    ) {
        let (width, height) = (f64::from(width), f64::from(height));
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let (x_ratio, y_ratio) = (width / self.width, height / self.height);
        let (x_scale, y_scale) = match mode {
            "stretch" => (x_ratio, y_ratio),
            "center" | "tile" => (native_scale, native_scale),
            "fit" => (x_ratio.min(y_ratio), x_ratio.min(y_ratio)),
            _ => (x_ratio.max(y_ratio), x_ratio.max(y_ratio)),
        };
        let tile = mode == "tile";
        let (x, y) = if tile {
            (0.0, 0.0)
        } else {
            (
                (width - self.width * x_scale) / 2.0,
                (height - self.height * y_scale) / 2.0,
            )
        };
        if context.save().is_err() {
            return;
        }
        context.translate(x, y);
        context.scale(x_scale, y_scale);
        self.pattern.set_extend(if tile {
            cairo::Extend::Repeat
        } else {
            cairo::Extend::Pad
        });
        if context.set_source(&self.pattern).is_ok() {
            if tile {
                let _ = context.paint();
            } else {
                context.rectangle(0.0, 0.0, self.width, self.height);
                let _ = context.fill();
            }
        }
        let _ = context.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_common_preview_formats_without_pixbuf_loaders() {
        let image = image::DynamicImage::new_rgb8(48, 24);
        for format in [
            image::ImageFormat::WebP,
            image::ImageFormat::Png,
            image::ImageFormat::Jpeg,
            image::ImageFormat::Gif,
            image::ImageFormat::Bmp,
            image::ImageFormat::Tiff,
        ] {
            let mut encoded = std::io::Cursor::new(Vec::new());
            image.write_to(&mut encoded, format).unwrap();
            encoded.set_position(0);
            let thumbnail = decode(encoded, Some((12, 12))).unwrap();
            assert_eq!(thumbnail.dimensions(), (12, 6), "{format:?}");
        }
    }

    #[test]
    fn distinguishes_center_fit_and_tile() {
        let bytes = gtk::glib::Bytes::from_static(&[255, 0, 0, 255, 255, 0, 0, 255]);
        let image =
            gdk_pixbuf::Pixbuf::from_bytes(&bytes, gdk_pixbuf::Colorspace::Rgb, true, 8, 2, 1, 8);
        let image = Background::new(&image).unwrap();
        let render = |mode| {
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 8, 7).unwrap();
            {
                let context = cairo::Context::new(&surface).unwrap();
                image.draw(&context, 8, 7, mode, 1.0);
            }
            let data = surface.data().unwrap();
            let pixel = |x: usize, y: usize| -> u32 {
                let offset = (y * 8 + x) * 4;
                u32::from_ne_bytes(data[offset..offset + 4].try_into().unwrap())
            };
            (pixel(0, 0), pixel(0, 3), pixel(3, 3))
        };
        let red = 0xffff0000;
        assert_eq!(render("center"), (0, 0, red));
        assert_eq!(render("fit"), (0, red, red));
        assert_eq!(render("tile"), (red, red, red));
        assert_eq!(render("fill"), (red, red, red));
        assert_eq!(render("stretch"), (red, red, red));
    }
}
