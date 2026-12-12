//! Damaged input must produce errors or partial data, never panics or hangs.

use std::path::Path;

use hspice_core::{ReadOptions, StreamOptions, WaveformFile};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// xorshift64*, so failures are reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A value in `0..bound`.
    fn below(&mut self, bound: usize) -> usize {
        // The remainder is below `bound`, so it always fits in usize.
        usize::try_from(self.next() % bound as u64).unwrap_or_default()
    }
}

fn exercise(bytes: Vec<u8>) {
    let Ok(file) = WaveformFile::from_bytes(bytes) else {
        return;
    };
    let _ = file.row_count(0);
    let _ = file.read(&ReadOptions::new());
    let _ = file.read(&ReadOptions::new().rows(3..7));
    let _ = file.read(&ReadOptions::new().scale_range(0.0..=1e-9));
    if let Ok(chunks) = file.stream(&StreamOptions::new().chunk_rows(5)) {
        for chunk in chunks.take(10_000) {
            if chunk.is_err() {
                break;
            }
        }
    }
}

#[test]
fn mutated_examples_do_not_panic() -> TestResult {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for name in [
        "test_9601.tr0",
        "test_2001.tr0",
        "test_9601.ac0",
        "test_9601.sw0",
        "test_2013.sw0",
        "test_ascii_2001.sw0",
    ] {
        let original = std::fs::read(dir.join(name))?;
        for case in 0..600 {
            let mut bytes = original.clone();
            match case % 3 {
                // Flip bytes, mostly in the header and record framing.
                0 => {
                    for _ in 0..=rng.below(8) {
                        let limit = if rng.below(2) == 0 {
                            1024.min(bytes.len())
                        } else {
                            bytes.len()
                        };
                        let at = rng.below(limit);
                        bytes[at] = rng.next().to_le_bytes()[0];
                    }
                }
                // Truncate anywhere.
                1 => bytes.truncate(rng.below(bytes.len())),
                // Overwrite a 4-byte word with an extreme value.
                _ => {
                    let at = rng.below(bytes.len().saturating_sub(4).max(1));
                    let word: [u8; 4] = match rng.below(4) {
                        0 => i32::MAX.to_le_bytes(),
                        1 => (-1_i32).to_le_bytes(),
                        2 => 0_i32.to_le_bytes(),
                        _ => 1e30_f32.to_le_bytes(),
                    };
                    let end = (at + 4).min(bytes.len());
                    bytes[at..end].copy_from_slice(&word[..end - at]);
                }
            }
            exercise(bytes);
        }
    }
    Ok(())
}

#[test]
fn tiny_and_degenerate_inputs_do_not_panic() {
    for bytes in [
        &b""[..],
        b"\x04\0\0\0",
        b"Title: x\n",
        b"Title: x\nNo. Variables: 99999999999\nValues:\n",
        b"Title: x\nNo. Variables: 1\nNo. Points: 18446744073709551615\nVariables:\n 0 t time\nBinary:\n",
        b"   1   0   0   09601\n",
        b"\x04\0\0\0\x01\0\0\0\x04\0\0\0\xff\xff\xff\x7f",
    ] {
        exercise(bytes.to_vec());
    }
}
