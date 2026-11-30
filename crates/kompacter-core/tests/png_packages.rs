//! Exercise PNG texture optimization through the package and multipart entry points.

use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use kompacter_core::{Engine, Ffmpeg, ImageFormat, Options};

const MODEL: &[u8] = b"mtllib chair.mtl\nv 0 0 0\n";
const MATERIAL: &[u8] = b"newmtl Wood\nmap_Kd textures/Wood.PNG\n";
const TEXTURE: &str = "textures/Wood.PNG";

fn have_ffprobe() -> bool {
    Command::new(Ffmpeg::default().ffprobe)
        .arg("-version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn texture() -> (Vec<u8>, Vec<u8>) {
    let mut png = Vec::new();
    let pixels: Vec<u8> = (0..128 * 128)
        .flat_map(|i| [(i % 128) as u8, (i / 128) as u8, 41, (i % 2) as u8])
        .collect();
    let mut encoder = png::Encoder::new(&mut png, 128, 128);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::NoCompression);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    (png, pixels)
}

fn read_entry(zip: &mut zip::ZipArchive<File>, name: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    zip.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

fn assert_texture(bytes: Vec<u8>, original_bytes: usize, pixels: Vec<u8>) {
    assert!(bytes.len() < original_bytes);
    let mut decoder = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
    let mut actual = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut actual).unwrap();
    assert_eq!((info.width, info.height), (128, 128));
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(actual, pixels);
}

#[test]
fn project_zip_shrinks_png_in_place() {
    if !have_ffprobe() {
        return eprintln!("ffprobe missing, skipping");
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("chair.zip");
    let (texture, pixels) = texture();
    let mut zip = zip::ZipWriter::new(File::create(&src).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in [
        ("chair.obj", MODEL),
        ("chair.mtl", MATERIAL),
        (TEXTURE, &texture),
    ] {
        zip.start_file(name, stored).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();

    let mut opts = Options::new(8 * 1024);
    opts.image_format = ImageFormat::Webp;
    let result = Engine::default()
        .compress(&src, &opts, &mut |_| {}, &AtomicBool::new(false))
        .unwrap();
    assert!(result.fits && !result.untouched, "{result:?}");
    let mut zip = zip::ZipArchive::new(File::open(result.path).unwrap()).unwrap();
    assert_eq!(zip.len(), 3);
    assert_eq!(read_entry(&mut zip, "chair.obj"), MODEL);
    assert_eq!(read_entry(&mut zip, "chair.mtl"), MATERIAL);
    assert_texture(read_entry(&mut zip, TEXTURE), texture.len(), pixels);
}

#[test]
fn multipart_project_preserves_png_format_and_path() {
    if !have_ffprobe() {
        return eprintln!("ffprobe missing, skipping");
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("chair");
    fs::create_dir_all(src.join("textures")).unwrap();
    fs::write(src.join("chair.obj"), MODEL).unwrap();
    fs::write(src.join("chair.mtl"), MATERIAL).unwrap();
    let (texture, pixels) = texture();
    fs::write(src.join(TEXTURE), &texture).unwrap();
    let bytes = (0..20 * 1024)
        .scan(87u32, |x, _| {
            *x ^= *x << 13;
            *x ^= *x >> 17;
            *x ^= *x << 5;
            Some(*x as u8)
        })
        .collect::<Vec<_>>();
    fs::write(src.join("data-one.bin"), &bytes).unwrap();
    fs::write(src.join("data-two.bin"), &bytes).unwrap();

    let mut opts = Options::new(32 * 1024);
    opts.split = true;
    opts.out_dir = Some(dir.path().join("out"));
    let result = Engine::default()
        .compress(&src, &opts, &mut |_| {}, &AtomicBool::new(false))
        .unwrap();
    assert!(result.fits, "{result:?}");
    assert_eq!(result.parts.len(), 2);
    let mut entries = Vec::new();
    for path in result.parts {
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let names = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect::<Vec<_>>();
        entries.extend(names.into_iter().map(|name| {
            let bytes = read_entry(&mut zip, &name);
            (name, bytes)
        }));
    }
    assert_eq!(entries.len(), 5);
    let (_, data) = entries
        .into_iter()
        .find(|(name, _)| name == "chair/textures/Wood.PNG")
        .unwrap();
    assert_texture(data, texture.len(), pixels);
}
