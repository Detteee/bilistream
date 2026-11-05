use super::*;

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "bilistream-video-{:x}.mp4",
            u64::from_le_bytes(nonce)
        ));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    bytes.extend(kind);
    bytes.extend(body);
    bytes
}

fn reference_movie(reference: &[u8], count: u32) -> Vec<u8> {
    let mut dref = vec![0, 0, 0, 0];
    dref.extend(count.to_be_bytes());
    dref.extend(reference);
    let mut movie = atom(b"dref", &dref);
    for kind in [b"dinf", b"minf", b"mdia", b"trak", b"moov"] {
        movie = atom(kind, &movie);
    }
    let mut result = atom(b"ftyp", b"isom\0\0\0\0isom");
    result.extend(movie);
    result.extend(atom(b"mdat", b"local bytes"));
    result
}

#[test]
fn rejects_external_references_and_disguised_inputs_before_spawning() {
    let valid = reference_movie(&atom(b"url ", &[0, 0, 0, 1]), 1);
    let fixture = Fixture::new(&valid);
    validate_container(&fixture.0).unwrap();
    for bytes in [
        b"#EXTM3U\nhttp://127.0.0.1/private.ts".to_vec(),
        reference_movie(&atom(b"url ", b"\0\0\0\0file:///private\0"), 1),
        reference_movie(&atom(b"urn ", b"\0\0\0\0external\0"), 1),
        reference_movie(&atom(b"url ", &[0, 0, 0, 0]), 1),
        reference_movie(&atom(b"url ", &[0, 0, 0, 1]), 2),
        reference_movie(&atom(b"url ", &[0, 0, 0, 1]), 0),
        valid[..valid.len() - 1].to_vec(),
    ] {
        let fixture = Fixture::new(&bytes);
        assert!(validate_container(&fixture.0).is_err());
    }
}

#[test]
fn all_local_commands_disable_external_references_and_bound_output() {
    for command in [
        probe_command(Path::new("input.mp4")),
        frame_command(Path::new("input.mp4"), 1.25),
    ] {
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        for expected in [
            ["-protocol_whitelist", "file,pipe"],
            ["-f", "mov"],
            ["-enable_drefs", "0"],
            ["-use_absolute_path", "0"],
            ["-threads", "1"],
        ] {
            assert!(args.windows(2).any(|args| args == expected));
        }
        assert!(args
            .windows(2)
            .any(|args| args == ["-max_pixels", &media::MAX_PIXELS.to_string()]));
    }
    let command = frame_command(Path::new("input.mp4"), 1.25);
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert!(args.windows(2).any(|args| args == ["-frames:v", "1"]));
    assert!(args.windows(2).any(|args| args == ["-ss", "1.250"]));
}

