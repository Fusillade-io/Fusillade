# Fusillade

**Load tests in JavaScript, run by a Rust engine.** HTTP/1.1, HTTP/2, WebSocket, gRPC, MQTT, AMQP, SSE and headless Chromium in one tool, with a live browser dashboard and sub-millisecond overhead per request.

[![Release](https://img.shields.io/github/v/release/Fusillade-io/Fusillade)](https://github.com/Fusillade-io/Fusillade/releases)
[![npm](https://img.shields.io/npm/v/@fusillade-io/fusillade)](https://www.npmjs.com/package/@fusillade-io/fusillade)
[![License: AGPL v3](https://img.shields.io/badge/license-AGPL--3.0-blue)](LICENSE)

![fusillade run --dashboard: live charts, worker scaling and pause/resume](docs/dashboard.gif)

[Website](https://fusillade.io) · [Docs](https://fusillade.io/docs) · [Migrating from k6](https://fusillade.io/docs/migrating-from-k6) · [Compare](https://fusillade.io/compare) · [Changelog](CHANGELOG.md)

## Try it in 30 seconds

```bash
npm install -g @fusillade-io/fusillade
fusillade init -o test.js          # starter script
fusillade run test.js --dashboard  # opens a live dashboard at http://127.0.0.1:5680
```

Binaries for Linux, macOS and Windows are also on the [releases page](https://github.com/Fusillade-io/Fusillade/releases). To build from source: `cargo install --git https://github.com/Fusillade-io/Fusillade --locked` (the crates.io package named `fusillade` is a different project). See [INSTALL.md](INSTALL.md) for Docker and other options.

## Why Fusillade

- **Every protocol in one script**: no plugins or custom builds for MQTT, AMQP, SSE or gRPC.
- **Watch and steer a running test**: terminal UI or browser dashboard; pause, resume and change the worker count without restarting.
- **Accurate numbers**: the engine adds well under a millisecond per request, so the latency you see is your server's.
- **CI-ready**: thresholds such as `p(95)<500` set the exit code; results export to JSON, CSV, HTML, StatsD and OpenTelemetry.
- **Chaos built in**: `--jitter` and `--drop` show how your system behaves when the network does not.
- **Coming from k6?** Options, stages, thresholds, `check`, `group`, `setup`/`teardown` and `__VU` work the same; remove the `k6/*` imports. See the [migration guide](https://fusillade.io/docs/migrating-from-k6).
- **Need it run for you?** The [Launch Readiness Review](https://fusillade.io/services) tests your launch and delivers a go / no-go report.

## Example Test

```javascript
export const options = {
    workers: 100,
    duration: '30s',
    thresholds: {
        'http_req_duration': ['p95 < 500'],
        'http_req_failed': ['rate < 0.01'],
    }
};

export default function () {
    const res = http.post('https://api.example.com/login', JSON.stringify({
        username: 'user',
        password: 'pass'
    }));
    
    check(res, {
        'status is 200': (r) => r.status === 200,
    });
    
    sleep(1);
}
```

## Performance

- **160,000+ RPS** from a single 16-core machine against a local endpoint
- **Sub-millisecond overhead**: 0.076ms P50, 0.156ms P95 at 1,000 workers
- Versus k6 at 1,000 workers (same machine, same test): **1.2x the throughput, 84x lower P95 latency, 7.7x less memory** ([benchmark and methodology](https://fusillade.io/blog/load-testing-benchmarks-2026))

k6 is a trademark of Grafana Labs. Fusillade is not affiliated with Grafana Labs.

## Features

### Protocols
- **HTTP/2** with connection pooling and multiplexing
- **WebSockets** (TLS support)
- **gRPC** (dynamic protobuf reflection)
- **MQTT** & **AMQP** (IoT/messaging)
- **SSE** (Server-Sent Events)

### Execution Modes
```bash
# Local run with the terminal UI
fusillade run test.js

# Live browser dashboard with pause/resume/scale controls
fusillade run test.js --dashboard

# CI/CD: headless, non-zero exit code when a threshold fails
fusillade run test.js --headless --export-json results.json

# CSV, StatsD or OpenTelemetry export
fusillade run test.js --out csv=metrics.csv

# Distributed mode: a controller and any number of workers
fusillade controller --listen 0.0.0.0:9000 --cluster-token "$TOKEN"
fusillade worker --connect controller-host:9001 --cluster-token "$TOKEN"
```

### HAR Import
```bash
fusillade convert --input recording.har --output flow.js
```

### Configuration Options
- `workers` - Number of concurrent workers
- `duration` - Test duration
- `stages` - Ramping schedule
- `thresholds` - Pass/fail criteria
- `scenarios` - Multiple concurrent user flows

## Documentation

- **[Documentation](DOCUMENTATION.md)**: Logic API and CLI reference.
- **[Installation](INSTALL.md)**: Setup guide.
- **[Changelog](CHANGELOG.md)**: Version history.
- **[Contributing](CONTRIBUTING.md)**: How to help.

## Technology

- **Runtime**: Rust + QuickJS (JavaScript engine)
- **Concurrency**: green-thread workers (stackful coroutines) multiplexed onto OS threads
- **Memory**: RAII-based, no garbage collector overhead
- **Binary Size**: ~35MB

## License

GNU Affero General Public License v3.0 (AGPL-3.0)

Commercial licensing available for proprietary/embedded use. Contact fusi@fusillade.io.
