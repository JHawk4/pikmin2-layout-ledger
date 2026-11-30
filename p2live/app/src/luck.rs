//! Story layouts against random ones: CaveGen's rank file (files/rank_file.txt, the pod and at
//! lines) holds 1000 sorted judge scores per sublevel, from random seeds. Scores are seconds;
//! lower is faster.

use std::collections::HashMap;
use std::sync::OnceLock;

const RANK_FILE: &str = include_str!("../data/story_rank_file.txt");

fn table() -> &'static HashMap<String, Vec<f64>> {
    static R: OnceLock<HashMap<String, Vec<f64>>> = OnceLock::new();
    R.get_or_init(|| {
        RANK_FILE
            .lines()
            .filter_map(|l| {
                let (k, rest) = l.split_once(';')?;
                let v: Vec<f64> = rest.split(';').filter_map(|x| x.trim().parse().ok()).collect();
                (v.len() >= 1000).then(|| (k.to_string(), v))
            })
            .collect()
    })
}

/// A layout's luck: the % of random layouts it is faster than (ties count half), and its score
/// against the median random layout, in seconds (negative = faster). None for a sublevel with
/// no reference, or one whose layout never changes.
pub fn luck(sublevel: &str, kind: &str, score: f64) -> Option<(f64, f64)> {
    let r = table().get(&format!("{sublevel}-{kind}"))?;
    if r.first() == r.last() {
        return None;
    }
    let score = (100.0 * score).round() / 100.0;
    let slower = r.iter().filter(|&&v| v > score + 1e-9).count() as f64;
    let ties = r.iter().filter(|&&v| (v - score).abs() <= 1e-9).count() as f64;
    let faster_than = 100.0 * (slower + 0.5 * ties) / r.len() as f64;
    let n = r.len();
    let median = if n % 2 == 1 { r[n / 2] } else { (r[n / 2 - 1] + r[n / 2]) / 2.0 };
    Some((faster_than, score - median))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extremes() {
        let (best, d) = luck("SCx-1", "pod", -1e6).unwrap();
        assert_eq!(best, 100.0);
        assert!(d < 0.0);
        let (worst, d) = luck("SCx-1", "pod", 1e6).unwrap();
        assert_eq!(worst, 0.0);
        assert!(d > 0.0);
        assert!(luck("SCx-1", "at", 50.0).is_some());
    }
}
