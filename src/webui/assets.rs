use std::path::Path;

// Missing assets must match the running binary, including feature branches.
// Downloading just index.html from main could leave an unbootable module graph.
macro_rules! asset {
    ($path:literal) => {
        ($path, include_bytes!(concat!("../../", $path)).as_slice())
    };
}

pub(crate) const BUNDLED_ASSETS: &[(&str, &[u8])] = &[
    asset!("webui/dist/index.html"),
    asset!("webui/dist/styles.css"),
    asset!("webui/dist/uploads.css"),
    asset!("webui/dist/shared.css"),
    asset!("webui/dist/responsive.css"),
    asset!("webui/dist/notify-workspace.css"),
    asset!("webui/dist/notify-resource-editors.css"),
    asset!("webui/dist/notify-resource-gallery.css"),
    asset!("webui/dist/js/main.js"),
    asset!("webui/dist/js/analytics.js"),
    asset!("webui/dist/js/notify.js"),
    asset!("webui/dist/js/shared.js"),
    asset!("webui/dist/js/theme.js"),
    asset!("webui/dist/icon.png"),
    asset!("webui/dist/icon-blue.png"),
    asset!("webui/public-dist/index.html"),
    asset!("webui/public-dist/icon.png"),
    asset!("webui/public-dist/icon-blue.png"),
    asset!("webui/public-dist/public.css"),
    asset!("webui/public-dist/js/main.js"),
];

pub(crate) fn missing_asset_count(directory: &Path) -> usize {
    BUNDLED_ASSETS
        .iter()
        .filter(|(path, _)| !directory.join(path).is_file())
        .count()
}

/// Bring the on-disk panel up to the bundled one.
///
/// The bundled copy has to match the running binary — a new binary serving last
/// release's `index.html` is a panel with yesterday's buttons missing, which
/// looks exactly like a feature that was never built. So a file that differs is
/// replaced, not just a file that is missing. Build outputs are the only thing
/// this touches; nothing the operator wrote lives under `webui/`.
pub(crate) fn install_missing_assets(directory: &Path) -> std::io::Result<usize> {
    let mut installed = 0;
    for (relative, bytes) in BUNDLED_ASSETS {
        let path = directory.join(relative);
        if std::fs::read(&path).ok().as_deref() == Some(*bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::config::write_file_atomic(&path, bytes)?;
        installed += 1;
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upgrade_replaces_a_stale_panel_and_installs_the_missing_files() {
        let directory =
            std::env::temp_dir().join(format!("bilistream-assets-{}", std::process::id()));
        std::fs::create_dir_all(directory.join("webui/dist")).unwrap();
        let index = directory.join("webui/dist/index.html");
        std::fs::write(&index, b"last release's panel").unwrap();
        install_missing_assets(&directory).unwrap();
        assert_ne!(
            std::fs::read(&index).unwrap(),
            b"last release's panel",
            "旧面板必须被新二进制里的替换掉，否则新增的按钮永远不出现"
        );
        assert_eq!(missing_asset_count(&directory), 0);
        assert_eq!(
            install_missing_assets(&directory).unwrap(),
            0,
            "第二次没有变化"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn every_admin_and_public_asset_is_bundled() {
        fn check(directory: &Path) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path);
                } else {
                    let relative = path.strip_prefix(env!("CARGO_MANIFEST_DIR")).unwrap();
                    assert!(
                        BUNDLED_ASSETS
                            .iter()
                            .any(|(name, _)| Path::new(name) == relative),
                        "unbundled asset: {relative:?}"
                    );
                }
            }
        }
        check(&Path::new(env!("CARGO_MANIFEST_DIR")).join("webui/dist"));
        check(&Path::new(env!("CARGO_MANIFEST_DIR")).join("webui/public-dist"));
    }
}
