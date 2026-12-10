use super::*;
use crate::updater::tests::Fixture;

fn archive(fixture: &Fixture, windows: bool, files: &[(&str, &[u8], u8)]) -> PathBuf {
    let path = fixture.0.join(if windows {
        "package.zip"
    } else {
        "package.tar.gz"
    });
    let output = File::create(&path).unwrap();
    if windows {
        let mut zip = zip::ZipWriter::new(output);
        for (name, bytes, kind) in files {
            if *kind == b'2' {
                zip.add_symlink(
                    *name,
                    "../outside",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            } else {
                zip.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(bytes).unwrap();
            }
        }
        zip.finish().unwrap();
    } else {
        let gzip = flate2::write::GzEncoder::new(output, flate2::Compression::default());
        let mut tar = tar::Builder::new(gzip);
        for (name, bytes, kind) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o600);
            header.set_entry_type(tar::EntryType::new(*kind));
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            tar.append(&header, *bytes).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }
    path
}

fn digest(path: &Path) -> [u8; 32] {
    Sha256::digest(fs::read(path).unwrap()).into()
}

fn root(windows: bool) -> &'static str {
    if windows {
        "bilistream_windows"
    } else {
        "bilistream_linux"
    }
}

#[test]
fn complete_package_streams_then_installs_without_touching_runtime_data() {
    for windows in [false, true] {
        let fixture = Fixture::new();
        let source = fixture.package();
        let names = [
            "bilistream",
            "webui/dist/index.html",
            "webui/dist/js/main.js",
            "webui/dist/js/analytics.js",
            "webui/dist/js/notify.js",
            "webui/dist/js/shared.js",
            "webui/public-dist/index.html",
        ];
        let names = names.map(|name| format!("{}/{name}", root(windows)));
        let entries = names
            .iter()
            .map(|name| (name.as_str(), b"new".as_slice(), b'0'))
            .collect::<Vec<_>>();
        let path = archive(&fixture, windows, &entries);
        let stage = prepare(
            &path,
            &fixture.0,
            root(windows),
            &digest(&path),
            Limits::DEFAULT,
        )
        .unwrap();
        let target = fixture.0.join("installed");
        fs::create_dir_all(target.join("data")).unwrap();
        fs::write(target.join("data/bilistream.db"), b"private").unwrap();
        crate::updater::install_staged_update(
            &stage.path().join(root(windows)),
            &target,
            "bilistream",
        )
        .unwrap();
        assert_eq!(fs::read(target.join("bilistream")).unwrap(), b"new");
        assert_eq!(
            fs::read(target.join("data/bilistream.db")).unwrap(),
            b"private"
        );
        let staged = stage.path().to_owned();
        drop(stage);
        assert!(!staged.exists());
        assert!(source.exists());
    }
}

#[test]
fn checksum_paths_links_and_limits_fail_before_installation() {
    for windows in [false, true] {
        for (suffix, kind) in [
            ("../escape", b'0'),
            ("/absolute", b'0'),
            ("bad\\file", b'0'),
            ("NUL", b'0'),
            ("file", b'2'),
        ] {
            let fixture = Fixture::new();
            let name = format!("{}/{suffix}", root(windows));
            let path = archive(&fixture, windows, &[(&name, b"content", kind)]);
            assert!(
                prepare(
                    &path,
                    &fixture.0,
                    root(windows),
                    &digest(&path),
                    Limits::DEFAULT
                )
                .is_err(),
                "{name}"
            );
            assert!(!fs::read_dir(&fixture.0).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".update-extract")));
        }
        for limits in [
            Limits {
                expanded: 3,
                ..Limits::DEFAULT
            },
            Limits {
                member: 3,
                ..Limits::DEFAULT
            },
            Limits {
                entries: 0,
                ..Limits::DEFAULT
            },
            Limits {
                timeout: Duration::ZERO,
                ..Limits::DEFAULT
            },
        ] {
            let fixture = Fixture::new();
            let name = format!("{}/file", root(windows));
            let path = archive(&fixture, windows, &[(&name, b"content", b'0')]);
            assert!(prepare(&path, &fixture.0, root(windows), &digest(&path), limits).is_err());
            assert!(prepare(&path, &fixture.0, root(windows), &[0; 32], Limits::DEFAULT).is_err());
        }
    }
}

#[test]
fn truncated_and_corrupted_archives_never_escape_staging() {
    for windows in [false, true] {
        let fixture = Fixture::new();
        let name = format!("{}/file", root(windows));
        let path = archive(&fixture, windows, &[(&name, b"content", b'0')]);
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 5);
        fs::write(&path, &bytes).unwrap();
        assert!(prepare(
            &path,
            &fixture.0,
            root(windows),
            &digest(&path),
            Limits::DEFAULT
        )
        .is_err());
    }
}

#[test]
fn duplicate_paths_total_expansion_and_bad_payload_checksums_are_rejected() {
    for windows in [false, true] {
        let fixture = Fixture::new();
        let first = format!("{}/File", root(windows));
        let second = format!("{}/file", root(windows));
        let path = archive(
            &fixture,
            windows,
            &[(&first, b"content", b'0'), (&second, b"content", b'0')],
        );
        assert!(prepare(
            &path,
            &fixture.0,
            root(windows),
            &digest(&path),
            Limits::DEFAULT
        )
        .is_err());
        let second = format!("{}/other", root(windows));
        let path = archive(
            &fixture,
            windows,
            &[(&first, b"content", b'0'), (&second, b"content", b'0')],
        );
        for limits in [
            Limits {
                expanded: 10,
                ..Limits::DEFAULT
            },
            Limits {
                entries: 1,
                ..Limits::DEFAULT
            },
        ] {
            assert!(prepare(&path, &fixture.0, root(windows), &digest(&path), limits).is_err());
        }
        let mut bytes = fs::read(&path).unwrap();
        let position = if windows {
            zip::ZipArchive::new(std::io::Cursor::new(&bytes))
                .unwrap()
                .by_index(0)
                .unwrap()
                .data_start()
                .unwrap() as usize
        } else {
            bytes.len() - 8
        };
        bytes[position] ^= 0xff;
        fs::write(&path, bytes).unwrap();
        assert!(prepare(
            &path,
            &fixture.0,
            root(windows),
            &digest(&path),
            Limits::DEFAULT
        )
        .is_err());
    }
}

#[test]
#[ignore = "validates explicitly supplied local release archives"]
fn workflow_archives_pass_bounded_extraction() {
    let root = PathBuf::from(std::env::var("BILISTREAM_UPDATE_PACKAGE_FIXTURE").unwrap());
    for (name, directory) in [
        ("bilistream_linux.tar.gz", "bilistream_linux"),
        ("bilistream_windows.zip", "bilistream_windows"),
    ] {
        let path = root.join(name);
        let stage = prepare(&path, &root, directory, &digest(&path), Limits::DEFAULT).unwrap();
        assert!(stage
            .path()
            .join(directory)
            .join("webui/dist/js/main.js")
            .is_file());
    }
}
