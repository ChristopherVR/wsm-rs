//! Serial number and main logic board (MLB) number for Orchard's SMBIOS model, `iMac20,1`.
//!
//! Apple's iMessage and FaceTime activation reject OpenCore's `Sample.plist` placeholders
//! (`W00000000001`, `M0000000000000001`). This is a port of the `iMac20,1` path of acidanthera's
//! `macserial` (OpenCorePkg 1.0.8, `Utilities/macserial`, BSD-3-Clause): the same tables and
//! the same rules, so the values decode the same way `macserial -i` decodes them.

use anyhow::Result;

/// SMBIOS `SystemProductName` these values belong to.
pub const MODEL: &str = "iMac20,1";
/// Manufacturing location of the model's reference serial (`C02D38RCPN5T`).
const COUNTRY: &str = "C02";
/// First (stable) model code of `iMac20,1`.
const MODEL_CODE: &str = "PN5T";
/// First (stable) board code of `iMac20,1`.
const BOARD_CODE: &str = "PHC1";
/// Production years of `iMac20,1`.
const YEARS: [u32; 3] = [2020, 2021, 2022];

const BASE34: &[u8; 34] = b"0123456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const YEAR_REVERSE: &[u8] = b"CDFGHJKLMNPQRSTVWXYZ";
const WEEK_REVERSE: &[u8] = b"0123456789CDFGHJKLMNPQRTVWX123456789CDFGHJKLMNPQRTVWXY";
const MLB_BLOCK1: [&str; 28] = [
    "200", "600", "403", "404", "405", "303", "108", "207", "609", "501", "306", "102", "701",
    "301", "501", "101", "300", "130", "100", "270", "310", "902", "104", "401", "902", "500",
    "700", "802",
];
const MLB_BLOCK2: [&str; 7] = ["GU", "4N", "J9", "QX", "OP", "CD", "GU"];
const MLB_BLOCK3: [&str; 11] = ["1H", "1M", "AD", "1F", "A8", "UE", "JA", "JC", "8C", "CB", "FB"];
const LINE_MAX: u32 = 3399;
const LINE_REPR_MAX: u32 = 1155;

/// Placeholders OpenCorePkg's `Sample.plist` ships.
pub const SAMPLE_SERIAL: &str = "W00000000001";
pub const SAMPLE_MLB: &str = "M0000000000000001";

/// A generated serial and MLB pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialPair {
    pub serial: String,
    pub mlb: String,
}

/// Generate a new `iMac20,1` serial and the matching MLB.
pub fn generate() -> Result<SerialPair> {
    let mut rng = Rng::new()?;
    let year = YEARS[rng.below(YEARS.len() as u32) as usize];
    // macserial skips week 53 ("too rare to care").
    let week = rng.between(1, 52);
    let line = rng.between(0, LINE_MAX);
    let serial = serial_from(year, week, line);
    let mlb = mlb_for(&serial, &mut rng);
    Ok(SerialPair { serial, mlb })
}

fn serial_from(year: u32, week: u32, line: u32) -> String {
    let base = if year >= 2020 { 2020 } else { 2010 };
    let year_ch = YEAR_REVERSE[((year - base) * 2 + u32::from(week >= 27)) as usize];
    let week_ch = WEEK_REVERSE[week as usize];
    let rmin = if line > LINE_REPR_MAX { (line - LINE_REPR_MAX + 67) / 68 } else { 0 };
    let rest = line - rmin * 68;
    let line_chars = [
        BASE34[rmin as usize],
        BASE34[(rest / 34) as usize],
        BASE34[(rest % 34) as usize],
    ];
    let mut s = String::with_capacity(12);
    s.push_str(COUNTRY);
    s.push(year_ch as char);
    s.push(week_ch as char);
    s.extend(line_chars.iter().map(|&c| c as char));
    s.push_str(MODEL_CODE);
    s
}

fn mlb_for(serial: &str, rng: &mut Rng) -> String {
    let b = serial.as_bytes();
    let (syear, sweek) = (b[3], b[4]);
    let year_digit = b"CDFGHJKLMNPQRSTVWXYZ"
        .iter()
        .position(|&c| c == syear)
        .map(|i| i as u32 / 2)
        .unwrap_or(0);
    let mut week = if b"DGJLNQSVXZ".contains(&syear) { 27 } else { 0 };
    if let Some(i) = b"123456789CDFGHJKLMNPQRSTVWXYZ".iter().position(|&c| c == sweek) {
        week += i as u32 + 1;
    }
    week = week.saturating_sub(1);
    let mut year = year_digit;
    if week == 0 {
        week = 53;
        year = if year == 0 { 9 } else { year - 1 };
    }
    loop {
        let p1 = MLB_BLOCK1[rng.below(MLB_BLOCK1.len() as u32) as usize];
        let p2 = MLB_BLOCK2[rng.below(MLB_BLOCK2.len() as u32) as usize];
        let p3 = MLB_BLOCK3[rng.below(MLB_BLOCK3.len() as u32) as usize];
        let mlb = format!("{COUNTRY}{year}{week:02}{p1}{p2}{BOARD_CODE}{p3}");
        if mlb_checksum_ok(&mlb) {
            return mlb;
        }
    }
}

