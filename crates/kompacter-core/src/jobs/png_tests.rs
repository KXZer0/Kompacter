use super::*;

fn read_frame(bytes: &[u8]) -> (png::OutputInfo, Vec<u8>) {
    let mut reader = png::Decoder::new(io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    pixels.truncate(info.buffer_size());
    (info, pixels)
}

fn non_idat_chunks(bytes: &[u8]) -> Vec<&[u8]> {
    let mut chunks = Vec::new();
    let mut rest = &bytes[8..];
    while !rest.is_empty() {
        let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let (chunk, suffix) = rest.split_at(len + 12);
        if &chunk[4..8] != b"IDAT" {
            chunks.push(chunk);
        }
        rest = suffix;
    }
    chunks
}

fn optimize(input: &[u8]) -> Option<Vec<u8>> {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("source.png");
    let out = dir.path().join("out.png");
    std::fs::write(&src, input).unwrap();
    let result = shrink(&src, &out, &AtomicBool::new(false)).unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), input);
    assert_eq!(out.exists(), result.is_some());
    result.map(|path| std::fs::read(path).unwrap())
}

#[test]
fn keeps_16_bit_samples_and_every_metadata_chunk() {
    let mut original = Vec::new();
    let mut encoder = png::Encoder::new(&mut original, 97, 81);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Sixteen);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    encoder
        .add_text_chunk("Description".into(), "Linear texture data".into())
        .unwrap();
    let mut writer = encoder.write_header().unwrap();
    let pixels: Vec<u8> = (0u16..97 * 81)
        // Keep nonzero color data even where alpha is zero.
        .flat_map(|i| [i, i * 3, i * 5, (i % 2) * 65_535])
        .flat_map(u16::to_be_bytes)
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer
        .write_chunk(png::chunk::ChunkType(*b"vpAg"), b"preserve private data")
        .unwrap();
    writer.finish().unwrap();

    let smaller = optimize(&original).unwrap();
    assert!(smaller.len() < original.len());
    assert_eq!(non_idat_chunks(&smaller), non_idat_chunks(&original));
    let (info, actual) = read_frame(&smaller);
    assert_eq!((info.width, info.height), (97, 81));
    assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(actual, pixels);
    assert!(optimize(&smaller).is_none());
}

#[test]
fn keeps_packed_palette_indices_and_transparency() {
    let mut original = Vec::new();
    let mut encoder = png::Encoder::new(&mut original, 27, 45);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Two);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.set_palette(vec![50, 200, 100, 30, 80, 150, 200, 150, 5, 25, 50, 70]);
    encoder.set_trns(vec![0, 50, 128, 255]);
    let mut writer = encoder.write_header().unwrap();
    let pixels = [0b00_01_10_11; 7].repeat(45);
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();

    let smaller = optimize(&original).unwrap();
    assert_eq!(non_idat_chunks(&smaller), non_idat_chunks(&original));
    let (info, actual) = read_frame(&smaller);
    assert_eq!(info.color_type, png::ColorType::Indexed);
    assert_eq!(info.bit_depth, png::BitDepth::Two);
    assert_eq!(actual, pixels);
}

#[test]
fn animated_or_corrupt_input_falls_back() {
    let mut animated = Vec::new();
    let mut encoder = png::Encoder::new(&mut animated, 8, 8);
    encoder.set_animated(2, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[100; 64]).unwrap();
    writer.write_image_data(&[110; 64]).unwrap();
    writer.finish().unwrap();
    assert!(optimize(&animated).is_none());

    let mut damaged = Vec::new();
    let mut writer = png::Encoder::new(&mut damaged, 8, 8)
        .write_header()
        .unwrap();
    writer.write_image_data(&[100; 64]).unwrap();
    writer.finish().unwrap();
    *damaged.last_mut().unwrap() ^= 1; // Break the IEND CRC.
    assert!(optimize(&damaged).is_none());
}

#[test]
fn oversized_input_and_cancel_leave_no_candidate() {
    let mut wide = Vec::new();
    let width = MAX_ROW_BYTES as u32;
    let mut encoder = png::Encoder::new(&mut wide, width, 1);
    encoder.set_compression(png::Compression::Fastest);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&vec![0; width as usize]).unwrap();
    writer.finish().unwrap();
    assert!(optimize(&wide).is_none());

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.png");
    let out = dir.path().join("out.png");
    std::fs::write(&source, &wide).unwrap();
    assert!(matches!(
        shrink(&source, &out, &AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
