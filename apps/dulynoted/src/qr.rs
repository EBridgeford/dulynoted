//! A QR code as terminal text. The pairing link is the only caller today, but the renderer is
//! plain: encode any text, draw the modules with unicode half blocks.
//!
//! Why half blocks: one character cell is about twice as tall as it is wide, so two module
//! rows per line keeps the symbol square, and the quiet zone the scanner needs is part of the
//! drawing. In a terminal the exact colours matter (a QR code is read as dark-on-light, and a
//! dark terminal inverts one), so `ansi` draws black modules on a white background instead of
//! trusting the palette.
use qrcode::{Color, QrCode};

/// Light margin on every side. The QR spec asks for four; two keeps the symbol narrow enough
/// to fit a phone-sized terminal, and the scanner reads it back at two (checked by hand).
const QUIET_ZONE: usize = 2;

/// Render `text` as a QR code whose lines end in `\n`. `ansi` wraps every line in explicit
/// black-on-white SGR codes so it reads in any terminal theme; without it the blocks are plain
/// and the caller's colours decide.
pub(crate) fn render(text: &str, ansi: bool) -> Result<String, String> {
    let code = QrCode::new(text.as_bytes())
        .map_err(|error| format!("cannot make a QR code of that text: {error}"))?;
    Ok(draw(&code, ansi))
}

fn draw(code: &QrCode, ansi: bool) -> String {
    let width = code.width();
    let size = width + 2 * QUIET_ZONE;
    let dark = |x: usize, y: usize| -> bool {
        let (column, row) = (x.wrapping_sub(QUIET_ZONE), y.wrapping_sub(QUIET_ZONE));
        column < width && row < width && code[(column, row)] == Color::Dark
    };
    // Two module rows per character row; an odd height gets one more light row at the bottom
    // (the quiet zone is already 2, one more does no harm).
    let rows = size + size % 2;
    let mut out = String::new();
    for y in (0..rows).step_by(2) {
        if ansi {
            out.push_str("\x1b[30;107m");
        }
        for x in 0..size {
            let top = dark(x, y);
            let bottom = y + 1 < size && dark(x, y + 1);
            out.push(match (top, bottom) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            });
        }
        if ansi {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const LINK: &str = "https://notes.example.com/#pair=ABCDE-FGHIJ";

    fn plain_lines() -> Vec<String> {
        render(LINK, false)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Drop SGR sequences so the ANSI and plain drawings can be compared by eye and by len.
    fn strip_ansi(line: &str) -> String {
        let mut out = String::new();
        let mut rest = line;
        while let Some(start) = rest.find('\u{1b}') {
            out.push_str(&rest[..start]);
            let escape = &rest[start..];
            rest = match escape.find('m') {
                Some(end) => &escape[end + 1..],
                None => "",
            };
        }
        out.push_str(rest);
        out
    }

    #[test]
    fn dimensions_are_square_and_lines_are_equal_width() {
        let lines = plain_lines();
        let width = lines[0].chars().count();
        assert!(width > 4, "{width}");
        assert!(lines.len() > 4, "{}", lines.len());
        for line in &lines {
            assert_eq!(line.chars().count(), width, "{line:?}");
        }
        // The symbol is square: the character grid is half as tall as wide, plus the possible
        // padding row.
        let module_rows = 2 * lines.len();
        assert!(
            module_rows == width || module_rows == width + 1,
            "{module_rows} rows vs {width} columns"
        );
    }

    #[test]
    fn quiet_zone_is_two_modules_of_light() {
        let lines = plain_lines();
        // The first character row covers two whole quiet rows.
        assert!(
            lines[0].chars().all(|character| character == ' '),
            "{:?}",
            lines[0]
        );
        for line in &lines {
            let chars: Vec<char> = line.chars().collect();
            assert!(
                chars[0] == ' ' && chars[1] == ' ',
                "left quiet zone: {line:?}"
            );
            assert!(chars[chars.len() - 1] == ' ', "right quiet zone: {line:?}");
            assert!(chars[chars.len() - 2] == ' ', "right quiet zone: {line:?}");
        }
        // The finder pattern's top-left module is dark, so the first module row starts with a
        // block right after the quiet zone.
        let first_module_row: Vec<char> = lines[1].chars().collect();
        assert!(
            matches!(first_module_row[2], '\u{2588}' | '\u{2580}'),
            "{:?}",
            lines[1]
        );
    }

    #[test]
    fn rendering_is_deterministic() {
        assert_eq!(render(LINK, false), render(LINK, false));
        assert_eq!(render(LINK, true), render(LINK, true));
    }

    #[test]
    fn ansi_wraps_the_same_drawing_in_black_on_white() {
        let plain = render(LINK, false).unwrap();
        let ansi = render(LINK, true).unwrap();
        assert!(ansi.contains("\x1b[30;107m"), "{ansi:?}");
        assert!(ansi.contains("\x1b[0m"));
        let stripped: String = ansi
            .lines()
            .map(|line| format!("{}\n", strip_ansi(line)))
            .collect();
        assert_eq!(stripped, plain);
    }

    #[test]
    fn a_different_text_makes_a_different_symbol() {
        let other = render("https://notes.example.com/#pair=ZZZZZ-ZZZZZ", false).unwrap();
        assert_ne!(render(LINK, false).unwrap(), other);
    }

    #[test]
    fn text_that_cannot_fit_is_an_error_not_a_panic() {
        let message = render(&"a".repeat(10_000), false).unwrap_err();
        assert!(message.contains("QR code"), "{message}");
    }

    /// Manual end-to-end check (ignored): write the plain drawing to `DULYNOTED_QR_DUMP` so a
    /// throwaway script can rasterise exactly the modules this renderer draws and a decoder can
    /// read the link back. Not part of the gate.
    #[test]
    #[ignore = "manual: writes the drawing named by DULYNOTED_QR_DUMP"]
    fn dump_for_manual_decode() {
        let Some(path) = std::env::var_os("DULYNOTED_QR_DUMP") else {
            return;
        };
        let text = std::env::var("DULYNOTED_QR_TEXT").unwrap_or_else(|_| LINK.to_owned());
        std::fs::write(path, render(&text, false).unwrap()).unwrap();
    }
}