#[test]
fn probe_rejects_large_frames_missing_video_and_invalid_duration() {
    assert_eq!(
        probe_duration(br#"{"streams":[{"width":160,"height":90}],"format":{"duration":"6.0"}}"#)
            .unwrap(),
        6.0
    );
    for data in [
        br#"{"streams":[],"format":{"duration":"6.0"}}"#.as_slice(),
        br#"{"streams":[{"width":16385,"height":1,"duration":"6.0"}]}"#,
        br#"{"streams":[{"width":8000,"height":4001,"duration":"6.0"}]}"#,
        br#"{"streams":[{"width":1,"height":1,"duration":"NaN"}]}"#,
        br#"{"streams":[{"width":1,"height":1,"duration":"-1"}]}"#,
    ] {
        assert!(probe_duration(data).is_err());
    }
}

#[test]
fn sampling_covers_requested_interval_without_seeking_past_eof() {
    let range = visual_interval(600.0, Some((300.0, 600.0))).unwrap();
    let samples = sample_times(range);
    assert_eq!(samples.len(), 6);
    assert_eq!(samples[0], 300.0);
    assert_eq!(samples[5], 599.75);
    assert!(samples.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(
        visual_interval(600.0, None).unwrap_err().kind(),
        io::ErrorKind::InvalidInput,
    );
    for range in [
        (0.0, 301.0),
        (300.0, 601.0),
        (-1.0, 1.0),
        (2.0, 1.0),
        (0.0, f64::NAN),
    ] {
        assert_eq!(
            visual_interval(600.0, Some(range)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
        );
    }
}

async fn tools_available() -> bool {
    for name in ["ffmpeg", "ffprobe"] {
        let mut command = Command::new(executable_command(&format!("{name}.exe"), name));
        configure_no_window(&mut command);
        command.arg("-version");
        match crate::plugins::subprocess::command_output_with_timeout(
            command,
            Duration::from_secs(3),
            "test video tool",
        )
        .await
        {
            Ok(output) => assert!(output.status.success()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!("{name} unavailable; real capture fixture skipped");
                return false;
            }
            Err(error) => panic!("video tool probe failed: {error}"),
        }
    }
    true
}

#[tokio::test]
async fn real_mp4_captures_six_distinct_scenes_and_requested_clip() {
    if !tools_available().await {
        return;
    }
    let fixture = Fixture::new(include_bytes!("fixtures/colors.mp4"));
    validate_container(&fixture.0).unwrap();
    let captured = capture(
        &fixture.0,
        None,
        Instant::now() + Duration::from_secs(15),
        &|| true,
        std::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!(captured.duration_ms, 6000);
    assert_eq!(captured.interval_ms, (0, 6000));
    assert_eq!(captured.targets_ms, [0, 1150, 2300, 3450, 4600, 5750]);
    assert!(!captured.partial);
    assert!(captured.jpeg.len() <= MAX_JPEG_BYTES);
    let image = media::decode_rgba(&captured.jpeg).unwrap();
    assert!(image.width() <= 1536 && image.height() <= 1536);
    for (index, expected) in [
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [255, 255, 0],
        [255, 0, 255],
        [0, 255, 255],
    ]
    .iter()
    .enumerate()
    {
        let x = GAP + (index as u32 % 3) * (TILE + GAP) + TILE / 2;
        let y = GAP + (index as u32 / 3) * (TILE + GAP) + TILE / 2;
        let pixel = image.get_pixel(x, y);
        assert!(
            pixel.0[..3]
                .iter()
                .zip(expected)
                .all(|(a, b)| (i32::from(*a) - *b).abs() < 15),
            "slot {index}: {pixel:?}"
        );
    }
    let clip = capture(
        &fixture.0,
        Some((2.0, 4.0)),
        Instant::now() + Duration::from_secs(15),
        &|| true,
        std::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!(clip.interval_ms, (2000, 4000));
    assert!(clip
        .targets_ms
        .iter()
        .all(|target| (2000..4000).contains(target)));
}

#[tokio::test]
async fn cancelled_capture_leaves_input_owned_and_does_not_spawn_frames() {
    let fixture = Fixture::new(include_bytes!("fixtures/colors.mp4"));
    let error = capture(
        &fixture.0,
        None,
        Instant::now() + Duration::from_secs(3),
        &|| true,
        std::future::ready(()),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(fixture.0.exists());
}

#[tokio::test]
async fn revoked_owner_refuses_the_next_stage_without_waiting_for_cancellation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Container validation succeeds, but probing this trackless movie would
    // fail with InvalidData. An Interrupted result must come before probing,
    // not only from the eventual publication guard.
    let fixture = Fixture::new(&reference_movie(&atom(b"url ", &[0, 0, 0, 1]), 1));
    validate_container(&fixture.0).unwrap();
    let checks = AtomicUsize::new(0);
    let error = capture(
        &fixture.0,
        None,
        Instant::now() + Duration::from_secs(3),
        &|| checks.fetch_add(1, Ordering::SeqCst) == 0,
        std::future::pending(),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    assert!(fixture.0.exists());
}
