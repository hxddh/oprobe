//! Where the traffic and the trouble are (design v5 §3, fixes M12): every measured operation
//! is counted by key prefix, hot key, object size bucket and cold vs warm read. Aggregates
//! (not sampled rows), with bounded memory.

use crate::util::{FxHashMap as HashMap, FxHashSet as HashSet};

use hdrhistogram::Histogram;
use serde::{Deserialize, Serialize};

/// Prefixes tracked at most (the rest count as `(other)`).
const MAX_PREFIXES: usize = 256;
/// Labels tracked at most (the rest count as `(other)`).
const MAX_LABELS: usize = 64;
/// Keys tracked for hot-key detection at most. When the table is full, the half of it with the
/// least traffic is dropped, so the keys that are hot now are always tracked (v11.1 review: the
/// first 8192 keys were kept forever, and a key that became hot later was never seen).
const MAX_KEYS: usize = 8192;
/// Keys remembered for cold/warm detection at most (hashes; ~8 bytes each), in two
/// generations of half as many: when the current one is full it becomes the previous one, and
/// the previous one is forgotten. A key read again within about `MAX_SEEN / 2` other keys is
/// warm (v11.1 review: a full set stopped remembering, and every later key read twice stayed
/// cold).
const MAX_SEEN: usize = 2_000_000;
/// Hot keys reported.
pub const HOT_KEYS: usize = 20;
/// Path segments of a prefix slice by default.
pub const DEFAULT_PREFIX_DEPTH: u32 = 1;

/// One slice: operations, requests, failures, throttling and the tail.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct SliceStats {
    pub key: String,
    pub ops_count: u64,
    pub requests_count: u64,
    pub throttled_count: u64,
    pub errors_count: u64,
    pub p99_ms: f64,
}

/// A hot key's traffic and throttling.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct HotKeyStats {
    pub key: String,
    pub requests_count: u64,
    pub throttled_count: u64,
}

/// The dimensions of a measurement window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "__internal"), non_exhaustive)]
pub struct DimensionStats {
    pub prefix_depth_count: u32,
    pub prefixes: Vec<SliceStats>,
    pub hot_keys: Vec<HotKeyStats>,
    /// The reads and writes that moved their object's data, by its size (failures, stats and
    /// lists have none).
    pub size_buckets: Vec<SliceStats>,
    pub cold_warm: Vec<SliceStats>,
    /// The operations by what the application was doing ([`crate::label`]).
    /// Empty when nothing is labelled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<SliceStats>,
    pub total_requests_count: u64,
    pub total_throttled_count: u64,
    /// Keys dropped from the hot-key table to make room for others, so their traffic is not in
    /// `hot_keys` (each time one is dropped).
    pub untracked_keys_count: u64,
}

struct Slice {
    ops: u64,
    requests: u64,
    throttled: u64,
    errors: u64,
    lat: Histogram<u64>,
}

impl Slice {
    fn new() -> Self {
        Self {
            ops: 0,
            requests: 0,
            throttled: 0,
            errors: 0,
            lat: Histogram::new_with_bounds(1, 3_600_000_000, 2).expect("valid histogram bounds"),
        }
    }

    fn add(&mut self, o: &DimOp) {
        self.ops += 1;
        self.requests += o.requests;
        self.throttled += o.throttled_requests;
        self.errors += u64::from(o.failed);
        let _ = self.lat.record(o.latency_us.clamp(1, 3_600_000_000));
    }

    fn stats(&self, key: &str) -> SliceStats {
        SliceStats {
            key: key.to_owned(),
            ops_count: self.ops,
            requests_count: self.requests,
            throttled_count: self.throttled,
            errors_count: self.errors,
            p99_ms: if self.lat.is_empty() {
                0.0
            } else {
                crate::quantile::of_histogram(&self.lat, 0.99) as f64 / 1000.0
            },
        }
    }
}

