use std::net::IpAddr;

use sha1::{Digest, Sha1};

/// Byte length of a BEP 33 scrape Bloom filter (256 bytes = 2048 bits).
pub const BLOOM_BYTES: usize = 256;
/// Bit capacity of a BEP 33 scrape Bloom filter.
pub const BLOOM_BITS: usize = BLOOM_BYTES * 8;
const BLOOM_K: f64 = 2.0;

/// BEP 33 256-byte (2048-bit, k=2) Bloom filter for estimating swarm seeder/leecher counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BloomFilter {
    bits: [u8; BLOOM_BYTES],
}

impl Default for BloomFilter {
    fn default() -> Self {
        Self::empty()
    }
}

impl BloomFilter {
    /// Create an empty (all-zero) Bloom filter.
    pub fn empty() -> Self {
        Self {
            bits: [0u8; BLOOM_BYTES],
        }
    }

    /// Construct a Bloom filter from raw wire bytes, rejecting any length other than 256 bytes.
    pub fn from_bytes(raw: &[u8]) -> Option<Self> {
        let bits: [u8; BLOOM_BYTES] = raw.try_into().ok()?;
        Some(Self { bits })
    }

    /// Return the underlying 256-byte filter slice.
    pub fn as_bytes(&self) -> &[u8; BLOOM_BYTES] {
        &self.bits
    }

    /// Merge another BEP 33 Bloom filter into this one via bitwise OR.
    pub fn merge(&mut self, other: &Self) {
        for (dst, src) in self.bits.iter_mut().zip(other.bits.iter()) {
            *dst |= *src;
        }
    }

    /// Return the number of set bits (`1`s) in the filter.
    pub fn count_ones(&self) -> u32 {
        self.bits.iter().map(|b| b.count_ones()).sum()
    }

    /// Return `true` if no bits are set.
    pub fn is_empty(&self) -> bool {
        self.count_ones() == 0
    }

    /// Insert an IP address into the filter using SHA-1 and two 11-bit indices.
    pub fn insert_ip(&mut self, ip: IpAddr) {
        let mut hasher = Sha1::new();
        match ip {
            IpAddr::V4(v4) => hasher.update(v4.octets()),
            IpAddr::V6(v6) => hasher.update(v6.octets()),
        }
        let digest = hasher.finalize();
        let idx1 = (usize::from(digest[0]) | (usize::from(digest[1]) << 8)) % BLOOM_BITS;
        let idx2 = (usize::from(digest[2]) | (usize::from(digest[3]) << 8)) % BLOOM_BITS;
        self.set_bit(idx1);
        self.set_bit(idx2);
    }

    fn set_bit(&mut self, bit_idx: usize) {
        let idx = bit_idx % BLOOM_BITS;
        self.bits[idx / 8] |= 1 << (idx % 8);
    }

    /// Estimate the unique element cardinality using the BEP 33 estimator:
    /// `n = ln(zeros / m) / (k * ln(1 - 1/m))`.
    pub fn estimate_count(&self) -> u32 {
        let ones = self.count_ones();
        if ones == 0 {
            return 0;
        }
        let m = BLOOM_BITS as f64;
        let zeros = (BLOOM_BITS.saturating_sub(ones as usize)).max(1) as f64;
        let est = (zeros / m).ln() / (BLOOM_K * (1.0 - 1.0 / m).ln());
        if !est.is_finite() || est <= 0.0 {
            0
        } else {
            est.round().clamp(0.0, u32::MAX as f64) as u32
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn from_bytes_validates_exact_length() {
        assert!(BloomFilter::from_bytes(&[0u8; 255]).is_none());
        assert!(BloomFilter::from_bytes(&[0u8; 257]).is_none());
        assert!(BloomFilter::from_bytes(&[0u8; BLOOM_BYTES]).is_some());
    }

    #[test]
    fn merge_and_estimate_count_scale_reasonably() {
        let mut a = BloomFilter::empty();
        assert_eq!(a.estimate_count(), 0);

        for i in 1..=50u8 {
            a.insert_ip(IpAddr::V4(Ipv4Addr::new(198, 51, 100, i)));
        }
        let est_a = a.estimate_count();
        assert!((40..=60).contains(&est_a), "unexpected estimate {est_a}");

        let mut b = BloomFilter::empty();
        for i in 26..=75u8 {
            b.insert_ip(IpAddr::V4(Ipv4Addr::new(198, 51, 100, i)));
        }
        a.merge(&b);
        let est_merged = a.estimate_count();
        assert!(
            (60..=90).contains(&est_merged),
            "unexpected merged estimate {est_merged}"
        );

        let saturated = BloomFilter::from_bytes(&[0xFF; BLOOM_BYTES]).unwrap();
        assert!(saturated.estimate_count() > 5000);
    }
}
