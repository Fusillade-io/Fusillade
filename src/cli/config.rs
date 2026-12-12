use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Executor type determines how workers are scheduled
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutorType {
    /// Fixed number of workers that loop continuously (closed model)
    #[default]
    #[serde(alias = "constant-vus")]
    ConstantWorkers,
    /// Workers ramp up/down according to schedule stages (closed model)
    #[serde(alias = "ramping-vus")]
    RampingWorkers,
    /// Fixed iteration rate regardless of response time (open model)
    ConstantArrivalRate,
    /// Iteration rate changes according to schedule stages (open model)
    RampingArrivalRate,
    /// Each worker runs a fixed number of iterations then stops
    #[serde(alias = "per-vu-iterations")]
    PerWorkerIterations,
    /// All workers share a fixed pool of iterations
    SharedIterations,
}

#[derive(Debug, Serialize, Deserialize, Clone, JsonSchema)]
pub struct ScheduleStep {
    pub duration: String,
    pub target: usize,
}

/// Configuration for a single scenario within multi-scenario tests
#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
pub struct ScenarioConfig {
    /// Executor type (constant-workers, ramping-workers, constant-arrival-rate, per-worker-iterations)
    pub executor: Option<ExecutorType>,
    /// Number of concurrent workers
    pub workers: Option<usize>,
    /// Duration of the scenario
    pub duration: Option<String>,
    /// Fixed iterations per worker
    pub iterations: Option<u64>,
    /// Ramping schedule (alias: stages)
    #[serde(alias = "stages")]
    pub schedule: Option<Vec<ScheduleStep>>,
    /// Rate for arrival-rate executors
    pub rate: Option<u64>,
    /// Time unit for rate
    pub time_unit: Option<String>,
    /// Function name to execute (default: "default")
    pub exec: Option<String>,
    /// Delay before starting this scenario (e.g., "30s")
    #[serde(alias = "startTime")]
    pub start_time: Option<String>,
    /// Per-scenario thresholds (alias: thresholds)
    #[serde(alias = "thresholds")]
    pub thresholds: Option<HashMap<String, Vec<String>>>,
    /// Worker thread stack size in bytes (default: 32KB). Increase if encountering stack overflows.
    pub stack_size: Option<usize>,
    /// Sink (discard) response bodies to save memory. Body is still downloaded from the network
    /// (required for connection keep-alive), but immediately discarded instead of being stored.
    /// When enabled, response.body will be null. Useful for high-throughput tests
    /// where response content is not needed for assertions.
    #[serde(alias = "responseSink")]
    pub response_sink: Option<bool>,
    /// Disable connection pooling. Every HTTP request establishes a new connection.
    /// Enables accurate DNS, TCP connect, and TLS handshake timing per request.
    /// Reduces throughput but provides realistic end-user latency measurements.
    #[serde(alias = "noPool")]
    pub no_pool: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, JsonSchema)]