/// One completed operation, as the dimensions see it.
pub struct DimOp<'a> {
    pub verb: &'a str,
    pub key: &'a str,
    pub bytes: u64,
    pub latency_us: u64,
    pub requests: u64,
    pub throttled_requests: u64,
    pub failed: bool,
    pub label: Option<&'a std::sync::Arc<str>>,
}

const SIZE_BUCKETS: [(&str, u64); 6] = [
    ("0", 1),
    ("<4KiB", 4 << 10),
    ("<64KiB", 64 << 10),
    ("<1MiB", 1 << 20),
    ("<16MiB", 16 << 20),
    (">=16MiB", u64::MAX),
];

/// The aggregates (one per recorder window).
pub struct DimAgg {
    depth: u32,
    prefixes: HashMap<String, Slice>,
    other: Slice,
    keys: HashMap<String, (u64, u64)>,
    untracked: u64,
    sizes: Vec<Slice>,
    cold: Slice,
    warm: Slice,
    /// Allocated by the first label: a program that uses none pays nothing.
    labels: HashMap<std::sync::Arc<str>, Slice>,
    other_label: Slice,
    /// The keys read recently ([`MAX_SEEN`]): the current generation, then the previous one.
    seen: HashSet<u64>,
    seen_before: HashSet<u64>,
    total_requests: u64,
    total_throttled: u64,
}

impl Default for DimAgg {
    fn default() -> Self {
        Self::new(DEFAULT_PREFIX_DEPTH)
    }
}

