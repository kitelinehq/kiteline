//! QR codes in the terminal (works over SSH on a headless box).

use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};

pub fn render(text: &str) -> String {
    match QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L) {
        // Light modules drawn as blocks: scans on both dark and light terminal themes.
        Ok(code) => code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build(),
        Err(_) => String::from("(link too long for a QR code)"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_blocks() {
        let s = super::render("https://example.trycloudflare.com/#pair=abc123");
        assert!(s.lines().count() > 10);
        assert!(s.contains('█') || s.contains('▀') || s.contains('▄'));
    }
}
