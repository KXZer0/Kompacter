use std::io::Read;
use std::sync::atomic::AtomicBool;

use kompacter_core::{Engine, Options};

fn rar4_block(out: &mut Vec<u8>, kind: u8, flags: u16, body: &[u8]) {
    let mut header = vec![kind];
    header.extend(flags.to_le_bytes());
    header.extend(u16::try_from(body.len() + 7).unwrap().to_le_bytes());
    header.extend(body);
    out.extend((crc32fast::hash(&header) as u16).to_le_bytes());
    out.extend(header);
}

#[test]
fn rar_contents_are_repacked_as_zip() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("project.rar");
    let name = b"assets/notes.txt";
    let contents = b"model notes\n".repeat(4000);
    let size = u32::try_from(contents.len()).unwrap();
    let mut rar = b"Rar!\x1a\x07\x00".to_vec();
    rar4_block(&mut rar, 0x73, 0, &[0; 6]);
    let mut file = Vec::new();
    file.extend(size.to_le_bytes());
    file.extend(size.to_le_bytes());
    file.push(3); // Unix attributes.
    file.extend(crc32fast::hash(&contents).to_le_bytes());
    file.extend(0x5021_0000u32.to_le_bytes());
    file.extend([20, 0x30]); // RAR 2.0 format, stored data.
    file.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
    file.extend(0o100644u32.to_le_bytes());
    file.extend(name);
    rar4_block(&mut rar, 0x74, 0x8000, &file);
    rar.extend(&contents);
    rar4_block(&mut rar, 0x7b, 0, &[]);
    std::fs::write(&source, &rar).unwrap();

    let result = Engine::default()
        .compress(
            &source,
            &Options::new(4096),
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(result.fits, "{result:?}");
    assert_eq!(result.path.extension().unwrap(), "zip");
    let mut zip = zip::ZipArchive::new(std::fs::File::open(result.path).unwrap()).unwrap();
    let mut unpacked = Vec::new();
    zip.by_name("assets/notes.txt")
        .unwrap()
        .read_to_end(&mut unpacked)
        .unwrap();
    assert_eq!(unpacked, contents);
    assert_eq!(std::fs::read(source).unwrap(), rar);
}
