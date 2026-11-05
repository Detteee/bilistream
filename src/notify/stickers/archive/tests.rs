use super::*;
use std::rc::Rc;

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn zip64(bytes: Vec<u8>) -> Vec<u8> {
    let offset = bytes.len() - 22;
    let mut footer = bytes[offset..].to_vec();
    let entries = u16::from_le_bytes(footer[10..12].try_into().unwrap()) as u64;
    let size = u32::from_le_bytes(footer[12..16].try_into().unwrap()) as u64;
    let start = u32::from_le_bytes(footer[16..20].try_into().unwrap()) as u64;
    let mut result = bytes[..offset].to_vec();
    result.extend_from_slice(b"PK\x06\x06");
    result.extend_from_slice(&44u64.to_le_bytes());
    result.extend_from_slice(&45u16.to_le_bytes());
    result.extend_from_slice(&45u16.to_le_bytes());
    result.extend_from_slice(&[0; 8]);
    for value in [entries, entries, size, start] {
        result.extend_from_slice(&value.to_le_bytes());
    }
    result.extend_from_slice(b"PK\x06\x07");
    result.extend_from_slice(&[0; 4]);
    result.extend_from_slice(&(offset as u64).to_le_bytes());
    result.extend_from_slice(&1u32.to_le_bytes());
    footer[8..12].copy_from_slice(&[0xff; 4]);
    result.extend_from_slice(&footer);
    result
}

#[test]
fn entry_count_is_checked_before_the_central_directory_is_read() {
    struct RejectDirectory {
        reader: Cursor<Vec<u8>>,
        central: u64,
    }
    impl Read for RejectDirectory {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reader.read(buffer)
        }
    }
    impl Seek for RejectDirectory {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            assert!(!matches!(from, SeekFrom::Start(at) if at == self.central));
            self.reader.seek(from)
        }
    }
    let normal = archive(&[("first", b"one"), ("last", b"two")]);
    for bytes in [normal.clone(), zip64(normal)] {
        let footer = bytes.len() - 22;
        let central =
            u32::from_le_bytes(bytes[footer + 16..footer + 20].try_into().unwrap()) as u64;
        let metadata = Cell::new(true);
        let result = open(
            RejectDirectory {
                reader: Cursor::new(bytes),
                central,
            },
            &metadata,
            8192,
            1,
        );
        assert!(matches!(result, Err(Error::Invalid(message)) if message.contains("文件过多")));
    }
}

#[test]
fn comments_and_embedded_footers_survive_but_unchecked_fallback_is_blocked() {
    struct Observe<R> {
        reader: R,
        fake_at: u64,
        selected: Rc<Cell<usize>>,
    }
    impl<R: Read> Read for Observe<R> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reader.read(buffer)
        }
    }
    impl<R: Seek> Seek for Observe<R> {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            let position = self.reader.seek(from)?;
            if matches!(from, SeekFrom::Start(at) if at == self.fake_at) {
                self.selected.set(self.selected.get() + 1);
            }
            Ok(position)
        }
    }
    let mut fake = [0; 22];
    fake[..4].copy_from_slice(b"PK\x05\x06");
    fake[8..10].copy_from_slice(&100u16.to_le_bytes());
    let mut payload = vec![b'x'; 512];
    payload.extend_from_slice(&fake);
    let normal = archive(&[("first", b"one"), ("last", &payload)]);
    for mut bytes in [normal.clone(), zip64(normal.clone())] {
        let footer = bytes.len() - 22;
        let mut comment = fake.to_vec();
        comment.extend_from_slice(b" trailing comment text");
        bytes[footer + 20..footer + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&comment);
        let metadata = Cell::new(true);
        let mut archive = open(Cursor::new(bytes), &metadata, 8192, 2).unwrap();
        let mut body = Vec::new();
        archive
            .by_name("last")
            .unwrap()
            .read_to_end(&mut body)
            .unwrap();
        assert_eq!(body, payload);
    }
    let mut broken = normal;
    let footer = broken.len() - 22;
    let central = u32::from_le_bytes(broken[footer + 16..footer + 20].try_into().unwrap()) as usize;
    let fake_at = broken[..central]
        .windows(22)
        .position(|bytes| bytes == fake)
        .unwrap() as u64;
    let (config, _, terminal) = preflight(&mut Cursor::new(&broken), 8192, 2).unwrap();
    broken[central] = 0;
    assert!(open(Cursor::new(&broken), &Cell::new(true), 8192, 2).is_err());
    let selected = Rc::new(Cell::new(0));
    let reader = Observe {
        reader: Cursor::new(&broken),
        fake_at,
        selected: Rc::clone(&selected),
    };
    assert!(ZipArchive::with_config(config, reader).is_err());
    assert!(selected.get() > 0);
    selected.set(0);
    let metadata = Cell::new(true);
    let reader = Observe {
        reader: ArchiveReader {
            reader: Cursor::new(&broken),
            terminal,
            position: 0,
            metadata: &metadata,
            selected: false,
        },
        fake_at,
        selected: Rc::clone(&selected),
    };
    assert!(ZipArchive::with_config(config, reader).is_err());
    assert_eq!(selected.get(), 0);
}

