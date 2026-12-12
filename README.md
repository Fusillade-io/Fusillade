# Fusillade 

**High-performance load testing engine written in Rust. JavaScript scripting. Production-ready.**

Fusillade is a modern load testing platform that combines the raw speed of **Rust** with the developer-friendly scripting of **JavaScript**.

## Installation

**[Download latest release](https://github.com/Fusillade-io/Fusillade/releases)** (Recommended)

Or build from source:
```bash
cargo install --path .
```

See [INSTALL.md](INSTALL.md) for detailed installation instructions (Docker, Source, Windows, etc).

## Quick Start
```bash
# Run a test
fusillade run scenarios/test.js

# Or use the short alias
fusi run scenarios/test.js
```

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
