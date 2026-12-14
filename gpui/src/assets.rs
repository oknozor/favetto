//! Bundled assets for the GPUI client.
//!
//! The file-type icon pack is embedded with `include_bytes!` so the binary has
//! no runtime asset directory to locate. `gpui::AssetSource` serves the SVGs to
//! `svg()` elements; the icon paths and keys live in [`crate::file_icons`].

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

use crate::file_icons::FileIcon;

/// The embedded asset source registered in `main.rs` via `with_assets`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let bytes: Option<&'static [u8]> = match path {
            "icons/file_icons/file.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/file.svg"))
            }
            "icons/file_icons/folder.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder.svg"))
            }
            "icons/file_icons/folder_open.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder_open.svg"))
            }
            "icons/file_icons/folder_node.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder_node.svg"))
            }
            "icons/file_icons/folder_git.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder_git.svg"))
            }
            "icons/file_icons/folder_github.svg" => Some(include_bytes!(
                "../assets/icons/file_icons/folder_github.svg"
            )),
            "icons/file_icons/folder_src.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder_src.svg"))
            }
            "icons/file_icons/folder_test.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/folder_test.svg"))
            }
            "icons/file_icons/rust.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/rust.svg"))
            }
            "icons/file_icons/typescript.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/typescript.svg"))
            }
            "icons/file_icons/javascript.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/javascript.svg"))
            }
            "icons/file_icons/json.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/json.svg"))
            }
            "icons/file_icons/toml.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/toml.svg"))
            }
            "icons/file_icons/yaml.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/yaml.svg"))
            }
            "icons/file_icons/markdown.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/markdown.svg"))
            }
            "icons/file_icons/docker.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/docker.svg"))
            }
            "icons/file_icons/image.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/image.svg"))
            }
            "icons/file_icons/archive.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/archive.svg"))
            }
            "icons/file_icons/python.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/python.svg"))
            }
            "icons/file_icons/go.svg" => Some(include_bytes!("../assets/icons/file_icons/go.svg")),
            "icons/file_icons/c.svg" => Some(include_bytes!("../assets/icons/file_icons/c.svg")),
            "icons/file_icons/cpp.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/cpp.svg"))
            }
            "icons/file_icons/shell.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/shell.svg"))
            }
            "icons/file_icons/sql.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/sql.svg"))
            }
            "icons/file_icons/html.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/html.svg"))
            }
            "icons/file_icons/css.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/css.svg"))
            }
            "icons/file_icons/lock.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/lock.svg"))
            }
            "icons/file_icons/pdf.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/pdf.svg"))
            }
            "icons/file_icons/audio.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/audio.svg"))
            }
            "icons/file_icons/video.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/video.svg"))
            }
            "icons/file_icons/document.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/document.svg"))
            }
            "icons/file_icons/config.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/config.svg"))
            }
            "icons/file_icons/git.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/git.svg"))
            }
            "icons/file_icons/license.svg" => {
                Some(include_bytes!("../assets/icons/file_icons/license.svg"))
            }
            "icons/terminal.svg" => Some(include_bytes!("../assets/icons/terminal.svg")),
            _ => None,
        };
        Ok(bytes.map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        if path == "icons/file_icons" || path == "icons/file_icons/" {
            return Ok(FileIcon::ALL
                .iter()
                .map(|icon| {
                    let name = icon
                        .asset_path()
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    SharedString::from(name)
                })
                .collect());
        }
        if path == "icons" || path == "icons/" {
            return Ok(vec![SharedString::from("file_icons")]);
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_icons::FileIcon;

    #[test]
    fn every_file_icon_is_embedded_and_served() {
        let assets = Assets;
        for &icon in FileIcon::ALL {
            let bytes = assets
                .load(icon.asset_path())
                .expect("asset load must succeed")
                .expect("every icon variant must have an embedded SVG");
            let text = std::str::from_utf8(&bytes).expect("SVG is UTF-8");
            assert!(
                text.contains("<svg") && text.contains("viewBox=\"0 0 16 16\""),
                "unexpected SVG for {icon:?} at {}",
                icon.asset_path()
            );
        }
    }

    #[test]
    fn the_status_bar_terminal_icon_is_an_embedded_solid_svg() {
        let assets = Assets;
        let bytes = assets
            .load(crate::terminal::TERMINAL_ICON_PATH)
            .expect("asset load must succeed")
            .expect("the terminal icon must be embedded");
        let text = std::str::from_utf8(&bytes).expect("SVG is UTF-8");
        assert!(text.contains("<svg") && text.contains("viewBox=\"0 0 16 16\""));
        assert!(
            text.contains("fill-rule=\"evenodd\"") && text.contains("fill=\"#000000\""),
            "the terminal icon must be a solid filled mask, not an outline"
        );
    }

    #[test]
    fn unknown_assets_are_none_and_icon_directory_lists_every_file() {
        let assets = Assets;
        assert!(assets
            .load("icons/file_icons/missing.svg")
            .unwrap()
            .is_none());
        assert!(assets.load("not-an-asset").unwrap().is_none());

        let listed = assets.list("icons/file_icons").unwrap();
        assert_eq!(listed.len(), FileIcon::ALL.len());
        for &icon in FileIcon::ALL {
            let name = icon.asset_path().rsplit('/').next().unwrap_or_default();
            assert!(listed.iter().any(|entry| entry.as_ref() == name));
        }
        assert!(assets.list("unknown").unwrap().is_empty());
    }
}
