//! Celdas sintéticas deterministas: se generan al pedirlas y no ocupan memoria.

use std::fmt::Write as _;

fn mix(row: usize, col: usize) -> u64 {
    let mut x = (row as u64) << 20 ^ col as u64 ^ 0x9E37_79B9_7F4A_7C15;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Texto de la celda, o `None` si es nula. La primera columna es el número de fila.
pub fn cell(row: usize, col: usize) -> Option<String> {
    if col == 0 {
        return Some((row + 1).to_string());
    }
    let h = mix(row, col);
    if h.is_multiple_of(10) {
        return None;
    }
    let mut out = String::new();
    let written = match col % 5 {
        0 => write!(out, "{}", h as i32),
        1 => write!(out, "{}.{:02}", h % 1_000_000, (h >> 32) % 100),
        2 => write!(
            out,
            "2026-{:02}-{:02} {:02}:{:02}",
            h % 12 + 1,
            (h >> 8) % 28 + 1,
            (h >> 16) % 24,
            (h >> 24) % 60
        ),
        3 => write!(out, "cliente_{:08x}", h as u32),
        _ => write!(
            out,
            "Texto largo con acentos, ñ y 日本語: {h:016x} {h:016x} {h:016x} {h:016x}"
        ),
    };
    written.expect("escribir en un String no falla");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::cell;

    #[test]
    fn cells_are_deterministic_and_mixed() {
        assert_eq!(cell(999_999, 0).as_deref(), Some("1000000"));
        assert_eq!(cell(123, 7), cell(123, 7));
        let nulls = (0..1_000).filter(|row| cell(*row, 3).is_none()).count();
        assert!((50..200).contains(&nulls), "nulos: {nulls}");
    }
}