pub struct Config {
    /// Number of concurrent workers
    pub workers: Option<usize>,
    /// Duration of the test (e.g., "10s", "1m")
    pub duration: Option<String>,
    /// Ramping schedule (alias: stages)
    #[serde(alias = "stages")]
    pub schedule: Option<Vec<ScheduleStep>>,
    /// Executor type (constant-workers, ramping-workers, constant-arrival-rate, etc.)
    pub executor: Option<ExecutorType>,
    /// Rate for arrival-rate executors
    pub rate: Option<u64>,
    /// Time unit for rate (e.g., "1s", "1m")
    pub time_unit: Option<String>,
    /// Pass/Fail criteria (thresholds)
    pub criteria: Option<HashMap<String, Vec<String>>>,
    /// Minimum time per iteration
    pub min_iteration_duration: Option<String>,
    /// Target URL to warmup connections before starting
    pub warmup: Option<String>,
    /// Graceful shutdown wait time
    pub stop: Option<String>,
    /// Fixed number of iterations per worker
    pub iterations: Option<u64>,
    /// Multiple scenarios with independent configs
    pub scenarios: Option<HashMap<String, ScenarioConfig>>,
    /// Chaos injection: Jitter duration (e.g., "500ms")
    pub jitter: Option<String>,
    /// Chaos injection: Packet drop probability (0.0 - 1.0)
    pub drop: Option<f64>,
    /// Worker thread stack size in bytes (default: 32KB). Increase if encountering stack overflows with complex scripts.
    pub stack_size: Option<usize>,
    /// Maximum JS heap memory per worker in bytes (default: 262144 / 256KB).
    /// Increase for scripts with large data structures.
    #[serde(alias = "heapSize")]
    pub heap_size: Option<usize>,
    /// Sink (discard) response bodies to save memory. Body is still downloaded from the network
    /// (required for connection keep-alive), but immediately discarded instead of being stored.
    /// When enabled, response.body will be null. Useful for high-throughput tests
    /// where response content is not needed for assertions.
    #[serde(alias = "responseSink")]
    pub response_sink: Option<bool>,
    /// Disable per-endpoint (per-URL) metrics tracking. When enabled, only aggregate
    /// metrics are collected, reducing memory usage for high-cardinality URL patterns.
    /// Endpoint tracking is ON by default.
    #[serde(alias = "noEndpointTracking")]
    pub no_endpoint_tracking: Option<bool>,
    /// Abort the test immediately if any threshold is breached. Useful for CI/CD to fail fast.
    /// When enabled, the test will exit with a non-zero status code on threshold failure.
    #[serde(alias = "abortOnFail")]
    pub abort_on_fail: Option<bool>,
    /// Enable memory-safe mode: throttle worker spawning if memory usage is high.
    /// When system memory exceeds 85%, new worker spawning is paused.
    /// When memory exceeds 95%, existing workers are gradually stopped.
    #[serde(alias = "memorySafe")]
    pub memory_safe: Option<bool>,
    /// Skip TLS certificate verification. Use for self-signed certificates.
    /// WARNING: This is insecure and should only be used for testing.
    pub insecure: Option<bool>,
    /// Maximum number of HTTP redirects to follow (default: 10, 0 to disable)
    #[serde(alias = "maxRedirects")]
    pub max_redirects: Option<u32>,
    /// Default User-Agent header for all HTTP requests
    #[serde(alias = "userAgent")]
    pub user_agent: Option<String>,
    /// Disable connection pooling. Every HTTP request establishes a new connection.
    /// Enables accurate DNS, TCP connect, and TLS handshake timing per request.
    /// Reduces throughput but provides realistic end-user latency measurements.
    #[serde(alias = "noPool")]
    pub no_pool: Option<bool>,
    /// Expose all environment variables to JS scripts via __ENV.
    /// By default only FUSILLADE_* and K6_* prefixed variables are exposed.
    /// Enable this to restore behaviour where every env var is visible.
    #[serde(alias = "envPassthrough")]
    pub env_passthrough: Option<bool>,
}