fn prefix_of(key: &str, depth: u32) -> &str {
    let mut end = 0;
    for _ in 0..depth.max(1) {
        match key[end..].find('/') {
            Some(i) => end += i + 1,
            None => return if end == 0 { "/" } else { &key[..end] },
        }
    }
    &key[..end]
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::util::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

impl DimAgg {
    pub fn new(depth: u32) -> Self {
        Self {
            depth: depth.max(1),
            prefixes: HashMap::default(),
            other: Slice::new(),
            keys: HashMap::default(),
            untracked: 0,
            sizes: SIZE_BUCKETS.iter().map(|_| Slice::new()).collect(),
            cold: Slice::new(),
            warm: Slice::new(),
            labels: HashMap::default(),
            other_label: Slice::new(),
            seen: HashSet::default(),
            seen_before: HashSet::default(),
            total_requests: 0,
            total_throttled: 0,
        }
    }

    pub fn record(&mut self, o: &DimOp) {
        self.total_requests += o.requests;
        self.total_throttled += o.throttled_requests;
        if let Some(l) = o.label {
            let room = self.labels.len() < MAX_LABELS;
            match self.labels.get_mut(l) {
                Some(s) => s.add(o),
                None if room => {
                    self.labels
                        .entry(l.clone())
                        .or_insert_with(Slice::new)
                        .add(o);
                }
                None => self.other_label.add(o),
            }
        }
        if o.key.is_empty() {
            return;
        }
        let p = prefix_of(o.key, self.depth);
        let n_prefixes = self.prefixes.len();
        if let Some(s) = self.prefixes.get_mut(p) {
            s.add(o);
        } else if n_prefixes < MAX_PREFIXES {
            let mut s = Slice::new();
            s.add(o);
            self.prefixes.insert(p.to_owned(), s);
        } else {
            self.other.add(o);
        }
        if let Some(k) = self.keys.get_mut(o.key) {
            k.0 += o.requests;
            k.1 += o.throttled_requests;
        } else {
            if self.keys.len() >= MAX_KEYS {
                self.drop_cold_keys();
            }
            self.keys
                .insert(o.key.to_owned(), (o.requests, o.throttled_requests));
        }
        let read =
            o.verb.starts_with("read") || o.verb.starts_with("parquet") || o.verb == "replay.read";
        // The object size slice: the bytes an operation moved are its object's size only when
        // it moved the object's data. A failure moved none, and a stat or a list moves none:
        // 9.3.3 put them all in "0 B", where HEADs and failed retries looked like a throttled
        // size class.
        if (read || o.verb.starts_with("write")) && !o.failed {
            let i = SIZE_BUCKETS
                .iter()
                .position(|(_, lim)| o.bytes < *lim)
                .unwrap_or(SIZE_BUCKETS.len() - 1);
            self.sizes[i].add(o);
        }
        if read {
            if self.read_before(hash(o.key)) {
                self.warm.add(o);
            } else {
                self.cold.add(o);
            }
        }
    }

    /// Drop the half of the hot-key table with the least traffic (amortised: once per
    /// `MAX_KEYS / 2` new keys), keys with as much of it by name. The keys dropped count in
    /// `untracked_keys_count`.
    fn drop_cold_keys(&mut self) {
        let mut keys: Vec<(String, (u64, u64))> = self.keys.drain().collect();
        let kept = keys.len() / 2;
        self.untracked += (keys.len() - kept) as u64;
        keys.select_nth_unstable_by(kept, |a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
        keys.truncate(kept);
        self.keys.extend(keys);
    }

    /// Whether the key of hash `h` was read recently; remembers it from now on.
    fn read_before(&mut self, h: u64) -> bool {
        if self.seen.contains(&h) {
            return true;
        }
        let before = self.seen_before.contains(&h);
        if self.seen.len() >= MAX_SEEN / 2 {
            self.seen_before = std::mem::take(&mut self.seen);
        }
        self.seen.insert(h);
        before
    }

    /// The keys of the reported slices: prefixes, hot keys and the fixed slices' names (to
    /// estimate their size).
    pub fn slice_keys(&self) -> impl Iterator<Item = &str> {
        let fixed = SIZE_BUCKETS.len() + 3;
        self.prefixes
            .keys()
            .map(String::as_str)
            .chain(self.labels.keys().map(|l| &**l))
            .chain(
                self.keys
                    .keys()
                    .map(String::as_str)
                    .max_by_key(|k| k.len())
                    .into_iter()
                    .flat_map(|k| std::iter::repeat_n(k, HOT_KEYS)),
            )
            .chain(std::iter::repeat_n("", fixed))
    }

    pub fn stats(&self) -> DimensionStats {
        let mut prefixes: Vec<SliceStats> = self.prefixes.iter().map(|(k, s)| s.stats(k)).collect();
        if self.other.ops > 0 {
            prefixes.push(self.other.stats("(other)"));
        }
        prefixes.sort_by(|a, b| {
            b.requests_count
                .cmp(&a.requests_count)
                .then(a.key.cmp(&b.key))
        });
        let mut hot: Vec<HotKeyStats> = self
            .keys
            .iter()
            .map(|(k, (r, t))| HotKeyStats {
                key: k.clone(),
                requests_count: *r,
                throttled_count: *t,
            })
            .collect();
        hot.sort_by(|a, b| {
            b.requests_count
                .cmp(&a.requests_count)
                .then(a.key.cmp(&b.key))
        });
        hot.truncate(HOT_KEYS);
        let mut labels: Vec<SliceStats> = self.labels.iter().map(|(k, s)| s.stats(k)).collect();
        labels.sort_by(|a, b| {
            b.requests_count
                .cmp(&a.requests_count)
                .then(a.key.cmp(&b.key))
        });
        if self.other_label.ops > 0 {
            labels.push(self.other_label.stats("(other)"));
        }
        let nonempty = |v: Vec<SliceStats>| v.into_iter().filter(|s| s.ops_count > 0).collect();
        DimensionStats {
            prefix_depth_count: self.depth,
            prefixes,
            hot_keys: hot,
            size_buckets: nonempty(
                SIZE_BUCKETS
                    .iter()
                    .zip(&self.sizes)
                    .map(|((name, _), s)| s.stats(name))
                    .collect(),
            ),
            cold_warm: nonempty(vec![self.cold.stats("cold"), self.warm.stats("warm")]),
            labels,
            total_requests_count: self.total_requests,
            total_throttled_count: self.total_throttled,
            untracked_keys_count: self.untracked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op<'a>(verb: &'a str, key: &'a str, bytes: u64, throttled: bool) -> DimOp<'a> {
        DimOp {
            verb,
            key,
            bytes,
            latency_us: 1000,
            requests: 1,
            throttled_requests: u64::from(throttled),
            failed: false,
            label: None,
        }
    }

    #[test]
    fn slices_by_prefix_key_size_and_temperature() {
        assert_eq!(prefix_of("a/b/c", 1), "a/");
        assert_eq!(prefix_of("a/b/c", 2), "a/b/");
        assert_eq!(prefix_of("flat", 1), "/");
        let mut d = DimAgg::new(1);
        for _ in 0..3 {
            d.record(&op("read.full", "hot/k1", 100, true));
        }
        d.record(&op("read.full", "cold/k2", 10 << 20, false));
        d.record(&op("write", "w/k3", 0, false));
        let s = d.stats();
        assert_eq!(s.prefixes[0].key, "hot/");
        assert_eq!(s.prefixes[0].throttled_count, 3);
        assert_eq!(s.hot_keys[0].key, "hot/k1");
        assert_eq!(s.hot_keys[0].requests_count, 3);
        assert_eq!(s.total_throttled_count, 3);
        let names: Vec<&str> = s.size_buckets.iter().map(|b| b.key.as_str()).collect();
        assert_eq!(names, ["0", "<4KiB", "<16MiB"]);
        // First read of a key is cold, repeats are warm; writes are neither.
        assert_eq!(s.cold_warm[0].key, "cold");
        assert_eq!(s.cold_warm[0].ops_count, 2);
        assert_eq!(s.cold_warm[1].ops_count, 2);
    }

    /// v11.1 review: once the hot-key table was full a key that became hot later was never
    /// tracked; and once 2 M keys were seen every later key stayed cold.
    #[test]
    fn a_key_hot_late_is_tracked_and_reads_stay_warm_past_the_bound() {
        let mut d = DimAgg::new(1);
        for i in 0..(MAX_KEYS * 3) {
            d.record(&op("read.full", &format!("a/{i}"), 1, false));
        }
        for _ in 0..50 {
            d.record(&op("read.full", "a/late", 1, true));
        }
        let s = d.stats();
        assert_eq!(s.hot_keys[0].key, "a/late");
        assert_eq!(s.hot_keys[0].requests_count, 50);
        assert_eq!(s.hot_keys[0].throttled_count, 50);
        assert!(s.untracked_keys_count > 0);
        assert!(d.keys.len() <= MAX_KEYS);

        let mut d = DimAgg::new(1);
        for h in 0..(MAX_SEEN as u64 + 10) {
            d.read_before(h);
        }
        assert!(d.seen.len() + d.seen_before.len() <= MAX_SEEN);
        // A key first read past the bound is warm the second time.
        assert!(!d.read_before(u64::MAX));
        assert!(d.read_before(u64::MAX));
    }

    /// A4: a failure, a stat and a list are in no size class (9.3.3 put them in "0 B").
    #[test]
    fn only_operations_that_moved_their_data_have_a_size() {
        let mut d = DimAgg::new(1);
        d.record(&op("read.full", "a/k", 100 << 10, false));
        d.record(&op("stat", "a/k", 0, true));
        d.record(&op("list", "a/", 0, false));
        d.record(&DimOp {
            failed: true,
            ..op("read.full", "a/k", 0, true)
        });
        let s = d.stats();
        let names: Vec<&str> = s.size_buckets.iter().map(|b| b.key.as_str()).collect();
        assert_eq!(names, ["<1MiB"]);
        assert_eq!(s.size_buckets[0].throttled_count, 0);
        // They still count everywhere else.
        assert_eq!(s.total_throttled_count, 2);
    }
}
