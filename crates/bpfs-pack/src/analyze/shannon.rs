/// Byte histogram for Shannon entropy, fed incrementally.
pub struct EntropyStream {
    counts: [u64; 256],
    total: u64,
}

/// Scales bits per byte (0..=8) to a percentage (0..=100).
const PERCENT_PER_BIT: f64 = 100.0 / 8.0;

impl EntropyStream {
    pub fn new() -> Self {
        Self {
            counts: [0; 256],
            total: 0,
        }
    }

    pub fn feed_slice(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        for &b in data {
            self.counts[b as usize] += 1;
        }
    }

    /// Shannon entropy of everything fed so far, as a percentage of the
    /// 8-bit maximum (0 for constant data, 100 for uniformly random bytes).
    pub fn entropy(&self) -> f64 {
        let total = self.total as f64;
        let bits: f64 = self
            .counts
            .iter()
            .filter(|&&c| c != 0)
            .map(|&c| {
                let p = c as f64 / total;
                -p * p.log2()
            })
            .sum();
        bits * PERCENT_PER_BIT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_extremes() {
        let mut constant = EntropyStream::new();
        constant.feed_slice(&[7u8; 4096]);
        assert_eq!(constant.entropy(), 0.0);

        let mut uniform = EntropyStream::new();
        let all: Vec<u8> = (0..=255).collect();
        uniform.feed_slice(&all);
        uniform.feed_slice(&all);
        assert!((uniform.entropy() - 100.0).abs() < 1e-9);

        assert_eq!(EntropyStream::new().entropy(), 0.0);
    }
}