#[test]
fn archive_limits_reject_trailing_junk_and_inconsistent_counts() {
    let normal = archive(&[("first", b"one")]);
    let metadata = Cell::new(true);
    assert!(open(Cursor::new(&normal), &metadata, normal.len() - 1, 1).is_err());
    let mut trailing = normal.clone();
    trailing.push(0);
    assert!(open(Cursor::new(&trailing), &metadata, 8192, 1).is_err());
    let mut bad_count = normal;
    let footer = bad_count.len() - 22;
    bad_count[footer + 8..footer + 10].copy_from_slice(&2u16.to_le_bytes());
    assert!(open(Cursor::new(bad_count), &metadata, 8192, 2).is_err());
}

#[test]
fn zip64_extension_and_central_metadata_are_bounded_before_library_allocation() {
    let normal = zip64(archive(&[("first", b"one")]));
    let record_at = normal.len() - 22 - 20 - 56;
    let mut huge_directory = normal.clone();
    huge_directory[record_at + 40..record_at + 48]
        .copy_from_slice(&(MAX_DIRECTORY_BYTES + 1).to_le_bytes());
    assert!(matches!(
        open(Cursor::new(huge_directory), &Cell::new(true), 8192, 1),
        Err(Error::Invalid(message)) if message.contains("目录元信息最多 8 MiB")
    ));
    let temp = crate::notify::test_support::TestStore::new("zip64-metadata-limit");
    let path = temp.0.join("metadata.zip");
    let mut file = std::fs::File::create(&path).unwrap();
    let mut prefix = normal[..record_at + 56].to_vec();
    prefix[record_at + 4..record_at + 12]
        .copy_from_slice(&(MAX_ZIP64_METADATA_BYTES + 1).to_le_bytes());
    file.write_all(&prefix).unwrap();
    file.seek(SeekFrom::Start(
        record_at as u64 + 12 + MAX_ZIP64_METADATA_BYTES + 1,
    ))
    .unwrap();
    file.write_all(&normal[record_at + 56..]).unwrap();
    drop(file);
    assert!(matches!(
        open(std::fs::File::open(path).unwrap(), &Cell::new(true), 2 * 1024 * 1024, 1),
        Err(Error::Invalid(message)) if message.contains("ZIP64 元信息最多 1 MiB")
    ));
}

#[test]
fn actual_central_record_lengths_must_match_the_declared_interval() {
    let normal = zip64(archive(&[("first", b"one"), ("last", b"two")]));
    let record_at = normal.len() - 22 - 20 - 56;
    let size = number(&normal, record_at + 40, 8).unwrap();
    let mut misleading = normal;
    misleading[record_at + 40..record_at + 48].copy_from_slice(&(size - 1).to_le_bytes());
    assert!(ZipArchive::new(Cursor::new(&misleading)).is_ok());
    assert!(open(Cursor::new(misleading), &Cell::new(true), 8192, 2).is_err());
}

#[test]
fn zip64_locator_without_footer_sentinels_cannot_select_an_unchecked_directory() {
    let mut normal = archive(&[("first", &[0; 128])]);
    let footer = normal.len() - 22;
    let central = number(&normal, footer + 16, 4).unwrap() as usize;
    let size = number(&normal, footer + 12, 4).unwrap() as usize;
    let unchecked = {
        let mut archive = ZipArchive::new(Cursor::new(&normal)).unwrap();
        let offset = archive.by_index(0).unwrap().data_start().unwrap();
        offset as usize
    };
    let mut directory = normal[central..central + size].to_vec();
    directory[46..51].copy_from_slice(b"other");
    normal[unchecked..unchecked + size].copy_from_slice(&directory);
    let mut ambiguous = zip64(normal);
    let footer = ambiguous.len() - 22;
    ambiguous[footer + 8..footer + 10].copy_from_slice(&1u16.to_le_bytes());
    ambiguous[footer + 10..footer + 12].copy_from_slice(&1u16.to_le_bytes());
    ambiguous[footer + 16..footer + 20].copy_from_slice(&(unchecked as u32).to_le_bytes());
    let mut unchecked_archive = ZipArchive::with_config(
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        },
        Cursor::new(&ambiguous),
    )
    .unwrap();
    assert_eq!(unchecked_archive.by_index_raw(0).unwrap().name(), "other");
    assert!(open(Cursor::new(ambiguous), &Cell::new(true), 8192, 1).is_err());
}

#[test]
fn bounded_writer_refuses_growth_and_seeks_before_allocating() {
    let mut output = BoundedWriter::new(100);
    output.write_all(&[1; 64]).unwrap();
    let before = output.output.get_ref().clone();
    let capacity = output.output.get_ref().capacity();
    assert!(output.write_all(&[2; 37]).is_err());
    assert_eq!(output.output.get_ref(), &before);
    assert_eq!(output.output.get_ref().capacity(), capacity);
    assert!(output.seek(SeekFrom::Start(101)).is_err());
    assert!(output.seek(SeekFrom::Current(i64::MAX)).is_err());
    output.seek(SeekFrom::Start(0)).unwrap();
    output.write_all(&[3; 100]).unwrap();
    assert_eq!(output.output.get_ref().len(), 100);
    assert_eq!(output.output.get_ref().capacity(), 100);
    assert!(output.write_all(&[4]).is_err());
}