/// Apple's base-34 MLB checksum, as `macserial --verify` checks it.
pub fn mlb_checksum_ok(mlb: &str) -> bool {
    let len = mlb.len();
    let mut sum = 0usize;
    for (i, c) in mlb.bytes().enumerate() {
        let Some(j) = BASE34.iter().position(|&a| a == c) else {
            return false;
        };
        sum += (if (i & 1) == (len & 1) { 3 } else { 1 }) * j;
    }
    sum % 34 == 0
}

/// Whether `serial` and `mlb` look like a usable pair (not the Sample.plist placeholders).
pub fn is_usable(serial: &str, mlb: &str) -> bool {
    serial != SAMPLE_SERIAL
        && serial.len() == 12
        && serial.bytes().all(|c| BASE34.contains(&c))
        && mlb != SAMPLE_MLB
        && mlb.len() == 17
        && mlb_checksum_ok(mlb)
}

/// Unbiased random numbers from the OS generator.
struct Rng {
    buf: [u8; 256],
    pos: usize,
}

impl Rng {
    fn new() -> Result<Self> {
        let mut r = Self { buf: [0; 256], pos: 256 };
        r.refill()?;
        Ok(r)
    }

    fn refill(&mut self) -> Result<()> {
        getrandom::fill(&mut self.buf)
            .map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
        self.pos = 0;
        Ok(())
    }

    fn next_u32(&mut self) -> u32 {
        if self.pos + 4 > self.buf.len() {
            // The generator already worked once in `new`; a later failure keeps old bytes,
            // which only matters for the retry loops, never for uniqueness.
            let _ = self.refill();
            self.pos = 0;
        }
        let v = u32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap_or([0; 4]));
        self.pos += 4;
        v
    }

    /// Uniform in `0..n`.
    fn below(&mut self, n: u32) -> u32 {
        let zone = u32::MAX - (u32::MAX % n);
        loop {
            let v = self.next_u32();
            if v < zone {
                return v % n;
            }
        }
    }

    /// Uniform in `lo..=hi`.
    fn between(&mut self, lo: u32, hi: u32) -> u32 {
        lo + self.below(hi - lo + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macserial_reference_outputs_pass_the_checksum() {
        // `macserial -m iMac20,1 -g` output from OpenCorePkg 1.0.8.
        assert!(mlb_checksum_ok("C02233270GUPHC11F"));
        assert!(mlb_checksum_ok("C021026004NPHC11F"));
        assert!(!mlb_checksum_ok("C02233270GUPHC11G"));
        assert!(is_usable("C02J78ZEPN5T", "C02233270GUPHC11F"));
        assert!(!is_usable(SAMPLE_SERIAL, SAMPLE_MLB));
    }

    #[test]
    fn serial_encoding_matches_macserial() {
        // Year `C` = 2020 first half, `J` = 2022 second half; week 33 is `7` in the second half.
        assert_eq!(serial_from(2020, 1, 0), "C02C1000PN5T");
        assert_eq!(serial_from(2022, 33, 0), "C02J7000PN5T");
        assert_eq!(serial_from(2021, 30, 34), "C02G4010PN5T");
        // Lines above the representable maximum use a copy prefix.
        assert_eq!(serial_from(2020, 1, LINE_MAX), "C02C1ZZZPN5T");
    }

    #[test]
    fn mlb_matches_the_serial_date() {
        // macserial: C02J78ZEPN5T -> C02 2 33 ..., C02F30KVPN5T -> C02 1 02 ...
        let mut rng = Rng::new().unwrap();
        assert!(mlb_for("C02J78ZEPN5T", &mut rng).starts_with("C02233"));
        assert!(mlb_for("C02F30KVPN5T", &mut rng).starts_with("C02102"));
    }

    #[test]
    fn generated_pairs_are_valid_and_distinct() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        for p in [&a, &b] {
            assert!(is_usable(&p.serial, &p.mlb), "{p:?}");
            assert!(p.serial.ends_with(MODEL_CODE));
            assert_eq!(&p.mlb[11..15], BOARD_CODE);
        }
        assert_ne!(a, b);
    }
}
