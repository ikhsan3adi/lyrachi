//! Glyph data extracted from Fusion Pixel 8px monospaced (see `tools/gen_glyphs.py`).
//!
//! The binary is a big-endian-free, little-endian layout: a u32 glyph count,
//! the sorted u16 code points, then one 8-byte bitmap per glyph.

const DATA: &[u8] = include_bytes!("../../../assets/glyphs8.bin");
const HEADER: usize = 4;
const CODE: usize = 2;
const BITMAP: usize = 8;

pub fn bitmap(ch: char) -> Option<[u8; 8]> {
    let count = u32::from_le_bytes(DATA.get(..HEADER)?.try_into().ok()?) as usize;
    let codes_end = HEADER.checked_add(count.checked_mul(CODE)?)?;
    let codes = DATA.get(HEADER..codes_end)?;
    let bitmaps = DATA.get(codes_end..)?;
    if bitmaps.len() != count.checked_mul(BITMAP)? {
        return None;
    }

    let target = u16::try_from(u32::from(ch)).ok()?;
    let (mut low, mut high) = (0usize, count);
    while low < high {
        let mid = low + (high - low) / 2;
        let code = u16::from_le_bytes(codes.get(mid * CODE..mid * CODE + CODE)?.try_into().ok()?);
        match code.cmp(&target) {
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
            std::cmp::Ordering::Equal => {
                let start = mid * BITMAP;
                return bitmaps.get(start..start + BITMAP)?.try_into().ok();
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cjk_kana_hangul_and_extended_latin() {
        assert!(bitmap('世').is_some());
        assert!(bitmap('あ').is_some());
        assert!(bitmap('한').is_some());
        assert!(bitmap('ł').is_some());
        assert!(bitmap('Ş').is_some());
    }

    #[test]
    fn keeps_the_source_orientation_and_baseline() {
        // Rows taken from the Fusion Pixel BDF: bit 0 is the leftmost pixel,
        // and a 2-row glyph with y_offset 2 sits on the lower middle rows.
        assert_eq!(bitmap('ł').unwrap(), [0, 3, 2, 6, 3, 2, 2, 0]);
        assert_eq!(bitmap('ー').unwrap(), [0, 0, 0, 1, 126, 0, 0, 0]);
        assert_eq!(bitmap('世').unwrap(), [0, 42, 42, 127, 42, 58, 2, 126]);
    }

    #[test]
    fn leaves_font8x8_and_unsupported_code_points_alone() {
        assert!(bitmap('A').is_none());
        assert!(bitmap('Ω').is_none());
        assert!(bitmap('ก').is_none());
        assert!(bitmap('\u{10348}').is_none());
    }

    #[test]
    fn stores_sorted_code_points() {
        let count = u32::from_le_bytes(DATA[..HEADER].try_into().unwrap()) as usize;
        let mut previous = 0u16;
        for index in 0..count {
            let start = HEADER + index * CODE;
            let code = u16::from_le_bytes(DATA[start..start + CODE].try_into().unwrap());
            assert!(code > previous, "code points are not strictly sorted");
            previous = code;
        }
    }
}