impl Config {
    /// Merge `overrides` into `self`: every field that is set in `overrides`
    /// replaces the corresponding field in `self`; unset (`None`) fields leave
    /// `self` untouched. Used to apply the script -> config file -> CLI
    /// priority chain.
    ///
    /// The exhaustive destructuring (no `..`) is deliberate: adding a field to
    /// `Config` without handling it here is a compile error, so a new option
    /// can't be silently dropped from config-file merging again.
    pub fn merge_from(&mut self, overrides: Config) {
        macro_rules! merge_fields {
            ($($field:ident),+ $(,)?) => {
                let Config { $($field),+ } = overrides;
                $(
                    if $field.is_some() {
                        self.$field = $field;
                    }
                )+
            };
        }
        merge_fields!(
            workers,
            duration,
            schedule,
            executor,
            rate,
            time_unit,
            criteria,
            min_iteration_duration,
            warmup,
            stop,
            iterations,
            scenarios,
            jitter,
            drop,
            stack_size,
            heap_size,
            response_sink,
            no_endpoint_tracking,
            abort_on_fail,
            memory_safe,
            insecure,
            max_redirects,
            user_agent,
            no_pool,
            env_passthrough,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_alias_in_config_files() {
        let c: Config = serde_yaml::from_str(
            "stages:\n  - duration: 10s\n    target: 5\nscenarios:\n  a:\n    stages:\n      - duration: 1s\n        target: 2\n",
        )
        .unwrap();
        assert_eq!(c.schedule.as_ref().map(|s| s.len()), Some(1));
        assert_eq!(
            c.scenarios.unwrap()["a"]
                .schedule
                .as_ref()
                .map(|s| s[0].target),
            Some(2)
        );
    }
    use schemars::schema_for;

    #[test]
    fn test_config_schema() {
        let schema = schema_for!(Config);
        let schema_json = serde_json::to_string(&schema).unwrap();
        assert!(schema_json.contains("workers"));
        assert!(schema_json.contains("schedule"));
        assert!(schema_json.contains("criteria"));
    }

    #[test]
    fn test_config_deserialize_minimal() {
        let yaml = r#"
workers: 10
duration: "30s"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.workers, Some(10));
        assert_eq!(config.duration, Some("30s".to_string()));
    }

    #[test]
    fn test_config_deserialize_with_schedule() {
        let yaml = r#"
schedule:
  - duration: "10s"
    target: 5
  - duration: "20s"
    target: 10
  - duration: "10s"
    target: 0
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let schedule = config.schedule.unwrap();
        assert_eq!(schedule.len(), 3);
        assert_eq!(schedule[0].target, 5);
        assert_eq!(schedule[1].target, 10);
        assert_eq!(schedule[2].target, 0);
    }

    #[test]
    fn test_config_deserialize_with_criteria() {
        let yaml = r#"
criteria:
  http_req_duration:
    - "p95 < 500"
    - "avg < 200"
  checks:
    - "rate > 0.95"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let criteria = config.criteria.unwrap();
        assert!(criteria.contains_key("http_req_duration"));
        assert!(criteria.contains_key("checks"));
        assert_eq!(criteria["http_req_duration"].len(), 2);
    }

    #[test]
    fn test_config_deserialize_chaos() {
        let yaml = r#"
jitter: "100ms"
drop: 0.1
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.jitter, Some("100ms".to_string()));
        assert_eq!(config.drop, Some(0.1));
    }

