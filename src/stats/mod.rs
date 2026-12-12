use hdrhistogram::Histogram;
use parking_lot::RwLock as ParkingLotRwLock;
use rquickjs::class::Trace;
use rquickjs::JsLifetime;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::time::Duration;

pub mod csv;
pub mod db;
pub mod html;
pub mod otlp;
pub mod statsd;

// SharedAggregator uses std::sync::RwLock for JS bridge compatibility (JsLifetime trait)
pub type SharedAggregator = Arc<std::sync::RwLock<StatsAggregator>>;

/// Sharded aggregator for reduced lock contention at high concurrency
/// Metrics are distributed across N shards based on worker_id % num_shards
/// Uses parking_lot::RwLock for faster lock acquisition under contention
pub struct ShardedAggregator {
    shards: Vec<ParkingLotRwLock<StatsAggregator>>,
    num_shards: usize,
}

impl ShardedAggregator {
    pub fn new(num_shards: usize) -> Self {
        let shards = (0..num_shards)
            .map(|_| ParkingLotRwLock::new(StatsAggregator::new()))
            .collect();
        Self { shards, num_shards }
    }

    /// Create with no_endpoint_tracking enabled on all shards
    pub fn new_no_endpoint_tracking(num_shards: usize) -> Self {
        let shards = (0..num_shards)
            .map(|_| {
                let mut agg = StatsAggregator::new();
                agg.no_endpoint_tracking = true;
                ParkingLotRwLock::new(agg)
            })
            .collect();
        Self { shards, num_shards }
    }

    /// Add a metric to the appropriate shard based on worker_id
    pub fn add(&self, worker_id: usize, metric: Metric) {
        let shard_idx = worker_id % self.num_shards;
        let mut agg = self.shards[shard_idx].write();
        agg.add(metric);
    }

    /// Merge all shards into a single aggregator for final reporting
    pub fn merge(&self) -> StatsAggregator {
        let mut merged = StatsAggregator::new();

        for shard in &self.shards {
            let shard_data = shard.read();
            // Merge basic stats
            merged.total_requests += shard_data.total_requests;
            merged.total_duration += shard_data.total_duration;
            merged.total_data_sent += shard_data.total_data_sent;
            merged.total_data_received += shard_data.total_data_received;
            merged.failed_iterations += shard_data.failed_iterations;

            // Merge min/max
            if let Some(shard_min) = shard_data.min_duration {
                if merged.min_duration.is_none() || Some(shard_min) < merged.min_duration {
                    merged.min_duration = Some(shard_min);
                }
            }
            if shard_data.max_duration > merged.max_duration {
                merged.max_duration = shard_data.max_duration;
            }

            // Merge status codes
            for (code, count) in &shard_data.status_codes {
                *merged.status_codes.entry(*code).or_insert(0) += count;
            }

            // Merge errors
            for (err, count) in &shard_data.errors {
                *merged.errors.entry(err.clone()).or_insert(0) += count;
            }

            // Merge checks
            for (name, (total, passes)) in &shard_data.checks {
                let entry = merged.checks.entry(name.clone()).or_insert((0, 0));
                entry.0 += total;
                entry.1 += passes;
            }

            // Merge histogram (add all recorded values)
            merged.histogram.add(&shard_data.histogram).ok();

            // Merge per-request stats
            for (name, stats) in &shard_data.requests {
                let merged_stats = merged.requests.entry(name.clone()).or_default();
                merged_stats.total_requests += stats.total_requests;
                merged_stats.total_duration += stats.total_duration;
                if merged_stats.min_duration.is_none()
                    || stats.min_duration < merged_stats.min_duration
                {
                    merged_stats.min_duration = stats.min_duration;
                }
                if stats.max_duration > merged_stats.max_duration {
                    merged_stats.max_duration = stats.max_duration;
                }
                merged_stats.error_count += stats.error_count;
                merged_stats.histogram.add(&stats.histogram).ok();
                merged_stats.total_blocked += stats.total_blocked;
                merged_stats.total_connecting += stats.total_connecting;
                merged_stats.total_tls_handshaking += stats.total_tls_handshaking;
                merged_stats.total_sending += stats.total_sending;
                merged_stats.total_waiting += stats.total_waiting;
                merged_stats.total_receiving += stats.total_receiving;
                merged_stats.total_response_size += stats.total_response_size;
                merged_stats.total_request_size += stats.total_request_size;
            }

            // Merge custom histograms
            for (name, hist) in &shard_data.histograms {
                let merged_hist = merged.histograms.entry(name.clone()).or_insert_with(|| {
                    Histogram::<u64>::new_with_bounds(1, 60 * 60 * 1000 * 1000, 2).unwrap()
                });
                merged_hist.add(hist).ok();
            }
            for (name, sum) in &shard_data.histogram_sums {
                *merged.histogram_sums.entry(name.clone()).or_insert(0.0) += sum;
            }

            // Merge rates
            for (name, (total, success)) in &shard_data.rates {
                let entry = merged.rates.entry(name.clone()).or_insert((0, 0));
                entry.0 += total;
                entry.1 += success;
            }

            // Merge counters
            for (name, val) in &shard_data.counters {
                *merged.counters.entry(name.clone()).or_insert(0.0) += val;
            }

            // Merge gauges (take the last value from any shard)
            for (name, val) in &shard_data.gauges {
                merged.gauges.insert(name.clone(), *val);
            }

            // Merge pool metrics
            merged.pool_hits += shard_data.pool_hits;
            merged.pool_misses += shard_data.pool_misses;

            // Merge logs
            for log in &shard_data.logs {
                merged.logs.push_back(log.clone());
            }
        }

        // Trim logs to max
        while merged.logs.len() > 100 {
            merged.logs.pop_front();
        }

        merged
    }
}

