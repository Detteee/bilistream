//! Fonts the 「查询」 card is drawn with — FontLibrary v2.
//!
//! 「我的字体」 is a dynamic entry list (stable id + label + source + install
//! state). The five LXGW downloads are templates only. Title emoji stay on a
//! separate outline face that is never in the random body pool.

mod download;
mod model;
mod ops;

pub use model::{
    CardFontStatus, EntryView, FontEntry, FontLibrary, FontSource, InstallState, InstalledAsset,
    LibraryView, TemplateView,
};
pub use ops::{
    adopt, apply, create_entry, delete_entry, install_entry, library, patch_entry, preview_png,
    select_fonts, status, status_lossy, upload_file, CreateFontBody, FontsUpdate, InstallFontBody,
    PatchFontBody, SelectFontsBody,
};

use axum::http::StatusCode;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// Entry ids with an in-flight install (panel shows 「安装中」).
pub(crate) static INSTALLING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

#[derive(Debug)]
pub struct InstallError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl InstallError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn busy() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "card_font_busy",
            "字体正在安装，请稍候",
        )
    }

    pub(crate) fn unknown(id: &str) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "card_font_source",
            format!("未知的字体：{id}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    #[test]
    fn rejects_bytes_that_are_not_a_cjk_font() {
        assert!(!crate::notify::qq::card::validate_font_bytes(b"not a font"));
    }

    #[test]
    fn emoji_bytes_are_not_accepted_as_cjk() {
        assert!(!crate::notify::qq::card::validate_emoji_font_bytes(
            b"not a font"
        ));
        assert!(!crate::notify::qq::card::validate_font_bytes(b"not a font"));
    }

    #[test]
    fn empty_library_projects_templates_only() {
        let store = TestStore::new("card-font-status-v2");
        let view = status_lossy(&store.1);
        assert!(view.entries.is_empty());
        assert!(view.fonts.is_empty());
        assert_eq!(view.templates.len(), 5);
        assert!(view.active.is_empty());
        assert_eq!(view.installed_bytes, 0);
        assert_eq!(view.emoji.id, "openmoji");
        assert!(!view.emoji.active);
        assert!(!view.fonts.iter().any(|font| font.id == "openmoji"));
    }
}
