# Changelog

All notable changes to Fusillade are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.8.1] - 2026-12-13

### Fixed
- **`sleep()` no longer serialises workers.** A worker woke from `sleep()` on the runtime's single timer thread and ran its next steps there, so requests made right after a sleep queued behind each other and a 20 ms sleep took about 100 ms. Scripts with think time ran far slower than configured whenever the server took milliseconds to answer: 20 workers looping `sleep(0.02)` and a GET against a server answering in about 5 ms made 830 requests in 4 seconds, now 3,233; 50 workers doing 20 such iterations against a fast local server took 42 seconds, now under 2. Workers now return to the worker pool as soon as they wake. Applies to `sleep`, `sleepRandom`, iteration pacing and the ramping executors
- Dashboard: asks for confirmation before scaling to more than 5 times the current workers or above 5,000, so a mistyped worker count does not start a huge test; the three charts fit on one row on 1280-pixel screens

### Performance
- Release benchmark, ramping scenario (sleep of 50 ms against a localhost server answering in 0.05 ms): 3,434 requests/s against 3,421 in 1.8.0; p95 0.125 ms against 0.075 ms, because workers waking from sleep now run in parallel instead of one at a time. The fix matters when responses take milliseconds, as real servers do

## [1.8.0] - 2026-12-12

