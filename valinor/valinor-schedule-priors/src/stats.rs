//! Distributions: sparse histograms that add up across feeds, and weighted medians.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::constants::QUANTILES;

/// A histogram of integer bins, kept sparse so it adds across feeds exactly.
///
/// A value `v` falls in bin `floor(v / width)`. A quantile is read as the bin's middle,
/// so it is accurate to half a bin, or for a histogram of whole numbers ([`Histogram::whole`])
/// as the number itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Histogram {
    pub width: f64,
    /// Whether values are whole numbers, one to a bin.
    #[serde(default)]
    pub whole: bool,
    /// Stored as `[bin, count]` pairs: a feed's result is read back inside a tagged enum,
    /// where JSON object keys can't be read as integers.
    #[serde(with = "bins_as_pairs")]
    pub bins: BTreeMap<i64, u64>,
}

mod bins_as_pairs {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        bins: &BTreeMap<i64, u64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(bins.iter())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<i64, u64>, D::Error> {
        Ok(Vec::<(i64, u64)>::deserialize(deserializer)?
            .into_iter()
            .collect())
    }
}

impl Histogram {
    /// An empty histogram of bins `width` wide.
    pub fn new(width: f64) -> Self {
        Self {
            width,
            whole: false,
            bins: BTreeMap::new(),
        }
    }

    /// An empty histogram of whole numbers (seconds, stops).
    pub fn whole() -> Self {
        Self {
            width: 1.0,
            whole: true,
            bins: BTreeMap::new(),
        }
    }

    /// The value a bin stands for.
    #[expect(clippy::cast_precision_loss, reason = "bin indices are small")]
    fn value(&self, bin: i64) -> f64 {
        if self.whole {
            bin as f64
        } else {
            (bin as f64 + 0.5) * self.width
        }
    }

    /// Adds `weight` observations of `value`. Values that are not finite are ignored.
    pub fn add(&mut self, value: f64, weight: u64) {
        if !value.is_finite() || weight == 0 {
            return;
        }
        // Bins of any real measurement are far inside i64.
        #[expect(clippy::cast_possible_truncation, reason = "a bin index")]
        let bin = (value / self.width).floor() as i64;
        *self.bins.entry(bin).or_default() += weight;
    }

    /// Adds another histogram of the same width.
    pub fn merge(&mut self, other: &Self) {
        if self.bins.is_empty() {
            self.width = other.width;
            self.whole = other.whole;
        }
        for (&bin, &count) in &other.bins {
            *self.bins.entry(bin).or_default() += count;
        }
    }

    /// The number of observations.
    pub fn count(&self) -> u64 {
        self.bins.values().sum()
    }

    /// The `q` quantile (0 to 1), at the middle of its bin; `None` when empty.
    #[expect(
        clippy::cast_precision_loss,
        reason = "bin indices and counts are small"
    )]
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let total = self.count();
        if total == 0 {
            return None;
        }
        // The smallest bin whose cumulative count reaches q of the total.
        let target = (q.clamp(0.0, 1.0) * total as f64).max(1.0);
        let mut seen = 0_u64;
        for (&bin, &count) in &self.bins {
            seen += count;
            if seen as f64 >= target {
                return Some(self.value(bin));
            }
        }
        self.bins.last_key_value().map(|(&bin, _)| self.value(bin))
    }

    /// The share of observations at or above `value`.
    #[expect(clippy::cast_precision_loss, reason = "counts are small")]
    pub fn share_at_least(&self, value: f64) -> Option<f64> {
        let total = self.count();
        if total == 0 {
            return None;
        }
        #[expect(clippy::cast_possible_truncation, reason = "a bin index")]
        let from = (value / self.width).floor() as i64;
        let above: u64 = self.bins.range(from..).map(|(_, &count)| count).sum();
        Some(above as f64 / total as f64)
    }

    /// The [`QUANTILES`] of the histogram.
    pub fn quantiles(&self) -> Quantiles {
        Quantiles(QUANTILES.map(|q| self.quantile(q)))
    }
}

/// p10, p25, p50, p75, and p90 of a distribution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quantiles(pub [Option<f64>; 5]);

impl Quantiles {
    /// The median.
    pub fn median(&self) -> Option<f64> {
        self.0[2]
    }
}

/// The weighted median of `(value, weight)` pairs sorted by value: the lowest value at which
/// the cumulative weight reaches half the total. `None` when the total is zero.
pub fn weighted_median_sorted(pairs: &[(u32, u64)]) -> Option<u32> {
    let total: u64 = pairs.iter().map(|&(_, weight)| weight).sum();
    if total == 0 {
        return None;
    }
    let mut seen = 0;
    for &(value, weight) in pairs {
        seen += weight;
        // seen * 2 >= total, without division.
        if seen * 2 >= total {
            return Some(value);
        }
    }
    pairs.last().map(|&(value, _)| value)
}

/// The median of floats (the lower middle for an even count); `None` when empty.
pub fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    Some(values[(values.len() - 1) / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_of_a_histogram() {
        let mut histogram = Histogram::new(10.0);
        for value in 0..100 {
            histogram.add(f64::from(value) * 10.0, 1);
        }
        histogram.add(f64::NAN, 5);
        assert_eq!(histogram.count(), 100);
        assert_eq!(histogram.quantile(0.5), Some(495.0));
        assert_eq!(histogram.quantile(0.1), Some(95.0));
        assert_eq!(histogram.quantile(0.0), Some(5.0));
        assert_eq!(histogram.quantile(1.0), Some(995.0));
        assert_eq!(histogram.share_at_least(500.0), Some(0.5));
        assert_eq!(Histogram::new(1.0).quantile(0.5), None);
        let mut whole = Histogram::whole();
        for value in [3.0, 4.0, 5.0] {
            whole.add(value, 1);
        }
        assert_eq!(whole.quantile(0.5), Some(4.0));
    }

    #[test]
    fn histograms_round_trip_through_json_in_a_tagged_enum() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        #[serde(tag = "status")]
        enum Tagged {
            Some { histogram: Histogram },
        }
        let mut histogram = Histogram::new(10.0);
        histogram.add(-5.0, 2);
        histogram.add(25.0, 1);
        let value = Tagged::Some { histogram };
        let json = serde_json::to_string(&value).expect("encodes");
        let back: Tagged = serde_json::from_str(&json).expect("decodes");
        assert_eq!(back, value);
    }

    #[test]
    fn histograms_merge() {
        let mut a = Histogram::new(1.0);
        a.add(1.0, 2);
        let mut b = Histogram::new(1.0);
        b.add(1.0, 1);
        b.add(3.0, 1);
        a.merge(&b);
        assert_eq!(a.bins.into_iter().collect::<Vec<_>>(), [(1, 3), (3, 1)]);
    }

    #[test]
    fn weighted_medians() {
        assert_eq!(weighted_median_sorted(&[]), None);
        assert_eq!(weighted_median_sorted(&[(5, 0)]), None);
        assert_eq!(weighted_median_sorted(&[(1, 1), (2, 1), (3, 1)]), Some(2));
        assert_eq!(weighted_median_sorted(&[(1, 1), (2, 1)]), Some(1));
        assert_eq!(weighted_median_sorted(&[(1, 1), (2, 5), (3, 1)]), Some(2));
        assert_eq!(weighted_median_sorted(&[(1, 10), (2, 1), (3, 1)]), Some(1));
    }

    #[test]
    fn float_median() {
        assert_eq!(median(&mut []), None);
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), Some(2.0));
    }
}
