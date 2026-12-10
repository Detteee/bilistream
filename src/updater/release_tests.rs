use super::*;

#[test]
fn exact_release_sources_reject_other_repositories_and_untrusted_urls() {
    assert!(Source::parse(
        "https://github.com/Detteee/bilistream/releases/download/v1.0/bilistream_linux.tar.gz"
    )
    .is_ok());
    for url in [
        "http://github.com/Detteee/bilistream/releases/download/v1.0/bilistream_linux.tar.gz",
        "https://github.com/other/bilistream/releases/download/v1.0/bilistream_linux.tar.gz",
        "https://github.com/Detteee/bilistream/releases/latest/download/bilistream_linux.tar.gz",
        "https://github.com@localhost/Detteee/bilistream/releases/download/v1.0/bilistream_linux.tar.gz",
        "https://github.com/Detteee/bilistream/releases/download/v1.0/bilistream_linux.tar.gz?token=private",
        "https://github.com/Detteee/bilistream/releases/download/v1.0/not-linux.zip",
    ] { assert!(Source::parse(url).is_err(), "{url}"); }
}

#[test]
fn checksum_requires_exact_unique_asset_and_valid_digest() {
    let name = "bilistream_linux.tar.gz";
    let digest = "01".repeat(32);
    let valid = format!("{}  other.zip\n{digest}  {name}\n", "ab".repeat(32));
    assert_eq!(checksum(valid.as_bytes(), name).unwrap(), [1; 32]);
    for invalid in [
        format!("{digest}  wrong.tar.gz\n"),
        format!("{digest}  ../{name}\n"),
        format!("{digest}  {name}\n{digest}  {name}\n"),
        format!("{}  {name}\n", "g".repeat(64)),
        format!("{digest}  {name} extra\n"),
    ] {
        assert!(checksum(invalid.as_bytes(), name).is_err());
    }
}

#[test]
fn asset_selection_never_uses_keyword_fallbacks() {
    let asset = super::super::ReleaseAsset {
        name: "not-bilistream_linux.tar.gz".into(),
        browser_download_url: String::new(),
        size: 1,
    };
    assert!(get_platform_asset(&[asset]).is_none());
}

#[test]
fn selected_asset_and_checksum_must_belong_to_the_same_release() {
    let name = if cfg!(windows) {
        "bilistream_windows.zip"
    } else if cfg!(target_os = "macos") {
        "bilistream_for_macos.tar.gz"
    } else {
        "bilistream_linux.tar.gz"
    };
    let base = "https://github.com/Detteee/bilistream/releases/download/v1.0";
    let source = Source::parse(&format!("{base}/{name}")).unwrap();
    let raw = serde_json::json!({"tag_name":"v1.0","name":"synthetic release","body":"","html_url":"", "assets":[
        {"name":name,"browser_download_url":format!("{base}/{name}"),"size":100},
        {"name":"SHA256SUMS","browser_download_url":format!("{base}/SHA256SUMS"),"size":256}
    ]});
    assert_eq!(
        source
            .validate_release(&serde_json::from_value(raw.clone()).unwrap())
            .unwrap()
            .1,
        100
    );
    for change in [
        "tag",
        "asset_url",
        "size",
        "checksum_url",
        "duplicate",
        "missing",
    ] {
        let mut invalid = raw.clone();
        match change {
            "tag" => invalid["tag_name"] = "v2.0".into(),
            "asset_url" => {
                invalid["assets"][0]["browser_download_url"] = "https://example.test/archive".into()
            }
            "size" => {
                invalid["assets"][0]["size"] =
                    (super::super::package::MAX_COMPRESSED_BYTES + 1).into()
            }
            "checksum_url" => {
                invalid["assets"][1]["browser_download_url"] =
                    "https://example.test/SHA256SUMS".into()
            }
            "duplicate" => {
                let duplicated = invalid["assets"][0].clone();
                invalid["assets"].as_array_mut().unwrap().push(duplicated);
            }
            _ => {
                invalid["assets"].as_array_mut().unwrap().pop();
            }
        }
        assert!(
            source
                .validate_release(&serde_json::from_value(invalid).unwrap())
                .is_err(),
            "{change}"
        );
    }
}
