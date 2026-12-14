//! The app's logo, drawn from the same SVG as the app icon (`macos/xctx.svg`).

use std::sync::{Arc, LazyLock};

use gpui::{Image, ImageFormat, Img, Pixels, Styled, img};

/// The icon's SVG, built into the binary so drawing it never reads a file.
static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        include_bytes!("../../../macos/xctx.svg").to_vec(),
    ))
});

/// The logo as a square image `size` wide. The SVG keeps Apple's icon margin, so the tile fills about four fifths
/// of it.
pub(crate) fn logo(size: Pixels) -> Img {
    img(LOGO.clone()).size(size).flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_the_app_icon_svg() {
        let text = std::str::from_utf8(LOGO.bytes()).unwrap_or_default();
        assert!(text.starts_with("<svg"), "{text}");
        assert_eq!(LOGO.format(), ImageFormat::Svg);
    }
}