    #[test]
    fn test_config_deserialize_arrival_rate() {
        let yaml = r#"
executor: constant-arrival-rate
rate: 100
time_unit: "1s"
duration: "1m"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.executor, Some(ExecutorType::ConstantArrivalRate));
        assert_eq!(config.rate, Some(100));
        assert_eq!(config.time_unit, Some("1s".to_string()));
    }

    #[test]
    fn test_config_deserialize_multi_scenario() {
        let yaml = r#"
scenarios:
  login:
    workers: 5
    duration: "30s"
    exec: "loginFlow"
  browse:
    workers: 20
    duration: "1m"
    start_time: "30s"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let scenarios = config.scenarios.unwrap();
        assert!(scenarios.contains_key("login"));
        assert!(scenarios.contains_key("browse"));
        assert_eq!(scenarios["login"].workers, Some(5));
        assert_eq!(scenarios["browse"].start_time, Some("30s".to_string()));
    }

    #[test]
    fn test_config_deserialize_json() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "iterations": 100
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.workers, Some(5));
        assert_eq!(config.iterations, Some(100));
    }

    #[test]
    fn test_scenario_config_defaults() {
        let config = ScenarioConfig::default();
        assert!(config.workers.is_none());
        assert!(config.duration.is_none());
        assert!(config.executor.is_none());
    }

    #[test]
    fn test_config_serialize_roundtrip() {
        let config = Config {
            workers: Some(10),
            duration: Some("30s".to_string()),
            drop: Some(0.05),
            ..Default::default()
        };
        let yaml = serde_yaml::to_string(&config).unwrap();
        let parsed: Config = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(config.workers, parsed.workers);
        assert_eq!(config.duration, parsed.duration);
        assert_eq!(config.drop, parsed.drop);
    }

    #[test]
    fn test_config_response_sink() {
        let yaml = r#"
workers: 10
duration: "30s"
response_sink: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.response_sink, Some(true));
    }

    #[test]
    fn test_config_response_sink_camel_case() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "responseSink": true
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.response_sink, Some(true));
    }

    #[test]
    fn test_scenario_config_response_sink() {
        let yaml = r#"
scenarios:
  load_test:
    workers: 100
    duration: "1m"
    response_sink: true
  normal_test:
    workers: 10
    duration: "30s"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let scenarios = config.scenarios.unwrap();
        assert_eq!(scenarios["load_test"].response_sink, Some(true));
        assert_eq!(scenarios["normal_test"].response_sink, None);
    }

    #[test]
    fn test_config_abort_on_fail() {
        let yaml = r#"
workers: 10
duration: "30s"
abort_on_fail: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.abort_on_fail, Some(true));
    }

    #[test]
    fn test_config_abort_on_fail_camel_case() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "abortOnFail": true
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.abort_on_fail, Some(true));
    }

    #[test]
    fn test_config_memory_safe() {
        let yaml = r#"
workers: 10000
duration: "5m"
memory_safe: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.memory_safe, Some(true));
    }

    #[test]
    fn test_config_memory_safe_camel_case() {
        let json = r#"{
            "workers": 5000,
            "duration": "5m",
            "memorySafe": true
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.memory_safe, Some(true));
    }

    #[test]
    fn test_config_no_endpoint_tracking() {
        let yaml = r#"
workers: 10
duration: "30s"
no_endpoint_tracking: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.no_endpoint_tracking, Some(true));
    }

    #[test]
    fn test_config_no_endpoint_tracking_camel_case() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "noEndpointTracking": true
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.no_endpoint_tracking, Some(true));
    }

    #[test]
    fn test_config_all_fields() {
        let yaml = r#"
workers: 50
duration: "2m"
schedule:
  - duration: "30s"
    target: 25
  - duration: "1m"
    target: 50
executor: "ramping-vus"
rate: 100
time_unit: "1s"
criteria:
  http_req_duration:
    - "p95<500"
min_iteration_duration: "1s"
warmup: "https://api.example.com/health"
stop: "10s"
iterations: 100
jitter: "100ms"
drop: 0.05
stack_size: 65536
response_sink: true
no_endpoint_tracking: false
abort_on_fail: true
memory_safe: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.workers, Some(50));
        assert_eq!(config.duration, Some("2m".to_string()));
        assert!(config.schedule.is_some());
        assert_eq!(config.schedule.as_ref().unwrap().len(), 2);
        assert_eq!(config.executor, Some(ExecutorType::RampingWorkers));
        assert_eq!(config.rate, Some(100));
        assert_eq!(config.time_unit, Some("1s".to_string()));
        assert!(config.criteria.is_some());
        assert_eq!(config.min_iteration_duration, Some("1s".to_string()));
        assert_eq!(
            config.warmup,
            Some("https://api.example.com/health".to_string())
        );
        assert_eq!(config.stop, Some("10s".to_string()));
        assert_eq!(config.iterations, Some(100));
        assert_eq!(config.jitter, Some("100ms".to_string()));
        assert_eq!(config.drop, Some(0.05));
        assert_eq!(config.stack_size, Some(65536));
        assert_eq!(config.response_sink, Some(true));
        assert_eq!(config.no_endpoint_tracking, Some(false));
        assert_eq!(config.abort_on_fail, Some(true));
        assert_eq!(config.memory_safe, Some(true));
    }

    #[test]
    fn test_merge_from_overrides_set_fields_and_preserves_unset() {
        let mut config = Config {
            workers: Some(10),
            duration: Some("30s".to_string()),
            jitter: Some("100ms".to_string()),
            ..Default::default()
        };

        config.merge_from(Config {
            workers: Some(50),
            duration: Some("1m".to_string()),
            drop: Some(0.05),
            ..Default::default()
        });

        assert_eq!(config.workers, Some(50)); // overridden
        assert_eq!(config.duration, Some("1m".to_string())); // overridden
        assert_eq!(config.jitter, Some("100ms".to_string())); // preserved
        assert_eq!(config.drop, Some(0.05)); // newly set
    }

    /// Builds a Config with every single field set, so the every-field merge
    /// tests below fail if a field is added to Config but forgotten in merge_from.
    fn config_with_all_fields_set() -> Config {
        let config = Config {
            workers: Some(50),
            duration: Some("2m".to_string()),
            schedule: Some(vec![ScheduleStep {
                duration: "30s".to_string(),
                target: 25,
            }]),
            executor: Some(ExecutorType::RampingWorkers),
            rate: Some(100),
            time_unit: Some("1s".to_string()),
            criteria: Some(HashMap::from([(
                "http_req_duration".to_string(),
                vec!["p95<500".to_string()],
            )])),
            min_iteration_duration: Some("1s".to_string()),
            warmup: Some("https://example.com/health".to_string()),
            stop: Some("10s".to_string()),
            iterations: Some(100),
            scenarios: Some(HashMap::from([(
                "checkout".to_string(),
                ScenarioConfig::default(),
            )])),
            jitter: Some("100ms".to_string()),
            drop: Some(0.05),
            stack_size: Some(65536),
            heap_size: Some(1048576),
            response_sink: Some(true),
            no_endpoint_tracking: Some(true),
            abort_on_fail: Some(true),
            memory_safe: Some(true),
            insecure: Some(true),
            max_redirects: Some(3),
            user_agent: Some("Fusillade/1.0".to_string()),
            no_pool: Some(true),
            env_passthrough: Some(true),
        };
        // Every field must be Some, otherwise the merge tests below are vacuous.
        let json = serde_json::to_value(&config).unwrap();
        for (key, value) in json.as_object().unwrap() {
            assert!(!value.is_null(), "field {} must be set in fixture", key);
        }
        config
    }

    #[test]
    fn test_merge_from_every_field_overrides() {
        let mut config = Config::default();
        let overrides = config_with_all_fields_set();

        config.merge_from(overrides.clone());

        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            serde_json::to_value(&overrides).unwrap(),
            "every field set in the override config must survive the merge"
        );
    }

    #[test]
    fn test_merge_from_none_never_clobbers() {
        let mut config = config_with_all_fields_set();
        let before = serde_json::to_value(&config).unwrap();

        config.merge_from(Config::default());

        assert_eq!(
            serde_json::to_value(&config).unwrap(),
            before,
            "merging an all-None config must not change anything"
        );
    }

    #[test]
    fn test_scenario_config_all_fields() {
        let yaml = r#"
scenarios:
  test:
    executor: "constant-vus"
    workers: 10
    duration: "1m"
    iterations: 50
    rate: 10
    time_unit: "1s"
    exec: "testFunction"
    start_time: "30s"
    stack_size: 32768
    response_sink: true
    thresholds:
      http_req_duration:
        - "p95<500"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let scenario = &config.scenarios.unwrap()["test"];
        assert_eq!(scenario.executor, Some(ExecutorType::ConstantWorkers));
        assert_eq!(scenario.workers, Some(10));
        assert_eq!(scenario.duration, Some("1m".to_string()));
        assert_eq!(scenario.iterations, Some(50));
        assert_eq!(scenario.rate, Some(10));
        assert_eq!(scenario.time_unit, Some("1s".to_string()));
        assert_eq!(scenario.exec, Some("testFunction".to_string()));
        assert_eq!(scenario.start_time, Some("30s".to_string()));
        assert_eq!(scenario.stack_size, Some(32768));
        assert_eq!(scenario.response_sink, Some(true));
        assert!(scenario.thresholds.is_some());
    }

    #[test]
    fn test_executor_type_all_variants() {
        // Test all executor type variants parse correctly from kebab-case
        let test_cases = [
            ("constant-vus", ExecutorType::ConstantWorkers),
            ("ramping-vus", ExecutorType::RampingWorkers),
            ("constant-arrival-rate", ExecutorType::ConstantArrivalRate),
            ("ramping-arrival-rate", ExecutorType::RampingArrivalRate),
            ("per-vu-iterations", ExecutorType::PerWorkerIterations),
            ("shared-iterations", ExecutorType::SharedIterations),
        ];

        for (yaml_value, expected) in test_cases {
            let yaml = format!("executor: {}", yaml_value);
            let config: Config = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(config.executor, Some(expected), "Failed for {}", yaml_value);
        }
    }

    #[test]
    fn test_executor_type_default() {
        // Default executor should be ConstantWorkers
        assert_eq!(ExecutorType::default(), ExecutorType::ConstantWorkers);
    }

    #[test]
    fn test_ramping_arrival_rate_config() {
        let yaml = r#"
executor: ramping-arrival-rate
rate: 50
time_unit: "1s"
duration: "2m"
schedule:
  - duration: "30s"
    target: 100
  - duration: "1m"
    target: 200
  - duration: "30s"
    target: 0
workers: 10
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.executor, Some(ExecutorType::RampingArrivalRate));
        assert_eq!(config.rate, Some(50));
        assert_eq!(config.time_unit, Some("1s".to_string()));
        assert!(config.schedule.is_some());
        let schedule = config.schedule.unwrap();
        assert_eq!(schedule.len(), 3);
        assert_eq!(schedule[0].target, 100);
        assert_eq!(schedule[1].target, 200);
        assert_eq!(schedule[2].target, 0);
    }

    #[test]
    fn test_scenario_with_arrival_rate() {
        let yaml = r#"
scenarios:
  api_load:
    executor: constant-arrival-rate
    rate: 100
    time_unit: "1s"
    workers: 50
    duration: "5m"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let scenario = &config.scenarios.unwrap()["api_load"];
        assert_eq!(scenario.executor, Some(ExecutorType::ConstantArrivalRate));
        assert_eq!(scenario.rate, Some(100));
        assert_eq!(scenario.workers, Some(50));
    }

    #[test]
    fn test_config_insecure_flag() {
        let yaml = r#"
workers: 5
duration: "30s"
insecure: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.insecure, Some(true));
    }

    #[test]
    fn test_config_max_redirects() {
        let yaml = r#"
workers: 5
duration: "30s"
max_redirects: 5
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.max_redirects, Some(5));
    }

    #[test]
    fn test_config_max_redirects_zero_disables() {
        let yaml = r#"
workers: 5
duration: "30s"
maxRedirects: 0
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.max_redirects, Some(0));
    }

    #[test]
    fn test_config_user_agent() {
        let yaml = r#"
workers: 5
duration: "30s"
user_agent: "FusilladeTester/1.0"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.user_agent, Some("FusilladeTester/1.0".to_string()));
    }

    #[test]
    fn test_config_user_agent_camel_case() {
        let yaml = r#"
workers: 5
duration: "30s"
userAgent: "CustomAgent/2.0"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.user_agent, Some("CustomAgent/2.0".to_string()));
    }

    #[test]
    fn test_config_all_new_http_options() {
        let yaml = r#"
workers: 10
duration: "1m"
insecure: true
max_redirects: 3
user_agent: "Fusillade/1.0.2"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.insecure, Some(true));
        assert_eq!(config.max_redirects, Some(3));
        assert_eq!(config.user_agent, Some("Fusillade/1.0.2".to_string()));
    }

    #[test]
    fn test_config_no_pool() {
        let yaml = r#"
workers: 10
duration: "30s"
no_pool: true
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.no_pool, Some(true));
    }

    #[test]
    fn test_config_no_pool_camel_case() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "noPool": true
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.no_pool, Some(true));
    }

    #[test]
    fn test_scenario_config_no_pool() {
        let yaml = r#"
scenarios:
  realistic:
    workers: 50
    duration: "1m"
    no_pool: true
  fast:
    workers: 100
    duration: "1m"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let scenarios = config.scenarios.unwrap();
        assert_eq!(scenarios["realistic"].no_pool, Some(true));
        assert_eq!(scenarios["fast"].no_pool, None);
    }

    #[test]
    fn test_config_heap_size_default() {
        let yaml = r#"
workers: 10
duration: "30s"
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.heap_size, None); // defaults to 256KB in engine
    }

    #[test]
    fn test_config_heap_size_custom() {
        let yaml = r#"
workers: 10
duration: "30s"
heap_size: 524288
"#;
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.heap_size, Some(524288)); // 512KB
    }

    #[test]
    fn test_config_heap_size_camel_case() {
        let json = r#"{
            "workers": 5,
            "duration": "10s",
            "heapSize": 1048576
        }"#;
        let config: Config = serde_json::from_str(json).unwrap();
        assert_eq!(config.heap_size, Some(1048576)); // 1MB
    }
}