pub type SharedShardedAggregator = Arc<ShardedAggregator>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct RequestTimings {
    pub blocked: Duration,
    pub connecting: Duration,
    pub tls_handshaking: Duration,
    pub sending: Duration,
    pub waiting: Duration,
    pub receiving: Duration,
    pub duration: Duration,
    pub response_size: usize,
    pub request_size: usize,
    pub pool_reused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Metric {
    Request {
        #[allow(dead_code)]
        name: String,
        timings: RequestTimings,
        status: u16,
        error: Option<String>,
        tags: HashMap<String, String>,
    },
    Check {
        name: String,
        success: bool,
        message: Option<String>,
    },
    Log {
        message: String,
    },
    // Custom Metrics
    Histogram {
        name: String,
        value: f64,
        tags: HashMap<String, String>,
    },
    Rate {
        name: String,
        success: bool,
        tags: HashMap<String, String>,
    },
    Counter {
        name: String,
        value: f64,
        tags: HashMap<String, String>,
    },
    Gauge {
        name: String,
        value: f64,
        tags: HashMap<String, String>,
    },
}

#[derive(Serialize, Deserialize)]
pub struct RequestReport {
    pub total_requests: usize,
    pub min_latency_ms: u128,
    pub max_latency_ms: u128,
    pub avg_latency_ms: f64,
    pub p95_latency_ms: f64,
    pub p99_latency_ms: f64,
    pub error_count: usize,
    // Detailed timing stats (averages for simplicity in report)
    pub avg_blocked_ms: f64,
    pub avg_connecting_ms: f64,
    pub avg_tls_handshaking_ms: f64,
    pub avg_sending_ms: f64,
    pub avg_waiting_ms: f64,
    pub avg_receiving_ms: f64,
    pub avg_response_size: f64,
}

#[derive(Serialize, Deserialize, Default)]
pub struct ReportStats {
    pub total_requests: usize,
    pub total_duration_ms: u128,
    pub avg_latency_ms: f64,
    pub min_latency_ms: u128,
    pub max_latency_ms: u128,
    pub p50_latency_ms: f64,
    pub p90_latency_ms: f64,
    pub p95_latency_ms: f64,
    pub p99_latency_ms: f64,
    pub status_codes: HashMap<u16, usize>,
    pub errors: HashMap<String, usize>,
    pub checks: HashMap<String, (usize, usize)>,
    pub grouped_requests: HashMap<String, RequestReport>,
    pub total_data_sent: u64,
    pub total_data_received: u64,
    // Custom Metrics
    pub histograms: HashMap<String, HistogramReport>,
    pub rates: HashMap<String, RateReport>,
    pub counters: HashMap<String, f64>,
    pub gauges: HashMap<String, f64>,
    // Connection pool metrics
    pub pool_hits: usize,
    pub pool_misses: usize,
    /// Threshold criteria that failed for this run. Populated by the engine
    /// after the run completes (not by `to_report`), and used to decide the
    /// process exit code. In-memory only — never serialized to JSON/HTML.
    #[serde(skip)]
    pub threshold_failures: Vec<String>,
    /// Iterations whose JS function threw (script errors). Drives the exit code.
    #[serde(skip)]
    pub failed_iterations: usize,
}

#[derive(Serialize, Deserialize)]
pub struct HistogramReport {
    pub avg: f64,
    pub min: f64,
    pub max: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub count: u64,
}

#[derive(Serialize, Deserialize)]
pub struct RateReport {
    pub total: usize,
    pub success: usize,
    pub rate: f64,
}

pub struct RequestStats {
    pub total_requests: usize,
    pub total_duration: Duration,
    pub min_duration: Option<Duration>,
    pub max_duration: Duration,
    pub histogram: Histogram<u64>,
    pub error_count: usize,
    // Accumulators for averages
    pub total_blocked: Duration,
    pub total_connecting: Duration,
    pub total_tls_handshaking: Duration,
    pub total_sending: Duration,
    pub total_waiting: Duration,
    pub total_receiving: Duration,
    pub total_response_size: u64,
    pub total_request_size: u64,
}

impl RequestStats {
    pub fn new() -> Self {
        Self {
            total_requests: 0,
            total_duration: Duration::from_secs(0),
            min_duration: None,
            max_duration: Duration::from_secs(0),
            histogram: Histogram::<u64>::new_with_bounds(1, 60 * 60 * 1000 * 1000, 2).unwrap(),
            error_count: 0,
            total_blocked: Duration::ZERO,
            total_connecting: Duration::ZERO,
            total_tls_handshaking: Duration::ZERO,
            total_sending: Duration::ZERO,
            total_waiting: Duration::ZERO,
            total_receiving: Duration::ZERO,
            total_response_size: 0,
            total_request_size: 0,
        }
    }
}

impl Default for RequestStats {
    fn default() -> Self {
        Self::new()
    }
}

pub struct StatsAggregator {
    pub total_requests: usize,
    pub total_duration: Duration,
    pub min_duration: Option<Duration>,
    pub max_duration: Duration,
    pub status_codes: HashMap<u16, usize>,
    pub errors: HashMap<String, usize>,
    pub checks: HashMap<String, (usize, usize)>,
    pub histogram: Histogram<u64>,
    pub requests: HashMap<String, RequestStats>,
    pub total_data_sent: u64,
    pub total_data_received: u64,
    pub logs: VecDeque<String>,
    // Custom Metrics Storage
    pub histograms: HashMap<String, Histogram<u64>>,
    pub histogram_sums: HashMap<String, f64>, // To calculate avg
    pub rates: HashMap<String, (usize, usize)>, // (total, success)
    pub counters: HashMap<String, f64>,
    pub gauges: HashMap<String, f64>,
    /// When true, skip per-endpoint grouped_requests tracking to reduce memory
    pub no_endpoint_tracking: bool,
    // Connection pool metrics
    pub pool_hits: usize,
    pub pool_misses: usize,
    /// Count of iterations whose JS function threw (script errors), as opposed
    /// to ordinary HTTP request failures. Drives the process exit code.
    pub failed_iterations: usize,
}

unsafe impl<'js> JsLifetime<'js> for StatsAggregator {
    type Changed<'to> = StatsAggregator;
}

impl<'js> Trace<'js> for StatsAggregator {
    fn trace(&self, _tracer: rquickjs::class::Tracer<'_, 'js>) {}
}

impl Default for StatsAggregator {
    fn default() -> Self {
        Self::new()
    }
}

impl StatsAggregator {
    pub fn new() -> Self {
        Self {
            total_requests: 0,
            total_duration: Duration::from_secs(0),
            min_duration: None,
            max_duration: Duration::from_secs(0),
            status_codes: HashMap::new(),
            errors: HashMap::new(),
            checks: HashMap::new(),
            histogram: Histogram::<u64>::new_with_bounds(1, 60 * 60 * 1000 * 1000, 2).unwrap(),
            requests: HashMap::new(),
            total_data_sent: 0,
            total_data_received: 0,
            logs: VecDeque::new(),
            histograms: HashMap::new(),
            histogram_sums: HashMap::new(),
            rates: HashMap::new(),
            counters: HashMap::new(),
            gauges: HashMap::new(),
            no_endpoint_tracking: false,
            pool_hits: 0,
            pool_misses: 0,
            failed_iterations: 0,
        }
    }

    pub fn add(&mut self, metric: Metric) {
        match metric {
            Metric::Request {
                timings,
                status,
                error,
                name,
                tags,
            } => {
                // Iteration metrics are internal bookkeeping (JS execution time),
                // not actual HTTP requests. Track them in grouped stats only.
                let is_iteration_total =
                    name == "iteration_total" || name.ends_with("::iteration_total");
                let is_iteration =
                    name == "iteration" || name.ends_with("::iteration") || is_iteration_total;

                if !is_iteration {
                    self.total_requests += 1;
                    self.total_duration += timings.duration;

                    if self.min_duration.is_none_or(|min| timings.duration < min) {
                        self.min_duration = Some(timings.duration);
                    }

                    if timings.duration > self.max_duration {
                        self.max_duration = timings.duration;
                    }

                    // Record to global histogram
                    let micros = timings.duration.as_micros() as u64;
                    let _ = self.histogram.record(micros.max(1));

                    *self.status_codes.entry(status).or_insert(0) += 1;

                    if let Some(err) = error.clone() {
                        *self.errors.entry(err).or_insert(0) += 1;
                    }

                    // Update global data counters
                    self.total_data_sent += timings.request_size as u64;
                    self.total_data_received += timings.response_size as u64;

                    // Track connection pool reuse
                    if timings.pool_reused {
                        self.pool_hits += 1;
                    } else {
                        self.pool_misses += 1;
                    }
                }

                // A failed iteration isn't an HTTP request, but it carries the JS
                // exception message (e.g. a typo or an unhandled throw). Surface it
                // in the errors map so the summary isn't silently empty. Record only
                // the `::iteration` metric, not its `::iteration_total` twin, to avoid
                // double-counting the same failure.
                if is_iteration && !is_iteration_total {
                    if let Some(ref err) = error {
                        *self.errors.entry(err.clone()).or_insert(0) += 1;
                        self.failed_iterations += 1;
                    }
                }

                // Per-request stats (skip when no_endpoint_tracking to save memory)
                if !self.no_endpoint_tracking {
                    // Append tags to name for granular aggregation
                    let mut full_name = name;
                    if !tags.is_empty() {
                        let mut sorted_tags: Vec<_> = tags.iter().collect();
                        sorted_tags.sort_by_key(|a| a.0);
                        full_name.push('{');
                        for (i, (k, v)) in sorted_tags.iter().enumerate() {
                            if i > 0 {
                                full_name.push(',');
                            }
                            full_name.push_str(k);
                            full_name.push(':');
                            full_name.push_str(v);
                        }
                        full_name.push('}');
                    }

                    let req_stats = self.requests.entry(full_name).or_default();
                    req_stats.total_requests += 1;
                    req_stats.total_duration += timings.duration;
                    if req_stats
                        .min_duration
                        .is_none_or(|min| timings.duration < min)
                    {
                        req_stats.min_duration = Some(timings.duration);
                    }
                    if timings.duration > req_stats.max_duration {
                        req_stats.max_duration = timings.duration;
                    }
                    let micros = timings.duration.as_micros() as u64;
                    let _ = req_stats.histogram.record(micros.max(1));
                    if error.is_some() {
                        req_stats.error_count += 1;
                    }

                    // Aggregate granular timings
                    req_stats.total_blocked += timings.blocked;
                    req_stats.total_connecting += timings.connecting;
                    req_stats.total_tls_handshaking += timings.tls_handshaking;
                    req_stats.total_sending += timings.sending;
                    req_stats.total_waiting += timings.waiting;
                    req_stats.total_receiving += timings.receiving;
                    req_stats.total_response_size += timings.response_size as u64;
                    req_stats.total_request_size += timings.request_size as u64;
                }
            }
            Metric::Check {
                name,
                success,
                message: _,
            } => {
                let entry = self.checks.entry(name).or_insert((0, 0));
                entry.0 += 1;
                if success {
                    entry.1 += 1;
                }
            }
            Metric::Log { message } => {
                self.logs.push_back(message);
                if self.logs.len() > 100 {
                    self.logs.pop_front();
                }
            }
            Metric::Histogram {
                name,
                value,
                tags: _,
            } => {
                let h = self.histograms.entry(name.clone()).or_insert_with(|| {
                    Histogram::<u64>::new_with_bounds(1, 60 * 60 * 1000 * 1000, 2).unwrap()
                });
                // Store as micros (multiply by 1000) to preserve 3 decimal places of precision
                let _ = h.record((value * 1000.0) as u64);
                *self.histogram_sums.entry(name).or_insert(0.0) += value;
            }
            Metric::Counter {
                name,
                value,
                tags: _,
            } => {
                *self.counters.entry(name).or_insert(0.0) += value;
            }
            Metric::Gauge {
                name,
                value,
                tags: _,
            } => {
                self.gauges.insert(name, value);
            }
            Metric::Rate {
                name,
                success,
                tags: _,
            } => {
                let entry = self.rates.entry(name).or_insert((0, 0));
                entry.0 += 1;
                if success {
                    entry.1 += 1;
                }
            }
        }
    }

    pub fn to_report(&self) -> ReportStats {
        let avg_latency = if self.total_requests > 0 {
            self.total_duration.as_millis() as f64 / self.total_requests as f64
        } else {
            0.0
        };

        let mut grouped_requests = HashMap::new();
        for (name, stats) in &self.requests {
            let req_avg = if stats.total_requests > 0 {
                stats.total_duration.as_millis() as f64 / stats.total_requests as f64
            } else {
                0.0
            };

            let count = stats.total_requests as f64;
            let (avg_blocked, avg_conn, avg_tls, avg_send, avg_wait, avg_recv, avg_resp_size) =
                if stats.total_requests > 0 {
                    (
                        stats.total_blocked.as_millis() as f64 / count,
                        stats.total_connecting.as_millis() as f64 / count,
                        stats.total_tls_handshaking.as_millis() as f64 / count,
                        stats.total_sending.as_millis() as f64 / count,
                        stats.total_waiting.as_millis() as f64 / count,
                        stats.total_receiving.as_millis() as f64 / count,
                        stats.total_response_size as f64 / count,
                    )
                } else {
                    (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0)
                };

            grouped_requests.insert(
                name.clone(),
                RequestReport {
                    total_requests: stats.total_requests,
                    min_latency_ms: stats.min_duration.unwrap_or_default().as_millis(),
                    max_latency_ms: stats.max_duration.as_millis(),
                    avg_latency_ms: req_avg,
                    p95_latency_ms: Duration::from_micros(stats.histogram.value_at_quantile(0.95))
                        .as_secs_f64()
                        * 1000.0,
                    p99_latency_ms: Duration::from_micros(stats.histogram.value_at_quantile(0.99))
                        .as_secs_f64()
                        * 1000.0,
                    error_count: stats.error_count,
                    avg_blocked_ms: avg_blocked,
                    avg_connecting_ms: avg_conn,
                    avg_tls_handshaking_ms: avg_tls,
                    avg_sending_ms: avg_send,
                    avg_waiting_ms: avg_wait,
                    avg_receiving_ms: avg_recv,
                    avg_response_size: avg_resp_size,
                },
            );
        }

        // Custom Metrics Reports
        let mut hist_reports = HashMap::new();
        for (name, h) in &self.histograms {
            let sum = self.histogram_sums.get(name).cloned().unwrap_or(0.0);
            let count = h.len();
            let avg = if count > 0 { sum / count as f64 } else { 0.0 };

            hist_reports.insert(
                name.clone(),
                HistogramReport {
                    avg,
                    min: h.min() as f64 / 1000.0,
                    max: h.max() as f64 / 1000.0,
                    p90: h.value_at_quantile(0.9) as f64 / 1000.0,
                    p95: h.value_at_quantile(0.95) as f64 / 1000.0,
                    p99: h.value_at_quantile(0.99) as f64 / 1000.0,
                    count,
                },
            );
        }

        let mut rate_reports = HashMap::new();
        for (name, &(total, success)) in &self.rates {
            let rate = if total > 0 {
                success as f64 / total as f64
            } else {
                0.0
            };
            rate_reports.insert(
                name.clone(),
                RateReport {
                    total,
                    success,
                    rate,
                },
            );
        }

        ReportStats {
            total_requests: self.total_requests,
            total_duration_ms: self.total_duration.as_millis(),
            avg_latency_ms: avg_latency,
            min_latency_ms: self.min_duration.unwrap_or_default().as_millis(),
            max_latency_ms: self.max_duration.as_millis(),
            p50_latency_ms: Duration::from_micros(self.histogram.value_at_quantile(0.5))
                .as_secs_f64()
                * 1000.0,
            p90_latency_ms: Duration::from_micros(self.histogram.value_at_quantile(0.9))
                .as_secs_f64()
                * 1000.0,
            p95_latency_ms: Duration::from_micros(self.histogram.value_at_quantile(0.95))
                .as_secs_f64()
                * 1000.0,
            p99_latency_ms: Duration::from_micros(self.histogram.value_at_quantile(0.99))
                .as_secs_f64()
                * 1000.0,
            status_codes: self.status_codes.clone(),
            errors: self.errors.clone(),
            checks: self.checks.clone(),
            grouped_requests,
            histograms: hist_reports,
            rates: rate_reports,
            counters: self.counters.clone(),
            gauges: self.gauges.clone(),
            total_data_sent: self.total_data_sent,
            total_data_received: self.total_data_received,
            pool_hits: self.pool_hits,
            pool_misses: self.pool_misses,
            threshold_failures: Vec::new(),
            failed_iterations: self.failed_iterations,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.to_report()).unwrap_or_default()
    }

    /// Whether the run produced anything worth reporting. Drives the choice
    /// between the full summary and the "No metrics collected" placeholder.
    /// Failed iterations populate `errors`/`requests` even when no HTTP request
    /// ever succeeded, so those must count — otherwise a script that throws on
    /// every iteration looks identical to a run that never happened.
    fn has_reportable_data(&self) -> bool {
        self.total_requests > 0
            || !self.requests.is_empty()
            || !self.errors.is_empty()
            || !self.checks.is_empty()
            || !self.counters.is_empty()
            || !self.gauges.is_empty()
            || !self.histograms.is_empty()
            || !self.rates.is_empty()
    }

    pub fn report(&self) {
        if !self.has_reportable_data() {
            println!("\n--- Test Summary ---");
            println!("No metrics collected.");
            return;
        }

        println!("\n--- Test Summary ---");

        // Make a total wipeout unmistakable: every iteration threw, so there are
        // errors but zero successful requests.
        if self.total_requests == 0 && self.failed_iterations > 0 {
            println!(
                "\n⚠  No successful requests — {} iteration(s) failed. See Errors below.",
                self.failed_iterations
            );
        }

        if self.total_requests > 0 {
            let avg_duration = self.total_duration / self.total_requests as u32;
            println!("Total Requests: {}", self.total_requests);
            println!("Avg Latency:    {:?}", avg_duration);
            println!(
                "Min Latency:    {:?}",
                self.min_duration.unwrap_or_default()
            );
            println!("Max Latency:    {:?}", self.max_duration);
            println!(
                "P50 Latency:    {:?}",
                Duration::from_micros(self.histogram.value_at_quantile(0.5))
            );
            println!(
                "P90 Latency:    {:?}",
                Duration::from_micros(self.histogram.value_at_quantile(0.9))
            );
            println!(
                "P95 Latency:    {:?}",
                Duration::from_micros(self.histogram.value_at_quantile(0.95))
            );
            println!(
                "P99 Latency:    {:?}",
                Duration::from_micros(self.histogram.value_at_quantile(0.99))
            );

            println!("\nStatus Codes:");
            let mut codes: Vec<_> = self.status_codes.iter().collect();
            codes.sort_by_key(|a| a.0);
            for (code, count) in codes {
                println!("  {}: {}", code, count);
            }

            // Print data transfer
            let mb_sent = self.total_data_sent as f64 / 1_048_576.0;
            let mb_recv = self.total_data_received as f64 / 1_048_576.0;
            println!("\nData Transfer:");
            println!("  Sent:     {:.2} MB", mb_sent);
            println!("  Received: {:.2} MB", mb_recv);

            // Print connection pool metrics
            let pool_total = self.pool_hits + self.pool_misses;
            if pool_total > 0 {
                let pool_rate = self.pool_hits as f64 / pool_total as f64 * 100.0;
                println!("\nConnection Pool:");
                println!("  Reused:  {} ({:.1}%)", self.pool_hits, pool_rate);
                println!("  New:     {}", self.pool_misses);
            }
        }

        if !self.requests.is_empty() {
            println!("\nGrouped Requests:");
            let mut groups: Vec<_> = self.requests.iter().collect();
            groups.sort_by_key(|a| a.0);
            for (name, stats) in groups {
                let p95 = Duration::from_micros(stats.histogram.value_at_quantile(0.95));
                println!("  Request: {}", name);
                println!("    Count: {}", stats.total_requests);
                println!("    P95:   {:?}", p95);
                if stats.error_count > 0 {
                    println!("    Errors: {}", stats.error_count);
                }
            }
        }

        if !self.errors.is_empty() {
            println!("\nErrors:");
            // Most frequent first; ties broken by message for stable output.
            let mut errs: Vec<_> = self.errors.iter().collect();
            errs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            for (err, count) in errs {
                // An error message may span multiple lines (message + stack
                // trace). Prefix the first line with the dedup count and indent
                // any continuation lines so the count stays readable.
                let mut lines = err.lines();
                let first = lines.next().unwrap_or("");
                println!("  {}\u{00d7} {}", count, first);
                for line in lines {
                    println!("       {}", line.trim_end());
                }
            }
        }

        if !self.checks.is_empty() {
            println!("\nChecks:");
            let mut checks: Vec<_> = self.checks.iter().collect();
            checks.sort_by_key(|a| a.0);
            for (name, (total, passes)) in checks {
                let fail = total - passes;
                let percent = (*passes as f64 / *total as f64) * 100.0;
                if fail > 0 {
                    println!(
                        "  ✓ {} : {:.2}% ({} passed, {} failed)",
                        name, percent, passes, fail
                    );
                } else {
                    println!("  ✓ {} : 100% ({} passed)", name, passes);
                }
            }
        }

        // Custom Metrics Reporting
        if !self.histograms.is_empty() {
            println!("\nHistograms:");
            for (name, h) in &self.histograms {
                let p95 = h.value_at_quantile(0.95) as f64 / 1000.0;
                let avg = self.histogram_sums.get(name).unwrap_or(&0.0) / h.len().max(1) as f64;
                println!(
                    "  {}: p95={:.3}, avg={:.2}, count={}",
                    name,
                    p95,
                    avg,
                    h.len()
                );
            }
        }

        if !self.counters.is_empty() {
            println!("\nCounters:");
            for (name, val) in &self.counters {
                println!("  {}: {:.2}", name, val);
            }
        }

        if !self.gauges.is_empty() {
            println!("\nGauges:");
            for (name, val) in &self.gauges {
                println!("  {}: {:.2}", name, val);
            }
        }

        if !self.rates.is_empty() {
            println!("\nRates:");
            for (name, (total, success)) in &self.rates {
                let rate = if *total > 0 {
                    *success as f64 / *total as f64
                } else {
                    0.0
                };
                println!("  {}: {:.2}% ({}/{})", name, rate * 100.0, success, total);
            }
        }

        println!("--------------------\n");
    }

    /// Validate thresholds scoped to a specific scenario.
    /// Filters requests by scenario name prefix and builds a sub-aggregator
    /// to evaluate thresholds only against that scenario's metrics.
    pub fn validate_scenario_thresholds(
        &self,
        scenario_name: &str,
        criteria: &HashMap<String, Vec<String>>,
    ) -> Vec<String> {
        // Build a sub-aggregator containing only this scenario's request data
        let mut sub = StatsAggregator::new();
        let prefix = format!("{}::", scenario_name);

        for (name, stats) in &self.requests {
            if name.starts_with(&prefix) {
                sub.total_requests += stats.total_requests;
                sub.total_duration += stats.total_duration;
                if sub.min_duration.is_none() || stats.min_duration < sub.min_duration {
                    sub.min_duration = stats.min_duration;
                }
                if stats.max_duration > sub.max_duration {
                    sub.max_duration = stats.max_duration;
                }
                sub.histogram.add(&stats.histogram).ok();
                sub.total_data_sent += stats.total_request_size;
                sub.total_data_received += stats.total_response_size;
                // Count errors from grouped request stats
                // (error_count is tracked per-request group)
                let entry = sub.errors.entry("error".to_string()).or_insert(0);
                *entry += stats.error_count;
            }
        }

        // Copy custom metrics, checks, rates, counters, gauges as-is
        // (they are global; scenario-scoped custom metrics would need tags filtering
        //  which is a future enhancement)
        sub.checks = self.checks.clone();
        sub.histograms = self.histograms.clone();
        sub.histogram_sums = self.histogram_sums.clone();
        sub.rates = self.rates.clone();
        sub.counters = self.counters.clone();
        sub.gauges = self.gauges.clone();

        // Remove the synthetic "error" entry if count is 0
        if sub.errors.get("error") == Some(&0) {
            sub.errors.remove("error");
        }

        // Prefix failure messages with scenario name
        sub.validate_thresholds(criteria)
            .into_iter()
            .map(|f| format!("[scenario: {}] {}", scenario_name, f))
            .collect()
    }

    #[allow(dead_code)]
    pub fn validate_thresholds(&self, criteria: &HashMap<String, Vec<String>>) -> Vec<String> {
        let mut failures = Vec::new();
        let report = self.to_report();

        for (metric_name, thresholds) in criteria {
            if metric_name.contains('{') {
                // k6 tagged sub-metric (e.g. http_req_duration{name:login}).
                // Not supported; fail rather than compare against nothing.
                for threshold in thresholds {
                    failures.push(format!(
                        "Threshold UNSUPPORTED: {} '{}' (tag filters in metric names are not supported)",
                        metric_name, threshold
                    ));
                }
                continue;
            }
            for threshold in thresholds {
                let Some((check_type, operator, value)) = parse_threshold(threshold) else {
                    // An unparseable threshold must not silently pass in CI.
                    failures.push(format!(
                        "Threshold INVALID: {} '{}' (expected e.g. 'p95 < 500' or 'p(95)<500')",
                        metric_name, threshold
                    ));
                    continue;
                };
                let check_type = check_type.as_str();

                let actual_value: Option<f64> = if metric_name == "http_req_duration" {
                    match check_type {
                        "p50" | "med" => Some(report.p50_latency_ms),
                        "p90" => Some(report.p90_latency_ms),
                        "p95" => Some(report.p95_latency_ms),
                        "p99" => Some(report.p99_latency_ms),
                        "avg" => Some(report.avg_latency_ms),
                        "max" => Some(report.max_latency_ms as f64),
                        "min" => Some(report.min_latency_ms as f64),
                        _ => None,
                    }
                } else if metric_name == "http_req_failed" {
                    match check_type {
                        "rate" if report.total_requests > 0 => {
                            let total_errors: usize = report.errors.values().sum();
                            Some(total_errors as f64 / report.total_requests as f64)
                        }
                        "rate" => Some(0.0),
                        _ => None,
                    }
                } else if metric_name == "http_reqs" {
                    match check_type {
                        "count" => Some(report.total_requests as f64),
                        _ => None,
                    }
                } else if let Some(h) = report.histograms.get(metric_name) {
                    // Custom Histogram
                    match check_type {
                        "p95" => Some(h.p95),
                        "p99" => Some(h.p99),
                        "p90" => Some(h.p90),
                        "avg" => Some(h.avg),
                        "max" => Some(h.max),
                        "min" => Some(h.min),
                        "count" => Some(h.count as f64),
                        _ => None,
                    }
                } else if let Some(r) = report.rates.get(metric_name) {
                    // Custom Rate
                    (check_type == "rate").then_some(r.rate)
                } else if let Some(val) = report.counters.get(metric_name) {
                    // Custom Counter
                    (check_type == "count" || check_type == "value").then_some(*val)
                } else if let Some(val) = report.gauges.get(metric_name) {
                    // Custom Gauge
                    (check_type == "value").then_some(*val)
                } else {
                    // A custom metric that was never recorded counts as zero
                    // (a counter that never fired), as before.
                    Some(0.0)
                };

                let Some(actual_value) = actual_value else {
                    failures.push(format!(
                        "Threshold UNSUPPORTED: {} '{}' (no '{}' value for this metric)",
                        metric_name, threshold, check_type
                    ));
                    continue;
                };

                let pass = match operator {
                    "<" => actual_value < value,
                    "<=" => actual_value <= value,
                    ">" => actual_value > value,
                    ">=" => actual_value >= value,
                    "==" => (actual_value - value).abs() < f64::EPSILON,
                    _ => false,
                };

                if !pass {
                    failures.push(format!(
                        "Threshold FAILED: {} {} {} (actual: {:.2})",
                        metric_name, check_type, threshold, actual_value
                    ));
                }
            }
        }
        failures
    }
}

/// Parse a threshold expression into (stat, operator, value).
///
/// Accepts the spaced form (`p95 < 500`), the compact form (`p95<500`) and
/// k6's percentile syntax (`p(95)<500`, `p(99.9) < 1000`), so k6 scripts
/// keep their thresholds. Returns None if the expression is malformed.
pub fn parse_threshold(expr: &str) -> Option<(String, &'static str, f64)> {
    let expr = expr.trim();
    let (op_pos, op): (usize, &'static str) = ["<=", ">=", "==", "<", ">"]
        .iter()
        .filter_map(|op| expr.find(op).map(|i| (i, *op)))
        .min_by_key(|(i, op)| (*i, std::cmp::Reverse(op.len())))?;
    let stat = expr[..op_pos].trim();
    let value: f64 = expr[op_pos + op.len()..].trim().parse().ok()?;
    if stat.is_empty() || !value.is_finite() {
        return None;
    }
    let stat = match stat.strip_prefix("p(").and_then(|r| r.strip_suffix(')')) {
        Some(pct) => {
            let pct = pct.trim();
            pct.parse::<f64>().ok()?;
            format!("p{}", pct)
        }
        None => stat.to_string(),
    };
    Some((stat, op, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Duration;

    #[test]
    fn parse_threshold_accepts_spaced_compact_and_k6_forms() {
        assert_eq!(
            parse_threshold("p95 < 500"),
            Some(("p95".into(), "<", 500.0))
        );
        assert_eq!(parse_threshold("p95<500"), Some(("p95".into(), "<", 500.0)));
        assert_eq!(
            parse_threshold("p(95)<500"),
            Some(("p95".into(), "<", 500.0))
        );
        assert_eq!(
            parse_threshold("p(99.9) <= 1000"),
            Some(("p99.9".into(), "<=", 1000.0))
        );
        assert_eq!(
            parse_threshold("rate<0.01"),
            Some(("rate".into(), "<", 0.01))
        );
        assert_eq!(
            parse_threshold("count >= 10"),
            Some(("count".into(), ">=", 10.0))
        );
        assert_eq!(parse_threshold("avg==2"), Some(("avg".into(), "==", 2.0)));
    }

    #[test]
    fn parse_threshold_rejects_malformed() {
        assert_eq!(parse_threshold("p95"), None);
        assert_eq!(parse_threshold("< 500"), None);
        assert_eq!(parse_threshold("p95 < abc"), None);
        assert_eq!(parse_threshold("p(x)<5"), None);
    }

    #[test]
    fn unsupported_or_invalid_thresholds_fail_instead_of_passing() {
        let mut agg = StatsAggregator::new();
        agg.add(Metric::Request {
            name: "t".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(10),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });
        let mut criteria = HashMap::new();
        criteria.insert(
            "http_req_duration".to_string(),
            vec!["p(95)<1000".to_string(), "p50 < 1000".to_string()],
        );
        assert!(agg.validate_thresholds(&criteria).is_empty());

        criteria.insert(
            "http_req_duration".to_string(),
            vec![
                "p95 lt 5".to_string(),
                "p(99.9)<1000".to_string(),
                "p(95)<1".to_string(),
            ],
        );
        let failures = agg.validate_thresholds(&criteria);
        assert_eq!(failures.len(), 3, "{failures:?}");

        let mut tagged = HashMap::new();
        tagged.insert(
            "http_req_duration{name:login}".to_string(),
            vec!["p(95)<1000".to_string()],
        );
        assert_eq!(agg.validate_thresholds(&tagged).len(), 1);
    }

    #[test]
    fn test_aggregator_math() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Request {
            name: "test".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        agg.add(Metric::Request {
            name: "test".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(200),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        assert_eq!(agg.total_requests, 2);
        assert_eq!(agg.total_duration, Duration::from_millis(300));
        assert_eq!(agg.min_duration, Some(Duration::from_millis(100)));
        assert_eq!(agg.max_duration, Duration::from_millis(200));
        assert_eq!(*agg.status_codes.get(&200).unwrap(), 2);
    }

    #[test]
    fn test_aggregator_errors() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Request {
            name: "test".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(10),
                ..Default::default()
            },
            status: 0,
            error: Some("Timeout".to_string()),
            tags: HashMap::new(),
        });

        assert_eq!(agg.total_requests, 1);
        assert_eq!(*agg.errors.get("Timeout").unwrap(), 1);
    }

    #[test]
    fn test_iteration_error_message_is_surfaced() {
        let mut agg = StatsAggregator::new();

        // A failed iteration emits BOTH `::iteration` and `::iteration_total`
        // carrying the same JS exception message.
        for name in ["default::iteration", "default::iteration_total"] {
            agg.add(Metric::Request {
                name: name.to_string(),
                timings: RequestTimings {
                    duration: Duration::from_millis(1),
                    ..Default::default()
                },
                status: 0,
                error: Some("ReferenceError: browser is not defined".to_string()),
                tags: HashMap::new(),
            });
        }

        // Iteration metrics are internal bookkeeping, not HTTP requests.
        assert_eq!(agg.total_requests, 0);
        // But the script error MUST be surfaced, exactly once (the two twin
        // metrics must not double-count).
        assert_eq!(
            *agg.errors
                .get("ReferenceError: browser is not defined")
                .unwrap(),
            1
        );
    }

    #[test]
    fn test_iteration_only_failure_is_reportable() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Request {
            name: "default::iteration".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(1),
                ..Default::default()
            },
            status: 0,
            error: Some("TypeError: x is not a function".to_string()),
            tags: HashMap::new(),
        });

        // No successful HTTP request, but the run is NOT empty: a failure was
        // recorded, so the summary must not claim "No metrics collected".
        assert_eq!(agg.total_requests, 0);
        assert!(agg.has_reportable_data());
    }

    #[test]
    fn test_empty_run_is_not_reportable() {
        let agg = StatsAggregator::new();
        assert!(!agg.has_reportable_data());
    }

    #[test]
    fn test_aggregator_checks() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Check {
            name: "status is 200".to_string(),
            success: true,
            message: None,
        });
        agg.add(Metric::Check {
            name: "status is 200".to_string(),
            success: false,
            message: Some("Custom failure message".to_string()),
        });

        let (total, passes) = agg.checks.get("status is 200").unwrap();
        assert_eq!(*total, 2);
        assert_eq!(*passes, 1);
    }

    #[test]
    fn test_aggregator_histogram() {
        let mut agg = StatsAggregator::new();

        // Add 100 requests with duration i * 1ms
        for i in 1..=100 {
            agg.add(Metric::Request {
                name: "test".to_string(),
                timings: RequestTimings {
                    duration: Duration::from_millis(i),
                    ..Default::default()
                },
                status: 200,
                error: None,
                tags: HashMap::new(),
            });
        }

        // P50 should be around 50ms (50000us)
        let p50 = agg.histogram.value_at_quantile(0.5);
        assert!((49000..=51000).contains(&p50), "P50 was {}", p50);

        // P99 should be around 99ms (99000us)
        let p99 = agg.histogram.value_at_quantile(0.99);
        assert!((98000..=100000).contains(&p99), "P99 was {}", p99);
    }

    #[test]
    fn test_report_generation() {
        let mut agg = StatsAggregator::new();
        agg.add(Metric::Request {
            name: "req1".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        let report = agg.to_report();
        assert_eq!(report.total_requests, 1);
        assert_eq!(report.avg_latency_ms, 100.0);

        let json = agg.to_json();
        assert!(json.contains("\"total_requests\": 1"));
        assert!(json.contains("\"avg_latency_ms\": 100.0"));

        let html = crate::stats::html::generate_html(&report);
        assert!(html.contains("Fusillade Load Test Report"));
        assert!(html.contains("100.00 ms"));
    }

    #[test]
    fn test_validate_criteria() {
        let mut agg = StatsAggregator::new();

        // Add some successful requests
        for i in 1..=100 {
            agg.add(Metric::Request {
                name: "api".to_string(),
                timings: RequestTimings {
                    duration: Duration::from_millis(i),
                    ..Default::default()
                },
                status: 200,
                error: None,
                tags: HashMap::new(),
            });
        }

        let mut criteria = HashMap::new();
        // Should pass: p95 is ~95ms, which is < 200
        criteria.insert(
            "http_req_duration".to_string(),
            vec!["p95 < 200".to_string()],
        );
        // Should pass: rate is 0, which is < 0.1
        criteria.insert(
            "http_req_failed".to_string(),
            vec!["rate < 0.1".to_string()],
        );

        let failures = agg.validate_thresholds(&criteria);
        assert!(
            failures.is_empty(),
            "Expected no failures, got: {:?}",
            failures
        );

        // Test failing criteria
        let mut fail_criteria = HashMap::new();
        fail_criteria.insert(
            "http_req_duration".to_string(),
            vec!["p95 < 50".to_string()],
        );

        let failures = agg.validate_thresholds(&fail_criteria);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("FAILED"));
    }

    #[test]
    fn test_criteria_operators() {
        let mut agg = StatsAggregator::new();
        agg.add(Metric::Request {
            name: "api".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        let mut c = HashMap::new();
        c.insert(
            "http_req_duration".to_string(),
            vec!["avg <= 100".to_string()],
        );
        assert!(agg.validate_thresholds(&c).is_empty());

        let mut c = HashMap::new();
        c.insert(
            "http_req_duration".to_string(),
            vec!["avg >= 100".to_string()],
        );
        assert!(agg.validate_thresholds(&c).is_empty());

        let mut c = HashMap::new();
        c.insert(
            "http_req_duration".to_string(),
            vec!["avg > 100".to_string()],
        );
        assert_eq!(agg.validate_thresholds(&c).len(), 1);
    }

    #[test]
    fn test_report_empty() {
        let agg = StatsAggregator::new();
        let report = agg.to_report();

        assert_eq!(report.total_requests, 0);
        assert_eq!(report.avg_latency_ms, 0.0);
        assert_eq!(report.p99_latency_ms, 0.0);

        let html = crate::stats::html::generate_html(&report);
        assert!(html.contains("No requests were made"));
    }

    // ==================== Custom Metrics Tests ====================

    #[test]
    fn test_custom_histogram() {
        let mut agg = StatsAggregator::new();

        // Add values to a custom histogram
        for i in 1..=100 {
            agg.add(Metric::Histogram {
                name: "checkout_duration".to_string(),
                value: i as f64,
                tags: HashMap::new(),
            });
        }

        let report = agg.to_report();
        let hist = report
            .histograms
            .get("checkout_duration")
            .expect("Histogram should exist");

        assert_eq!(hist.count, 100);
        assert!((hist.min - 1.0).abs() < 1.0, "Min was {}", hist.min);
        assert!((hist.max - 100.0).abs() < 1.0, "Max was {}", hist.max);
        assert!((hist.avg - 50.5).abs() < 1.0, "Avg was {}", hist.avg);
        assert!(hist.p95 >= 94.0 && hist.p95 <= 97.0, "P95 was {}", hist.p95);
    }

    #[test]
    fn test_custom_histogram_float_precision() {
        let mut agg = StatsAggregator::new();

        // Add values with decimal precision
        agg.add(Metric::Histogram {
            name: "response_time".to_string(),
            value: 1.234,
            tags: HashMap::new(),
        });
        agg.add(Metric::Histogram {
            name: "response_time".to_string(),
            value: 5.678,
            tags: HashMap::new(),
        });
        agg.add(Metric::Histogram {
            name: "response_time".to_string(),
            value: 9.012,
            tags: HashMap::new(),
        });

        let report = agg.to_report();
        let hist = report
            .histograms
            .get("response_time")
            .expect("Histogram should exist");

        // Verify decimal precision is preserved (within 0.02 tolerance due to HdrHistogram bucketing)
        assert!(
            (hist.min - 1.234).abs() < 0.02,
            "Min should be ~1.234, got {}",
            hist.min
        );
        assert!(
            (hist.max - 9.012).abs() < 0.02,
            "Max should be ~9.012, got {}",
            hist.max
        );
        // avg = (1.234 + 5.678 + 9.012) / 3 = 5.308
        // Avg uses exact sum, so it should be very precise
        assert!(
            (hist.avg - 5.308).abs() < 0.001,
            "Avg should be ~5.308, got {}",
            hist.avg
        );
    }

    #[test]
    fn test_custom_counter() {
        let mut agg = StatsAggregator::new();

        // Add values to a counter
        agg.add(Metric::Counter {
            name: "items_sold".to_string(),
            value: 5.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Counter {
            name: "items_sold".to_string(),
            value: 3.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Counter {
            name: "items_sold".to_string(),
            value: 2.0,
            tags: HashMap::new(),
        });

        let report = agg.to_report();
        let counter = report
            .counters
            .get("items_sold")
            .expect("Counter should exist");

        assert_eq!(*counter, 10.0);
    }

    #[test]
    fn test_custom_gauge() {
        let mut agg = StatsAggregator::new();

        // Gauge should always store the latest value
        agg.add(Metric::Gauge {
            name: "queue_size".to_string(),
            value: 10.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Gauge {
            name: "queue_size".to_string(),
            value: 25.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Gauge {
            name: "queue_size".to_string(),
            value: 5.0,
            tags: HashMap::new(),
        });

        let report = agg.to_report();
        let gauge = report.gauges.get("queue_size").expect("Gauge should exist");

        assert_eq!(*gauge, 5.0); // Should be the last value
    }

    #[test]
    fn test_custom_rate() {
        let mut agg = StatsAggregator::new();

        // Add some successes and failures
        for _ in 0..8 {
            agg.add(Metric::Rate {
                name: "cache_hit".to_string(),
                success: true,
                tags: HashMap::new(),
            });
        }
        for _ in 0..2 {
            agg.add(Metric::Rate {
                name: "cache_hit".to_string(),
                success: false,
                tags: HashMap::new(),
            });
        }

        let report = agg.to_report();
        let rate = report.rates.get("cache_hit").expect("Rate should exist");

        assert_eq!(rate.total, 10);
        assert_eq!(rate.success, 8);
        assert!(
            (rate.rate - 0.8).abs() < f64::EPSILON,
            "Rate was {}",
            rate.rate
        );
    }

    #[test]
    fn test_custom_metrics_threshold_validation() {
        let mut agg = StatsAggregator::new();

        // Add custom histogram values
        for i in 1..=100 {
            agg.add(Metric::Histogram {
                name: "api_latency".to_string(),
                value: i as f64,
                tags: HashMap::new(),
            });
        }

        // Add custom counter
        agg.add(Metric::Counter {
            name: "requests".to_string(),
            value: 150.0,
            tags: HashMap::new(),
        });

        // Add custom rate (90% success)
        for _ in 0..9 {
            agg.add(Metric::Rate {
                name: "success".to_string(),
                success: true,
                tags: HashMap::new(),
            });
        }
        agg.add(Metric::Rate {
            name: "success".to_string(),
            success: false,
            tags: HashMap::new(),
        });

        // Add custom gauge
        agg.add(Metric::Gauge {
            name: "memory".to_string(),
            value: 50.0,
            tags: HashMap::new(),
        });

        // Test passing thresholds
        let mut criteria = HashMap::new();
        criteria.insert("api_latency".to_string(), vec!["p95 < 200".to_string()]);
        criteria.insert("requests".to_string(), vec!["count > 100".to_string()]);
        criteria.insert("success".to_string(), vec!["rate > 0.8".to_string()]);
        criteria.insert("memory".to_string(), vec!["value < 100".to_string()]);

        let failures = agg.validate_thresholds(&criteria);
        assert!(
            failures.is_empty(),
            "Expected no failures, got: {:?}",
            failures
        );

        // Test failing thresholds
        let mut fail_criteria = HashMap::new();
        fail_criteria.insert("api_latency".to_string(), vec!["p95 < 50".to_string()]);
        fail_criteria.insert("requests".to_string(), vec!["count > 200".to_string()]);
        fail_criteria.insert("success".to_string(), vec!["rate > 0.95".to_string()]);
        fail_criteria.insert("memory".to_string(), vec!["value < 25".to_string()]);

        let failures = agg.validate_thresholds(&fail_criteria);
        assert_eq!(
            failures.len(),
            4,
            "Expected 4 failures, got: {:?}",
            failures
        );
    }

    #[test]
    fn test_custom_metrics_in_json() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Histogram {
            name: "latency".to_string(),
            value: 100.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Counter {
            name: "count".to_string(),
            value: 42.0,
            tags: HashMap::new(),
        });
        agg.add(Metric::Gauge {
            name: "temp".to_string(),
            value: 98.6,
            tags: HashMap::new(),
        });
        agg.add(Metric::Rate {
            name: "hit_rate".to_string(),
            success: true,
            tags: HashMap::new(),
        });

        let json = agg.to_json();

        assert!(
            json.contains("\"histograms\""),
            "JSON should contain histograms"
        );
        assert!(
            json.contains("\"counters\""),
            "JSON should contain counters"
        );
        assert!(json.contains("\"gauges\""), "JSON should contain gauges");
        assert!(json.contains("\"rates\""), "JSON should contain rates");
        assert!(
            json.contains("\"latency\""),
            "JSON should contain latency histogram"
        );
        assert!(
            json.contains("\"count\""),
            "JSON should contain count counter"
        );
        assert!(json.contains("\"temp\""), "JSON should contain temp gauge");
        assert!(
            json.contains("\"hit_rate\""),
            "JSON should contain hit_rate rate"
        );
    }

    #[test]
    fn test_no_endpoint_tracking() {
        // With no_endpoint_tracking enabled, per-endpoint stats should be skipped
        let mut agg = StatsAggregator::new();
        agg.no_endpoint_tracking = true;

        agg.add(Metric::Request {
            name: "GET /api/users".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });
        agg.add(Metric::Request {
            name: "POST /api/orders".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(50),
                ..Default::default()
            },
            status: 201,
            error: None,
            tags: HashMap::new(),
        });

        let report = agg.to_report();

        // Global stats should still be tracked
        assert_eq!(report.total_requests, 2);
        assert!(report.avg_latency_ms > 0.0);

        // Per-endpoint stats should be empty when no_endpoint_tracking is enabled
        assert!(
            report.grouped_requests.is_empty(),
            "grouped_requests should be empty when no_endpoint_tracking is enabled"
        );
    }

    #[test]
    fn test_endpoint_tracking_enabled() {
        // With no_endpoint_tracking disabled (default), per-endpoint stats should be tracked
        let mut agg = StatsAggregator::new();
        // no_endpoint_tracking is false by default

        agg.add(Metric::Request {
            name: "GET /api/users".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        let report = agg.to_report();

        // Per-endpoint stats should exist
        assert!(
            !report.grouped_requests.is_empty(),
            "grouped_requests should NOT be empty when no_endpoint_tracking is disabled"
        );
        assert!(
            report.grouped_requests.contains_key("GET /api/users"),
            "Should track endpoint stats for GET /api/users"
        );
    }

    #[test]
    fn test_pool_metrics() {
        let mut agg = StatsAggregator::new();

        // Pool miss: connecting > 0
        agg.add(Metric::Request {
            name: "req1".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                connecting: Duration::from_millis(10),
                pool_reused: false,
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        // Pool hit: connecting == 0, pool_reused = true
        agg.add(Metric::Request {
            name: "req2".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(50),
                pool_reused: true,
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        // Another pool hit
        agg.add(Metric::Request {
            name: "req3".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(60),
                pool_reused: true,
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        assert_eq!(agg.pool_hits, 2);
        assert_eq!(agg.pool_misses, 1);

        let report = agg.to_report();
        assert_eq!(report.pool_hits, 2);
        assert_eq!(report.pool_misses, 1);
    }

    #[test]
    fn test_pool_metrics_in_json() {
        let mut agg = StatsAggregator::new();

        agg.add(Metric::Request {
            name: "test".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(100),
                pool_reused: true,
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        let json = agg.to_json();
        assert!(
            json.contains("\"pool_hits\": 1"),
            "JSON should contain pool_hits"
        );
        assert!(
            json.contains("\"pool_misses\": 0"),
            "JSON should contain pool_misses"
        );
    }

    #[test]
    fn test_iteration_metrics_excluded_from_total() {
        let mut agg = StatsAggregator::new();

        // Add a real HTTP request
        agg.add(Metric::Request {
            name: "localhost:3000/api/users".to_string(),
            timings: RequestTimings {
                duration: Duration::from_micros(500),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        // Add iteration metrics (should NOT count toward total_requests)
        agg.add(Metric::Request {
            name: "iteration".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(1),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });
        agg.add(Metric::Request {
            name: "iteration_total".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(2),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        // Add scenario-prefixed iteration metrics
        agg.add(Metric::Request {
            name: "default::iteration".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(1),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });
        agg.add(Metric::Request {
            name: "default::iteration_total".to_string(),
            timings: RequestTimings {
                duration: Duration::from_millis(2),
                ..Default::default()
            },
            status: 200,
            error: None,
            tags: HashMap::new(),
        });

        let report = agg.to_report();

        // Only the real HTTP request should be counted
        assert_eq!(
            report.total_requests, 1,
            "iteration metrics should not be counted in total_requests"
        );

        // Iteration metrics should still appear in grouped_requests
        assert!(
            report.grouped_requests.contains_key("iteration"),
            "iteration should still be tracked in grouped_requests"
        );
        assert!(
            report.grouped_requests.contains_key("iteration_total"),
            "iteration_total should still be tracked in grouped_requests"
        );

        // Global histogram should only contain the real request
        assert_eq!(
            report.status_codes.len(),
            1,
            "only real request status codes should be tracked"
        );
        assert_eq!(report.status_codes[&200], 1);
    }
}