### Added
- **Live browser dashboard: `fusillade run --dashboard`.** Charts of throughput, errors, latency and workers, per-endpoint and check tables, and controls to pause, resume, stop and change the worker count while the test runs. Listens on `127.0.0.1:5680` (change with `--dashboard-addr`); API calls need a per-run token and the dashboard's own Host, so other web pages cannot read or control a run
- k6 compatibility: `group()` (alias of `segment()`, both now return the callback's value), `__VU` (alias of `__WORKER_ID`) and `__ITER` (alias of `__ITERATION`)
- Thresholds accept k6's `p(95)<500` form, compact `p95<500`, `p50`/`med` and `p90` for `http_req_duration`, and `count` for `http_reqs`

### Changed
- **A threshold that cannot be parsed or evaluated now fails the run.** Previously it printed a warning and was skipped (and unknown statistics such as `p50` on `http_req_duration` compared as 0 and always passed), so a k6-style `p(95)<500` threshold silently never ran. k6 tag filters in metric names (`http_req_duration{name:login}`) are not supported and also fail the run

### Fixed
- **Cookies leaked between workers.** The cookie jar was stored per OS thread, but workers are green threads sharing carrier threads, so once a script yielded (for example in `sleep()`), workers sent each other's session cookies. Each worker now has its own jar, as documented
- The `iteration` duration metric and `group()` names had the same problem: another worker on the same carrier could reset the sleep tracker or change the current group. Both are now per worker
- Runs with an `iterations` budget no longer idle until `duration` elapses after every worker has finished
- A `ramping-workers` scenario with a single stage ran no workers: the target was only checked once per second, after a short stage had ended. It is now checked every 100 ms, and a scenario with stages but no `duration` lasts as long as its stages instead of the 10 second default
- `stages` in a YAML or JSON config file was ignored (only `schedule` worked there); it is now accepted, as in script options
- `iterations` without a `duration` capped the run at 10 seconds, cutting tests short. The cap is now 10 minutes, matching k6's `maxDuration` default

### Performance
- **Up to 16% more throughput and 15-20% less CPU per request** on unthrottled HTTP tests (50 workers: 138K to 161K req/s, 66.6 to 53.4 us CPU per request; 500 workers: 152K to 167K req/s)
- Release benchmark (`benchmark/run.sh`, 50 to 2,000 workers): 7.8% to 11.6% more requests per second than 1.7.0 on every unthrottled scenario, unchanged on think-time-bound ones
- Fewer metric aggregator threads (cores / 8, between 1 and 4; override with `FUSILLADE_AGGREGATORS`). With cores / 2 consumers they spent ~13x more time waiting on the metrics channel than aggregating
- URLs are no longer fully parsed for the cookie jar when it is empty, or for connection-reuse accounting
- Run-level tags are read without taking a shared lock on every iteration

### Security
- **A script could enable `envPassthrough` from its own `options` and read every environment variable through `__ENV`**, including credentials of the host running it. The option is now ignored (with a warning) when set by a script; only `--env-passthrough` or the config file can enable it

## [1.7.0] - 2026-10-08

### Security
- **The standalone worker (`fusillade worker` without `--connect`) ran any script POSTed to `/start`, with no authentication, on all interfaces.** It now binds `127.0.0.1:8080` by default and, when `--cluster-token` is set, requires `Authorization: Bearer <token>` on `/start`
- **The controller's `/api/dispatch` and `/metrics` endpoints were open even when a cluster token was configured** (the token only protected gRPC), so anyone who could reach the controller could run scripts on every worker. Both now require the token when one is set; read-only dashboard endpoints stay open
- **`Authorization`, `Proxy-Authorization` and `Cookie` headers set by a script were forwarded when a redirect pointed to a different host.** They are now dropped when the scheme, host or port changes (cookie-jar cookies for the new origin are still sent)
- **`fusillade record` was an open proxy on all interfaces.** It now listens on `127.0.0.1` by default (new `--host` flag) and warns when credential headers are written into the generated script
- `open()` no longer follows symlinks that point outside the working directory
- Cluster token comparison is constant-time
- The npm installer verifies the downloaded binary against the release's `SHA256SUMS` and refuses to install on mismatch

### Fixed
- **Distributed mode did not work.** Workers panicked (`Cannot drop a runtime in a context where blocking is not allowed`) on every dispatched test, and metrics never reached the controller (`/metrics/metrics`, and an unreachable `0.0.0.0` URL when the controller listened on all interfaces). Tests now run and stream metrics to the controller host the worker connected to
- **An exception thrown at the top level of a script was silently ignored**: the run exited 0, and if it happened before `options` was defined the run fell back to defaults and looped the default function, failing on every iteration. `run` and `validate` now fail with the real error and line
- **`shared-iterations` ran more iterations than configured** (up to one extra per worker); it now runs exactly `iterations` in total
- `fusillade exec` always exited 0; it now exits non-zero and prints the error when the snippet throws
- `fusillade record` corrupted binary request bodies, forwarded hop-by-hop headers, and produced broken scripts for URLs or header names containing quotes
- `open()` failures produced `Error converting from js 'IOError' into type 'String'`; the error now names the path and directory tried
- Workers reject bad config JSON instead of silently running with defaults, and fail the test when an asset can't be written
- Workers register with their hostname instead of `unknown`
- The npm shim exited 0 when the binary was killed by a signal, and a failed download left a truncated binary behind

### Changed
- `open()` paths are documented as relative to the working directory (the actual behavior), not the script directory
- Kubernetes manifests read the cluster token from a `fusillade-cluster` Secret
- Internal: the four executor worker loops share one setup and iteration implementation

## [1.6.4] - 2026-06-28

### Fixed
- **A script that threw on every iteration reported "No metrics collected" with no hint of what went wrong.** The exception message and location were captured internally but never surfaced. The summary now shows an `Errors:` section with the deduped message (e.g. `3× browser is not defined` plus the failing line), a clear `No successful requests — N iteration(s) failed` banner, and the run exits non-zero
- **The post-run summary was silently discarded whenever the live TUI was active.** The TUI renders on an alternate screen that is wiped on teardown, and the summary was printed before that teardown — so an interactive run ended on a bare prompt with no results. The engine now waits for the TUI to leave the alternate screen before printing, so the summary, threshold results, and errors persist in the terminal

### Changed
- The process now exits non-zero when any iteration's script threw or a configured threshold was breached, so CI catches failed runs (previously a threshold breach only affected the exit code under `--abort`)
- The `JS runtime(s) were leaked to prevent shutdown crashes` note is no longer printed on every run; it is internal-only diagnostics, now gated behind `FUSILLADE_DEBUG_RUNTIME_LEAKS`

## [1.6.3] - 2026-06-15

### Added
- `FUSILLADE_CHROME_PATH` and `FUSILLADE_BROWSER_NO_SANDBOX` environment variables to point `chromium.launch()` at a specific Chrome/Chromium binary and to launch with the sandbox disabled (`--no-sandbox`), needed when running browser tests in most container/CI environments
- The browser-automation scenario now runs hermetically in CI (Chromium installed via `setup-chrome`) and is gated on a success-rate threshold

### Fixed
- **`page.evaluate()` returned `null` for any object or array result** (only primitive values survived the round-trip); it now materializes the full value. This also fixes `page.metrics()`, which returns an object and was therefore always `null`
- **`page.screenshot()` failed with an out-of-memory error.** The PNG bytes were expanded into a JS array of one boxed number per byte, which exhausted the per-worker JS heap limit even for a small image. Screenshots are now returned as a `Uint8Array` (compact, and still exposing `.length`)
- `fusillade whoami` could panic when the first 12 bytes of the stored token split a multi-byte UTF-8 character; the token preview is now taken by characters
- The metrics aggregator cloned every metric even when no remote (distributed) reporting was active; on local runs it now moves the metric, removing a per-request allocation from the hot path

## [1.6.2] - 2026-06-12

### Added
- `FUSILLADE_MAY_WORKERS` environment variable to override the number of green-thread carrier threads, for tuning throughput on unusual hardware

### Fixed
- **HTTP throughput no longer plateaus regardless of worker count.** The default (blocking) HTTP path runs each request on a `may` green-thread carrier, and a blocking request parks the entire carrier thread, so the number of requests in flight at once was limited by the carrier-thread count rather than the worker count. The carrier pool was sized too small (effectively the CPU count for any realistic worker count), which pinned single-node throughput at a flat ceiling no matter how many workers were configured. Carriers now scale to an oversubscription of CPU cores, which removes the plateau and raises single-node throughput by roughly 30% on a typical machine

## [1.6.1] - 2026-06-12

### Added
- `http.cookieJar()` — manual cookie management per the documented API (`set`, `get`, `cookiesForUrl`, `delete`, `clear`), backed by the same per-worker store that handles automatic cookies
- `http.file(path, [filename], [contentType])` and multipart file uploads: `FormData` now expands file markers into proper multipart parts, and `http.post` wraps a bare file body automatically
- Per-request retry options: `retry`, `retryDelay` (exponential backoff, capped at 32x), `retryOn(res)` predicate, and `retryDelayFn(count)`
- Response helpers `res.html(selector)` (inner text of first CSS-selector match) and `res.matchesSchema(schema)` (JSON type-schema validation)
- Per-request `followRedirects` / `maxRedirects` options, and redirects now also work in `--no-pool` mode
- Connection-pool reuse metrics in the default (pooled) HTTP path — previously every request counted as a pool miss
- CI: gRPC and SSE scenarios run hermetically against `moul/grpcbin` and a local SSE stream, threshold-gated

### Fixed
- **All dynamic gRPC calls panicked** (`buffer full; poll_ready must be called first`) — the channel is now readied before dispatch in `invoke`, `serverStream`, `clientStream`, and `bidiStream`
- **`--max-redirects` was parsed but never applied** — redirects are now followed manually with the configured limit (default 10); when the limit is reached the last 3xx response is returned
- **Cookies set by intermediate redirect responses were lost**; every hop's `Set-Cookie` headers are now captured, and jar cookies are re-evaluated per hop
- Automatic cookies now also work in `--no-pool` mode (cookie handling covers both HTTP paths)
- `http.batch` documentation claimed parallel execution; requests are issued sequentially within a worker (docs corrected)

### Changed
- GitHub Actions workflows migrated off deprecated Node 20 actions (`checkout@v6`, `cache@v5`, `upload-artifact@v7`, `download-artifact@v8`, `action-gh-release@v3`)

## [1.6.0] - 2026-06-11

### Added
- `http.setDefaults(options)` — set global default `timeout` and `headers`, merged into every subsequent request (per-request options win)
- Object-form `http.request({ method, url, body, headers, name, timeout, tags })`
- `http.batch(requests, onProgress)` — optional progress callback fires per completed request
- `http.url(base, params)`, `http.formEncode(obj)`, `http.basicAuth(user, pass)`, and `http.bearerToken(token)` helpers
- Request/response hooks registered via `http.addHook` are now actually invoked around every request; `beforeRequest` hooks may mutate `url`, `body`, and `headers` (previously the hook system was registered but never called)
- End-to-end integration test suite (`tests/integration.rs`) driving the engine against a local HTTP server: request counts, status codes, checks, POST round-trips, timeouts, redirects, duration-based termination
- In-process gRPC cluster protocol tests: worker registration, command dispatch over the stream, metric-batch aggregation, disconnect cleanup, and token authentication
- CI: scenario tests now run hermetically against local service containers (httpbin, Mosquitto, RabbitMQ, WebSocket echo) instead of external services; new coverage job publishes an lcov report

### Fixed
- **Non-2xx responses were reported as status 0 with a network error** in the default (pooled) HTTP path — 4xx/5xx responses now keep their real status code, headers, and body in both JS and metrics
- **`data_sent`/`data_received` were always 0** in the default HTTP path
- **The per-request `timeout` option was silently ignored** in the default HTTP path; it now applies in both the pooled and `--no-pool` paths and accepts duration strings or milliseconds
- **Custom headers were dropped on POST/PUT/PATCH requests** (PUT also hardcoded `Content-Type: application/json`); all user headers are now forwarded, with the JSON default applied only when no Content-Type is set
- **Omitting optional JS arguments threw arity errors** across protocol bridges: `ws.connect(url)`, `mqtt.publish(topic, payload)`, `mqtt.subscribe(topic)`, parameterless `recv()` on MQTT/AMQP/gRPC streams, `amqp.declareQueue(name)`, `amqp.declareExchange(name, type)`, and browser `waitForResponse(pattern)` now work as documented
- PUT/DELETE/HEAD requests now record `waiting`/`receiving` timings like other methods
- HTML reports now escape single quotes (`'` → `&#39;`) in attacker-influenced strings
- Config merging extracted into `Config::merge_from` and covered by tests against the real implementation (script options → config file → CLI flags)
- Always-failing assertions in `check_test.js` corrected; `ws_test.js`/`mqtt_test.js`/`amqp_test.js` now gate on success-rate thresholds and exit non-zero on failure instead of swallowing errors

### Changed
- Scenario scripts honor `FUSILLADE_BASE_URL`, `FUSILLADE_MQTT_HOST`/`FUSILLADE_MQTT_PORT`, `FUSILLADE_AMQP_URL`, and `FUSILLADE_WS_URL` environment variables for hermetic or local testing
- HTTP bridge internals consolidated: nine duplicated per-method request blocks replaced by shared helpers

## [1.5.2] - 2026-05-10

### Security
- **Cluster gRPC authentication** — controller and workers now support a shared-secret token via `--cluster-token` or `FUSILLADE_CLUSTER_TOKEN`. Without a token the controller logs a warning but still accepts connections (backwards-compatible). With a token, any worker presenting the wrong or missing `Authorization: Bearer <token>` header is rejected with `UNAUTHENTICATED`.
- **`__ENV` variable filtering** — JS scripts now receive only `FUSILLADE_*` and `K6_*` environment variables by default, preventing accidental exposure of CI tokens and credentials. Pass `--env-passthrough` (or `env_passthrough: true` in config) to restore the old behaviour where all env vars are visible.

### Fixed
- **Startup panics replaced with user-friendly errors** — `Engine::new()`, `Runtime::new()`, `server.run()`, and `server.connect_to_controller()` in all subcommands now report a clear error message instead of panicking with no context.
- **HAR / OpenAPI import size limit** — files larger than 100 MB are now rejected with a clear error before parsing, preventing accidental OOM on malformed or oversized inputs.
- **Duplicate duration parser** — `parse_duration_str` now delegates to the canonical `parse_duration` implementation, eliminating a source of drift between the two functions.

### Changed
- `clap` dependency gains the `env` feature to support `--cluster-token` / `FUSILLADE_CLUSTER_TOKEN` env-var binding.

## [1.4.1] - 2026-02-05

### Security
- **Path traversal protection** in distributed mode — asset file paths with `..` components or paths escaping the working directory are now rejected
- **HTML report XSS fix** — endpoint names are now escaped in the per-endpoint table
- **Token display safety** — short API tokens no longer panic on slice bounds

### Fixed
- **Division by zero** in HTML report when total_requests is 0
- **Checks tuple semantics** — HTML and CSV reports now correctly interpret checks as `(total, passes)` instead of `(passed, failed)`
- **Unicode truncation** — endpoint names, TUI labels, and HTML report use `.chars().count()` instead of `.len()` to avoid panics on multi-byte characters
- **`toBeTruthy()` assertion** now follows JavaScript truthiness rules (0, "", null, undefined, NaN are falsy)
- **Watch mode** no longer panics on unreadable scripts or parse errors — logs warning and retries
- **RwLock poison** in distributed stats endpoint returns empty report instead of panicking
- **Config deserialization** in distributed workers logs warning instead of silently using defaults on failure

### Changed
- Duration parsing now supports fractional values (`1.5s`, `0.5m`, `2.5h`)
- Release builds now strip symbols and use `codegen-units = 1` for smaller binaries
- Docker image uses `wget` instead of `curl` for healthchecks (smaller image)
- Docker Compose workers wait for controller health before starting
- Removed unused `bundler` module and dead CLI struct from `cli/mod.rs`
- Added `Cargo.lock` to version control for reproducible builds
- Added `rust-version = "1.83"` MSRV to Cargo.toml
- Added `cargo:rerun-if-changed` directive for protobuf builds
- Removed deprecated `version: '3.8'` from docker-compose.yaml

### Added
- `--capture-errors` flag now takes effect before test execution (was previously set too late)
- Tests for path traversal detection, RwLock poison handling, Unicode truncation, checks tuple correctness, fractional duration parsing, and HTML escaping

## [1.4.0] - 2026-02-04

### Added
- Raw TCP fast path for HTTP GET requests — bypasses ureq overhead with per-coroutine keep-alive connections, delivering up to 19% higher throughput
- JS response prototype — `json()`, `bodyContains()`, `bodyMatches()`, `hasHeader()`, `isJson()` methods defined once per worker instead of per-response
- Missing HTTP methods in sync path: `http.del()`, `http.request()`, `http.batch()`
- FormData support, request/response hooks, and `http.graphql()` in sync HTTP path

### Fixed
- **Critical:** `sleep()` and `sleepRandom()` blocked OS threads instead of yielding green-thread coroutines — throughput with sleep was capped at OS thread count (16) instead of worker count
- **Critical:** Default HTTP path used `runtime.block_on()` which blocked OS threads, limiting concurrent requests to 16 regardless of worker count — switched to ureq (cooperative with may green threads)

### Changed
- Default HTTP client switched from Hyper/Tokio (`block_on`) to ureq + raw TCP for maximum throughput with may coroutines
- `--no-pool` mode continues to use Hyper/IoBridge path for per-request connection timing

### Performance
- S1 (50 VUs, simple GET): 71K → 112K RPS (1.6x improvement), matching k6 within 2%
- S1 (10K workers): 116K → 136K RPS
- S2/S3 (with sleep): 3-9x improvement from sleep fix
- Latency 3-5x lower than k6 at all percentiles (P50: 0.07ms, P95: 0.25ms)

## [1.3.3] - 2026-02-04

### Added
- `--no-pool` CLI flag and `noPool` / `no_pool` config option to route HTTP requests through the Hyper async client with measured connectors
- Per-request connection timing: `connecting` and `tls_handshaking` fields are now populated when `--no-pool` is enabled
- `HttpClient::with_no_pool()` constructor for disabling connection pooling entirely
- Task-local timing storage for accurate per-request connection measurements under concurrent load
- `request_with_timings()` method on `HttpClient` that scopes timing to the current tokio task

### Changed
- `IoBridge` rewritten to spawn tokio tasks directly from may coroutines instead of using intermediate channel + worker threads, reducing bridge latency
- `MeasuredHttpConnector` and `MeasuredHttpsConnector` now use task-local storage instead of a shared `TimingContext`, eliminating timing races between concurrent requests
- Connection timing fields (`connecting`, `tls_handshaking`) now correctly report zero for pooled/reused connections and actual connect time for new connections

## [1.3.2] - 2026-02-01

### Changed
- `--metrics-url` streaming payloads now include per-endpoint metrics (requests, avg latency, p95 latency, errors) when endpoint tracking is enabled
- Updated documentation with detailed metrics streaming payload format and examples

## [1.3.1] - 2026-01-30

### Added
- `--dry-run` flag to preview execution plan without running the test
- `--log-filter scenario=<name>` flag to filter log output to a specific scenario
- WebSocket auto-reconnect with exponential backoff (`reconnect` and `maxRetries` options)
- `socket.isConnected()` method for checking WebSocket connection status
- Browser `page.setContent(html)` to set page HTML content
- Browser `page.focus(selector)` to focus an element
- Browser `page.select(selector, values)` to select options in a `<select>` element
- Browser `page.getCookies()` to retrieve cookies as an array
- Browser `page.setCookie(cookie)` to set a cookie with name, value, domain, path, secure, maxAge
- Browser `page.deleteCookie(name)` to delete a cookie by name
- Browser `page.queryAll(selector)` to query all matching elements and return their tag, text, id, className
- Browser `page.waitForResponse(urlPattern, [timeoutMs])` to wait for a network response matching a URL pattern
- AMQP `client.declareExchange(name, type, [opts])` for declaring exchanges
- AMQP `client.declareQueue(name, [opts])` for declaring queues with durable, autoDelete, exclusive options
- AMQP `client.bindQueue(queue, exchange, routingKey)` for binding queues to exchanges
- MQTT `client.unsubscribe(topic)` to unsubscribe from topics
- MQTT `publish` now supports optional `retain` parameter
- `utils.randomAddress()` generating random street, city, state, zip, and full address
- `http.graphql(url, query, [variables])` convenience method for GraphQL requests
- `http.batch()` now supports optional `onProgress` callback
- `res.matchesSchema(schema)` for JSON schema type validation on responses
- `stats.get(name)` for accessing runtime metric values from scripts
- Connection pool metrics: automatic tracking of `pool_hits` and `pool_misses` in reports, JSON, and HTML exports
- OpenAPI/Swagger import: `fusillade convert` now accepts `.yaml`/`.yml`/`.json` OpenAPI specs and generates test scripts
- FormData documentation section in DOCUMENTATION.md
- `fusillade login` and `fusillade whoami` CLI documentation

### Changed
- `fusillade convert` now auto-detects file format (HAR vs OpenAPI) for JSON inputs

## [1.3.0] - 2026-01-29

### Added
- `res.html(selector)` method for CSS selector-based HTML parsing on HTTP responses
- `socket.sendBinary(data)` for sending binary WebSocket frames via base64-encoded strings
- Optional QoS parameter for MQTT `subscribe(topic, [qos])` and `publish(topic, payload, [qos])`
- Dedicated Crypto & Encoding documentation page on fusillade.io

### Fixed
- HAR conversion generating `sleep(100)` (100 seconds) instead of `sleep(0.1)` (100ms)
- `fusillade convert` command documentation: input file is a positional argument, not `--input`
- Removed non-existent `preAllocatedWorkers` and `maxWorkers` from arrival-rate docs
- Fixed incorrect `vus = workers` config alias documentation (only valid in scenarios)
- Added missing config aliases to docs: `noEndpointTracking`, `abortOnFail`, `memorySafe`, `minIterationDuration`

## [1.2.0] - 2026-01-29

### Added
- Browser Page API methods: `title()`, `url()`, `fill(selector, value)`, `waitForSelector(selector, timeout)`, `waitForNavigation(timeout)`, `waitForTimeout(ms)`, `close()`
- Data transfer limits and overage billing support

### Changed
- Renamed all VU/virtual user terminology to "workers" across codebase and documentation

## [1.1.0] - 2026-01-29

### Added
- Browser automation documentation
- StatsD metrics export

## [1.0.3] - 2026-01-29

### Changed
- Terminology updates throughout codebase and documentation

## [1.0.2] - 2026-01-28

### Added
- `--insecure` CLI flag to skip TLS certificate verification (for self-signed certs)
- `--max-redirects` CLI flag to control HTTP redirect behavior
- `--user-agent` CLI flag to set default User-Agent header
- `--out statsd=<HOST:PORT>` for exporting metrics to StatsD/Datadog/Graphite
- Custom metrics now support optional `tags` parameter for fine-grained filtering
- Protocol metrics tests for WebSocket, gRPC, MQTT, AMQP, SSE, and Browser modules

### Fixed
- Documentation updated to show custom metrics tags parameter

## [1.0.1] - 2026-01-28

### Fixed
- SharedIterations executor now properly shares iterations across all VUs using atomic counter
- capture_errors CLI flag now properly captures failed HTTP requests to JSON file for replay
- Duration parsing now returns proper errors instead of panicking on invalid input

### Added
- Scenario name validation (alphanumeric, underscore, hyphen, dot only; max 64 chars)
- Dropped metrics tracking infrastructure (`get_dropped_metrics_count()`, `reset_dropped_metrics_count()`)
- Internal memory safety documentation

### Changed
- HTTP error paths now use centralized error response creation with automatic capture
- Console logging functions now track dropped metrics when channel disconnects

## [1.0.0] - 2026-01-28

Major release with comprehensive load testing features.

### Added

#### Executor Types
- constant-arrival-rate executor with timer-based request dispatch
- ramping-arrival-rate executor with variable RPS over time
- ramping-vus executor with dynamic VU scaling
- per-vu-iterations executor for fixed iterations per VU
- shared-iterations executor for shared iteration pool across VUs
- dropped_iterations metric for arrival rate executors

#### Cookie Manipulation API
- `http.cookieJar()` for programmatic cookie management
- JsCookieJar class with set/get/cookiesForUrl/clear/delete methods
- `response.cookies` object for accessing Set-Cookie headers

#### Check Improvements
- Custom failure messages (return string instead of boolean)
- `handleSummary()` hook for custom output generation

#### HTTP Improvements
- FormData class for multipart file uploads
- Error differentiation with `error` type and `errorCode` fields
- `statusText` field on response objects
- `http.addHook()` and `http.clearHooks()` for request/response hooks
- `retryOn` and `retryDelayFn` for custom retry logic
- Automatic URL normalization (replaces IDs with `:id` placeholder)

#### Console API
- `console.log/info/warn/error/debug` with log level filtering
- `console.table` for tabular data display
- `--log-level` CLI flag (debug, info, warn, error)

#### VU State
- `__VU_STATE` object persists across iterations within a VU
- `__ITERATION` global exposes current iteration count

#### CLI Enhancements
- `--iterations` flag for per-vu-iterations mode
- `--warmup` flag for connection pool warmup
- `--response-sink` flag to discard response bodies (memory optimization)
- `--threshold` flag (repeatable) for CLI-specified thresholds
- `--abort-on-fail` flag for fast CI/CD failure on threshold breach

### Changed
- Unified HttpResponse and SyncHttpResponse shapes
- `hasHeader()` now accepts optional value parameter for matching

## [0.9.0] - 2026-01-28

### Added
- Comprehensive audit improvements
- RPS pause calculation fixes
- TUI guard for terminal safety
- Graceful stop handling
- Error differentiation in HTTP responses

### Fixed
- Pause timer and duration tracking in TUI and engine
- Terminal TUI stability issues

## [0.8.2] - 2026-01-27

### Added
- Terminal TUI with live stats display
- Interactive controls (pause/resume, ramp workers, stop)
- Real-time metrics visualization

## [0.8.1] - 2026-01-26

### Added
- Data transfer metrics (bytes sent/received) for cloud reporting

## [0.8.0] - 2026-01-25

### Added
- gRPC streaming support (client/server/bidirectional)
- MQTT streaming with QoS levels
- AMQP message streaming

## [0.7.4] - 2026-01-24

### Added
- `--config` CLI flag for external configuration files
- `--parallel` flag for replay command

### Fixed
- Replay command parallel execution

## [0.7.3] - 2026-01-23

### Changed
- Distributed worker improvements
- Internal cleanup and refactoring

## [0.7.2] - 2026-01-22

### Added
- Unit tests for distributed and http_client modules
- Community health files (Code of Conduct, Security Policy)

## [0.7.0] - 2026-01-20

### Added
- History command for test run history
- HTML report generation
- Comprehensive test coverage improvements

## [0.6.0] - 2026-01-15

### Added
- MQTT protocol support
- AMQP/RabbitMQ protocol support
- SSE (Server-Sent Events) support
- Browser automation with Chromium

## [0.5.0] - 2026-01-01

Initial public release.

### Added
- HTTP/1.1 and HTTP/2 support with connection pooling
- WebSocket support
- gRPC support (unary calls)
- JavaScript test scripts via QuickJS
- Multi-scenario support
- Threshold validation
- JSON/CSV/HTML reporting
- OpenTelemetry metrics export
- Distributed mode (controller/worker)
- CLI with run, validate, record, replay commands
