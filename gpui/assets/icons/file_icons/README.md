# Bundled file icons

The SVGs in this directory are a small, original monochrome icon pack drawn for
favetto (16x16 grid, single tintable alpha mask). They are licensed under the
same `MIT OR Apache-2.0` terms as the rest of the repository. GPUI renders them
as alpha masks and tints them with the active theme's text color, so the pack
works in both light and dark themes.

Icons are served by `gpui/src/assets.rs` through `gpui::AssetSource`; the
pure path-to-icon/MIME resolver lives in `gpui/src/file_icons.rs`.
